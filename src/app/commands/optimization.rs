use std::{
    collections::{BTreeMap, HashMap},
    hash::{Hash, Hasher},
    sync::Arc,
};

use anyhow::Result;
use rayon::prelude::*;

use crate::{
    app::{
        App,
        commands::{
            file::FileDialogAction,
            triangulation::session::{NewTriangulation, build_generated_triangulation},
        },
        jobs::JobKey,
    },
    i18n::tr,
    model::{
        Command, ItemRef, MemberKind, OpenItem, SceneEntityId, SectionKind,
        block_model::{BlockModelId, ColorTransferFunction},
        folders::{Folder, FolderId},
        optimization::{
            AirMode, BlockModelFields, ConstantsRow, FactorInput, GridIssue, OptimizationScenario, ScenarioFile, ShellMode, copy_name, format_factor, merge_constants,
            shell_prefix_taken, unique_name, unique_shell_prefix,
        },
        optimization_run::{
            self, RunInput, RunOutcome, RunResult, ShellField,
            grid::{BlockLayout, Topography},
            prepare,
            report::{self, Basis},
        },
        progress::Progress,
        project::ProjectItemState,
        triangulation::{GeneratedTriangulation, TriangulationId},
    },
    ui::state::{LoadPrompt, LoadThen, MAX_CONCURRENT_RUNS, ResultsSource, ResultsView, RunInputsKey, RunState, ScenarioDraft, ShellStartPick, TriSurfaceType},
    userspace_error, userspace_log, userspace_warn,
};

impl<'a> App<'a> {
    /// Show the list. With a scenario open in the editor the list stays behind
    /// it: closing the editor is what asks about unsaved changes.
    ///
    /// The first time it opens for a project the project's scenarios are
    /// read, so scenarios saved with it earlier are there without asking.
    pub(crate) fn open_optimization_scenarios(&mut self) {
        self.ensure_optimization_scenarios_loaded();
        self.editor.optimization.list_open = true;
    }

    /// Read the project's scenarios once per opened project, before anything
    /// that shows or writes them - a write before the read would replace the
    /// saved scenarios with an empty list.
    pub(crate) fn ensure_optimization_scenarios_loaded(&mut self) {
        if !self.editor.optimization.loaded_from_file {
            self.editor.optimization.loaded_from_file = true;
            self.load_saved_optimization_scenarios();
        }
    }

    /// Keep the Results table's column choices, with the scenarios.
    pub(crate) fn save_optimization_report_columns(&mut self) -> Result<()> {
        if !self.editor.optimization.loaded_from_file {
            // The choices made before the read would be lost to it; keep them.
            let chosen = std::mem::take(&mut self.editor.optimization.report_columns);
            self.ensure_optimization_scenarios_loaded();
            self.editor.optimization.report_columns.extend(chosen);
        }
        self.write_optimization_scenarios()
    }

    /// Start a scenario in the editor. The list steps aside rather than staying
    /// open behind it: the editor is the only window of the pair at a time.
    pub(crate) fn add_optimization_scenario(&mut self) {
        let scenario = self.new_optimization_scenario();
        self.editor.optimization.draft = Some(ScenarioDraft::new(scenario, true));
        self.editor.optimization.list_open = false;
    }

    /// A new scenario as Add makes one: a fresh id, the next free name, the
    /// project's constants and a shell prefix of its own. Not yet in the list.
    pub(crate) fn new_optimization_scenario(&mut self) -> OptimizationScenario {
        let id = self.editor.optimization.fresh_id();
        let name = unique_name(
            self.editor.optimization.scenarios.iter().map(|scenario| scenario.name.as_str()),
            &tr!("opt-scenario-default-name", number = (self.editor.optimization.scenarios.len() + 1).to_string()),
        );
        let mut scenario = OptimizationScenario::new(id, name);
        scenario.constants = self.editor.optimization.constants.clone();
        // Each scenario names its shells with its own prefix.
        scenario.output.shell_layer_name = unique_shell_prefix(&self.editor.optimization.scenarios, &scenario.output.shell_layer_name);
        scenario
    }

    pub(crate) fn edit_optimization_scenario(&mut self, id: u64) {
        let Some(scenario) = self.editor.optimization.scenarios.iter().find(|scenario| scenario.id == id).cloned() else {
            return;
        };
        self.editor.optimization.draft = Some(ScenarioDraft::new(scenario, false));
        self.editor.optimization.list_open = false;
    }

    /// Put the edited scenario in the list (replacing its earlier copy) and
    /// write the file. The editor stays open, now holding it as saved, unless
    /// the user is closing. A failed write changes nothing the user can see, so
    /// the work is not lost.
    pub(crate) fn save_optimization_scenario(&mut self, mut scenario: OptimizationScenario, then_close: bool) -> Result<()> {
        let state = &mut self.editor.optimization;
        // The name is changed in the list only; the editor's copy never wins over it.
        if let Some(existing) = state.scenarios.iter().find(|existing| existing.id == scenario.id) {
            scenario.name = existing.name.clone();
            // Schedules are kept in the list, not in the scenario editor.
            scenario.schedules = existing.schedules.clone();
        }
        match state.scenarios.iter_mut().find(|existing| existing.id == scenario.id) {
            Some(existing) => *existing = scenario.clone(),
            None => state.scenarios.push(scenario.clone()),
        }
        self.write_optimization_scenarios()?;
        userspace_log!("{}", tr!("opt-scenarios-saved-to-project", count = self.editor.optimization.scenarios.len().to_string()));
        let state = &mut self.editor.optimization;
        if then_close {
            state.draft = None;
            state.list_open = true;
        } else if let Some(draft) = state.draft.as_mut().filter(|draft| draft.scenario.id == scenario.id) {
            draft.saved = scenario;
            draft.is_new = false;
            draft.confirm_close = false;
        }
        Ok(())
    }

    pub(crate) fn delete_optimization_scenario(&mut self, id: u64) -> Result<()> {
        let state = &mut self.editor.optimization;
        if let Some(scenario) = state.scenarios.iter().find(|scenario| scenario.id == id) {
            for schedule in &scenario.schedules {
                state.schedule_runs.remove(&schedule.id);
                state.schedule_summaries.remove(&schedule.id);
                state.schedule_results.remove(&schedule.id);
            }
        }
        state.scenarios.retain(|scenario| scenario.id != id);
        state.runs.remove(&id);
        state.expanded.remove(&id);
        self.write_optimization_scenarios()
    }

    /// Copy a scenario to a new one right after it. The copy has not been run.
    pub(crate) fn duplicate_optimization_scenario(&mut self, id: u64) -> Result<()> {
        let state = &mut self.editor.optimization;
        let Some(position) = state.scenarios.iter().position(|scenario| scenario.id == id) else {
            return Ok(());
        };
        let mut copy = state.scenarios[position].clone();
        copy.id = state.fresh_id();
        state.refresh_npv_schedule_ids(&mut copy);
        copy.name = scenario_copy_name(&state.scenarios, &copy.name);
        copy.output.shell_layer_name = copy_prefix(&state.scenarios, &copy.output.shell_layer_name);
        state.scenarios.insert(position + 1, copy);
        self.write_optimization_scenarios()
    }

    /// Copy a scenario into a new one right after it that runs only `factors`,
    /// typed in as its revenue factors: the shells picked in the Results
    /// window. Named `<name> (0.6, 0.85, 1)`, or as a copy of that name if it
    /// is taken.
    pub(crate) fn copy_scenario_with_shells(&mut self, id: u64, factors: &[f64]) -> Result<()> {
        if factors.is_empty() {
            return Ok(());
        }
        let state = &mut self.editor.optimization;
        let Some(position) = state.scenarios.iter().position(|scenario| scenario.id == id) else {
            return Ok(());
        };
        let mut copy = state.scenarios[position].clone();
        let listed = factors.iter().map(|factor| format_factor(*factor)).collect::<Vec<_>>().join(", ");
        let wanted = format!("{} ({listed})", copy.name);
        let taken = |name: &str| state.scenarios.iter().any(|scenario| scenario.name.eq_ignore_ascii_case(name));
        copy.name = if taken(&wanted) { scenario_copy_name(&state.scenarios, &wanted) } else { wanted };
        copy.id = state.fresh_id();
        state.refresh_npv_schedule_ids(&mut copy);
        copy.output.shell_layer_name = copy_prefix(&state.scenarios, &copy.output.shell_layer_name);
        copy.output.mode = ShellMode::Multiple;
        copy.output.factor_input = FactorInput::List;
        copy.output.factor_list = listed;
        let name = copy.name.clone();
        state.scenarios.insert(position + 1, copy);
        // The toast says it was made; the Results window stays in front, and
        // the list is left as it was.
        let message = tr!("opt-shells-copied", name = name, count = factors.len().to_string());
        userspace_log!("{message}");
        self.editor.toasts.push(message);
        self.write_optimization_scenarios()
    }

    pub(crate) fn rename_optimization_scenario(&mut self, id: u64, name: String) -> Result<()> {
        let name = name.trim().to_owned();
        match self.editor.optimization.scenarios.iter_mut().find(|scenario| scenario.id == id) {
            Some(scenario) if !name.is_empty() && scenario.name != name => {
                // The report's column choices follow the scenario's name.
                let old = std::mem::replace(&mut scenario.name, name.clone());
                let columns = &mut self.editor.optimization.report_columns;
                if let Some(chosen) = columns.remove(&old) {
                    columns.insert(name, chosen);
                }
            }
            _ => return Ok(()),
        }
        self.write_optimization_scenarios()
    }

    /// The scenarios and the constants they share, as a file holds them.
    fn optimization_scenario_file(&self) -> ScenarioFile {
        let mut file = ScenarioFile::new(self.editor.optimization.scenarios.clone());
        file.constants = self.editor.optimization.constants.clone();
        file
    }

    /// Open the global constants in place of the dialog that asked.
    pub(crate) fn open_optimization_constants(&mut self) {
        self.ensure_optimization_scenarios_loaded();
        let state = &mut self.editor.optimization;
        state.constants_draft = Some(crate::ui::state::ConstantsDraft::new(state.constants.clone()));
    }

    /// Keep the edited global constants and write the file. Runs whose fields
    /// name a changed constant go stale (see `used_constants_hash`).
    pub(crate) fn save_optimization_constants(&mut self, rows: Vec<ConstantsRow>, then_close: bool) -> Result<()> {
        // A write before the read would replace the saved scenarios.
        self.ensure_optimization_scenarios_loaded();
        self.editor.optimization.constants = rows.clone();
        self.write_optimization_scenarios()?;
        userspace_log!("{}", tr!("opt-constants-saved", count = rows.iter().filter_map(ConstantsRow::constant).count().to_string()));
        let state = &mut self.editor.optimization;
        if then_close {
            state.constants_draft = None;
        } else if let Some(draft) = state.constants_draft.as_mut() {
            draft.saved = rows;
            draft.confirm_close = false;
        }
        Ok(())
    }

    /// Read the active project's scenarios into the list.
    fn load_saved_optimization_scenarios(&mut self) {
        let Some(project) = self.workspace.active_project() else {
            return;
        };
        let file = project.project.optimization.clone();
        if !file.scenarios.is_empty() {
            userspace_log!("{}", tr!("opt-scenarios-loaded", count = file.scenarios.len().to_string()));
        }
        let (constants, clashes) = file.take_constants();
        if !clashes.is_empty() {
            userspace_warn!("{}", tr!("opt-constants-merged-clash", names = clashes.join(", ")));
        }
        self.editor.optimization.constants = constants;
        self.editor.optimization.scenarios = file.scenarios;
        self.editor.optimization.sync_constants();
        self.editor.optimization.report_columns = file.report_columns;
        self.editor.optimization.animation_speed = file.animation_speed;
        self.editor.optimization.schedule_columns = file.schedule_columns;
    }

    /// Hand the scenarios to the active project, which then reads as unsaved
    /// until the project itself is saved.
    pub(crate) fn write_optimization_scenarios(&mut self) -> Result<()> {
        self.editor.optimization.sync_constants();
        let mut file = self.optimization_scenario_file();
        file.report_columns = self.editor.optimization.report_columns.clone();
        file.animation_speed = self.editor.optimization.animation_speed;
        file.schedule_columns = self.editor.optimization.schedule_columns.clone();
        let Some(project) = self.workspace.active_project_mut() else {
            anyhow::bail!("{}", tr!("opt-scenarios-save-failed", error = tr!("opt-scenarios-no-project")));
        };
        project.set_optimization(file);
        Ok(())
    }

    /// Ask where to write the scenarios, and write them there.
    pub(crate) fn export_optimization_scenarios(&mut self) {
        let file = self.optimization_scenario_file();
        #[cfg(target_arch = "wasm32")]
        match serde_json::to_vec_pretty(&file) {
            Ok(bytes) => Self::trigger_browser_download("optimization_scenarios.json".to_owned(), bytes, "application/json", tr!("err-file-desc-opt-scenarios")),
            Err(error) => userspace_warn!("{}", tr!("opt-scenarios-save-failed", error = error.to_string())),
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = file;
            self.spawn_file_dialog(async {
                let handle = rfd::AsyncFileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name("optimization_scenarios.json")
                    .save_file()
                    .await?;
                Some(FileDialogAction::ExportOptimizationScenarios(handle.path().to_owned()))
            });
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn write_optimization_scenarios_export(&mut self, mut path: std::path::PathBuf) -> Result<()> {
        if path.extension().is_none() {
            path.set_extension("json");
        }
        let file = self.optimization_scenario_file();
        crate::app::io::export_optimization_scenarios(&path, &file).map_err(|error| anyhow::anyhow!("{}", tr!("opt-scenarios-save-failed", error = error.to_string())))?;
        userspace_log!(
            "{}",
            tr!("opt-scenarios-exported", count = file.scenarios.len().to_string(), path = path.display().to_string())
        );
        Ok(())
    }

    /// Ask for a scenarios file and add what is in it to the list.
    pub(crate) fn import_optimization_scenarios(&mut self) {
        #[cfg(target_arch = "wasm32")]
        self.spawn_file_dialog(async {
            let handle = rfd::AsyncFileDialog::new().add_filter("JSON", &["json"]).pick_file().await?;
            Some(FileDialogAction::WebImportOptimizationScenarios(crate::model::input::read_browser_handle(handle).await))
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async {
            let handle = rfd::AsyncFileDialog::new().add_filter("JSON", &["json"]).pick_file().await?;
            Some(FileDialogAction::ImportOptimizationScenarios(handle.path().to_owned()))
        });
    }

    /// Add the scenarios in `text` to the list, each with a fresh id and a name
    /// the list does not already use. They have not been run.
    pub(crate) fn merge_imported_optimization_scenarios(&mut self, text: &str) -> Result<()> {
        let file = crate::app::io::parse_optimization_scenarios(text).map_err(|error| anyhow::anyhow!("{}", tr!("opt-scenarios-import-failed", error = error.to_string())))?;
        // Merged into the project's own list, not into one not read yet.
        self.ensure_optimization_scenarios_loaded();
        let count = file.scenarios.len();
        let (imported, _) = file.take_constants();
        let state = &mut self.editor.optimization;
        // Into the list's constants, the list's value winning a clash.
        let mut clashes = Vec::new();
        merge_constants(&mut state.constants, &imported, &mut clashes);
        if !clashes.is_empty() {
            userspace_warn!("{}", tr!("opt-constants-merged-clash", names = clashes.join(", ")));
        }
        for mut scenario in file.scenarios {
            scenario.id = state.fresh_id();
            state.refresh_npv_schedule_ids(&mut scenario);
            scenario.name = unique_name(state.scenarios.iter().map(|existing| existing.name.as_str()), &scenario.name);
            state.scenarios.push(scenario);
        }
        state.list_open = true;
        self.write_optimization_scenarios()?;
        userspace_log!("{}", tr!("opt-scenarios-imported", count = count.to_string()));
        Ok(())
    }

    /// Ask for the folder the open scenario's reports go to.
    pub(crate) fn choose_optimization_reports_folder(&mut self) {
        #[cfg(target_arch = "wasm32")]
        userspace_warn!("{}", tr!("opt-reports-browser-unavailable"));
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async {
            let handle = rfd::AsyncFileDialog::new().pick_folder().await?;
            Some(FileDialogAction::OptimizationReportsFolder(handle.path().to_owned()))
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_optimization_reports_folder(&mut self, path: std::path::PathBuf) {
        if let Some(draft) = self.editor.optimization.draft.as_mut() {
            draft.scenario.output.reports_folder = path.display().to_string();
        }
    }

    /// Start picking the directional shells' starting point: everything but the
    /// scenario's block model is hidden, the view goes to plan fitted to the
    /// model, and the editor steps aside until a block is clicked.
    pub(crate) fn begin_shell_start_pick(&mut self) {
        let Some(name) = self.editor.optimization.draft.as_ref().map(|draft| draft.scenario.block_model.clone()) else {
            return;
        };
        let Some((block_model, marker_z, loaded)) = self
            .block_models
            .iter()
            .find(|model| model.name == name)
            .map(|model| (model.id, model.world_bounds().map_or(0.0, |(_, max)| max.z), model.state.loaded))
        else {
            userspace_warn!("{}", tr!("opt-pick-needs-block-model"));
            return;
        };
        // An unloaded model is loaded (hidden) first, if the user agrees.
        if !loaded {
            self.ask_to_load_for_optimization(vec![(ItemRef::BlockModel(block_model), name)], LoadThen::Pick);
            return;
        }
        // Shown alone, even when hidden; its eye is left as it was.
        self.editor.isolated_entity = Some(SceneEntityId::BlockModel(block_model));
        self.editor.optimization.start_pick = Some(ShellStartPick { block_model, marker_z });
        self.invalidate_geometry();
        self.invalidate_overlay();
        self.fit_view_for_shell_start_pick();
    }

    /// Plan view and zoom to all, on what is left showing.
    fn fit_view_for_shell_start_pick(&mut self) {
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.fit_to_extents(
                &self.scene_document,
                &self.triangulations,
                &self.block_models,
                &self.drill_holes,
                &self.point_clouds,
                &self.raster_textures,
                &self.editor.hidden_handles,
            );
        }
        self.redraw_requested = true;
    }

    /// Put visibility back and bring the editor back, without a point.
    pub(crate) fn cancel_shell_start_pick(&mut self) {
        self.end_shell_start_pick();
    }

    fn end_shell_start_pick(&mut self) -> bool {
        if self.editor.optimization.start_pick.take().is_none() {
            return false;
        }
        // The saved visibility comes back: a hidden model is hidden again.
        self.editor.isolated_entity = None;
        self.editor.viewport_pick_hover_label = None;
        self.invalidate_geometry();
        self.invalidate_overlay();
        true
    }

    /// A click while picking: a block of the scenario's model sets the point.
    pub(crate) fn pick_shell_start_at_cursor(&mut self) {
        let Some(block_model) = self.editor.optimization.start_pick.as_ref().map(|pick| pick.block_model) else {
            return;
        };
        let picked = self.graphics.as_ref().and_then(|graphics| {
            graphics.pick_scene_entity_at_cursor(
                crate::app::PICK_THRESHOLD_PX,
                &self.triangulations,
                &self.drill_holes,
                &self.editor.hidden_handles,
                &self.editor.frozen_handles,
                false,
            )
        });
        if let Some(pick) = picked
            && pick.entity == SceneEntityId::BlockModel(block_model)
        {
            let world = pick.world;
            if let Some(draft) = self.editor.optimization.draft.as_mut() {
                draft.scenario.output.shell_start = Some((world.x, world.y));
            }
            self.end_shell_start_pick();
            userspace_log!("{}", tr!("opt-pick-done", x = format!("{:.2}", world.x), y = format!("{:.2}", world.y)));
        }
    }
}

// ── Runs ──

/// A run's output, built on the worker: shell meshes are already
/// triangulations with their spatial index.
struct FinishedRun {
    outcome: RunOutcome,
    triangulations: Vec<ShellItem>,
    /// The report as CSV, when reports are made.
    csv: Option<Vec<u8>>,
}

/// One shell's triangulation, ready to insert.
struct ShellItem {
    /// 1-based.
    shell: usize,
    solid: bool,
    built: GeneratedTriangulation,
}

impl<'a> App<'a> {
    /// Run the saved scenario `id`, or queue it while enough others run.
    pub(crate) fn run_optimization_scenario(&mut self, id: u64) {
        let state = &mut self.editor.optimization;
        let Some(scenario) = state.scenarios.iter().find(|scenario| scenario.id == id).cloned() else {
            return;
        };
        if matches!(state.runs.get(&id), Some(RunState::Running { .. } | RunState::Queued)) {
            return;
        }
        // Unloaded inputs are loaded first, if the user agrees.
        let unloaded = self.unloaded_optimization_inputs(&scenario);
        if !unloaded.is_empty() {
            self.ask_to_load_for_optimization(unloaded, LoadThen::Run(vec![id]));
            return;
        }
        let state = &mut self.editor.optimization;
        if state.running_count() >= MAX_CONCURRENT_RUNS {
            state.runs.insert(id, RunState::Queued);
            userspace_log!("{}", tr!("opt-run-queued", name = scenario.name.clone()));
            return;
        }
        self.start_optimization_run(scenario);
    }

    /// Stop a run (its result is thrown away) or take it out of the queue.
    pub(crate) fn cancel_optimization_scenario(&mut self, id: u64) {
        self.cancel_jobs(|key| *key == JobKey::OptimizationRun(id));
        let state = &mut self.editor.optimization;
        state.awaiting_restore.remove(&id);
        if state.runs.remove(&id).is_some()
            && let Some(scenario) = state.scenarios.iter().find(|scenario| scenario.id == id)
        {
            userspace_log!("{}", tr!("opt-run-cancelled", name = scenario.name.clone()));
        }
        self.after_scenario_run(id, false);
        self.start_queued_optimization_runs();
    }

    /// Start queued scenarios while there is room.
    fn start_queued_optimization_runs(&mut self) {
        loop {
            let state = &self.editor.optimization;
            if state.running_count() >= MAX_CONCURRENT_RUNS {
                return;
            }
            // Queued in list order.
            let next = state
                .scenarios
                .iter()
                .find(|scenario| matches!(state.runs.get(&scenario.id), Some(RunState::Queued)))
                .cloned();
            let Some(scenario) = next else {
                return;
            };
            self.editor.optimization.runs.remove(&scenario.id);
            self.start_optimization_run(scenario);
        }
    }

    /// Drop the state of runs whose job is gone without applying (its block
    /// model closed, say), so they do not show as running for ever.
    pub(crate) fn reconcile_optimization_runs(&mut self) {
        self.stale_runs_on_edited_inputs();
        let restoring = self.restore_pending();
        let lost: Vec<u64> = self
            .editor
            .optimization
            .runs
            .iter()
            .filter(|(id, run)| {
                matches!(run, RunState::Running { .. })
                    && !self.job_pending(&JobKey::OptimizationRun(**id))
                    && !(restoring && self.editor.optimization.awaiting_restore.contains(id))
            })
            .map(|(id, _)| *id)
            .collect();
        let lost_schedules: Vec<u64> = self
            .editor
            .optimization
            .schedule_runs
            .iter()
            .filter(|(id, run)| {
                matches!(run, RunState::Running { .. })
                    && !self.job_pending(&JobKey::NpvScheduleRun(**id))
                    && !(restoring && self.editor.optimization.awaiting_restore.contains(id))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in lost_schedules {
            self.editor.optimization.schedule_runs.remove(&id);
            self.editor.optimization.awaiting_restore.remove(&id);
        }
        if lost.is_empty() {
            return;
        }
        for id in lost {
            self.editor.optimization.runs.remove(&id);
            self.editor.optimization.awaiting_restore.remove(&id);
        }
        self.start_queued_optimization_runs();
    }

    /// A finished run whose block model inputs were edited since is stale
    /// (its schedules then wait for a rerun). Cheap each frame: the input
    /// columns' addresses are compared, and only when one moved (an edit, or
    /// the model read back in) are the values hashed again; the same values
    /// read back keep the run up to date. Shell and period fields the runs
    /// write are never inputs, so they do not count.
    fn stale_runs_on_edited_inputs(&mut self) {
        let state = &self.editor.optimization;
        let checks: Vec<(u64, RunInputsKey)> = state
            .run_inputs
            .iter()
            .filter(|(id, _)| matches!(state.runs.get(id), Some(RunState::Finished { .. })))
            .map(|(id, key)| (*id, key.clone()))
            .collect();
        for (id, key) in checks {
            let Some(scenario) = self.editor.optimization.scenarios.iter().find(|scenario| scenario.id == id).cloned() else {
                self.editor.optimization.run_inputs.remove(&id);
                continue;
            };
            let stale = match self.block_models.iter().find(|model| model.id == key.model) {
                None => true,
                Some(model) if !model.state.loaded => continue,
                Some(model) => {
                    let columns = input_columns(model, &scenario);
                    let addresses = column_addresses(&columns);
                    if addresses == key.columns {
                        continue;
                    }
                    if columns_hash(&columns) == key.hash {
                        if let Some(key) = self.editor.optimization.run_inputs.get_mut(&id) {
                            key.columns = addresses;
                        }
                        continue;
                    }
                    true
                }
            };
            if stale {
                let state = &mut self.editor.optimization;
                state.run_inputs.remove(&id);
                state.runs.insert(id, RunState::Finished { fingerprint: 0 });
                userspace_log!("{}", tr!("opt-run-inputs-changed", name = scenario.name.clone()));
            }
        }
    }

    fn fail_optimization_run(&mut self, id: u64, name: &str, issues: &[String]) {
        userspace_error!("{}", tr!("opt-run-cannot-start", name = name.to_owned()));
        for issue in issues {
            userspace_error!("{}", tr!("opt-run-issue", issue = issue.clone()));
        }
        self.editor.optimization.run_failures.insert(id, issues.to_vec());
        self.editor.optimization.runs.remove(&id);
        self.editor.optimization.awaiting_restore.remove(&id);
        self.after_scenario_run(id, false);
        self.start_queued_optimization_runs();
    }

    /// Check the scenario and start the job. Its inputs are loaded by now (a
    /// run asks first, [`Self::run_optimization_scenario`]); one unloaded while
    /// the run waited in the queue fails it rather than being read back silently.
    fn start_optimization_run(&mut self, scenario: OptimizationScenario) {
        let unloaded = self.unloaded_optimization_inputs(&scenario);
        if !unloaded.is_empty() {
            let names = unloaded.into_iter().map(|(_, name)| name).collect::<Vec<_>>().join(", ");
            self.fail_optimization_run(scenario.id, &scenario.name, &[tr!("opt-run-unloaded", names = names)]);
            return;
        }
        self.launch_optimization_run(scenario);
    }

    /// The block model and air topography `scenario` needs that are unloaded.
    pub(super) fn unloaded_optimization_inputs(&self, scenario: &OptimizationScenario) -> Vec<(ItemRef, String)> {
        let model = self
            .block_models
            .iter()
            .find(|model| model.name == scenario.block_model)
            .filter(|model| !model.state.loaded)
            .map(|model| (ItemRef::BlockModel(model.id), model.name.clone()));
        let topography = (scenario.exclude_air && scenario.air_mode == AirMode::Topography)
            .then(|| self.triangulations.iter().find(|item| item.name == scenario.air_topography))
            .flatten()
            .filter(|item| !item.state.loaded)
            .map(|item| (ItemRef::Triangulation(item.id), item.name.clone()));
        model.into_iter().chain(topography).collect()
    }

    /// Ask whether to load `items` before `then`. Asked while a question is
    /// already up, the items and runs join it.
    pub(crate) fn ask_to_load_for_optimization(&mut self, items: Vec<(ItemRef, String)>, then: LoadThen) {
        let prompt = self.editor.optimization.load_prompt.get_or_insert_with(|| LoadPrompt {
            items: Vec::new(),
            then: then.clone(),
        });
        for item in items {
            if !prompt.items.iter().any(|(known, _)| *known == item.0) {
                prompt.items.push(item);
            }
        }
        match (&mut prompt.then, then) {
            (LoadThen::Run(ids), LoadThen::Run(more)) => {
                for id in more {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
            (LoadThen::Schedules(runs), LoadThen::Schedules(more)) => {
                for run in more {
                    if !runs.contains(&run) {
                        runs.push(run);
                    }
                }
            }
            (current, then) => *current = then,
        }
    }

    /// The answer to the load question. Loading reads the items back in, marks
    /// them loaded and hidden - they stay loaded for later runs - and goes on
    /// with the runs or the pick; not loading drops them.
    pub(crate) fn confirm_optimization_load(&mut self, load: bool) {
        let Some(LoadPrompt { items, then }) = self.editor.optimization.load_prompt.take() else {
            return;
        };
        if !load {
            userspace_log!("{}", tr!("opt-load-declined"));
            return;
        }
        let items: Vec<ItemRef> = items.into_iter().map(|(item, _)| item).collect();
        // Runs show as running while their inputs load.
        let state = &mut self.editor.optimization;
        match &then {
            LoadThen::Run(ids) => {
                for id in ids {
                    state.runs.insert(*id, RunState::Running { progress: Progress::new() });
                    state.awaiting_restore.insert(*id);
                }
            }
            LoadThen::Schedules(runs) => {
                for (_, id) in runs {
                    state.schedule_runs.insert(*id, RunState::Running { progress: Progress::new() });
                    state.awaiting_restore.insert(*id);
                }
            }
            LoadThen::Pick => {}
        }
        let deferred = self.restore_items_for(items.clone(), {
            let (items, then) = (items.clone(), then.clone());
            move |app| app.finish_optimization_load(&items, then)
        });
        if !deferred {
            self.finish_optimization_load(&items, then);
        }
    }

    fn finish_optimization_load(&mut self, items: &[ItemRef], then: LoadThen) {
        for item in items {
            if let Some(style) = self.item_style(*item) {
                self.set_item_style(*item, style.with_loaded(true).with_hidden(true));
            }
        }
        self.invalidate_geometry();
        match then {
            LoadThen::Run(ids) => {
                for id in ids {
                    // A run cancelled while its inputs loaded is not started.
                    let state = &mut self.editor.optimization;
                    if state.awaiting_restore.remove(&id) {
                        state.runs.remove(&id);
                        self.run_optimization_scenario(id);
                    }
                }
            }
            LoadThen::Schedules(runs) => {
                for (parent, id) in runs {
                    let state = &mut self.editor.optimization;
                    if state.awaiting_restore.remove(&id) {
                        state.schedule_runs.remove(&id);
                        self.run_npv_schedule(parent, id);
                    }
                }
            }
            LoadThen::Pick => self.begin_shell_start_pick(),
        }
    }

    /// What would stop `scenario` running now, as a run would find it, or
    /// `None` when its block model or topography is not loaded, so it cannot
    /// be checked without loading them. Empty when it is ready to run.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn optimization_scenario_issues(&self, scenario: &OptimizationScenario) -> Option<Vec<String>> {
        if !self.unloaded_optimization_inputs(scenario).is_empty() {
            return None;
        }
        let mut issues = match self.prepare_scenario_inputs(scenario) {
            Ok(_) => Vec::new(),
            Err(issues) => issues,
        };
        let output = &scenario.output;
        if (output.shell_as_solid || output.shell_as_surface)
            && (output.shell_layer_name.trim().is_empty() || shell_prefix_taken(&self.editor.optimization.scenarios, scenario.id, &output.shell_layer_name))
        {
            issues.push(tr!("opt-run-prefix-taken", prefix = output.shell_layer_name.trim().to_owned()));
        }
        if let Some(model) = self.block_models.iter().find(|model| model.name == scenario.block_model)
            && let Err(issue) = scenario.shell_field_target(&BlockModelFields::of_open(model))
        {
            issues.push(issue);
        }
        Some(issues)
    }

    /// What a run of `scenario` reads, prepared: its economics resolved on
    /// the block model (and air topography), and the blocks laid on the grid.
    /// The scenario's run and its schedules' runs both start from here.
    pub(super) fn prepare_scenario_inputs(&self, scenario: &OptimizationScenario) -> Result<(prepare::Prepared, BlockLayout, BlockModelId), Vec<String>> {
        let Some(model) = self.block_models.iter().find(|model| model.name == scenario.block_model) else {
            return Err(vec![tr!("opt-run-needs-block-model", name = scenario.name.clone(), model = scenario.block_model.clone())]);
        };
        if let Some(issue) = GridIssue::of(model) {
            return Err(vec![issue.message()]);
        }
        let topography = (scenario.exclude_air && scenario.air_mode == AirMode::Topography)
            .then(|| self.triangulations.iter().find(|item| item.name == scenario.air_topography))
            .flatten()
            .map(|item| Topography {
                mesh: Arc::clone(&item.mesh),
                spatial: Arc::clone(&item.spatial),
            });
        let prepared = prepare::prepare(scenario, &model.model, topography)?;
        let layout = model
            .uniform_grid
            .clone()
            .and_then(|uniform| BlockLayout::new(Arc::clone(&model.blocks), uniform, |local| model.model.local_to_world(local)))
            .ok_or_else(|| vec![GridIssue::Irregular.message()])?;
        Ok((prepared, layout, model.id))
    }

    /// Everything the scenario needs is in memory: prepare it and spawn the job.
    fn launch_optimization_run(&mut self, scenario: OptimizationScenario) {
        let id = scenario.id;
        self.editor.optimization.awaiting_restore.remove(&id);
        let Some(model) = self.block_models.iter().find(|model| model.name == scenario.block_model) else {
            let issue = tr!("opt-run-needs-block-model", name = scenario.name.clone(), model = scenario.block_model.clone());
            self.fail_optimization_run(id, &scenario.name, &[issue]);
            return;
        };
        // Checked before the run, so a field that cannot be written does not
        // cost the run's time first.
        let shell_field = match scenario.shell_field_target(&BlockModelFields::of_open(model)) {
            Ok(field) => field,
            Err(issue) => {
                self.fail_optimization_run(id, &scenario.name, &[issue]);
                return;
            }
        };
        // Shells are named after the prefix, so it must be the scenario's own.
        let output = &scenario.output;
        if (output.shell_as_solid || output.shell_as_surface)
            && (output.shell_layer_name.trim().is_empty() || shell_prefix_taken(&self.editor.optimization.scenarios, scenario.id, &output.shell_layer_name))
        {
            let issue = tr!("opt-run-prefix-taken", prefix = output.shell_layer_name.trim().to_owned());
            self.fail_optimization_run(id, &scenario.name, &[issue]);
            return;
        }
        // A browser downloads the report instead, so needs no folder.
        if cfg!(not(target_arch = "wasm32")) && scenario.output.create_reports && scenario.output.reports_folder.trim().is_empty() {
            self.fail_optimization_run(id, &scenario.name, &[tr!("opt-run-reports-folder-missing")]);
            return;
        }
        let (prepared, layout, model_id) = match self.prepare_scenario_inputs(&scenario) {
            Ok(inputs) => inputs,
            Err(issues) => {
                self.fail_optimization_run(id, &scenario.name, &issues);
                return;
            }
        };
        let cells = layout.grid.cell_count();
        let output = &scenario.output;
        let input = RunInput {
            scenario_name: scenario.name.clone(),
            layer_name: output.shell_layer_name.trim().to_owned(),
            prepared,
            layout,
            make_solids: output.shell_as_solid,
            make_surfaces: output.shell_as_surface,
            field_value: shell_field.is_some().then_some(output.shell_field_value),
        };
        let create_reports = output.create_reports;
        userspace_log!("{}", tr!("opt-run-started", name = scenario.name.clone(), cells = cells.to_string()));

        let fingerprint = scenario.fingerprint();
        // What the run reads, so an edit to it later makes the run stale.
        if let Some(key) = self.block_models.iter().find(|model| model.id == model_id).map(|model| run_inputs_key(model, &scenario)) {
            self.editor.optimization.run_inputs.insert(id, key);
        }
        let started = web_time::Instant::now();
        let progress = self.spawn_job_sharing_progress(
            tr!("opt-run-label", name = scenario.name.clone()),
            vec![JobKey::OptimizationRun(id), JobKey::BlockModel(model_id)],
            move |cancel, progress| {
                let outcome = optimization_run::run(input, cancel, progress)?;
                let triangulations = outcome
                    .meshes
                    .par_iter()
                    .map(|shell| {
                        let mesh = &shell.mesh;
                        let edges = mesh.edges.clone();
                        let kind = if shell.solid { TriSurfaceType::SolidClosed } else { TriSurfaceType::Surface };
                        build_generated_triangulation(shell.name.clone(), mesh.vertices.clone(), mesh.faces.clone(), kind, |_| edges).map(|built| ShellItem {
                            shell: shell.shell,
                            solid: shell.solid,
                            built,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let csv = create_reports.then(|| report::write_csv(&outcome.report)).transpose()?;
                Ok(FinishedRun { outcome, triangulations, csv })
            },
            move |app, result| app.finish_optimization_run(scenario, fingerprint, started, model_id, shell_field, result),
        );
        self.editor.optimization.runs.insert(id, RunState::Running { progress });
    }

    fn finish_optimization_run(
        &mut self,
        scenario: OptimizationScenario,
        fingerprint: u64,
        started: web_time::Instant,
        model_id: BlockModelId,
        shell_field: Option<String>,
        result: Result<FinishedRun>,
    ) {
        let id = scenario.id;
        match result {
            Ok(FinishedRun { mut outcome, triangulations, csv }) => {
                self.editor.optimization.runs.insert(id, RunState::Finished { fingerprint });
                let summaries = &outcome.shells.summaries;
                userspace_log!(
                    "{}",
                    tr!(
                        "opt-run-finished",
                        name = scenario.name.clone(),
                        count = summaries.len().to_string(),
                        seconds = format!("{:.1}", started.elapsed().as_secs_f64())
                    )
                );
                if outcome.blocks_with_default_angle > 0 {
                    userspace_warn!("{}", tr!("opt-run-default-angle", count = outcome.blocks_with_default_angle.to_string()));
                }
                if outcome.blocks_with_default_density > 0 {
                    userspace_warn!("{}", tr!("opt-run-no-density", count = outcome.blocks_with_default_density.to_string()));
                }
                // Each shell's pit at the base price, as the report has it.
                let report = &outcome.report;
                for (index, shell) in report.shells.iter().enumerate() {
                    let pit = report.bucket(Basis::Cumulative, index, None);
                    let (ore, waste) = report.ore_waste(Basis::Cumulative, index);
                    userspace_log!(
                        "{}",
                        tr!(
                            "opt-run-shell-summary",
                            shell = shell.number.to_string(),
                            factor = match shell.distance {
                                None => crate::model::optimization::format_factor(shell.factor),
                                Some(share) => format!("{}, {:.0}%", crate::model::optimization::format_factor(shell.factor), share * 100.0),
                            },
                            blocks = pit.blocks.to_string(),
                            tonnes = format!("{:.0}", pit.tonnes),
                            ore = format!("{ore:.0}"),
                            waste = format!("{waste:.0}"),
                            value = format!("{:.0}", pit.cash_flow())
                        )
                    );
                }
                if let Some(bytes) = csv {
                    self.write_optimization_report(&scenario, bytes);
                }
                // One seed for the shells' colours and the field's, so a shell
                // and its blocks share a colour.
                let seed = {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    (scenario.id, started.elapsed().as_nanos(), self.triangulations.len()).hash(&mut hasher);
                    hasher.finish()
                };
                self.publish_shells(
                    &scenario,
                    seed,
                    triangulations,
                    shell_field.zip(outcome.field.take()).map(|(field, values)| (model_id, field, values)),
                );
                self.editor.optimization.results.insert(
                    id,
                    Arc::new(RunResult {
                        report: Arc::new(outcome.report),
                        grid: outcome.grid,
                        shells: outcome.shells,
                        air: outcome.air,
                    }),
                );
                self.after_scenario_run(id, true);
            }
            Err(error) => {
                self.editor.optimization.runs.remove(&id);
                self.after_scenario_run(id, false);
                if crate::app::jobs::is_cancelled(&error) {
                    userspace_log!("{}", tr!("opt-run-cancelled", name = scenario.name.clone()));
                } else {
                    userspace_error!("{}", tr!("opt-run-failed", name = scenario.name.clone(), error = format!("{error:#}")));
                }
            }
        }
        self.start_queued_optimization_runs();
    }

    /// A run's shells into the project as one undo step: their
    /// triangulations, and `field` - the categorical field of a block model
    /// they are written into - when there is one. A block model moved out of
    /// memory since the run is read back first, and its field becomes an
    /// undo step of its own then, so a failed read cannot cost the shells.
    fn publish_shells(&mut self, scenario: &OptimizationScenario, seed: u64, triangulations: Vec<ShellItem>, field: Option<(BlockModelId, String, ShellField)>) {
        let (colors, mut commands) = self.shell_triangulation_commands(scenario, seed, triangulations);
        if let Some((model_id, field, values)) = field {
            let item = ItemRef::BlockModel(model_id);
            if self.project_item_state(item).is_some_and(|state| state.deferred.is_some()) {
                self.restore_items_for(vec![item], move |app| {
                    if let Some(command) = app.shell_field_command(model_id, &field, values, &colors, seed) {
                        app.execute_job_edit(command);
                    }
                });
            } else {
                commands.extend(self.shell_field_command(model_id, &field, values, &colors, seed));
            }
        }
        if let Some(command) = Command::step(commands) {
            self.execute_job_edit(command);
        }
        self.invalidate_geometry();
    }

    /// The commands putting the shells in as triangulations, each a random
    /// colour (a shell's solid and surface share one): solids in a collection
    /// named after the scenario and the layer name, surfaces in one with
    /// " surface" after that. Returns them with each shell's colour (1-based),
    /// kept from an updated item or newly given.
    fn shell_triangulation_commands(&mut self, scenario: &OptimizationScenario, seed: u64, triangulations: Vec<ShellItem>) -> (HashMap<usize, [f32; 4]>, Vec<Command>) {
        let mut colors = HashMap::new();
        if triangulations.is_empty() {
            return (colors, Vec::new());
        }
        let solids = format!("{} {}", scenario.name, scenario.output.shell_layer_name.trim()).trim().to_owned();
        let surfaces = format!("{solids} {}", tr!("opt-shell-surface-suffix"));
        // The collections it makes, and the shells it updates, adds and
        // removes.
        let mut commands = Vec::new();
        let mut folder = |app: &mut Self, name: &str| -> Option<FolderId> {
            let registry = &mut app.workspace.active_project_mut()?.project.folders;
            if let Some(id) = registry.by_name(SectionKind::Triangulations, name) {
                return Some(id);
            }
            if name.trim().is_empty() {
                return None;
            }
            let id = registry.allocate_id();
            commands.push(Command::AddFolder {
                section: SectionKind::Triangulations,
                folder: Folder { id, name: name.to_owned() },
            });
            Some(id)
        };
        // A collection only for a kind the run made, so none is left empty.
        let solid_folder = triangulations.iter().any(|item| item.solid).then(|| folder(self, &solids)).flatten();
        let surface_folder = triangulations.iter().any(|item| !item.solid).then(|| folder(self, &surfaces)).flatten();
        // A rerun updates the shells of the same name in place, keeping their
        // colours, and removes those it no longer makes, so each collection
        // always holds the latest run.
        let in_folders = |app: &Self| -> Vec<(TriangulationId, Option<FolderId>, String)> {
            app.triangulations
                .iter()
                .filter(|item| item.state.folder.is_some() && (item.state.folder == solid_folder || item.state.folder == surface_folder))
                .map(|item| (item.id, item.state.folder, item.name.clone()))
                .collect()
        };
        let mut stale = in_folders(self);
        let mut added = Vec::new();
        for ShellItem { shell, solid, built } in triangulations {
            let folder = if solid { solid_folder } else { surface_folder };
            if let Some(index) = stale.iter().position(|(_, existing, name)| *existing == folder && *name == built.name) {
                let (id, ..) = stale.swap_remove(index);
                if let Some(item) = self.triangulations.iter().find(|item| item.id == id) {
                    colors.entry(shell).or_insert(item.color);
                }
                commands.extend(self.replace_triangulation_command(id, built));
                continue;
            }
            let state = ProjectItemState::dirty(MemberKind::Triangulation, None)
                .with_section(SectionKind::natural_for(MemberKind::Triangulation))
                .with_folder(folder);
            let color = *colors.entry(shell).or_insert_with(|| shell_color(seed, shell));
            added.push(NewTriangulation { built, state, color });
        }
        let (_, adds) = self.add_triangulation_commands(added);
        commands.extend(adds);
        for (id, ..) in stale {
            commands.extend(self.remove_triangulation_commands(id));
        }
        (colors, commands)
    }

    /// Write a run's shells into categorical field `field` of block model
    /// `model_id` as an undo step, adding the field or overwriting it. A block
    /// model moved out of memory since the run is read back first.
    pub(super) fn write_shell_field(&mut self, model_id: BlockModelId, field: String, values: ShellField, colors: HashMap<usize, [f32; 4]>, seed: u64) {
        let item = ItemRef::BlockModel(model_id);
        if self.project_item_state(item).is_some_and(|state| state.deferred.is_some()) {
            self.restore_items_for(vec![item], move |app| {
                if let Some(command) = app.shell_field_command(model_id, &field, values, &colors, seed) {
                    app.execute_job_edit(command);
                }
            });
        } else if let Some(command) = self.shell_field_command(model_id, &field, values, &colors, seed) {
            self.execute_job_edit(command);
        }
        self.invalidate_geometry();
    }

    /// The command writing a run's shells into categorical field `field` of
    /// block model `model_id` (in memory), adding the field or overwriting it.
    /// Each category's colour: the one its name already had in the field (so a
    /// rerun, or a colour the user changed, stays), else its shell's
    /// triangulation colour, else a new random one.
    fn shell_field_command(&self, model_id: BlockModelId, field: &str, values: ShellField, shell_colors: &HashMap<usize, [f32; 4]>, seed: u64) -> Option<Command> {
        // The columns are shared, so the copy costs only the one it writes.
        let mut model = self.block_models.iter().find(|model| model.id == model_id)?.clone();
        let earlier: HashMap<String, [f32; 4]> = model
            .model
            .variable(field)
            .map(|variable| {
                let gradient = match model.color_transfers.get(field) {
                    Some(ColorTransferFunction::Category { gradient }) => gradient.clone(),
                    _ => variable.category_colors.clone(),
                };
                variable
                    .strings
                    .iter()
                    .filter_map(|(code, name)| gradient.get(code).map(|color| (name.clone(), *color)))
                    .collect()
            })
            .unwrap_or_default();
        let colors: BTreeMap<u32, [f32; 4]> = values
            .categories
            .iter()
            .map(|(&code, name)| {
                let shell = code as usize;
                let color = earlier.get(name).or_else(|| shell_colors.get(&shell)).copied().unwrap_or_else(|| shell_color(seed, shell));
                (code, color)
            })
            .collect();
        let count = values.categories.len();
        if let Err(error) = model.model.set_category_column(
            field,
            std::sync::Arc::new(crate::model::formats::block_column::BlockColumn::from_values(&values.codes)),
            values.categories,
            colors.clone(),
        ) {
            userspace_error!(
                "{}",
                tr!("opt-run-field-failed", field = field.to_owned(), model = model.name.clone(), error = error.to_string())
            );
            return None;
        }
        model.color_transfers.insert(field.to_owned(), ColorTransferFunction::Category { gradient: colors });
        if model.active_color_variable.as_deref() == Some(field) {
            model.clear_active_values_cache();
        }
        userspace_log!(
            "{}",
            tr!("opt-run-field-written", field = field.to_owned(), model = model.name.clone(), count = count.to_string())
        );
        Some(Command::ReplaceItem {
            item: ItemRef::BlockModel(model_id),
            other: Some(OpenItem::BlockModel(Box::new(model))),
        })
    }
}

impl<'a> App<'a> {
    /// Write a run's report: on the desktop into `<reports folder>/<scenario>/`,
    /// replacing only the report file (the folder and anything else in it are
    /// left alone); in the browser, as a download.
    fn write_optimization_report(&mut self, scenario: &OptimizationScenario, bytes: Vec<u8>) {
        self.write_scenario_report_file(scenario, report::FILE_NAME, bytes);
    }

    /// Write report `file_name` of `scenario` (its own, or one of its
    /// schedules'): on the desktop into `<reports folder>/<scenario>/`,
    /// replacing only that file; in the browser, as a download.
    pub(super) fn write_scenario_report_file(&mut self, scenario: &OptimizationScenario, file_name: &str, bytes: Vec<u8>) {
        #[cfg(target_arch = "wasm32")]
        Self::trigger_browser_download(format!("{}_{}", folder_name(&scenario.name), file_name), bytes, "text/csv", tr!("err-file-desc-opt-report"));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let folder = std::path::Path::new(scenario.output.reports_folder.trim()).join(folder_name(&scenario.name));
            let path = folder.join(file_name);
            let written = std::fs::create_dir_all(&folder)
                .map_err(anyhow::Error::from)
                .and_then(|()| crate::model::atomic_file::write_atomic(&path, |file| Ok(std::io::Write::write_all(file, &bytes)?)));
            match written {
                Ok(()) => userspace_log!("{}", tr!("opt-run-report-written", path = path.display().to_string())),
                Err(error) => userspace_error!("{}", tr!("opt-run-report-failed", path = path.display().to_string(), error = format!("{error:#}"))),
            }
        }
    }
}

impl<'a> App<'a> {
    /// Save the report the Results window shows as CSV: a file the user
    /// chooses, or a download in the browser.
    pub(crate) fn export_optimization_report(&mut self) {
        let Some((name, report)) = self.editor.optimization.results_report() else {
            return;
        };
        let bytes = match report::write_csv(&report) {
            Ok(bytes) => bytes,
            Err(error) => {
                userspace_error!("{}", tr!("opt-results-export-failed", error = format!("{error:#}")));
                return;
            }
        };
        let file_name = format!("{}_{}", folder_name(&name), report::FILE_NAME);
        #[cfg(target_arch = "wasm32")]
        Self::trigger_browser_download(file_name, bytes, "text/csv", tr!("err-file-desc-opt-report"));
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let handle = rfd::AsyncFileDialog::new().add_filter("CSV", &["csv"]).set_file_name(file_name).save_file().await?;
            Some(FileDialogAction::ExportOptimizationReport(handle.path().to_owned(), bytes))
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn write_optimization_report_export(&mut self, mut path: std::path::PathBuf, bytes: Vec<u8>) -> Result<()> {
        if path.extension().is_none() {
            path.set_extension("csv");
        }
        crate::model::atomic_file::write_atomic(&path, |file| Ok(std::io::Write::write_all(file, &bytes)?))
            .map_err(|error| anyhow::anyhow!("{}", tr!("opt-results-export-failed", error = format!("{error:#}"))))?;
        userspace_log!("{}", tr!("opt-results-exported", path = path.display().to_string()));
        Ok(())
    }

    /// Ask for a report CSV and show it in the Results window.
    pub(crate) fn open_optimization_report(&mut self) {
        #[cfg(target_arch = "wasm32")]
        self.spawn_file_dialog(async {
            let handle = rfd::AsyncFileDialog::new().add_filter("CSV", &["csv"]).pick_file().await?;
            Some(FileDialogAction::WebOpenOptimizationReport(crate::model::input::read_browser_handle(handle).await))
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async {
            let handle = rfd::AsyncFileDialog::new().add_filter("CSV", &["csv"]).pick_file().await?;
            Some(FileDialogAction::OpenOptimizationReport(handle.path().to_owned()))
        });
    }

    /// Show the report in `bytes`, read from the file `name`, in the Results window.
    pub(crate) fn show_optimization_report_file(&mut self, name: String, bytes: &[u8]) -> Result<()> {
        // Its column choices are saved with the scenarios.
        self.ensure_optimization_scenarios_loaded();
        let report = report::read_csv(bytes).map_err(|error| anyhow::anyhow!("{}", tr!("opt-results-open-failed", name = name.clone(), error = format!("{error:#}"))))?;
        userspace_log!("{}", tr!("opt-results-opened", name = name.clone(), count = report.shells.len().to_string()));
        self.editor.optimization.results_view = Some(ResultsView::new(ResultsSource::File { name, report: Arc::new(report) }));
        Ok(())
    }
}

/// The columns of `model` that `scenario` reads, by name, sorted.
fn input_columns(
    model: &crate::model::block_model::OpenBlockModel,
    scenario: &OptimizationScenario,
) -> Vec<(String, Option<Arc<crate::model::formats::block_column::BlockColumn>>)> {
    let mut names: Vec<&str> = scenario.used_fields().into_iter().filter(|name| !name.is_empty()).collect();
    names.sort_unstable();
    names.into_iter().map(|name| (name.to_owned(), model.model.shared_numeric_values(name))).collect()
}

fn column_addresses(columns: &[(String, Option<Arc<crate::model::formats::block_column::BlockColumn>>)]) -> Vec<(String, usize)> {
    columns
        .iter()
        .map(|(name, values)| (name.clone(), values.as_ref().map_or(0, |values| Arc::as_ptr(values) as usize)))
        .collect()
}

fn columns_hash(columns: &[(String, Option<Arc<crate::model::formats::block_column::BlockColumn>>)]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (name, values) in columns {
        name.hash(&mut hasher);
        if let Some(values) = values {
            values.len().hash(&mut hasher);
            for value in values.iter() {
                value.to_bits().hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

fn run_inputs_key(model: &crate::model::block_model::OpenBlockModel, scenario: &OptimizationScenario) -> RunInputsKey {
    let columns = input_columns(model, scenario);
    RunInputsKey {
        model: model.id,
        columns: column_addresses(&columns),
        hash: columns_hash(&columns),
    }
}

/// A copied scenario's shell prefix: `<prefix>-copy`, numbered if taken.
fn copy_prefix(scenarios: &[OptimizationScenario], prefix: &str) -> String {
    copy_name(scenarios.iter().map(|scenario| scenario.output.shell_layer_name.as_str()), prefix, "-", "copy")
}

/// A copied scenario's name: `<name> copy`, then `<name> copy_2`... (the
/// word translated); a copy of a copy counts up.
fn scenario_copy_name(scenarios: &[OptimizationScenario], name: &str) -> String {
    copy_name(scenarios.iter().map(|scenario| scenario.name.as_str()), name, " ", &tr!("opt-copy-suffix"))
}

/// A scenario name made safe as a folder or file name: characters no file
/// system takes become `_`, and invisible direction marks (pasted names often
/// carry them) are dropped.
pub(super) fn folder_name(name: &str) -> String {
    let safe: String = name
        .trim()
        .chars()
        .filter(|character| !matches!(character, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'))
        .map(|character| {
            if matches!(character, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || character.is_control() {
                '_'
            } else {
                character
            }
        })
        .collect();
    let safe = safe.trim_matches(|character: char| character == '.' || character.is_whitespace()).to_owned();
    if safe.is_empty() { "scenario".to_owned() } else { safe }
}

/// A random, easily told apart colour for a shell: hues a golden angle apart
/// from a random start, at a calm saturation.
pub(super) fn shell_color(seed: u64, shell: usize) -> [f32; 4] {
    let hue = ((seed % 360) as f32 / 360.0 + shell as f32 * 0.618_034).fract();
    let (saturation, value) = (0.55, 0.85);
    let sector = hue * 6.0;
    let chroma = value * saturation;
    let x = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (r, g, b) = match sector as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let base = value - chroma;
    [r + base, g + base, b + base, 1.0]
}
