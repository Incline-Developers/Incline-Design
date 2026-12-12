use crate::{
    app::commands::block_model::{regular_block_issue, regular_order},
    i18n::tr,
    model::{
        block_model::OpenBlockModel,
        drill_hole::{DrillFieldKind, OpenDrillHoleDataset},
        kriging::KrigingGrid,
        prismoid_grid::PrismoidGridId,
    },
    ui::{
        EditorState, UiCommand,
        dialogs::triangulation::prismoid_grid_checklist,
        state::{OreFilterMode, ToolSubject, UiPrismoidGridEntry, UiProjectView},
        widgets::{
            hint::Hint,
            menu::{self, DragableMenu, MenuButton, MenuField, MenuFieldCombo, MenuFieldF64, MenuFieldText, MenuFieldU32, menu_field_label},
        },
    },
};

pub(crate) fn draw_create_block_model_dialog(ui: &mut egui::Ui, editor: &mut EditorState, drill_holes: &[OpenDrillHoleDataset], commands: &mut Vec<UiCommand>) {
    let mut open = true;
    DragableMenu::new("create_block_model_dialog", tr!("common-create-block-model"))
        .open(&mut open)
        .min_width(390.0)
        .show(ui.ctx(), |ui| {
            // Enter that commits a typed grid or variogram value surrenders
            // that field's focus while it is drawn, before the actions below
            // read the key. Read as confirm too, it would start a long job on
            // half-entered values, so it only confirms from an unfocused dialog.
            let editing_field = ui.ctx().memory(|memory| memory.focused().is_some());
            menu::menu_note(ui, tr!("block-model-kriging-help"));
            ui.add_space(4.0);

            // A collection selected when the dialog opened is already here.
            // It can still be unloaded or removed from under the dialog,
            // which takes the run button with it.
            let selected_dataset = editor
                .kriging_drill_hole_id
                .and_then(|id| drill_holes.iter().find(|dataset| dataset.state.loaded && dataset.id == id));
            let shown = selected_dataset.map(|dataset| dataset.id);
            let mut dataset_id = shown;
            MenuFieldCombo::new(
                "create_block_model_drillholes",
                tr!("ws-menubar-drillholes"),
                &mut dataset_id,
                selected_dataset.map_or_else(
                    || tr!("tri-select"),
                    |dataset| match &editor.kriging_holes {
                        Some(holes) => tr!("block-model-source-some-holes", name = dataset.name.clone(), count = holes.len().to_string()),
                        None => dataset.name.clone(),
                    },
                ),
                drill_holes
                    .iter()
                    .filter(|dataset| dataset.state.loaded)
                    .map(|dataset| (Some(dataset.id), dataset.name.as_str().into())),
            )
            .help_text(tr!("block-model-source-drillholes-help"))
            .width(220.0)
            .show(ui);
            if let Some(id) = dataset_id.filter(|_| dataset_id != shown) {
                commands.push(UiCommand::SetToolSubject(ToolSubject::BlockModelDrillholes(id)));
            }

            let numeric_fields: Vec<_> = selected_dataset
                .map(|dataset| dataset.dataset.fields.iter().filter(|field| matches!(field.kind, DrillFieldKind::Numeric { .. })).collect())
                .unwrap_or_default();
            editor.kriging_variables.retain(|selected| numeric_fields.iter().any(|field| field.key == *selected));
            let selected_labels: Vec<_> = numeric_fields
                .iter()
                .filter(|field| editor.kriging_variables.contains(&field.key))
                .map(|field| field.label.as_str())
                .collect();
            let selected_text = match selected_labels.as_slice() {
                [] => tr!("block-model-choose-numeric-variables"),
                [label] => (*label).to_owned(),
                labels => tr!("block-model-count-variables-selected", count = labels.len().to_string()),
            };
            let mut variable_changed = false;
            // Resolved out here: inside the row's own `ui` the column would be
            // measured against this row alone rather than the whole dialog.
            let estimate_variables_label = tr!("block-model-estimate-variables");
            let column_width = menu::field_column_for(ui, &estimate_variables_label, true);
            ui.horizontal(|ui| {
                menu_field_label(
                    ui,
                    estimate_variables_label.clone().into(),
                    Some(tr!("block-model-numeric-interval-fields-interpolate").into()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("kriging_variables")
                        .selected_text(selected_text)
                        .width(column_width)
                        .show_ui(ui, |ui| {
                            ui.horizontal(|ui| {
                                if ui.small_button(tr!("block-model-select-all")).clicked() {
                                    editor.kriging_variables = numeric_fields.iter().map(|field| field.key.clone()).collect();
                                    variable_changed = true;
                                }
                                if ui.small_button(tr!("common-clear")).clicked() {
                                    editor.kriging_variables.clear();
                                    variable_changed = true;
                                }
                            });
                            ui.separator();
                            for field in &numeric_fields {
                                let mut selected = editor.kriging_variables.contains(&field.key);
                                if ui.checkbox(&mut selected, &field.label).changed() {
                                    variable_changed = true;
                                    if selected {
                                        editor.kriging_variables.push(field.key.clone());
                                    } else {
                                        editor.kriging_variables.retain(|key| key != &field.key);
                                    }
                                }
                            }
                        });
                });
            });
            if variable_changed
                && let Some(DrillFieldKind::Numeric { min, max }) = editor
                    .kriging_variables
                    .first()
                    .and_then(|variable| selected_dataset.and_then(|dataset| dataset.dataset.field(variable)))
                    .map(|field| &field.kind)
            {
                let spread = max - min;
                editor.kriging_sill = (spread * spread / 12.0).max(1.0e-6);
            }
            MenuFieldText::new(tr!("tri-create-output-name"), &mut editor.kriging_name_input).show(ui);

            menu::menu_section(ui, tr!("block-model-block-grid"));
            vector_fields(
                ui,
                &tr!("block-model-minimum"),
                &tr!("block-model-lower-x-y-z-edges"),
                &mut editor.kriging_lower,
                f64::MIN..=f64::MAX,
            );
            vector_fields(
                ui,
                &tr!("block-model-maximum"),
                &tr!("block-model-upper-x-y-z-extent"),
                &mut editor.kriging_upper,
                f64::MIN..=f64::MAX,
            );
            vector_fields(
                ui,
                &tr!("block-model-block-size"),
                &tr!("block-model-full-x-y-z-dimensions"),
                &mut editor.kriging_cell,
                0.001..=f64::MAX,
            );

            let grid = KrigingGrid {
                lower: editor.kriging_lower,
                upper: editor.kriging_upper,
                cell: editor.kriging_cell,
            };
            let dimensions = grid.dimensions().ok();
            let block_count = dimensions.and_then(|dims| dims.into_iter().try_fold(1usize, |count, dim| count.checked_mul(dim)));
            match (dimensions, block_count) {
                (Some(dims), Some(count)) => {
                    ui.small(tr!("block-grid-summary", x = dims[0], y = dims[1], z = dims[2], count = count));
                }
                _ => {
                    ui.colored_label(ui.visuals().error_fg_color, tr!("block-model-grid-bounds-block-sizes-invalid"));
                }
            }

            menu::menu_section(ui, tr!("block-model-spherical-variogram-search"));
            MenuFieldF64::new(tr!("block-model-range-search-radius"), &mut editor.kriging_range, 0.001..=f64::MAX)
                .help_text(tr!("block-model-range-help"))
                .show(ui);
            MenuFieldF64::new(tr!("block-model-partial-sill"), &mut editor.kriging_sill, 0.000001..=f64::MAX)
                .help_text(tr!("block-model-sill-help"))
                .show(ui);
            MenuFieldF64::new(tr!("block-model-nugget"), &mut editor.kriging_nugget, 0.0..=f64::MAX)
                .help_text(tr!("block-model-variance-effectively-zero-separation"))
                .show(ui);
            MenuFieldU32::new(tr!("block-model-minimum-samples"), &mut editor.kriging_min_samples, 1..=64)
                .help_text(tr!("block-model-min-samples-help"))
                .show(ui);
            MenuFieldU32::new(tr!("block-model-maximum-samples"), &mut editor.kriging_max_samples, 1..=64)
                .help_text(tr!("block-model-maximum-nearest-samples-used-each"))
                .show(ui);

            let ready = selected_dataset.is_some()
                && !editor.kriging_variables.is_empty()
                && !editor.kriging_name_input.trim().is_empty()
                && block_count.is_some()
                && editor.kriging_range.is_finite()
                && editor.kriging_range > 0.0
                && editor.kriging_sill.is_finite()
                && editor.kriging_sill > 0.0
                && editor.kriging_nugget.is_finite()
                && editor.kriging_nugget >= 0.0
                && editor.kriging_min_samples > 0
                && editor.kriging_min_samples <= editor.kriging_max_samples
                && editor.kriging_max_samples <= 64;
            menu::menu_actions(ui, |ui| {
                let confirm = !editing_field && menu::dialog_confirmed(ui.ctx());
                if ui.add(MenuButton::new(tr!("common-create")).primary().enabled(ready)).clicked() || (confirm && ready) {
                    commands.push(UiCommand::ExecuteCreateBlockModel {
                        drill_hole_id: editor.kriging_drill_hole_id.unwrap(),
                        holes: editor.kriging_holes.clone(),
                        variables: editor.kriging_variables.clone(),
                        name: editor.kriging_name_input.trim().to_owned(),
                        lower: editor.kriging_lower,
                        upper: editor.kriging_upper,
                        cell: editor.kriging_cell,
                        range: editor.kriging_range,
                        sill: editor.kriging_sill,
                        nugget: editor.kriging_nugget,
                        min_samples: editor.kriging_min_samples,
                        max_samples: editor.kriging_max_samples,
                    });
                }
                if ui.add(MenuButton::new(tr!("common-cancel"))).clicked() || menu::dialog_cancelled(ui.ctx()) {
                    editor.block_model_create_open = false;
                }
            });
        });
    if !open {
        editor.block_model_create_open = false;
    }
}

pub(crate) fn vector_fields(ui: &mut egui::Ui, label: &str, help_text: &str, value: &mut glam::DVec3, range: std::ops::RangeInclusive<f64>) {
    let width = menu::field_column_for(ui, label, true);
    vector_fields_at(ui, label, help_text, value, range, width);
}

/// [`vector_fields`] on a column `width` wide, for a dialog whose rows share
/// a set control width.
pub(crate) fn vector_fields_at(ui: &mut egui::Ui, label: &str, help_text: &str, value: &mut glam::DVec3, range: std::ops::RangeInclusive<f64>, width: f32) {
    // Three boxes sharing the column the fields above them use, so the grid
    // rows line up with the rest of the dialog rather than sizing themselves
    // to whatever numbers they happen to hold.
    let row_height = ui.spacing().interact_size.y;
    let gap = ui.spacing().item_spacing.x;
    let each = ((width - gap * 2.0) / 3.0).max(36.0);
    ui.horizontal(|ui| {
        menu_field_label(ui, label.into(), Some(help_text.into()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_sized(
                [each, row_height],
                egui::DragValue::new(&mut value.z)
                    .range(range.clone())
                    .prefix(format!("{} ", tr!("block-model-z")))
                    .speed(1.0)
                    .max_decimals(3),
            );
            ui.add_sized(
                [each, row_height],
                egui::DragValue::new(&mut value.y)
                    .range(range.clone())
                    .prefix(format!("{} ", tr!("block-model-y")))
                    .speed(1.0)
                    .max_decimals(3),
            );
            ui.add_sized(
                [each, row_height],
                egui::DragValue::new(&mut value.x)
                    .range(range)
                    .prefix(format!("{} ", tr!("block-model-x")))
                    .speed(1.0)
                    .max_decimals(3),
            );
        });
    });
}

pub(crate) fn draw_ore_triangulation_dialog(ui: &mut egui::Ui, editor: &mut EditorState, block_models: &[OpenBlockModel], commands: &mut Vec<UiCommand>) {
    let mut open = true;
    DragableMenu::new("create_ore_triangulation_dialog", tr!("common-create-ore-triangulation"))
        .open(&mut open)
        .min_width(340.0)
        .show(ui.ctx(), |ui| {
            // A model selected when the dialog opened is already here, and
            // can still be unloaded or removed from under it.
            let selected_model = editor
                .ore_block_model_id
                .and_then(|id| block_models.iter().find(|model| model.state.loaded && model.id == id));
            let shown = selected_model.map(|model| model.id);
            let mut model_id = shown;
            MenuFieldCombo::new(
                "ore_triangulation_block_model",
                tr!("common-block-model"),
                &mut model_id,
                selected_model.map_or_else(|| tr!("tri-select"), |model| model.name.clone()),
                block_models
                    .iter()
                    .filter(|model| model.state.loaded)
                    .map(|model| (Some(model.id), model.name.as_str().into())),
            )
            .help_text(tr!("block-model-source-model-help"))
            .width(190.0)
            .show(ui);
            if let Some(id) = model_id.filter(|_| model_id != shown) {
                commands.push(UiCommand::SetToolSubject(ToolSubject::OreBlockModel(id)));
            }

            let variables: Vec<String> = selected_model
                .map(|model| model.model.numeric_variables().into_iter().filter(|var| !var.special).map(|var| var.name.clone()).collect())
                .unwrap_or_default();
            if !variables.is_empty() && !variables.contains(&editor.ore_variable) {
                editor.ore_variable = variables[0].clone();
            }
            let variable_label = if editor.ore_variable.is_empty() {
                tr!("block-model-choose-numeric-variable")
            } else {
                editor.ore_variable.clone()
            };
            MenuFieldCombo::new(
                "ore_variable",
                tr!("block-model-variable"),
                &mut editor.ore_variable,
                variable_label.as_str(),
                variables.iter().map(|name| (name.clone(), name.clone().into())),
            )
            .show(ui);

            let ge_threshold_label = tr!("block-model-threshold-at-least");
            let le_threshold_label = tr!("block-model-threshold-at-most");
            let between_label = tr!("block-model-between");
            let mode_label = match editor.ore_filter_mode {
                OreFilterMode::GreaterOrEqual => ge_threshold_label.clone(),
                OreFilterMode::LessOrEqual => le_threshold_label.clone(),
                OreFilterMode::Between => between_label.clone(),
            };
            MenuFieldCombo::new(
                "ore_filter_mode",
                tr!("common-filter"),
                &mut editor.ore_filter_mode,
                mode_label,
                [
                    (OreFilterMode::GreaterOrEqual, ge_threshold_label.into()),
                    (OreFilterMode::LessOrEqual, le_threshold_label.into()),
                    (OreFilterMode::Between, between_label.into()),
                ],
            )
            .show(ui);

            MenuFieldF64::new(tr!("block-model-threshold-min"), &mut editor.ore_min_input, f64::MIN..=f64::MAX).show(ui);
            if editor.ore_filter_mode == OreFilterMode::Between {
                MenuFieldF64::new(tr!("common-max"), &mut editor.ore_max_input, f64::MIN..=f64::MAX).show(ui);
            }
            MenuFieldText::new(tr!("tri-create-output-name"), &mut editor.ore_name_input).show(ui);

            let min = editor.ore_min_input;
            let max = editor.ore_max_input;
            let ready = selected_model.is_some()
                && !editor.ore_variable.is_empty()
                && !editor.ore_name_input.trim().is_empty()
                && min.is_finite()
                && (editor.ore_filter_mode != OreFilterMode::Between || max.is_finite());
            menu::menu_actions(ui, |ui| {
                let confirm = menu::dialog_confirmed(ui.ctx());
                if ui.add(MenuButton::new(tr!("common-create")).primary().enabled(ready)).clicked() || (confirm && ready) {
                    commands.push(UiCommand::ExecuteCreateOreTriangulation {
                        block_model_id: editor.ore_block_model_id.unwrap(),
                        variable: editor.ore_variable.clone(),
                        mode: editor.ore_filter_mode,
                        min,
                        max: if editor.ore_filter_mode == OreFilterMode::Between { max } else { min },
                        name: editor.ore_name_input.trim().to_owned(),
                    });
                }
                if ui.add(MenuButton::new(tr!("common-cancel"))).clicked() || menu::dialog_cancelled(ui.ctx()) {
                    editor.ore_triangulation_open = false;
                }
            });
        });
    if !open {
        editor.ore_triangulation_open = false;
    }
}

/// Create Regular Block Model from Prismoid Grids: the loaded grids to tick,
/// listed in the order their categories take codes, the name and the block
/// size, which follow the ticks until typed over, and the first entry rule
/// broken.
pub(crate) fn draw_create_regular_block_model_dialog(ui: &mut egui::Ui, editor: &mut EditorState, project: &UiProjectView, commands: &mut Vec<UiCommand>) {
    let listed = regular_order(project.prismoid_grids.iter().filter(|grid| grid.is_loaded).collect());
    let mut open = true;
    DragableMenu::new("create_regular_block_model_dialog", tr!("block-model-regular-title"))
        .open(&mut open)
        .min_width(390.0)
        .show(ui.ctx(), |ui| {
            // As in Create Block Model: Enter in a field only commits it.
            let editing_field = ui.ctx().memory(|memory| memory.focused().is_some());
            menu::menu_note(ui, tr!("block-model-regular-help"));
            ui.add_space(4.0);

            // A grid unloaded or removed under the dialog leaves the ticks,
            // and the size and name follow what is left.
            let before = editor.regular_block_model_grids.len();
            editor.regular_block_model_grids.retain(|grid| listed.iter().any(|entry| entry.id == grid.id));
            let ticked: Vec<PrismoidGridId> = editor.regular_block_model_grids.iter().map(|grid| grid.id).collect();
            let mut ticks = (ticked.len() != before).then(|| ticked.clone());
            MenuField::new(tr!("common-prismoid-grids"))
                .help_text(tr!("block-model-regular-grids-help"))
                .show(ui, |_, _, _| ());
            let label = |entry: &UiPrismoidGridEntry| match editor.regular_block_model_grids.iter().find(|grid| grid.id == entry.id) {
                Some(grid) => tr!(
                    "block-model-regular-grid-row",
                    name = grid.name.clone(),
                    category = grid.category.clone(),
                    size = grid.cell_label.clone()
                ),
                None => entry.name.clone(),
            };
            if let Some(clicked) = prismoid_grid_checklist(ui, "regular_block_model_grids", &listed, &ticked, label) {
                ticks = Some(clicked);
            }
            if let Some(ids) = ticks {
                commands.push(UiCommand::SetToolSubject(ToolSubject::RegularBlockGrids(ids)));
            }

            if MenuFieldText::new(tr!("tri-create-output-name"), &mut editor.regular_block_model_name_input)
                .show(ui)
                .changed()
            {
                editor.regular_block_model_name_auto = false;
            }

            menu::menu_section(ui, tr!("block-model-block-grid"));
            if let Some(envelope) = &editor.model_envelope {
                ui.small(envelope.summary());
            }
            if MenuFieldF64::new(tr!("block-model-block-size"), &mut editor.regular_block_model_size, 0.001..=f64::MAX)
                .help_text(tr!("block-model-regular-cube-size-help"))
                .speed(1.0)
                .max_decimals(3)
                .show(ui)
                .changed()
            {
                editor.regular_block_model_size_auto = false;
            }
            let issue = regular_block_issue(editor.model_envelope.as_ref(), &editor.regular_block_model_grids, editor.regular_block_model_size);
            match &issue {
                Ok(dims) => {
                    ui.small(tr!(
                        "block-grid-summary",
                        x = dims[0].to_string(),
                        y = dims[1].to_string(),
                        z = dims[2].to_string(),
                        count = dims.iter().product::<usize>().to_string()
                    ));
                }
                Err(rule) => {
                    ui.colored_label(ui.visuals().error_fg_color, rule.as_str());
                }
            }

            let blocker = regular_block_blocker(editor.regular_block_model_grids.len(), &issue, &editor.regular_block_model_name_input);
            let can_run = blocker.is_none();
            menu::menu_actions(ui, |ui| {
                let confirm = !editing_field && menu::dialog_confirmed(ui.ctx());
                let mut create = ui.add(MenuButton::new(tr!("common-create")).primary().enabled(can_run));
                if let Some(reason) = blocker.as_deref() {
                    create = create.hint(reason);
                }
                if create.clicked() || (confirm && can_run) {
                    commands.push(UiCommand::ExecuteCreateRegularBlockModel {
                        grids: editor.regular_block_model_grids.iter().map(|grid| grid.id).collect(),
                        size: editor.regular_block_model_size,
                        name: editor.regular_block_model_name_input.trim().to_owned(),
                    });
                }
                if ui.add(MenuButton::new(tr!("common-cancel"))).clicked() || menu::dialog_cancelled(ui.ctx()) {
                    editor.regular_block_model_open = false;
                }
            });
        });
    if !open {
        editor.regular_block_model_open = false;
    }
}

/// Why Create Regular Block Model cannot run yet, from the number of grids
/// ticked, the entry rules' verdict and the name typed; `None` when it can.
fn regular_block_blocker(ticked: usize, issue: &Result<[usize; 3], String>, name: &str) -> Option<String> {
    if ticked == 0 {
        return Some(tr!("block-model-regular-needs-grids"));
    }
    if let Err(rule) = issue {
        return Some(rule.clone());
    }
    name.trim().is_empty().then(|| tr!("block-model-regular-needs-name"))
}
