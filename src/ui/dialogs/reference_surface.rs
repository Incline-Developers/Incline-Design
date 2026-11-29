//! The build surface dialog: the points, controls and optional extent
//! selected when it opened or picked since, gridded into one new surface.
//! Beside it, the project's Modelling Settings dialog.

use glam::DVec3;

use super::triangulation::{PICKER_DIALOG_MAX_WIDTH, PICKER_DIALOG_MIN_WIDTH, picker_control_width};
use crate::{
    app::commands::triangulation::reference_surface::{GRID_SPACINGS, PlanExtent},
    i18n::tr,
    model::project::{LATTICE_UNIT, MIN_STEEP_DISTANCE, ModelEnvelope, ModellingSettings},
    ui::{
        elements::{block_model::vector_fields_at, properties::read_only_row},
        state::{EditorState, SelectionPickTool, UiCommand, UiProjectView},
        widgets::{
            hint::Hint,
            menu::{self, DragableMenu, MenuButton, MenuFieldCombo, MenuFieldF64, MenuFieldText, committed, picked_selection_field, selected_source_field},
        },
    },
};

/// Build Surface and the Modelling Settings beside it. While both are open
/// the settings take Escape, being asked first (only the first dialog asking
/// for a key gets it), and Build Surface leaves Enter alone.
pub(crate) fn draw_surface_dialogs(ui: &mut egui::Ui, editor: &mut EditorState, project: &UiProjectView, commands: &mut Vec<UiCommand>) {
    draw_modelling_settings_dialog(ui, editor, project, commands);
    draw_reference_surface_dialog(ui, editor, commands);
}

fn draw_reference_surface_dialog(ui: &mut egui::Ui, editor: &mut EditorState, commands: &mut Vec<UiCommand>) {
    // Hidden while its Pick has the viewport.
    if editor.selection_pick.is_some() {
        return;
    }
    let settings_open = editor.modelling_settings_open;
    let Some(draft) = editor.reference_surface_dialog.as_mut() else {
        return;
    };
    let mut open = true;
    let mut build = false;
    // Both are read after the menu closes: `open` is borrowed by the window
    // for as long as its body runs, so neither button can clear it in place.
    let mut cancel = false;
    DragableMenu::new("reference_surface_dialog", tr!("common-build-surface"))
        .open(&mut open)
        .min_width(PICKER_DIALOG_MIN_WIDTH)
        .max_width(PICKER_DIALOG_MAX_WIDTH)
        .show(ui.ctx(), |ui| {
            let width = picker_control_width(ui);
            // One pick names all three inputs: they are told apart by kind.
            if picked_selection_field(ui, tr!("context-points"), draft.points_label.clone(), tr!("reference-surface-points-help"), width) {
                commands.push(UiCommand::BeginSelectionPick(SelectionPickTool::ReferenceSurface));
            }
            ui.add_space(4.0);
            selected_source_field(
                ui,
                tr!("reference-surface-controls"),
                draft.controls_label.clone(),
                tr!("reference-surface-controls-help"),
                width,
            );
            ui.add_space(4.0);
            selected_source_field(ui, tr!("reference-surface-extent"), draft.extent_label.clone(), tr!("reference-surface-extent-help"), width);
            ui.add_space(4.0);
            if let Some(quality) = &draft.quality {
                let value = tr!("tri-quality-surface-value", quality = quality.name.clone(), unit = quality.unit_label());
                read_only_row(ui, &tr!("tri-quality-surface"), &value);
                ui.add_space(4.0);
            }
            let spacing_label = |spacing: f64| format!("{spacing} {}", tr!("common-m"));
            let selected = spacing_label(editor.reference_surface_spacing);
            MenuFieldCombo::new(
                "reference_surface_spacing",
                tr!("reference-surface-spacing"),
                &mut editor.reference_surface_spacing,
                selected,
                GRID_SPACINGS.map(|spacing| (spacing, spacing_label(spacing).into())),
            )
            .help_text(tr!("reference-surface-spacing-help"))
            .width(width)
            .show(ui);
            MenuFieldText::new(tr!("tri-create-output-name"), &mut draft.name)
                .width(width)
                .hint_text(tr!("tri-create-output-name-hint"))
                .show(ui);
            let blocker = reference_surface_blocker(draft.problem.as_deref(), draft.plan_extent, editor.reference_surface_spacing, &draft.name);
            ui.add_space(6.0);
            ui.separator();
            menu::menu_actions(ui, |ui| {
                // An Enter typed into the settings must not make the surface.
                let confirm = blocker.is_none() && !settings_open && menu::dialog_confirmed(ui.ctx());
                let button = ui.add(MenuButton::new(tr!("reference-points-make")).primary().enabled(blocker.is_none()));
                if let Some(reason) = &blocker {
                    button.hint(reason);
                } else if button.clicked() || confirm {
                    build = true;
                }
                if ui.add(MenuButton::new(tr!("common-cancel"))).clicked() || menu::dialog_cancelled(ui.ctx()) {
                    cancel = true;
                }
            });
        });
    if build {
        commands.push(UiCommand::BuildReferenceSurface {
            points: draft.points.clone(),
            controls: draft.controls.clone(),
            extent: draft.extent,
            spacing: editor.reference_surface_spacing,
            name: draft.name.trim().to_owned(),
        });
        open = false;
    }
    if !open || cancel {
        editor.reference_surface_dialog = None;
    }
}

/// Why Make is grey, if it is: the input's own problem, then a grid too fine
/// for the plan extent, then a blank name.
pub(crate) fn reference_surface_blocker(problem: Option<&str>, plan: Option<PlanExtent>, spacing: f64, name: &str) -> Option<String> {
    if let Some(problem) = problem {
        return Some(problem.to_owned());
    }
    if let Some(plan) = plan
        && plan.over_budget(spacing)
    {
        let nodes = plan.nodes(spacing).to_string();
        let budget = crate::model::rbf::NODE_BUDGET.to_string();
        return Some(match plan.finest_fitting() {
            Some(fits) => tr!("reference-surface-spacing-over-budget", nodes = nodes, budget = budget, spacing = fits.to_string()),
            None => tr!("reference-surface-spacing-none-fits", nodes = nodes, budget = budget),
        });
    }
    name.trim().is_empty().then(|| tr!("tri-prismoid-needs-name"))
}

/// The project's Modelling Settings, opened from the Geology menu. Closed by
/// its own close button or Escape, and when no project is open.
fn draw_modelling_settings_dialog(ui: &mut egui::Ui, editor: &mut EditorState, project: &UiProjectView, commands: &mut Vec<UiCommand>) {
    if !editor.modelling_settings_open {
        return;
    }
    if !project.has_active_project {
        editor.modelling_settings_open = false;
        return;
    }
    let mut open = true;
    let mut cancel = false;
    DragableMenu::new("modelling_settings_dialog", tr!("modelling-settings-title"))
        .open(&mut open)
        .min_width(PICKER_DIALOG_MIN_WIDTH)
        .max_width(PICKER_DIALOG_MAX_WIDTH)
        .show(ui.ctx(), |ui| {
            let width = picker_control_width(ui);
            draw_modelling_settings(ui, project.active_session, project.modelling, width, commands);
            // Enter is left to the fields and to the dialogs drawn after this
            // one: the settings have no action for it.
            if menu::dialog_cancelled(ui.ctx()) {
                cancel = true;
            }
        });
    if !open || cancel {
        editor.modelling_settings_open = false;
    }
}

/// The open project's settings for Build Surface. A number being dragged is
/// held in the window's memory and sent once, when the drag ends.
fn draw_modelling_settings(ui: &mut egui::Ui, session: u32, stored: ModellingSettings, width: f32, commands: &mut Vec<UiCommand>) {
    menu::menu_section(ui, tr!("common-build-surface"));
    let draft_id = ui.scope_id().with("modelling_settings_draft");
    let mut settings = ui.data(|data| data.get_temp::<ModellingSettings>(draft_id)).unwrap_or(stored);
    let responses = [
        // Every range here is exactly what `ModellingSettings::problem` accepts:
        // a narrower one would clamp a loaded value just by being drawn.
        MenuFieldF64::new(tr!("properties-steep-pair-distance"), &mut settings.steep_distance, MIN_STEEP_DISTANCE..=f64::MAX)
            .suffix(" m")
            .max_decimals(2)
            .help_text(tr!("properties-steep-pair-distance-help"))
            .width(width)
            .show(ui),
        MenuFieldF64::new(tr!("properties-steep-pair-angle"), &mut settings.steep_degrees, f64::MIN_POSITIVE..=90.0)
            .suffix("°")
            .max_decimals(1)
            .width(width)
            .show(ui),
    ];
    if responses.iter().any(|response| response.dragged()) {
        ui.data_mut(|data| data.insert_temp(draft_id, settings));
    } else {
        ui.data_mut(|data| data.remove::<ModellingSettings>(draft_id));
    }
    if responses.iter().any(committed) && settings != stored && settings.problem().is_none() {
        commands.push(UiCommand::SetModellingSettings(settings));
    }
    draw_model_envelope(ui, session, stored, width, commands);
}

/// The envelope the two typed corners make, its plan edges snapped outward, or
/// the reason they make none.
fn envelope_blocker(lower: DVec3, upper: DVec3) -> Result<ModelEnvelope, String> {
    if !(lower.is_finite() && upper.is_finite() && upper.x > lower.x && upper.y > lower.y) {
        Err(tr!("properties-envelope-plan-empty"))
    } else if upper.z <= lower.z {
        Err(tr!("properties-envelope-top-below"))
    } else {
        Ok(ModelEnvelope::from_box(lower, upper))
    }
}

/// Why Apply is grey, if it is: the typed corners make no envelope, or the
/// one they make is already the project's.
fn apply_blocker(typed: &Result<ModelEnvelope, String>, stored: Option<ModelEnvelope>) -> Option<String> {
    match typed {
        Err(reason) => Some(reason.clone()),
        Ok(envelope) => (stored == Some(*envelope)).then(|| tr!("properties-envelope-unchanged")),
    }
}

/// The model envelope rows: typed as two corners, sent only on Apply, the
/// plan edges shown snapped outward before they are.
fn draw_model_envelope(ui: &mut egui::Ui, session: u32, stored: ModellingSettings, width: f32, commands: &mut Vec<UiCommand>) {
    menu::menu_section(ui, tr!("properties-envelope"));
    // Salted with the project's runtime id and its stored envelope, so no
    // other project is offered this one's draft.
    let scope = ui.scope_id().with("model_envelope_draft");
    let draft_id = |envelope: Option<ModelEnvelope>| scope.with((session, envelope.map(|envelope| envelope.bits())));
    let id = draft_id(stored.envelope);
    let seeded = stored.envelope.map(|envelope| (envelope.lower(), envelope.upper()));
    let Some((mut lower, mut upper)) = ui.data(|data| data.get_temp::<(DVec3, DVec3)>(id)).or(seeded) else {
        let add = menu::menu_actions(ui, |ui| {
            let button = ui.add(MenuButton::new(tr!("properties-envelope-add")));
            let clicked = button.clicked();
            button.hint(tr!("properties-envelope-none"));
            clicked
        });
        if add {
            ui.data_mut(|data| data.insert_temp(id, (DVec3::ZERO, DVec3::splat(100.0))));
        }
        return;
    };
    vector_fields_at(
        ui,
        &tr!("block-model-minimum"),
        &tr!("properties-envelope-minimum-help"),
        &mut lower,
        f64::MIN..=f64::MAX,
        width,
    );
    vector_fields_at(
        ui,
        &tr!("block-model-maximum"),
        &tr!("properties-envelope-maximum-help"),
        &mut upper,
        f64::MIN..=f64::MAX,
        width,
    );
    if Some((lower, upper)) == seeded {
        ui.data_mut(|data| data.remove::<(DVec3, DVec3)>(id));
    } else {
        ui.data_mut(|data| data.insert_temp(id, (lower, upper)));
    }
    let typed = envelope_blocker(lower, upper);
    let blocker = apply_blocker(&typed, stored.envelope);
    // Said only while Apply would do it.
    if let Ok(envelope) = &typed
        && blocker.is_none()
        && (envelope.lower().truncate(), envelope.upper().truncate()) != (lower.truncate(), upper.truncate())
    {
        let (west_south, east_north) = (envelope.lower(), envelope.upper());
        menu::menu_note(
            ui,
            tr!(
                "properties-envelope-steer",
                west = west_south.x.to_string(),
                east = east_north.x.to_string(),
                south = west_south.y.to_string(),
                north = east_north.y.to_string(),
                unit = LATTICE_UNIT.to_string()
            ),
        );
    }
    let (apply, remove) = menu::menu_actions(ui, |ui| {
        let button = ui.add(MenuButton::new(tr!("common-apply")).primary().enabled(blocker.is_none()));
        let apply = button.clicked();
        if let Some(reason) = &blocker {
            button.hint(reason);
        }
        let remove = stored.envelope.is_some() && ui.add(MenuButton::new(tr!("properties-envelope-remove"))).clicked();
        (apply, remove)
    });
    if !(apply || remove) {
        return;
    }
    ui.data_mut(|data| {
        data.remove::<(DVec3, DVec3)>(id);
        data.remove::<(DVec3, DVec3)>(draft_id(None));
    });
    let envelope = if apply { typed.ok() } else { None };
    commands.push(UiCommand::SetModellingSettings(ModellingSettings { envelope, ..stored }));
}
