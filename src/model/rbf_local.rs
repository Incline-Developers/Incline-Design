//! The local fit of the thin plate spline, for more points than one dense
//! system can take.
//!
//! A quadtree of square leaves covers the points' own box and a margin round
//! it, so the surface is a function of the points alone, never of the grid read
//! off it; a leaf splits while it holds more than [`PATCH_CAPACITY`] points, or
//! while the points inside its support (the leaf scaled by [`PATCH_OVERLAP`])
//! pass [`SPLIT_SUPPORT`]. Each leaf gets one patch: the exact dense spline of
//! [`GlobalSpline`] through the points strictly inside its support. Patches
//! blend by smooth weights that vanish at the support's edge, so a point is
//! only ever weighted by patches that hold it, and every patch passes through
//! it: the blend passes through every point. A patch whose points are thin
//! (nearly on one line) borrows points from beyond its support, which carry no
//! weight there, so a bowed string cannot pin a plane with a wild cross slope.
//!
//! Determinism does not depend on the thread count: patches fit in parallel
//! but each fit is single threaded, patches are collected in leaf order, and
//! a height sums its patches in ascending order, with only `+ - * /` and the
//! kernel's `libm` logarithm.

use anyhow::Result;
use glam::{DVec2, DVec3};
use rayon::prelude::*;

use crate::{
    app::jobs::{CancelFlag, Cancelled},
    model::{
        progress::{Phase, Progress},
        rbf::{GlobalSpline, MERGE_DISTANCE, canonical, refuse_collinear},
    },
};

/// Points a quadtree leaf holds before it splits.
const PATCH_CAPACITY: usize = 300;
/// A patch's support is its leaf scaled by this about the leaf's centre.
const PATCH_OVERLAP: f64 = 1.5;
/// Fewest points a patch fits; one with fewer, or on one line, grows its
/// support.
const PATCH_LEAST: usize = 20;
/// A leaf whose support holds more points than this splits again, even when
/// the leaf itself is under capacity, so no patch outgrows its neighbours'
/// reach into it.
const SPLIT_SUPPORT: usize = 4 * PATCH_CAPACITY;
/// Deepest the quadtree goes. A leaf there may hold more than
/// [`SPLIT_SUPPORT`] points in its support; its patch keeps them all, so
/// every point of the leaf stays inside its own patch's support.
const MAX_DEPTH: usize = 24;
/// A growing support is multiplied by this until it holds enough.
const GROWTH: f64 = 1.5;
/// The margin round the points' box, as a fraction of its larger side, that
/// the root square takes on each side. A fixed rule: it depends on the
/// points only. A query beyond it takes the nearest patch's height.
const ROOT_MARGIN: f64 = 0.1;
/// A patch is thin when the smaller principal spread of its points (the
/// standard deviation across their main direction) is under this fraction of
/// the support's half-width. Points spread evenly over the support have a
/// spread of 0.58 of the half-width, so only strings and tight clusters fall
/// under 1/20. A string alone fixes no surface across it: the thin plate
/// spline through it carries whatever cross slope its heights and its plan
/// bow imply (height bend over bow, huge for a nearly straight string), and
/// nothing in the patch pins it. Points from across the support do.
const LEAST_SPREAD: f64 = 0.05;

/// A leaf of the quadtree: the square about `centre`, `half` to a side's
/// middle.
#[derive(Clone, Copy, Debug)]
struct Leaf {
    centre: DVec2,
    half: f64,
}

/// One spline, weighted only strictly inside its square support.
#[derive(Debug)]
struct Patch {
    centre: DVec2,
    /// From the centre to the middle of a side of the support.
    half: f64,
    spline: GlobalSpline,
}

/// Patches blended into one surface.
#[derive(Debug)]
pub(crate) struct LocalSpline {
    patches: Vec<Patch>,
    root_min: DVec2,
    root_size: f64,
    /// Buckets along one side of the root square.
    side: usize,
    /// Bucket `b` lists `members[offsets[b]..offsets[b + 1]]`: the patches
    /// whose support meets it, in ascending order.
    offsets: Vec<usize>,
    members: Vec<u32>,
}

impl LocalSpline {
    /// Fits the patches over `points`, which must be merged, in canonical
    /// order (x, then y, then z), at least three and not on one line. The
    /// tree's root square is the points' box widened by [`ROOT_MARGIN`] of
    /// its larger side on each side, so the layout depends on the points
    /// only.
    pub(crate) fn fit(points: &[DVec3], cancel: &CancelFlag, progress: &Phase) -> Result<Self> {
        let mut low = DVec2::splat(f64::INFINITY);
        let mut high = DVec2::splat(f64::NEG_INFINITY);
        for point in points {
            low = low.min(point.truncate());
            high = high.max(point.truncate());
        }
        let root_size = ((high - low).max_element() * (1.0 + 2.0 * ROOT_MARGIN)).max(1.0);
        let low = (low + high) / 2.0 - DVec2::splat(root_size / 2.0);

        let mut tree = Quadtree {
            points,
            cancel,
            leaves: Vec::new(),
        };
        tree.split((0..points.len() as u32).collect(), low, root_size, 0)?;
        let leaves = tree.leaves;

        let counter = progress.counter(leaves.len());
        let patches = leaves
            .par_iter()
            .map(|leaf| -> Result<Patch> {
                let patch = fit_patch(points, *leaf, cancel)?;
                counter.advance_by(1);
                Ok(patch)
            })
            .collect::<Result<Vec<_>>>()?;
        progress.finish();

        let side = ((4.0 * patches.len() as f64).sqrt().ceil() as usize).max(1);
        let span = |patch: &Patch| {
            let first = patch.centre - DVec2::splat(patch.half);
            let last = patch.centre + DVec2::splat(patch.half);
            (
                cell(first.x, low.x, root_size, side)..=cell(last.x, low.x, root_size, side),
                cell(first.y, low.y, root_size, side)..=cell(last.y, low.y, root_size, side),
            )
        };
        let mut offsets = vec![0usize; side * side + 1];
        for patch in &patches {
            let (columns, rows) = span(patch);
            for row in rows {
                for column in columns.clone() {
                    offsets[row * side + column + 1] += 1;
                }
            }
        }
        for bucket in 0..side * side {
            offsets[bucket + 1] += offsets[bucket];
        }
        let mut members = vec![0u32; offsets[side * side]];
        let mut next = offsets.clone();
        for (number, patch) in patches.iter().enumerate() {
            let (columns, rows) = span(patch);
            for row in rows {
                for column in columns.clone() {
                    let bucket = row * side + column;
                    members[next[bucket]] = number as u32;
                    next[bucket] += 1;
                }
            }
        }
        Ok(Self {
            patches,
            root_min: low,
            root_size,
            side,
            offsets,
            members,
        })
    }

    pub(crate) fn patch_count(&self) -> usize {
        self.patches.len()
    }

    /// The height at `at`: the weighted mean of the patches whose support
    /// holds it, summed in ascending patch order. A query outside every
    /// support, which only happens outside the root square, takes the nearest
    /// patch's height, unweighted, so the answer is always finite.
    pub(crate) fn height(&self, at: DVec2) -> f64 {
        let (mut sum, mut total) = (0.0, 0.0);
        for &number in self.bucket(at) {
            let patch = &self.patches[number as usize];
            let t = (at - patch.centre) / patch.half;
            if t.x.abs() < 1.0 && t.y.abs() < 1.0 {
                let a = 1.0 - t.x * t.x;
                let b = 1.0 - t.y * t.y;
                let weight = a * a * a * (b * b * b);
                sum += weight * patch.spline.height(at);
                total += weight;
            }
        }
        if total > 0.0 { sum / total } else { self.nearest(at) }
    }

    /// The patches listed for the bucket holding `at`, the edge's own for a
    /// point outside the root square.
    fn bucket(&self, at: DVec2) -> &[u32] {
        let column = cell(at.x, self.root_min.x, self.root_size, self.side);
        let row = cell(at.y, self.root_min.y, self.root_size, self.side);
        let bucket = row * self.side + column;
        &self.members[self.offsets[bucket]..self.offsets[bucket + 1]]
    }

    /// The nearest leaf's patch at `at`, unweighted: the patch, among those
    /// of the bucket where `at` clamped into the root square falls, whose
    /// support holds that point nearest its centre (the first on a tie).
    fn nearest(&self, at: DVec2) -> f64 {
        let inside = at.clamp(self.root_min, self.root_min + DVec2::splat(self.root_size));
        let patch = self
            .bucket(inside)
            .iter()
            .map(|&number| &self.patches[number as usize])
            .map(|patch| {
                let t = (inside - patch.centre) / patch.half;
                (t.x.abs().max(t.y.abs()), patch)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(&self.patches[0], |(_, patch)| patch);
        patch.spline.height(at)
    }
}

/// The bucket along one axis holding `value`, edges clamped.
fn cell(value: f64, origin: f64, size: f64, side: usize) -> usize {
    let cell = ((value - origin) / size * side as f64).floor();
    if cell > 0.0 { (cell as usize).min(side - 1) } else { 0 }
}

/// Splits the root square into leaves.
struct Quadtree<'a> {
    points: &'a [DVec3],
    cancel: &'a CancelFlag,
    leaves: Vec<Leaf>,
}

impl Quadtree<'_> {
    /// Splits the square at `min` of side `size` holding the points
    /// `indices`, south-west, south-east, north-west, then north-east.
    fn split(&mut self, indices: Vec<u32>, min: DVec2, size: f64, depth: usize) -> Result<()> {
        if self.cancel.is_cancelled() {
            anyhow::bail!(Cancelled);
        }
        let half = size / 2.0;
        let centre = min + DVec2::splat(half);
        let crowded = indices.len() > PATCH_CAPACITY || support_exceeds(self.points, centre, half * PATCH_OVERLAP);
        if !crowded || depth >= MAX_DEPTH {
            self.leaves.push(Leaf { centre, half });
            return Ok(());
        }
        let mut quarters: [Vec<u32>; 4] = Default::default();
        for index in indices {
            let point = self.points[index as usize];
            quarters[usize::from(point.x >= centre.x) + 2 * usize::from(point.y >= centre.y)].push(index);
        }
        for (number, quarter) in quarters.into_iter().enumerate() {
            let corner = min + DVec2::new((number % 2) as f64 * half, (number / 2) as f64 * half);
            self.split(quarter, corner, half, depth + 1)?;
        }
        Ok(())
    }
}

/// Whether more than [`SPLIT_SUPPORT`] points lie inside the support.
fn support_exceeds(points: &[DVec3], centre: DVec2, half: f64) -> bool {
    column(points, centre, half)
        .iter()
        .filter(|point| contains(point.truncate(), centre, half))
        .nth(SPLIT_SUPPORT)
        .is_some()
}

/// The points whose x may lie inside the square (a hair wider than it), by
/// bisection on the canonical order, which is sorted by x. Test each with
/// [`contains`].
fn column(points: &[DVec3], centre: DVec2, half: f64) -> &[DVec3] {
    let margin = half * 1e-6;
    let start = points.partition_point(|point| point.x < centre.x - half - margin);
    let end = points.partition_point(|point| point.x <= centre.x + half + margin);
    &points[start..end]
}

/// Whether `at` is strictly inside the square, tested as a height's weight
/// is, so a point a patch holds is exactly one it can weight.
fn contains(at: DVec2, centre: DVec2, half: f64) -> bool {
    let t = (at - centre) / half;
    t.x.abs() < 1.0 && t.y.abs() < 1.0
}

/// Fits the patch of `leaf`: the points strictly inside its support, the
/// support grown while they are too few or on one line. A support that comes
/// to hold more than [`SPLIT_SUPPORT`] points (a thin patch growing into a
/// dense cluster) is cut back to the nearest ones, so no patch outgrows it,
/// but never below the leaf scaled by [`PATCH_OVERLAP`]: every point of the
/// leaf stays inside its support, so a leaf at [`MAX_DEPTH`] keeps its
/// larger patch.
fn fit_patch(points: &[DVec3], leaf: Leaf, cancel: &CancelFlag) -> Result<Patch> {
    if cancel.is_cancelled() {
        anyhow::bail!(Cancelled);
    }
    let mut half = leaf.half * PATCH_OVERLAP;
    let mut inside: Vec<DVec3> = Vec::new();
    loop {
        inside.clear();
        inside.extend(
            column(points, leaf.centre, half)
                .iter()
                .filter(|point| contains(point.truncate(), leaf.centre, half))
                .copied(),
        );
        if inside.len() > SPLIT_SUPPORT {
            let mut reach: Vec<f64> = inside.iter().map(|point| (point.x - leaf.centre.x).abs().max((point.y - leaf.centre.y).abs())).collect();
            let (_, &mut nearest_left_out, _) = reach.select_nth_unstable_by(SPLIT_SUPPORT, f64::total_cmp);
            if nearest_left_out > 0.0 {
                half = half.min(nearest_left_out.max(leaf.half * PATCH_OVERLAP));
                inside.retain(|point| contains(point.truncate(), leaf.centre, half));
                break;
            }
        }
        if (inside.len() >= PATCH_LEAST && refuse_collinear(&inside).is_ok()) || inside.len() == points.len() {
            break;
        }
        half *= GROWTH;
    }
    let spline = solve_with_neighbours(points, &mut inside, leaf.centre, half, cancel)?;
    Ok(Patch {
        centre: leaf.centre,
        half,
        spline,
    })
}

/// Solves the patch through `inside`, the points of its support. A thin set
/// (see [`LEAST_SPREAD`]), or one whose system is singular, takes points from
/// beyond the support, nearest first, in batches that double, those off the
/// set's main line first, until it is well spread or none is left. Points
/// beyond the support carry no weight there, so the patch still passes
/// through every point its weight reaches.
fn solve_with_neighbours(points: &[DVec3], inside: &mut Vec<DVec3>, centre: DVec2, half: f64, cancel: &CancelFlag) -> Result<GlobalSpline> {
    // Points beyond the support, nearest first, ties in canonical order,
    // and which of them have joined.
    let mut beyond: Option<(Vec<DVec3>, Vec<bool>)> = None;
    let mut batch = PATCH_LEAST;
    let scale = LEAST_SPREAD * half;
    loop {
        let shape = Shape::of(inside);
        let thin = shape.thin(scale) || refuse_collinear(inside).is_err();
        let everything = inside.len() == points.len();
        if !thin || everything {
            match GlobalSpline::solve(inside, cancel, &Progress::new().phase(0.0, 1.0)) {
                Ok(spline) => return Ok(spline),
                Err(error) if crate::app::jobs::is_cancelled(&error) || everything => return Err(error),
                Err(_) => {}
            }
        }
        if cancel.is_cancelled() {
            anyhow::bail!(Cancelled);
        }
        let (outside, used) = beyond.get_or_insert_with(|| {
            let mut far: Vec<(f64, usize)> = points
                .iter()
                .enumerate()
                .filter(|(_, point)| !contains(point.truncate(), centre, half))
                .map(|(index, point)| ((point.x - centre.x).abs().max((point.y - centre.y).abs()), index))
                .collect();
            far.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let outside: Vec<DVec3> = far.into_iter().map(|(_, index)| points[index]).collect();
            let used = vec![false; outside.len()];
            (outside, used)
        });
        // A thin set takes points a good way off its line; failing those,
        // any more than the merge distance off it, the collinear test's own.
        // A set only singular takes the nearest, anywhere.
        let off_line = [scale, MERGE_DISTANCE];
        let reaches: &[f64] = if thin { &off_line } else { &[f64::NEG_INFINITY] };
        let mut added = 0;
        for &reach in reaches {
            for (point, taken) in outside.iter().zip(used.iter_mut()) {
                if added == batch {
                    break;
                }
                if !*taken && shape.across(point.truncate()).abs() > reach {
                    *taken = true;
                    inside.push(*point);
                    added += 1;
                }
            }
            if added > 0 {
                break;
            }
        }
        if added == 0 {
            // Nothing left to add: the refusal is the solve's own.
            return GlobalSpline::solve(inside, cancel, &Progress::new().phase(0.0, 1.0));
        }
        inside.sort_unstable_by(canonical);
        batch = batch.saturating_mul(2);
    }
}

/// The plan shape of a set of points: where it is centred, the direction it
/// is longest in, and how far it spreads across that, as a variance.
/// Written out in plain `+ - * /` and `sqrt`, so nothing fuses and no
/// eigen routine is involved.
struct Shape {
    centroid: DVec2,
    along: DVec2,
    /// The smaller eigenvalue of the plan covariance, the variance across.
    across_variance: f64,
}

impl Shape {
    fn of(points: &[DVec3]) -> Self {
        let count = points.len().max(1) as f64;
        let mut sum = DVec2::ZERO;
        for point in points {
            sum += point.truncate();
        }
        let centroid = sum / count;
        let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
        for point in points {
            let (dx, dy) = (point.x - centroid.x, point.y - centroid.y);
            xx += dx * dx;
            yy += dy * dy;
            xy += dx * dy;
        }
        let (xx, yy, xy) = (xx / count, yy / count, xy / count);
        let difference = xx - yy;
        let big = 0.5 * (xx + yy + (difference * difference + 4.0 * xy * xy).sqrt());
        // The smaller eigenvalue as determinant over the larger, which does
        // not cancel as the points close on a line.
        let across_variance = if big > 0.0 { ((xx * yy - xy * xy) / big).max(0.0) } else { 0.0 };
        let first = DVec2::new(xy, big - xx);
        let second = DVec2::new(big - yy, xy);
        let longer = if first.x * first.x + first.y * first.y >= second.x * second.x + second.y * second.y {
            first
        } else {
            second
        };
        let length = (longer.x * longer.x + longer.y * longer.y).sqrt();
        let along = if length > 0.0 {
            DVec2::new(longer.x / length, longer.y / length)
        } else if xx >= yy {
            DVec2::X
        } else {
            DVec2::Y
        };
        Self { centroid, along, across_variance }
    }

    /// Whether the spread across is under `scale`, in metres.
    fn thin(&self, scale: f64) -> bool {
        self.across_variance < scale * scale
    }

    /// The signed distance of `at` from the main line through the centroid.
    fn across(&self, at: DVec2) -> f64 {
        (at.x - self.centroid.x) * self.along.y - (at.y - self.centroid.y) * self.along.x
    }
}
