use crate::{
    app::App,
    logging::CommandReportSpec,
    model::{Command, Object, PolyVertex, SceneEntityId},
    ui::state::{ActiveTool, BatterBermMode, BatterBermPreviewKey},
};

/// Bounds the maximum-depth search for open strings, which do not collapse
/// under a parallel offset. Closed pit/stockpile boundaries normally stop
/// naturally much earlier.
const BATTER_BERM_SEARCH_LIMIT: u32 = 4_096;

impl<'a> App<'a> {
    pub(crate) fn open_batter_berm_dialog(&mut self) {
        let object_id = self.editor.selected_handles.iter().find_map(|h| match h {
            SceneEntityId::Object(id)
                if self
                    .workspace
                    .active_document()
                    .and_then(|document| document.get_object(*id))
                    .is_some_and(|object| matches!(object, Object::Polyline { .. } | Object::Circle { .. })) =>
            {
                Some(*id)
            }
            _ => None,
        });
        if let Some(id) = object_id {
            if !self.activate_project_for_object(id) {
                return;
            }
            self.editor.batter_berm_target_id = Some(id);
            self.editor.batter_berm_dialog_open = true;
            self.editor.batter_berm_preview_key = None;
            self.editor.tool_highlight_id = Some(id);
            let closed = self.active_document().get_object(id).and_then(Object::string_geometry).is_some_and(|(_, closed)| closed);
            self.editor.batter_berm_preview_closed = closed;
            self.invalidate_geometry();
        }
    }

    pub(crate) fn pick_batter_berm_target(&mut self) {
        let picked = self.pick_under_cursor();
        if let Some((SceneEntityId::Object(id), _)) = picked
            && self.activate_project_for_object(id)
            && matches!(self.active_document().get_object(id), Some(Object::Polyline { .. } | Object::Circle { .. }))
        {
            self.editor.batter_berm_target_id = Some(id);
            self.editor.batter_berm_dialog_open = true;
            self.editor.batter_berm_preview_key = None;
            self.editor.tool_highlight_id = Some(id);
            let closed = self.active_document().get_object(id).and_then(Object::string_geometry).is_some_and(|(_, closed)| closed);
            self.editor.batter_berm_preview_closed = closed;
            self.invalidate_geometry();
        }
    }

    /// Recompute preview rings from current dialog inputs. Called every render frame while open.
    pub(crate) fn update_batter_berm_preview(&mut self) {
        if !self.editor.batter_berm_dialog_open {
            return;
        }
        let Some(object_id) = self.editor.batter_berm_target_id else {
            return;
        };
        if !self.activate_project_for_object(object_id) {
            return;
        }

        let document_revision = self.active_document().revision();
        let berm_width = self.editor.batter_berm_width;
        let angle_deg = self.editor.batter_berm_angle;
        let bench_height = self.editor.batter_berm_bench_height;
        let benches = self.editor.batter_berm_benches;
        let mode = self.editor.batter_berm_mode;
        let direction_up = self.editor.batter_berm_direction_up;
        let preview_key = BatterBermPreviewKey {
            target_id: object_id,
            document_revision,
            width: berm_width,
            angle: angle_deg,
            bench_height,
            benches,
            mode,
            direction_up,
        };
        if self.editor.batter_berm_preview_key == Some(preview_key) {
            return;
        }

        let Some(object) = self.active_document().get_object(object_id) else {
            return;
        };
        let source_circle = object.circle();
        let Some((src_verts, closed)) = object.tessellated_path() else {
            return;
        };

        self.editor.batter_berm_source_world = src_verts.clone();
        if !berm_width.is_finite() || berm_width <= 0.0 || !angle_deg.is_finite() || angle_deg <= 0.0 || angle_deg >= 90.0 || !bench_height.is_finite() || bench_height <= 0.0 {
            self.editor.batter_berm_max_benches = 0;
            self.editor.batter_berm_rings_world.clear();
            self.editor.batter_berm_ring_circles = None;
            self.editor.batter_berm_preview_key = Some(preview_key);
            return;
        }

        let (side, delta_height, outward) = mode_to_side_and_dz(&src_verts, closed, mode, direction_up, bench_height);
        let batter_horiz = batter_horizontal_dist(angle_deg, bench_height);
        // Benching a circle is concentric circles, so the rings are computed
        // from the radius rather than offset off a flattened polygon - the
        // source of the polylines this tool used to hand back for a circle.
        let generation = match source_circle {
            Some((center, radius)) => compute_batter_berm_circles(
                center,
                radius,
                BatterBermGenerationParams {
                    closed,
                    side,
                    outward,
                    batter_horiz,
                    berm_width,
                    delta_height,
                    requested_benches: None,
                    hard_limit: BATTER_BERM_SEARCH_LIMIT,
                },
            ),
            None => compute_batter_berm_rings(
                &src_verts,
                BatterBermGenerationParams {
                    closed,
                    side,
                    outward,
                    batter_horiz,
                    berm_width,
                    delta_height,
                    requested_benches: None,
                    hard_limit: BATTER_BERM_SEARCH_LIMIT,
                },
                || false,
            ),
        };
        self.editor.batter_berm_max_benches = generation.completed_benches;
        self.editor.batter_berm_benches = if generation.completed_benches == 0 {
            0
        } else {
            benches.clamp(1, generation.completed_benches)
        };
        let preview_ring_count = usize::try_from(self.editor.batter_berm_benches).unwrap_or(usize::MAX / 2).saturating_mul(2);
        self.editor.batter_berm_ring_circles = generation.circles.map(|circles| circles.into_iter().take(preview_ring_count).collect());
        self.editor.batter_berm_rings_world = generation.rings.into_iter().take(preview_ring_count).collect();
        self.editor.batter_berm_preview_closed = closed;
        self.editor.batter_berm_preview_key = Some(BatterBermPreviewKey {
            benches: self.editor.batter_berm_benches,
            ..preview_key
        });
    }

    /// Commit all rings from the current preview as new polylines.
    pub(crate) fn commit_batter_berm(&mut self) {
        let Some(object_id) = self.editor.batter_berm_target_id else {
            return;
        };
        if !self.activate_project_for_object(object_id) {
            return;
        }

        if self.editor.batter_berm_rings_world.is_empty() {
            return;
        }

        let Some(object) = self.active_document().get_object(object_id) else {
            return;
        };
        let (layer, color) = (object.layer(), object.color());
        let (Some(fill), Some(line_weight)) = (object.fill(), object.line_weight()) else {
            return;
        };
        let closed = object.string_geometry().is_some_and(|(_, closed)| closed);

        let rings = self.editor.batter_berm_rings_world.clone();
        let ring_circles = self.editor.batter_berm_ring_circles.clone();
        let generate_surface = self.editor.batter_berm_generate_surface;

        // When auto-surface generation is requested, validate and build the
        // entire continuous mesh before mutating the document or allocating ids.
        let surface_build = if generate_surface {
            let Some((src_verts, path_closed)) = object.tessellated_path() else {
                crate::userspace_warn!(
                    "{}",
                    crate::i18n::tr!("err-batter-berm-surface-failed", reason = crate::i18n::tr!("err-batter-berm-invalid-source"))
                );
                return;
            };
            let surface_name = crate::i18n::tr!("edit-batter-berm-surface-name");
            match build_batter_berm_surface(&src_verts, &rings, path_closed, surface_name) {
                Ok(built) => Some(built),
                Err(error) => {
                    crate::userspace_warn!("{}", crate::i18n::tr!("err-batter-berm-surface-failed", reason = format!("{error:#}")));
                    return;
                }
            }
        } else {
            None
        };

        let mut commands = {
            let Some(project) = self.workspace.active_project_mut() else {
                return;
            };
            let doc = &mut project.project.document;
            // Benching a circle produced concentric circles, so write them as
            // circles; every other source writes the flattened rings.
            let mut commands = match ring_circles {
                Some(circles) => circles
                    .into_iter()
                    .map(|(center, radius)| {
                        let id = doc.allocate_object_id();
                        Command::AddObject(Object::Circle {
                            id,
                            layer,
                            center,
                            radius,
                            color,
                            fill,
                            line_weight,
                        })
                    })
                    .collect::<Vec<_>>(),
                None => rings
                    .into_iter()
                    .map(|ring_verts| {
                        let new_verts: Vec<PolyVertex> = ring_verts.into_iter().map(PolyVertex::straight).collect();
                        let id = doc.allocate_object_id();
                        Command::AddObject(Object::Polyline {
                            id,
                            layer,
                            verts: new_verts,
                            closed,
                            color,
                            fill,
                            line_weight,
                        })
                    })
                    .collect::<Vec<_>>(),
            };
            if let Some(build) = surface_build.as_ref() {
                for connector_verts in &build.connectors {
                    let id = doc.allocate_object_id();
                    commands.push(Command::AddObject(Object::Polyline {
                        id,
                        layer,
                        verts: connector_verts.iter().copied().map(PolyVertex::straight).collect(),
                        closed: false,
                        color,
                        fill,
                        line_weight,
                    }));
                }
            }
            commands
        };

        let created_tri_id = if let Some(build) = surface_build {
            let section = crate::model::SectionKind::natural_for(crate::model::MemberKind::Triangulation);
            let (ids, tri_commands) = self.add_triangulation_commands(vec![crate::app::commands::triangulation::session::new_triangulation(build.triangulation, section)]);
            commands.extend(tri_commands);
            ids.last().copied()
        } else {
            None
        };

        if !commands.is_empty() {
            self.execute_edit(Command::Batch(commands));
        }
        if let Some(tri_id) = created_tri_id {
            self.active_triangulation = Some(tri_id);
            self.editor.selected_handles.clear();
            self.editor.selected_handles.insert(SceneEntityId::Triangulation(tri_id));
        }

        self.cancel_batter_berm();
        crate::logging::report_completed_action(
            CommandReportSpec::new(crate::i18n::tr!("common-create-batter-berm"), format!("{object_id:?}")),
            crate::i18n::tr!("cmd-batter-berm-created-batter-berm-from-object", object_id = format!("{object_id:?}")),
        );
        self.invalidate_geometry();
    }

    pub(crate) fn cancel_batter_berm(&mut self) {
        self.editor.batter_berm_dialog_open = false;
        self.editor.batter_berm_target_id = None;
        self.editor.batter_berm_rings_world.clear();
        self.editor.batter_berm_ring_circles = None;
        self.editor.batter_berm_source_world.clear();
        self.editor.batter_berm_rings_screen_px.clear();
        self.editor.batter_berm_source_screen_px.clear();
        self.editor.tool_highlight_id = None;
        self.editor.batter_berm_preview_key = None;
        self.editor.active_tool = ActiveTool::None;
        self.invalidate_geometry();
    }
}

/// Resolve the Type + Direction selectors into a horizontal offset side, a
/// per-bench vertical step, and whether the rings expand outward.
///
/// Direction alone sets the vertical sign: `direction_up` rises by
/// `bench_height`, otherwise it falls. The horizontal side is the combination
/// of the two selectors:
///
/// | Type      | Direction | Horizontal |
/// |-----------|-----------|------------|
/// | Pit       | Up        | outward    |
/// | Pit       | Down      | inward     |
/// | Stockpile | Up        | inward     |
/// | Stockpile | Down      | outward    |
fn mode_to_side_and_dz(verts: &[glam::DVec3], closed: bool, mode: BatterBermMode, direction_up: bool, bench_height: f64) -> (f64, f64, bool) {
    let inward = inward_side(verts, closed);
    // Pit + Up and Stockpile + Down step outward; the other two step inward.
    let steps_outward = matches!(mode, BatterBermMode::Pit) == direction_up;
    let side = if steps_outward { -inward } else { inward };
    let delta_z = if direction_up { bench_height } else { -bench_height };
    (side, delta_z, steps_outward)
}

/// Returns the sign that offsets geometry inward for the given polyline.
fn inward_side(verts: &[glam::DVec3], closed: bool) -> f64 {
    if closed && verts.len() >= 3 {
        // Positive offset = left of directed edges = inward for CCW polylines.
        let area = crate::model::geometry::signed_area_xy(verts);
        if area > 0.0 { 1.0 } else { -1.0 }
    } else {
        -1.0
    }
}

/// Horizontal run of the batter face for a given angle and bench height.
fn batter_horizontal_dist(angle_deg: f64, bench_height: f64) -> f64 {
    let tan = angle_deg.to_radians().tan();
    if tan.abs() < 1e-9 { 0.0 } else { bench_height / tan }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatterBermStopReason {
    RequestedCount,
    NoValidBatter,
    NoValidBerm,
    SafetyLimit,
    Cancelled,
}

#[derive(Debug)]
struct BatterBermGeneration {
    /// Complete pairs: toe_0, berm_0, toe_1, berm_1, …
    rings: Vec<Vec<glam::DVec3>>,
    /// Centre and radius per ring when the source is a circle, parallel to
    /// `rings`. `None` for every other source, whose rings are the result.
    circles: Option<Vec<(glam::DVec3, f64)>>,
    completed_benches: u32,
    _stop_reason: BatterBermStopReason,
}

/// Produce batter-and-berm pairs for a circular source.
///
/// Each ring is concentric with the source at the same cumulative design
/// distances the polyline path uses, so a circle benches to circles instead of
/// the many-sided polygons a flattened offset produces. Shrinking rings stop
/// when the radius reaches zero, which is the circular equivalent of the
/// collapse test `valid_offset` performs on a polyline.
fn compute_batter_berm_circles(center: glam::DVec3, radius: f64, params: BatterBermGenerationParams) -> BatterBermGeneration {
    let target = params.requested_benches.unwrap_or(params.hard_limit).min(params.hard_limit);
    let mut rings = Vec::new();
    let mut circles = Vec::new();
    let mut completed_benches = 0;

    while completed_benches < target {
        let level = f64::from(completed_benches + 1);
        let toe_distance = level * params.batter_horiz + f64::from(completed_benches) * params.berm_width;
        let berm_distance = level * (params.batter_horiz + params.berm_width);
        let level_delta_z = level * params.delta_height;
        let ring_center = glam::DVec3::new(center.x, center.y, center.z + level_delta_z);

        let signed = |distance: f64| if params.outward { radius + distance } else { radius - distance };
        let (toe_radius, berm_radius) = (signed(toe_distance), signed(berm_distance));
        if toe_radius <= 1.0e-9 {
            return BatterBermGeneration {
                rings,
                circles: Some(circles),
                completed_benches,
                _stop_reason: BatterBermStopReason::NoValidBatter,
            };
        }
        if berm_radius <= 1.0e-9 {
            return BatterBermGeneration {
                rings,
                circles: Some(circles),
                completed_benches,
                _stop_reason: BatterBermStopReason::NoValidBerm,
            };
        }

        for (ring_radius, _) in [(toe_radius, 0), (berm_radius, 1)] {
            rings.push(crate::model::geometry::tessellate_circle(ring_center, ring_radius));
            circles.push((ring_center, ring_radius));
        }
        completed_benches += 1;
    }

    BatterBermGeneration {
        rings,
        circles: Some(circles),
        completed_benches,
        _stop_reason: BatterBermStopReason::RequestedCount,
    }
}

#[derive(Clone, Copy, Debug)]
struct BatterBermGenerationParams {
    closed: bool,
    side: f64,
    /// `true` when successive rings grow away from the source boundary
    /// (Pit + Up, Stockpile + Down); `false` when they shrink inward.
    outward: bool,
    batter_horiz: f64,
    berm_width: f64,
    delta_height: f64,
    requested_benches: Option<u32>,
    hard_limit: u32,
}

/// Produce complete batter-and-berm pairs. A requested finite count stops
/// after exactly that many pairs; `None` continues until geometry fails.
/// `hard_limit` and `is_cancelled` bound the maximum-depth search, especially
/// for open strings whose offsets do not naturally collapse.
fn compute_batter_berm_rings(src_verts: &[glam::DVec3], params: BatterBermGenerationParams, mut is_cancelled: impl FnMut() -> bool) -> BatterBermGeneration {
    const MAX_OUTPUT_VERTICES: usize = 1_000_000;
    let target = params.requested_benches.unwrap_or(params.hard_limit).min(params.hard_limit);
    let ring_capacity = usize::try_from(target).unwrap_or(usize::MAX / 2).saturating_mul(2);
    let mut rings = Vec::with_capacity(ring_capacity);
    let mut previous = src_verts.to_vec();
    let mut completed_benches = 0;
    let mut output_vertices = 0usize;

    while completed_benches < target {
        if is_cancelled() {
            return BatterBermGeneration {
                rings,
                circles: None,
                completed_benches,
                _stop_reason: BatterBermStopReason::Cancelled,
            };
        }
        let level = f64::from(completed_benches + 1);
        let toe_distance = level * params.batter_horiz + f64::from(completed_benches) * params.berm_width;
        let berm_distance = level * (params.batter_horiz + params.berm_width);
        let level_delta_z = level * params.delta_height;

        // Always offset from the original boundary using cumulative design
        // distances. Recursively offsetting a cleaned intermediate ring loses
        // the original edge constraints when a short side collapses. The
        // cumulative construction lets a new apex move farther than the
        // nominal berm width while the surviving sides remain exactly one
        // berm width apart.
        let toe = clean_offset(batter_ring_offset(src_verts, params.closed, params.side * toe_distance, level_delta_z), params.closed);
        if !valid_offset(&previous, &toe, params.closed, params.outward) {
            return BatterBermGeneration {
                rings,
                circles: None,
                completed_benches,
                _stop_reason: BatterBermStopReason::NoValidBatter,
            };
        }
        if is_cancelled() {
            return BatterBermGeneration {
                rings,
                circles: None,
                completed_benches,
                _stop_reason: BatterBermStopReason::Cancelled,
            };
        }
        let berm = clean_offset(batter_ring_offset(src_verts, params.closed, params.side * berm_distance, level_delta_z), params.closed);
        if !valid_offset(&toe, &berm, params.closed, params.outward) {
            return BatterBermGeneration {
                rings,
                circles: None,
                completed_benches,
                _stop_reason: BatterBermStopReason::NoValidBerm,
            };
        }
        let pair_vertices = toe.len().saturating_add(berm.len());
        if output_vertices.saturating_add(pair_vertices) > MAX_OUTPUT_VERTICES {
            return BatterBermGeneration {
                rings,
                circles: None,
                completed_benches,
                _stop_reason: BatterBermStopReason::SafetyLimit,
            };
        }
        output_vertices += pair_vertices;
        rings.push(toe);
        rings.push(berm.clone());
        previous = berm;
        completed_benches += 1;
    }

    let stop_reason = if params.requested_benches.is_some_and(|count| completed_benches >= count) {
        BatterBermStopReason::RequestedCount
    } else {
        BatterBermStopReason::SafetyLimit
    };
    BatterBermGeneration {
        rings,
        circles: None,
        completed_benches,
        _stop_reason: stop_reason,
    }
}

/// Offset a design ring while retaining both independently offset side
/// endpoints at a concave corner. Joining their infinite lines into one miter
/// makes a re-entrant wedge overlap at later levels; the short bevel edge is
/// the geometrically valid join and keeps both adjacent sides at the requested
/// perpendicular distance.
fn batter_ring_offset(verts: &[glam::DVec3], closed: bool, signed_horiz_dist: f64, z_delta: f64) -> Vec<glam::DVec3> {
    use glam::DVec2;

    if !closed || verts.len() < 3 {
        return crate::model::geometry::geometric_offset(verts, closed, signed_horiz_dist, z_delta);
    }

    const MITER_LIMIT: f64 = 4.0;
    let count = verts.len();
    let mut directions = Vec::with_capacity(count);
    let mut normals = Vec::with_capacity(count);
    for index in 0..count {
        let edge = verts[(index + 1) % count].truncate() - verts[index].truncate();
        let direction = if edge.length_squared() > 1.0e-20 { edge.normalize() } else { DVec2::X };
        directions.push(direction);
        normals.push(DVec2::new(-direction.y, direction.x));
    }

    let mut result = Vec::with_capacity(count + 2);
    for index in 0..count {
        let previous = (index + count - 1) % count;
        let vertex = verts[index];
        let incoming_endpoint = vertex.truncate() + signed_horiz_dist * normals[previous];
        let outgoing_start = vertex.truncate() + signed_horiz_dist * normals[index];
        let turn = crate::model::kernel::orient2d(DVec2::ZERO, directions[previous], directions[index]);
        let is_concave_for_offset = turn * signed_horiz_dist < 0.0;
        let intersection = if is_concave_for_offset {
            None
        } else {
            crate::model::kernel::line_line(incoming_endpoint, directions[previous], outgoing_start, directions[index])
        }
        .filter(|point| signed_horiz_dist.abs() < 1.0e-10 || (*point - vertex.truncate()).length() <= MITER_LIMIT * signed_horiz_dist.abs());
        let z = vertex.z + z_delta;
        if is_concave_for_offset {
            let Some((incoming_cap, outgoing_cap)) = concave_bisector_cap(
                vertex.truncate(),
                signed_horiz_dist,
                [normals[previous], normals[index]],
                [incoming_endpoint, outgoing_start],
                [directions[previous], directions[index]],
            ) else {
                return Vec::new();
            };
            push_distinct_offset_point(&mut result, glam::DVec3::new(incoming_cap.x, incoming_cap.y, z));
            push_distinct_offset_point(&mut result, glam::DVec3::new(outgoing_cap.x, outgoing_cap.y, z));
        } else if let Some(point) = intersection {
            push_distinct_offset_point(&mut result, glam::DVec3::new(point.x, point.y, z));
        } else {
            push_distinct_offset_point(&mut result, glam::DVec3::new(incoming_endpoint.x, incoming_endpoint.y, z));
            push_distinct_offset_point(&mut result, glam::DVec3::new(outgoing_start.x, outgoing_start.y, z));
        }
    }
    if result.len() >= 2 && result[0].truncate().distance_squared(result[result.len() - 1].truncate()) <= crate::model::kernel::XY_TOL.powi(2) {
        result.pop();
    }
    result
}

/// Build the short edge that replaces a concave wedge point. Its line is a
/// full `signed_horiz_dist` from the original point along the inward angle
/// bisector, so consecutive toe/berm caps retain the requested perpendicular
/// spacing. Endpoints are intersections with the independently offset side
/// lines, preserving those sides' design offsets too.
fn concave_bisector_cap(
    vertex: glam::DVec2,
    signed_horiz_dist: f64,
    normals: [glam::DVec2; 2],
    line_points: [glam::DVec2; 2],
    directions: [glam::DVec2; 2],
) -> Option<(glam::DVec2, glam::DVec2)> {
    let side = signed_horiz_dist.signum();
    let inward_bisector = (side * (normals[0] + normals[1])).try_normalize()?;
    let cap_center = vertex + inward_bisector * signed_horiz_dist.abs();
    let cap_direction = glam::DVec2::new(-inward_bisector.y, inward_bisector.x);
    let incoming_cap = crate::model::kernel::line_line(line_points[0], directions[0], cap_center, cap_direction)?;
    let outgoing_cap = crate::model::kernel::line_line(line_points[1], directions[1], cap_center, cap_direction)?;

    // Once the two endpoints meet or exchange order, the wedge has collapsed.
    // Continuing would create the overlapping future benches this join avoids.
    let natural_order = line_points[1] - line_points[0];
    let cap_order = outgoing_cap - incoming_cap;
    if cap_order.dot(natural_order) <= crate::model::kernel::XY_TOL.powi(2) {
        return None;
    }
    Some((incoming_cap, outgoing_cap))
}

fn push_distinct_offset_point(points: &mut Vec<glam::DVec3>, point: glam::DVec3) {
    let duplicate = points
        .last()
        .is_some_and(|previous| previous.truncate().distance_squared(point.truncate()) <= crate::model::kernel::XY_TOL.powi(2));
    if !duplicate {
        points.push(point);
    }
}

/// Validate one generated ring against the one before it. An inward step must
/// shrink and stay inside its predecessor; an outward step (`outward == true`)
/// must grow and fully contain it. Either way the winding must not flip and the
/// smaller ring's vertices plus edge midpoints must lie inside the larger one,
/// which catches a cleaned ring that folded across or escaped the boundary.
fn valid_offset(previous: &[glam::DVec3], next: &[glam::DVec3], closed: bool, outward: bool) -> bool {
    use crate::model::geometry::{point_in_polyline_xy, signed_area_xy};

    if !closed {
        return next.len() >= 2;
    }
    if previous.len() < 3 || next.len() < 3 {
        return false;
    }

    let previous_area = signed_area_xy(previous);
    let next_area = signed_area_xy(next);
    if previous_area.signum() != next_area.signum() {
        return false;
    }
    let area_tolerance = previous_area.abs().max(1.0) * 1e-9;
    let area_grew = next_area.abs() >= previous_area.abs() - area_tolerance;
    let area_shrank = next_area.abs() <= previous_area.abs() + area_tolerance;
    if (outward && area_shrank) || (!outward && area_grew) {
        return false;
    }

    // The inner ring is the predecessor when stepping outward, otherwise the
    // new ring. Every one of its vertices (and edge midpoints) must sit inside
    // the outer ring.
    let (inner, outer) = if outward { (previous, next) } else { (next, previous) };
    for i in 0..inner.len() {
        let a = inner[i];
        let b = inner[(i + 1) % inner.len()];
        if !point_in_polyline_xy(a.truncate(), outer) || !point_in_polyline_xy(a.lerp(b, 0.5).truncate(), outer) {
            return false;
        }
    }
    true
}

fn clean_offset(verts: Vec<glam::DVec3>, closed: bool) -> Vec<glam::DVec3> {
    if closed { crate::model::geometry::remove_self_intersections(verts) } else { verts }
}

struct BatterBermSurfaceBuild {
    /// Side connector polylines joining corresponding endpoints across open
    /// bench/berm strings. Empty for closed strings.
    connectors: Vec<Vec<glam::DVec3>>,
    /// Single continuous native triangulation spanning every generated bench and berm.
    triangulation: crate::model::triangulation::GeneratedTriangulation,
}

/// Remove consecutive duplicate vertices (and a trailing duplicate matching the
/// first vertex on closed rings) without altering any surviving vertex position.
fn deduplicate_consecutive(verts: &[glam::DVec3], closed: bool) -> Vec<glam::DVec3> {
    let mut cleaned = Vec::with_capacity(verts.len());
    for &point in verts {
        let same_as_last = cleaned.last().is_some_and(|prev: &glam::DVec3| *prev == point);
        if !same_as_last {
            cleaned.push(point);
        }
    }
    if closed && cleaned.len() > 1 && cleaned.first() == cleaned.last() {
        cleaned.pop();
    }
    cleaned
}

/// Build one continuous native surface directly from the source polyline and all
/// generated bench/berm rings, reusing the shared constrained Delaunay builder
/// so adjacent bands share exact vertices and edges without intermediate meshes.
fn build_batter_berm_surface(source_verts: &[glam::DVec3], generated_rings: &[Vec<glam::DVec3>], closed: bool, name: String) -> anyhow::Result<BatterBermSurfaceBuild> {
    use crate::{
        app::commands::triangulation::{creation, session},
        model::geometry::signed_area_xy,
        ui::state::TriSurfaceType,
    };

    let min_verts = if closed { 3 } else { 2 };
    if generated_rings.is_empty() {
        anyhow::bail!(crate::i18n::tr!("err-batter-berm-empty-ring", min = min_verts.to_string()));
    }

    let mut ordered = Vec::with_capacity(generated_rings.len() + 1);
    let clean_source = deduplicate_consecutive(source_verts, closed);
    if clean_source.len() < min_verts {
        anyhow::bail!(crate::i18n::tr!("err-batter-berm-invalid-source"));
    }
    ordered.push(clean_source);

    for ring in generated_rings {
        let cleaned = deduplicate_consecutive(ring, closed);
        if cleaned.len() < min_verts {
            anyhow::bail!(crate::i18n::tr!("err-batter-berm-empty-ring", min = min_verts.to_string()));
        }
        ordered.push(cleaned);
    }

    let (vertices, faces, connectors) = if closed {
        for ring in &ordered {
            if signed_area_xy(ring).abs() <= 1.0e-12 {
                anyhow::bail!(crate::i18n::tr!("err-batter-berm-degenerate-boundary"));
            }
        }
        // Inward steps shrink from the source ring down to the last berm ring;
        // outward steps expand away from the source ring. Pick the smaller of
        // the two endpoint rings as the open inner hole so only the benches and
        // berms are triangulated.
        let first_area = signed_area_xy(&ordered[0]).abs();
        let last_area = signed_area_xy(ordered.last().expect("non-empty")).abs();
        let inner_ring = if first_area <= last_area { &ordered[0] } else { ordered.last().expect("non-empty") };
        let (vertices, faces) = creation::cdt_surface_from_non_crossing_breaklines(&ordered, &[], Some(inner_ring))?;
        (vertices, faces, Vec::new())
    } else {
        // Connect corresponding start and end vertices in bench/berm order to
        // form the closed outer contour around every open string, with the
        // intermediate strings preserved verbatim as internal breaklines.
        let start_connector: Vec<glam::DVec3> = ordered.iter().map(|ring| ring[0]).collect();
        let end_connector: Vec<glam::DVec3> = ordered.iter().map(|ring| *ring.last().expect("ring has >= 2 vertices")).collect();

        let mut outer = Vec::new();
        outer.extend_from_slice(&ordered[0]);
        for ring in ordered.iter().skip(1) {
            outer.push(*ring.last().expect("ring has >= 2 vertices"));
        }
        for &point in ordered.last().expect("non-empty").iter().rev().skip(1) {
            outer.push(point);
        }
        for ring in ordered.iter().rev().skip(1).take(ordered.len().saturating_sub(2)) {
            outer.push(ring[0]);
        }
        let outer = deduplicate_consecutive(&outer, true);
        if outer.len() < 3 || signed_area_xy(&outer).abs() <= 1.0e-12 {
            anyhow::bail!(crate::i18n::tr!("err-batter-berm-degenerate-boundary"));
        }

        let constraints: Vec<Vec<glam::DVec3>> = if ordered.len() > 2 { ordered[1..ordered.len() - 1].to_vec() } else { Vec::new() };
        let (vertices, faces) = creation::cdt_surface_from_non_crossing_breaklines(std::slice::from_ref(&outer), &constraints, None)?;
        (vertices, faces, vec![start_connector, end_connector])
    };

    let triangulation = session::build_generated_triangulation(name, vertices, faces, TriSurfaceType::Surface, |_| Vec::new())?;
    Ok(BatterBermSurfaceBuild { connectors, triangulation })
}
