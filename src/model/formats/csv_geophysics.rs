//! Downhole geophysics from a CSV file: one row per sample, a hole id, a
//! depth and curve columns, as a database exports the logs once they are
//! cleaned. Raw instrument formats are not read here or anywhere, and no
//! unit is converted: depth is metres, gamma API and density g/cc.
//!
//! Reading reads the files through once, a row at a time, and keeps every
//! reading ([`read_files`]): the readings are held with the dataset and
//! saved with the project, so nothing is read from a file again. A hole
//! that comes back later in a file, for a repeat pass, keeps what it holds:
//! the later rows add only depths it has no reading at, joined in batches.
//! The same goes for a later file's rows for a hole an earlier file read.

use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
    io::BufRead,
    ops::Range,
};

// Not on the web, where rayon's pool is the job queue: a thread waiting on
// its share of a parallel loop may take up a queued job instead, and a
// pass there blocks for minutes on the page feeding it.
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;

use crate::{
    i18n::tr,
    model::{
        formats::csv_drill_hole::{self, CsvDrillColumnRole, CsvDrillError, CsvDrillFileRole, SKIP_REPORT_LIMIT},
        geophysics::{Geophysics, HoleLogs, LogKind, LogTrace, TraceError, same_curve},
    },
    userspace_log, userspace_warn,
};

/// Hole ids named in one report before the rest are only counted.
const HOLE_LIST_LIMIT: usize = 5;

/// Longest record read, a quoted cell's line breaks and all. Checked while
/// reading, so a file with no line breaks, or not text at all, fails here
/// rather than being read whole into one line.
const MAX_RECORD_BYTES: usize = 1024 * 1024;

/// Fewest rows a hole's later runs are joined in: with batches at least as
/// large as what the hole holds, rows interleaved hole by hole cost a
/// rebuild per doubling rather than per row.
const REJOIN_BATCH_ROWS: usize = 4096;

/// Most bytes of rows waiting to be joined before they are joined early.
const WAITING_BYTES_LIMIT: usize = 64 * 1024 * 1024;

/// Rows between asking whether the read was cancelled.
const CANCEL_CHECK_ROWS: usize = 4096;

/// Bytes read between progress reports.
const PROGRESS_STRIDE: u64 = 4 * 1024 * 1024;

/// Two readings this close are one depth.
pub(super) const SAME_DEPTH: f64 = 1.0e-6;

/// Where a density curve's median has to lie for its unit to be g/cc.
const PLAUSIBLE_DENSITY: std::ops::RangeInclusive<f64> = 0.5..=5.0;

/// The no-reading values exports write. A drawn curve is never negative, so
/// there every negative is one; a curve of unknown unit may be.
const NO_READING: [f64; 4] = [-999.25, -999.0, -9999.0, -99999.0];

/// How a long read reports progress and learns it should stop.
#[derive(Clone, Copy)]
pub(crate) struct StreamControl<'a> {
    /// Told the share of the bundle's bytes read so far: the tables' all at
    /// once when they are parsed, then the geophysics as it streams.
    pub(crate) progress: &'a dyn Fn(f32),
    /// Asked every few thousand rows; true stops the read.
    pub(crate) cancelled: &'a dyn Fn() -> bool,
}

/// The curve a column role carries.
pub(crate) fn curve_kind(role: &CsvDrillColumnRole) -> Option<LogKind> {
    match role {
        CsvDrillColumnRole::Gamma => Some(LogKind::Gamma),
        CsvDrillColumnRole::LongDensity => Some(LogKind::LongDensity),
        CsvDrillColumnRole::ShortDensity => Some(LogKind::ShortDensity),
        _ => None,
    }
}

/// What a read counted, for the console once the file is read.
pub(crate) struct ReadReport {
    rows: usize,
    skipped: usize,
    orphan_rows: usize,
    orphans: Vec<String>,
    /// Holes whose rows came in more than one run.
    split: Vec<String>,
    /// Density curves left out, and where most of their readings lay.
    left_out: Vec<(String, String)>,
    /// Holes with readings, and the headers of the curves kept.
    holes: usize,
    curves: Vec<String>,
}

impl ReadReport {
    /// Say what the file `file` supplied, and what was set aside.
    pub(crate) fn log(&self, file: &str) {
        userspace_log!(
            "{}",
            tr!(
                "csv-geophysics-read-downhole-geophysics-from-file",
                file = file.to_owned().to_string(),
                holes = self.holes.to_string(),
                curves = self.curves.join(", ").to_string(),
                rows = self.rows.to_string(),
                skipped = self.skipped.to_string()
            )
        );
        if !self.split.is_empty() {
            userspace_warn!(
                "{}",
                tr!(
                    "csv-geophysics-runs-not-grouped",
                    count = self.split.len().to_string(),
                    holes = hole_list(self.split.iter().map(String::as_str)).to_string()
                )
            );
        }
        if !self.orphans.is_empty() {
            userspace_warn!(
                "{}",
                tr!(
                    "csv-geophysics-rows-geophysics-row-s-count",
                    rows = self.orphan_rows.to_string(),
                    count = self.orphans.len().to_string(),
                    holes = hole_list(self.orphans.iter().map(String::as_str)).to_string()
                )
            );
        }
        for (curve, side) in &self.left_out {
            userspace_warn!(
                "{}",
                tr!(
                    "csv-geophysics-curve-file-was-left-out",
                    curve = curve.clone().to_string(),
                    file = file.to_owned().to_string(),
                    side = side.clone().to_string()
                )
            );
        }
    }
}

/// Where a read takes the file's column roles from.
#[derive(Clone, Copy)]
pub(crate) enum ColumnSource<'a> {
    /// As an import mapped them.
    Mapped(&'a [CsvDrillColumnRole]),
    /// Guessed from the header.
    Guessed,
}

impl ColumnSource<'_> {
    fn roles(self, headers: &[String]) -> Vec<CsvDrillColumnRole> {
        match self {
            ColumnSource::Mapped(roles) => roles.to_vec(),
            ColumnSource::Guessed => csv_drill_hole::default_columns(CsvDrillFileRole::Geophysics, headers),
        }
    }
}

/// One file to read: its name for messages, where its roles come from and
/// where its rows are read.
pub(crate) struct GeophysicsFile<'a, R> {
    pub(crate) name: String,
    pub(crate) columns: ColumnSource<'a>,
    pub(crate) input: R,
}

/// What reading one file gave.
struct ReadFile {
    /// Each hole's curves that were kept, in the file's column order.
    holes: Vec<(String, Vec<Curve>)>,
    /// The kept curves the log does not draw itself, as the file spells them.
    curve_names: Vec<String>,
    report: ReadReport,
}

/// Read each file through once, in order, and join them hole by hole: a
/// later file adds only depths an earlier one has no reading at. A file that
/// cannot be read is left out with a warning and the rest are kept; with a
/// single file, or when every file fails, its error is returned. `progress`
/// is told the bytes read over all the files so far.
pub(crate) fn read_files<'a, R: BufRead>(
    files: impl IntoIterator<Item = GeophysicsFile<'a, R>>,
    known: &HashSet<String>,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<Geophysics, CsvDrillError> {
    let files = files.into_iter().collect::<Vec<_>>();
    let several = files.len() > 1;
    let mut holes: HashMap<String, Vec<Curve>> = HashMap::new();
    let mut curve_names: Vec<String> = Vec::new();
    let (mut read_any, mut last_error) = (false, None);
    let mut base = 0u64;
    for file in files {
        if cancelled() {
            return Err(CsvDrillError::Cancelled);
        }
        let mut seen = 0u64;
        let outcome = read_file(&file.name, file.columns, known, file.input, cancelled, &mut |bytes| {
            seen = bytes;
            progress(base + bytes);
        });
        base += seen;
        match outcome {
            Ok(read) => {
                read.report.log(&file.name);
                for name in read.curve_names {
                    if !curve_names.iter().any(|held| same_curve(held, &name)) {
                        curve_names.push(name);
                    }
                }
                for (dhid, curves) in read.holes {
                    let held = holes.entry(dhid).or_default();
                    for curve in curves {
                        join_curve(held, curve);
                    }
                }
                read_any = true;
            }
            Err(CsvDrillError::Cancelled) => return Err(CsvDrillError::Cancelled),
            Err(error) if !several => return Err(error),
            Err(error) => {
                userspace_warn!("{}", tr!("common-file-was-left-out-downhole", file = file.name.clone(), error = error.to_string()));
                last_error = Some(error);
            }
        }
    }
    if !read_any && let Some(error) = last_error {
        return Err(error);
    }
    let holes = holes.into_iter().map(|(dhid, mut curves)| {
        report_notes(&dhid, &mut curves);
        let traces = curves
            .into_iter()
            .filter_map(|curve| match curve.key {
                CurveKey::Header(key) => curve.built.map(|trace| trace.with_key(key)),
                CurveKey::Kind(_) => curve.built,
            })
            .collect();
        (dhid, HoleLogs::new(traces))
    });
    Geophysics::new(holes, curve_names).map_err(|error| CsvDrillError::Invalid(error.to_string()))
}

/// Add a curve read from a later file to the hole's curves: the first file
/// to read it is kept, the later one adds only depths with no reading.
fn join_curve(held: &mut Vec<Curve>, incoming: Curve) {
    let Some(curve) = held.iter_mut().find(|curve| curve.key == incoming.key) else {
        held.push(incoming);
        return;
    };
    let Some(trace) = incoming.built else { return };
    if curve.built.is_none() {
        curve.built = Some(trace);
        return;
    }
    let (depths, values): (Vec<f64>, Vec<f64>) = trace
        .samples(trace.start_depth(), trace.end_depth())
        .filter_map(|(depth, value)| value.map(|value| (depth, f64::from(value))))
        .unzip();
    curve.label = incoming.label;
    curve.settle(&depths, &values, &[depths.len()]);
}

/// Say why runs of a hole's curves were not kept, then forget the notes.
fn report_notes(dhid: &str, curves: &mut [Curve]) {
    for (label, error) in curves.iter().flat_map(|curve| curve.notes.iter()).take(SKIP_REPORT_LIMIT) {
        userspace_warn!(
            "{}",
            tr!(
                "csv-geophysics-run-hole-curve-was-not",
                hole = dhid.to_owned().to_string(),
                curve = label.clone().to_string(),
                reason = trace_error(error).to_string()
            )
        );
    }
    curves.iter_mut().for_each(|curve| curve.notes.clear());
}

/// A column that may be a curve: not the hole id or the depth.
struct Candidate {
    kind: Option<LogKind>,
    header: String,
}

/// The run of rows being read: consecutive rows for one hole.
struct Run {
    dhid: String,
    /// A hole the dataset does not define: its rows are counted, not kept.
    orphan: bool,
}

/// Hand a run's samples to its hole's reader.
fn end_run(ended: Run, samples: &mut Samples, readers: &mut HashMap<String, HoleReader>, candidates: &[Candidate]) {
    if !ended.orphan {
        readers.entry(ended.dhid).or_insert_with(|| HoleReader::new(candidates)).end_run(samples);
    }
}

/// Read a geophysics file through for the readings of each `known` hole. A
/// column not the hole id, the depth or a drawn curve is a curve if most of
/// its cells are numbers. A file most of whose rows cannot be read is
/// refused, as is a density curve whose unit looks wrong.
fn read_file(
    name: &str,
    columns: ColumnSource<'_>,
    known: &HashSet<String>,
    input: impl BufRead,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<ReadFile, CsvDrillError> {
    let mut records = Records::new(input)?;
    if !records.next()? {
        return Err(CsvDrillError::Invalid(tr!("csv-geophysics-file-empty", file = name.to_owned().to_string())));
    }
    let headers = (0..records.len()).map(|index| cell_text(records.cell(index)).trim().to_owned()).collect::<Vec<_>>();
    let roles = columns.roles(&headers);
    let width = headers.len();
    if roles.len() != width {
        return Err(CsvDrillError::Invalid(tr!(
            "csv-geophysics-file-mapping-has-mapped-columns",
            file = name.to_owned().to_string(),
            mapped = roles.len().to_string(),
            found = width.to_string()
        )));
    }
    let column = |role: CsvDrillColumnRole| roles.iter().position(|mapped| *mapped == role);
    let (Some(dhid_column), Some(depth_column)) = (column(CsvDrillColumnRole::Dhid), column(CsvDrillColumnRole::Depth)) else {
        return Err(CsvDrillError::Invalid(tr!("csv-geophysics-file-requires-one-dhid-one", file = name.to_owned().to_string())));
    };
    let kinds = roles.iter().map(curve_kind).collect::<Vec<_>>();
    // Every other column is read until the file's end says which are curves.
    let columns = (0..width).filter(|index| *index != dhid_column && *index != depth_column).collect::<Vec<_>>();
    let candidates = columns
        .iter()
        .map(|&index| Candidate {
            kind: kinds[index],
            header: headers[index].clone(),
        })
        .collect::<Vec<_>>();
    let (mut numbers, mut texts) = (vec![0usize; width], vec![0usize; width]);
    // Density readings below, within and above the plausible g/cc range.
    let mut votes = [[0usize; 3]; 3];
    let mut readers: HashMap<String, HoleReader> = HashMap::new();
    let mut samples = Samples::new(candidates.len());
    let mut run: Option<Run> = None;
    let (mut rows, mut skipped, mut orphan_rows) = (0usize, 0usize, 0usize);
    let mut orphans = HashSet::new();
    let mut last_progress = 0u64;
    while records.next()? {
        let bytes = records.bytes_read();
        if bytes >= last_progress + PROGRESS_STRIDE {
            last_progress = bytes;
            progress(last_progress);
        }
        if records.is_blank() {
            continue;
        }
        rows += 1;
        if rows.is_multiple_of(CANCEL_CHECK_ROWS) && cancelled() {
            return Err(CsvDrillError::Cancelled);
        }
        let (dhid, depth) = match gate(&records, name, width, dhid_column, depth_column) {
            Ok(gate) => gate,
            Err(reason) => {
                skipped += 1;
                if skipped <= SKIP_REPORT_LIMIT {
                    userspace_warn!("{}", tr!("csv-drill-hole-skipped-row-reason", reason = reason.to_string()));
                }
                continue;
            }
        };
        if run.as_ref().is_none_or(|run| run.dhid != dhid) {
            if let Some(ended) = run.take() {
                end_run(ended, &mut samples, &mut readers, &candidates);
            }
            let orphan = !known.contains(dhid.as_ref());
            if orphan && !orphans.contains(dhid.as_ref()) {
                orphans.insert(dhid.clone().into_owned());
            }
            run = Some(Run { dhid: dhid.into_owned(), orphan });
        }
        if run.as_ref().is_some_and(|run| run.orphan) {
            orphan_rows += 1;
            continue;
        }
        samples.depths.push(depth);
        for (slot, &index) in columns.iter().enumerate() {
            let cell = records.cell(index);
            let value = match kinds[index] {
                Some(kind) => {
                    let value = cell_number(cell);
                    // A negative is no reading and no vote.
                    if kind != LogKind::Gamma
                        && let Some(value) = value.filter(|value| *value >= 0.0)
                    {
                        votes[kind.index()][density_side(value)] += 1;
                    }
                    value.filter(|value| is_reading(Some(kind), *value)).unwrap_or(f64::NAN)
                }
                None => {
                    if looks_numeric(cell) {
                        numbers[index] += 1;
                    } else if !cell.trim_ascii().is_empty() {
                        texts[index] += 1;
                    }
                    if could_be_number(cell) { reading(None, cell) } else { f64::NAN }
                }
            };
            samples.values[slot].push(value);
        }
    }
    if let Some(ended) = run.take() {
        end_run(ended, &mut samples, &mut readers, &candidates);
    }
    progress(records.bytes_read());

    if skipped > SKIP_REPORT_LIMIT {
        userspace_warn!(
            "{}",
            tr!(
                "csv-geophysics-count-rows-were-skipped-total",
                count = skipped.to_string(),
                file = name.to_owned().to_string()
            )
        );
    }
    // Most of a file failing is a mapping mistake, not dirty data.
    if rows > 0 && skipped * 2 > rows {
        return Err(CsvDrillError::Invalid(tr!(
            "csv-geophysics-rows-skipped",
            file = name.to_owned().to_string(),
            skipped = skipped.to_string(),
            rows = rows.to_string()
        )));
    }
    // Which candidates are curves; a left-out density curve counts as one
    // for the file having a curve, but its readings are dropped.
    let mut left_out = Vec::new();
    let mut kept = vec![false; columns.len()];
    let mut any_curve = false;
    for (slot, &index) in columns.iter().enumerate() {
        match kinds[index] {
            Some(kind) => {
                any_curve = true;
                match unit_side(votes[kind.index()]) {
                    Some(side) => left_out.push((headers[index].clone(), side)),
                    None => kept[slot] = true,
                }
            }
            None if numbers[index] > texts[index] => {
                any_curve = true;
                kept[slot] = true;
            }
            None => {}
        }
    }
    if !any_curve {
        return Err(CsvDrillError::Invalid(tr!("csv-geophysics-file-has-no-curve-no", file = name.to_owned().to_string())));
    }
    // Two kindless columns that fold to one key would read as one curve.
    let kindless = candidates
        .iter()
        .zip(&kept)
        .filter(|(candidate, kept)| **kept && candidate.kind.is_none())
        .map(|(candidate, _)| candidate.header.as_str())
        .collect::<Vec<_>>();
    for (at, first) in kindless.iter().enumerate() {
        if let Some(second) = kindless[at + 1..].iter().find(|second| same_curve(first, second)) {
            return Err(CsvDrillError::Invalid(tr!(
                "csv-geophysics-file-has-two-curves-one-name",
                file = name.to_owned().to_string(),
                first = first.to_string(),
                second = second.to_string()
            )));
        }
    }
    if readers.is_empty() {
        return Err(CsvDrillError::Invalid(tr!(
            "csv-geophysics-file-has-no-rows-known-holes",
            file = name.to_owned().to_string()
        )));
    }
    let curves = candidates
        .iter()
        .zip(&kept)
        .filter(|(_, kept)| **kept)
        .map(|(candidate, _)| candidate.header.clone())
        .collect();
    let curve_names = kindless.iter().map(|header| header.to_string()).collect();
    let mut split = Vec::new();
    let mut holes = Vec::with_capacity(readers.len());
    for (dhid, mut reader) in readers {
        reader.join_pending();
        if reader.runs > 1 {
            split.push(dhid.clone());
        }
        let mut curves = reader.curves.into_iter().zip(&kept).filter(|(_, kept)| **kept).map(|(curve, _)| curve).collect::<Vec<_>>();
        report_notes(&dhid, &mut curves);
        holes.push((dhid, curves));
    }
    split.sort_unstable();
    let mut orphans = orphans.into_iter().collect::<Vec<_>>();
    orphans.sort_unstable();
    let report = ReadReport {
        rows,
        skipped,
        orphan_rows,
        orphans,
        split,
        left_out,
        holes: holes.len(),
        curves,
    };
    Ok(ReadFile { holes, curve_names, report })
}

/// Which side of the plausible g/cc range a density reading lies.
fn density_side(value: f64) -> usize {
    if value < *PLAUSIBLE_DENSITY.start() {
        0
    } else if value > *PLAUSIBLE_DENSITY.end() {
        2
    } else {
        1
    }
}

/// Where most of a density curve's readings lie, when that is outside the
/// plausible range. Units are the exporting database's to set, so such a
/// curve is left out rather than converted.
fn unit_side([below, within, above]: [usize; 3]) -> Option<String> {
    let total = below + within + above;
    if below * 2 > total {
        Some(tr!("csv-geophysics-below-0-5"))
    } else if above * 2 > total {
        Some(tr!("csv-geophysics-above-5"))
    } else {
        None
    }
}

/// Whether a cell reads as a number, judged by its bytes alone: cheap
/// enough for every cell of a file of billions.
fn looks_numeric(cell: &[u8]) -> bool {
    let cell = cell.trim_ascii();
    cell.iter().any(u8::is_ascii_digit) && cell.iter().all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'+' | b'e' | b'E'))
}

/// Whether a cell could read as a number: a digit, and only bytes a number
/// or the space around one is written with. Spares text a failed parse.
fn could_be_number(cell: &[u8]) -> bool {
    cell.iter()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'+' | b'e' | b'E' | b'\x0B') || byte.is_ascii_whitespace() || !byte.is_ascii())
        && cell.iter().any(u8::is_ascii_digit)
}

/// A curve cell as a reading, or NaN where it holds none.
fn reading(kind: Option<LogKind>, cell: &[u8]) -> f64 {
    cell_number(cell).filter(|value| is_reading(kind, *value)).unwrap_or(f64::NAN)
}

/// Whether a number in a curve's cell is a reading. A drawn curve holds
/// none outside what its trace can store.
fn is_reading(kind: Option<LogKind>, value: f64) -> bool {
    match kind {
        Some(kind) => (0.0..=kind.max_value()).contains(&value),
        None => !NO_READING.contains(&value),
    }
}

/// The samples of one run of rows, a column per candidate curve.
struct Samples {
    depths: Vec<f64>,
    values: Vec<Vec<f64>>,
}

impl Samples {
    fn new(curves: usize) -> Self {
        Self {
            depths: Vec::new(),
            values: vec![Vec::new(); curves],
        }
    }

    fn bytes(&self) -> usize {
        (self.depths.capacity() + self.values.iter().map(Vec::capacity).sum::<usize>()) * size_of::<f64>()
    }

    fn clear(&mut self) {
        self.depths.clear();
        self.values.iter_mut().for_each(Vec::clear);
    }

    /// Move `other`'s rows onto the end. Both come from one file, so they
    /// carry the same curves.
    fn append(&mut self, other: &mut Samples) {
        self.depths.append(&mut other.depths);
        for (values, others) in self.values.iter_mut().zip(other.values.iter_mut()) {
            values.append(others);
        }
    }
}

/// Rows back for a curve the hole holds, waiting to be joined, and each
/// run's row count in the order the runs arrived.
struct Waiting {
    samples: Samples,
    runs: Vec<usize>,
}

/// One curve as the hole's files carry it: a drawn curve is one whichever
/// column holds it, any other is one per header.
#[derive(PartialEq)]
enum CurveKey {
    Kind(LogKind),
    Header(String),
}

/// Reads one hole's runs of a file into traces, merging each run as it ends.
/// It holds a curve per candidate column; the file's end says which to keep.
struct HoleReader {
    curves: Vec<Curve>,
    /// Runs the file had for the hole.
    runs: usize,
    pending: Option<Waiting>,
}

/// One curve of the hole, its trace so far and the buffers it is settled
/// in. Curves settle apart from each other, so they settle in parallel.
struct Curve {
    key: CurveKey,
    kind: Option<LogKind>,
    /// The header the curve is read from in the file being read.
    label: String,
    built: Option<LogTrace>,
    /// Readings from the runs being settled.
    readings: Vec<(f64, f64)>,
    /// One run's readings, checked before they join `readings`.
    run_readings: Vec<(f64, f64)>,
    /// Depths, as bits, an earlier run of the batch already read.
    covered: BTreeSet<u64>,
    /// The held trace's samples and new readings, joined.
    joined: Vec<(f64, f64)>,
    /// Why runs could not be made a trace, with the header they were read
    /// from at the time: `label` moves on to a later file, so a note keeps
    /// its own.
    notes: Vec<(String, TraceError)>,
}

impl HoleReader {
    fn new(candidates: &[Candidate]) -> Self {
        let curves = candidates
            .iter()
            .map(|candidate| Curve {
                key: curve_key(candidate.kind, &candidate.header),
                kind: candidate.kind,
                label: candidate.header.clone(),
                built: None,
                readings: Vec::new(),
                run_readings: Vec::new(),
                covered: BTreeSet::new(),
                joined: Vec::new(),
                notes: Vec::new(),
            })
            .collect();
        Self { curves, runs: 0, pending: None }
    }

    /// Close a run, whose rows `samples` holds, and empty `samples`. The
    /// hole's first run of a curve becomes its trace now; a run back for a
    /// curve the hole holds waits with any others it came back with, and
    /// they join the traces as a batch.
    fn end_run(&mut self, samples: &mut Samples) {
        let rows = samples.depths.len();
        self.runs += 1;
        if self.returning(samples) {
            let curves = self.curves.len();
            let waiting = self.pending.get_or_insert_with(|| Waiting {
                samples: Samples::new(curves),
                runs: Vec::new(),
            });
            waiting.samples.append(samples);
            waiting.runs.push(rows);
            let (waiting_rows, waiting_bytes) = (waiting.samples.depths.len(), waiting.samples.bytes());
            if waiting_rows >= REJOIN_BATCH_ROWS.max(self.held_samples()) || waiting_bytes > WAITING_BYTES_LIMIT {
                self.join_pending();
            }
        } else {
            self.settle_samples(samples, &[rows]);
        }
        samples.clear();
    }

    /// Whether a run is back for a curve the hole already holds, or rows
    /// are waiting, which the run must not overtake.
    fn returning(&self, samples: &Samples) -> bool {
        self.pending.is_some()
            || self
                .curves
                .iter()
                .zip(&samples.values)
                .any(|(curve, values)| curve.built.is_some() && values.iter().any(|value| value.is_finite()))
    }

    /// Samples in the hole's longest trace.
    fn held_samples(&self) -> usize {
        self.curves.iter().filter_map(|curve| curve.built.as_ref()).map(LogTrace::len).max().unwrap_or(0)
    }

    fn join_pending(&mut self) {
        if let Some(waiting) = self.pending.take() {
            self.settle_samples(&waiting.samples, &waiting.runs);
        }
    }

    /// Settle each curve `samples` read into the hole's traces, taking the
    /// runs, of `runs` rows each, in the order they arrived.
    fn settle_samples(&mut self, samples: &Samples, runs: &[usize]) {
        let settle = |(curve, values): (&mut Curve, &Vec<f64>)| {
            if !values.is_empty() {
                curve.settle(&samples.depths, values, runs);
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        self.curves.par_iter_mut().zip(samples.values.par_iter()).for_each(settle);
        #[cfg(target_arch = "wasm32")]
        self.curves.iter_mut().zip(samples.values.iter()).for_each(settle);
    }
}

impl Curve {
    /// Settle this curve's `values` from runs of `runs` rows each. Readings
    /// held win: each run adds only depths with no reading within half a
    /// step, from the trace or from an earlier run. That extends a trace,
    /// fills its gaps and leaves a repeat pass out, two passes never
    /// interleave, and the result does not depend on where a batch ends.
    fn settle(&mut self, depths: &[f64], values: &[f64], runs: &[usize]) {
        self.readings.clear();
        self.covered.clear();
        let held = self.built.as_ref();
        // Half the held trace's step counts as one depth; with no step to go
        // by, the first run to have one sets it.
        let mut step = held.filter(|trace| trace.len() > 1).map(LogTrace::step);
        let mut start = 0;
        for (index, &rows) in runs.iter().enumerate() {
            let run = start..start + rows;
            start += rows;
            self.run_readings.clear();
            self.run_readings
                .extend(depths[run.clone()].iter().copied().zip(values[run].iter().copied()).filter(|(_, value)| value.is_finite()));
            if self.run_readings.is_empty() {
                continue;
            }
            // A hole's first run has nothing to be checked against.
            if held.is_some() || !self.covered.is_empty() {
                let reach = step.map_or(SAME_DEPTH, |step| 0.5 * step + SAME_DEPTH);
                let covered = &self.covered;
                self.run_readings
                    .retain(|(depth, _)| !held.is_some_and(|trace| holds_reading(trace, *depth)) && !covers(covered, *depth, reach));
            }
            // Only a later run of the batch is checked against this one.
            if index + 1 < runs.len() {
                // Stable, so at one depth the reading read first stays first.
                self.run_readings.sort_by(|a, b| a.0.total_cmp(&b.0));
                if step.is_none() && self.run_readings.len() > 1 {
                    step = median_spacing(&self.run_readings);
                }
                self.covered.extend(self.run_readings.iter().map(|(depth, _)| depth_key(*depth)));
            }
            self.readings.extend_from_slice(&self.run_readings);
        }
        self.covered.clear();
        if !self.readings.is_empty() {
            settle_depths(&mut self.readings);
            self.settle_trace();
        }
        // A hole's reader lives until the file ends, beside every other
        // hole's: what a settle worked in is let go, not kept for its next.
        self.readings = Vec::new();
        self.run_readings = Vec::new();
        self.joined = Vec::new();
    }

    /// Settle the checked readings, in `self.readings`, into the trace.
    fn settle_trace(&mut self) {
        let settled = match self.built.take() {
            None => build(self.kind, &self.readings)
                .map(|trace| trace.with_source(self.label.clone()))
                .map_err(|error| (None, error)),
            Some(held) => {
                // The held samples are read back off the stored grid, which
                // is lossless at an unchanged step: each is an exact multiple
                // of the curve's resolution at an exact grid depth, so it
                // quantises back to itself.
                self.joined.clear();
                self.joined.extend(
                    held.samples(held.start_depth(), held.end_depth())
                        .filter_map(|(depth, value)| value.map(|value| (depth, f64::from(value)))),
                );
                self.joined.extend_from_slice(&self.readings);
                settle_depths(&mut self.joined);
                let source = joined_label(held.source(), &self.label);
                build(self.kind, &self.joined).map(|trace| trace.with_source(source)).map_err(|error| (Some(held), error))
            }
        };
        self.built = match settled {
            Ok(trace) => Some(trace),
            Err((held, error)) => {
                self.notes.push((self.label.clone(), error));
                held
            }
        };
    }
}

fn curve_key(kind: Option<LogKind>, header: &str) -> CurveKey {
    kind.map_or_else(|| CurveKey::Header(crate::model::geophysics::curve_key(header)), CurveKey::Kind)
}

/// A row's hole id and depth, or the reason it is refused.
fn gate<'r, R: BufRead>(records: &'r Records<R>, file: &str, width: usize, dhid_column: usize, depth_column: usize) -> Result<(Cow<'r, str>, f64), String> {
    // Named only when refused: a file of a hundred million rows would pay
    // for the text on every one.
    let row = || records.record_number().to_string();
    if records.len() != width {
        return Err(tr!(
            "csv-geophysics-row-column-count",
            file = file.to_owned().to_string(),
            row = row().to_string(),
            found = records.len().to_string(),
            expected = width.to_string()
        ));
    }
    let dhid = match cell_text(records.cell(dhid_column)) {
        Cow::Borrowed(text) => Cow::Borrowed(text.trim()),
        Cow::Owned(text) => Cow::Owned(text.trim().to_owned()),
    };
    if dhid.is_empty() {
        return Err(tr!("csv-geophysics-row-blank-hole-id", file = file.to_owned().to_string(), row = row().to_string()));
    }
    match cell_number(records.cell(depth_column)) {
        None => Err(tr!("csv-geophysics-row-no-depth", file = file.to_owned().to_string(), row = row().to_string())),
        Some(depth) if depth < 0.0 => Err(tr!("csv-geophysics-row-negative-depth", file = file.to_owned().to_string(), row = row().to_string())),
        Some(depth) => Ok((dhid, depth)),
    }
}

/// A trace from readings.
fn build(kind: Option<LogKind>, readings: &[(f64, f64)]) -> Result<LogTrace, TraceError> {
    let (depths, values): (Vec<f64>, Vec<f64>) = readings.iter().copied().unzip();
    LogTrace::from_samples(kind, &depths, &values)
}

/// Whether `trace` has a reading within half a step of `depth`. A trace of
/// one sample has no step to speak of, so only its own depth counts.
fn holds_reading(trace: &LogTrace, depth: f64) -> bool {
    let (start, step, count) = (trace.start_depth(), trace.step(), trace.len());
    let reach = if count > 1 { 0.5 * step + SAME_DEPTH } else { SAME_DEPTH };
    if depth < start - reach || depth > trace.end_depth() + reach {
        return false;
    }
    let at = ((depth - start) / step).max(0.0);
    [at.floor(), at.ceil()]
        .into_iter()
        .map(|index| (index as usize).min(count - 1))
        .any(|index| (start + index as f64 * step - depth).abs() <= reach && trace.sample(index).is_some())
}

/// A depth as an ordered set key. Depths are never negative, and a
/// non-negative float's bits sort as the float does.
fn depth_key(depth: f64) -> u64 {
    depth.abs().to_bits()
}

/// Whether `covered` holds a depth within `reach` of `depth`.
fn covers(covered: &BTreeSet<u64>, depth: f64, reach: f64) -> bool {
    let (low, high) = ((depth - reach).max(0.0), depth + reach);
    covered.range(depth_key(low)..=depth_key(high)).next().is_some()
}

/// The median spacing of readings sorted by depth, if any is positive.
fn median_spacing(readings: &[(f64, f64)]) -> Option<f64> {
    let mut spacing = readings.windows(2).map(|pair| pair[1].0 - pair[0].0).filter(|gap| *gap > SAME_DEPTH).collect::<Vec<_>>();
    if spacing.is_empty() {
        return None;
    }
    let middle = spacing.len() / 2;
    Some(*spacing.select_nth_unstable_by(middle, f64::total_cmp).1)
}

/// The column a joined trace names: both, where two files named it apart.
fn joined_label(held: &str, new: &str) -> String {
    if held.is_empty() || held.split(", ").any(|part| part == new) {
        new.to_owned()
    } else {
        format!("{held}, {new}")
    }
}

/// Sort readings by depth and fold those at one depth into the first.
fn settle_depths(rows: &mut Vec<(f64, f64)>) {
    if !rows.is_sorted_by(|a, b| a.0 <= b.0) {
        // Stable, so the reading read first stays first.
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    rows.dedup_by(|later, earlier| later.0 - earlier.0 <= SAME_DEPTH);
}

/// A cell's text. Bytes that are not UTF-8 are repaired as the table reader
/// repairs them, so a damaged hole id reads the same in every file.
pub(super) fn cell_text(cell: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(cell) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => Cow::Owned(
            csv_drill_hole::repair_utf8(cell, cell.len())
                .and_then(|(bytes, _)| String::from_utf8(bytes).ok())
                .unwrap_or_default(),
        ),
    }
}

fn cell_number(cell: &[u8]) -> Option<f64> {
    plain_decimal(cell.trim_ascii()).or_else(|| std::str::from_utf8(cell).ok().and_then(csv_drill_hole::finite_number))
}

/// Powers of ten a double holds exactly.
const EXACT_POWERS_OF_TEN: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// A cell like `-12.345`, read without the general parser, which is most
/// of the cost of a hole's rows. Its digits and its power of ten are both
/// exact as doubles, so one division rounds as `str::parse` rounds (the
/// fast path in Clinger, "How to Read Floating Point Numbers Accurately",
/// 1990). Anything else is left to the general parser.
fn plain_decimal(cell: &[u8]) -> Option<f64> {
    let (negative, digits) = match cell.split_first()? {
        (b'-', rest) => (true, rest),
        (b'+', rest) => (false, rest),
        _ => (false, cell),
    };
    let (mut mantissa, mut count, mut decimals, mut point) = (0u64, 0usize, 0usize, false);
    for &byte in digits {
        match byte {
            b'0'..=b'9' if count < 19 => {
                mantissa = mantissa * 10 + u64::from(byte - b'0');
                count += 1;
                decimals += usize::from(point);
            }
            b'.' if !point => point = true,
            _ => return None,
        }
    }
    if count == 0 || mantissa > 1 << 53 {
        return None;
    }
    let value = mantissa as f64 / EXACT_POWERS_OF_TEN.get(decimals)?;
    Some(if negative { -value } else { value })
}

fn trace_error(error: &TraceError) -> String {
    match error {
        TraceError::NoSamples => tr!("csv-geophysics-no-readings"),
        TraceError::BadStep => tr!("csv-geophysics-no-usable-depth-step"),
        TraceError::SpanTooLong { rows, requested } => tr!("csv-geophysics-rows-readings-would-need-samples", rows = rows.to_string(), samples = requested.to_string()),
    }
}

/// `a, b, c (+N more)` from a list of hole ids.
fn hole_list<'h>(holes: impl ExactSizeIterator<Item = &'h str>) -> String {
    let total = holes.len();
    let mut text = holes.take(HOLE_LIST_LIMIT).collect::<Vec<_>>().join(", ");
    if total > HOLE_LIST_LIMIT {
        text.push_str(&format!(" {}", tr!("csv-geophysics-count-more", count = (total - HOLE_LIST_LIMIT).to_string())));
    }
    text
}

/// CSV records read one at a time from a byte stream, as the table reader
/// reads them: a quote opens a cell only at its start, a doubled quote in
/// one is a quote, and a CR outside quotes is dropped. A cell is a slice of
/// the line read, or of an unquoted copy when the record has quotes in it.
pub(super) struct Records<R> {
    reader: R,
    /// The record's bytes so far; more than one line when a quoted cell
    /// runs over a line break.
    line: Vec<u8>,
    unquoted: Vec<u8>,
    cells: Vec<Range<usize>>,
    /// The record has quotes, so its cells index `unquoted`.
    quoted: bool,
    /// Bytes of `line` scanned: a record continued over a line break is
    /// scanned on from here, not from its start.
    scanned: usize,
    /// Inside a quoted cell at `scanned`.
    open: bool,
    /// Start in `unquoted` of the cell being scanned.
    cell_start: usize,
    bytes: u64,
    record: usize,
}

impl<R: BufRead> Records<R> {
    pub(super) fn new(mut reader: R) -> Result<Self, CsvDrillError> {
        // Wide text is refused by name, as the table files are.
        let head = reader.fill_buf()?;
        csv_drill_hole::check_encoding(head)?;
        Ok(Self {
            reader,
            line: Vec::new(),
            unquoted: Vec::new(),
            cells: Vec::new(),
            quoted: false,
            scanned: 0,
            open: false,
            cell_start: 0,
            bytes: 0,
            record: 0,
        })
    }

    /// Read the next record; false at the end of the stream.
    pub(super) fn next(&mut self) -> Result<bool, CsvDrillError> {
        self.line.clear();
        self.unquoted.clear();
        self.cells.clear();
        self.quoted = false;
        self.scanned = 0;
        self.open = false;
        self.cell_start = 0;
        loop {
            let read = self.read_line()?;
            self.bytes += read as u64;
            if read == 0 && self.line.is_empty() {
                return Ok(false);
            }
            if self.record == 0 && self.scanned == 0 && self.line.starts_with(&[0xEF, 0xBB, 0xBF]) {
                self.line.drain(..3);
            }
            if self.scan(read == 0) {
                self.record += 1;
                return Ok(true);
            }
            // A quoted cell runs on over the line break.
            if read == 0 {
                return Err(CsvDrillError::Invalid(tr!("csv-geophysics-csv-has-unterminated-quoted-field")));
            }
        }
    }

    /// Append one line, through its line break, to the record; the bytes
    /// read, none at the end of the stream. A record past
    /// [`MAX_RECORD_BYTES`] is refused as it grows.
    fn read_line(&mut self) -> Result<usize, CsvDrillError> {
        let mut read = 0;
        loop {
            let available = match self.reader.fill_buf() {
                Ok(available) => available,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            if available.is_empty() {
                return Ok(read);
            }
            let (take, ended) = match available.iter().position(|byte| *byte == b'\n') {
                Some(at) => (at + 1, true),
                None => (available.len(), false),
            };
            if self.line.len() + take > MAX_RECORD_BYTES {
                return Err(CsvDrillError::Invalid(tr!(
                    "csv-geophysics-csv-has-record-longer-than",
                    limit = (MAX_RECORD_BYTES / (1024 * 1024)).to_string()
                )));
            }
            self.line.extend_from_slice(&available[..take]);
            self.reader.consume(take);
            read += take;
            if ended {
                return Ok(read);
            }
        }
    }

    /// Scan on from `scanned`; true once the record is complete, false if a
    /// quoted cell is still open where the bytes read so far end.
    fn scan(&mut self, at_end: bool) -> bool {
        if !self.quoted {
            // Only a record's first line gets here: a record runs on only
            // from inside quotes. Without a quote its cells are the line's.
            if !self.line.contains(&b'"') {
                let mut end = self.line.len();
                if self.line[..end].ends_with(b"\n") {
                    end -= 1;
                }
                if self.line[..end].ends_with(b"\r") {
                    end -= 1;
                }
                let mut start = 0;
                for (index, byte) in self.line[..end].iter().enumerate() {
                    if *byte == b',' {
                        self.cells.push(start..index);
                        start = index + 1;
                    }
                }
                self.cells.push(start..end);
                return true;
            }
            self.quoted = true;
        }
        let line = &self.line;
        let mut index = self.scanned;
        while index < line.len() {
            let byte = line[index];
            if self.open {
                if byte == b'"' {
                    if line.get(index + 1) == Some(&b'"') {
                        self.unquoted.push(b'"');
                        index += 1;
                    } else {
                        self.open = false;
                    }
                } else {
                    self.unquoted.push(byte);
                }
            } else {
                match byte {
                    b'"' if self.unquoted.len() == self.cell_start => self.open = true,
                    b',' => {
                        self.cells.push(self.cell_start..self.unquoted.len());
                        self.cell_start = self.unquoted.len();
                    }
                    b'\n' => {
                        self.cells.push(self.cell_start..self.unquoted.len());
                        self.scanned = index + 1;
                        return true;
                    }
                    b'\r' => {}
                    _ => self.unquoted.push(byte),
                }
            }
            index += 1;
        }
        self.scanned = index;
        if at_end && !self.open {
            self.cells.push(self.cell_start..self.unquoted.len());
            return true;
        }
        false
    }

    pub(super) fn len(&self) -> usize {
        self.cells.len()
    }

    pub(super) fn cell(&self, index: usize) -> &[u8] {
        let range = self.cells[index].clone();
        if self.quoted { &self.unquoted[range] } else { &self.line[range] }
    }

    fn is_blank(&self) -> bool {
        (0..self.len()).all(|index| self.cell(index).trim_ascii().is_empty())
    }

    /// The record's row number as a spreadsheet shows it, the header being 1.
    fn record_number(&self) -> usize {
        self.record
    }

    fn bytes_read(&self) -> u64 {
        self.bytes
    }
}
