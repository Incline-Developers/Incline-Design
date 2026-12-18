//! Boolean operations on closed design strings: opening the dialog on the
//! selection, and running one as a job that adds its strings to the project.
//! The geometry is `model::polygon_boolean`; this is what turns design
//! objects into its rings and its rings back into design objects.

use glam::{DVec2, DVec3};

use crate::{
    app::App,
    i18n::tr,
    model::{
        Command, Layer, LayerId, Object, ObjectColor, ObjectId, PolyVertex, SceneEntityId,
        folders::SectionKind,
        geometry::{bulge_arc_parameters, circle_polyline_vertices, polyline_exact_area_xy, tessellate_polyline_bulges_spaced},
        polygon_boolean::{self, BooleanOp, BooleanResult},
    },
    ui::dialogs::polygon_boolean::{BooleanOutputLayer, DEFAULT_ARC_SPACING, PolygonBooleanDialog, PolygonBooleanRequest, arc_points_added, height_rule_name, operation_name},
    userspace_log, userspace_warn,
};

/// A closed design string as an operation takes it: its outline (arcs and
/// all) and the layer it is on.
#[derive(Clone, Debug)]
struct Source {
    id: ObjectId,
    verts: Vec<PolyVertex>,
    layer: LayerId,
}

/// The outline of an object an operation can take: a closed polyline, or a
/// circle as the two half-circle arcs the app draws one with.
fn source_of(object: &Object) -> Option<Source> {
    match object {
        Object::Polyline {
            id, layer, verts, closed: true, ..
        } => Some(Source {
            id: *id,
            verts: verts.clone(),
            layer: *layer,
        }),
        Object::Circle { id, layer, center, radius, .. } => circle_polyline_vertices(*center, *radius, DVec2::X).map(|verts| Source {
            id: *id,
            verts: verts.to_vec(),
            layer: *layer,
        }),
        _ => None,
    }
}

/// The length of every arc in a closed outline.
fn arc_lengths(verts: &[PolyVertex]) -> impl Iterator<Item = f64> + '_ {
    (0..verts.len()).filter_map(|index| {
        let (start, end) = (verts[index], verts[(index + 1) % verts.len()]);
        bulge_arc_parameters(start.pos, end.pos, start.bulge).map(|(_, _, sweep, radius)| radius * sweep.abs())
    })
}

impl<'a> App<'a> {
    /// The closed strings in the selection, in the order they were chosen
    /// where that is known, and how many open polylines it also held.
    fn boolean_sources_in_selection(&self) -> (Vec<ObjectId>, usize) {
        let (mut closed, mut open) = (Vec::new(), 0);
        let mut handles: Vec<ObjectId> = self
            .editor
            .selected_handles
            .iter()
            .filter_map(|handle| match handle {
                SceneEntityId::Object(id) => Some(*id),
                _ => None,
            })
            .collect();
        // A set has no order; ids do, and follow the order things were drawn.
        handles.sort_unstable_by_key(|id| id.0);
        for id in handles {
            match self.scene_document.get_object(id) {
                Some(object) if source_of(object).is_some() => closed.push(id),
                Some(Object::Polyline { closed: false, .. }) => open += 1,
                _ => {}
            }
        }
        (closed, open)
    }

    /// Open a Boolean operation's dialog on the selection, or point the open
    /// one at it, keeping the choices already made.
    pub(crate) fn open_polygon_boolean(&mut self, op: BooleanOp) {
        let (object_ids, open_strings) = self.boolean_sources_in_selection();
        let sources: Vec<Source> = object_ids.iter().filter_map(|id| self.scene_document.get_object(*id).and_then(source_of)).collect();
        let first_layer = sources
            .first()
            .and_then(|source| self.scene_document.layer(source.layer).map(|layer| (layer.id, layer.name.clone())));
        let arc_lengths: Vec<f64> = sources.iter().flat_map(|source| arc_lengths(&source.verts).collect::<Vec<_>>()).collect();
        let previous = self.editor.polygon_boolean_dialog.take().filter(|dialog| dialog.op == op);
        let default_name = first_layer
            .as_ref()
            .map(|(_, name)| tr!("boolean-daughter-layer-name", layer = name.clone(), operation = operation_name(op)))
            .unwrap_or_else(|| operation_name(op));
        self.editor.polygon_boolean_dialog = Some(match previous {
            Some(previous) => PolygonBooleanDialog {
                object_ids,
                open_strings,
                first_layer,
                arc_lengths,
                ..previous
            },
            None => PolygonBooleanDialog {
                op,
                object_ids,
                open_strings,
                first_layer,
                arc_lengths,
                arc_spacing: DEFAULT_ARC_SPACING,
                heights: polygon_boolean::HeightRule::Highest,
                set_rl: self.editor.z_input,
                output: BooleanOutputLayer::FirstInput,
                new_layer_name: default_name,
            },
        });
    }

    /// Run an operation as a job, then add its strings to the layer asked for.
    /// The strings it was given are left as they are.
    pub(crate) fn run_polygon_boolean(&mut self, request: PolygonBooleanRequest) {
        let sources: Vec<Source> = request.object_ids.iter().filter_map(|id| self.scene_document.get_object(*id).and_then(source_of)).collect();
        let Some(first) = sources.first().cloned() else {
            userspace_warn!("{}", tr!("boolean-nothing-to-combine"));
            return;
        };
        let Some(project_runtime_id) = self.workspace.active_project().map(|project| project.runtime_id) else {
            return;
        };
        let op = request.op;
        let spacing = request.arc_spacing;
        let heights = request.heights;
        let compute_sources = sources.clone();
        let compute = move |_cancel: &crate::app::jobs::CancelFlag| -> anyhow::Result<(BooleanResult, f64)> {
            let strings: Vec<Vec<DVec3>> = compute_sources
                .iter()
                .map(|source| tessellate_polyline_bulges_spaced(&source.verts, true, spacing))
                .collect();
            // Results are laid flat at one RL, chosen from the strings' own
            // points or typed. The engine still gives every point an RL; the
            // chosen one replaces them all.
            let rl = polygon_boolean::flat_rl(&strings, heights);
            let mut result = polygon_boolean::combine(op, &strings, &[], heights);
            for point in result.strings.iter_mut().flatten() {
                point.z = rl;
            }
            result.disputed_heights = 0;
            let result = (result, rl);
            Ok(result)
        };
        let apply = move |app: &mut App, result: anyhow::Result<(BooleanResult, f64)>| {
            let (result, rl) = match result {
                Ok(result) => result,
                Err(error) => {
                    userspace_warn!("{}", tr!("boolean-failed", error = format!("{error:#}")));
                    return;
                }
            };
            app.add_boolean_result(project_runtime_id, &request, &sources, &first, result, rl);
        };
        self.spawn_job(tr!("boolean-running", operation = operation_name(op)), Vec::new(), compute, apply);
    }

    fn add_boolean_result(&mut self, project_runtime_id: u32, request: &PolygonBooleanRequest, sources: &[Source], first: &Source, result: BooleanResult, rl: f64) {
        let operation = operation_name(request.op);
        if result.strings.is_empty() {
            userspace_log!("{}", tr!("boolean-made-nothing", operation = operation.clone()));
            return;
        }
        let project_is_active = self.workspace.active_project().is_some_and(|project| project.runtime_id == project_runtime_id);
        let locked = self.editor.locked_layers.clone();
        // New strings are drawn in the viewport bar's colour, fill and line
        // weight, as Fuse, Pit Design and Text draw theirs.
        let color = ObjectColor::Fixed(self.editor.tool_line_color);
        let fill = self.editor.tool_hatch.to_fill_style();
        let line_weight = self.editor.tool_line_weight;
        let Some(project) = self.workspace.projects.iter_mut().find(|project| project.runtime_id == project_runtime_id) else {
            userspace_warn!("{}", tr!("boolean-discarded-project-closed", operation = operation.clone()));
            return;
        };
        let document = &mut project.project.document;

        // A new layer is made with the strings, in one step that undoes as one.
        let (layer_id, layer_name, new_layer) = match request.output {
            BooleanOutputLayer::FirstInput | BooleanOutputLayer::Existing(_) => {
                let id = match request.output {
                    BooleanOutputLayer::Existing(id) => id,
                    _ => first.layer,
                };
                match document.layer(id) {
                    Some(layer) if !locked.contains(&id) && layer.reference.is_none() => (id, layer.name.clone(), None),
                    _ => {
                        userspace_warn!("{}", tr!("boolean-layer-not-writable", operation = operation.clone()));
                        return;
                    }
                }
            }
            BooleanOutputLayer::Daughter | BooleanOutputLayer::New => {
                let parent = document.layer(first.layer).cloned();
                let base = if request.output == BooleanOutputLayer::New {
                    request.new_layer_name.clone()
                } else {
                    let parent_name = parent.as_ref().map(|layer| layer.name.clone()).unwrap_or_default();
                    tr!("boolean-daughter-layer-name", layer = parent_name, operation = operation.clone())
                };
                // The daughter's name is made, not typed, so a clash is
                // settled by numbering it rather than by refusing.
                let mut name = base.clone();
                let mut number = 2;
                while document.layer_id_by_name(&name).is_some() {
                    if request.output == BooleanOutputLayer::New {
                        userspace_warn!("{}", tr!("err-surf-contour-layer-exists", name = name.clone()));
                        return;
                    }
                    name = format!("{base} {number}");
                    number += 1;
                }
                let folder = if request.output == BooleanOutputLayer::Daughter {
                    parent.as_ref().and_then(|layer| layer.folder)
                } else {
                    None
                };
                let id = document.allocate_layer_id();
                let layer = Layer {
                    id,
                    name: name.clone(),
                    color_index: None,
                    color: [1.0, 1.0, 1.0, 1.0],
                    loaded: true,
                    hidden: false,
                    elevation: 0.0,
                    folder,
                    section: SectionKind::natural_layer(),
                    reference: None,
                };
                (id, name, Some(layer))
            }
        };

        let objects: Vec<Object> = result
            .strings
            .iter()
            .map(|string| Object::Polyline {
                id: document.allocate_object_id(),
                layer: layer_id,
                verts: string.iter().copied().map(PolyVertex::straight).collect(),
                closed: true,
                color,
                fill,
                line_weight,
            })
            .collect();
        let new_ids: Vec<ObjectId> = objects.iter().map(Object::id).collect();
        let command = match new_layer {
            Some(layer) => Command::AddLayerSnapshot { layer, objects },
            None => Command::Batch(objects.into_iter().map(Command::AddObject).collect()),
        };
        self.execute_edit_for(project_runtime_id, command);
        if project_is_active {
            self.editor.active_layer = Some(layer_id);
            self.editor.selected_handles = new_ids.iter().map(|&id| SceneEntityId::Object(id)).collect();
        }
        self.report_boolean_result(request, sources, &result, &layer_name, rl);
        self.invalidate_geometry();
    }

    /// Say what the operation did, including everything it changed that the
    /// user did not draw: the points arcs became and what that did to areas,
    /// and the RL the result was laid flat at.
    fn report_boolean_result(&self, request: &PolygonBooleanRequest, sources: &[Source], result: &BooleanResult, layer_name: &str, rl: f64) {
        let operation = operation_name(request.op);
        userspace_log!(
            "{}",
            tr!(
                "boolean-made-strings",
                operation = operation.clone(),
                inputs = sources.len().to_string(),
                strings = result.strings.len().to_string(),
                layer = layer_name.to_string()
            )
        );
        if result.holes > 0 {
            userspace_log!("{}", tr!("boolean-holes-keyholed", holes = result.holes.to_string()));
        }
        let points_in: usize = sources.iter().map(|source| source.verts.len()).sum();
        let points_out: usize = result.strings.iter().map(Vec::len).sum();
        userspace_log!("{}", tr!("boolean-point-counts", points_in = points_in.to_string(), points_out = points_out.to_string()));
        if result.dropped_points > 0 {
            userspace_log!("{}", tr!("boolean-dropped-in-line", count = result.dropped_points.to_string()));
        }

        for source in sources {
            let arcs: Vec<f64> = arc_lengths(&source.verts).collect();
            if arcs.is_empty() {
                continue;
            }
            let exact = polyline_exact_area_xy(&source.verts).abs();
            let pointed = crate::model::arrangement::signed_area(
                &tessellate_polyline_bulges_spaced(&source.verts, true, request.arc_spacing)
                    .iter()
                    .map(|point| point.truncate())
                    .collect::<Vec<_>>(),
            )
            .abs();
            userspace_log!(
                "{}",
                tr!(
                    "boolean-arc-area-change",
                    id = source.id.0.to_string(),
                    arcs = arcs.len().to_string(),
                    points = arc_points_added(&arcs, request.arc_spacing).to_string(),
                    spacing = format!("{:.3}", request.arc_spacing),
                    exact = format!("{exact:.3}"),
                    pointed = format!("{pointed:.3}"),
                    difference = format!("{:.3}", pointed - exact)
                )
            );
        }
        userspace_log!("{}", tr!("boolean-laid-flat", rl = format!("{rl:.3}"), rule = height_rule_name(request.heights)));
    }
}
