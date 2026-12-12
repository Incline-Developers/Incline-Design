//! The lattice a surface grid is held on: nodes at whole multiples of the
//! spacing in project coordinates, kept row by row as runs of the columns a
//! build needs, so memory follows those nodes rather than the box. A long
//! thin extent on the diagonal costs nothing for the empty box around it.
//! No count of nodes is refused for being large: only a grid the lattice
//! cannot number, or the memory cannot hold, is.
//!
//! Snapped so, any two grids at one spacing share their common nodes
//! exactly, to the bit.

use anyhow::{Context, Result};
use glam::DVec2;
use rayon::prelude::*;

use crate::{app::jobs::CancelFlag, i18n::tr, model::progress::Phase};

/// Nodes between cancellation checks and progress reports.
const PROGRESS_STRIDE: usize = 4096;

/// The box of lattice nodes covering an extent, snapped to multiples of the
/// spacing in project coordinates. It holds no nodes; only its sides are
/// limited, so that every column and row index, and the run ends and cell
/// corners made from them, fit in 32 bits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LatticeBox {
    spacing: f64,
    first: [i64; 2],
    columns: usize,
    rows: usize,
}

impl LatticeBox {
    /// The smallest box covering `lower..=upper`, its node indices kept to
    /// integers an f64 holds exactly.
    pub(crate) fn covering(lower: DVec2, upper: DVec2, spacing: f64) -> Result<Self> {
        if !lower.is_finite() || !upper.is_finite() || lower.cmpgt(upper).any() {
            anyhow::bail!("{}", tr!("cmd-reference-surface-grid-extent-not-finite"));
        }
        if !spacing.is_finite() || spacing <= 0.0 {
            anyhow::bail!("{}", tr!("cmd-reference-surface-grid-spacing-not-positive"));
        }
        let first = (lower / spacing).floor();
        let last = (upper / spacing).ceil();
        // Node indices must stay integers that f64 holds exactly.
        const INDEX_LIMIT: f64 = 4.0e15;
        if first.abs().max_element() > INDEX_LIMIT || last.abs().max_element() > INDEX_LIMIT {
            anyhow::bail!("{}", tr!("cmd-reference-surface-grid-extent-too-far", spacing = spacing.to_string()));
        }
        let columns = last.x - first.x + 1.0;
        let rows = last.y - first.y + 1.0;
        // A run's end is one past its last column and a kept cell's far
        // corner two, so a side stops two short of what 32 bits number. Not a
        // count to refuse: no memory holds a side this long.
        const SIDE_LIMIT: f64 = (u32::MAX - 2) as f64;
        let too_many = || anyhow::anyhow!("{}", tr!("cmd-reference-surface-no-memory-grid-nodes", count = (columns * rows).to_string()));
        if columns.max(rows) > SIDE_LIMIT {
            return Err(too_many());
        }
        // Whole numbers within the limit, so the casts lose nothing.
        let side = |count: f64| usize::try_from(count as u64).map_err(|_| too_many());
        Ok(Self {
            spacing,
            first: [first.x as i64, first.y as i64],
            columns: side(columns)?,
            rows: side(rows)?,
        })
    }

    pub(crate) fn spacing(&self) -> f64 {
        self.spacing
    }

    /// Lattice index of the first node; the node itself is index x spacing.
    pub(crate) fn first(&self) -> [i64; 2] {
        self.first
    }

    pub(crate) fn columns(&self) -> usize {
        self.columns
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    pub(crate) fn node(&self, column: usize, row: usize) -> DVec2 {
        DVec2::new((self.first[0] + column as i64) as f64 * self.spacing, (self.first[1] + row as i64) as f64 * self.spacing)
    }

    /// The column and row of the node at exactly `at`, if the box has one.
    pub(crate) fn node_at(&self, at: DVec2) -> Option<(usize, usize)> {
        let column = usize::try_from(((at.x / self.spacing).round() as i64).checked_sub(self.first[0])?).ok()?;
        let row = usize::try_from(((at.y / self.spacing).round() as i64).checked_sub(self.first[1])?).ok()?;
        (column < self.columns && row < self.rows && self.node(column, row) == at).then_some((column, row))
    }
}

/// Runs of columns, row by row: each run is the columns from its first up
/// to but not including its second, ascending and apart within a row.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RowRuns {
    /// Where each row's runs start in `runs`, one more than the rows.
    starts: Vec<usize>,
    runs: Vec<[u32; 2]>,
}

impl RowRuns {
    /// The runs `runs_of` gives each of `rows` rows, rows worked in
    /// parallel and joined in row order, so the result does not depend on
    /// the thread count.
    pub(crate) fn collect(rows: usize, cancel: &CancelFlag, runs_of: impl Fn(usize, &mut Vec<[u32; 2]>) -> Result<()> + Sync) -> Result<Self> {
        let task_count = rayon::current_num_threads().saturating_mul(4).max(1);
        let chunk = rows.div_ceil(task_count).max(1);
        let pieces = (0..rows.div_ceil(chunk))
            .into_par_iter()
            .map(|piece| -> Result<(Vec<usize>, Vec<[u32; 2]>)> {
                let rows = piece * chunk..rows.min((piece + 1) * chunk);
                let mut counts = Vec::new();
                counts.try_reserve_exact(rows.len()).with_context(|| tr!("cmd-reference-surface-no-memory-grid-rows"))?;
                let mut runs = Vec::new();
                for row in rows {
                    if cancel.is_cancelled() {
                        anyhow::bail!(crate::app::jobs::Cancelled);
                    }
                    let before = runs.len();
                    runs_of(row, &mut runs)?;
                    counts.push(runs.len() - before);
                }
                Ok((counts, runs))
            })
            .collect::<Result<Vec<_>>>()?;
        let total = pieces.iter().map(|(_, runs)| runs.len()).sum();
        let mut starts = Vec::new();
        starts.try_reserve_exact(rows + 1).with_context(|| tr!("cmd-reference-surface-no-memory-grid-rows"))?;
        let mut runs = Vec::new();
        runs.try_reserve_exact(total).with_context(|| tr!("cmd-reference-surface-no-memory-grid-rows"))?;
        starts.push(0);
        for (counts, piece) in pieces {
            for count in counts {
                starts.push(starts[starts.len() - 1] + count);
            }
            runs.extend_from_slice(&piece);
        }
        Ok(Self { starts, runs })
    }

    pub(crate) fn rows(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    /// The runs of one row; none past the last row.
    pub(crate) fn row(&self, row: usize) -> &[[u32; 2]] {
        match (self.starts.get(row), self.starts.get(row + 1)) {
            (Some(&start), Some(&end)) => &self.runs[start..end],
            _ => &[],
        }
    }
}

/// The nodes of a [`LatticeBox`] a build needs, held as runs of columns row
/// by row and numbered in row order from the lowest y, then by column: the
/// order of the box's own nodes with the rest left out.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpanLattice {
    bounds: LatticeBox,
    runs: RowRuns,
    /// The number of the first node of each run.
    run_starts: Vec<usize>,
    count: usize,
}

impl SpanLattice {
    /// The nodes of `runs` in `bounds`, one row of runs per row of nodes.
    /// Refuses, before anything the size of the nodes is allocated, runs out
    /// of order, and a count of nodes that `usize` cannot hold (the heights
    /// would not fit in memory either); no other count.
    pub(crate) fn new(bounds: LatticeBox, runs: RowRuns) -> Result<Self> {
        if runs.rows() != bounds.rows {
            anyhow::bail!("{}", tr!("cmd-reference-surface-grid-runs-mismatch"));
        }
        let mut count = 0u128;
        for row in 0..runs.rows() {
            let mut end = 0;
            for (index, &[start, stop]) in runs.row(row).iter().enumerate() {
                if start >= stop || (index > 0 && start <= end) || stop as usize > bounds.columns {
                    anyhow::bail!("{}", tr!("cmd-reference-surface-grid-runs-out-of-order", row = row.to_string()));
                }
                end = stop;
                count += u128::from(stop - start);
            }
        }
        let count = usize::try_from(count).map_err(|_| anyhow::anyhow!("{}", tr!("cmd-reference-surface-no-memory-grid-nodes", count = count.to_string())))?;
        let mut run_starts = Vec::new();
        run_starts
            .try_reserve_exact(runs.runs.len())
            .with_context(|| tr!("cmd-reference-surface-no-memory-grid-rows"))?;
        let mut next = 0;
        for &[start, stop] in &runs.runs {
            run_starts.push(next);
            next += (stop - start) as usize;
        }
        Ok(Self { bounds, runs, run_starts, count })
    }

    pub(crate) fn bounds(&self) -> &LatticeBox {
        &self.bounds
    }

    pub(crate) fn spacing(&self) -> f64 {
        self.bounds.spacing
    }

    pub(crate) fn node(&self, column: usize, row: usize) -> DVec2 {
        self.bounds.node(column, row)
    }

    /// The nodes the build needs.
    pub(crate) fn node_count(&self) -> usize {
        self.count
    }

    /// The number of the node at `column`, `row`, if the build needs it.
    pub(crate) fn index(&self, column: usize, row: usize) -> Option<usize> {
        let runs = self.runs.row(row);
        let found = runs.partition_point(|run| run[1] as usize <= column);
        let run = runs.get(found)?;
        let first = self.runs.starts[row] + found;
        (run[0] as usize <= column).then(|| self.run_starts[first] + column - run[0] as usize)
    }

    /// Every needed node's column and row, in their numbered order.
    pub(crate) fn columns_and_rows(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        (0..self.runs.rows()).flat_map(move |row| {
            self.runs
                .row(row)
                .iter()
                .flat_map(move |&[start, stop]| (start as usize..stop as usize).map(move |column| (column, row)))
        })
    }

    /// Every needed node's position, in their numbered order.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = DVec2> + '_ {
        self.columns_and_rows().map(|(column, row)| self.node(column, row))
    }

    /// `height` at every needed node `keep` accepts, in their numbered
    /// order; NaN at the rest. Nodes are independent, so they run in
    /// parallel and the result does not depend on the thread count or the
    /// order they finish in. Memory for the heights is reserved first.
    pub(crate) fn heights(&self, height: impl Fn(DVec2) -> f64 + Sync, keep: impl Fn(DVec2) -> bool + Sync, cancel: &CancelFlag, progress: &Phase) -> Result<Vec<f64>> {
        let count = self.count;
        let mut heights = Vec::new();
        heights
            .try_reserve_exact(count)
            .with_context(|| tr!("cmd-reference-surface-no-memory-grid-nodes", count = count.to_string()))?;
        heights.resize(count, f64::NAN);
        let task_count = rayon::current_num_threads().saturating_mul(4).max(1);
        let chunk_size = count.div_ceil(task_count).max(1);
        let evaluated = progress.counter(count);
        heights.par_chunks_mut(chunk_size).enumerate().try_for_each(|(chunk_index, chunk)| -> Result<()> {
            // The run holding the chunk's first node, then onward in order.
            let base = chunk_index * chunk_size;
            let mut run = self.run_starts.partition_point(|&start| start <= base) - 1;
            let mut row = self.runs.starts.partition_point(|&start| start <= run) - 1;
            let mut column = self.runs.runs[run][0] as usize + (base - self.run_starts[run]);
            for slice in chunk.chunks_mut(PROGRESS_STRIDE) {
                if cancel.is_cancelled() {
                    anyhow::bail!(crate::app::jobs::Cancelled);
                }
                for slot in slice.iter_mut() {
                    while column == self.runs.runs[run][1] as usize {
                        run += 1;
                        column = self.runs.runs[run][0] as usize;
                        while self.runs.starts[row + 1] <= run {
                            row += 1;
                        }
                    }
                    let node = self.node(column, row);
                    if keep(node) {
                        *slot = height(node);
                    }
                    column += 1;
                }
                evaluated.advance_by(slice.len());
            }
            Ok(())
        })?;
        progress.finish();
        Ok(heights)
    }
}
