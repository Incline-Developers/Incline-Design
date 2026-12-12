use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use glam::{DMat3, DVec3};

#[cfg(not(target_arch = "wasm32"))]
use crate::app::file_name;
use crate::{
    app::App,
    i18n::tr,
    model::{
        Command, ItemRef, ItemStyle, MemberKind, SceneEntityId,
        block_model::{
            BlockBounds, BlockBoundsSource, BlockModelId, BlockModelSource, ColorTransferFunction, LoadedBlockModel, OpenBlockModel, RegularBlockBounds, RenderableBlockIndices,
            compute_world_bounds, is_no_data_sentinel, numeric_variable_default, quantize_micrometres,
        },
        drill_hole::{DrillFieldKind, DrillHoleDataset, DrillHoleId, DrillValue},
        formats::{
            block_model_data::{BlockModelColumn, BlockModelData},
            mesh_data,
        },
        kriging::{KrigingGrid, KrigingSample, OrdinaryKrigingOptions, ordinary_kriging},
        prismoid_grid::{
            CORNER_HEIGHT_COLUMNS, CellValueRole, CellValues, OpenPrismoidGrid, PrismoidGrid, PrismoidGridId, RegularRefusal, ValueSlots, regular_boxes, stacked_overlaps,
        },
        project::ModelEnvelope,
    },
    ui::state::{OreFilterMode, RegularBlockGrid, TriSurfaceType},
    userspace_log, userspace_warn,
};

const DEFAULT_BLOCK_MODEL_COLOR: [f32; 4] = [0.2, 0.65, 0.95, 1.0];
/// Edge length new kriged blocks start at in Create Block Model.
const DEFAULT_KRIGING_BLOCK_SIZE: f64 = 4.0;

impl<'a> App<'a> {
    fn clear_block_model_entity_state(&mut self, handle: SceneEntityId) {
        self.editor.selected_handles.remove(&handle);
        self.editor.hidden_handles.remove(&handle);
        self.editor.frozen_handles.remove(&handle);
        self.editor.translucent_handles.remove(&handle);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn import_block_model_source(&mut self, source: BlockModelSource) -> Result<()> {
        if source.csv_columns.is_none() {
            anyhow::bail!(tr!("err-bm-csv-only"));
        }
        if !source.path.is_file() {
            anyhow::bail!(tr!("err-bm-source-missing", path = source.path.display().to_string()));
        }
        userspace_log!("{}", tr!("cmd-block-model-imported-block-model-source-path", path = source.path.display().to_string()));
        self.open_block_model_source(source)
    }

    /// Decode block-model bytes chosen in the browser, or read back out of
    /// browser storage, under the display path already held by `source`.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_block_model_input(&mut self, input: crate::model::input::InputFile, source: BlockModelSource) -> Result<()> {
        let source_name = input.source.name.clone();
        let model_name = crate::model::project::imported_item_name(std::path::Path::new(&source_name), &crate::i18n::tr!("common-block-model"));
        self.spawn_job(
            tr!("cmd-block-model-loading-name-ellipsis", name = source_name.to_string()),
            vec![crate::app::jobs::JobKey::Anonymous],
            move |cancel| {
                if cancel.is_cancelled() {
                    anyhow::bail!(crate::app::jobs::Cancelled);
                }
                let crate::model::input::InputFile { bytes, reservation, .. } = input;
                // Ownership of the bytes moves into the CSV parser, whose
                // retained allocation reservation replaces the input reservation.
                drop(reservation);
                loaded_block_model_from_bytes(bytes, model_name, source)
            },
            |app, result| match result {
                Ok(loaded) => app.add_as_one_step(|app| app.add_loaded_block_model(loaded)),
                Err(error) => userspace_warn!("{}", tr!("cmd-block-model-failed-load-block-model-error", error = format!("{error:#}"))),
            },
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_block_model_source(&mut self, source: BlockModelSource) -> Result<()> {
        if self.pending_block_model_loads.iter().any(|(_, pending_source, _, _)| pending_source.path == source.path) {
            return Ok(());
        }

        let source_name = file_name(&source.path);
        let name = crate::model::project::imported_item_name(&source.path, &crate::i18n::tr!("common-block-model"));
        let (ticket, progress) = self.begin_reported_task(tr!("cmd-block-model-loading-name", name = source_name.to_string()));

        let (tx, rx) = std::sync::mpsc::channel();
        let console_report = crate::logging::retain_current_report();
        let worker_console_report = console_report.as_ref().map(crate::logging::ConsoleReportHandle::child);
        self.pending_block_model_loads.push((ticket, source.clone(), rx, console_report));
        let window = self.window.clone();
        crate::app::jobs::spawn_pool_task(move || {
            let compute = || {
                crate::app::jobs::run_compute_catching_panic(|| -> Result<LoadedBlockModel> {
                    // Each stage below is one pass over the model, so the bar
                    // steps at the boundaries between them; the weights are an
                    // estimate of their relative cost, not a measurement.
                    let mapping = source.csv_columns.as_ref().with_context(|| tr!("err-bm-csv-only"))?;
                    let file = std::fs::File::open(&source.path).with_context(|| tr!("err-bm-csv-read-failed", path = source.path.display().to_string()))?;
                    let file_bytes = file.metadata().map_or(0, |metadata| metadata.len()).max(1);
                    let parsed = crate::model::formats::csv_block_model::parse_stream(file, mapping, |read| progress.set_fraction(read as f32 / file_bytes as f32 * 0.5))
                        .with_context(|| tr!("err-bm-csv-parse-failed", name = source.path.display().to_string()))?;
                    let (model, blocks) = (parsed.model, std::sync::Arc::new(parsed.blocks));
                    progress.set_fraction(0.5);
                    let renderable_block_indices = std::sync::Arc::new(model.renderable_block_indices()?);
                    progress.set_fraction(0.6);
                    progress.set_fraction(0.75);
                    let uniform_grid = blocks.uniform_grid();
                    let opaque_surface_blocks = uniform_grid.as_ref().map_or_else(
                        || crate::model::block_model::opaque_irregular_surface_block_count(&blocks, &renderable_block_indices),
                        |grid| crate::model::block_model::opaque_surface_block_count(&blocks, &renderable_block_indices, grid),
                    );
                    progress.set_fraction(0.85);
                    // Computed once here (off the UI thread) so the per-frame
                    // transparency sort and scene-bounds queries never re-walk
                    // every block's rotated corners.
                    let world_bounds = compute_world_bounds(&model, &blocks, &renderable_block_indices);
                    progress.set_fraction(0.95);
                    let (active_color_variable, active_values_cache) = prepare_initial_block_model_color(&model, &renderable_block_indices);
                    progress.set_fraction(1.0);
                    let unsupported = model.unsupported_variables();
                    if !unsupported.is_empty() {
                        // Debug-format the type so padding or unusual characters
                        // in an unrecognized type string show up in the log.
                        let names = unsupported
                            .iter()
                            .map(|variable| format!("{} ({:?})", variable.name, variable.physical_type))
                            .collect::<Vec<_>>()
                            .join(", ");
                        userspace_warn!(
                            "{}",
                            tr!(
                                "cmd-block-model-block-model-path-has-count",
                                path = source.path.display().to_string(),
                                count = unsupported.len().to_string(),
                                names = names.to_string()
                            )
                        );
                    }
                    Ok(LoadedBlockModel {
                        name,
                        source,
                        model,
                        blocks,
                        renderable_block_indices,
                        uniform_grid,
                        opaque_surface_blocks,
                        world_bounds,
                        active_color_variable,
                        active_values_cache,
                    })
                })
            };
            let result = if let Some(report) = worker_console_report.as_ref() {
                report.scope(compute)
            } else {
                compute()
            };
            let _ = tx.send(result);
            if let Some(window) = window {
                window.request_redraw();
            }
        });
        Ok(())
    }

    pub(crate) fn poll_block_model_loads(&mut self) {
        let receivers = std::mem::take(&mut self.pending_block_model_loads);
        let mut still_pending = Vec::new();
        for (ticket, source, rx, console_report) in receivers {
            let result = rx.try_recv();
            if matches!(result, Err(std::sync::mpsc::TryRecvError::Empty)) {
                still_pending.push((ticket, source, rx, console_report));
                continue;
            }
            let complete = || match result {
                Ok(Ok(loaded)) => {
                    self.finish_background_task(ticket, true);
                    self.add_as_one_step(|app| app.add_loaded_block_model(loaded));
                }
                Ok(Err(error)) => {
                    userspace_warn!("{}", tr!("cmd-block-model-failed-load-block-model-error", error = format!("{error:#}")));
                    self.finish_background_task(ticket, false);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => unreachable!(),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    userspace_warn!("{}", tr!("cmd-block-model-block-model-loader-disconnected-path", path = source.path.display().to_string()));
                    self.finish_background_task(ticket, false);
                }
            };
            if let Some(report) = console_report.as_ref() {
                report.scope(complete);
            } else {
                complete();
            }
            drop(console_report);
        }
        self.pending_block_model_loads = still_pending;
    }

    pub(super) fn add_loaded_block_model(&mut self, loaded: LoadedBlockModel) {
        let name = crate::model::project::unique_item_name(loaded.name, self.block_models.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()));
        userspace_log!(
            "{}",
            tr!(
                "cmd-block-model-loaded-block-model-name-blocks",
                name = name.clone().to_string(),
                blocks = loaded.model.metadata.n_blocks.to_string(),
                variables = loaded.model.metadata.variables.len().to_string()
            )
        );
        let should_fit = !self.scene_has_renderables();
        let id = BlockModelId(self.next_block_model_id);
        self.next_block_model_id += 1;
        let mut open_model = OpenBlockModel {
            id,
            state: crate::model::project::ProjectItemState::dirty(MemberKind::BlockModel, loaded.source.path.file_name().map(|name| name.to_string_lossy().into_owned())),
            name,
            model: loaded.model,
            blocks: loaded.blocks,
            renderable_block_indices: loaded.renderable_block_indices,
            uniform_grid: loaded.uniform_grid,
            opaque_surface_blocks: loaded.opaque_surface_blocks,
            color: DEFAULT_BLOCK_MODEL_COLOR,
            slice: None,
            active_color_variable: loaded.active_color_variable,
            color_transfers: std::collections::BTreeMap::new(),
            hide_empty_color_values: true,
            active_values_cache: loaded.active_values_cache,
            world_bounds: loaded.world_bounds,
            reserve_mapping: Vec::new(),
            included_in_reserves: false,
            reserve_totals: std::collections::HashMap::new(),
            reserve_totals_key: None,
            reserve_totals_data_key: 0,
            reserve_totals_awaiting_restore: false,
            reserve_totals_error: None,
            reserve_totals_error_key: None,
        };
        open_model.ensure_color_transfer_for_active_variable();
        self.block_models.push(open_model);
        // A project open replaces this with the file's own mapping.
        self.auto_map_reserve_columns(Some(id));
        self.touch_active_project_content();
        if should_fit {
            self.fit_view_to_extents();
        }
        self.persist_session();
        // The model renders from block_model_gpu's per-id cache, not the
        // document scene. Avoid re-uploading every vector object here.
        self.invalidate_topology_bounds_and_redraw();
    }

    pub(crate) fn set_block_model_color_variable(&mut self, id: BlockModelId, variable: String) {
        let item = ItemRef::BlockModel(id);
        let Some(before) = self.item_style(item) else {
            return;
        };
        let ItemStyle::BlockModel { active_color_variable, .. } = &before else {
            return;
        };
        if active_color_variable.as_deref() == Some(variable.as_str()) {
            return;
        }
        let mut after = before.clone();
        if let ItemStyle::BlockModel { active_color_variable, .. } = &mut after {
            *active_color_variable = Some(variable);
        }
        // Applying the style clears the stale decode and reports the model in
        // the step's effects, which is what queues the job below - on undo and
        // redo as much as here.
        self.execute_edit(Command::SetItemStyle { item, before, after });
    }

    /// Decode the values behind a block model's active colour variable off the
    /// UI thread. Queued whenever a command leaves a model coloured by a
    /// variable whose values are not decoded, so undo and redo restore a
    /// renderable model rather than a blank one.
    pub(crate) fn spawn_block_model_values_decode(&mut self, id: BlockModelId) {
        let Some((variable, model_data, renderable_block_indices)) = self.block_models.iter().find(|model| model.id == id).and_then(|model| {
            let variable = model.active_color_variable.clone()?;
            (!model.active_values_available_for_render()).then(|| (variable, model.model.clone(), std::sync::Arc::clone(&model.renderable_block_indices)))
        }) else {
            return;
        };
        self.request_topology_redraw();

        let requested_variable = variable.clone();
        let compute = move |cancel: &crate::app::jobs::CancelFlag| {
            if cancel.is_cancelled() {
                anyhow::bail!(crate::app::jobs::Cancelled);
            }
            let prepared = OpenBlockModel::prepare_active_values_cache(&model_data, &renderable_block_indices, Some(&requested_variable));
            Ok((requested_variable, prepared))
        };
        let apply = move |app: &mut App, result: Result<(String, crate::model::block_model::ActiveValuesCache)>| match result {
            Ok((decoded_variable, prepared)) => {
                if let Some(model) = app.block_models.iter_mut().find(|model| model.id == id)
                    && model.active_color_variable.as_deref() == Some(decoded_variable.as_str())
                {
                    model.install_active_values_cache(prepared);
                    // Deriving a default ramp for a variable that has none is
                    // the decoder finishing its own work, not a user edit, so
                    // it is not a separate undo step. Undo and redo restore a
                    // style that already carries its ramps, so the ensure call
                    // is a no-op on that path and nothing is dirtied.
                    let had_transfer = model.active_color_variable.as_deref().is_some_and(|variable| model.color_transfers.contains_key(variable));
                    model.ensure_color_transfer_for_active_variable();
                    if !had_transfer {
                        model.state.touch();
                        app.touch_active_project_content();
                    }
                    app.request_topology_redraw();
                }
            }
            Err(error) if !crate::app::jobs::is_cancelled(&error) => {
                userspace_warn!(
                    "{}",
                    tr!(
                        "cmd-block-model-could-not-decode-block-model",
                        variable = variable.to_string(),
                        error = format!("{error:#}")
                    )
                );
            }
            Err(_) => {}
        };
        self.spawn_job(tr!("err-bm-job-decoding-colour"), vec![crate::app::jobs::JobKey::BlockModel(id)], compute, apply);
    }

    pub(crate) fn set_block_model_color_transfer(&mut self, id: BlockModelId, transfer: ColorTransferFunction) {
        self.record_block_model_transfer_change(id, |model| model.set_color_transfer_for_active_variable(transfer));
    }

    pub(crate) fn reset_block_model_color_transfer(&mut self, id: BlockModelId) {
        self.record_block_model_transfer_change(id, OpenBlockModel::reset_color_transfer_for_active_variable);
    }

    /// Run a ramp edit that only the model itself can compute - it needs the
    /// decoded value range - then record the before/after pair as one undo
    /// step, leaving the model holding the `before` state for the command to
    /// apply. Editing in place and recording afterwards would give the history
    /// no `before` to go back to.
    fn record_block_model_transfer_change(&mut self, id: BlockModelId, change: impl FnOnce(&mut OpenBlockModel)) {
        let Some(model) = self.block_models.iter_mut().find(|model| model.id == id) else {
            return;
        };
        let before = ItemStyle::of_block_model(model);
        change(model);
        let after = ItemStyle::of_block_model(model);
        if before == after {
            return;
        }
        if let ItemStyle::BlockModel { color_transfers, .. } = &before {
            model.color_transfers = color_transfers.clone();
        }
        self.execute_edit(Command::SetItemStyle {
            item: ItemRef::BlockModel(id),
            before,
            after,
        });
        self.request_topology_redraw();
    }

    pub(crate) fn set_block_model_slice(&mut self, id: BlockModelId, mut slice: Option<crate::model::block_model::BlockModelSlice>) {
        let Some(model) = self.block_models.iter_mut().find(|model| model.id == id) else {
            return;
        };
        if let Some(value) = slice.as_mut() {
            let (lower, upper) = model.local_bounds();
            *value = value.clamped_to(lower, upper);
            if !value.min.is_finite() || !value.max.is_finite() || value.min.cmpgt(value.max).any() {
                return;
            }
        }
        if model.slice != slice {
            let style = ItemStyle::of_block_model(model);
            self.set_item_style(ItemRef::BlockModel(id), style.with_slice(slice));
            self.request_topology_redraw();
        }
    }

    /// Open Create Block Model on one selected drill-hole dataset, seeding the
    /// grid and variogram from what that dataset holds.
    /// Open Create Block Model on `drill_hole_id`, or only on `holes` of it
    /// when some were picked in the viewport. Every numeric field starts
    /// selected, the extents fit the holes used, and blocks start 4 x 4 x 4.
    pub(crate) fn open_create_block_model_dialog(&mut self, drill_hole_id: DrillHoleId, holes: Option<Vec<usize>>) {
        self.editor.block_model_create_open = true;
        self.editor.kriging_drill_hole_id = Some(drill_hole_id);
        let Some(dataset) = self.drill_holes.iter().find(|dataset| dataset.id == drill_hole_id) else {
            self.editor.kriging_holes = None;
            return;
        };
        self.editor.kriging_variables = dataset
            .dataset
            .fields
            .iter()
            .filter(|field| matches!(field.kind, DrillFieldKind::Numeric { .. }))
            .map(|field| field.key.clone())
            .collect();
        self.editor.kriging_name_input = format!("{} Block Model", dataset.name);
        let bounds = match &holes {
            None => dataset.dataset.bounds,
            Some(holes) => holes
                .iter()
                .filter_map(|index| dataset.dataset.holes.get(*index))
                .flat_map(|hole| hole.trace.iter().map(|station| station.position))
                .filter(|position| position.is_finite())
                .fold(None, |bounds: Option<(DVec3, DVec3)>, position| match bounds {
                    Some((lower, upper)) => Some((lower.min(position), upper.max(position))),
                    None => Some((position, position)),
                }),
        };
        self.editor.kriging_cell = DVec3::splat(DEFAULT_KRIGING_BLOCK_SIZE);
        if let Some((lower, upper)) = bounds {
            let characteristic = (upper - lower).max_element().max(1.0);
            let padding = DVec3::splat(characteristic * 0.025);
            self.editor.kriging_lower = lower - padding;
            self.editor.kriging_upper = upper + padding;
            self.editor.kriging_range = (characteristic / 3.0).max(self.editor.kriging_cell.max_element());
        }
        self.editor.kriging_holes = holes;
        if let Some(DrillFieldKind::Numeric { min, max }) = self
            .editor
            .kriging_variables
            .first()
            .and_then(|variable| dataset.dataset.field(variable))
            .map(|field| &field.kind)
        {
            let spread = max - min;
            self.editor.kriging_sill = (spread * spread / 12.0).max(1.0e-6);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_block_model_ordinary_kriging(
        &mut self,
        drill_hole_id: DrillHoleId,
        holes: Option<Vec<usize>>,
        variables: Vec<String>,
        name: String,
        lower: DVec3,
        upper: DVec3,
        cell: DVec3,
        range: f64,
        sill: f64,
        nugget: f64,
        min_samples: u32,
        max_samples: u32,
    ) -> Result<()> {
        let dataset = self
            .drill_holes
            .iter()
            .find(|dataset| dataset.id == drill_hole_id)
            .with_context(|| tr!("err-bm-drillholes-not-loaded"))?;
        if variables.is_empty() {
            anyhow::bail!(tr!("err-bm-no-numeric-variable"));
        }
        let mut unique = std::collections::HashSet::new();
        for variable in &variables {
            if !unique.insert(variable) {
                anyhow::bail!(tr!("err-bm-variable-duplicate", variable = variable.to_string()));
            }
            if !matches!(dataset.dataset.field(variable).map(|field| &field.kind), Some(DrillFieldKind::Numeric { .. })) {
                anyhow::bail!(tr!("err-bm-variable-not-numeric", variable = variable.to_string()));
            }
        }
        let dataset = std::sync::Arc::clone(&dataset.dataset);
        let output_name = name.clone();
        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| -> Result<LoadedBlockModel> {
            let mut columns = Vec::with_capacity(variables.len());
            let mut grid_result = None;
            let variable_count = variables.len();
            for (index, variable) in variables.iter().enumerate() {
                let samples = collect_kriging_samples(&dataset, holes.as_deref(), variable);
                if samples.len() < min_samples as usize {
                    anyhow::bail!(tr!(
                        "err-bm-variable-too-few-samples",
                        variable = variable.to_string(),
                        count = samples.len().to_string(),
                        min_samples = min_samples.to_string()
                    ));
                }
                let start = index as f32 / variable_count as f32;
                let end = (index + 1) as f32 / variable_count as f32;
                let phase = progress.phase(start, end);
                let result = ordinary_kriging(
                    &samples,
                    KrigingGrid { lower, upper, cell },
                    OrdinaryKrigingOptions {
                        range,
                        sill,
                        nugget,
                        min_samples: min_samples as usize,
                        max_samples: max_samples as usize,
                    },
                    cancel,
                    &phase,
                )?;
                let estimated_blocks = result.estimates.iter().filter(|value| value.is_finite()).count();
                if estimated_blocks == 0 {
                    anyhow::bail!(tr!("err-bm-variable-no-estimates", variable = variable.to_string(), min_samples = min_samples.to_string()));
                }
                grid_result.get_or_insert((result.dims, result.upper, result.estimates.len()));
                columns.push(BlockModelColumn {
                    name: variable.clone(),
                    values: std::sync::Arc::new(crate::model::formats::block_column::BlockColumn::from_values(&result.estimates)),
                    categories: None,
                    category_colors: std::collections::BTreeMap::new(),
                });
            }
            let (dims, grid_upper, count) = grid_result.with_context(|| tr!("err-bm-kriging-no-variables"))?;
            let model = BlockModelData::from_regular_grid(lower, cell, dims, columns)?;
            let regular_bounds = RegularBlockBounds::new(lower, grid_upper, dims, None, count).map_err(anyhow::Error::msg)?;
            let blocks = std::sync::Arc::new(BlockBoundsSource::Regular(regular_bounds));
            let renderable_block_indices = std::sync::Arc::new(RenderableBlockIndices::All(count));
            let uniform_grid = blocks.uniform_grid();
            let opaque_surface_blocks = uniform_grid
                .as_ref()
                .and_then(|grid| crate::model::block_model::opaque_surface_block_count(&blocks, &renderable_block_indices, grid));
            let world_bounds = compute_world_bounds(&model, &blocks, &renderable_block_indices);
            let (active_color_variable, active_values_cache) = prepare_initial_block_model_color(&model, &renderable_block_indices);
            let generated_id = uuid::Uuid::new_v4();
            Ok(LoadedBlockModel {
                name: output_name.clone(),
                source: BlockModelSource {
                    path: std::path::PathBuf::from(format!("generated/{generated_id}.blockmodel")),
                    csv_columns: None,
                },
                model,
                blocks,
                renderable_block_indices,
                uniform_grid,
                opaque_surface_blocks,
                world_bounds,
                active_color_variable,
                active_values_cache,
            })
        };
        let apply = move |app: &mut App, result: Result<LoadedBlockModel>| match result {
            Ok(loaded) => {
                userspace_log!("{}", tr!("cmd-block-model-created-block-model-name-ordinary", name = loaded.name.clone().to_string()));
                app.add_as_one_step(|app| app.add_loaded_block_model(loaded));
            }
            Err(error) if !crate::app::jobs::is_cancelled(&error) => {
                userspace_warn!("{}", tr!("cmd-block-model-could-not-create-block-model", error = format!("{error:#}")))
            }
            Err(_) => {}
        };
        self.spawn_job_reporting_progress(tr!("err-bm-job-kriging"), vec![crate::app::jobs::JobKey::DrillHole(drill_hole_id)], compute, apply);
        Ok(())
    }

    /// Create one block model from the prismoid grids `grid_ids`, one block
    /// per active prismoid. One grid names it; several are stacked in the
    /// order their categories take codes, named by [`stack_name`].
    pub(crate) fn create_block_model_from_prismoid_grids(&mut self, grid_ids: Vec<PrismoidGridId>) -> Result<()> {
        let mut items = Vec::with_capacity(grid_ids.len());
        for id in &grid_ids {
            let item = self.prismoid_grids.iter().find(|item| item.id == *id && item.state.loaded).with_context(|| {
                let named = self.prismoid_grids.iter().find(|item| item.id == *id).map(|item| item.name.clone());
                tr!("cmd-prismoid-grid-block-model-not-loaded", grid = named.unwrap_or_default())
            })?;
            items.push(item);
        }
        let items = regular_order(items);
        let name = match &items[..] {
            [item] => tr!("cmd-prismoid-grid-block-model-name", grid = item.name.clone()),
            _ => stack_name(&items),
        };
        let grid_names: Vec<String> = items.iter().map(|item| item.name.clone()).collect();
        let grids: Vec<(std::sync::Arc<PrismoidGrid>, String, String)> = items
            .iter()
            .map(|item| (std::sync::Arc::clone(&item.grid), item.name.clone(), item.category().to_owned()))
            .collect();
        let mut carried: Vec<String> = Vec::new();
        for (grid, _, _) in &grids {
            if let Some(line) = carried_line(grid)
                && !carried.contains(&line)
            {
                carried.push(line);
            }
        }
        let envelope = self.workspace.active_project().and_then(|project| project.project.metadata.modelling.envelope);
        // The grids as read, so one replaced while the job runs is seen at apply.
        let sources: Vec<(PrismoidGridId, std::sync::Arc<PrismoidGrid>, String)> =
            items.iter().map(|item| (item.id, std::sync::Arc::clone(&item.grid), item.name.clone())).collect();
        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| -> Result<(LoadedBlockModel, StackCounts)> {
            anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
            let phase = progress.phase(0.0, 1.0);
            let grids: Vec<(&PrismoidGrid, &str, &str)> = grids.iter().map(|(grid, name, category)| (grid.as_ref(), name.as_str(), category.as_str())).collect();
            match grids[..] {
                [(grid, grid_name, category)] => {
                    prismoid_block_model(grid, grid_name, category, name, envelope.as_ref(), cancel, &phase).map(|loaded| (loaded, StackCounts::default()))
                }
                _ => stacked_prismoid_block_model(&grids, name, envelope.as_ref(), cancel, &phase),
            }
        };
        let apply = move |app: &mut App, result: Result<(LoadedBlockModel, StackCounts)>| match result {
            Ok((loaded, counts)) => {
                let now = app.workspace.active_project().and_then(|project| project.project.metadata.modelling.envelope);
                if let Some(changed) = block_model_inputs_changed(&sources, &app.prismoid_grids, envelope, now) {
                    userspace_warn!("{changed}");
                    return;
                }
                for line in created_lines(&loaded, &grid_names, counts).into_iter().chain(carried) {
                    userspace_log!("{line}");
                }
                app.add_loaded_block_model(loaded);
            }
            Err(error) if !crate::app::jobs::is_cancelled(&error) => {
                userspace_warn!("{}", tr!("cmd-block-model-could-not-create-block-model", error = format!("{error:#}")))
            }
            Err(_) => {}
        };
        let label = match grid_ids.len() {
            1 => tr!("cmd-prismoid-grid-creating-block-model"),
            _ => tr!("cmd-prismoid-grid-creating-block-model-grids"),
        };
        self.spawn_cancellable_job(label, grid_ids.into_iter().map(crate::app::jobs::JobKey::PrismoidGrid).collect(), compute, apply);
        Ok(())
    }

    /// Create a regular block model of cubes of side `size` across the model
    /// envelope from the prismoid grids `grid_ids`, named `name`, once the
    /// entry rules hold.
    pub(crate) fn create_regular_block_model_from_prismoid_grids(&mut self, grid_ids: Vec<PrismoidGridId>, size: f64, name: String) -> Result<()> {
        let envelope = self
            .workspace
            .active_project()
            .and_then(|project| project.project.metadata.modelling.envelope)
            .with_context(|| tr!("block-model-regular-no-envelope"))?;
        let mut items = Vec::with_capacity(grid_ids.len());
        for id in &grid_ids {
            let item = self.prismoid_grids.iter().find(|item| item.id == *id && item.state.loaded).with_context(|| {
                // Named from the project; a grid gone from it has no name.
                match self.prismoid_grids.iter().find(|item| item.id == *id) {
                    Some(item) => tr!("cmd-prismoid-grid-regular-not-loaded", grid = item.name.clone()),
                    None => tr!("cmd-commands-select-one-loaded-prismoid-grid"),
                }
            })?;
            items.push(item);
        }
        let rows: Vec<RegularBlockGrid> = items.iter().copied().map(regular_block_grid).collect();
        regular_block_issue(Some(&envelope), &rows, size).map_err(anyhow::Error::msg)?;
        let ordered = regular_order(items);
        // The grids as read, so a grid changed in place while the job runs
        // is seen at apply.
        let sources: Vec<(PrismoidGridId, std::sync::Arc<PrismoidGrid>, String)> =
            ordered.iter().map(|item| (item.id, std::sync::Arc::clone(&item.grid), item.name.clone())).collect();
        let grids: Vec<(std::sync::Arc<PrismoidGrid>, String, String)> = ordered
            .into_iter()
            .map(|item| (std::sync::Arc::clone(&item.grid), item.name.clone(), item.category().to_owned()))
            .collect();
        let mut carried: Vec<String> = Vec::new();
        for (grid, _, _) in &grids {
            if let Some(line) = carried_line(grid)
                && !carried.contains(&line)
            {
                carried.push(line);
            }
        }
        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| -> Result<(LoadedBlockModel, RegularCounts)> {
            let grids: Vec<(&PrismoidGrid, &str, &str)> = grids.iter().map(|(grid, name, category)| (grid.as_ref(), name.as_str(), category.as_str())).collect();
            regular_block_model(&grids, &envelope, size, name, cancel, &progress.phase(0.0, 1.0))
        };
        let apply = move |app: &mut App, result: Result<(LoadedBlockModel, RegularCounts)>| match result {
            Ok((loaded, counts)) => {
                let now = app.workspace.active_project().and_then(|project| project.project.metadata.modelling.envelope);
                if let Some(changed) = regular_inputs_changed(&sources, &app.prismoid_grids, envelope, now) {
                    userspace_warn!("{changed}");
                    return;
                }
                let volume: f64 = loaded.model.shared_numeric_values("volume").map_or(0.0, |volumes| volumes.iter().sum());
                userspace_log!(
                    "{}",
                    tr!(
                        "cmd-prismoid-grid-created-regular-block-model",
                        name = loaded.name.clone(),
                        blocks = loaded.model.metadata.n_blocks.to_string(),
                        boxes = counts.boxes.to_string(),
                        volume = format!("{volume:.2}")
                    )
                );
                if counts.mixed > 0 {
                    userspace_log!("{}", tr!("cmd-prismoid-grid-regular-mixed", count = counts.mixed.to_string()));
                }
                if counts.overlap > 0 {
                    userspace_log!("{}", tr!("cmd-prismoid-grid-regular-overlap", count = counts.overlap.to_string()));
                }
                for line in carried {
                    userspace_log!("{line}");
                }
                app.add_loaded_block_model(loaded);
                if counts.no_density > 0 {
                    userspace_warn!("{}", tr!("cmd-prismoid-grid-regular-no-density", count = counts.no_density.to_string()));
                }
            }
            Err(error) if !crate::app::jobs::is_cancelled(&error) => {
                userspace_warn!("{}", tr!("cmd-block-model-could-not-create-block-model", error = format!("{error:#}")))
            }
            Err(_) => {}
        };
        self.spawn_cancellable_job(
            tr!("cmd-prismoid-grid-creating-regular-block-model"),
            grid_ids.into_iter().map(crate::app::jobs::JobKey::PrismoidGrid).collect(),
            compute,
            apply,
        );
        Ok(())
    }

    /// Open Create Regular Block Model from Prismoid Grids with the loaded
    /// grids in the selection ticked.
    pub(crate) fn open_create_regular_block_model(&mut self) {
        self.editor.regular_block_model_open = true;
        self.editor.regular_block_model_size_auto = true;
        self.editor.regular_block_model_name_auto = true;
        self.editor.regular_block_model_name_input.clear();
        self.set_regular_block_grids(self.selected_prismoid_grids());
    }

    /// Tick the loaded grids of `ids` in the regular block model's dialog.
    pub(crate) fn set_regular_block_grids(&mut self, ids: Vec<PrismoidGridId>) {
        let items = regular_order(self.prismoid_grids.iter().filter(|item| item.state.loaded && ids.contains(&item.id)).collect());
        follow_regular_ticks(&mut self.editor, &items);
    }

    /// Make one block model the whole selection.
    ///
    /// The explorer's properties panel shows a block model's colours and slice
    /// only while it is selected, and clicking it in the tree is the other way
    /// (besides picking it in the viewport) to say which one.
    pub(crate) fn close_block_model(&mut self, id: BlockModelId) {
        self.set_item_loaded(crate::model::ItemRef::BlockModel(id), false);
    }

    pub(crate) fn release_blockmodel_runtime(&mut self, id: BlockModelId) {
        let Some(entity_id) = self.block_models.iter_mut().find(|model| model.id == id).map(|model| model.entity_id()) else {
            return;
        };
        self.cancel_jobs(|key| *key == crate::app::jobs::JobKey::BlockModel(id));
        self.editor.selected_handles.remove(&entity_id);
        self.editor.hidden_handles.remove(&entity_id);
        self.editor.translucent_handles.remove(&entity_id);
        self.editor.block_model_table_pages.remove(&id);
        self.editor.viewport_block_model_id = self.editor.viewport_block_model_id.filter(|active| *active != id);
        self.editor.block_model_variable_ranges.retain(|(model_id, _), _| *model_id != id);
        self.invalidate_topology_bounds_and_redraw();
    }

    pub(crate) fn remove_block_model(&mut self, id: BlockModelId) {
        self.cancel_jobs(|key| *key == crate::app::jobs::JobKey::BlockModel(id));
        self.clear_block_model_entity_state(SceneEntityId::BlockModel(id));
        // The solids using it are unlinked in the same undo step.
        self.delete_project_item(ItemRef::BlockModel(id));
        self.request_topology_redraw();
    }

    pub(crate) fn create_ore_triangulation(&mut self, block_model_id: BlockModelId, variable: String, mode: OreFilterMode, min: f64, max: f64, name: String) -> Result<()> {
        let model = self
            .block_models
            .iter()
            .find(|model| model.id == block_model_id)
            .with_context(|| tr!("err-bm-model-not-loaded"))?;
        // BlockModelData is Arc-backed and the two large geometry arrays are Arcs,
        // so this snapshot is constant-time. Variable decoding, filtering,
        // boundary extraction, mesh construction and BVH building all stay
        // off the UI thread.
        let model_data = model.model.clone();
        let blocks = std::sync::Arc::clone(&model.blocks);
        let renderable_block_indices = std::sync::Arc::clone(&model.renderable_block_indices);
        let model_name = model.name.clone();
        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| -> Result<crate::model::triangulation::GeneratedTriangulationLog> {
            if cancel.is_cancelled() {
                anyhow::bail!(crate::app::jobs::Cancelled);
            }
            let values = model_data.numeric_values(&variable)?;
            let default = model_data.variable(&variable).and_then(numeric_variable_default);
            let selected = ore_block_indices(&values, &renderable_block_indices, default, mode, min, max);
            if selected.is_empty() {
                anyhow::bail!(tr!("err-bm-ore-filter-empty"));
            }
            // Boundary extraction dominates; the mesh and BVH build that
            // follow it are single calls, so they close out the bar.
            let (vertices, faces) = boundary_mesh_from_blocks(&model_data, &blocks, &selected, cancel, &progress.phase(0.0, 0.8))?;
            if cancel.is_cancelled() {
                anyhow::bail!(crate::app::jobs::Cancelled);
            }
            let generated = crate::app::commands::triangulation::session::build_generated_triangulation(name, vertices, faces, TriSurfaceType::SolidClosed, |_| Vec::new())?;
            Ok(crate::model::triangulation::GeneratedTriangulationLog {
                generated,
                message: crate::i18n::tr!("cmd-block-model-generated-ore-mesh-from-block", name = model_name.to_string()),
            })
        };
        let apply = move |app: &mut App, result: Result<crate::model::triangulation::GeneratedTriangulationLog>| {
            app.apply_generated_triangulation_job(result, &[]);
        };
        self.spawn_job_reporting_progress(
            crate::i18n::tr!("cmd-block-model-building-ore-mesh"),
            vec![crate::app::jobs::JobKey::BlockModel(block_model_id)],
            compute,
            apply,
        );
        Ok(())
    }
}

/// Every usable interval sample of `variable`, from `holes` only when given.
fn collect_kriging_samples(dataset: &DrillHoleDataset, holes: Option<&[usize]>, variable: &str) -> Vec<KrigingSample> {
    dataset
        .holes
        .iter()
        .enumerate()
        .filter(|(index, _)| holes.is_none_or(|holes| holes.binary_search(index).is_ok()))
        .flat_map(|(_, hole)| {
            hole.intervals.iter().filter_map(move |interval| {
                let DrillValue::Numeric(value) = interval.values.get(variable)? else {
                    return None;
                };
                if !value.is_finite() || !interval.from.is_finite() || !interval.to.is_finite() || interval.to <= interval.from {
                    return None;
                }
                let position = hole.position_at_depth((interval.from + interval.to) * 0.5)?;
                position.is_finite().then_some(KrigingSample { position, value: *value })
            })
        })
        .collect()
}

/// What one block model from several grids `items`, in order, is named
/// after: the strata's name when every grid is of one, else the first
/// grid's.
fn stack_source<'a>(items: &[&'a OpenPrismoidGrid]) -> &'a str {
    let strata = items.first().and_then(|item| item.stratum.as_ref()).map(|stratum| stratum.strata.as_str());
    strata
        .filter(|strata| items.iter().all(|item| item.stratum.as_ref().is_some_and(|stratum| stratum.strata == *strata)))
        .or_else(|| items.first().map(|item| item.name.as_str()))
        .unwrap_or_default()
}

/// The name of one block model from several grids `items`, in order, after
/// [`stack_source`].
fn stack_name(items: &[&OpenPrismoidGrid]) -> String {
    tr!("cmd-prismoid-grid-block-model-name", grid = stack_source(items).to_owned())
}

/// The lines saying what `loaded` was made from the grids `grid_names`, in
/// order, and what its `counts` found: for one grid its created line only.
fn created_lines(loaded: &LoadedBlockModel, grid_names: &[String], counts: StackCounts) -> Vec<String> {
    let volume: f64 = loaded.model.shared_numeric_values("volume").map_or(0.0, |volumes| volumes.iter().sum());
    let blocks = loaded.model.metadata.n_blocks.to_string();
    if let [grid] = grid_names {
        return vec![tr!(
            "cmd-prismoid-grid-created-block-model",
            name = loaded.name.clone(),
            grid = grid.clone(),
            blocks = blocks,
            volume = format!("{volume:.2}")
        )];
    }
    let mut lines = vec![tr!(
        "cmd-prismoid-grid-created-block-model-grids",
        name = loaded.name.clone(),
        grids = grid_names.len().to_string(),
        blocks = blocks,
        volume = format!("{volume:.2}"),
        no_density = counts.no_density.to_string()
    )];
    for index in counts.empty {
        lines.push(tr!("cmd-prismoid-grid-block-model-grid-empty", grid = grid_names[index].clone()));
    }
    if counts.overlap > 0 {
        lines.push(tr!("cmd-prismoid-grid-block-model-overlap", count = counts.overlap.to_string()));
    }
    if !counts.blank.is_empty() {
        lines.push(tr!("cmd-prismoid-grid-block-model-left-blank", columns = counts.blank.join(", ")));
    }
    lines
}

/// A block model of one box per active prismoid, from
/// [`PrismoidGrid::blocks`] in the lattice's frame: each block's volume and
/// vertical thickness, each cell value (the density as `density`, NaN where a
/// cell has none), and its `category` (the interval in a strata, else the
/// grid's name), then its prismoid's corner RLs as [`CORNER_HEIGHT_COLUMNS`];
/// `grid_name` names the grid in refusals.
/// With an `envelope` the frame and extent are the envelope's, from its
/// corner at the base RL, so every model of the project shares them.
fn prismoid_block_model(
    grid: &PrismoidGrid,
    grid_name: &str,
    category: &str,
    name: String,
    envelope: Option<&ModelEnvelope>,
    cancel: &crate::app::jobs::CancelFlag,
    progress: &crate::model::progress::Phase,
) -> Result<LoadedBlockModel> {
    stacked_prismoid_block_model(&[(grid, grid_name, category)], name, envelope, cancel, progress).map(|(loaded, _)| loaded)
}

/// Items between looks at the cancel flag in the block model builds.
const CANCEL_STRIDE: usize = 4096;

/// The items of `items` in order, looking at `cancel` every
/// [`CANCEL_STRIDE`] of them and counting each one done on `counter`;
/// [`Cancelled`](crate::app::jobs::Cancelled) once it is raised.
fn collect_cancellable<T>(items: impl Iterator<Item = T>, cancel: &crate::app::jobs::CancelFlag, counter: &crate::model::progress::Counter) -> Result<Vec<T>> {
    let mut collected = crate::model::prismoid_grid::try_with_capacity(items.size_hint().0)?;
    // Items already counted on `counter`.
    let mut counted = 0;
    for (index, item) in items.enumerate() {
        if index % CANCEL_STRIDE == 0 {
            anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
            counter.advance_by(index - counted);
            counted = index;
        }
        // Growth is by doubling, asked for here so that memory that runs out
        // is an error, not an abort.
        if collected.len() == collected.capacity() {
            let more = collected.len().max(CANCEL_STRIDE);
            collected
                .try_reserve(more)
                .map_err(|_| anyhow::anyhow!(tr!("err-grid-out-of-memory", count = collected.len().saturating_add(more).to_string())))?;
        }
        collected.push(item);
    }
    counter.advance_by(collected.len() - counted);
    Ok(collected)
}

/// What the created lines of a block model of several prismoid grids
/// count beside its blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct StackCounts {
    /// Blocks reaching into ground a block below them in their cell holds.
    overlap: usize,
    /// Blocks without a density: every block where no grid has one.
    no_density: usize,
    /// The grids, by position, that gave no block.
    empty: Vec<usize>,
    /// Value columns some grid giving blocks lacks, left blank on its
    /// blocks; `density` too when no grid has one.
    blank: Vec<String>,
}

/// One block model of every active prismoid of `grids`, each with its name
/// (for refusals) and category, in the order the categories take codes,
/// built as [`prismoid_block_model`] builds one grid's: per block its
/// volume and vertical thickness, each value column as first met over the
/// grids in order (qualities merged by name, every density as `density`,
/// NaN on the blocks of a grid without it), `prismoid_grid` coding the
/// categories of the grids giving blocks, then its own prismoid's corner
/// RLs. Two or more grids must share one lattice; without an `envelope`
/// the frame is the first grid's lattice. Overlaps are counted, not
/// clipped.
fn stacked_prismoid_block_model(
    grids: &[(&PrismoidGrid, &str, &str)],
    name: String,
    envelope: Option<&ModelEnvelope>,
    cancel: &crate::app::jobs::CancelFlag,
    progress: &crate::model::progress::Phase,
) -> Result<(LoadedBlockModel, StackCounts)> {
    let Some((first, first_name, _)) = grids.first() else {
        anyhow::bail!("{}", tr!("cmd-prismoid-grid-block-model-grids-empty"));
    };
    let mut slots = ValueSlots::default();
    // The value columns in the order first met, a density as `None`.
    let mut order: Vec<Option<usize>> = Vec::new();
    // Per grid: its offset in the first grid's cells, its values by slot
    // and its boxes.
    let mut sources = Vec::with_capacity(grids.len());
    let gather = progress.phase(0.0, 0.2);
    for (index, (grid, grid_name, _)) in grids.iter().enumerate() {
        anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
        gather.set_items(index as u64, grids.len() as u64);
        let lattice = &grid.lattice;
        if let Some(envelope) = envelope {
            if (lattice.u, lattice.v) != (glam::DVec2::X, glam::DVec2::Y) {
                anyhow::bail!("{}", tr!("cmd-prismoid-grid-block-model-off-envelope-axes", grid = (*grid_name).to_owned()));
            }
            if !grid.fits(envelope) {
                anyhow::bail!(
                    "{}",
                    tr!(
                        "cmd-prismoid-grid-block-model-outside-envelope",
                        grid = (*grid_name).to_owned(),
                        envelope = envelope.summary()
                    )
                );
            }
        }
        let offset = match index {
            0 => (0, 0),
            _ => lattice.offset_to(&first.lattice).with_context(|| {
                tr!(
                    "cmd-prismoid-grid-block-model-not-one-lattice",
                    grid = (*first_name).to_owned(),
                    size = plan_cell_size(first),
                    other = (*grid_name).to_owned(),
                    other_size = plan_cell_size(grid)
                )
            })?,
        };
        let mut held = Vec::with_capacity(grid.cell_values.len());
        for values in &grid.cell_values {
            let slot = slots.slot(values, index).map_err(|refusal| regular_refusal(refusal, grids))?;
            if !order.contains(&slot) {
                order.push(slot);
            }
            held.push((slot, values));
        }
        let mut blocks = grid.model_blocks(envelope);
        // Without an envelope each grid moves into the first one's frame by
        // its whole cells.
        if envelope.is_none() && offset != (0, 0) {
            let shift = DVec3::new(offset.0 as f64 * lattice.u_sizes[0], offset.1 as f64 * lattice.v_sizes[0], 0.0);
            for (_, block) in &mut blocks {
                (block.lower, block.upper) = (block.lower + shift, block.upper + shift);
            }
        }
        sources.push((offset, held, blocks));
    }
    let mut labels: Vec<&str> = Vec::new();
    let mut codes = vec![0.0; grids.len()];
    let mut counts = StackCounts::default();
    for (index, ((_, _, category), (_, _, blocks))) in grids.iter().zip(&sources).enumerate() {
        if blocks.is_empty() {
            counts.empty.push(index);
            continue;
        }
        let code = labels.iter().position(|label| label == category).unwrap_or_else(|| {
            labels.push(*category);
            labels.len() - 1
        });
        codes[index] = code as f64;
    }
    if labels.is_empty() {
        anyhow::bail!("{}", tr!("cmd-prismoid-grid-block-model-grids-empty"));
    }
    anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
    // Every block's grid and cell, grids in order.
    let total_blocks: usize = sources.iter().map(|(_, _, blocks)| blocks.len()).sum();
    // The placing, the bounds, the two measured columns, one pass per value
    // column and the category and corner-height columns.
    let passes = 2 + 2 + order.len() + 1 + CORNER_HEIGHT_COLUMNS.len();
    let counter = progress.phase(0.2, 0.9).counter(total_blocks.saturating_mul(passes));
    let placed: Vec<(usize, usize)> = collect_cancellable(
        sources
            .iter()
            .enumerate()
            .flat_map(|(index, (_, _, blocks))| blocks.iter().map(move |(cell, _)| (index, *cell))),
        cancel,
        &counter,
    )?;
    let bounds: Vec<BlockBounds> = collect_cancellable(sources.iter().flat_map(|(_, _, blocks)| blocks.iter().map(|(_, block)| *block)), cancel, &counter)?;
    let lattice = &first.lattice;
    let (lower, upper, origin, rotation) = match envelope {
        Some(envelope) => (DVec3::ZERO, DVec3::from_array(envelope.size), envelope.lower(), DMat3::IDENTITY),
        None => {
            let (lower, upper) = bounds.iter().fold((DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)), |(lower, upper), block| {
                (lower.min(block.lower), upper.max(block.upper))
            });
            let rotation = DMat3::from_cols(lattice.u.extend(0.0), lattice.v.extend(0.0), DVec3::Z);
            (lower, upper, lattice.origin.extend(0.0), rotation)
        }
    };
    // The expression `block_volumes` measures each block with, on the boxes
    // the model holds.
    let stretch = rotation.determinant().abs();
    let numeric = |name: &str, values: Vec<f64>| BlockModelColumn {
        name: name.to_owned(),
        values: std::sync::Arc::new(crate::model::formats::block_column::BlockColumn::from_values(&values)),
        categories: None,
        category_colors: std::collections::BTreeMap::new(),
    };
    let mut columns = vec![
        numeric(
            "volume",
            collect_cancellable(bounds.iter().map(|block| (block.upper - block.lower).element_product() * stretch), cancel, &counter)?,
        ),
        numeric(
            "vertical_thickness",
            collect_cancellable(bounds.iter().map(|block| block.upper.z - block.lower.z), cancel, &counter)?,
        ),
    ];
    let quality_names = slots.quality_names();
    for slot in &order {
        let name = slot.map_or("density", |slot| quality_names[slot].as_str());
        let lacking = sources.iter().any(|(_, values, blocks)| !blocks.is_empty() && !values.iter().any(|(held, _)| held == slot));
        if lacking {
            counts.blank.push(name.to_owned());
        }
        let values = collect_cancellable(
            placed.iter().map(|(index, cell)| {
                let found = sources[*index].1.iter().find(|(held, _)| held == slot);
                found.and_then(|(_, values)| values.values[*cell]).unwrap_or(f64::NAN)
            }),
            cancel,
            &counter,
        )?;
        if slot.is_none() {
            counts.no_density = values.iter().filter(|value| value.is_nan()).count();
        }
        columns.push(numeric(name, values));
    }
    // No grid has a density: every block is without one.
    if !order.contains(&None) {
        counts.no_density = placed.len();
        counts.blank.push("density".to_owned());
    }
    columns.push(BlockModelColumn {
        name: "prismoid_grid".to_owned(),
        values: std::sync::Arc::new(crate::model::formats::block_column::BlockColumn::from_values(&collect_cancellable(
            placed.iter().map(|(index, _)| codes[*index]),
            cancel,
            &counter,
        )?)),
        categories: Some(labels.iter().enumerate().map(|(code, label)| (code as u32, (*label).to_owned())).collect()),
        category_colors: std::collections::BTreeMap::new(),
    });
    for (corner, name) in CORNER_HEIGHT_COLUMNS.into_iter().enumerate() {
        columns.push(numeric(
            name,
            collect_cancellable(placed.iter().map(|(index, cell)| grids[*index].0.cell_corner_heights(*cell)[corner]), cancel, &counter)?,
        ));
    }
    counts.overlap = stacked_overlaps(
        placed
            .iter()
            .zip(&bounds)
            .map(|((index, cell), block)| {
                let (columns, (column_offset, row_offset)) = (grids[*index].0.lattice.columns(), sources[*index].0);
                (
                    [(cell % columns) as i64 + column_offset, (cell / columns) as i64 + row_offset],
                    block.lower.z,
                    block.upper.z,
                )
            })
            .collect(),
    );
    anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
    progress.phase(0.9, 1.0).set_fraction(0.0);
    let mut geometry = crate::model::block_model::BlockGeometryBuilder::default();
    for chunk in bounds.chunks(1 << 20) {
        anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
        geometry.extend(chunk);
    }
    let geometry = geometry.finish();
    let retained_geometry_bytes = geometry.heap_bytes();
    let model = BlockModelData::from_columns(bounds.len(), lower, upper, columns, retained_geometry_bytes)?.with_transform(origin, rotation)?;
    let blocks = std::sync::Arc::new(BlockBoundsSource::Explicit(geometry));
    let renderable_block_indices = std::sync::Arc::new(RenderableBlockIndices::All(blocks.len()));
    let uniform_grid = blocks.uniform_grid();
    let opaque_surface_blocks = uniform_grid.as_ref().map_or_else(
        || crate::model::block_model::opaque_irregular_surface_block_count(&blocks, &renderable_block_indices),
        |grid| crate::model::block_model::opaque_surface_block_count(&blocks, &renderable_block_indices, grid),
    );
    let world_bounds = compute_world_bounds(&model, &blocks, &renderable_block_indices);
    let active_color_variable = Some("vertical_thickness".to_owned());
    let active_values_cache = OpenBlockModel::prepare_active_values_cache(&model, &renderable_block_indices, active_color_variable.as_deref());
    let generated_id = uuid::Uuid::new_v4();
    let loaded = LoadedBlockModel {
        name,
        source: BlockModelSource {
            path: std::path::PathBuf::from(format!("generated/{generated_id}.blockmodel")),
            csv_columns: None,
        },
        model,
        blocks,
        renderable_block_indices,
        uniform_grid,
        opaque_surface_blocks,
        world_bounds,
        active_color_variable,
        active_values_cache,
    };
    Ok((loaded, counts))
}

/// What a derived model does to the grid's values, units dropped and the
/// density renamed; `None` when it does neither.
fn carried_line(grid: &PrismoidGrid) -> Option<String> {
    let values = &grid.cell_values;
    if !values.iter().any(|values| values.role == CellValueRole::Density || !values.unit.is_empty()) {
        return None;
    }
    let names: Vec<String> = values
        .iter()
        .map(|values| match column_name(values) {
            renamed if renamed != values.name => tr!("cmd-prismoid-grid-block-model-density-as", name = values.name.clone()),
            same => same.to_owned(),
        })
        .collect();
    Some(tr!("cmd-prismoid-grid-block-model-units", columns = names.join(", ")))
}

/// The block column a grid's values become: one name for every grid's
/// density, so one Field List maps them all.
fn column_name(values: &CellValues) -> &str {
    match values.role {
        CellValueRole::Density => "density",
        CellValueRole::Quality => &values.name,
    }
}

/// A grid as [`regular_order`] sorts it: by the strata it is an interval of.
pub(crate) trait InStrata {
    fn stratum(&self) -> Option<&crate::model::prismoid_grid::Stratum>;
}

impl InStrata for OpenPrismoidGrid {
    fn stratum(&self) -> Option<&crate::model::prismoid_grid::Stratum> {
        self.stratum.as_ref()
    }
}

impl InStrata for crate::ui::state::UiPrismoidGridEntry {
    fn stratum(&self) -> Option<&crate::model::prismoid_grid::Stratum> {
        self.stratum.as_ref()
    }
}

/// The grids in the order their categories take codes and the dialog lists
/// them: each strata in the order its first grid is given, its intervals
/// top first, then the grids in no strata as given.
pub(crate) fn regular_order<T: InStrata + ?Sized>(mut items: Vec<&T>) -> Vec<&T> {
    let mut strata: Vec<String> = Vec::new();
    for item in &items {
        if let Some(stratum) = item.stratum()
            && !strata.contains(&stratum.strata)
        {
            strata.push(stratum.strata.clone());
        }
    }
    items.sort_by_key(|item| match item.stratum() {
        Some(stratum) => (0, strata.iter().position(|name| *name == stratum.strata).unwrap_or(0), stratum.index),
        None => (1, 0, 0),
    });
    items
}

/// Write the ticked `items`, in list order, into the regular block model's
/// dialog. Until typed over, the block size takes the coarsest cell side of
/// any of them and the name the strata when every one is of it, else the
/// first grid; with nothing ticked the size stays and the name empties.
fn follow_regular_ticks(editor: &mut crate::ui::state::EditorState, items: &[&OpenPrismoidGrid]) {
    editor.regular_block_model_grids = items.iter().copied().map(regular_block_grid).collect();
    if editor.regular_block_model_size_auto && !items.is_empty() {
        let coarsest = editor.regular_block_model_grids.iter().flat_map(|grid| grid.cell).fold(0.0, f64::max);
        editor.regular_block_model_size = coarsest;
    }
    if editor.regular_block_model_name_auto {
        editor.regular_block_model_name_input = match items {
            [] => String::new(),
            _ => tr!("cmd-prismoid-grid-regular-block-model-name", source = stack_source(items).to_owned()),
        };
    }
}

/// An input a model was made from that no longer stands.
enum InputChanged {
    /// A grid, by name, removed or changed in place.
    Grid(String),
    /// The model envelope moved.
    Envelope,
}

/// Which input of a model made from `sources` across `envelope` no longer
/// stands for the project's `grids` and envelope `now`, if any.
fn changed_input(
    sources: &[(PrismoidGridId, std::sync::Arc<PrismoidGrid>, String)],
    grids: &[OpenPrismoidGrid],
    envelope: impl Into<Option<ModelEnvelope>>,
    now: Option<ModelEnvelope>,
) -> Option<InputChanged> {
    let changed = sources
        .iter()
        .find(|(id, grid, _)| !grids.iter().any(|item| item.id == *id && std::sync::Arc::ptr_eq(&item.grid, grid)));
    if let Some((_, _, name)) = changed {
        return Some(InputChanged::Grid(name.clone()));
    }
    (now != envelope.into()).then_some(InputChanged::Envelope)
}

/// Why a regular block model measured from `sources` across `envelope` no
/// longer stands for the project's `grids` and envelope `now`: a grid
/// removed or changed in place while it was made, or the envelope moved.
fn regular_inputs_changed(
    sources: &[(PrismoidGridId, std::sync::Arc<PrismoidGrid>, String)],
    grids: &[OpenPrismoidGrid],
    envelope: impl Into<Option<ModelEnvelope>>,
    now: Option<ModelEnvelope>,
) -> Option<String> {
    changed_input(sources, grids, envelope, now).map(|changed| match changed {
        InputChanged::Grid(grid) => tr!("cmd-prismoid-grid-regular-changed", grid = grid),
        InputChanged::Envelope => tr!("cmd-prismoid-grid-regular-envelope-changed"),
    })
}

/// As [`regular_inputs_changed`], worded for Create Block Model from Prismoid
/// Grid, which makes one block per prismoid.
fn block_model_inputs_changed(
    sources: &[(PrismoidGridId, std::sync::Arc<PrismoidGrid>, String)],
    grids: &[OpenPrismoidGrid],
    envelope: impl Into<Option<ModelEnvelope>>,
    now: Option<ModelEnvelope>,
) -> Option<String> {
    changed_input(sources, grids, envelope, now).map(|changed| match changed {
        InputChanged::Grid(grid) => tr!("cmd-prismoid-grid-block-model-changed", grid = grid),
        InputChanged::Envelope => tr!("cmd-prismoid-grid-block-model-envelope-changed"),
    })
}

/// Boxes of the regular frame where two grids hold the same ground in height
/// at a cell centre of either lying in the box; overlap between such points
/// can be missed. Cells that are not ground in their own grid add no point.
fn regular_height_overlaps(
    grids: &[(&PrismoidGrid, &str, &str)],
    envelope: &ModelEnvelope,
    size: f64,
    cancel: &crate::app::jobs::CancelFlag,
    progress: &crate::model::progress::Phase,
) -> anyhow::Result<usize> {
    use rayon::prelude::*;
    if grids.len() < 2 {
        return Ok(0);
    }
    let (lower, upper) = crate::model::prismoid_grid::regular_frame(envelope, size);
    let Ok([columns, rows, layers]) = (crate::model::kriging::KrigingGrid {
        lower,
        upper,
        cell: glam::DVec3::splat(size),
    })
    .dimensions() else {
        return Ok(0);
    };
    let tolerance = 1e-9 * size;
    let edges: Vec<_> = grids.iter().map(|(grid, _, _)| grid.plan_edges()).collect();
    let mut found: std::collections::HashSet<[usize; 3]> = std::collections::HashSet::new();
    let counter = progress.counter(grids.iter().map(|(grid, _, _)| grid.ground_centres().count()).sum());
    for (grid, _, _) in grids {
        let centres: Vec<glam::DVec2> = grid.ground_centres().collect();
        let boxes = centres
            .par_iter()
            .fold(std::collections::HashSet::new, |mut found: std::collections::HashSet<[usize; 3]>, centre| {
                if cancel.is_cancelled() {
                    return found;
                }
                counter.advance_by(1);
                let at = (*centre - lower.truncate()) / size;
                let (column, row) = (at.x.floor(), at.y.floor());
                if column < 0.0 || row < 0.0 || column >= columns as f64 || row >= rows as f64 {
                    return found;
                }
                let heights: Vec<(f64, f64)> = grids
                    .iter()
                    .zip(&edges)
                    .filter_map(|((other, _, _), (u_edges, v_edges))| other.heights_in(*centre, u_edges, v_edges).ok())
                    .collect();
                for (index, (roof_a, floor_a)) in heights.iter().enumerate() {
                    for (roof_b, floor_b) in &heights[index + 1..] {
                        let (top, bottom) = (roof_a.min(*roof_b), floor_a.max(*floor_b));
                        if top - bottom <= tolerance {
                            continue;
                        }
                        let first = ((bottom - lower.z) / size).floor().max(0.0) as usize;
                        let last = (((top - lower.z) / size).ceil().max(0.0) as usize).min(layers);
                        for layer in first..last {
                            let slab = lower.z + layer as f64 * size;
                            if top.min(slab + size) - bottom.max(slab) > tolerance {
                                found.insert([column as usize, row as usize, layer]);
                            }
                        }
                    }
                }
                found
            })
            .reduce(std::collections::HashSet::new, |mut all, part| {
                all.extend(part);
                all
            });
        if cancel.is_cancelled() {
            anyhow::bail!(crate::app::jobs::Cancelled);
        }
        found.extend(boxes);
    }
    progress.finish();
    Ok(found.len())
}

/// What a regular block model's created lines count beside its blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegularCounts {
    /// Boxes in the envelope's lattice, written or not.
    boxes: usize,
    /// Blocks holding ground without a density: every block where no grid
    /// has one.
    no_density: usize,
    /// Blocks where two grids hold the same ground in height.
    overlap: usize,
    /// Blocks holding ground of more than one category.
    mixed: usize,
}

/// A grid's plan cell size for a refusal: one number for a square cell.
fn plan_cell_size(grid: &PrismoidGrid) -> String {
    let size = |sizes: &[f64]| sizes.first().map_or_else(String::new, |size| super::prismoid_grid::cell_size(*size));
    let (x, y) = (size(&grid.lattice.u_sizes), size(&grid.lattice.v_sizes));
    if x == y { x } else { format!("{x} × {y}") }
}

/// A grid as Create Regular Block Model from Prismoid Grids lists it.
fn regular_block_grid(item: &OpenPrismoidGrid) -> RegularBlockGrid {
    let lattice = &item.grid.lattice;
    let first = |sizes: &[f64]| sizes.first().copied().unwrap_or(f64::NAN);
    RegularBlockGrid {
        id: item.id,
        name: item.name.clone(),
        category: item.category().to_owned(),
        cell: [first(&lattice.u_sizes), first(&lattice.v_sizes)],
        cell_label: plan_cell_size(&item.grid),
    }
}

/// The box lattice's dims for cubes of side `size` across `envelope` from
/// `grids`, or the first entry rule broken, in words: an envelope set, a
/// size above 0 and a whole multiple of every grid's cells, in the frame
/// [`regular_frame`] cuts from RL 0. No least size or most blocks refuses it.
///
/// [`regular_frame`]: crate::model::prismoid_grid::regular_frame
pub(crate) fn regular_block_issue(envelope: Option<&ModelEnvelope>, grids: &[RegularBlockGrid], size: f64) -> std::result::Result<[usize; 3], String> {
    let Some(envelope) = envelope else {
        return Err(tr!("block-model-regular-no-envelope"));
    };
    if !(size.is_finite() && size > 0.0) {
        return Err(tr!("cmd-prismoid-grid-regular-no-grid"));
    }
    let whole = |ratio: f64| ratio.round() >= 1.0 && (ratio - ratio.round()).abs() <= crate::model::grid_surface::NODE_TOLERANCE;
    if !grids.iter().all(|grid| whole(size / grid.cell[0]) && whole(size / grid.cell[1])) {
        let mut sizes: Vec<&str> = Vec::new();
        for grid in grids {
            if !sizes.contains(&grid.cell_label.as_str()) {
                sizes.push(&grid.cell_label);
            }
        }
        return Err(tr!("block-model-regular-not-multiple", sizes = sizes.join(", ")));
    }
    // The frame's block counts come from the kriging grid, which refuses only
    // an overflow of its counts, as a 32-bit usize in the browser holds fewer
    // than 4.29e9 blocks.
    let (lower, upper) = crate::model::prismoid_grid::regular_frame(envelope, size);
    KrigingGrid {
        lower,
        upper,
        cell: DVec3::splat(size),
    }
    .dimensions()
    .map_err(|_| tr!("cmd-prismoid-grid-regular-no-grid"))
}

/// A refusal of [`regular_boxes`] or [`ValueSlots`] in words, naming
/// `grids` by position.
fn regular_refusal(refusal: RegularRefusal, grids: &[(&PrismoidGrid, &str, &str)]) -> anyhow::Error {
    match refusal {
        RegularRefusal::Grid => anyhow::anyhow!("{}", tr!("cmd-prismoid-grid-regular-no-grid")),
        RegularRefusal::OffLattice(index) => anyhow::anyhow!("{}", tr!("cmd-prismoid-grid-regular-off-envelope-lattice", grid = grids[index].1.to_owned())),
        RegularRefusal::NotMultiple(index) => anyhow::anyhow!("{}", tr!("block-model-regular-not-multiple", sizes = plan_cell_size(grids[index].0))),
        RegularRefusal::UnitsDiffer {
            quality,
            first,
            first_grid,
            second,
            second_grid,
        } => anyhow::anyhow!(
            "{}",
            tr!(
                "cmd-prismoid-grid-regular-units-differ",
                quality = quality,
                unit = first,
                grid = grids[first_grid].1.to_owned(),
                other_unit = second,
                other = grids[second_grid].1.to_owned()
            )
        ),
        RegularRefusal::OutOfMemory { count } => anyhow::anyhow!("{}", tr!("err-grid-out-of-memory", count = count.to_string())),
        RegularRefusal::Cancelled => anyhow::Error::new(crate::app::jobs::Cancelled),
    }
}

/// A regular block model of `size` cubes across `envelope`, measured by
/// [`regular_boxes`] from `grids`, each with its name and category, in the
/// order the categories take codes. Per block: the modelled `volume`,
/// `fill` (that over the box), each quality, `density` (mass over the
/// whole box) where any grid has one, `prismoid_grid` (the label with the
/// most volume, the earlier on a tie), `share <label>` for each label (its
/// volume over the box), and the box's top and bottom RL as
/// [`CORNER_HEIGHT_COLUMNS`]. Blocks follow the regular order, x fastest,
/// then y, then z; the frame is the envelope's plan corner at the lowest
/// cut of [`regular_frame`], and the extent the boxes' lattice.
///
/// [`regular_frame`]: crate::model::prismoid_grid::regular_frame
fn regular_block_model(
    grids: &[(&PrismoidGrid, &str, &str)],
    envelope: &ModelEnvelope,
    size: f64,
    name: String,
    cancel: &crate::app::jobs::CancelFlag,
    progress: &crate::model::progress::Phase,
) -> Result<(LoadedBlockModel, RegularCounts)> {
    for (grid, grid_name, _) in grids {
        if (grid.lattice.u, grid.lattice.v) != (glam::DVec2::X, glam::DVec2::Y) {
            anyhow::bail!("{}", tr!("cmd-prismoid-grid-block-model-off-envelope-axes", grid = (*grid_name).to_owned()));
        }
        if !grid.fits(envelope) {
            anyhow::bail!(
                "{}",
                tr!(
                    "cmd-prismoid-grid-block-model-outside-envelope",
                    grid = (*grid_name).to_owned(),
                    envelope = envelope.summary()
                )
            );
        }
    }
    // A quality may not take the name of one of the model's own columns.
    let mut own: Vec<String> = ["volume", "fill", "density", "prismoid_grid"]
        .into_iter()
        .chain(CORNER_HEIGHT_COLUMNS)
        .map(str::to_owned)
        .collect();
    own.extend(grids.iter().map(|(_, _, category)| format!("share {category}")));
    for (grid, grid_name, _) in grids {
        for values in grid.cell_values.iter().filter(|values| values.role == CellValueRole::Quality) {
            if let Some(column) = own.iter().find(|column| crate::model::triangulation::same_quality_name(column, &values.name)) {
                anyhow::bail!(
                    "{}",
                    tr!(
                        "cmd-prismoid-grid-regular-name-taken",
                        quality = values.name.clone(),
                        grid = (*grid_name).to_owned(),
                        column = column.clone()
                    )
                );
            }
        }
    }
    let measured: Vec<(&PrismoidGrid, &str)> = grids.iter().map(|(grid, _, category)| (*grid, *category)).collect();
    // Two or more grids add an overlap pass after the boxes: share the bar.
    let (boxes_bar, overlap_bar) = if grids.len() > 1 {
        (progress.phase(0.0, 0.5), progress.phase(0.5, 1.0))
    } else {
        (progress.clone(), progress.clone())
    };
    let boxes = regular_boxes(&measured, envelope, size, cancel, &boxes_bar).map_err(|refusal| regular_refusal(refusal, grids))?;
    if boxes.at.is_empty() {
        anyhow::bail!("{}", tr!("cmd-prismoid-grid-regular-empty"));
    }
    let whole = size.powi(3);
    let (origin, _) = crate::model::prismoid_grid::regular_frame(envelope, size);
    let base = origin.z;
    // The measure gives rows outermost; regular models run x fastest,
    // then y, then z.
    // The passes below only look at the flag between and within themselves;
    // their own progress is not shown, the bar being the boxes' and overlaps'.
    let quiet = crate::model::progress::Progress::new().phase(0.0, 1.0).counter(usize::MAX);
    let mut order: Vec<usize> = collect_cancellable(0..boxes.at.len(), cancel, &quiet)?;
    {
        use rayon::prelude::*;
        // Every box has its own (layer, row, column), so the order is the
        // same whichever sort takes it.
        order.par_sort_unstable_by_key(|index| {
            let [column, row, layer] = boxes.at[*index];
            (layer, row, column)
        });
    }
    anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
    let bounds: Vec<BlockBounds> = collect_cancellable(
        order.iter().map(|index| {
            let [column, row, layer] = boxes.at[*index].map(|at| at as f64);
            BlockBounds {
                lower: DVec3::new(column, row, layer) * size,
                upper: DVec3::new(column + 1.0, row + 1.0, layer + 1.0) * size,
            }
        }),
        cancel,
        &quiet,
    )?;
    let each = |value: &dyn Fn(usize) -> f64| collect_cancellable(order.iter().map(|index| value(*index)), cancel, &quiet);
    let numeric = |name: String, values: Vec<f64>| BlockModelColumn {
        name,
        values: std::sync::Arc::new(crate::model::formats::block_column::BlockColumn::from_values(&values)),
        categories: None,
        category_colors: std::collections::BTreeMap::new(),
    };
    let mut columns = vec![
        numeric("volume".to_owned(), each(&|index| boxes.volume(index))?),
        numeric("fill".to_owned(), each(&|index| boxes.volume(index) / whole)?),
    ];
    for (quality, quality_name) in boxes.qualities.iter().enumerate() {
        columns.push(numeric(quality_name.clone(), each(&|index| boxes.quality_means(index)[quality])?));
    }
    let has_density = grids.iter().any(|(grid, _, _)| grid.cell_values.iter().any(|values| values.role == CellValueRole::Density));
    if has_density {
        columns.push(numeric("density".to_owned(), each(&|index| boxes.mass(index) / whole)?));
    }
    let majority = |index: usize| {
        let volumes = boxes.label_volumes(index);
        let mut most = 0;
        for (label, volume) in volumes.iter().enumerate() {
            if *volume > volumes[most] {
                most = label;
            }
        }
        most as f64
    };
    columns.push(BlockModelColumn {
        name: "prismoid_grid".to_owned(),
        values: std::sync::Arc::new(crate::model::formats::block_column::BlockColumn::from_values(&each(&majority)?)),
        categories: Some(boxes.labels.iter().enumerate().map(|(code, label)| (code as u32, label.clone())).collect()),
        category_colors: std::collections::BTreeMap::new(),
    });
    for (label, label_name) in boxes.labels.iter().enumerate() {
        columns.push(numeric(format!("share {label_name}"), each(&|index| boxes.label_volumes(index)[label] / whole)?));
    }
    for (corner, corner_name) in CORNER_HEIGHT_COLUMNS.into_iter().enumerate() {
        let height = |block: &BlockBounds| base + if corner < 4 { block.upper.z } else { block.lower.z };
        columns.push(numeric(corner_name.to_owned(), collect_cancellable(bounds.iter().map(height), cancel, &quiet)?));
    }
    anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
    let counts = RegularCounts {
        boxes: boxes.dims.iter().product(),
        no_density: order.iter().filter(|index| boxes.mass(**index).is_nan()).count(),
        overlap: regular_height_overlaps(grids, envelope, size, cancel, &overlap_bar)?,
        mixed: order
            .iter()
            .filter(|index| boxes.label_volumes(**index).iter().filter(|volume| **volume > 1e-9 * whole).count() > 1)
            .count(),
    };
    let extent = DVec3::from_array(boxes.dims.map(|dim| dim as f64)) * size;
    let mut geometry = crate::model::block_model::BlockGeometryBuilder::default();
    // A million blocks at a time, as the geometry's own rebuild takes them,
    // so the six temporary columns stay small and the flag is seen.
    for chunk in bounds.chunks(1 << 20) {
        anyhow::ensure!(!cancel.is_cancelled(), crate::app::jobs::Cancelled);
        geometry.extend(chunk);
    }
    let geometry = geometry.finish();
    let retained_geometry_bytes = geometry.heap_bytes();
    let model = BlockModelData::from_columns(bounds.len(), DVec3::ZERO, extent, columns, retained_geometry_bytes)?.with_transform(origin, DMat3::IDENTITY)?;
    let blocks = std::sync::Arc::new(BlockBoundsSource::Explicit(geometry));
    let renderable_block_indices = std::sync::Arc::new(RenderableBlockIndices::All(blocks.len()));
    let uniform_grid = blocks.uniform_grid();
    let opaque_surface_blocks = uniform_grid.as_ref().map_or_else(
        || crate::model::block_model::opaque_irregular_surface_block_count(&blocks, &renderable_block_indices),
        |grid| crate::model::block_model::opaque_surface_block_count(&blocks, &renderable_block_indices, grid),
    );
    let world_bounds = compute_world_bounds(&model, &blocks, &renderable_block_indices);
    let active_color_variable = Some("fill".to_owned());
    let active_values_cache = OpenBlockModel::prepare_active_values_cache(&model, &renderable_block_indices, active_color_variable.as_deref());
    let generated_id = uuid::Uuid::new_v4();
    let loaded = LoadedBlockModel {
        name,
        source: BlockModelSource {
            path: std::path::PathBuf::from(format!("generated/{generated_id}.blockmodel")),
            csv_columns: None,
        },
        model,
        blocks,
        renderable_block_indices,
        uniform_grid,
        opaque_surface_blocks,
        world_bounds,
        active_color_variable,
        active_values_cache,
    };
    Ok((loaded, counts))
}

fn ore_block_indices(values: &[f64], renderable_block_indices: &RenderableBlockIndices, default: Option<f64>, mode: OreFilterMode, min: f64, max: f64) -> Vec<usize> {
    renderable_block_indices
        .iter()
        .filter(|index| {
            let Some(&value) = values.get(*index) else {
                return false;
            };
            if !value.is_finite() || default.is_some_and(|default| (value - default).abs() < 1e-8) || is_no_data_sentinel(value) {
                return false;
            }
            match mode {
                OreFilterMode::GreaterOrEqual => value >= min,
                OreFilterMode::LessOrEqual => value <= min,
                OreFilterMode::Between => value >= min.min(max) && value <= min.max(max),
            }
        })
        .collect()
}

fn preferred_block_model_color_variable(model: &BlockModelData) -> Option<String> {
    let variables = model.numeric_variables();
    variables
        .iter()
        .find(|variable| !variable.special)
        .or_else(|| variables.first())
        .map(|variable| variable.name.clone())
}

fn prepare_initial_block_model_color(model: &BlockModelData, renderable: &RenderableBlockIndices) -> (Option<String>, crate::model::block_model::ActiveValuesCache) {
    let preferred = preferred_block_model_color_variable(model);
    let mut cache = OpenBlockModel::prepare_active_values_cache(model, renderable, preferred.as_deref());
    let preferred_has_range = crate::model::block_model::active_values_cache_has_range(&cache);
    if preferred_has_range {
        return (preferred, cache);
    }

    let categorical = model
        .color_variables()
        .into_iter()
        .find(|variable| !variable.special && matches!(variable.physical_type.as_str(), "namedbyte" | "namedshort"))
        .map(|variable| variable.name.clone());
    if let Some(categorical) = categorical {
        cache = OpenBlockModel::prepare_active_values_cache(model, renderable, Some(&categorical));
        return (Some(categorical), cache);
    }
    (preferred, cache)
}

#[cfg(target_arch = "wasm32")]
fn loaded_block_model_from_bytes(bytes: Vec<u8>, name: String, source: BlockModelSource) -> Result<LoadedBlockModel> {
    let (model, blocks) = if let Some(mapping) = source.csv_columns.as_ref() {
        let parsed = crate::model::formats::csv_block_model::parse(&bytes, mapping).with_context(|| tr!("err-bm-csv-parse-failed", name = name.to_string()))?;
        (parsed.model, std::sync::Arc::new(parsed.blocks))
    } else if source
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"))
    {
        let mapping = crate::model::formats::csv_block_model::preview(&bytes)
            .with_context(|| tr!("err-bm-csv-inspect-failed", name = name.to_string()))?
            .mapping;
        let parsed = crate::model::formats::csv_block_model::parse(&bytes, &mapping).with_context(|| tr!("err-bm-csv-parse-failed", name = name.to_string()))?;
        (parsed.model, std::sync::Arc::new(parsed.blocks))
    } else {
        anyhow::bail!(tr!("err-bm-csv-only"));
    };
    let renderable_block_indices = std::sync::Arc::new(model.renderable_block_indices()?);
    let uniform_grid = blocks.uniform_grid();
    let opaque_surface_blocks = uniform_grid.as_ref().map_or_else(
        || crate::model::block_model::opaque_irregular_surface_block_count(&blocks, &renderable_block_indices),
        |grid| crate::model::block_model::opaque_surface_block_count(&blocks, &renderable_block_indices, grid),
    );
    let world_bounds = compute_world_bounds(&model, &blocks, &renderable_block_indices);
    let (active_color_variable, active_values_cache) = prepare_initial_block_model_color(&model, &renderable_block_indices);
    Ok(LoadedBlockModel {
        name,
        source,
        model,
        blocks,
        renderable_block_indices,
        uniform_grid,
        opaque_surface_blocks,
        world_bounds,
        active_color_variable,
        active_values_cache,
    })
}

fn boundary_mesh_from_blocks(
    model: &BlockModelData,
    blocks: &BlockBoundsSource,
    selected: &[usize],
    cancel: &crate::app::jobs::CancelFlag,
    progress: &crate::model::progress::Phase,
) -> Result<(Vec<mesh_data::Vertex>, Vec<[u32; 3]>)> {
    let mut vertices = Vec::new();
    let mut faces = Vec::new();
    let mut vertex_map: HashMap<[u64; 3], u32> = HashMap::new();
    let tiles = exterior_block_face_tiles(blocks, selected)?;
    let tile_count = tiles.len() as u64;
    for (index, quad) in tiles.into_iter().enumerate() {
        if index.is_multiple_of(4096) {
            if cancel.is_cancelled() {
                anyhow::bail!(crate::app::jobs::Cancelled);
            }
            progress.set_items(index as u64, tile_count);
        }
        add_block_face_tile(model, quad, &mut vertices, &mut faces, &mut vertex_map)?;
    }
    Ok((vertices, faces))
}

#[derive(Clone, Copy, Debug)]
struct FaceRect {
    plane: f64,
    u_min: f64,
    u_max: f64,
    v_min: f64,
    v_max: f64,
}

#[derive(Clone, Copy, Debug)]
struct CoveredRect {
    u_min: f64,
    u_max: f64,
    v_min: f64,
    v_max: f64,
}

#[derive(Clone, Copy, Debug)]
struct FaceCandidate {
    block_index: usize,
    rect: CoveredRect,
}

#[derive(Debug)]
enum FaceRectBvh {
    Leaf {
        bounds: CoveredRect,
        entries: Vec<FaceCandidate>,
    },
    Branch {
        bounds: CoveredRect,
        left: Box<FaceRectBvh>,
        right: Box<FaceRectBvh>,
    },
}

impl FaceRectBvh {
    fn build(mut entries: Vec<FaceCandidate>) -> Self {
        const LEAF_SIZE: usize = 8;
        let bounds = candidate_bounds(&entries);
        if entries.len() <= LEAF_SIZE {
            return Self::Leaf { bounds, entries };
        }

        let mut center_min = [f64::INFINITY; 2];
        let mut center_max = [f64::NEG_INFINITY; 2];
        for entry in &entries {
            let center = [entry.rect.u_min * 0.5 + entry.rect.u_max * 0.5, entry.rect.v_min * 0.5 + entry.rect.v_max * 0.5];
            for axis in 0..2 {
                center_min[axis] = center_min[axis].min(center[axis]);
                center_max[axis] = center_max[axis].max(center[axis]);
            }
        }
        let axis = usize::from(center_max[1] - center_min[1] > center_max[0] - center_min[0]);
        entries.sort_by(|a, b| {
            let a_center = if axis == 0 {
                a.rect.u_min * 0.5 + a.rect.u_max * 0.5
            } else {
                a.rect.v_min * 0.5 + a.rect.v_max * 0.5
            };
            let b_center = if axis == 0 {
                b.rect.u_min * 0.5 + b.rect.u_max * 0.5
            } else {
                b.rect.v_min * 0.5 + b.rect.v_max * 0.5
            };
            a_center.total_cmp(&b_center)
        });
        let right_entries = entries.split_off(entries.len() / 2);
        Self::Branch {
            bounds,
            left: Box::new(Self::build(entries)),
            right: Box::new(Self::build(right_entries)),
        }
    }

    fn query(&self, query: CoveredRect, matches: &mut Vec<FaceCandidate>) {
        match self {
            Self::Leaf { bounds, entries } => {
                if !rects_overlap(*bounds, query) {
                    return;
                }
                matches.extend(entries.iter().copied().filter(|entry| rects_overlap(entry.rect, query)));
            }
            Self::Branch { bounds, left, right } => {
                if !rects_overlap(*bounds, query) {
                    return;
                }
                left.query(query, matches);
                right.query(query, matches);
            }
        }
    }
}

fn candidate_bounds(entries: &[FaceCandidate]) -> CoveredRect {
    entries.iter().fold(
        CoveredRect {
            u_min: f64::INFINITY,
            u_max: f64::NEG_INFINITY,
            v_min: f64::INFINITY,
            v_max: f64::NEG_INFINITY,
        },
        |bounds, entry| CoveredRect {
            u_min: bounds.u_min.min(entry.rect.u_min),
            u_max: bounds.u_max.max(entry.rect.u_max),
            v_min: bounds.v_min.min(entry.rect.v_min),
            v_max: bounds.v_max.max(entry.rect.v_max),
        },
    )
}

fn rects_overlap(a: CoveredRect, b: CoveredRect) -> bool {
    a.u_min < b.u_max && b.u_min < a.u_max && a.v_min < b.v_max && b.v_min < a.v_max
}

/// Tiles only the exposed portion of every selected block face. Plane maps
/// find blocks on the opposite side of each face; subdividing at all overlap
/// edges handles one-large-to-many-small sub-block adjacency without leaving
/// coplanar internal partitions in the generated solid.
fn exterior_block_face_tiles(blocks: &BlockBoundsSource, selected: &[usize]) -> Result<Vec<[DVec3; 4]>> {
    let mut seen = HashSet::new();
    let mut selected_indices = Vec::with_capacity(selected.len());
    for &index in selected {
        let block = blocks.get(index).with_context(|| tr!("err-bm-ore-index-range", index = index.to_string()))?;
        if !block.lower.is_finite() || !block.upper.is_finite() || !block.lower.cmplt(block.upper).all() {
            anyhow::bail!(tr!("err-bm-ore-bad-bounds", index = index.to_string()));
        }
        if seen.insert(index) {
            selected_indices.push(index);
        }
    }

    // For each face direction, index the boundary plane of a potential block
    // on the opposite side: upper X blocks cover -X faces, lower X blocks
    // cover +X faces, and likewise for Y/Z.
    let mut plane_entries: [HashMap<u64, Vec<FaceCandidate>>; 6] = std::array::from_fn(|_| HashMap::new());
    for &index in &selected_indices {
        let block = blocks.get(index).with_context(|| tr!("err-bm-ore-index-range", index = index.to_string()))?;
        let planes = [block.upper.x, block.lower.x, block.upper.y, block.lower.y, block.upper.z, block.lower.z];
        for (face_index, plane) in planes.into_iter().enumerate() {
            let face = block_face_rect(block, face_index);
            plane_entries[face_index].entry(quantize_micrometres(plane)).or_default().push(FaceCandidate {
                block_index: index,
                rect: CoveredRect {
                    u_min: face.u_min,
                    u_max: face.u_max,
                    v_min: face.v_min,
                    v_max: face.v_max,
                },
            });
        }
    }
    let opposite_planes = plane_entries.map(|groups| groups.into_iter().map(|(plane, entries)| (plane, FaceRectBvh::build(entries))).collect::<HashMap<_, _>>());

    let mut exposed_planes: [HashMap<u64, (f64, Vec<CoveredRect>)>; 6] = std::array::from_fn(|_| HashMap::new());
    for &index in &selected_indices {
        let block = blocks.get(index).with_context(|| tr!("err-bm-ore-index-range", index = index.to_string()))?;
        for (face_index, plane_index) in opposite_planes.iter().enumerate() {
            let face = block_face_rect(block, face_index);
            let mut covered = Vec::new();
            if let Some(indexed_faces) = plane_index.get(&quantize_micrometres(face.plane)) {
                let query = CoveredRect {
                    u_min: face.u_min,
                    u_max: face.u_max,
                    v_min: face.v_min,
                    v_max: face.v_max,
                };
                let mut candidates = Vec::new();
                indexed_faces.query(query, &mut candidates);
                for candidate in candidates {
                    if candidate.block_index == index {
                        continue;
                    }
                    let overlap = CoveredRect {
                        u_min: face.u_min.max(candidate.rect.u_min),
                        u_max: face.u_max.min(candidate.rect.u_max),
                        v_min: face.v_min.max(candidate.rect.v_min),
                        v_max: face.v_max.min(candidate.rect.v_max),
                    };
                    if overlap.u_min < overlap.u_max && overlap.v_min < overlap.v_max {
                        covered.push(overlap);
                    }
                }
            }
            exposed_planes[face_index]
                .entry(quantize_micrometres(face.plane))
                .or_insert_with(|| (face.plane, Vec::new()))
                .1
                .extend(uncovered_face_rects(face, &covered));
        }
    }
    let mut tiles = Vec::new();
    for (face_index, planes) in exposed_planes.into_iter().enumerate() {
        for (_, (plane, exposed)) in planes {
            tiles.extend(
                conforming_rect_tiles(&exposed)
                    .into_iter()
                    .map(|rect| face_tile(plane, rect.u_min, rect.u_max, rect.v_min, rect.v_max, face_index)),
            );
        }
    }
    Ok(tiles)
}

fn block_face_rect(block: BlockBounds, face_index: usize) -> FaceRect {
    match face_index {
        0 => FaceRect {
            plane: block.lower.x,
            u_min: block.lower.y,
            u_max: block.upper.y,
            v_min: block.lower.z,
            v_max: block.upper.z,
        },
        1 => FaceRect {
            plane: block.upper.x,
            u_min: block.lower.y,
            u_max: block.upper.y,
            v_min: block.lower.z,
            v_max: block.upper.z,
        },
        2 => FaceRect {
            plane: block.lower.y,
            u_min: block.lower.x,
            u_max: block.upper.x,
            v_min: block.lower.z,
            v_max: block.upper.z,
        },
        3 => FaceRect {
            plane: block.upper.y,
            u_min: block.lower.x,
            u_max: block.upper.x,
            v_min: block.lower.z,
            v_max: block.upper.z,
        },
        4 => FaceRect {
            plane: block.lower.z,
            u_min: block.lower.x,
            u_max: block.upper.x,
            v_min: block.lower.y,
            v_max: block.upper.y,
        },
        _ => FaceRect {
            plane: block.upper.z,
            u_min: block.lower.x,
            u_max: block.upper.x,
            v_min: block.lower.y,
            v_max: block.upper.y,
        },
    }
}

fn uncovered_face_rects(face: FaceRect, covered: &[CoveredRect]) -> Vec<CoveredRect> {
    let mut uncovered = vec![CoveredRect {
        u_min: face.u_min,
        u_max: face.u_max,
        v_min: face.v_min,
        v_max: face.v_max,
    }];
    for cover in covered {
        let mut next = Vec::new();
        for tile in uncovered {
            subtract_covered_rect(tile, *cover, &mut next);
        }
        uncovered = next;
        if uncovered.is_empty() {
            break;
        }
    }
    uncovered
}

fn subtract_covered_rect(tile: CoveredRect, cover: CoveredRect, output: &mut Vec<CoveredRect>) {
    let intersection = CoveredRect {
        u_min: tile.u_min.max(cover.u_min),
        u_max: tile.u_max.min(cover.u_max),
        v_min: tile.v_min.max(cover.v_min),
        v_max: tile.v_max.min(cover.v_max),
    };
    if intersection.u_min >= intersection.u_max || intersection.v_min >= intersection.v_max {
        output.push(tile);
        return;
    }

    if tile.u_min < intersection.u_min {
        output.push(CoveredRect {
            u_min: tile.u_min,
            u_max: intersection.u_min,
            v_min: tile.v_min,
            v_max: tile.v_max,
        });
    }
    if intersection.u_max < tile.u_max {
        output.push(CoveredRect {
            u_min: intersection.u_max,
            u_max: tile.u_max,
            v_min: tile.v_min,
            v_max: tile.v_max,
        });
    }
    if tile.v_min < intersection.v_min {
        output.push(CoveredRect {
            u_min: intersection.u_min,
            u_max: intersection.u_max,
            v_min: tile.v_min,
            v_max: intersection.v_min,
        });
    }
    if intersection.v_max < tile.v_max {
        output.push(CoveredRect {
            u_min: intersection.u_min,
            u_max: intersection.u_max,
            v_min: intersection.v_max,
            v_max: tile.v_max,
        });
    }
}

/// Retile a planar union on its complete endpoint grid. Splitting a large
/// exterior rectangle at neighboring sub-block corners gives the final mesh
/// matching edges instead of topological T-junctions.
fn conforming_rect_tiles(rects: &[CoveredRect]) -> Vec<CoveredRect> {
    let mut u_cuts = Vec::with_capacity(rects.len() * 2);
    let mut v_cuts = Vec::with_capacity(rects.len() * 2);
    for rect in rects {
        u_cuts.extend([rect.u_min, rect.u_max]);
        v_cuts.extend([rect.v_min, rect.v_max]);
    }
    u_cuts.sort_by(f64::total_cmp);
    v_cuts.sort_by(f64::total_cmp);
    u_cuts.dedup_by(|a, b| *a == *b);
    v_cuts.dedup_by(|a, b| *a == *b);

    let mut cells = HashSet::<(usize, usize)>::new();
    for rect in rects {
        let u_start = u_cuts.binary_search_by(|value| value.total_cmp(&rect.u_min)).expect("rectangle endpoint was inserted");
        let u_end = u_cuts.binary_search_by(|value| value.total_cmp(&rect.u_max)).expect("rectangle endpoint was inserted");
        let v_start = v_cuts.binary_search_by(|value| value.total_cmp(&rect.v_min)).expect("rectangle endpoint was inserted");
        let v_end = v_cuts.binary_search_by(|value| value.total_cmp(&rect.v_max)).expect("rectangle endpoint was inserted");
        for u in u_start..u_end {
            for v in v_start..v_end {
                cells.insert((u, v));
            }
        }
    }
    let mut cells = cells.into_iter().collect::<Vec<_>>();
    cells.sort_unstable();
    cells
        .into_iter()
        .map(|(u, v)| CoveredRect {
            u_min: u_cuts[u],
            u_max: u_cuts[u + 1],
            v_min: v_cuts[v],
            v_max: v_cuts[v + 1],
        })
        .collect()
}

fn face_tile(plane: f64, u_min: f64, u_max: f64, v_min: f64, v_max: f64, face_index: usize) -> [DVec3; 4] {
    match face_index {
        0 => [
            DVec3::new(plane, u_min, v_min),
            DVec3::new(plane, u_max, v_min),
            DVec3::new(plane, u_max, v_max),
            DVec3::new(plane, u_min, v_max),
        ],
        1 => [
            DVec3::new(plane, u_min, v_min),
            DVec3::new(plane, u_min, v_max),
            DVec3::new(plane, u_max, v_max),
            DVec3::new(plane, u_max, v_min),
        ],
        2 => [
            DVec3::new(u_min, plane, v_min),
            DVec3::new(u_min, plane, v_max),
            DVec3::new(u_max, plane, v_max),
            DVec3::new(u_max, plane, v_min),
        ],
        3 => [
            DVec3::new(u_min, plane, v_min),
            DVec3::new(u_max, plane, v_min),
            DVec3::new(u_max, plane, v_max),
            DVec3::new(u_min, plane, v_max),
        ],
        4 => [
            DVec3::new(u_min, v_min, plane),
            DVec3::new(u_max, v_min, plane),
            DVec3::new(u_max, v_max, plane),
            DVec3::new(u_min, v_max, plane),
        ],
        _ => [
            DVec3::new(u_min, v_min, plane),
            DVec3::new(u_min, v_max, plane),
            DVec3::new(u_max, v_max, plane),
            DVec3::new(u_max, v_min, plane),
        ],
    }
}

fn add_block_face_tile(
    model: &BlockModelData,
    quad: [DVec3; 4],
    vertices: &mut Vec<mesh_data::Vertex>,
    faces: &mut Vec<[u32; 3]>,
    vertex_map: &mut HashMap<[u64; 3], u32>,
) -> Result<()> {
    let mut indices = [0u32; 4];
    for (dst, corner) in indices.iter_mut().zip(quad) {
        let world = model.local_to_world(corner);
        let key = point_key(world);
        *dst = if let Some(index) = vertex_map.get(&key) {
            *index
        } else {
            let index = u32::try_from(vertices.len()).map_err(|_| anyhow::anyhow!(tr!("err-bm-ore-too-many-vertices")))?;
            vertices.push(mesh_data::Vertex::new(world.x, world.y, world.z));
            vertex_map.insert(key, index);
            index
        };
    }
    faces.push([indices[0], indices[1], indices[2]]);
    faces.push([indices[0], indices[2], indices[3]]);
    Ok(())
}

fn point_key(point: DVec3) -> [u64; 3] {
    [quantize_micrometres(point.x), quantize_micrometres(point.y), quantize_micrometres(point.z)]
}
