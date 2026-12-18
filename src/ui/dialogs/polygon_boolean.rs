//! The Boolean dialog: the closed strings to combine (and, for the operations
//! that cut, the strings to cut them by), how far apart the points along their
//! arcs go, the RL the result is laid flat at, and the layer it goes on.

use crate::{
    i18n::tr,
    model::{
        LayerId, ObjectId,
        geometry::bulge_segment_count,
        polygon_boolean::{BooleanOp, HeightRule},
    },
    ui::{
        state::{EditorState, SelectionPickTool, UiCommand, UiProjectView},
        widgets::menu::{self, DragableMenu, MenuButton, MenuFieldCombo, MenuFieldF64, MenuFieldText, picked_selection_field},
    },
};

/// The default spacing of the points an arc becomes: what the app already
/// spaces them by when it measures a string's area.
pub(crate) const DEFAULT_ARC_SPACING: f64 = 0.15;

/// Where the result goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BooleanOutputLayer {
    /// The layer of the first string chosen.
    FirstInput,
    /// A new layer named after the first string's, beside it in the explorer.
    Daughter,
    Existing(LayerId),
    /// A new layer with a name the user types.
    New,
}

/// A Boolean operation being set up.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PolygonBooleanDialog {
    pub(crate) op: BooleanOp,
    /// The closed strings it will combine.
    pub(crate) object_ids: Vec<ObjectId>,
    /// The closed strings the others are cut by, for operations that take a
    /// second set.
    pub(crate) clip_ids: Vec<ObjectId>,
    /// Polylines in the selection that are open, and so left out.
    pub(crate) open_strings: usize,
    /// The layer of the first string, named by the output choices.
    pub(crate) first_layer: Option<(LayerId, String)>,
    /// The length of every arc in the strings, so the dialog can say how many
    /// points they will become as the spacing changes.
    pub(crate) arc_lengths: Vec<f64>,
    pub(crate) arc_spacing: f64,
    /// Which RL the result is laid flat at.
    pub(crate) heights: HeightRule,
    /// The RL typed for [`HeightRule::Set`], kept while another is chosen.
    pub(crate) set_rl: f64,
    pub(crate) output: BooleanOutputLayer,
    pub(crate) new_layer_name: String,
}

/// What the dialog asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PolygonBooleanRequest {
    pub(crate) op: BooleanOp,
    pub(crate) object_ids: Vec<ObjectId>,
    pub(crate) clip_ids: Vec<ObjectId>,
    pub(crate) arc_spacing: f64,
    pub(crate) heights: HeightRule,
    pub(crate) output: BooleanOutputLayer,
    pub(crate) new_layer_name: String,
}

pub(crate) fn operation_name(op: BooleanOp) -> String {
    match op {
        BooleanOp::Union => tr!("boolean-union"),
        BooleanOp::Intersection => tr!("boolean-intersection"),
    }
}

pub(crate) fn height_rule_name(rule: HeightRule) -> String {
    match rule {
        HeightRule::Highest => tr!("boolean-height-highest"),
        HeightRule::Lowest => tr!("boolean-height-lowest"),
        HeightRule::Average => tr!("boolean-height-average"),
        HeightRule::Set(_) => tr!("boolean-height-set"),
        HeightRule::EachString => tr!("boolean-height-each-string"),
    }
}

/// How many points the arcs gain at `spacing`: each arc's own two ends are
/// already points of the string.
pub(crate) fn arc_points_added(arc_lengths: &[f64], spacing: f64) -> usize {
    arc_lengths.iter().map(|&length| bulge_segment_count(length, Some(spacing)) - 1).sum()
}

const FIELD_WIDTH: f32 = 190.0;

pub(crate) fn draw_polygon_boolean_dialog(ui: &mut egui::Ui, editor: &mut EditorState, project: &UiProjectView, commands: &mut Vec<UiCommand>) {
    // Hidden while its Pick has the viewport.
    if editor.selection_pick.is_some() {
        return;
    }
    let Some(active_project) = project.projects.iter().find(|entry| entry.is_active) else {
        editor.polygon_boolean_dialog = None;
        return;
    };
    let Some(dialog) = editor.polygon_boolean_dialog.as_mut() else {
        return;
    };

    // Strings are only written to the project's own layers that can be edited:
    // never one a data reference shows, nor a locked one.
    let writable = |id: LayerId| !editor.locked_layers.contains(&id) && active_project.layers.iter().any(|layer| layer.id == id && layer.reference.is_none());
    let own_layers: Vec<_> = active_project.layers.iter().filter(|layer| writable(layer.id)).collect();
    if let BooleanOutputLayer::Existing(id) = dialog.output
        && !writable(id)
    {
        dialog.output = BooleanOutputLayer::New;
    }

    let first_name = dialog.first_layer.as_ref().map(|(_, name)| name.clone()).unwrap_or_default();
    let first_writable = dialog.first_layer.as_ref().is_some_and(|(id, _)| writable(*id));
    if dialog.output == BooleanOutputLayer::FirstInput && !first_writable {
        dialog.output = BooleanOutputLayer::Daughter;
    }
    let label_for = |output: BooleanOutputLayer| match output {
        BooleanOutputLayer::FirstInput => tr!("boolean-output-first-layer", layer = first_name.clone()),
        BooleanOutputLayer::Daughter => tr!("boolean-output-daughter-layer", layer = first_name.clone()),
        BooleanOutputLayer::Existing(id) => own_layers.iter().find(|layer| layer.id == id).map(|layer| layer.name.clone()).unwrap_or_default(),
        BooleanOutputLayer::New => tr!("tri-new-layer"),
    };
    let mut output_options = Vec::new();
    if first_writable {
        output_options.push(BooleanOutputLayer::FirstInput);
    }
    if dialog.first_layer.is_some() {
        output_options.push(BooleanOutputLayer::Daughter);
    }
    output_options.push(BooleanOutputLayer::New);
    output_options.extend(own_layers.iter().map(|layer| BooleanOutputLayer::Existing(layer.id)));

    let new_name = dialog.new_layer_name.trim().to_owned();
    let name_taken = dialog.output == BooleanOutputLayer::New && active_project.layers.iter().any(|layer| layer.name == new_name);
    let name_missing = dialog.output == BooleanOutputLayer::New && new_name.is_empty();
    let spacing_valid = dialog.arc_spacing.is_finite() && dialog.arc_spacing > 0.0;
    let clip_missing = dialog.op.takes_second_set() && dialog.clip_ids.is_empty();
    let can_apply = !dialog.object_ids.is_empty() && !clip_missing && spacing_valid && !name_taken && !name_missing && dialog.set_rl.is_finite();

    let mut close = false;
    let mut apply = false;
    let mut open = true;
    DragableMenu::new("polygon_boolean_dialog", tr!("boolean-title", operation = operation_name(dialog.op)))
        .open(&mut open)
        .min_width(360.0)
        .max_width(380.0)
        .show(ui.ctx(), |ui| {
            if picked_selection_field(
                ui,
                tr!("boolean-strings"),
                tr!("boolean-closed-strings-count", count = dialog.object_ids.len().to_string()),
                tr!("boolean-strings-help"),
                FIELD_WIDTH,
            ) {
                commands.push(UiCommand::BeginSelectionPick(SelectionPickTool::PolygonBoolean { clip: false }));
            }
            if dialog.op.takes_second_set()
                && picked_selection_field(
                    ui,
                    tr!("boolean-clip-by"),
                    tr!("boolean-closed-strings-count", count = dialog.clip_ids.len().to_string()),
                    tr!("boolean-clip-by-help"),
                    FIELD_WIDTH,
                )
            {
                commands.push(UiCommand::BeginSelectionPick(SelectionPickTool::PolygonBoolean { clip: true }));
            }
            if dialog.open_strings > 0 {
                ui.label(tr!("boolean-open-strings-left-out", count = dialog.open_strings.to_string()));
            }

            if !dialog.arc_lengths.is_empty() {
                MenuFieldF64::new(tr!("boolean-arc-spacing"), &mut dialog.arc_spacing, 0.001..=1000.0)
                    .suffix(" m")
                    .help_text(tr!("boolean-arc-spacing-help"))
                    .width(120.0)
                    .show(ui);
                if spacing_valid {
                    ui.label(tr!(
                        "boolean-arcs-become-points",
                        arcs = dialog.arc_lengths.len().to_string(),
                        points = arc_points_added(&dialog.arc_lengths, dialog.arc_spacing).to_string()
                    ));
                }
            }

            let mut rules = vec![HeightRule::Highest, HeightRule::Lowest, HeightRule::Average, HeightRule::Set(dialog.set_rl)];
            if dialog.op.takes_second_set() {
                rules.insert(0, HeightRule::EachString);
            }
            let heights_label = height_rule_name(dialog.heights);
            MenuFieldCombo::new(
                "polygon_boolean_heights",
                tr!("boolean-result-rl"),
                &mut dialog.heights,
                heights_label,
                rules.into_iter().map(|rule| (rule, height_rule_name(rule).into())),
            )
            .help_text(tr!("boolean-result-rl-help"))
            .width(FIELD_WIDTH)
            .show(ui);
            if let HeightRule::Set(_) = dialog.heights {
                MenuFieldF64::new(tr!("boolean-set-rl"), &mut dialog.set_rl, f64::MIN..=f64::MAX).width(120.0).show(ui);
                dialog.heights = HeightRule::Set(dialog.set_rl);
            }

            let output_label = label_for(dialog.output);
            MenuFieldCombo::new(
                "polygon_boolean_output",
                tr!("tri-output-layer"),
                &mut dialog.output,
                output_label,
                output_options.iter().map(|&output| (output, label_for(output).into())),
            )
            .width(FIELD_WIDTH)
            .show(ui);
            if dialog.output == BooleanOutputLayer::New {
                MenuFieldText::new(tr!("tri-new-layer-name"), &mut dialog.new_layer_name).width(FIELD_WIDTH).show(ui);
                if name_taken {
                    ui.colored_label(egui::Color32::LIGHT_RED, tr!("tri-layer-already-exists-select-above"));
                }
            }
            ui.label(tr!("boolean-originals-kept"));

            ui.add_space(4.0);
            let submitted = menu::dialog_confirmed(ui.ctx());
            let cancelled = menu::dialog_cancelled(ui.ctx());
            menu::menu_actions(ui, |ui| {
                if (submitted || ui.add(MenuButton::new(tr!("edit-apply")).primary().enabled(can_apply)).clicked()) && can_apply {
                    apply = true;
                }
                if ui.add(MenuButton::new(tr!("common-cancel"))).clicked() || cancelled {
                    close = true;
                }
            });
        });

    if apply {
        commands.push(UiCommand::RunPolygonBoolean(PolygonBooleanRequest {
            op: dialog.op,
            object_ids: dialog.object_ids.clone(),
            clip_ids: dialog.clip_ids.clone(),
            arc_spacing: dialog.arc_spacing,
            heights: dialog.heights,
            output: dialog.output,
            new_layer_name: new_name,
        }));
        editor.polygon_boolean_dialog = None;
    } else if close || !open {
        editor.polygon_boolean_dialog = None;
    }
}
