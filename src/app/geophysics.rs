//! Downhole geophysics read into drill-hole datasets. A linked CSV is read in
//! whole on the job queue and kept with the dataset (see
//! [`crate::model::geophysics`]), so it is saved with the project and the
//! file is not needed again. The browser reads each picked file whole on the
//! page thread first, since a `web_sys::File` cannot leave it.

use std::{collections::HashSet, io::BufRead, sync::Arc};

use crate::{
    app::{
        App,
        jobs::{self, JobKey},
        memory::MemoryReservation,
    },
    i18n::tr,
    model::{
        Command,
        drill_hole::DrillHoleId,
        formats::{
            csv_drill_hole::CsvDrillError,
            csv_geophysics::{self, ColumnSource, GeophysicsFile},
        },
        geophysics::Geophysics,
    },
    userspace_warn,
};

/// Opens one file's reader, on the job's thread.
type OpenReader = Box<dyn FnOnce() -> Result<Box<dyn BufRead + Send>, CsvDrillError> + Send>;

/// A file waiting to be read in: its name, its size for progress, how to
/// open it, and the memory claimed for its bytes, let go once the read ends.
struct GeophysicsInput {
    name: String,
    size: u64,
    open: OpenReader,
    hold: Option<MemoryReservation>,
}

impl<'a> App<'a> {
    pub(super) fn drill_hole_name(&self, id: DrillHoleId) -> String {
        self.drill_holes.iter().find(|item| item.id == id).map(|item| item.name.clone()).unwrap_or_default()
    }

    /// The hole ids of a loaded dataset, which a file is read against.
    pub(super) fn known_holes(&self, id: DrillHoleId) -> Option<HashSet<String>> {
        let dataset = self.drill_holes.iter().find(|item| item.id == id && item.state.loaded)?;
        Some(dataset.dataset.holes.iter().map(|hole| hole.dhid.clone()).collect())
    }

    /// Keep `geophysics` as the dataset's readings, to be saved with it, in
    /// place of any it had, as one edit that can be undone. A read that kept
    /// nothing leaves the dataset as it was.
    fn keep_geophysics(&mut self, id: DrillHoleId, geophysics: Geophysics) {
        let Some(item) = self.drill_holes.iter().find(|item| item.id == id && item.state.loaded) else {
            return;
        };
        if geophysics.is_empty() {
            userspace_warn!("{}", tr!("geophysics-nothing-read-readings-kept", name = item.name.to_string()));
            return;
        }
        let before = item.dataset.geophysics.clone();
        self.execute_job_edit(Command::SetGeophysics {
            dataset: id,
            before,
            after: Some(Arc::new(geophysics)),
        });
        self.redraw_requested = true;
    }

    /// Read `inputs` into the dataset on the job queue, in order, replacing
    /// its readings. A new link cancels one still running. One of several
    /// files that cannot be opened is left out and the others are read.
    fn spawn_geophysics_read(&mut self, id: DrillHoleId, inputs: Vec<GeophysicsInput>) {
        if inputs.is_empty() {
            return;
        }
        let Some(known) = self.known_holes(id) else {
            userspace_warn!("{}", tr!("common-load-drillholes-before-linking-geophysics"));
            return;
        };
        self.cancel_jobs(|key| matches!(key, JobKey::Geophysics { dataset } if *dataset == id));
        let name = self.drill_hole_name(id);
        let label = tr!("geophysics-linking-geophysics-name", name = name.clone().to_string());
        let compute = move |cancel: &jobs::CancelFlag, progress: &crate::model::progress::Progress| -> anyhow::Result<Geophysics> {
            let total = inputs.iter().map(|input| input.size).sum::<u64>().max(1);
            let several = inputs.len() > 1;
            let mut files = Vec::with_capacity(inputs.len());
            let mut held = Vec::new();
            let mut failed = None;
            for input in inputs {
                held.extend(input.hold);
                match (input.open)() {
                    Ok(reader) => files.push(GeophysicsFile {
                        name: input.name,
                        columns: ColumnSource::Guessed,
                        input: reader,
                    }),
                    Err(CsvDrillError::Cancelled) => anyhow::bail!(jobs::Cancelled),
                    Err(error) if several => {
                        userspace_warn!("{}", tr!("common-file-was-left-out-downhole", file = input.name.to_string(), error = error.to_string()));
                        failed = Some(error);
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            if files.is_empty() {
                return Err(failed.map_or_else(|| anyhow::anyhow!(tr!("common-cancelled")), Into::into));
            }
            let read = csv_geophysics::read_files(files, &known, &|| cancel.is_cancelled(), &mut |bytes| {
                progress.set_fraction((bytes as f64 / total as f64) as f32)
            });
            drop(held);
            match read {
                Ok(geophysics) => Ok(geophysics),
                Err(CsvDrillError::Cancelled) => anyhow::bail!(jobs::Cancelled),
                Err(error) => Err(error.into()),
            }
        };
        let apply = move |app: &mut App<'a>, result: anyhow::Result<Geophysics>| match result {
            Ok(geophysics) => app.keep_geophysics(id, geophysics),
            Err(error) if jobs::is_cancelled(&error) => {}
            Err(error) => {
                userspace_warn!(
                    "{}",
                    tr!(
                        "geophysics-downhole-geophysics-name-could-not",
                        name = name.to_string(),
                        error = format!("{error:#}").to_string()
                    )
                );
            }
        };
        self.spawn_job_reporting_progress(label, vec![JobKey::DrillHole(id), JobKey::Geophysics { dataset: id }], compute, apply);
    }

    /// Read the files at `paths`, in that order, into a dataset in place of
    /// any readings it has. The files are opened on the job's thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn link_geophysics_paths(&mut self, id: DrillHoleId, paths: Vec<std::path::PathBuf>) {
        let inputs = paths
            .into_iter()
            .map(|path| {
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let size = std::fs::metadata(&path).map_or(0, |meta| meta.len());
                let file_name = name.clone();
                let open: OpenReader = Box::new(move || {
                    let file = std::fs::File::open(&path)
                        .map_err(|error| CsvDrillError::Invalid(tr!("geophysics-file-cannot-be-opened", file = file_name.to_string(), error = error.to_string())))?;
                    Ok(Box::new(std::io::BufReader::with_capacity(1024 * 1024, file)) as Box<dyn BufRead + Send>)
                });
                GeophysicsInput { name, size, open, hold: None }
            })
            .collect();
        self.spawn_geophysics_read(id, inputs);
    }

    /// Read the picked files into a dataset, each whole on the page thread,
    /// then on the job queue as the native link does.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn link_geophysics_files(&mut self, id: DrillHoleId, files: Vec<web_sys::File>) {
        let Some(proxy) = self.web_event_loop_proxy.clone() else { return };
        // What the handler logs joins the pick's own console row.
        let report = crate::logging::retain_current_report();
        wasm_bindgen_futures::spawn_local(async move {
            let mut read = Vec::with_capacity(files.len());
            for file in files {
                let name = file.name();
                read.push((name, crate::model::input::read_browser_file(file).await));
            }
            let _ = proxy.send_event(crate::app::AppEvent::GeophysicsFilesRead { dataset: id, files: read, report });
        });
    }

    /// Picked files, back from the page thread. One that could not be read
    /// is named and left out; the rest are read in.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn handle_geophysics_files_read(&mut self, id: DrillHoleId, files: Vec<(String, Result<crate::model::input::InputFile, String>)>) {
        let mut inputs = Vec::with_capacity(files.len());
        for (name, file) in files {
            match file {
                Ok(mut file) => {
                    let size = file.bytes.len() as u64;
                    let hold = file.reservation.take();
                    let bytes = std::mem::take(&mut file.bytes);
                    let open: OpenReader = Box::new(move || Ok(Box::new(std::io::Cursor::new(bytes)) as Box<dyn BufRead + Send>));
                    inputs.push(GeophysicsInput { name, size, open, hold });
                }
                Err(error) => userspace_warn!("{}", tr!("geophysics-web-could-not-read-name-error", name = name.to_string(), error = error.to_string())),
            }
        }
        self.spawn_geophysics_read(id, inputs);
    }
}
