//! A grid surface read back from its own triangles: the regular lattice its
//! nodes sit on and their heights, so a surface from a saved project can be
//! measured against as well as one built this session.
//!
//! The slope at a point is a least-squares plane over the nodes the surface
//! has in the 5 x 5 window around the nearest node; at an edge or a cut the
//! window holds fewer nodes, and none is ever counted twice.

use std::sync::Arc;

use glam::{DVec2, DVec3};

use crate::model::{
    formats::mesh_data,
    kernel::{self, PolyContainment},
    spatial::TriangleBvh,
};

/// Nodes either side of the centre of the slope window.
const WINDOW_HALF: i64 = 2;

/// How far a coordinate may sit from a whole number of spacings and still
/// be a node, as a fraction of the spacing.
pub(crate) const NODE_TOLERANCE: f64 = 1e-6;

/// Heights two vertices at one node may differ by, in metres.
pub(crate) const HEIGHT_TOLERANCE: f64 = 1e-6;

/// Why a surface cannot be read as one regular grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotAGrid {
    /// Too few of its triangles are halves of square lattice cells.
    NoCells,
    /// Two vertices at one node at different heights.
    TwoHeights,
    /// The lattice around its nodes, this many, cannot be held: the count
    /// passes what `usize` numbers, or the memory is not there.
    NoMemory(u128),
}

/// Dip in degrees from horizontal, and the azimuth of steepest descent in
/// degrees clockwise from north (+y), in 0..360; 0 where the surface is flat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Dip {
    pub(crate) dip: f64,
    pub(crate) direction: f64,
}

/// A regular grid surface: its lattice, node heights and triangles.
#[derive(Debug)]
pub(crate) struct GridSurface {
    /// Position of the lattice's first node, lowest x and y.
    origin: DVec2,
    spacing: f64,
    columns: usize,
    rows: usize,
    /// Each row's heights from the row's first node column to its last, row
    /// by row from the lowest y; NaN where the surface has no node between.
    /// Memory follows the nodes' spread along each row, not the lattice box.
    heights: Vec<f64>,
    /// Where each row's heights start in `heights`, one more than the rows.
    row_start: Vec<usize>,
    /// The column of each row's first stored height.
    row_first: Vec<usize>,
    mesh: Arc<mesh_data::Triangulation>,
    spatial: Arc<TriangleBvh>,
}

impl GridSurface {
    /// Read the lattice off a surface's triangles. The spacing is the leg
    /// most of its axis-aligned right triangles share, the halves of
    /// lattice cells; every vertex on that lattice is a node.
    pub(crate) fn read(mesh: Arc<mesh_data::Triangulation>, spatial: Arc<TriangleBvh>) -> Result<Self, NotAGrid> {
        let vertices = mesh.vertices();
        let plan = |index: usize| DVec2::new(vertices[index].x, vertices[index].y);
        let mut legs: Vec<(f64, DVec2)> = Vec::new();
        for face in mesh.face_vertex_indices_iter() {
            if let Some(leg) = cell_leg([plan(face[0]), plan(face[1]), plan(face[2])]) {
                legs.push(leg);
            }
        }
        legs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut best: Option<(usize, f64, DVec2)> = None;
        let mut start = 0;
        while start < legs.len() {
            let length = legs[start].0;
            let end = start + legs[start..].iter().take_while(|(other, _)| (other - length).abs() <= length * NODE_TOLERANCE).count();
            if best.is_none_or(|(count, _, _)| end - start > count) {
                best = Some((end - start, length, legs[start].1));
            }
            start = end;
        }
        let Some((cells, spacing, corner)) = best else {
            return Err(NotAGrid::NoCells);
        };
        if cells < 2 || cells * 4 < mesh.face_count() {
            return Err(NotAGrid::NoCells);
        }
        // The leg is only as exact as the coordinates, about a unit in the
        // last place of the largest one, so counted from the corner a node
        // may drift that much further off for every spacing.
        let reach = vertices.iter().fold(0.0_f64, |reach, vertex| reach.max(vertex.x.abs()).max(vertex.y.abs()));
        let drift = 4.0 * f64::EPSILON * reach / spacing;
        let index_of = |at: DVec2| -> Option<[i64; 2]> {
            let local = (at - corner) / spacing;
            let rounded = local.round();
            let tolerance = (NODE_TOLERANCE + drift * (1.0 + rounded.abs().max_element())).min(0.1);
            ((local - rounded).abs().max_element() <= tolerance).then_some([rounded.x as i64, rounded.y as i64])
        };
        let found: Vec<([i64; 2], DVec2, f64)> = vertices
            .iter()
            .filter_map(|vertex| {
                let at = DVec2::new(vertex.x, vertex.y);
                index_of(at).map(|index| (index, at - corner, vertex.z))
            })
            .collect();
        // The spacing made exact from the node furthest from the corner.
        let spacing = found
            .iter()
            .flat_map(|&(index, along, _)| [(index[0], along.x), (index[1], along.y)])
            .filter(|&(steps, _)| steps != 0)
            .max_by_key(|&(steps, _)| steps.unsigned_abs())
            .map_or(spacing, |(steps, along)| along / steps as f64);
        let low = found.iter().fold([i64::MAX; 2], |low, (index, ..)| [low[0].min(index[0]), low[1].min(index[1])]);
        let high = found.iter().fold([i64::MIN; 2], |high, (index, ..)| [high[0].max(index[0]), high[1].max(index[1])]);
        let columns = usize::try_from(high[0] - low[0] + 1).map_err(|_| NotAGrid::NoCells)?;
        let rows = usize::try_from(high[1] - low[1] + 1).map_err(|_| NotAGrid::NoCells)?;
        // Each row keeps only the columns from its first node to its last.
        let nodes = columns as u128 * rows as u128;
        let mut row_first = Vec::new();
        row_first.try_reserve_exact(rows).map_err(|_| NotAGrid::NoMemory(nodes))?;
        row_first.resize(rows, usize::MAX);
        let mut row_last = Vec::new();
        row_last.try_reserve_exact(rows).map_err(|_| NotAGrid::NoMemory(nodes))?;
        row_last.resize(rows, 0_usize);
        for (index, ..) in &found {
            let (row, column) = ((index[1] - low[1]) as usize, (index[0] - low[0]) as usize);
            row_first[row] = row_first[row].min(column);
            row_last[row] = row_last[row].max(column);
        }
        let mut row_start = Vec::new();
        row_start.try_reserve_exact(rows + 1).map_err(|_| NotAGrid::NoMemory(nodes))?;
        let mut count = 0_usize;
        for row in 0..rows {
            row_start.push(count);
            if row_first[row] != usize::MAX {
                count = count.checked_add(row_last[row] - row_first[row] + 1).ok_or(NotAGrid::NoMemory(nodes))?;
            } else {
                row_first[row] = 0;
            }
        }
        row_start.push(count);
        drop(row_last);
        let mut heights = Vec::new();
        heights.try_reserve_exact(count).map_err(|_| NotAGrid::NoMemory(count as u128))?;
        heights.resize(count, f64::NAN);
        for (index, _, z) in found {
            let row = (index[1] - low[1]) as usize;
            let slot = row_start[row] + (index[0] - low[0]) as usize - row_first[row];
            let height = &mut heights[slot];
            if height.is_nan() {
                *height = z;
            } else if (*height - z).abs() > HEIGHT_TOLERANCE {
                return Err(NotAGrid::TwoHeights);
            }
        }
        Ok(Self {
            origin: corner + DVec2::new(low[0] as f64, low[1] as f64) * spacing,
            spacing,
            columns,
            rows,
            heights,
            row_start,
            row_first,
            mesh,
            spatial,
        })
    }

    pub(crate) fn spacing(&self) -> f64 {
        self.spacing
    }

    /// The first node, lowest x and y, and the node columns and rows.
    pub(crate) fn lattice(&self) -> (DVec2, usize, usize) {
        (self.origin, self.columns, self.rows)
    }

    pub(crate) fn mesh(&self) -> &mesh_data::Triangulation {
        &self.mesh
    }

    /// The node's height, where the surface has that node.
    pub(crate) fn height(&self, column: usize, row: usize) -> Option<f64> {
        if column >= self.columns || row >= self.rows || column < self.row_first[row] {
            return None;
        }
        let slot = self.row_start[row] + (column - self.row_first[row]);
        (slot < self.row_start[row + 1]).then(|| self.heights[slot]).filter(|height| !height.is_nan())
    }

    /// The column and row of the node at `at`, when `at` is one.
    pub(crate) fn node_at(&self, at: DVec2) -> Option<(usize, usize)> {
        if !at.is_finite() {
            return None;
        }
        let local = (at - self.origin) / self.spacing;
        let rounded = local.round();
        if (local - rounded).abs().max_element() > NODE_TOLERANCE || rounded.min_element() < 0.0 {
            return None;
        }
        let (column, row) = (rounded.x as usize, rounded.y as usize);
        self.height(column, row).map(|_| (column, row))
    }

    /// Whether `at` falls on the surface in plan, its edge included.
    pub(crate) fn covers(&self, at: DVec2) -> bool {
        let mut covered = false;
        self.spatial.for_each_xy_bounds_candidate_index_with_stack(at, at, &mut Vec::new(), |face| {
            if covered {
                return;
            }
            if let Some(corners) = self.mesh.face_vertex_indices(face) {
                let ring = corners.map(|index| {
                    let vertex = self.mesh.vertices()[index];
                    DVec2::new(vertex.x, vertex.y)
                });
                covered = matches!(kernel::point_in_polyline(at, ring), PolyContainment::Inside | PolyContainment::OnBoundary);
            }
        });
        covered
    }

    /// Height at `at` read bilinearly off the four nodes of the lattice cell
    /// under it, when the surface has all four.
    pub(crate) fn bilinear(&self, at: DVec2) -> Option<f64> {
        if self.columns < 2 || self.rows < 2 || !at.is_finite() {
            return None;
        }
        let local = (at - self.origin) / self.spacing;
        let (last_column, last_row) = ((self.columns - 1) as f64, (self.rows - 1) as f64);
        // A hair of slack so a point on the last row or column, nudged by
        // rounding, still reads.
        if local.x < -NODE_TOLERANCE || local.y < -NODE_TOLERANCE || local.x > last_column + NODE_TOLERANCE || local.y > last_row + NODE_TOLERANCE {
            return None;
        }
        // The cell to the lower left; the last column and row use the cell
        // before them.
        let column = (local.x.floor().max(0.0) as usize).min(self.columns - 2);
        let row = (local.y.floor().max(0.0) as usize).min(self.rows - 2);
        let (u, v) = (local.x - column as f64, local.y - row as f64);
        let (z00, z10) = (self.height(column, row)?, self.height(column + 1, row)?);
        let (z01, z11) = (self.height(column, row + 1)?, self.height(column + 1, row + 1)?);
        Some(z00 * (1.0 - u) * (1.0 - v) + z10 * u * (1.0 - v) + z01 * (1.0 - u) * v + z11 * u * v)
    }

    /// Slope dz/dx, dz/dy at `at`: the plane z = a + gx x + gy y fitted by
    /// least squares to the nodes in the window around the nearest node.
    /// Where those nodes lie on one line the slope across it is zero.
    pub(crate) fn slope(&self, at: DVec2) -> DVec2 {
        let Some((column, row)) = self.nearest_node(at) else {
            return DVec2::ZERO;
        };
        let Some(centre) = self.height(column, row) else {
            return DVec2::ZERO;
        };
        // Sums over the nodes, in offsets from the centre node in metres.
        let (mut n, mut sx, mut sy, mut sxx, mut sxy, mut syy, mut sz, mut sxz, mut syz) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for down in -WINDOW_HALF..=WINDOW_HALF {
            for across in -WINDOW_HALF..=WINDOW_HALF {
                let (Ok(c), Ok(r)) = (usize::try_from(column as i64 + across), usize::try_from(row as i64 + down)) else {
                    continue;
                };
                let Some(height) = self.height(c, r) else {
                    continue;
                };
                let (x, y, z) = (across as f64 * self.spacing, down as f64 * self.spacing, height - centre);
                n += 1.0;
                sx += x;
                sy += y;
                sxx += x * x;
                sxy += x * y;
                syy += y * y;
                sz += z;
                sxz += x * z;
                syz += y * z;
            }
        }
        // Centred, the constant drops out and two equations are left.
        let (vxx, vxy, vyy) = (sxx - sx * sx / n, sxy - sx * sy / n, syy - sy * sy / n);
        let (vxz, vyz) = (sxz - sx * sz / n, syz - sy * sz / n);
        let determinant = vxx * vyy - vxy * vxy;
        let flat = self.spacing * self.spacing * 1e-9;
        if determinant.abs() > flat * (vxx + vyy) {
            return DVec2::new((vxz * vyy - vyz * vxy) / determinant, (vyz * vxx - vxz * vxy) / determinant);
        }
        DVec2::new(if vxx > flat { vxz / vxx } else { 0.0 }, if vyy > flat { vyz / vyy } else { 0.0 })
    }

    /// Dip in degrees and the azimuth of steepest descent at `at`, from
    /// [`Self::slope`].
    pub(crate) fn dip(&self, at: DVec2) -> Dip {
        let slope = self.slope(at);
        let steepness = (slope.x * slope.x + slope.y * slope.y).sqrt();
        let dip = libm::atan(steepness).to_degrees();
        if steepness == 0.0 {
            return Dip { dip, direction: 0.0 };
        }
        let mut direction = libm::atan2(-slope.x, -slope.y).to_degrees();
        if direction < 0.0 {
            direction += 360.0;
        }
        if direction >= 360.0 - 1e-9 {
            direction = 0.0;
        }
        Dip { dip, direction }
    }

    /// The node nearest `at`: the lattice position it rounds to when the
    /// surface has that node, else the nearest on the first ring outward
    /// that holds one.
    fn nearest_node(&self, at: DVec2) -> Option<(usize, usize)> {
        let local = ((at - self.origin) / self.spacing).round();
        let column = (local.x.max(0.0) as usize).min(self.columns - 1);
        let row = (local.y.max(0.0) as usize).min(self.rows - 1);
        for reach in 0..self.columns.max(self.rows) {
            let mut best: Option<(f64, (usize, usize))> = None;
            let (low_column, high_column) = (column.saturating_sub(reach), (column + reach).min(self.columns - 1));
            let (low_row, high_row) = (row.saturating_sub(reach), (row + reach).min(self.rows - 1));
            for r in low_row..=high_row {
                for c in low_column..=high_column {
                    if c.abs_diff(column).max(r.abs_diff(row)) != reach || self.height(c, r).is_none() {
                        continue;
                    }
                    let distance = (self.origin + DVec2::new(c as f64, r as f64) * self.spacing).distance_squared(at);
                    if best.is_none_or(|(nearest, _)| distance < nearest) {
                        best = Some((distance, (c, r)));
                    }
                }
            }
            if let Some((_, node)) = best {
                return Some(node);
            }
        }
        None
    }
}

/// The height of `mesh` at `point` where it gives one: `None` off its
/// triangles and where sheets stacked there differ by more than
/// `HEIGHT_TOLERANCE`. Faces upright in plan give none.
pub(crate) fn surface_z_single(mesh: &mesh_data::Triangulation, spatial: &TriangleBvh, stack: &mut Vec<usize>, point: DVec2) -> Option<f64> {
    let SurfaceAt::At(z) = surface_at(mesh, spatial, stack, point) else { return None };
    Some(z)
}

/// What a surface gives at one point in plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SurfaceAt {
    /// No triangle of the surface lies over the point.
    Beyond,
    /// One height, sheets touching there within `HEIGHT_TOLERANCE`.
    At(f64),
    /// Two or more heights, the lowest and the highest: the surface folds
    /// over itself or stands upright there.
    Folded { lowest: f64, highest: f64 },
}

/// The surface at `point`, telling where it ends from where it folds.
/// Faces upright in plan are passed over. Only the faces holding the point,
/// edges and corners included, are compared, each on its own plane: a face
/// beside a crease is not read on its plane carried past the edge. Where no
/// face holds it, one height is read: at the nearest edge point of the faces
/// within the plan tolerance, the face first in the mesh on a tie.
pub(crate) fn surface_at(mesh: &mesh_data::Triangulation, spatial: &TriangleBvh, stack: &mut Vec<usize>, point: DVec2) -> SurfaceAt {
    // The lowest and highest height of the faces holding the point; and of
    // the faces only near it, the nearest point's squared distance, face and
    // height.
    let mut held: Option<(f64, f64)> = None;
    let mut near: Option<(f64, usize, f64)> = None;
    spatial.for_each_xy_bounds_candidate_index_with_stack(point, point, stack, |face| {
        let Some(corners) = mesh.face_vertex_indices(face) else {
            return;
        };
        let [a, b, c] = corners.map(|index| {
            let vertex = mesh.vertices()[index];
            DVec3::new(vertex.x, vertex.y, vertex.z)
        });
        let (along, across) = (b - a, c - a);
        let normal = along.cross(across);
        if normal.z.abs() <= f64::EPSILON * along.truncate().length() * across.truncate().length() {
            return;
        }
        let plan = [a, b, c].map(DVec3::truncate);
        let height = |at: DVec2| a.z - (normal.x * (at.x - a.x) + normal.y * (at.y - a.y)) / normal.z;
        let sides = [0, 1, 2].map(|at| kernel::orient2d(plan[at], plan[(at + 1) % 3], point));
        if sides.iter().all(|side| *side >= 0.0) || sides.iter().all(|side| *side <= 0.0) {
            let z = height(point);
            held = Some(held.map_or((z, z), |(lowest, highest)| (lowest.min(z), highest.max(z))));
        } else if matches!(kernel::point_in_polyline(point, plan), PolyContainment::OnBoundary) {
            let nearest = [0, 1, 2]
                .map(|at| kernel::project_onto_segment(point, plan[at], plan[(at + 1) % 3]).0)
                .into_iter()
                .fold(plan[0], |best, edge| if edge.distance_squared(point) < best.distance_squared(point) { edge } else { best });
            let distance = nearest.distance_squared(point);
            if near.is_none_or(|(least, first, _)| (distance, face) < (least, first)) {
                near = Some((distance, face, height(nearest)));
            }
        }
    });
    match (held, near) {
        (Some((lowest, highest)), _) if highest - lowest <= HEIGHT_TOLERANCE => SurfaceAt::At(lowest),
        (Some((lowest, highest)), _) => SurfaceAt::Folded { lowest, highest },
        (None, Some((.., z))) => SurfaceAt::At(z),
        (None, None) => SurfaceAt::Beyond,
    }
}

/// The leg length, and the corner where the legs meet, when the triangle is
/// half of a square lattice cell: two equal legs, one along x and one along
/// y.
fn cell_leg(corners: [DVec2; 3]) -> Option<(f64, DVec2)> {
    for at in 0..3 {
        let (corner, next, previous) = (corners[at], corners[(at + 1) % 3], corners[(at + 2) % 3]);
        let (a, b) = (next - corner, previous - corner);
        let along = |leg: DVec2| (leg.y == 0.0 && leg.x != 0.0) || (leg.x == 0.0 && leg.y != 0.0);
        if along(a) && along(b) && (a.x == 0.0) != (b.x == 0.0) {
            let (first, second) = (a.length(), b.length());
            if (first - second).abs() <= first * NODE_TOLERANCE {
                return Some((first, corner));
            }
        }
    }
    None
}
