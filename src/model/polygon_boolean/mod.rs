//! Boolean operations on closed design strings, worked out in plan.
//!
//! The strings are laid on the plan together and cut into tiles wherever one
//! crosses another: the faces of their arrangement ([`arrangement::overlay_faces`]),
//! each of which lies wholly inside or wholly outside every string. A tile is
//! asked once which strings it sits in, the operation keeps the tiles it wants,
//! and the lines between two kept tiles are rubbed out. What is left is the
//! boundary of the result, walked into closed rings: outer rings anticlockwise,
//! holes clockwise.
//!
//! A design string is one ring, so a hole cannot stand on its own. Each hole is
//! joined to the ring around it by a keyhole: the string runs straight out from
//! the hole's furthest point east to the ring, round the hole, and back along
//! the same line. The bridge has no width, so the string's area is the outer
//! ring's less the hole's, as the area every other tool reads from a string.
//!
//! The work is done in plan, but the strings are 3D. Every point of the result
//! lies on some input string, and takes its RL from there: a point of an input
//! string keeps its own, and a point where an edge was cut takes the RL along
//! that edge's grade. Where strings cross at different heights, the caller's
//! [`HeightRule`] settles it, and the result counts the points it had to.
//!
//! The approach - one arrangement of every edge, tiles classified once, kept
//! boundaries walked out - is the usual overlay construction; the `i_overlay`
//! crate (MIT) was read for reference, and none of its code is used.

use std::collections::HashMap;

use glam::{DVec2, DVec3};

use crate::model::{
    arrangement,
    kernel::{self, PolyContainment, XY_TOL, Z_TOL},
};

#[cfg(test)]
mod tests;

/// The operations, each a rule for which tiles of the plan to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BooleanOp {
    /// Everything inside any of the strings.
    Union,
    /// What is inside both the first set of strings and the second.
    Intersection,
}

impl BooleanOp {
    /// Whether the operation cuts the strings by a second set the user picks.
    pub(crate) fn takes_second_set(self) -> bool {
        match self {
            Self::Union => false,
            Self::Intersection => true,
        }
    }

    /// Whether a tile inside (or outside) the first and second sets of
    /// strings is part of the result.
    fn keeps(self, in_first: bool, in_second: bool) -> bool {
        match self {
            Self::Union => in_first || in_second,
            Self::Intersection => in_first && in_second,
        }
    }
}

/// Which RL a point takes where the strings it lies on disagree by more than
/// [`Z_TOL`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HeightRule {
    Highest,
    Lowest,
    Average,
    /// An RL the user sets.
    Set(f64),
    /// Each result at the average RL of the one string it was cut from. Only
    /// for operations that cut each string of the first set on its own.
    EachString,
}

/// The strings an operation made, and what it had to decide on the way.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BooleanResult {
    /// Closed strings, the closing edge implied: each an outer ring
    /// anticlockwise in plan, with any holes keyholed into it.
    pub(crate) strings: Vec<Vec<DVec3>>,
    /// How many holes were joined to the ring around them.
    pub(crate) holes: usize,
    /// How many points lay on strings that disagreed on their height, settled
    /// by the [`HeightRule`].
    pub(crate) disputed_heights: usize,
    /// How many of the user's own points were dropped because they lay in a
    /// straight line between their neighbours, adding nothing to the shape.
    pub(crate) dropped_points: usize,
    /// The one RL every result was laid flat at by [`operate`], or `None`
    /// where each took its own string's.
    pub(crate) rl: Option<f64>,
}

/// The most area, in square metres, taking one in-line point out may change:
/// a square millimetre. A point is only dropped when the triangle it makes
/// with its neighbours is no bigger, so the result's area is the inputs'.
const DROP_AREA: f64 = 1e-6;

/// One input string: its points (closing edge implied) and which of the two
/// sets it belongs to.
struct Input<'a> {
    points: &'a [DVec3],
    second: bool,
    low: DVec2,
    high: DVec2,
}

/// Combine `first` and `second` by `op`. Union reads the two sets alike, so a
/// caller with a single selection passes it as `first` and nothing as
/// `second`. Strings with fewer than three distinct points in plan are left
/// out.
pub(crate) fn combine(op: BooleanOp, first: &[Vec<DVec3>], second: &[Vec<DVec3>], heights: HeightRule) -> BooleanResult {
    let inputs: Vec<Input> = first
        .iter()
        .map(|points| (points, false))
        .chain(second.iter().map(|points| (points, true)))
        .filter(|(points, _)| distinct_plan_points(points) >= 3)
        .map(|(points, second)| {
            let (low, high) = plan_bounds(points);
            Input { points, second, low, high }
        })
        .collect();
    if inputs.is_empty() {
        return BooleanResult::default();
    }

    // Work about the lowest corner of everything, so the angular sorts and
    // areas below spend no precision on mine-grid coordinates.
    let origin = inputs.iter().map(|input| input.low).reduce(DVec2::min).unwrap_or(DVec2::ZERO);
    let rings: Vec<Vec<DVec2>> = inputs.iter().map(|input| input.points.iter().map(|point| point.truncate() - origin).collect()).collect();

    let kept: Vec<arrangement::Face> = arrangement::overlay_faces(&rings)
        .into_iter()
        .filter(|face| {
            arrangement::representative_point(face).is_some_and(|point| {
                let inside = |second: bool| {
                    inputs.iter().zip(&rings).any(|(input, ring)| {
                        input.second == second
                            && (point + origin).cmpge(input.low - XY_TOL).all()
                            && (point + origin).cmple(input.high + XY_TOL).all()
                            && kernel::point_in_polyline(point, ring.iter().copied()) != PolyContainment::Outside
                    })
                };
                op.keeps(inside(false), inside(true))
            })
        })
        .collect();

    let (outers, holes) = boundary_rings(&kept);
    let hole_count = holes.len();
    let plan_strings = keyhole(outers, holes);

    let lookup = SegmentLookup::new(&inputs);
    let mut disputed = 0;
    let mut dropped = 0;
    let strings = plan_strings
        .into_iter()
        .map(|ring| {
            let placed: Vec<(DVec3, bool)> = ring
                .into_iter()
                .map(|point| {
                    let world = point + origin;
                    let (z, input_vertex, was_disputed) = lookup.height_at(world, heights);
                    disputed += usize::from(was_disputed);
                    (world.extend(z), input_vertex)
                })
                .collect();
            let (string, dropped_here) = without_passing_points(placed);
            dropped += dropped_here;
            string
        })
        .filter(|string| string.len() >= 3)
        .collect();

    BooleanResult {
        strings,
        holes: hole_count,
        disputed_heights: disputed,
        dropped_points: dropped,
        rl: None,
    }
}

/// The one RL a result is laid flat at, by `rule`: the highest or lowest of
/// the strings' points, the average of each string's own average (so a string
/// with many points counts no more than one with few), or the RL set.
pub(crate) fn flat_rl(strings: &[Vec<DVec3>], rule: HeightRule) -> f64 {
    let rls = strings.iter().flatten().map(|point| point.z);
    match rule {
        HeightRule::Highest => rls.fold(f64::NEG_INFINITY, f64::max),
        HeightRule::Lowest => rls.fold(f64::INFINITY, f64::min),
        // Given one string, the average of its average is its own.
        HeightRule::Average | HeightRule::EachString => {
            let means: Vec<f64> = strings
                .iter()
                .filter(|string| !string.is_empty())
                .map(|string| string.iter().map(|point| point.z).sum::<f64>() / string.len() as f64)
                .collect();
            means.iter().sum::<f64>() / means.len().max(1) as f64
        }
        HeightRule::Set(z) => z,
    }
}

/// Run `op` as the dialog does and lay its result flat.
///
/// Union combines every string of `first` into as few strings as the ground
/// allows. Intersection cuts each string of `first` back to the ground inside
/// `second`, one string at a time, so each result comes from one string of
/// `first`, and leaves a string that `second` does not reach out.
///
/// The result is laid flat at the RL `rule` picks from every string given, or,
/// with [`HeightRule::EachString`], each result at its own string's.
pub(crate) fn operate(op: BooleanOp, first: &[Vec<DVec3>], second: &[Vec<DVec3>], rule: HeightRule) -> BooleanResult {
    let everything: Vec<Vec<DVec3>> = first.iter().chain(second).cloned().collect();
    let shared_rl = flat_rl(&everything, rule);
    let flatten = |mut result: BooleanResult, rl: f64| {
        for point in result.strings.iter_mut().flatten() {
            point.z = rl;
        }
        result.disputed_heights = 0;
        result
    };
    match op {
        BooleanOp::Union => {
            let mut result = flatten(combine(op, first, &[], rule), shared_rl);
            result.rl = Some(shared_rl);
            result
        }
        BooleanOp::Intersection => {
            let mut total = BooleanResult {
                rl: (rule != HeightRule::EachString).then_some(shared_rl),
                ..BooleanResult::default()
            };
            for string in first {
                let rl = if rule == HeightRule::EachString {
                    flat_rl(std::slice::from_ref(string), rule)
                } else {
                    shared_rl
                };
                let part = flatten(combine(op, std::slice::from_ref(string), second, rule), rl);
                total.strings.extend(part.strings);
                total.holes += part.holes;
                total.dropped_points += part.dropped_points;
            }
            total
        }
    }
}

fn distinct_plan_points(points: &[DVec3]) -> usize {
    let mut count = 0;
    let mut last: Option<DVec2> = None;
    for point in points {
        let plan = point.truncate();
        if last.is_none_or(|last| last.distance(plan) > XY_TOL) {
            count += 1;
            last = Some(plan);
        }
    }
    if count > 1 && points.first().zip(points.last()).is_some_and(|(a, b)| a.truncate().distance(b.truncate()) <= XY_TOL) {
        count -= 1;
    }
    count
}

fn plan_bounds(points: &[DVec3]) -> (DVec2, DVec2) {
    points.iter().fold((DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)), |(low, high), point| {
        (low.min(point.truncate()), high.max(point.truncate()))
    })
}

/// A welded point of the arrangement, exactly: its coordinates' bits.
type PointKey = (u64, u64);

/// The boundary of the union of `faces`: every edge of theirs whose twin,
/// run the other way, is not also an edge of theirs. Returns the outer rings
/// (anticlockwise) and the holes (clockwise).
///
/// The arrangement welds its points, so two faces sharing an edge give it the
/// very same coordinates, and the twins can be matched exactly.
fn boundary_rings(faces: &[arrangement::Face]) -> (Vec<Vec<DVec2>>, Vec<Vec<DVec2>>) {
    let key = |point: DVec2| -> PointKey { (point.x.to_bits(), point.y.to_bits()) };
    let mut edges: Vec<[DVec2; 2]> = Vec::new();
    for ring in faces.iter().flatten() {
        for index in 0..ring.len() {
            edges.push([ring[index], ring[(index + 1) % ring.len()]]);
        }
    }
    let mut counts: HashMap<(PointKey, PointKey), i32> = HashMap::new();
    for [a, b] in &edges {
        *counts.entry((key(*a), key(*b))).or_default() += 1;
    }
    let boundary: Vec<[DVec2; 2]> = edges.into_iter().filter(|[a, b]| counts.get(&(key(*b), key(*a))).copied().unwrap_or(0) == 0).collect();

    let mut leaving: HashMap<PointKey, Vec<usize>> = HashMap::new();
    for (index, [a, _]) in boundary.iter().enumerate() {
        leaving.entry(key(*a)).or_default().push(index);
    }
    let mut used = vec![false; boundary.len()];
    let (mut outers, mut holes) = (Vec::new(), Vec::new());
    for start in 0..boundary.len() {
        if used[start] {
            continue;
        }
        let mut ring = Vec::new();
        let mut edge = start;
        loop {
            used[edge] = true;
            let [from, to] = boundary[edge];
            ring.push(from);
            // Where the boundary pinches through one point, take the edge
            // first clockwise from the way it came, as the arrangement's own
            // face walk does: the region stays on the left, and two pieces
            // that touch at a corner come out as two rings.
            let back = (from - to).y.atan2((from - to).x);
            let turn = |candidate: usize| {
                let ahead = boundary[candidate][1] - to;
                let angle = (back - ahead.y.atan2(ahead.x)).rem_euclid(std::f64::consts::TAU);
                if angle <= 0.0 { std::f64::consts::TAU } else { angle }
            };
            let next = leaving
                .get(&key(to))
                .into_iter()
                .flatten()
                .copied()
                .filter(|&candidate| !used[candidate] || candidate == start)
                .min_by(|&x, &y| turn(x).total_cmp(&turn(y)));
            match next {
                Some(next) if next != start => edge = next,
                _ => break,
            }
        }
        if ring.len() >= 3 {
            if arrangement::signed_area(&ring) > 0.0 {
                outers.push(ring);
            } else {
                holes.push(ring);
            }
        }
    }
    (outers, holes)
}

/// Join every hole to the ring around it, returning one closed string per
/// outer ring.
///
/// Holes are taken from the one reaching furthest east. From that point a line
/// runs due east to the first edge it meets that is climbing northward: with
/// the region on the left of every edge, that is the edge of the ring that
/// immediately encloses the point. The string is cut open there, run out to
/// the hole, round it, and back. Every hole further east has already been
/// joined in by then, so the line can never cross one, and a hole within an
/// island within a hole finds its own island.
fn keyhole(mut outers: Vec<Vec<DVec2>>, mut holes: Vec<Vec<DVec2>>) -> Vec<Vec<DVec2>> {
    let east = |ring: &[DVec2]| {
        (0..ring.len())
            .max_by(|&a, &b| ring[a].x.total_cmp(&ring[b].x).then(ring[a].y.total_cmp(&ring[b].y)))
            .unwrap_or(0)
    };
    holes.sort_by(|a, b| b[east(b)].x.total_cmp(&a[east(a)].x));
    for hole in holes {
        let start = east(&hole);
        let from = hole[start];
        let mut nearest: Option<(f64, usize, usize, DVec2)> = None;
        for (ring_index, ring) in outers.iter().enumerate() {
            for index in 0..ring.len() {
                let (a, b) = (ring[index], ring[(index + 1) % ring.len()]);
                if !(a.y <= from.y && from.y < b.y) {
                    continue;
                }
                let x = a.x + (from.y - a.y) / (b.y - a.y) * (b.x - a.x);
                if x >= from.x - XY_TOL && nearest.is_none_or(|(best, ..)| x < best) {
                    nearest = Some((x, ring_index, index, DVec2::new(x.max(from.x), from.y)));
                }
            }
        }
        // A hole with nothing around it cannot come out of a walk of the
        // boundary of bounded tiles; were one to, it is dropped rather than
        // turned into ground.
        let Some((_, ring_index, index, landing)) = nearest else { continue };
        let ring = &mut outers[ring_index];
        let mut joined = Vec::with_capacity(ring.len() + hole.len() + 3);
        joined.extend_from_slice(&ring[..=index]);
        joined.push(landing);
        joined.extend(hole[start..].iter().chain(&hole[..start]).copied());
        joined.push(from);
        joined.push(landing);
        joined.extend_from_slice(&ring[index + 1..]);
        *ring = joined;
    }
    outers
}

/// Finds which input strings pass through a point, and the RL each gives it.
struct SegmentLookup<'a> {
    inputs: &'a [Input<'a>],
    cell: f64,
    cells: HashMap<(i64, i64), Vec<(usize, usize)>>,
}

impl<'a> SegmentLookup<'a> {
    fn new(inputs: &'a [Input<'a>]) -> Self {
        let (mut length, mut count) = (0.0, 0usize);
        for input in inputs {
            for index in 0..input.points.len() {
                length += input.points[index].truncate().distance(input.points[(index + 1) % input.points.len()].truncate());
                count += 1;
            }
        }
        let cell = (length / count.max(1) as f64).max(1.0);
        let mut cells: HashMap<(i64, i64), Vec<(usize, usize)>> = HashMap::new();
        for (input_index, input) in inputs.iter().enumerate() {
            for index in 0..input.points.len() {
                let (a, b) = (input.points[index].truncate(), input.points[(index + 1) % input.points.len()].truncate());
                let (low, high) = (Self::cell_of(a.min(b) - XY_TOL, cell), Self::cell_of(a.max(b) + XY_TOL, cell));
                for x in low.0..=high.0 {
                    for y in low.1..=high.1 {
                        cells.entry((x, y)).or_default().push((input_index, index));
                    }
                }
            }
        }
        Self { inputs, cell, cells }
    }

    fn cell_of(point: DVec2, cell: f64) -> (i64, i64) {
        ((point.x / cell).floor() as i64, (point.y / cell).floor() as i64)
    }

    /// The RL at `point`, whether it is a point of an input string, and
    /// whether the strings through it disagreed.
    fn height_at(&self, point: DVec2, rule: HeightRule) -> (f64, bool, bool) {
        // Each string through the point gives one height: its own point's
        // where it has one there, else the height along its nearest edge.
        let mut heights: Vec<(usize, f64, f64, bool)> = Vec::new();
        for &(input_index, index) in self.cells.get(&Self::cell_of(point, self.cell)).into_iter().flatten() {
            let points = self.inputs[input_index].points;
            let (a, b) = (points[index], points[(index + 1) % points.len()]);
            let (projected, t) = kernel::project_onto_segment(point, a.truncate(), b.truncate());
            let distance = projected.distance(point);
            if distance > 2.0 * XY_TOL {
                continue;
            }
            let at_vertex = point.distance(a.truncate()) <= XY_TOL || point.distance(b.truncate()) <= XY_TOL;
            let z = if point.distance(a.truncate()) <= XY_TOL {
                a.z
            } else if point.distance(b.truncate()) <= XY_TOL {
                b.z
            } else {
                a.z + (b.z - a.z) * t
            };
            match heights.iter_mut().find(|(owner, ..)| *owner == input_index) {
                Some(entry) if distance < entry.2 || (at_vertex && !entry.3) => *entry = (input_index, z, distance, at_vertex),
                Some(_) => {}
                None => heights.push((input_index, z, distance, at_vertex)),
            }
        }
        let input_vertex = heights.iter().any(|(.., at_vertex)| *at_vertex);
        let (low, high) = heights
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), (_, z, ..)| (low.min(*z), high.max(*z)));
        if heights.is_empty() {
            // Every point of the result lies on some input string, so this is
            // only reached through rounding at a weld; the nearest input point
            // is the honest answer.
            let nearest = self
                .inputs
                .iter()
                .flat_map(|input| input.points.iter())
                .min_by(|a, b| a.truncate().distance_squared(point).total_cmp(&b.truncate().distance_squared(point)));
            return (nearest.map_or(0.0, |nearest| nearest.z), false, false);
        }
        let average = heights.iter().map(|(_, z, ..)| z).sum::<f64>() / heights.len() as f64;
        if high - low <= Z_TOL {
            return (average, input_vertex, false);
        }
        let z = match rule {
            HeightRule::Highest => high,
            HeightRule::Lowest => low,
            HeightRule::Average => average,
            HeightRule::Set(z) => z,
            HeightRule::EachString => average,
        };
        (z, input_vertex, true)
    }
}

/// Drop the points the construction added that change nothing: not a point of
/// any input string, and in line with their neighbours in plan and in grade.
/// These are where a tile edge that has since been rubbed out met the
/// boundary. Every point the user drew is kept, and so is the keyhole bridge,
/// whose two ends are points where the string turns back on itself.
fn without_passing_points(mut points: Vec<(DVec3, bool)>) -> (Vec<DVec3>, usize) {
    let mut dropped = 0;
    let mut index = 0;
    while points.len() > 3 && index < points.len() {
        let count = points.len();
        let (before, (point, input_vertex), after) = (points[(index + count - 1) % count].0, points[index], points[(index + 1) % count].0);
        let span = after - before;
        let along = (point.truncate() - before.truncate()).dot(span.truncate()) / span.truncate().length_squared().max(f64::MIN_POSITIVE);
        // Half the cross product is the area of the triangle the point makes
        // with its neighbours: what the string's area changes by without it.
        let triangle = 0.5 * (point.truncate() - before.truncate()).perp_dot(span.truncate()).abs();
        let in_line = (0.0..=1.0).contains(&along)
            && kernel::signed_distance_to_line(point.truncate(), before.truncate(), after.truncate()).abs() <= XY_TOL
            && triangle <= DROP_AREA
            && (before.z + span.z * along - point.z).abs() <= Z_TOL;
        if in_line {
            dropped += usize::from(input_vertex);
            points.remove(index);
            // The point before may now be in line with its new neighbour.
            index = index.saturating_sub(1);
        } else {
            index += 1;
        }
    }
    (points.into_iter().map(|(point, _)| point).collect(), dropped)
}
