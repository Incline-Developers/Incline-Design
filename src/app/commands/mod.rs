pub(crate) mod blasting;
pub(crate) mod block_model;
pub(crate) mod dig_strips;
pub(crate) mod drawing; // Handles finishing polylines, creating points, etc commands
pub(crate) mod drill_hole;
pub(crate) mod field_animation; // The playback deck: a block model played through in the order of a field.
pub(crate) mod file; // Handles importing, exportings, etc. commands
pub(crate) mod folder; // Handles explorer folder create/delete/rename/move commands, for every section
pub(crate) mod haulage;
pub(crate) mod layer; // Handles creating layers, deleting layers, etc. commands
pub(crate) mod npv_schedule; // Handles the schedules under optimization scenarios.
pub(crate) mod object_edit;
pub(crate) mod omf; // Whole-project Open Mining Format interchange.
pub(crate) mod optimization; // Handles pit optimization's scenario list, editor and scenarios file.
pub(crate) mod pit_design; // Designs a pit's benches and ramp from a closed string.
pub(crate) mod pit_evaluation; // Measures what each pit design takes out of the ground.
pub(crate) mod pit_rehab; // Reshapes a dump into one even slope for its rehabilitation.
pub(crate) mod pit_roads; // Keeps every pit design's ramps in the haul network as roads.
pub(crate) mod point_cloud; // Handles importing/loading point clouds, etc. commands
pub(crate) mod prismoid_grid;
pub(crate) mod products; // Handles the Drill & Blast workspace's stored products.
pub(crate) mod property; // Handles changing colors, fills, etc. commands
pub(crate) mod quality_points;
pub(crate) mod raster; // Handles georeferenced image textures.
pub(crate) mod rename; // Handles renaming layers and project items.
pub(crate) mod reserves; // Handles the Solids workspace's Reserves setup (Field List, block model mappings).
pub(crate) mod residency;
pub(crate) mod scene_selection; // What the selection-driven tools take from the scene selection.
pub(crate) mod schedule;
pub(crate) mod schedule_capture; // Captures the project into the blended model a schedule run solves
pub(crate) mod schedule_readiness; // Handles the Schedule workspace's loader classes and agents.
pub(crate) mod section; // Handles the explorer headings' bulk show/hide/lock actions.
pub(crate) mod session_results; // Thickness work's session-only results, pruned with their layers and surfaces.
pub(crate) mod slice; // Handles the vertical slice view mode.
pub(crate) mod solids; // Handles the Solids workspace's Solids setup (per-solid surfaces, kind, block model).
pub(crate) mod solids_view;
pub(crate) mod strat_check; // Orders a strat column by majority and flags the holes that disagree.
pub(crate) mod string_clean; // Clean Strings: the app side of the open-string clean-up and the rings it leaves.
mod survey; // Handles saved mine grids and transformations of project data.
pub(crate) mod text; // Handles text editing commands
pub(crate) mod thickness_points; // True thickness at each hole and measured pair, against a reference surface.
pub(crate) mod tool_subject; // Opens the tools that work on one named item, on the selection or on what their dialog chooses.
pub(crate) mod triangulation; // Handles loading meshes, deleting meshes, etc. commands
pub(crate) mod view; /* Handles resetting camera view, , etc. commands */

use anyhow::Result;

use crate::{
    app::App,
    i18n::tr,
    model::Command,
    ui::state::{ActiveTool, UiCommand},
    userspace_error, userspace_log, userspace_warn,
};

impl<'a> App<'a> {
    pub(crate) fn apply_history_step(&mut self, undo: bool) {
        // Before the step: a carry on ends even when there is none to take.
        if self.editor.end_string_rework_for_history_step() {
            self.invalidate_geometry();
        }
        let seam_surface_ready = self.seam_surface_dialog_ready();
        if self.restore_history_step(undo) {
            return;
        }
        if self.has_pending_move_delta() {
            self.cancel_move_delta();
        }
        let layers = self
            .workspace
            .active_document()
            .map(|document| self.history.required_layers(undo, document))
            .unwrap_or_default();
        if self.restore_layers_for(layers, move |app| app.apply_history_step(undo)) {
            return;
        }
        let needed = self.history.required_items(undo);
        if self.restore_items_for(needed, move |app| app.apply_history_step(undo)) {
            return;
        }
        let stepped = self.with_edit_target(|history, target| if undo { history.undo(target) } else { history.redo(target) });
        let Some((true, effects)) = stepped else {
            return;
        };

        if self.editor.active_layer.is_some_and(|layer_id| self.active_layer() != Some(layer_id)) {
            self.editor.active_layer = None;
        }
        self.editor.selected_handles.clear();
        self.editor.canvas_context_menu_open = false;
        // Rings describe the strings as a build or a clean left them, by
        // vertex number; a step back or forward leaves them describing
        // strings that are no longer there, so they go.
        self.editor.clear_string_rings();
        self.reset_fuse();
        self.cancel_chamfer();
        self.clear_bezier_state();
        // A step that put an item back may have restored one the editor had
        // dropped its references to; a step that removed one leaves those
        // references dangling. Both are settled by the same sweep.
        self.drop_editor_references_to_missing_items();
        self.apply_step_effects(effects);
        // A step can stale a ready Thickness Surfaces dialog's run.
        if seam_surface_ready {
            self.refresh_seam_surface_dialog(true);
        }
        // An open Thin Strings dialog previews the strings as they were.
        self.refresh_thin_preview(true);
        // A copy's first pick is a vertex number on a string the step may
        // have renumbered or removed.
        self.editor.copy_along = None;
        // The string picked to split may be another now.
        self.clear_split_at_crossings();
        // Drags and nudges after an undo or redo start an undo step of
        // their own.
        self.editor.vertex_edit_run = None;
        // Insert Point's marker sits on the string as it was, as do Fill
        // Segment's, the piece Remove Between Crossings shows and the
        // segment Measure Distance reads.
        if matches!(
            self.editor.active_tool,
            ActiveTool::InsertPoint | ActiveTool::FillSegment | ActiveTool::RemoveBetweenCrossings | ActiveTool::MeasureDistance
        ) {
            self.clear_insert_point_marker();
        }
        self.invalidate_geometry();
        // A rollback to a checkpoint takes its next step once this one has
        // landed, which may be after items it needed were loaded.
        self.continue_history_walk();
    }

    /// Step the history towards the mark a rollback is walking to, until it
    /// is there or a step has to wait for items to load; that step's landing
    /// carries the walk on.
    pub(crate) fn continue_history_walk(&mut self) {
        if self.walking_history {
            return;
        }
        let Some(mark) = self.history_walk else {
            return;
        };
        self.walking_history = true;
        loop {
            let undo = match self.history.route_to(mark) {
                Some(crate::model::HistoryRoute::Undo(_)) => true,
                Some(crate::model::HistoryRoute::Redo(_)) => false,
                Some(crate::model::HistoryRoute::Here) | None => {
                    self.history_walk = None;
                    break;
                }
            };
            let before = self.history.mark();
            self.apply_history_step(undo);
            if self.history.mark() == before {
                break;
            }
        }
        self.walking_history = false;
    }

    /// Every string a join at ring `index` moves may be edited from the
    /// canvas.
    fn ring_strings_editable(&self, index: usize) -> bool {
        let document = self.active_document();
        self.editor
            .string_rings
            .get(index)
            .is_some_and(|ring| ring.join_strings().into_iter().all(|id| self.editor.canvas_edits_object(document, id)))
    }

    pub(crate) fn handle_ui_commands(&mut self, commands: Vec<UiCommand>) {
        for command in commands {
            // Each one reports its own failure, in the activity log.
            let _ = self.handle_reported_ui_command(command);
        }
    }

    /// Run one command as the window's controls do, reported in the activity
    /// log, and hand back whether it failed there and then. A command that
    /// starts a background job succeeds once the job is started; the job
    /// reports its own outcome when it lands.
    pub(crate) fn handle_reported_ui_command(&mut self, command: UiCommand) -> Result<()> {
        self.last_ui_command_at = Some(web_time::Instant::now());
        self.redraw_requested = true;
        // A widget being dragged reports the same command every frame.
        // The first opens a console entry for the edit; the rest are that
        // same edit still happening, and would bury the console.
        let mut spec = command.console_report_spec();
        if let (Some(spec), crate::ui::state::UiCommand::Schedule { edit, .. }) = (spec.as_mut(), &command)
            && let Some(subject) = self.schedule_report_subject(edit)
        {
            spec.summary = subject;
        }
        let result = match spec.filter(|_| self.should_report_to_console(&command)) {
            Some(spec) => {
                let report_id = crate::logging::begin_command_report(spec);
                let result = crate::logging::with_report_scope(report_id, || self.handle_ui_command(command));
                crate::logging::finish_command_report(report_id, result.as_ref().err());
                result
            }
            // A command quiet enough to have no row of its own is most
            // often a step of the tool in hand (Drape's Confirm), so
            // whatever it does report goes under that tool's name.
            None => {
                let run = |app: &mut Self| {
                    let result = app.handle_ui_command(command);
                    if let Err(err) = &result {
                        userspace_error!("{}", tr!("cmd-commands-command-failed-error", error = format!("{err:#}")));
                    }
                    result
                };
                match self.editor.active_tool.report_spec() {
                    Some(spec) => crate::logging::with_deferred_report(spec, || run(self)),
                    None => run(self),
                }
            }
        };
        self.redraw_requested = true;
        result
    }
    /// Dispatch a UI command to the relevant domain handler (in the sibling
    /// `commands::*` modules). This is a thin router; the work lives in those
    /// per-domain `impl` blocks.
    pub(crate) fn handle_ui_command(&mut self, command: UiCommand) -> Result<()> {
        let requires_project = matches!(
            &command,
            UiCommand::TransformSurvey { .. }
                | UiCommand::ImportOmfPaths(_)
                | UiCommand::ImportDxfPathsInto(_)
                | UiCommand::ImportTriangulationPaths(_)
                | UiCommand::ImportPointCloudPaths(_)
                | UiCommand::ImportRasterPaths(_)
                | UiCommand::ChooseImportSourceFiles(_)
                | UiCommand::ImportCsvBlockModel { .. }
                | UiCommand::ImportQualityPoints { .. }
                | UiCommand::ImportDrillHole(_)
                | UiCommand::ToggleCreateDrillPattern
                | UiCommand::BeginDrillPatternShapePick
                | UiCommand::CreateDrillPattern { .. }
                | UiCommand::CreateLayer { .. }
                | UiCommand::CreateFolder(_)
                | UiCommand::DeleteFolder { .. }
                | UiCommand::DeleteFolderAndContents { .. }
                | UiCommand::MoveToFolder { .. }
                | UiCommand::OpenCreateTriangulation
                | UiCommand::OpenCreateBlockModel
                | UiCommand::OpenReferencePoints
                | UiCommand::OpenReferenceSurface
                | UiCommand::BuildReferenceSurface { .. }
                | UiCommand::OpenThicknessPoints
                | UiCommand::ChooseThicknessPairs
                | UiCommand::MakeThicknessPoints { .. }
                | UiCommand::OpenSeamSurface
                | UiCommand::MakeSeamSurface { .. }
                | UiCommand::OpenCutTriangulationToSurface
                | UiCommand::ExecuteCutTriangulationToSurface { .. }
                | UiCommand::OpenSmoothSurface
                | UiCommand::ExecuteSmoothSurface { .. }
                | UiCommand::OpenCleanSurface
                | UiCommand::ExecuteCleanSurface { .. }
                | UiCommand::OpenDifferenceSurfaces
                | UiCommand::ExecuteDifferenceSurfaces { .. }
                | UiCommand::OpenMergeSurfaces
                | UiCommand::ExecuteMergeSurfaces { .. }
                | UiCommand::OpenBuildPrismoidGrid
                | UiCommand::ExecuteBuildPrismoidGrid { .. }
                | UiCommand::OpenBuildStrata
                | UiCommand::ExecuteBuildStrata { .. }
                | UiCommand::OpenCreateBlockModelFromPrismoidGrid
                | UiCommand::CreateBlockModelFromPrismoidGrids(_)
                | UiCommand::OpenAddPrismoidQualities
                | UiCommand::ExecuteAddPrismoidQualities { .. }
                | UiCommand::OpenPrismoidGridToSurface
                | UiCommand::ExecutePrismoidGridToSurface { .. }
                | UiCommand::OpenDifferencePrismoidGrids
                | UiCommand::ExecuteDifferencePrismoidGrids { .. }
                | UiCommand::OpenHoleMisfit
                | UiCommand::ExecuteHoleMisfit { .. }
                | UiCommand::TogglePrismoidMask
                | UiCommand::UnmaskAllPrismoids
                | UiCommand::OpenMaskPrismoidGridByPolyline
                | UiCommand::ExecuteMaskPrismoidGridByPolyline { .. }
                | UiCommand::OpenTrimPrismoidGrids
                | UiCommand::ExecuteTrimPrismoidGrids { .. }
                | UiCommand::OpenCreateRegularBlockModel
                | UiCommand::ExecuteCreateRegularBlockModel { .. }
                | UiCommand::BuildCollarPoints { .. }
                | UiCommand::SetModellingSettings(_)
                | UiCommand::OpenModellingSettings
                | UiCommand::BuildReferencePoints { .. }
                | UiCommand::OpenCreateOreTriangulation
                | UiCommand::RenameSeam { .. }
                | UiCommand::MoveBoundary { .. }
                | UiCommand::InsertInterval { .. }
                | UiCommand::DeleteInterval { .. }
                | UiCommand::CleanStrings
                | UiCommand::CleanString(_)
                | UiCommand::JoinAllAtHalfway
                | UiCommand::JoinHereAtHalfway(_)
                | UiCommand::DeleteRingVertex { .. }
                | UiCommand::ShowObjectVertex { .. }
                | UiCommand::ShiftStratColumn { .. }
                | UiCommand::AddReserveField { .. }
                | UiCommand::AddReserveFieldFromColumn { .. }
                | UiCommand::SetReserveFieldAggregation { .. }
                | UiCommand::RequestDeleteReserveField(_)
                | UiCommand::DeleteReserveField(_)
                | UiCommand::SetReserveMapping { .. }
                | UiCommand::SetReserveModelIncluded { .. }
                | UiCommand::AddSolid { .. }
                | UiCommand::ExplodePitDesign(_)
                | UiCommand::DeleteSolid(_)
                | UiCommand::SaveSolidPreviewToProject
                | UiCommand::UpdateSolid { .. }
                | UiCommand::SetSolidsTopography { .. }
                | UiCommand::RecomputeReserveStats(_)
                | UiCommand::RunPlanningStage(_)
                | UiCommand::RunAllPlanningStages
                | UiCommand::RunScheduleStage(_)
                | UiCommand::RunAllScheduleStages
                | UiCommand::RunHaulageStage(_)
                | UiCommand::RunAllHaulageStages
                | UiCommand::SetAutoRun(_)
                | UiCommand::ExportVideo(_)
                | UiCommand::RunSchedulePeriod
                | UiCommand::RunAllSchedulePeriods
                | UiCommand::ImproveSchedule
                | UiCommand::FocusScheduleAnimationSolid(_)
                | UiCommand::Haulage { .. }
                | UiCommand::StartHaulRoad
                | UiCommand::FinishHaulRoad
                | UiCommand::LinkHaulBlocks(_)
                | UiCommand::ConvertHaulSelection
                | UiCommand::NewHaulDestination { .. }
                | UiCommand::ExportHaulRoads
                | UiCommand::Schedule { .. }
                | UiCommand::RunOptimizationScenario(_)
        );
        if requires_project && !self.workspace.has_active_project() {
            anyhow::bail!(crate::i18n::tr!("err-surf-project-required"));
        }
        if let Some(name) = self.referenced_target_of(&command) {
            anyhow::bail!(crate::i18n::tr!("cmd-referenced-read-only", name = name));
        }
        match command {
            UiCommand::Window(action) => {
                self.apply_window_action(action);
                Ok(())
            }
            UiCommand::SetActiveTool(tool) => {
                self.set_active_tool_from_toolbar(tool);
                Ok(())
            }
            UiCommand::ToggleCreateDrillPattern => {
                if self.editor.drill_pattern_open {
                    self.editor.close_drill_pattern();
                } else {
                    self.set_active_tool_from_toolbar(ActiveTool::None);
                    self.editor.begin_drill_pattern();
                }
                self.invalidate_geometry();
                Ok(())
            }
            UiCommand::BeginDrillPatternShapePick => {
                self.editor.drill_pattern_awaiting_shape_pick = true;
                self.editor.viewport_pick_hover_label = None;
                self.editor.tool_highlight_id = None;
                self.invalidate_geometry();
                Ok(())
            }
            UiCommand::CreateDrillPattern { name, collars, depth, diameter } => self.create_drill_pattern(name, collars, depth, diameter),
            UiCommand::CopyCutsTo(targets) => {
                self.copy_cuts_to(&targets);
                Ok(())
            }
            UiCommand::AddToSequence { rows, blast } => {
                self.add_to_sequence(&rows, blast);
                Ok(())
            }
            UiCommand::ClearSelection => {
                self.editor.clear_scene_selection();
                self.active_triangulation = None;
                self.invalidate_geometry();
                Ok(())
            }
            UiCommand::ConfirmDrapeSelection => {
                self.confirm_drape_selection();
                Ok(())
            }
            UiCommand::SetFlyModeEnabled(enabled) => {
                self.set_fly_mode_enabled(enabled);
                Ok(())
            }
            UiCommand::SetSliceModeEnabled(enabled) => {
                self.set_slice_mode_enabled(enabled);
                Ok(())
            }
            UiCommand::NewProject => {
                self.choose_new_project();
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            #[cfg(target_arch = "wasm32")]
            UiCommand::SaveBrowserProjectAs { runtime_id, name } => self.save_browser_project_as(runtime_id, name),
            #[cfg(target_arch = "wasm32")]
            UiCommand::CancelBrowserProjectSave => {
                self.cancel_browser_project_save();
                Ok(())
            }
            UiCommand::OpenProject => {
                self.choose_open_project();
                Ok(())
            }
            UiCommand::ActivateTrackedProject(project) => self.activate_tracked_project(project),
            UiCommand::RemoveTrackedProject(project) => self.remove_tracked_project(project),
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::ShowProjectInFileManager => self.show_active_project_in_file_manager(),
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::ShowTrackedProjectInFileManager(path) => file::show_in_file_manager(&path),
            UiCommand::CloseStartupDialog => self.dismiss_startup_dialog(),
            UiCommand::ImportOmfPaths(paths) => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = paths;
                    self.import_web_omf_sources()
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.import_omf_paths(paths);
                    Ok(())
                }
            }
            UiCommand::ImportDxfPathsInto(paths) => self.import_dxf_paths_into(paths),
            UiCommand::ImportTriangulationPaths(paths) => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = paths;
                    self.import_web_triangulation_sources()
                }
                #[cfg(not(target_arch = "wasm32"))]
                self.execute_file_dialog_action(file::FileDialogAction::ImportTriangulation(paths))
            }
            UiCommand::ImportPointCloudPaths(paths) => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = paths;
                    self.import_web_point_cloud_sources()
                }
                #[cfg(not(target_arch = "wasm32"))]
                self.execute_file_dialog_action(file::FileDialogAction::ImportPointCloud(paths))
            }
            UiCommand::ImportRasterPaths(paths) => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = paths;
                    self.import_web_raster_sources()
                }
                #[cfg(not(target_arch = "wasm32"))]
                self.execute_file_dialog_action(file::FileDialogAction::ImportRaster(paths))
            }
            UiCommand::LoadRaster(id) => {
                self.set_item_loaded(crate::model::ItemRef::Raster(id), true);
                Ok(())
            }
            UiCommand::UnloadRaster(id) => {
                self.unload_raster(id);
                Ok(())
            }
            UiCommand::ToggleRasterLocked(id) => {
                if !self.editor.locked_rasters.remove(&id) {
                    self.editor.locked_rasters.insert(id);
                }
                self.redraw_requested = true;
                Ok(())
            }
            UiCommand::RemoveRaster(id) => {
                self.remove_raster(id);
                Ok(())
            }
            UiCommand::DrapeRaster(id) => self.drape_raster_over_surfaces(id),
            UiCommand::UndrapeRaster(id) => {
                self.undrape_raster(id);
                Ok(())
            }
            UiCommand::UndrapeAllRasters => {
                self.undrape_all_rasters();
                Ok(())
            }
            UiCommand::ClearActiveTriangulationRaster => self.clear_active_triangulation_raster(),
            UiCommand::LoadPrismoidGrid(id) => {
                self.set_item_loaded(crate::model::ItemRef::PrismoidGrid(id), true);
                Ok(())
            }
            UiCommand::ClosePrismoidGrid(id) => {
                self.set_item_loaded(crate::model::ItemRef::PrismoidGrid(id), false);
                Ok(())
            }
            UiCommand::RemovePrismoidGrid(id) => {
                self.remove_prismoid_grid(id);
                Ok(())
            }
            UiCommand::LoadPointCloud(id) => {
                self.set_item_loaded(crate::model::ItemRef::PointCloud(id), true);
                Ok(())
            }
            UiCommand::ClosePointCloud(id) => {
                self.close_point_cloud(id);
                Ok(())
            }
            UiCommand::RemovePointCloud(id) => {
                self.remove_point_cloud(id);
                Ok(())
            }
            UiCommand::ChooseImportSourceFiles(kind) => {
                self.choose_import_source_files(kind);
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            UiCommand::ClearBrowserImportSelection(kind) => {
                self.clear_browser_import_selection(kind);
                Ok(())
            }
            UiCommand::ImportCsvBlockModel { path, mapping } => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = path;
                    self.import_web_csv_block_model(mapping)
                }
                #[cfg(not(target_arch = "wasm32"))]
                self.import_block_model_source(crate::model::block_model::BlockModelSource { path, csv_columns: Some(mapping) })
            }
            UiCommand::ImportQualityPoints { path, mapping } => self.import_quality_points(path, mapping),
            UiCommand::ExportOmf(selection) => self.choose_export_omf(&selection),
            UiCommand::ExportProjectDxf(runtime_id) => {
                self.choose_export_project_dxf(runtime_id);
                Ok(())
            }
            UiCommand::ExportViewportImage => {
                self.spawn_export_viewport_image_dialog();
                Ok(())
            }
            UiCommand::ExportLayerDxf(layer) => {
                self.choose_export_layer_dxf(layer);
                Ok(())
            }
            UiCommand::ExportTriangulationAs(id, format) => {
                self.choose_export_triangulation_as(id, format);
                Ok(())
            }
            UiCommand::ExportBlockModelCsv(id) => {
                self.choose_export_block_model_csv(id);
                Ok(())
            }
            UiCommand::ExportScheduleReport(export) => {
                let (file_name, text) = *export;
                self.choose_export_schedule_report(file_name, text);
                Ok(())
            }
            UiCommand::ExportDrillHoleCsv(id) => {
                self.choose_export_drill_hole_csv(id);
                Ok(())
            }
            UiCommand::ExportCorrectionsWorksheet(id) => {
                self.choose_export_corrections_worksheet(id);
                Ok(())
            }
            UiCommand::HideSelection => {
                self.hide_selected_elements();
                Ok(())
            }
            UiCommand::UnhideAll => {
                self.unhide_all_objects();
                Ok(())
            }
            UiCommand::ShowAllHidden => {
                self.show_all_hidden_objects();
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::RequestExit => self.request_exit(),
            UiCommand::SaveAndExit => self.save_and_exit(),
            UiCommand::ExitWithoutSaving => {
                self.exit_without_saving();
                Ok(())
            }
            UiCommand::CancelExit => {
                self.cancel_exit_request();
                Ok(())
            }
            UiCommand::CreateLayer { name } => self.create_layer(name),
            UiCommand::CreateFolder(section) => self.create_folder(section),
            UiCommand::DeleteFolder { section, folder } => self.delete_folder(section, folder),
            UiCommand::DeleteFolderAndContents { section, folder } => self.delete_folder_and_contents(section, folder),
            UiCommand::MoveToFolder { member, section, folder } => {
                self.move_to_folder(member, section, folder);
                Ok(())
            }
            UiCommand::AddDelayProduct { delay_ms, name, color } => {
                self.add_delay_product(delay_ms, name, color);
                Ok(())
            }
            UiCommand::DeleteDelayProduct(id) => {
                self.delete_delay_product(id);
                Ok(())
            }
            UiCommand::AddReserveField { name, aggregation } => {
                self.add_reserve_field(name, aggregation);
                Ok(())
            }
            UiCommand::AddReserveFieldFromColumn { column, categorical } => {
                self.add_reserve_field_from_column(column, categorical);
                Ok(())
            }
            UiCommand::SetReserveFieldAggregation { field, aggregation } => {
                self.set_reserve_field_aggregation(field, aggregation);
                Ok(())
            }
            UiCommand::RequestDeleteReserveField(id) => {
                self.request_delete_reserve_field(id);
                Ok(())
            }
            UiCommand::DeleteReserveField(id) => {
                self.delete_reserve_field(id);
                Ok(())
            }
            UiCommand::SetReserveMapping { block_model, field, source } => {
                self.set_reserve_mapping(block_model, field, source);
                Ok(())
            }
            UiCommand::SetReserveModelIncluded { block_model, included } => {
                self.set_reserve_model_included(block_model, included);
                Ok(())
            }
            UiCommand::AddSolid {
                name,
                kind,
                surface,
                topography,
                block_model,
            } => {
                self.add_solid(name, kind, surface, topography, block_model);
                Ok(())
            }
            UiCommand::Haulage { project, edit } => self.edit_haulage(project, edit),
            UiCommand::OpenHaulImport => {
                self.editor.show_import = true;
                self.editor.data_menu = crate::ui::state::DataMenu::Dxf;
                self.editor.import_as_haul_roads = true;
                Ok(())
            }
            UiCommand::EditHaulProperties => {
                self.editor.canvas_context_menu_open = false;
                self.editor.active_workspace = crate::ui::state::Workspace::Planning;
                self.editor.open_haulage_step(crate::ui::state::HaulageStep::Network);
                self.refresh_haulage_view();
                Ok(())
            }
            UiCommand::RefreshHaulOverlay => {
                self.invalidate_overlay();
                Ok(())
            }
            UiCommand::StartHaulRoad => {
                self.start_haul_road();
                Ok(())
            }
            UiCommand::FinishHaulRoad => {
                self.finish_haul_road();
                Ok(())
            }
            UiCommand::LinkHaulBlocks(at) => {
                self.link_haul_blocks(at);
                Ok(())
            }
            UiCommand::ConvertHaulSelection => {
                if let Some(project) = self.workspace.active_project() {
                    let runtime = project.runtime_id;
                    self.edit_haulage(runtime, crate::ui::state::HaulEdit::ConvertSelection)?;
                }
                Ok(())
            }
            UiCommand::FrameHaul(min, max) => {
                self.frame_haul(min, max);
                Ok(())
            }
            UiCommand::NewHaulDestination { node, kind } => self.new_haul_destination(node, kind),
            UiCommand::ExportHaulRoads => {
                self.choose_export_haul_roads();
                Ok(())
            }
            UiCommand::Schedule { project, edit } => {
                self.apply_schedule_edit(project, edit);
                Ok(())
            }
            UiCommand::SelectDigBlock(block) => {
                // From the Dig Strips list, taken as a click in the view is.
                self.select_dig_blocks(vec![block]);
                self.invalidate_overlay();
                Ok(())
            }
            UiCommand::SelectBlast(blast) => {
                self.editor.selected_blast = blast;
                self.invalidate_overlay();
                Ok(())
            }
            UiCommand::ResetBlastName(blast) => {
                self.reset_blast_name(blast);
                Ok(())
            }
            UiCommand::DeleteSolid(id) => {
                self.delete_solid(id);
                Ok(())
            }
            UiCommand::SaveSolidPreviewToProject => self.save_solid_preview_to_project(),
            UiCommand::ResetSolidPreviewView => {
                self.editor.solid_preview_view = crate::ui::state::SolidPreviewView::default();
                Ok(())
            }
            UiCommand::RecomputeReserveStats(block_model) => {
                self.recompute_reserve_totals(block_model);
                self.request_reserve_stats(block_model);
                Ok(())
            }
            UiCommand::RunPlanningStage(stage) => {
                self.planning_advance_after = self.run_planning_stage(stage).then_some(stage);
                Ok(())
            }
            UiCommand::RunAllPlanningStages => {
                self.run_all_planning_stages();
                Ok(())
            }
            UiCommand::CancelPlanningRun => {
                self.cancel_planning_run();
                Ok(())
            }
            UiCommand::RunScheduleStage(step) => {
                // Set before the run: a step that finishes at once settles in
                // the run's own mirror pass.
                self.schedule_advance_after = Some(step);
                if !self.run_schedule_step(step) {
                    self.schedule_advance_after = None;
                }
                Ok(())
            }
            UiCommand::RunAllScheduleStages => {
                self.run_all_schedule_steps();
                Ok(())
            }
            // Refused on the browser build inside `start_schedule_run` itself,
            // not only by the disabled button: a command can arrive from
            // anywhere.
            UiCommand::RunSchedulePeriod => {
                self.start_schedule_run(crate::app::schedule_run::ScheduleRunMode::Period);
                Ok(())
            }
            UiCommand::RunAllSchedulePeriods => {
                self.start_schedule_run(crate::app::schedule_run::ScheduleRunMode::All);
                Ok(())
            }
            UiCommand::ImproveSchedule => {
                self.start_schedule_run(crate::app::schedule_run::ScheduleRunMode::Improve);
                Ok(())
            }
            UiCommand::CancelScheduleCalculation => {
                self.cancel_schedule_run_calculation();
                Ok(())
            }
            UiCommand::FinishImprove => {
                self.finish_improve();
                Ok(())
            }
            UiCommand::CloseImproveProgress => {
                self.close_improve_progress();
                Ok(())
            }
            UiCommand::CancelScheduleRun => {
                self.cancel_schedule_run();
                Ok(())
            }
            UiCommand::RunHaulageStage(step) => {
                self.run_haulage_step(step);
                Ok(())
            }
            UiCommand::RunAllHaulageStages => {
                self.run_all_haulage_steps();
                Ok(())
            }
            UiCommand::ExportVideo(request) => {
                self.choose_video_export(request);
                Ok(())
            }
            UiCommand::CancelVideoExport => {
                self.cancel_video_export();
                Ok(())
            }
            UiCommand::SetAutoRun(auto_run) => {
                if let Some(session) = self.workspace.active_project().map(|project| project.runtime_id) {
                    self.apply_schedule_edit(session, crate::ui::state::ScheduleEdit::SetAutoRun(auto_run));
                }
                Ok(())
            }
            UiCommand::CancelHaulageRun => {
                self.cancel_haulage_run();
                Ok(())
            }
            UiCommand::UpdateSolid { solid, edit } => {
                self.edit_solid(solid, edit);
                Ok(())
            }
            UiCommand::SetSolidsTopography { solids, topography } => {
                for solid in solids {
                    self.edit_solid(solid, crate::model::SolidEdit::Topography(topography));
                }
                Ok(())
            }
            UiCommand::SetInitiation { target, delay_ms } => {
                self.set_initiation(target, delay_ms);
                Ok(())
            }
            UiCommand::SaveChargeProduct { original, product } => {
                self.save_charge_product(original, product);
                Ok(())
            }
            UiCommand::SaveChargeRule { original, rule, reload } => {
                self.save_charge_rule(original, rule, reload);
                Ok(())
            }
            UiCommand::DeleteBlastLibraryItem(item) => {
                self.delete_blast_library_item(item);
                Ok(())
            }
            UiCommand::ChargeHoles { dataset, holes, rule } => {
                self.charge_holes_with_rule(dataset, holes, rule);
                Ok(())
            }
            UiCommand::RequestDeleteLayer(layer_id) => {
                self.activate_project_for_layer(layer_id);
                let layer_name = self
                    .workspace
                    .active_project()
                    .and_then(|project| project.project.document.layer(layer_id))
                    .map(|layer| layer.name.clone());
                self.editor.pending_delete_layer = layer_name.map(|name| (layer_id, name));
                Ok(())
            }
            UiCommand::DeleteLayer(layer_id) => {
                self.activate_project_for_layer(layer_id);
                self.delete_layer(layer_id)
            }
            UiCommand::RequestDeleteRows(rows) => {
                self.editor.pending_delete_rows = (!rows.is_empty()).then_some(rows);
                Ok(())
            }
            UiCommand::RequestDeleteItem(target) => {
                let name = self.rename_target_name(target);
                self.editor.pending_delete_item = name.map(|name| (target, name));
                Ok(())
            }
            UiCommand::DuplicateLayer(layer_id) => {
                self.activate_project_for_layer(layer_id);
                self.duplicate_layer(layer_id);
                Ok(())
            }
            UiCommand::BeginRenameItem(target) => {
                self.begin_rename_item(target);
                Ok(())
            }
            UiCommand::RenameItem { target, new_name } => {
                match target {
                    crate::ui::state::RenameTarget::Layer(layer_id) => {
                        self.activate_project_for_layer(layer_id);
                        self.rename_layer(layer_id, new_name);
                    }
                    crate::ui::state::RenameTarget::ReserveField(id) => self.rename_reserve_field(id, new_name),
                    crate::ui::state::RenameTarget::Solid(id) => self.rename_solid(id, new_name),
                    crate::ui::state::RenameTarget::BlastShape(blast) => self.rename_blast(blast, new_name),
                    crate::ui::state::RenameTarget::Folder(section, id) => self.rename_folder(section, id, new_name),
                    _ => self.rename_project_item(target, new_name),
                }
                self.editor.renaming_item = None;
                Ok(())
            }
            UiCommand::LoadLayer(layer) => {
                self.load_layer(layer);
                Ok(())
            }
            UiCommand::UnloadLayer(layer) => {
                self.unload_layer(layer);
                Ok(())
            }
            UiCommand::SetLayerVisible(layer, visible) => {
                self.set_layer_visible(layer, visible);
                Ok(())
            }
            UiCommand::SetItemVisible(item, visible) => {
                self.set_item_visible(item, visible);
                Ok(())
            }
            UiCommand::ToggleLayerLocked(layer) => {
                self.toggle_layer_locked(layer);
                Ok(())
            }
            UiCommand::SetSectionVisible(section, visible) => {
                self.set_section_visible(section, visible);
                Ok(())
            }
            UiCommand::SetSectionLocked(section, locked) => {
                self.set_section_locked(section, locked);
                Ok(())
            }
            UiCommand::ToggleEntityLocked(handle) if self.editor.page_locks_items() => {
                let locked = !self.editor.shows_locked(handle);
                self.editor.set_page_locked(handle, locked);
                self.invalidate_geometry();
                Ok(())
            }
            UiCommand::ToggleEntityLocked(handle) => {
                let locked = !self.editor.frozen_handles.contains(&handle);
                self.editor.set_entity_locked(handle, locked);
                self.invalidate_geometry();
                Ok(())
            }
            UiCommand::SelectAllObjectsInLayer(layer) => {
                self.activate_project_for_layer(layer);
                self.select_all_objects_in_layer(layer);
                Ok(())
            }
            UiCommand::SaveProject => self.save_dirty_project().map(|_| ()),
            UiCommand::SaveAndReplaceProject => self.save_and_continue_project_replacement(),
            UiCommand::DiscardAndReplaceProject => self.discard_and_continue_project_replacement(),
            UiCommand::CancelProjectReplacement => {
                self.cancel_project_replacement();
                Ok(())
            }
            UiCommand::ConfirmLossyProjectSave => self.confirm_lossy_project_save(),
            UiCommand::CancelLossyProjectSave => {
                self.cancel_lossy_project_save();
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::SaveProjectAs(runtime_id) => {
                self.spawn_save_project_as_dialog(runtime_id);
                Ok(())
            }
            UiCommand::SaveAndCloseProject(runtime_id) => self.save_and_close_project(runtime_id),
            UiCommand::CloseProjectForce(runtime_id) => {
                #[cfg(target_arch = "wasm32")]
                let result = {
                    self.close_project(runtime_id);
                    Ok(())
                };
                #[cfg(not(target_arch = "wasm32"))]
                let result = {
                    self.close_project(runtime_id);
                    Ok(())
                };
                result
            }
            UiCommand::CancelCloseProject => {
                self.cancel_close_project();
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::DiscardProjectChanges(runtime_id) => self.discard_project_changes(runtime_id),
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::RequestDiscardLayerChanges(layer_id) => {
                self.request_discard_layer_changes(layer_id);
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::DiscardLayerChanges(layer_id) => self.discard_layer_changes(layer_id),
            UiCommand::LoadTriangulation(id) => {
                self.set_item_loaded(crate::model::ItemRef::Triangulation(id), true);
                Ok(())
            }
            UiCommand::LoadBlockModel(id) => {
                self.set_item_loaded(crate::model::ItemRef::BlockModel(id), true);
                Ok(())
            }
            UiCommand::CloseBlockModel(id) => {
                self.close_block_model(id);
                Ok(())
            }
            UiCommand::RemoveBlockModel(id) => {
                self.remove_block_model(id);
                Ok(())
            }
            UiCommand::SetBlockModelColorVariable { id, variable } => {
                self.set_block_model_color_variable(id, variable);
                Ok(())
            }
            UiCommand::SetBlockModelColorTransfer { id, transfer } => {
                self.set_block_model_color_transfer(id, transfer);
                Ok(())
            }
            UiCommand::ResetBlockModelColorTransfer { id } => {
                self.reset_block_model_color_transfer(id);
                Ok(())
            }
            UiCommand::SetBlockModelSlice { id, slice } => {
                self.set_block_model_slice(id, slice);
                Ok(())
            }
            UiCommand::ImportDrillHole(source) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.import_drill_hole_source(source)
                }
                #[cfg(target_arch = "wasm32")]
                {
                    self.import_web_drill_hole_source(source)
                }
            }
            UiCommand::LoadDrillHole(id) => {
                self.set_item_loaded(crate::model::ItemRef::DrillHole(id), true);
                Ok(())
            }
            UiCommand::CloseDrillHole(id) => {
                self.close_drill_hole(id);
                Ok(())
            }
            UiCommand::RemoveDrillHole(id) => {
                self.remove_drill_hole(id);
                Ok(())
            }
            UiCommand::OpenDrillHoleColorDialog(id) => {
                self.editor.drill_hole_color_dialog = Some(id);
                Ok(())
            }
            UiCommand::LinkGeophysics(id) => {
                self.choose_geophysics_file(id);
                Ok(())
            }
            UiCommand::ReadHoleGeophysics { dataset, dhid } => {
                self.read_hole_geophysics(dataset, dhid);
                Ok(())
            }
            UiCommand::OpenReferencePoints => {
                self.open_reference_points();
                Ok(())
            }
            UiCommand::OpenReferenceSurface => {
                self.open_reference_surface();
                Ok(())
            }
            UiCommand::BuildReferenceSurface {
                points,
                controls,
                extent,
                spacing,
                name,
            } => self.build_reference_surface(points, controls, extent, spacing, name),
            UiCommand::OpenThicknessPoints => {
                self.open_thickness_points();
                Ok(())
            }
            UiCommand::ChooseThicknessPairs => {
                self.choose_thickness_pairs();
                Ok(())
            }
            UiCommand::MakeThicknessPoints {
                surface,
                holes,
                field,
                target,
                side,
                pairs,
                then_surface,
            } => {
                let result = self.make_thickness_points(
                    surface,
                    holes,
                    crate::app::commands::thickness_points::ReferenceSeam { field, target, side },
                    pairs,
                    then_surface,
                );
                if result.is_ok() {
                    self.editor.thickness_points_dialog = None;
                }
                result
            }
            UiCommand::OpenSeamSurface => {
                self.open_seam_surface();
                Ok(())
            }
            UiCommand::ShowThicknessTable { runtime_id, layer } => {
                self.editor.thickness_table = self.session.thickness_tables.get(&(runtime_id, layer)).cloned();
                Ok(())
            }
            UiCommand::ShowSeamTable(surface) => {
                self.editor.seam_table = self.session.seam_tables.get(&surface).cloned();
                Ok(())
            }
            UiCommand::ShowHoleMisfitTable { runtime_id, layer } => {
                self.editor.hole_misfit_table = self.session.misfit_tables.get(&(runtime_id, layer)).cloned();
                Ok(())
            }
            UiCommand::MakeSeamSurface { surface } => {
                let result = self.make_seam_surface(surface);
                if result.is_ok() {
                    self.editor.seam_surface_dialog = None;
                } else {
                    // Kept open on the reason, so Make greys and says why.
                    self.set_seam_surface(surface);
                }
                result
            }
            UiCommand::BuildCollarPoints { holes } => {
                if self.build_collar_points(holes) {
                    self.editor.reference_points_dialog = None;
                }
                Ok(())
            }
            UiCommand::OpenModellingSettings => {
                self.editor.modelling_settings_open = true;
                Ok(())
            }
            UiCommand::SetModellingSettings(settings) => {
                if let Some(problem) = settings.problem() {
                    anyhow::bail!("{problem}");
                }
                let changed = self.workspace.active_project_mut().is_some_and(|project| {
                    let metadata = &mut project.project.metadata;
                    let changed = metadata.modelling != settings;
                    metadata.modelling = settings;
                    changed
                });
                if changed {
                    self.touch_active_project_content();
                    userspace_log!("{}", tr!("cmd-commands-modelling-settings-set-settings", settings = settings.summary()));
                }
                Ok(())
            }
            UiCommand::BuildReferencePoints { holes, field, target, side } => {
                // What it placed is said in the activity log.
                if self.build_reference_points(holes, field, target, side).is_some() {
                    self.editor.reference_points_dialog = None;
                }
                Ok(())
            }
            UiCommand::InspectDrillHole(hole) => self.inspect_drill_hole(hole),
            UiCommand::SetDrillHoleColorField { id, field } => {
                self.set_drill_hole_color_field(id, field);
                Ok(())
            }
            UiCommand::SetDrillHoleColorPreset { id, preset } => {
                self.set_drill_hole_color_preset(id, preset);
                Ok(())
            }
            UiCommand::SetDrillHoleWidth {
                id,
                radius_scale,
                min_pixel_diameter,
            } => {
                self.set_drill_hole_width(id, radius_scale, min_pixel_diameter);
                Ok(())
            }
            UiCommand::SetDrillHoleStyle { id, style } => {
                self.set_drill_hole_style(id, style);
                Ok(())
            }
            UiCommand::SetDrillHoleDiscs {
                id,
                disc_diameter,
                string_pixel_width,
            } => {
                self.set_drill_hole_discs(id, disc_diameter, string_pixel_width);
                Ok(())
            }
            UiCommand::SetDrillHoleColorStops { id, stops } => {
                self.set_drill_hole_color_stops(id, stops);
                Ok(())
            }
            UiCommand::SetDrillHoleCategoryColors { id, categories } => {
                self.set_drill_hole_category_colors(id, categories);
                Ok(())
            }
            UiCommand::RenameSeam {
                dataset,
                field,
                from,
                to,
                scope,
                reason,
            } => {
                self.rename_seam(dataset, field, from, to, scope, reason);
                Ok(())
            }
            UiCommand::MoveBoundary { dataset, edit, reason } => {
                self.move_boundary(dataset, edit, reason);
                Ok(())
            }
            UiCommand::InsertInterval { dataset, edit, reason } => {
                self.insert_interval(dataset, edit, reason);
                Ok(())
            }
            UiCommand::DeleteInterval { dataset, edit, reason } => {
                self.delete_interval(dataset, &edit, reason);
                Ok(())
            }
            UiCommand::SetStratColumn { id, field, codes } => {
                self.set_strat_column(id, field, codes);
                Ok(())
            }
            UiCommand::CheckStratColumn { id, field } => {
                self.check_strat_column(id, field);
                Ok(())
            }
            UiCommand::ShiftStratColumn {
                dataset,
                hole,
                field,
                direction,
                from,
                reason,
            } => {
                self.shift_strat_column(dataset, hole, field, direction, from, reason);
                Ok(())
            }
            UiCommand::SetDrillHoleWorkingSections { id, sections } => {
                self.set_drill_hole_working_sections(id, sections);
                Ok(())
            }
            UiCommand::SetDrillHoleColorByWorkingSection { id, field } => {
                self.set_drill_hole_color_by_working_section(id, field);
                Ok(())
            }
            UiCommand::OpenOptimizationScenarios => {
                self.open_optimization_scenarios();
                Ok(())
            }
            UiCommand::AddOptimizationScenario => {
                self.add_optimization_scenario();
                Ok(())
            }
            UiCommand::EditOptimizationScenario(id) => {
                self.edit_optimization_scenario(id);
                Ok(())
            }
            UiCommand::SaveOptimizationScenario { scenario, then_close } => self.save_optimization_scenario(*scenario, then_close),
            UiCommand::OpenOptimizationConstants => {
                self.open_optimization_constants();
                Ok(())
            }
            UiCommand::SaveOptimizationConstants { rows, then_close } => self.save_optimization_constants(rows, then_close),
            UiCommand::ExportOptimizationScenarios => {
                self.export_optimization_scenarios();
                Ok(())
            }
            UiCommand::ImportOptimizationScenarios => {
                self.import_optimization_scenarios();
                Ok(())
            }
            UiCommand::ExportOptimizationReport => {
                self.export_optimization_report();
                Ok(())
            }
            UiCommand::SaveOptimizationReportColumns => self.save_optimization_report_columns(),
            UiCommand::CopyScenarioWithShells { id, factors } => self.copy_scenario_with_shells(id, &factors),
            UiCommand::ConfirmOptimizationLoad(load) => {
                self.confirm_optimization_load(load);
                Ok(())
            }
            UiCommand::OpenOptimizationReport => {
                self.open_optimization_report();
                Ok(())
            }
            UiCommand::ChooseOptimizationReportsFolder => {
                self.choose_optimization_reports_folder();
                Ok(())
            }
            UiCommand::BeginShellStartPick => {
                self.begin_shell_start_pick();
                Ok(())
            }
            UiCommand::DuplicateOptimizationScenario(id) => self.duplicate_optimization_scenario(id),
            UiCommand::RenameOptimizationScenario { id, name } => self.rename_optimization_scenario(id, name),
            UiCommand::DeleteOptimizationScenario(id) => self.delete_optimization_scenario(id),
            UiCommand::RunOptimizationScenario(id) => {
                self.run_optimization_scenario(id);
                Ok(())
            }
            UiCommand::CancelOptimizationScenario(id) => {
                self.cancel_optimization_scenario(id);
                Ok(())
            }
            UiCommand::AddNpvSchedule(parent) => {
                self.add_npv_schedule(parent);
                Ok(())
            }
            UiCommand::EditNpvSchedule { parent, id } => {
                self.edit_npv_schedule(parent, id);
                Ok(())
            }
            UiCommand::SaveNpvSchedule { parent, schedule, then_close } => self.save_npv_schedule(parent, *schedule, then_close),
            UiCommand::DeleteNpvSchedule { parent, id } => self.delete_npv_schedule(parent, id),
            UiCommand::DuplicateNpvSchedule { parent, id } => self.duplicate_npv_schedule(parent, id),
            UiCommand::RenameNpvSchedule { parent, id, name } => self.rename_npv_schedule(parent, id, name),
            UiCommand::MoveNpvSchedule { id, from, to } => self.move_npv_schedule(id, from, to, false),
            UiCommand::CopyNpvScheduleTo { id, from, to } => self.move_npv_schedule(id, from, to, true),
            UiCommand::RunNpvSchedule { parent, id } => {
                // A run of its own writes its period field, even if Run all
                // queued it before.
                self.editor.optimization.no_period_field.remove(&id);
                self.run_npv_schedule(parent, id);
                Ok(())
            }
            UiCommand::RunAllNpvSchedules(parent) => {
                self.run_all_npv_schedules(parent);
                Ok(())
            }
            UiCommand::PlayNpvScheduleAnimation { parent, id } => {
                self.play_npv_schedule_animation(parent, id);
                Ok(())
            }
            UiCommand::OpenNpvScheduleResults { parent, id } => {
                self.open_npv_schedule_results(parent, id);
                Ok(())
            }
            UiCommand::ExportNpvScheduleReport => {
                self.export_npv_schedule_report();
                Ok(())
            }
            UiCommand::OpenNpvScheduleReport => {
                self.open_npv_schedule_report();
                Ok(())
            }
            UiCommand::SaveNpvScheduleColumns => {
                self.ensure_optimization_scenarios_loaded();
                self.write_optimization_scenarios()
            }
            UiCommand::NpvScheduleFromPushbacks { parent, id, factors } => self.npv_schedule_from_pushbacks(parent, id, factors),
            UiCommand::ApplyFieldAnimation => {
                self.apply_field_animation();
                Ok(())
            }
            UiCommand::CloseFieldAnimation => {
                self.close_field_animation();
                Ok(())
            }
            UiCommand::OpenCreateBlockModel => {
                self.open_create_block_model();
                Ok(())
            }
            UiCommand::ExecuteCreateBlockModel {
                drill_hole_id,
                holes,
                variables,
                name,
                lower,
                upper,
                cell,
                range,
                sill,
                nugget,
                min_samples,
                max_samples,
            } => {
                let result = self.create_block_model_ordinary_kriging(drill_hole_id, holes, variables, name, lower, upper, cell, range, sill, nugget, min_samples, max_samples);
                if result.is_ok() {
                    self.editor.block_model_create_open = false;
                }
                result
            }
            UiCommand::OpenCreateOreTriangulation => {
                self.open_ore_triangulation();
                Ok(())
            }
            UiCommand::ExecuteCreateOreTriangulation {
                block_model_id,
                variable,
                mode,
                min,
                max,
                name,
            } => {
                let result = self.create_ore_triangulation(block_model_id, variable, mode, min, max, name);
                if result.is_ok() {
                    self.editor.ore_triangulation_open = false;
                }
                result
            }
            UiCommand::FinishPolyClose => {
                self.finish_poly_closed();
                Ok(())
            }
            UiCommand::CommitStrokeOpen => {
                self.commit_stroke_open();
                Ok(())
            }
            UiCommand::RemoveLastStrokeVertex => {
                self.remove_last_stroke_vertex();
                Ok(())
            }
            UiCommand::ArmCopyAlongString => {
                self.arm_copy_along_string();
                Ok(())
            }
            UiCommand::ArmCarryOnString => {
                self.arm_carry_on_string();
                Ok(())
            }
            UiCommand::ArmRedrawRun => {
                self.arm_redraw_run();
                Ok(())
            }
            UiCommand::ArmDragVertex => {
                self.arm_drag_vertex();
                Ok(())
            }
            UiCommand::OpenNudgePanel => {
                self.open_nudge_panel();
                Ok(())
            }
            UiCommand::SetFillSegmentSpacing(spacing) => {
                self.set_fill_segment_spacing(spacing);
                Ok(())
            }
            UiCommand::NudgeHeldVertex(rise) => {
                self.nudge_held_vertex(rise);
                Ok(())
            }
            UiCommand::OpenNextVertexPanel => {
                self.open_next_vertex_panel();
                Ok(())
            }
            UiCommand::AddTypedStrokeVertex(world) => {
                self.add_typed_stroke_vertex(world);
                Ok(())
            }
            UiCommand::AddStrokeVertexAlongBearing { bearing, distance, dip } => {
                self.add_stroke_vertex_along_bearing(bearing, distance, dip);
                Ok(())
            }
            UiCommand::CommitCircleTypedRadius => {
                self.commit_circle_typed_radius();
                Ok(())
            }
            UiCommand::CancelOffset => {
                self.cancel_offset();
                Ok(())
            }
            UiCommand::CancelRelimit => {
                self.cancel_relimit();
                Ok(())
            }
            UiCommand::ToggleRotationCentre => {
                self.toggle_rotation_centre();
                Ok(())
            }
            UiCommand::ResetView => {
                // Sliced, the section is the view: squaring up to it and
                // fitting is the reset, rather than dropping the mode.
                if self.editor.slice_mode_enabled {
                    self.reset_slice_view();
                } else {
                    self.reset_view();
                }
                Ok(())
            }
            UiCommand::SetGridShown(shown) => self.set_grid_shown(shown),
            UiCommand::ToggleSectionSurfaceLines => {
                self.toggle_section_surface_lines();
                Ok(())
            }
            UiCommand::SaveSectionSurfaceLines => {
                self.save_section_surface_lines();
                Ok(())
            }
            UiCommand::SetTopologyWireframes(enabled) => self.set_topology_wireframes(enabled),
            UiCommand::SetTopologyContours(enabled) => self.set_topology_contours(enabled),
            UiCommand::SetShowPoints(enabled) => self.set_show_points(enabled),
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::SetCinematicEnabled(enabled) => self.set_cinematic_enabled(enabled),
            UiCommand::SetStandardView(view) => {
                // The slice camera is derived from the slice state each frame,
                // so a standard-view transition would silently queue and fire
                // on exit; sliced, the section turns to face the view instead.
                let sliced = self.editor.slice_mode_enabled;
                if let Some(graphics) = self.graphics.as_mut() {
                    if sliced {
                        graphics.set_slice_standard_view(view);
                    } else {
                        graphics.set_standard_view(view);
                    }
                    self.redraw_requested = true;
                }
                if sliced {
                    // No mouse event behind this camera swap; ending any orbit lets the cursor land back on the section.
                    self.end_right_orbit();
                }
                Ok(())
            }
            UiCommand::OpenSurveyDefinitions => {
                self.editor.survey.transform_open = false;
                self.editor.survey.definitions_open = true;
                let name = self.editor.survey.editing_name.clone();
                self.editor.survey.edit_definition(name);
                Ok(())
            }
            UiCommand::OpenSurveyTransform => {
                self.editor.survey.open_transform();
                Ok(())
            }
            UiCommand::SetPlanningView(view) => {
                use crate::ui::state::PlanningView;
                if self.editor.planning_view == PlanningView::Calendar && view != PlanningView::Calendar {
                    self.editor.schedule_calendar.draft = None;
                    self.editor.schedule_calendar.error = None;
                }
                self.editor.planning_view = view;
                self.refresh_haulage_view();
                self.redraw_requested = true;
                Ok(())
            }
            UiCommand::FocusScheduleAnimationSolid(solid) => {
                self.focus_schedule_animation_solid(solid);
                Ok(())
            }
            UiCommand::SaveSurveyDefinition { target, definition } => {
                let result = self.save_survey_definition(target, definition);
                if let Err(error) = &result {
                    self.editor.survey.definition_message = Some(error.to_string());
                }
                result
            }
            UiCommand::DeleteSurveyDefinition(name) => {
                let result = self.delete_survey_definition(&name);
                if let Err(error) = &result {
                    self.editor.survey.definition_message = Some(error.to_string());
                }
                result
            }
            UiCommand::SelectExplorerRow(row) => {
                self.select_from_explorer_row(row);
                Ok(())
            }
            UiCommand::SetSurveyLocalSystem(system) => {
                let result = self.set_survey_local_system(system);
                if let Err(error) = &result {
                    self.editor.survey.definition_message = Some(error.to_string());
                }
                result
            }
            UiCommand::TransformSurvey { entities, from, to } => self.transform_survey(&entities, &from, &to),
            UiCommand::OpenPreferences => {
                self.editor.show_preferences = true;
                Ok(())
            }
            UiCommand::ApplyPreferences(preferences) => self.apply_preferences(preferences),
            UiCommand::SetLanguage(choice) => self.set_language(choice),
            UiCommand::SetWellLogStyle(style) => self.set_well_log_style(style),
            UiCommand::ToggleViewOption(option) => self.toggle_view_option(option),
            UiCommand::SetPanelPoppedOut(kind, popped_out) => self.set_panel_popped_out(kind, popped_out),
            UiCommand::SetMcpEnabled(enabled) => self.set_mcp_enabled(enabled),
            UiCommand::SetMcpPort(port) => self.set_mcp_port(port),
            UiCommand::ReadOnlySaveAs => {
                self.read_only_save_as();
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::TakeOverAndSave => self.take_over_and_save(),
            UiCommand::CancelReadOnlySave => {
                self.cancel_read_only_save();
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::ChooseDataReference => {
                self.choose_data_reference();
                Ok(())
            }
            UiCommand::RemoveDataReference(id) => self.remove_data_reference(id),
            UiCommand::ReloadDataReference(id) => {
                self.reload_data_reference(id);
                Ok(())
            }
            UiCommand::BringIntoProject(target) => self.bring_into_project(target, None),
            UiCommand::BringIntoProjectAt { target, section, folder } => self.bring_into_project(target, Some((section, folder))),
            UiCommand::RemoveTriangulation(id) => {
                self.remove_triangulation(id);
                Ok(())
            }
            UiCommand::CloseTriangulation(id) => {
                self.close_triangulation(id);
                Ok(())
            }
            UiCommand::CommitTextEdit(object_id, content, height, rotation_degrees, color) => {
                self.commit_text_edit(object_id, content, height, rotation_degrees, color);
                Ok(())
            }
            UiCommand::CancelTextEdit => {
                self.cancel_text_edit();
                Ok(())
            }
            UiCommand::BatchSetObjectColor(ids, new_color) => {
                self.batch_set_object_color(ids, new_color);
                Ok(())
            }
            UiCommand::BatchSetPolylineClosed(ids, closed) => {
                self.batch_set_polyline_closed(ids, closed);
                Ok(())
            }
            UiCommand::BatchSetObjectFill(ids, new_fill) => {
                self.batch_set_object_fill(ids, new_fill);
                Ok(())
            }
            UiCommand::BatchSetPolylineLineWeight(ids, weight) => {
                self.batch_set_polyline_line_weight(ids, weight);
                Ok(())
            }
            UiCommand::BatchSetAxisValue(ids, axis, value) => {
                self.batch_set_axis_value(ids, axis, value);
                Ok(())
            }
            UiCommand::MoveObjectsToLayer { object_ids, target_layer, copy } => {
                self.move_objects_to_layer(object_ids, target_layer, copy);
                Ok(())
            }
            UiCommand::SetTriangulationColor(tri_id, new_color) => {
                self.set_triangulation_color(tri_id, new_color);
                Ok(())
            }
            UiCommand::CloseCanvasContextMenu => {
                self.editor.canvas_context_menu_open = false;
                self.editor.canvas_context_menu_ring = None;
                Ok(())
            }
            UiCommand::NoteRecentFunction(row) => self.note_recent_function(row),
            UiCommand::BeginSelectionPick(tool) => {
                self.begin_selection_pick(tool);
                Ok(())
            }
            UiCommand::FinishSelectionPick => {
                self.finish_selection_pick();
                Ok(())
            }
            UiCommand::CancelSelectionPick => {
                self.cancel_selection_pick();
                Ok(())
            }
            UiCommand::ClearSelectionPick => {
                self.clear_selection_pick();
                Ok(())
            }
            UiCommand::SetToolSubject(subject) => {
                self.set_tool_subject(subject);
                Ok(())
            }
            UiCommand::OpenWaterSimulation => {
                self.open_water_surface();
                Ok(())
            }
            UiCommand::RunWaterSimulation { surface, settings } => self.run_water_simulation(surface, settings),
            UiCommand::OpenSimplifyTriangulation => {
                self.open_simplify_surface();
                Ok(())
            }
            UiCommand::SimplifyTriangulation {
                surface,
                keep,
                max_deviation,
                name,
                unload_source,
            } => {
                let result = self.simplify_triangulation(surface, keep, max_deviation, name, unload_source);
                if result.is_ok() {
                    self.editor.simplify_dialog.open = false;
                }
                result
            }
            UiCommand::CloseWaterRun(id) => {
                self.close_water_run(id);
                Ok(())
            }
            UiCommand::ZoomToExtents => {
                // Sliced, the fit happens within the section, which therefore stays up.
                self.zoom_to_extents();
                Ok(())
            }
            UiCommand::BeginOffsetPick {
                object_ids,
                horiz_dist,
                z_delta,
                project_to_rl,
                collide_with_triangulation,
            } => {
                self.begin_offset_pick(object_ids, horiz_dist, z_delta, project_to_rl, collide_with_triangulation);
                Ok(())
            }
            UiCommand::RelimitLineResize { source_id, mode, value } => {
                self.relimit_resize(source_id, mode, value);
                Ok(())
            }
            UiCommand::OpenOffsetDialog => {
                self.open_offset_dialog();
                Ok(())
            }
            UiCommand::OpenRelimitDialog => {
                self.open_relimit_dialog();
                Ok(())
            }
            UiCommand::OpenMoveToAxisDialog(axis) => {
                self.open_move_to_axis(axis);
                Ok(())
            }
            UiCommand::InsertPointsAtIntersections => {
                self.insert_points_at_selected_intersections();
                Ok(())
            }
            UiCommand::ReverseSelectedStrings => {
                self.reverse_selected_strings();
                Ok(())
            }
            UiCommand::ArmDrapeAlongTriangles => {
                self.arm_drape_along_triangles();
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            UiCommand::InsertPointsAtCrossings { object_ids } => {
                self.insert_points_at_crossings(object_ids);
                Ok(())
            }
            UiCommand::OpenInsertPointAtElevationDialog => {
                self.open_insert_point_at_elevation_dialog();
                Ok(())
            }
            UiCommand::OpenPitDesign => {
                self.open_pit_design();
                Ok(())
            }
            UiCommand::FinishPitDesign => {
                self.finish_pit_editing();
                Ok(())
            }
            UiCommand::ExplodePitDesign(id) => self.explode_pit_design(id).map(|_| ()),
            UiCommand::BeginPitRegionPick => {
                self.begin_pit_region_pick();
                Ok(())
            }
            UiCommand::PitDesignHover(hover) => {
                self.set_pit_design_hover(hover);
                Ok(())
            }
            UiCommand::FramePitFlag(index) => {
                self.frame_pit_flag(index);
                Ok(())
            }
            UiCommand::OpenObjectEditDialog(id) => {
                self.open_object_edit_dialog(id);
                Ok(())
            }
            UiCommand::ShowObjectVertex { id, row } => {
                self.show_object_vertex(id, row);
                Ok(())
            }
            UiCommand::CleanStrings => {
                self.clean_selected_strings();
                Ok(())
            }
            // The ring rows edit only strings the canvas could edit itself:
            // shown and not locked. The menu offers no other, and a ring
            // that went hidden or locked since the menu was drawn is refused
            // here.
            UiCommand::CleanString(id) => {
                if self.editor.canvas_edits_object(self.active_document(), id) {
                    self.clean_ringed_string(id);
                }
                Ok(())
            }
            UiCommand::ClearRings => {
                self.editor.clear_string_rings();
                self.redraw_requested = true;
                Ok(())
            }
            UiCommand::JoinAllAtHalfway => {
                let rings: Vec<usize> = (0..self.editor.string_rings.len())
                    .filter(|&index| self.editor.string_rings[index].joinable() && self.ring_strings_editable(index))
                    .collect();
                self.join_at_halfway(&rings);
                Ok(())
            }
            UiCommand::JoinHereAtHalfway(index) => {
                if self.editor.string_rings.get(index).is_some_and(|ring| ring.joinable()) && self.ring_strings_editable(index) {
                    self.join_at_halfway(&[index]);
                }
                Ok(())
            }
            UiCommand::DeleteRingVertex { id, vertex } => {
                self.delete_ring_vertex(id, vertex);
                Ok(())
            }
            UiCommand::ApplyObjectEdit { id, object, close } => {
                self.apply_object_edit(id, *object, close);
                Ok(())
            }
            UiCommand::InsertPointsAtElevation { object_ids, elevation } => {
                self.insert_points_at_elevation(object_ids, elevation);
                Ok(())
            }
            UiCommand::OpenThinStringsDialog => {
                self.open_thin_strings_dialog();
                Ok(())
            }
            UiCommand::SetThinTolerance(tolerance) => {
                self.set_thin_tolerance(tolerance);
                Ok(())
            }
            UiCommand::ThinStrings { object_ids, tolerance } => {
                self.thin_strings(object_ids, tolerance);
                Ok(())
            }
            UiCommand::OpenInsertPointAtSpacingDialog => {
                self.open_insert_point_at_spacing_dialog();
                Ok(())
            }
            UiCommand::InsertPointsAtSpacing { object_ids, spacing } => {
                let result = self.insert_points_at_spacing(object_ids, spacing);
                if result.is_ok() {
                    self.editor.insert_point_at_spacing_dialog = None;
                }
                result
            }
            UiCommand::OpenSmoothStringsDialog => {
                self.open_smooth_strings_dialog();
                Ok(())
            }
            UiCommand::SmoothStrings { object_ids, tolerance } => {
                let result = self.smooth_strings(object_ids, tolerance);
                if result.is_ok() {
                    self.editor.smooth_strings_dialog = None;
                }
                result
            }
            UiCommand::OpenCreateTriangulation => {
                self.open_create_triangulation();
                Ok(())
            }
            UiCommand::ExecuteCreateTriangulation { name, object_ids, surface_type } => self.run_create_triangulation(name, object_ids, surface_type, false, false),
            UiCommand::ExecuteCreateTriangulationWithWeld { name, object_ids, surface_type } => self.run_create_triangulation(name, object_ids, surface_type, true, false),
            UiCommand::ExecuteCreateTriangulationUpperSurface {
                name,
                object_ids,
                surface_type,
                coarse_weld,
            } => self.run_create_triangulation(name, object_ids, surface_type, coarse_weld, true),
            UiCommand::OpenPointCloudTin => {
                self.open_point_cloud_tin();
                Ok(())
            }
            UiCommand::ExecutePointCloudTin { cloud_id, params } => self.run_point_cloud_tin(cloud_id, params),
            UiCommand::OpenPointCloudJoin => {
                self.open_point_cloud_join();
                Ok(())
            }
            UiCommand::ExecutePointCloudJoin { cloud_ids, name, remove_sources } => self.run_point_cloud_join(cloud_ids, name, remove_sources),
            UiCommand::OpenPointCloudClassify => {
                self.open_point_cloud_classify();
                Ok(())
            }
            UiCommand::ExecutePointCloudClassify { cloud_ids, params } => self.run_point_cloud_classify(cloud_ids, params),
            UiCommand::OpenCutTriangulationByPolyline => {
                self.open_clip_surface();
                Ok(())
            }
            UiCommand::ExecuteCutTriangulationByPolyline {
                tri_id,
                polyline_id,
                mode,
                name,
                unload_source,
            } => {
                let result = self.cut_triangulation_by_polyline(tri_id, polyline_id, mode, name, unload_source);
                if result.is_ok() {
                    self.editor.tri_cut_poly_open = false;
                    self.editor.tool_highlight_id = None;
                }
                result
            }
            UiCommand::OpenCutTriangulationByZ => {
                self.open_slice_surface();
                Ok(())
            }
            UiCommand::ExecuteCutTriangulationByZ {
                tri_id,
                z_min,
                z_max,
                name,
                unload_source,
            } => {
                let result = self.cut_triangulation_by_z(tri_id, z_min, z_max, name, unload_source);
                if result.is_ok() {
                    self.editor.tri_cut_z_open = false;
                }
                result
            }
            UiCommand::OpenCutTriangulationToSurface => {
                self.open_clip_to_surface();
                Ok(())
            }
            UiCommand::ExecuteCutTriangulationToSurface { targets, upper, lower } => {
                let result = self.cut_triangulation_to_surface(targets, upper, lower);
                if result.is_ok() {
                    self.editor.tri_cut_to_open = false;
                }
                result
            }
            UiCommand::OpenCutTriangulationBySurface => {
                self.editor.tri_cut_surface_open = true;
                self.editor.tri_cut_surface_name_auto = true;
                // Match the other topology tools: the selection is the
                // surface that will be changed, and the topology is chosen.
                self.editor.tri_cut_surface_reference_id = None;
                self.editor.tri_cut_surface_target_id = self.topology_tool_surface();
                self.editor.tri_cut_surface_side = crate::ui::state::TriSurfaceCutSide::CutTop;
                self.editor.tri_cut_surface_name_input.clear();
                self.editor.tri_cut_surface_unload_source = true;
                Ok(())
            }
            UiCommand::ExecuteCutTriangulationBySurface {
                target_id,
                reference_id,
                side,
                name,
                unload_source,
            } => {
                let result = self.cut_triangulation_by_surface(target_id, reference_id, side, name, unload_source);
                if result.is_ok() {
                    self.editor.tri_cut_surface_open = false;
                }
                result
            }
            UiCommand::OpenBuildSolidFromSurfaces => {
                self.editor.tri_solid_open = true;
                self.editor.tri_solid_name_auto = true;
                // The active surface is the design being reserved; the ground
                // it meets is chosen explicitly second, as the other topology
                // tools do it.
                self.editor.tri_solid_design_id = self.active_triangulation;
                self.editor.tri_solid_topography_id = None;
                self.editor.tri_solid_region = crate::ui::state::SolidRegion::Cut;
                self.editor.tri_solid_name_input = self
                    .active_triangulation
                    .and_then(|id| self.triangulations.iter().find(|item| item.id == id))
                    .map(|item| crate::app::canvas::derived_triangulation_name(&item.name, &tr!("tri-type-solid-closed")))
                    .unwrap_or_default();
                Ok(())
            }
            UiCommand::ExecuteBuildSolidFromSurfaces {
                design_id,
                topography_id,
                region,
                name,
            } => {
                let result = self.create_solid_from_surfaces(design_id, topography_id, region, name);
                if result.is_ok() {
                    self.editor.tri_solid_open = false;
                }
                result
            }
            UiCommand::OpenBuildPrismoidGrid => {
                self.editor.tri_prismoid_open = true;
                self.editor.tri_prismoid_roof_id = None;
                self.editor.tri_prismoid_floor_id = None;
                self.editor.tri_prismoid_step = std::num::NonZeroUsize::MIN;
                self.editor.tri_prismoid_name_input.clear();
                self.editor.tri_prismoid_name_auto = true;
                Ok(())
            }
            UiCommand::ExecuteBuildPrismoidGrid { roof_id, floor_id, step, name } => {
                let result = self.build_prismoid_grid(roof_id, floor_id, step, name);
                if result.is_ok() {
                    self.editor.tri_prismoid_open = false;
                }
                result
            }
            UiCommand::OpenBuildStrata => {
                self.editor.tri_strata_open = true;
                self.editor.tri_strata_rows.clear();
                self.editor.tri_strata_intervals.clear();
                self.editor.tri_strata_selected = None;
                self.editor.tri_strata_step = std::num::NonZeroUsize::MIN;
                self.editor.tri_strata_name_input.clear();
                self.editor.tri_strata_name_auto = true;
                Ok(())
            }
            UiCommand::ExecuteBuildStrata { horizons, intervals, step, name } => {
                let result = self.build_strata(horizons, intervals, step, name);
                if result.is_ok() {
                    self.editor.tri_strata_open = false;
                }
                result
            }
            UiCommand::SetPrismoidGridColorValue { id, value } => {
                self.set_prismoid_grid_color_by(id, |color_by| color_by.value = value);
                Ok(())
            }
            UiCommand::SetPrismoidGridColorPreset { id, preset } => {
                self.set_prismoid_grid_color_by(id, |color_by| color_by.preset = preset);
                Ok(())
            }
            UiCommand::SetPrismoidGridShaded { id, shaded } => {
                self.set_prismoid_grid_shaded(id, shaded);
                Ok(())
            }
            UiCommand::OpenCreateBlockModelFromPrismoidGrid => {
                self.open_prismoid_block_model();
                Ok(())
            }
            UiCommand::CreateBlockModelFromPrismoidGrids(grid_ids) => {
                let items: Vec<_> = self.prismoid_grids.iter().filter(|item| grid_ids.contains(&item.id)).collect();
                let too_fine = items
                    .iter()
                    .find_map(|item| block_model::prismoid_cells_too_fine(&item.grid).map(|size| (item.name.clone(), size)));
                if let Some((grid, size)) = too_fine {
                    userspace_warn!(
                        "{}",
                        tr!(
                            "cmd-prismoid-grid-cells-too-fine",
                            grid = grid,
                            size = prismoid_grid::cell_size(size),
                            least = prismoid_grid::cell_size(block_model::LEAST_PRISMOID_BLOCK_SIZE)
                        )
                    );
                    return Ok(());
                }
                // Several grids make one model; one keeps no count budget.
                let active: Vec<usize> = items.iter().map(|item| item.summary.active_cells).collect();
                if grid_ids.len() > 1
                    && let Some(issue) = block_model::stacked_over_budget(&active)
                {
                    userspace_warn!("{issue}");
                    return Ok(());
                }
                let result = self.create_block_model_from_prismoid_grids(grid_ids);
                if result.is_ok() {
                    self.editor.tri_prismoid_block_open = false;
                }
                result
            }
            UiCommand::OpenAddPrismoidQualities => {
                self.open_add_prismoid_qualities();
                Ok(())
            }
            UiCommand::ExecuteAddPrismoidQualities { grid, surfaces, density } => {
                let result = self.add_prismoid_qualities(grid, surfaces, density);
                if result.is_ok() {
                    self.editor.tri_prismoid_qualities_open = false;
                }
                result
            }
            UiCommand::OpenPrismoidGridToSurface => {
                self.open_prismoid_grid_surface();
                Ok(())
            }
            UiCommand::ExecutePrismoidGridToSurface { grid, value, name } => {
                let result = self.prismoid_grid_to_surface(grid, value, name);
                if result.is_ok() {
                    self.editor.tri_prismoid_surface_open = false;
                }
                result
            }
            UiCommand::OpenDifferencePrismoidGrids => {
                self.open_difference_prismoid_grids();
                Ok(())
            }
            UiCommand::ExecuteDifferencePrismoidGrids { grid, other, value, name } => {
                let result = self.difference_prismoid_grids(grid, other, value, name);
                if result.is_ok() {
                    self.editor.tri_prismoid_difference_open = false;
                }
                result
            }
            UiCommand::OpenHoleMisfit => {
                self.open_hole_misfit();
                Ok(())
            }
            UiCommand::ExecuteHoleMisfit {
                grid,
                holes,
                quality_points,
                seam,
            } => {
                let result = self.misfit_at_holes(grid, holes, &quality_points, seam.as_ref());
                if result.is_ok() {
                    self.editor.hole_misfit_dialog = None;
                }
                result
            }
            UiCommand::TogglePrismoidMask => {
                self.toggle_prismoid_mask();
                Ok(())
            }
            UiCommand::UnmaskAllPrismoids => {
                self.unmask_all_prismoids();
                Ok(())
            }
            UiCommand::OpenMaskPrismoidGridByPolyline => {
                self.open_mask_prismoid_grid();
                Ok(())
            }
            UiCommand::ExecuteMaskPrismoidGridByPolyline { grid, polyline_id, mode, unmask } => {
                let result = self.mask_prismoid_grid_by_polyline(grid, polyline_id, mode, unmask);
                if result.is_ok() {
                    self.editor.tri_prismoid_mask_open = false;
                }
                result
            }
            UiCommand::OpenTrimPrismoidGrids => {
                self.open_trim_prismoid_grids();
                Ok(())
            }
            UiCommand::ExecuteTrimPrismoidGrids {
                grids,
                surface,
                side,
                name,
                allowance,
            } => {
                let result = self.trim_prismoid_grids(grids, surface, side, name, allowance);
                if result.is_ok() {
                    self.editor.tri_prismoid_trim_open = false;
                }
                result
            }
            UiCommand::OpenCreateRegularBlockModel => {
                self.open_create_regular_block_model();
                Ok(())
            }
            UiCommand::ExecuteCreateRegularBlockModel { grids, size, name } => {
                let result = self.create_regular_block_model_from_prismoid_grids(grids, size, name);
                if result.is_ok() {
                    self.editor.regular_block_model_open = false;
                }
                result
            }
            UiCommand::OpenCutTopologyByPitShell => {
                self.editor.tri_cut_pitshell_open = true;
                self.editor.tri_cut_pitshell_name_auto = true;
                // The name follows the topology once it is chosen.
                self.editor.tri_cut_pitshell_topology_id = None;
                self.editor.tri_cut_pitshell_pitshell_id = self.topology_tool_surface();
                self.editor.tri_cut_pitshell_unload_source = true;
                self.editor.tri_cut_pitshell_name_input.clear();
                Ok(())
            }
            UiCommand::ExecuteCutTopologyByPitShell {
                topology_id,
                pit_shell_id,
                name,
                unload_source,
            } => {
                let result = self.cut_topology_by_pit_shell(topology_id, pit_shell_id, name, unload_source);
                if result.is_ok() {
                    self.editor.tri_cut_pitshell_open = false;
                }
                result
            }
            UiCommand::OpenIncludeSolidInTopology => {
                self.editor.tri_include_solid_open = true;
                self.editor.tri_include_solid_name_auto = true;
                // The name follows the topology once it is chosen.
                self.editor.tri_include_solid_topology_id = None;
                self.editor.tri_include_solid_shape_id = self.topology_tool_surface();
                self.editor.tri_include_solid_save_as_two = false;
                self.editor.tri_include_solid_hide_old = true;
                self.editor.tri_include_solid_name_input.clear();
                Ok(())
            }
            UiCommand::ExecuteIncludeSolidInTopology {
                topology_id,
                shape_id,
                name,
                save_as_two,
                hide_old,
            } => {
                let result = self.include_solid_in_topology(topology_id, shape_id, name, save_as_two, hide_old);
                if result.is_ok() {
                    self.editor.tri_include_solid_open = false;
                }
                result
            }
            UiCommand::OpenDifferenceSurfaces => {
                self.open_difference_surfaces();
                Ok(())
            }
            UiCommand::ExecuteDifferenceSurfaces { upper_id, lower_id, name } => {
                let result = self.difference_triangulations(upper_id, lower_id, name);
                if result.is_ok() {
                    self.editor.tri_difference_open = false;
                }
                result
            }
            UiCommand::OpenMergeSurfaces => {
                self.open_merge_surfaces();
                Ok(())
            }
            UiCommand::ExecuteMergeSurfaces {
                first_id,
                second_id,
                keep,
                name,
                unload_source,
            } => {
                let result = self.merge_triangulations(first_id, second_id, keep, name, unload_source);
                if result.is_ok() {
                    self.editor.tri_merge_open = false;
                }
                result
            }
            UiCommand::OpenSmoothSurface => {
                self.open_smooth_surface();
                Ok(())
            }
            UiCommand::ExecuteSmoothSurface { surface, passes, name } => {
                let result = self.smooth_triangulation(surface, passes, name);
                if result.is_ok() {
                    self.editor.tri_smooth_open = false;
                }
                result
            }
            UiCommand::OpenCleanSurface => {
                self.open_clean_surface();
                Ok(())
            }
            UiCommand::ExecuteCleanSurface { surface, keep, name } => {
                let result = self.clean_triangulation(surface, keep, name);
                if result.is_ok() {
                    self.editor.tri_clean_open = false;
                }
                result
            }
            UiCommand::OpenJoinSurfaces => {
                self.open_join_surfaces();
                Ok(())
            }
            UiCommand::ExecuteJoinSurfaces {
                surface_ids,
                name,
                unload_sources,
            } => {
                let result = self.join_surfaces(surface_ids, name, unload_sources);
                if result.is_ok() {
                    self.editor.tri_join_open = false;
                }
                result
            }
            UiCommand::OpenContourTriangulation => {
                self.open_contour_surface();
                Ok(())
            }
            UiCommand::ExecuteContourTriangulation {
                tri_id,
                major_interval,
                minor_interval,
                major_color,
                minor_color,
                z_range,
                contour_labels,
                output_layer,
            } => {
                let result = self.generate_contour_triangulation(tri_id, major_interval, minor_interval, major_color, minor_color, z_range, contour_labels, output_layer);
                if result.is_ok() {
                    self.editor.tri_contour_open = false;
                }
                result
            }
            UiCommand::PreviewMoveDelta(delta) => {
                self.ensure_move_session_original();
                self.preview_move_delta(delta);
                self.invalidate_geometry();
                Ok(())
            }
            UiCommand::ApplyChamfer => {
                self.apply_chamfer();
                Ok(())
            }
            UiCommand::CancelChamfer => {
                self.cancel_chamfer();
                Ok(())
            }
            UiCommand::ApplyBezier => {
                self.apply_bezier();
                Ok(())
            }
            UiCommand::CancelBezier => {
                self.cancel_bezier();
                Ok(())
            }
            UiCommand::ApplyMoveDelta(delta) => {
                self.apply_move_delta(delta);
                Ok(())
            }
            UiCommand::CancelMoveDelta => {
                self.cancel_move_delta();
                Ok(())
            }
            UiCommand::PreviewCollarRotation(rotation) => {
                self.preview_collar_rotation(rotation);
                Ok(())
            }
            UiCommand::ApplyCollarRotation => {
                self.apply_pending_collar_rotation();
                Ok(())
            }
            // The rollback is `cancel_move_delta`'s: it owns the collar
            // session both gestures preview through.
            UiCommand::CancelCollarRotation => {
                self.cancel_move_delta();
                Ok(())
            }
            UiCommand::ConfirmDeleteSelection => {
                if self.editor.active_tool.translates() || self.editor.active_tool.rotates() {
                    self.cancel_move_delta();
                }
                self.delete_selection();
                Ok(())
            }
            UiCommand::Undo => {
                self.apply_history_step(true);
                Ok(())
            }
            UiCommand::Redo => {
                self.apply_history_step(false);
                Ok(())
            }
        }
    }

    /// Hide everything selected - design objects and project items alike - as
    /// a single undo step, so one Ctrl-Z brings the whole selection back.
    fn hide_selected_elements(&mut self) {
        let selected = self.editor.selected_handles.clone();
        let mut commands = Vec::new();
        if let Some(document) = self.workspace.active_document() {
            commands.extend(selected.iter().filter_map(|handle| match handle {
                crate::model::SceneEntityId::Object(id) if !document.is_object_hidden(*id) && document.get_object(*id).is_some() => Some(Command::SetObjectHidden {
                    id: *id,
                    before: false,
                    after: true,
                }),
                _ => None,
            }));
        }
        commands.extend(
            selected
                .iter()
                .filter_map(|handle| crate::model::ItemRef::from_entity(*handle))
                .filter_map(|item| self.item_style_command(item, |style| if style.loaded() { style.with_hidden(true) } else { style })),
        );

        // Persisted visibility now owns ordinary Hide Selection. Remove any
        // matching legacy transient overrides so save/reopen has one source of
        // truth for the same action. Transient state is not part of the undo
        // step: undo restores the persisted visibility these override.
        self.editor.hidden_handles.retain(|handle| !selected.contains(handle));
        if commands.is_empty() {
            return;
        }
        self.execute_edit(Command::Batch(commands));
        self.invalidate_geometry();
    }

    /// Show the objects Hide Selection hid in loaded layers and every loaded
    /// item that is hidden, as one undo step. Nothing unloaded is loaded;
    /// the rings are left alone.
    fn unhide_all_objects(&mut self) {
        let Some(document) = self.workspace.active_document() else {
            userspace_log!("{}", tr!("cmd-unhide-all-nothing-hidden"));
            return;
        };
        let layer_loaded = |id: crate::model::ObjectId| document.get_object(id).and_then(|object| document.layer(object.layer())).is_some_and(|layer| layer.loaded);
        let mut commands: Vec<Command> = document
            .hidden_object_ids()
            .filter(|&id| layer_loaded(id))
            .map(|id| Command::SetObjectHidden { id, before: true, after: false })
            .collect();
        let objects = commands.len();
        commands.extend(
            self.project_item_refs()
                .filter_map(|item| self.item_style_command(item, |style| if style.loaded() { style.with_hidden(false) } else { style })),
        );
        let items = commands.len() - objects;
        if commands.is_empty() {
            userspace_log!("{}", tr!("cmd-unhide-all-nothing-hidden"));
            return;
        }
        self.execute_edit(Command::Batch(commands));
        self.invalidate_geometry();
        if items == 0 {
            userspace_log!("{}", tr!("cmd-unhide-all-count", count = objects.to_string()));
        } else {
            userspace_log!("{}", tr!("cmd-unhide-all-objects-items-count", objects = objects.to_string(), items = items.to_string()));
        }
    }

    /// Hide design objects of the active project, as the Hide tool's click or
    /// box takes them. Already hidden or foreign ids are skipped.
    pub(crate) fn hide_objects(&mut self, ids: impl IntoIterator<Item = crate::model::ObjectId>) {
        let Some(document) = self.workspace.active_document() else {
            return;
        };
        let commands: Vec<Command> = ids
            .into_iter()
            .filter(|id| document.get_object(*id).is_some() && !document.is_object_hidden(*id))
            .map(|id| Command::SetObjectHidden { id, before: false, after: true })
            .collect();
        if commands.is_empty() {
            return;
        }
        for command in &commands {
            if let Command::SetObjectHidden { id, .. } = command {
                self.editor.selected_handles.remove(&crate::model::SceneEntityId::Object(*id));
            }
        }
        self.execute_edit(Command::Batch(commands));
        self.invalidate_geometry();
    }

    /// Bring back every design object hidden on its own. Hidden layers and
    /// project items keep their explorer eye: only what has no row of its own
    /// to unhide from comes back here.
    fn show_all_hidden_objects(&mut self) {
        let Some(document) = self.workspace.active_document() else {
            return;
        };
        let commands: Vec<Command> = document.hidden_object_ids().map(|id| Command::SetObjectHidden { id, before: true, after: false }).collect();
        if commands.is_empty() {
            return;
        }
        self.execute_edit(Command::Batch(commands));
        self.invalidate_geometry();
    }
}
