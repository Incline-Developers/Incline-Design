#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    task::{Context as TaskContext, Poll, Waker},
};

use anyhow::{Context, Result};
use rfd::AsyncFileDialog;

#[cfg(not(target_arch = "wasm32"))]
trait FileHandleExt {
    fn into_path(self) -> PathBuf;
}

#[cfg(not(target_arch = "wasm32"))]
impl FileHandleExt for rfd::FileHandle {
    fn into_path(self) -> PathBuf {
        self.path().to_owned()
    }
}

#[cfg(not(target_arch = "wasm32"))]
use crate::{
    app::file_name,
    model::{Layer, Object},
};
use crate::{
    app::{App, commands::omf::ViewOnOpen},
    i18n::tr,
    model::{
        LayerId,
        block_model::BlockModelId,
        drill_hole::DrillHoleId,
        formats::{self, MeshFormat},
        project::{self, OpenProject},
        triangulation::TriangulationId,
    },
    ui::state::DataMenu,
    userspace_log, userspace_warn,
};

/// Whether Save still has work to do for a project browser storage has never
/// held a copy of.
///
/// A project opened, imported or restored in the browser starts out identical to
/// the bytes it came from, so "has unsaved changes" is false - but on desktop
/// those bytes are a file that stays put, and in the browser they are nowhere
/// at all until a record exists. Without this, saving an opened project writes
/// nothing and the project is gone on the next reload.
///
/// The project the application starts on is the same case on desktop: it is
/// clean, because nothing has been drawn in it yet, and it is also nowhere,
/// because it has no path. Save has to reach it so the destination chooser can
/// appear.
fn project_needs_first_save(project: &OpenProject) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        !matches!(project.persistence, crate::model::project::ProjectPersistence::BrowserRecord(_))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        project.path.is_none()
    }
}

/// Write a recovery copy of the dirty project into `recovery_dir`, returning
/// success or failure details. Used during fatal shutdown, when the normal
/// guarded exit flow (confirmation dialogs, Save As) is no longer available.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct RecoveryReport {
    pub(crate) written: Vec<PathBuf>,
    pub(crate) failures: Vec<String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_recovery_copy(snapshot: formats::omf::ProjectSnapshot, runtime_id: u32, recovery_dir: &Path) -> Result<RecoveryReport> {
    std::fs::create_dir_all(recovery_dir).with_context(|| tr!("err-file-create-folder", path = recovery_dir.display().to_string()))?;
    let mut written = Vec::new();
    let mut failures = Vec::new();
    let stem = snapshot.name.trim_end_matches(".omf").to_owned();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let path = recovery_dir.join(format!("{stem}-{timestamp}-{runtime_id}.recovery.omf"));
    let progress = crate::model::progress::Progress::new();
    match formats::omf::write_path(snapshot, &path, &progress.phase(0.0, 1.0)) {
        Ok(()) => written.push(path),
        Err(error) => failures.push(tr!(
            "err-file-recovery-failure",
            stem = stem.to_string(),
            path = path.display().to_string(),
            error = format!("{error:#}")
        )),
    }
    Ok(RecoveryReport { written, failures })
}

fn mesh_format_name_and_extension(format: MeshFormat) -> (&'static str, &'static str) {
    match format {
        MeshFormat::Obj => ("Wavefront OBJ", "obj"),
        MeshFormat::Stl => ("STL", "stl"),
        MeshFormat::Ply => ("PLY", "ply"),
    }
}

#[cfg(target_arch = "wasm32")]
fn mesh_format_mime_type(format: MeshFormat) -> &'static str {
    match format {
        MeshFormat::Obj => "text/plain",
        MeshFormat::Stl => "model/stl",
        MeshFormat::Ply => "application/octet-stream",
    }
}

/// The name a drillhole dataset's exported files are built on: its own name
/// without the collar table's suffix it was imported under. An imported
/// name is a file stem, so a dot in it is part of the name, not an extension.
fn drill_hole_export_stem(name: &str) -> String {
    let name = name.trim_end_matches("_collars");
    if name.trim().is_empty() { "drillholes" } else { name }.to_owned()
}

/// Where the corrections file goes beside a worksheet written to `worksheet`:
/// the same folder, the worksheet's file stem less one trailing `_worksheet`,
/// then `_corrections.csv`. Never the worksheet's own path.
#[cfg(not(target_arch = "wasm32"))]
fn corrections_path_beside(worksheet: &Path) -> PathBuf {
    let stem = worksheet.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
    let stem = stem.strip_suffix("_worksheet").unwrap_or(stem);
    worksheet.with_file_name(format!("{stem}_corrections.csv"))
}

/// Result of a background file-dialog. Each variant carries the path(s) chosen
/// along with whatever IDs or indices are needed to act on them.
#[derive(Debug)]
// On wasm the native variants are compiled out, leaving only the `Web`-prefixed ones.
pub(crate) enum FileDialogAction {
    /// A measured pairs file for the open thickness points dialog, or why it
    /// could not be read.
    ThicknessPairs(std::result::Result<crate::ui::state::PairsFile, String>),
    /// Start a new, never-saved project. It carries no path, or browser
    /// record, until the first Save asks for one.
    NewProject,
    #[cfg(not(target_arch = "wasm32"))]
    OpenProject(Vec<PathBuf>),
    #[cfg(not(target_arch = "wasm32"))]
    SwitchProject(PathBuf),
    #[cfg(target_arch = "wasm32")]
    WebOpenProject(Vec<std::result::Result<crate::model::input::InputFile, String>>),
    #[cfg(target_arch = "wasm32")]
    WebStoredProject(crate::model::project::ProjectId),
    /// Import DXF files into the active project.
    #[cfg(not(target_arch = "wasm32"))]
    ImportDxfInto { paths: Vec<PathBuf>, as_roads: bool },
    #[cfg(not(target_arch = "wasm32"))]
    ImportTriangulation(Vec<PathBuf>),
    #[cfg(not(target_arch = "wasm32"))]
    ImportPointCloud(Vec<PathBuf>),
    #[cfg(not(target_arch = "wasm32"))]
    ImportRaster(Vec<PathBuf>),
    #[cfg(not(target_arch = "wasm32"))]
    SetImportSourcePaths { kind: DataMenu, paths: Vec<PathBuf> },
    /// Link the geophysics CSVs at `paths` to a drillhole dataset.
    #[cfg(not(target_arch = "wasm32"))]
    LinkGeophysics { dataset: DrillHoleId, paths: Vec<PathBuf> },
    /// Link picked geophysics CSVs to a drillhole dataset, or give a saved
    /// link its files again this session.
    #[cfg(target_arch = "wasm32")]
    WebLinkGeophysics { dataset: DrillHoleId, files: Vec<web_sys::File> },
    #[cfg(target_arch = "wasm32")]
    WebSetImportSourceFiles {
        kind: DataMenu,
        files: Vec<std::result::Result<crate::model::input::InputFile, String>>,
        /// A drillhole CSV bundle's picked files whose heads read; empty
        /// for any other kind, which is read whole.
        picked_files: Vec<web_sys::File>,
    },
    /// Export a layer from the project that owned it when the chooser opened.
    #[cfg(not(target_arch = "wasm32"))]
    ExportLayerDxf { project_runtime_id: u32, layer: LayerId, path: PathBuf },
    /// Export the project selected when the chooser opened to DXF.
    #[cfg(not(target_arch = "wasm32"))]
    ExportProjectDxf { project_runtime_id: u32, path: PathBuf },
    /// Write the Optimization scenarios to the file the user chose.
    #[cfg(not(target_arch = "wasm32"))]
    ExportOptimizationScenarios(PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    ImportOptimizationScenarios(PathBuf),
    #[cfg(target_arch = "wasm32")]
    WebImportOptimizationScenarios(std::result::Result<crate::model::input::InputFile, String>),
    /// The folder chosen for the open scenario's reports.
    #[cfg(not(target_arch = "wasm32"))]
    OptimizationReportsFolder(PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    ExportOptimizationReport(PathBuf, Vec<u8>),
    #[cfg(not(target_arch = "wasm32"))]
    OpenOptimizationReport(PathBuf),
    #[cfg(target_arch = "wasm32")]
    WebOpenOptimizationReport(std::result::Result<crate::model::input::InputFile, String>),
    /// The schedule's periods file goes here, its pits file beside it.
    #[cfg(not(target_arch = "wasm32"))]
    ExportNpvScheduleReport { path: PathBuf, periods: Vec<u8>, pits: Vec<u8> },
    #[cfg(not(target_arch = "wasm32"))]
    OpenNpvScheduleReport(PathBuf),
    #[cfg(target_arch = "wasm32")]
    WebOpenScheduleReport(std::result::Result<crate::model::input::InputFile, String>),
    #[cfg(not(target_arch = "wasm32"))]
    ExportHaulRoads { project: Box<crate::model::project::ProjectFile>, path: PathBuf },
    #[cfg(not(target_arch = "wasm32"))]
    ExportOmf { snapshot: Box<formats::omf::ProjectSnapshot>, path: PathBuf },
    #[cfg(not(target_arch = "wasm32"))]
    ExportTriangulation { id: TriangulationId, path: PathBuf },
    /// Write a schedule report, built when it was asked for, to `path`.
    #[cfg(not(target_arch = "wasm32"))]
    ExportScheduleReport { path: PathBuf, text: String },
    #[cfg(not(target_arch = "wasm32"))]
    ExportBlockModelCsv { id: BlockModelId, path: PathBuf },
    #[cfg(not(target_arch = "wasm32"))]
    ExportDrillHoleCsv { id: DrillHoleId, path: PathBuf },
    #[cfg(not(target_arch = "wasm32"))]
    ExportCorrectionsWorksheet { id: DrillHoleId, path: PathBuf },
    /// Save one open project under a new path.
    #[cfg(not(target_arch = "wasm32"))]
    SaveProjectAs { project_runtime_id: u32, path: PathBuf },
    /// Reference the OMF file at this path, from Preferences > Data.
    #[cfg(not(target_arch = "wasm32"))]
    AddDataReference(PathBuf),
    /// Export the main viewport to a PNG image.
    #[cfg(not(target_arch = "wasm32"))]
    ExportViewportImage(PathBuf),
    /// Record Animate into this video file.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ExportVideo(PathBuf, crate::ui::state::VideoExportRequest),
    #[cfg(target_arch = "wasm32")]
    WebDownloadDxf {
        project_runtime_id: u32,
        layer: Option<LayerId>,
        file_name: String,
    },
    #[cfg(target_arch = "wasm32")]
    WebDownloadTriangulation {
        id: TriangulationId,
        format: MeshFormat,
        file_name: String,
        close_after: bool,
    },
    #[cfg(target_arch = "wasm32")]
    WebDownloadBlockModelCsv { id: BlockModelId, file_name: String, close_after: bool },
    #[cfg(target_arch = "wasm32")]
    WebDownloadDrillHoleCsv { id: DrillHoleId, stem: String },
    #[cfg(target_arch = "wasm32")]
    WebDownloadCorrectionsWorksheet { id: DrillHoleId, stem: String },
    #[cfg(target_arch = "wasm32")]
    WebViewportImage(String),
}

pub(crate) struct PendingFileDialog {
    future: Pin<Box<dyn Future<Output = Option<FileDialogAction>>>>,
    console_report: Option<crate::logging::ConsoleReportHandle>,
}

/// A durable asset save/export running on a background thread. The worker
/// reports progress through the shared counter its ticket registered (shown in
/// the status bar) and delivers the final outcome over `result_rx`, which
/// `poll_saves` drains each frame.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PendingSave {
    ticket: crate::app::BackgroundTaskTicket,
    console_report: Option<crate::logging::ConsoleReportHandle>,
    kind: PendingSaveKind,
    path: PathBuf,
    result_rx: mpsc::Receiver<Result<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
enum PendingSaveKind {
    /// Export a copy: leave the open triangulation's metadata unchanged.
    Export {
        name: String,
    },
    /// project snapshot written independently of subsequent in-memory edits.
    Project {
        runtime_id: u32,
        snapshot_hash: u64,
        snapshot_layer_hashes: std::collections::HashMap<u64, u64>,
        asset_token: Box<crate::model::project::SaveToken>,
        /// Close once this write finishes. Set when a close request arrives
        /// after the worker has already started and can no longer be stopped.
        close_after: bool,
        /// Original metadata name when this write came from Save As.
        save_as_previous_name: Option<String>,
    },
    DxfExport {
        description: String,
    },
}

#[cfg(target_arch = "wasm32")]
pub(crate) enum PendingSave {}

/// Status-bar label for a save. Only the file name is shown: the bar is a
/// fixed width and a full path pushes the part that identifies the file
/// (its name) out of view.
#[cfg(not(target_arch = "wasm32"))]
fn save_label(kind: &PendingSaveKind, path: &Path) -> String {
    let name = file_name(path);
    match kind {
        PendingSaveKind::Export { .. } => tr!("err-file-label-exporting", name = name.to_string()),
        PendingSaveKind::Project { .. } => tr!("err-file-label-saving", name = name.to_string()),
        PendingSaveKind::DxfExport { .. } => tr!("err-file-label-exporting", name = name.to_string()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
type LayerSnapshot = (usize, Layer, Vec<(usize, Object)>);

/// Whether the project moved on while a layer-reload job (discard changes)
/// was running in the background.
///
/// Checking `document.revision()` alone misses folder commands: `AddFolder`,
/// `RenameFolder` and `DeleteFolder` only advance `OpenProject::content`'s
/// epoch, never the document revision, so both must be compared.
#[cfg(not(target_arch = "wasm32"))]
fn reload_is_stale(document_revision: u64, content_epoch: u64, project: &project::OpenProject) -> bool {
    project.project.document.revision() != document_revision || project.content.epoch() != content_epoch
}

/// Map a reloaded layer's folder membership from the file onto the live
/// folder registry, by name, creating nothing.
///
/// The live registry is authoritative for which folders currently exist:
/// merging the file's list into it would resurrect a folder the user
/// deleted since the last save. A file-only folder is omitted, so its
/// members land at the section root instead of being resurrected.
#[cfg(not(target_arch = "wasm32"))]
fn reloaded_folder_map(live: &crate::model::FolderRegistry, from_file: &crate::model::FolderRegistry) -> std::collections::HashMap<crate::model::FolderId, crate::model::FolderId> {
    from_file
        .folders(crate::model::SectionKind::Designs)
        .iter()
        .filter_map(|folder| live.by_name(crate::model::SectionKind::Designs, &folder.name).map(|live_id| (folder.id, live_id)))
        .collect()
}

/// Whether `live`'s folder names, per section, differ from what `from_file`
/// records. `open_project` marks a reload saved against whichever registry
/// it gets, so a live-only difference must be re-flagged as unsaved.
#[cfg(not(target_arch = "wasm32"))]
fn folders_diverge_from_file(live: &crate::model::FolderRegistry, from_file: &crate::model::FolderRegistry) -> bool {
    crate::model::SectionKind::ALL.into_iter().any(|section| live.names(section) != from_file.names(section))
}

impl<'a> App<'a> {
    /// Restore matching unloaded layers before merging into them, so incoming
    /// objects cannot shadow or bypass a layer's backed payload.
    fn apply_dxf_imports(&mut self, runtime_id: u32, parsed: Vec<(String, crate::model::Document)>, as_roads: bool) {
        let Some(index) = self.workspace.project_index_for_runtime_id(runtime_id) else {
            return;
        };
        if as_roads {
            self.apply_dxf_as_roads(runtime_id, index, &parsed);
            return;
        }
        let document = &self.workspace.projects[index].project.document;
        let needed: Vec<_> = parsed
            .iter()
            .flat_map(|(_, imported)| imported.layers())
            .filter_map(|layer| document.layer_id_by_name(&layer.name))
            .filter(|id| document.deferred_layers.contains_key(id))
            .collect();
        if !needed.is_empty() {
            self.restore_layers_for(needed, move |app| app.apply_dxf_imports(runtime_id, parsed, as_roads));
            return;
        }
        let project = &mut self.workspace.projects[index];
        let existing: std::collections::HashSet<_> = project.project.document.layers().iter().map(|layer| layer.id).collect();
        let mut total = 0;
        // DXF carries no folders of its own, so every incoming layer lands at
        // the section root, matching an empty membership map.
        let no_folders = std::collections::HashMap::new();
        for (name, document) in parsed {
            let added = project::merge_document(&mut project.project.document, &document, &no_folders);
            total += added;
            userspace_log!("{}", tr!("cmd-file-imported-added-object-s-from", added = added.to_string(), name = name.to_string()));
        }
        if let Some(layer) = project.project.document.layers().iter().find(|layer| layer.loaded && !existing.contains(&layer.id)) {
            self.editor.active_layer = Some(layer.id);
        }
        self.evict_unloaded_layers();
        self.invalidate_geometry();
        self.fit_view_to_extents();
        userspace_log!("{}", tr!("cmd-file-imported-total-dxf-object-s", total = total.to_string()));
    }

    /// Haulage's own DXF import: each polyline becomes a road, in one undoable
    /// edit, and nothing joins the design layers. A road already there along
    /// the same points is left alone, so importing a file twice adds nothing.
    fn apply_dxf_as_roads(&mut self, runtime_id: u32, index: usize, parsed: &[(String, crate::model::Document)]) {
        let Some(before) = self.workspace.projects.get(index).map(|project| project.project.document.haulage().clone()) else {
            return;
        };
        let polylines: Vec<_> = parsed
            .iter()
            .flat_map(|(_, document)| document.objects())
            .filter_map(|object| match object {
                crate::model::Object::Polyline { verts, closed, .. } => {
                    let mut points = crate::model::geometry::tessellate_polyline_bulges(verts, *closed);
                    if *closed && let Some(&first) = points.first() {
                        points.push(first);
                    }
                    Some(points)
                }
                _ => None,
            })
            .collect();
        let total = polylines.len();
        let fresh: Vec<_> = polylines.into_iter().filter(|points| !super::haulage::road_already_there(&before, points)).collect();
        let added = fresh.len();
        if added == 0 {
            userspace_log!("{}", tr!("haul-import-nothing", total = total));
            return;
        }
        let mut after = before.clone();
        let strings = super::haulage::name_road_strings(&after, fresh);
        match after.convert(&strings).and_then(|()| after.validate()) {
            Ok(()) => self.execute_edit_for(
                runtime_id,
                crate::model::Command::SetHaulNetwork {
                    before: Box::new(before),
                    after: Box::new(after),
                },
            ),
            Err(error) => {
                userspace_warn!("{error:#}");
                return;
            }
        }
        let skipped = total - added;
        userspace_log!("{}", tr!("haul-import-done", added = added, skipped = skipped));
        self.invalidate_geometry();
    }

    /// Register an async file dialog that was created on the main thread. The
    /// app polls completion in `poll_file_dialogs`.
    pub(crate) fn spawn_file_dialog<F>(&mut self, future: F)
    where
        F: Future<Output = Option<FileDialogAction>> + 'static,
    {
        self.pending_file_dialogs.push(PendingFileDialog {
            future: Box::pin(future),
            console_report: crate::logging::retain_current_report(),
        });
    }

    /// Drain completed file-dialog futures and execute each resolved action.
    /// Called every frame from `about_to_wait`.
    pub(crate) fn poll_file_dialogs(&mut self) {
        let mut resolved: Vec<(Option<FileDialogAction>, Option<crate::logging::ConsoleReportHandle>)> = Vec::new();
        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);
        self.pending_file_dialogs.retain_mut(|pending| match pending.future.as_mut().poll(&mut cx) {
            Poll::Ready(action) => {
                resolved.push((action, pending.console_report.take()));
                false
            }
            Poll::Pending => true,
        });
        if resolved.iter().any(|(action, _)| action.is_none()) {
            if self.exit_after_pending_saves {
                self.cancel_exit_request();
            }
            // A cancelled Save As also cancels a close waiting on it.
            self.cancel_close_project();
        }
        for (action, report) in resolved {
            self.redraw_requested = true;
            if let Some(action) = action {
                let execute = || {
                    if let Err(err) = self.execute_file_dialog_action(action) {
                        let msg = format!("{err:#}");
                        userspace_warn!("{}", tr!("cmd-file-dialog-action-failed", msg = msg.to_string()));
                        if self.exit_after_pending_saves {
                            self.cancel_exit_request();
                        }
                    }
                };
                if let Some(report) = report.as_ref() {
                    report.scope(execute);
                } else {
                    execute();
                }
                drop(report);
            } else if let Some(report) = report {
                report.cancel();
            } else {
                if self.exit_after_pending_saves {
                    self.cancel_exit_request();
                }
            }
        }
        self.try_finish_deferred_exit();
    }

    /// Open a project the operating system handed over: a file double-clicked
    /// in the file manager, given on the command line, or (on macOS) sent to
    /// the running application. Unsaved work in the open project is asked
    /// about first, as any switch asks. The welcome splash is skipped, since
    /// the project is what the person asked for.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_project_from_system(&mut self, path: PathBuf) {
        self.startup_dialog_dismissed = true;
        self.redraw_requested = true;
        if !path.is_file() {
            userspace_warn!(
                "{}",
                tr!(
                    "cmd-file-could-not-open-path-error",
                    path = path.display().to_string(),
                    error = std::io::Error::from(std::io::ErrorKind::NotFound).to_string()
                )
            );
            return;
        }
        // Relative to where it was launched from, as a shell gives it.
        let path = std::path::absolute(&path).unwrap_or(path);
        if let Err(error) = self.activate_tracked_project(path) {
            userspace_warn!("{error:#}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_open_project_path(&mut self, path: PathBuf, status_label: String) -> Result<()> {
        if self.save_path_is_pending(&path) {
            return Ok(());
        }
        self.pending_project_open_paths.insert(path.clone());
        let reserved_path = path.clone();
        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| {
            if cancel.is_cancelled() {
                anyhow::bail!(crate::app::jobs::Cancelled);
            }
            progress.set_fraction(0.0);
            let source_name = file_name(&path);
            let bundle = formats::omf::from_path(&source_name, &path, &progress.phase(0.0, 1.0))?;
            Ok((path, source_name, bundle))
        };
        let apply = move |app: &mut App, result: Result<(PathBuf, String, formats::omf::ImportBundle)>| {
            app.pending_project_open_paths.remove(&reserved_path);
            match result {
                Ok((path, source_name, bundle)) => app.apply_opened_omf_bundle(Some(path), source_name, bundle, ViewOnOpen::Fit),
                Err(error) => userspace_warn!(
                    "{}",
                    tr!(
                        "cmd-file-could-not-open-path-error",
                        path = reserved_path.display().to_string(),
                        error = format!("{error:#}")
                    )
                ),
            }
        };
        self.spawn_job_reporting_progress(status_label, vec![crate::app::jobs::JobKey::Anonymous], compute, apply);
        Ok(())
    }

    pub(crate) fn execute_file_dialog_action(&mut self, action: FileDialogAction) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        let replaces_project = matches!(
            &action,
            FileDialogAction::NewProject | FileDialogAction::OpenProject(_) | FileDialogAction::SwitchProject(_)
        );
        #[cfg(target_arch = "wasm32")]
        let replaces_project = matches!(
            &action,
            FileDialogAction::NewProject | FileDialogAction::WebOpenProject(_) | FileDialogAction::WebStoredProject(_)
        );
        #[cfg(target_arch = "wasm32")]
        if replaces_project && !self.browser_project_loads_pending.is_empty() {
            anyhow::bail!(tr!("err-file-wait-switch"));
        }
        if replaces_project && !self.project_replacement_bypass && self.has_unsaved_changes_for_exit() {
            self.pending_project_replacement = Some(action);
            self.editor.replace_project_confirm_open = true;
            self.redraw_requested = true;
            return Ok(());
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let FileDialogAction::SaveProjectAs { project_runtime_id, .. } = &action
            && self
                .workspace
                .project_index_for_runtime_id(*project_runtime_id)
                .and_then(|index| self.workspace.projects.get(index))
                .is_some_and(|project| !project.lossy_save_warnings.is_empty() && !project.lossy_save_confirmed)
        {
            self.pending_lossy_save_as = Some(action);
            self.editor.lossy_save_confirm_open = true;
            self.redraw_requested = true;
            return Ok(());
        }
        self.project_replacement_bypass = false;
        match action {
            FileDialogAction::ThicknessPairs(file) => {
                self.set_thickness_pairs(file);
                Ok(())
            }
            FileDialogAction::NewProject => {
                self.start_untitled_project()?;
                userspace_log!("{}", tr!("cmd-file-created-new-project"));
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::OpenProject(paths) => {
                let Some(path) = paths.into_iter().next() else {
                    return Ok(());
                };
                self.start_open_project_path(path, tr!("err-file-opening-project"))
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::SwitchProject(path) => self.start_open_project_path(path, tr!("cmd-file-switching-project")),
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebOpenProject(files) => {
                let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| {
                    if cancel.is_cancelled() {
                        anyhow::bail!(crate::app::jobs::Cancelled);
                    }
                    let file = files.into_iter().next().with_context(|| tr!("err-file-no-omf-selected"))?.map_err(anyhow::Error::msg)?;
                    let name = file.source.name;
                    let bundle = formats::omf::from_bytes(&name, file.bytes, &progress.phase(0.0, 1.0))?;
                    Ok((name, bundle))
                };
                let apply = |app: &mut App, result: Result<(String, formats::omf::ImportBundle)>| match result {
                    Ok((name, bundle)) => app.apply_opened_omf_bundle(None, name, bundle, ViewOnOpen::Fit),
                    Err(error) => {
                        userspace_warn!("{}", tr!("cmd-file-could-not-open-browser-project", error = format!("{error:#}")));
                    }
                };
                self.spawn_job_reporting_progress(tr!("err-file-opening-browser-project"), vec![crate::app::jobs::JobKey::Anonymous], compute, apply);
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebStoredProject(project_id) => {
                if self.workspace.active_project().is_some_and(|project| project.id == project_id) {
                    return Ok(());
                }
                let proxy = self.web_event_loop_proxy.clone().with_context(|| tr!("err-file-browser-loop-unavailable"))?;
                if !self.browser_project_loads_pending.insert(project_id) {
                    return Ok(());
                }
                let (ticket, _progress) = self.begin_reported_task(tr!("cmd-file-switching-project"));
                wasm_bindgen_futures::spawn_local(async move {
                    let result = crate::app::web_storage::load_project(project_id).await;
                    let _ = proxy.send_event(crate::app::AppEvent::BrowserProjectLoaded { project_id, ticket, result });
                });
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ImportDxfInto { paths, as_roads } => {
                let project = self.workspace.active_project().with_context(|| tr!("err-file-no-active-project-import"))?;
                let runtime_id = project.runtime_id;
                let document_revision = project.project.document.revision();
                let compute = move |cancel: &crate::app::jobs::CancelFlag| {
                    let mut parsed = Vec::with_capacity(paths.len());
                    for path in paths {
                        if cancel.is_cancelled() {
                            anyhow::bail!(crate::app::jobs::Cancelled);
                        }
                        let document = formats::dxf::read_document(&path)?;
                        parsed.push((path, document));
                    }
                    Ok(parsed)
                };
                let apply = move |app: &mut App, result: Result<Vec<(PathBuf, crate::model::Document)>>| {
                    let parsed = match result {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            userspace_warn!("{}", tr!("cmd-file-dxf-import-failed-error", error = format!("{error:#}")));
                            return;
                        }
                    };
                    app.apply_dxf_imports(
                        runtime_id,
                        parsed.into_iter().map(|(path, document)| (path.display().to_string(), document)).collect(),
                        as_roads,
                    );
                };
                self.spawn_job(
                    tr!("cmd-file-parsing-dxf-import"),
                    vec![crate::app::jobs::JobKey::Project { runtime_id, document_revision }],
                    compute,
                    apply,
                );
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ImportTriangulation(paths) => {
                let count = paths.len();
                for path in &paths {
                    self.open_triangulation_path(path)?;
                }
                userspace_log!("{}", tr!("cmd-file-queued-count-triangulation-file-s", count = count.to_string()));
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ImportPointCloud(paths) => {
                for path in &paths {
                    self.import_point_cloud_path(path)?;
                }
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ImportRaster(paths) => {
                for path in &paths {
                    self.import_raster_path(path)?;
                }
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::LinkGeophysics { dataset, paths } => {
                self.link_geophysics_paths(dataset, paths);
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebLinkGeophysics { dataset, files } => {
                self.link_geophysics_files(dataset, files);
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::SetImportSourcePaths { kind, paths } => {
                self.editor.import_source_menu = kind;
                self.editor.import_source_paths = paths;
                if kind == DataMenu::CsvBlockModel {
                    let result = self
                        .editor
                        .import_source_paths
                        .first()
                        .ok_or_else(|| anyhow::anyhow!(tr!("err-file-choose-csv-block-model")))
                        .and_then(|path| crate::model::formats::csv_block_model::preview_path(path).map_err(anyhow::Error::new));
                    match result {
                        Ok(preview) => {
                            self.editor.import_csv_preview = Some(preview);
                            self.editor.import_csv_error = None;
                        }
                        Err(error) => {
                            self.editor.import_csv_preview = None;
                            self.editor.import_csv_error = Some(error.to_string());
                        }
                    }
                }
                if kind == DataMenu::CsvDrillHole {
                    self.editor.import_drill_csv.clear();
                    self.editor.import_csv_error = None;
                    for path in &self.editor.import_source_paths {
                        match crate::model::formats::csv_drill_hole::preview_path(path) {
                            Ok(preview) => {
                                let mapping = crate::model::formats::csv_drill_hole::initial_mapping(path.clone(), &preview);
                                self.editor.import_drill_csv.push((mapping, preview));
                            }
                            Err(error) => {
                                // Left out; the others stay, the first
                                // failure named.
                                let failed = tr!("io-drill-csv-preview-failed", file = file_name(path), error = error.to_string());
                                self.editor.import_csv_error.get_or_insert(failed);
                            }
                        }
                    }
                    crate::model::formats::csv_drill_hole::settle_collars(&mut self.editor.import_drill_csv);
                }
                if kind == DataMenu::QualityPoints {
                    let preview = self
                        .editor
                        .import_source_paths
                        .first()
                        .map(|path| crate::model::formats::csv_quality_points::preview_path(path));
                    self.set_quality_preview(preview);
                }
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebSetImportSourceFiles { kind, files, picked_files } => {
                let mut accepted = Vec::new();
                for file in files {
                    match file {
                        Ok(file) => accepted.push(file),
                        Err(error) => userspace_warn!("{}", tr!("cmd-file-could-not-read-selected-file", error = error.to_string())),
                    }
                }
                self.editor.import_source_menu = kind;
                self.editor.import_source_paths = accepted.iter().map(|file| PathBuf::from(&file.source.name)).collect();
                if kind == DataMenu::CsvBlockModel {
                    match accepted
                        .first()
                        .ok_or_else(|| anyhow::anyhow!(tr!("err-file-choose-csv-block-model")))
                        .and_then(|file| crate::model::formats::csv_block_model::preview(&file.bytes).map_err(anyhow::Error::new))
                    {
                        Ok(preview) => {
                            self.editor.import_csv_preview = Some(preview);
                            self.editor.import_csv_error = None;
                        }
                        Err(error) => {
                            self.editor.import_csv_preview = None;
                            self.editor.import_csv_error = Some(error.to_string());
                        }
                    }
                }
                if kind == DataMenu::QualityPoints {
                    self.set_quality_preview(accepted.first().map(|file| crate::model::formats::csv_quality_points::preview(&file.bytes)));
                }
                if kind == DataMenu::CsvDrillHole {
                    self.editor.import_drill_csv.clear();
                    self.editor.import_csv_error = None;
                    for file in &accepted {
                        match crate::model::formats::csv_drill_hole::preview(&file.bytes) {
                            Ok(preview) => {
                                let path = PathBuf::from(&file.source.name);
                                let mapping = crate::model::formats::csv_drill_hole::initial_mapping(path, &preview);
                                self.editor.import_drill_csv.push((mapping, preview));
                            }
                            Err(error) => {
                                let failed = tr!("io-drill-csv-preview-failed", file = file.source.name.clone(), error = error.to_string());
                                self.editor.import_csv_error.get_or_insert(failed);
                            }
                        }
                    }
                    crate::model::formats::csv_drill_hole::settle_collars(&mut self.editor.import_drill_csv);
                    // The import reads the picked files, not the previews.
                    self.web_import_files = None;
                    self.web_import_picked_files = Some(picked_files);
                } else {
                    self.web_import_picked_files = None;
                    self.web_import_files = Some((kind, accepted));
                }
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportLayerDxf { project_runtime_id, layer, path } => {
                self.commit_export_move_if_needed(project_runtime_id);
                self.ensure_save_path_not_pending(&path)?;
                let project_index = self
                    .workspace
                    .project_index_for_runtime_id(project_runtime_id)
                    .with_context(|| tr!("err-file-export-project-closed"))?;
                let project = &self.workspace.projects[project_index];
                self.spawn_dxf_write(
                    project.project.clone(),
                    Some(layer),
                    path,
                    tr!("err-file-layer-description", layer = format!("{:?}", layer)),
                );
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportHaulRoads { project, path } => {
                self.spawn_dxf_write(*project, None, path, tr!("haul-roads"));
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportProjectDxf { project_runtime_id, path } => {
                self.commit_export_move_if_needed(project_runtime_id);
                self.ensure_save_path_not_pending(&path)?;
                let project_index = self
                    .workspace
                    .project_index_for_runtime_id(project_runtime_id)
                    .with_context(|| tr!("err-file-export-project-closed"))?;
                let project = &self.workspace.projects[project_index];
                self.spawn_dxf_write(project.project.clone(), None, path, tr!("common-project"));
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportOmf { snapshot, path } => {
                self.export_omf_snapshot(*snapshot, path);
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportTriangulation { id, path } => {
                MeshFormat::from_path(&path).with_context(|| tr!("err-file-mesh-extension"))?;
                if self.pending_triangulation_loads.iter().any(|(_, pending, _, _)| pending == &path) {
                    anyhow::bail!(tr!("err-file-import-in-progress", path = path.display().to_string()));
                }
                if self.pending_saves.iter().any(|save| save.path == path) {
                    anyhow::bail!(tr!("err-file-save-in-progress", path = path.display().to_string()));
                }
                let triangulation = self.triangulations.iter().find(|t| t.id == id).with_context(|| tr!("err-file-triangulation-not-loaded"))?;
                let snapshot = triangulation.clone();
                let name = triangulation.name.clone();
                userspace_log!(
                    "{}",
                    tr!("cmd-file-exporting-triangulation-name-path", name = name.to_string(), path = path.display().to_string())
                );
                self.spawn_triangulation_write(PendingSaveKind::Export { name }, snapshot, path);
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportBlockModelCsv { id, path } => self.export_block_model_csv_to_path(id, path),
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportDrillHoleCsv { id, path } => self.export_drill_hole_csv_to_path(id, path),
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportCorrectionsWorksheet { id, path } => self.export_corrections_worksheet_to_path(id, path),
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportScheduleReport { mut path, text } => {
                if path.extension().is_none() {
                    path.set_extension("csv");
                }
                crate::model::atomic_file::write_atomic(&path, |file| {
                    use std::io::Write;
                    file.write_all(text.as_bytes())?;
                    Ok(())
                })?;
                userspace_log!("{}", tr!("report-saved", path = path.display().to_string()));
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::SaveProjectAs { project_runtime_id, path } => {
                if self.project_revert_is_pending(project_runtime_id) {
                    anyhow::bail!(tr!("err-file-wait-revert-save"));
                }
                let project_index = self
                    .workspace
                    .project_index_for_runtime_id(project_runtime_id)
                    .with_context(|| tr!("err-file-project-closed"))?;
                if self.workspace.active_index == Some(project_index) && self.has_pending_move_delta() {
                    self.commit_pending_move();
                }
                self.ensure_project_has_no_pending_text_edit(project_index)?;
                self.ensure_project_save_path_available(project_index, &path)?;
                self.ensure_save_as_target_free(&path)?;
                let new_name = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| tr!("common-incline-design-project"));
                let (previous_name, snapshot_hash, snapshot_layer_hashes) = {
                    let project = &mut self.workspace.projects[project_index];
                    let previous_name = std::mem::replace(&mut project.project.metadata.name, new_name.clone());
                    let snapshot_hash = project.current_content_hash();
                    let snapshot_layer_hashes = project.working_layer_hashes();
                    project.project.metadata.name = previous_name.clone();
                    (previous_name, snapshot_hash, snapshot_layer_hashes)
                };
                let mut snapshot = self.omf_save_snapshot()?;
                let asset_token = self.project_asset_save_token();
                snapshot.name = new_name;
                let kind = PendingSaveKind::Project {
                    runtime_id: project_runtime_id,
                    snapshot_hash,
                    snapshot_layer_hashes,
                    asset_token: Box::new(asset_token),
                    close_after: false,
                    save_as_previous_name: Some(previous_name),
                };
                self.spawn_project_write(kind, snapshot, path);
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::AddDataReference(path) => self.add_data_reference(path),
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportOptimizationScenarios(path) => self.write_optimization_scenarios_export(path),
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ImportOptimizationScenarios(path) => {
                let text = std::fs::read_to_string(&path).with_context(|| tr!("err-file-read-failed", path = path.display().to_string()))?;
                self.merge_imported_optimization_scenarios(&text)
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebImportOptimizationScenarios(file) => {
                let file = file.map_err(anyhow::Error::msg)?;
                let text = String::from_utf8(file.bytes).with_context(|| tr!("err-file-not-text"))?;
                self.merge_imported_optimization_scenarios(&text)
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportOptimizationReport(path, bytes) => self.write_optimization_report_export(path, bytes),
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::OpenOptimizationReport(path) => {
                let bytes = std::fs::read(&path).with_context(|| tr!("err-file-read-failed", path = path.display().to_string()))?;
                let name = path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());
                self.show_optimization_report_file(name, &bytes)
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebOpenOptimizationReport(file) => {
                let file = file.map_err(anyhow::Error::msg)?;
                self.show_optimization_report_file(file.source.name.clone(), &file.bytes)
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportNpvScheduleReport { path, periods, pits } => self.write_npv_schedule_report_export(path, periods, pits),
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::OpenNpvScheduleReport(path) => {
                let bytes = std::fs::read(&path).with_context(|| format!("Could not read {}", path.display()))?;
                let name = path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());
                self.show_npv_schedule_report_file(name, &bytes)
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebOpenScheduleReport(file) => {
                let file = file.map_err(anyhow::Error::msg)?;
                self.show_npv_schedule_report_file(file.source.name.clone(), &file.bytes)
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::OptimizationReportsFolder(path) => {
                self.set_optimization_reports_folder(path);
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            FileDialogAction::ExportViewportImage(mut path) => {
                if path.extension().is_none() {
                    path.set_extension("png");
                }
                let graphics = self.graphics.as_mut().with_context(|| tr!("err-file-renderer-not-ready"))?;
                graphics.request_screenshot(path);
                Ok(())
            }
            FileDialogAction::ExportVideo(path, request) => self.start_video_export(path, request),
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebDownloadDxf {
                project_runtime_id,
                layer,
                file_name,
            } => {
                self.commit_export_move_if_needed(project_runtime_id);
                let project = self
                    .workspace
                    .project_index_for_runtime_id(project_runtime_id)
                    .and_then(|index| self.workspace.projects.get(index))
                    .with_context(|| tr!("err-file-export-project-closed"))?;
                let snapshot = project.project.clone();
                self.spawn_job(
                    tr!("cmd-file-encoding-dxf-download"),
                    vec![crate::app::jobs::JobKey::Anonymous],
                    move |cancel| {
                        if cancel.is_cancelled() {
                            anyhow::bail!(crate::app::jobs::Cancelled);
                        }
                        formats::dxf::export_bytes(&snapshot, layer)
                    },
                    move |_app, result| match result {
                        Ok(bytes) => Self::trigger_browser_download(file_name, bytes, "application/dxf", tr!("err-file-desc-dxf")),
                        Err(error) => userspace_warn!("{}", tr!("cmd-file-dxf-download-encoding-failed-error", error = format!("{error:#}"))),
                    },
                );
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebDownloadTriangulation {
                id,
                format,
                file_name,
                close_after,
            } => {
                let triangulation = self
                    .triangulations
                    .iter()
                    .find(|triangulation| triangulation.id == id)
                    .with_context(|| tr!("err-file-triangulation-not-loaded"))?;
                let snapshot = triangulation.clone();
                self.spawn_job(
                    tr!("cmd-file-encoding-triangulation-download"),
                    vec![crate::app::jobs::JobKey::Anonymous],
                    move |cancel| {
                        if cancel.is_cancelled() {
                            anyhow::bail!(crate::app::jobs::Cancelled);
                        }
                        let crate::model::OpenItem::Triangulation(item) = crate::model::OpenItem::Triangulation(Box::new(snapshot)).materialize()? else {
                            unreachable!()
                        };
                        formats::write_mesh_bytes(&item.mesh, format).map_err(|error| anyhow::anyhow!(tr!("err-file-encode-triangulation", error = error.to_string())))
                    },
                    move |app, result| match result {
                        Ok(bytes) => {
                            Self::trigger_browser_download(file_name, bytes, mesh_format_mime_type(format), tr!("err-file-desc-triangulation"));
                            if close_after {
                                app.close_triangulation(id);
                            }
                        }
                        Err(error) => {
                            userspace_warn!("{}", tr!("cmd-file-triangulation-download-encoding-failed", error = format!("{error:#}")))
                        }
                    },
                );
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            // One download per table, since a browser saves one file at a time.
            FileDialogAction::WebDownloadDrillHoleCsv { id, stem } => self.spawn_drill_hole_tables_download(
                id,
                tr!("cmd-file-exporting-name", name = stem.clone()),
                ["collars", "survey", "intervals"].map(|suffix| format!("{stem}_{suffix}.csv")).to_vec(),
                |dataset| {
                    let bundle = crate::model::formats::csv_drill_hole::write_bundle(dataset);
                    vec![bundle.collars, bundle.survey, bundle.intervals]
                },
                tr!("err-file-desc-drillhole-csv"),
                |result| {
                    if let Err(error) = result {
                        userspace_warn!("{}", tr!("cmd-file-drillhole-csv-export-failed-error", error = format!("{error:#}")))
                    }
                },
            ),
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebDownloadCorrectionsWorksheet { id, stem } => self.spawn_drill_hole_tables_download(
                id,
                tr!("cmd-file-exporting-name", name = stem.clone()),
                vec![format!("{stem}_worksheet.csv"), format!("{stem}_corrections.csv")],
                |dataset| {
                    let tables = crate::model::formats::csv_drill_hole::write_worksheet(dataset);
                    vec![tables.worksheet, tables.corrections]
                },
                tr!("err-file-desc-corrections-worksheet"),
                |result| {
                    if let Err(error) = result {
                        userspace_warn!("{}", tr!("cmd-file-worksheet-export-failed-error", error = format!("{error:#}")))
                    }
                },
            ),
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebDownloadBlockModelCsv { id, file_name, close_after } => {
                let block_model = self
                    .block_models
                    .iter()
                    .find(|model| model.id == id)
                    .with_context(|| tr!("err-file-block-model-not-loaded"))?;
                let snapshot = block_model.clone();
                self.spawn_job(
                    tr!("cmd-file-encoding-block-model-csv-download"),
                    vec![crate::app::jobs::JobKey::Anonymous],
                    move |cancel| {
                        if cancel.is_cancelled() {
                            anyhow::bail!(crate::app::jobs::Cancelled);
                        }
                        let crate::model::OpenItem::BlockModel(item) = crate::model::OpenItem::BlockModel(Box::new(snapshot)).materialize()? else {
                            unreachable!()
                        };
                        crate::model::formats::csv_block_model::to_bytes(&item.model, &item.blocks, &item.renderable_block_indices).map_err(anyhow::Error::new)
                    },
                    move |app, result| match result {
                        Ok(bytes) => {
                            Self::trigger_browser_download(file_name, bytes, "text/csv", tr!("err-file-desc-block-model-csv"));
                            if close_after {
                                app.close_block_model(id);
                            }
                        }
                        Err(error) => userspace_warn!("{}", tr!("cmd-file-block-model-csv-encoding-failed", error = format!("{error:#}"))),
                    },
                );
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            FileDialogAction::WebViewportImage(file_name) => {
                let graphics = self.graphics.as_mut().with_context(|| tr!("err-file-renderer-not-ready"))?;
                graphics.request_browser_screenshot(file_name);
                Ok(())
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn trigger_browser_download(file_name: String, bytes: Vec<u8>, mime_type: &'static str, description: impl ToString) {
        match crate::app::web_download::download(&file_name, &bytes, mime_type) {
            Ok(()) => userspace_log!(
                "{}",
                tr!(
                    "cmd-file-downloaded-description-file-name",
                    description = description.to_string(),
                    file_name = file_name.to_string()
                )
            ),
            Err(error) => userspace_warn!(
                "{}",
                tr!(
                    "cmd-file-description-download-failed-error",
                    description = description.to_string(),
                    error = error.to_string()
                )
            ),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn start_browser_export(&mut self, action: FileDialogAction) {
        if let Err(error) = self.execute_file_dialog_action(action) {
            userspace_warn!("{}", tr!("cmd-file-could-not-start-browser-export", error = format!("{error:#}")));
        }
    }

    /// Spawn a worker thread that writes `mesh` to `path`, streaming progress
    /// back for the status bar. Completion is handled in `poll_saves`.
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_triangulation_write(&mut self, kind: PendingSaveKind, snapshot: crate::model::triangulation::OpenTriangulation, path: PathBuf) {
        let (ticket, progress) = self.begin_reported_task(save_label(&kind, &path));
        let (result_tx, result_rx) = mpsc::channel();
        self.pending_saves.push(PendingSave {
            ticket,
            console_report: crate::logging::retain_current_report(),
            kind,
            path: path.clone(),
            result_rx,
        });
        let window = self.window.clone();
        crate::app::jobs::spawn_io_task(move || {
            let mut last_redraw: Option<web_time::Instant> = None;
            let result = crate::app::jobs::run_compute_catching_panic(|| {
                let crate::model::OpenItem::Triangulation(item) = crate::model::OpenItem::Triangulation(Box::new(snapshot)).materialize()? else {
                    unreachable!()
                };
                formats::write_mesh_with_progress(&item.mesh, &path, &mut |written, total| {
                    progress.set_items(written, total);
                    // Reporting is a plain atomic store, but waking the event
                    // loop is not: throttle the redraws so a fast write doesn't
                    // flood it.
                    let due = last_redraw.is_none_or(|last| last.elapsed() >= std::time::Duration::from_millis(100));
                    if due {
                        last_redraw = Some(web_time::Instant::now());
                        if let Some(w) = window.as_ref() {
                            w.request_redraw();
                        }
                    }
                })
                .map_err(|err| anyhow::anyhow!(tr!("err-file-write-failed", path = path.display().to_string(), error = err.to_string())))
            });
            let _ = result_tx.send(result);
            if let Some(w) = window.as_ref() {
                w.request_redraw();
            }
        });
    }

    /// Drain progress and completion from background saves. Called each frame
    /// alongside the other `poll_*` methods so results land in the same render
    /// they arrive.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_saves(&mut self) {
        let pending = std::mem::take(&mut self.pending_saves);
        let mut still_pending = Vec::new();
        let mut finish_project_actions = false;
        let mut continue_project_replacement = false;

        for mut save in pending {
            let project_save_runtime_id = match &save.kind {
                PendingSaveKind::Project { runtime_id, .. } => Some(*runtime_id),
                _ => None,
            };
            let deferred_project_close = match &save.kind {
                PendingSaveKind::Project {
                    runtime_id, close_after: true, ..
                } => Some(*runtime_id),
                _ => None,
            };
            match save.result_rx.try_recv() {
                Ok(Ok(())) => {
                    let console_report = save.console_report.take();
                    let complete = || {
                        self.finish_background_task(save.ticket, false);
                        self.redraw_requested = true;
                        match save.kind {
                            PendingSaveKind::Export { name } => {
                                userspace_log!(
                                    "{}",
                                    tr!("cmd-file-exported-triangulation-name-path", name = name.to_string(), path = save.path.display().to_string())
                                );
                            }
                            PendingSaveKind::Project {
                                runtime_id,
                                snapshot_hash,
                                snapshot_layer_hashes,
                                asset_token,
                                close_after,
                                save_as_previous_name,
                            } => {
                                if let Some(index) = self.workspace.project_index_for_runtime_id(runtime_id) {
                                    self.mark_project_asset_snapshot_saved(&asset_token);
                                    self.workspace.projects[index].lossy_save_warnings.clear();
                                    self.workspace.projects[index].lossy_save_confirmed = false;
                                    if save_as_previous_name.is_some() {
                                        self.workspace.projects[index].path = Some(save.path.clone());
                                        self.workspace.projects[index].project.metadata.name = save
                                            .path
                                            .file_stem()
                                            .and_then(|stem| stem.to_str())
                                            .map(ToOwned::to_owned)
                                            .unwrap_or_else(|| tr!("common-incline-design-project"));
                                        userspace_log!("{}", tr!("cmd-file-saved-project-as", path = save.path.display().to_string()));
                                    } else {
                                        userspace_log!("{}", tr!("cmd-file-saved-project", path = save.path.display().to_string()));
                                    }
                                    self.workspace.projects[index].mark_snapshot_saved(snapshot_hash, snapshot_layer_hashes);
                                    if save_as_previous_name.is_some() {
                                        self.track_project_path(save.path.clone());
                                        // Its own file now: an OMF 2 one, locked by
                                        // this session.
                                        self.workspace.projects[index].read_only = None;
                                        self.lock_saved_project(&save.path);
                                    }
                                    self.persist_session();
                                    if self.project_replacement_after_save && self.workspace.active_project().is_some_and(|project| project.runtime_id == runtime_id) {
                                        continue_project_replacement = true;
                                    }
                                    if close_after {
                                        self.editor.pending_close_project = Some(runtime_id);
                                    }
                                    finish_project_actions = true;
                                }
                            }
                            PendingSaveKind::DxfExport { description } => {
                                userspace_log!(
                                    "{}",
                                    tr!(
                                        "cmd-file-exported-description-dxf-path",
                                        description = description.to_string(),
                                        path = save.path.display().to_string()
                                    )
                                );
                            }
                        }
                    };
                    if let Some(report) = console_report.as_ref() {
                        report.scope(complete);
                    } else {
                        complete();
                    }
                    drop(console_report);
                }
                Ok(Err(e)) => {
                    let console_report = save.console_report.take();
                    let mut complete = || {
                        self.finish_background_task(save.ticket, false);
                        self.redraw_requested = true;
                        let message = format!("{e:#}");
                        userspace_warn!("{}", tr!("cmd-file-save-failed-message", message = message.to_string()));
                        if let Some(runtime_id) = deferred_project_close
                            && self.workspace.project_index_for_runtime_id(runtime_id).is_some()
                        {
                            self.editor.pending_close_project = Some(runtime_id);
                            finish_project_actions = true;
                        }
                        if self.exit_after_pending_saves {
                            self.cancel_exit_request();
                        }
                        if self.project_replacement_after_save
                            && project_save_runtime_id.is_some_and(|runtime_id| self.workspace.active_project().is_some_and(|project| project.runtime_id == runtime_id))
                        {
                            self.project_replacement_after_save = false;
                            self.editor.replace_project_confirm_open = true;
                        }
                        if let Some(runtime_id) = project_save_runtime_id
                            && let Some(index) = self.workspace.project_index_for_runtime_id(runtime_id)
                            && !self.workspace.projects[index].lossy_save_warnings.is_empty()
                        {
                            self.workspace.projects[index].lossy_save_confirmed = false;
                            self.editor.lossy_save_confirm_open = true;
                        }
                    };
                    if let Some(report) = console_report.as_ref() {
                        report.scope(&mut complete);
                    } else {
                        complete();
                    }
                    drop(console_report);
                }
                Err(mpsc::TryRecvError::Empty) => still_pending.push(save),
                Err(mpsc::TryRecvError::Disconnected) => {
                    let console_report = save.console_report.take();
                    let mut complete = || {
                        self.finish_background_task(save.ticket, false);
                        self.redraw_requested = true;
                        userspace_warn!("{}", tr!("cmd-file-save-worker-ended-without-result"));
                        if let Some(runtime_id) = deferred_project_close
                            && self.workspace.project_index_for_runtime_id(runtime_id).is_some()
                        {
                            self.editor.pending_close_project = Some(runtime_id);
                            finish_project_actions = true;
                        }
                        if self.exit_after_pending_saves {
                            self.cancel_exit_request();
                        }
                    };
                    if let Some(report) = console_report.as_ref() {
                        report.scope(&mut complete);
                    } else {
                        complete();
                    }
                    drop(console_report);
                }
            }
        }

        self.pending_saves = still_pending;
        if finish_project_actions && let Err(error) = self.finish_pending_project_actions() {
            userspace_warn!("{}", tr!("cmd-file-could-not-finish-pending-project", error = format!("{error:#}")));
        }
        if continue_project_replacement && let Err(error) = self.continue_project_replacement() {
            userspace_warn!("{}", tr!("common-could-not-replace-current-project", error = format!("{error:#}")));
        }
        self.try_finish_deferred_exit();
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn poll_saves(&mut self) {}

    // ── Dialog spawners (non-blocking) ──────────────────────────────────────

    /// Start a new project.
    ///
    /// Nothing is written and nothing is asked: the project lives in memory
    /// until the first Save, which is where the destination chooser appears.
    /// A dirty project still routes through the save/discard/cancel prompt
    /// before it is replaced.
    pub(crate) fn choose_new_project(&mut self) {
        if let Err(error) = self.execute_file_dialog_action(FileDialogAction::NewProject) {
            userspace_warn!("{}", tr!("cmd-file-could-not-create-new-project", error = format!("{error:#}")));
        }
    }

    /// Replace whatever is open with an empty, never-saved project.
    ///
    /// This is what the application starts on and what the welcome splash
    /// leaves behind when it is dismissed, so there is always somewhere to
    /// draw. It deliberately skips the replacement prompt: the callers either
    /// have no project to lose or have already been through it.
    pub(crate) fn start_untitled_project(&mut self) -> Result<()> {
        let mut project = project::open_project(None, project::new_empty(None))?;
        // Nothing has been drawn in it, so it is not unsaved work: quitting or
        // starting another one straight away must not raise the save/discard
        // prompt. Save still reaches it through `project_needs_first_save`.
        project.mark_saved();
        self.set_active_project(project);
        // The outgoing project's camera frames coordinates the empty one does
        // not share, so an untouched view would leave the user somewhere far
        // from where the first line is drawn: start on the default plan view.
        self.fit_view_to_extents();
        Ok(())
    }

    /// Name a never-saved browser project and save it, the first Save's
    /// naming dialog having been confirmed.
    ///
    /// The name is the project's from here on, as a desktop Save As names it
    /// after the file: should the save fail, the next Save offers it again.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn save_browser_project_as(&mut self, runtime_id: u32, name: String) -> Result<()> {
        self.editor.naming_browser_project = None;
        let index = self.workspace.project_index_for_runtime_id(runtime_id).with_context(|| tr!("err-file-project-closed"))?;
        self.workspace.projects[index].project.metadata.name = sanitize_project_name(&name);
        self.save_browser_project(runtime_id)
    }

    /// Close the first Save's naming dialog unsaved, and let go of whatever
    /// was waiting on the save, as a desktop Save As dialog's Cancel does.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn cancel_browser_project_save(&mut self) {
        self.editor.naming_browser_project = None;
        if self.project_replacement_after_save {
            self.project_replacement_after_save = false;
            self.editor.replace_project_confirm_open = true;
        }
        if self.exit_after_pending_saves {
            self.cancel_exit_request();
        }
        self.cancel_close_project();
    }

    pub(crate) fn continue_project_replacement(&mut self) -> Result<()> {
        let Some(action) = self.pending_project_replacement.take() else {
            self.editor.replace_project_confirm_open = false;
            self.project_replacement_after_save = false;
            return Ok(());
        };
        self.editor.replace_project_confirm_open = false;
        self.project_replacement_after_save = false;
        self.project_replacement_bypass = true;
        self.execute_file_dialog_action(action)
    }

    pub(crate) fn save_and_continue_project_replacement(&mut self) -> Result<()> {
        let runtime_id = self.workspace.active_project().with_context(|| tr!("err-file-no-active-project-save"))?.runtime_id;
        self.editor.replace_project_confirm_open = false;
        self.project_replacement_after_save = true;
        if let Err(error) = self.save_project(runtime_id) {
            self.project_replacement_after_save = false;
            self.editor.replace_project_confirm_open = true;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn discard_and_continue_project_replacement(&mut self) -> Result<()> {
        self.clear_editor_transient_state();
        self.continue_project_replacement()
    }

    pub(crate) fn cancel_project_replacement(&mut self) {
        self.pending_project_replacement = None;
        self.project_replacement_after_save = false;
        self.project_replacement_bypass = false;
        self.editor.replace_project_confirm_open = false;
    }

    pub(crate) fn confirm_lossy_project_save(&mut self) -> Result<()> {
        let runtime_id = self.workspace.active_project().with_context(|| tr!("err-file-no-active-project-save"))?.runtime_id;
        if let Some(project) = self.workspace.active_project_mut() {
            project.lossy_save_confirmed = true;
        }
        self.editor.lossy_save_confirm_open = false;
        if let Some(action) = self.pending_lossy_save_as.take() {
            self.execute_file_dialog_action(action)
        } else {
            self.save_project(runtime_id)
        }
    }

    pub(crate) fn cancel_lossy_project_save(&mut self) {
        self.pending_lossy_save_as = None;
        if let Some(project) = self.workspace.active_project_mut() {
            project.lossy_save_confirmed = false;
        }
        if self.project_replacement_after_save {
            self.project_replacement_after_save = false;
            self.editor.replace_project_confirm_open = true;
        }
        if self.exit_after_pending_saves {
            self.cancel_exit_request();
        }
        self.editor.lossy_save_confirm_open = false;
    }

    /// Whether a project open is in flight - parsing on native, reading from
    /// IndexedDB on the web.
    pub(crate) fn project_open_pending(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return !self.pending_project_open_paths.is_empty();
        #[cfg(target_arch = "wasm32")]
        return !self.browser_project_loads_pending.is_empty();
    }

    /// Take the welcome splash down, as its close does, and as the AI's
    /// first change does: the user clicks it away to start work, but work
    /// done over MCP never clicks, and would go on behind it.
    pub(crate) fn dismiss_startup_dialog(&mut self) -> Result<()> {
        // A project picked from the splash is still opening: leave the
        // splash up until it lands rather than dropping the user on the
        // empty startup project while the load runs behind it.
        if self.startup_dialog_dismissed || self.project_open_pending() {
            return Ok(());
        }
        self.startup_dialog_dismissed = true;
        // Dismissing the splash leaves the application on a project,
        // never on nothing: closing a project puts the splash back, so
        // this is the path that has to restore one.
        if !self.workspace.has_active_project() {
            self.start_untitled_project()?;
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn activate_tracked_project(&mut self, path: PathBuf) -> Result<()> {
        if self.workspace.active_project().and_then(|project| project.path.as_ref()) == Some(&path) {
            return Ok(());
        }
        if !self.pending_project_open_paths.is_empty() {
            userspace_warn!("{}", tr!("cmd-file-wait-project-finish-opening"));
            return Ok(());
        }
        self.execute_file_dialog_action(FileDialogAction::SwitchProject(path))
    }

    /// Show the active project's file in the platform's file manager.
    ///
    /// Only ever reached with a saved project - the menu row is disabled until
    /// there is a file to show - but a project can be closed between the click
    /// and the command arriving, so the absence is an error rather than a
    /// panic.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn show_active_project_in_file_manager(&mut self) -> Result<()> {
        let Some(path) = self.workspace.active_project().and_then(|project| project.path.clone()) else {
            anyhow::bail!(tr!("err-file-save-before-show"));
        };
        show_in_file_manager(&path)
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn activate_tracked_project(&mut self, project_id: crate::model::project::ProjectId) -> Result<()> {
        if self.workspace.active_project().is_some_and(|project| project.id == project_id) {
            return Ok(());
        }
        if !self.browser_project_loads_pending.is_empty() {
            userspace_warn!("{}", tr!("cmd-file-wait-browser-project-finish-opening"));
            return Ok(());
        }
        if self.browser_deletes_pending.contains(&project_id) {
            userspace_warn!("{}", tr!("cmd-file-wait-browser-project-removal-finish"));
            return Ok(());
        }
        self.execute_file_dialog_action(FileDialogAction::WebStoredProject(project_id))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn remove_tracked_project(&mut self, path: PathBuf) -> Result<()> {
        if self.pending_project_open_paths.contains(&path) {
            userspace_warn!("{}", tr!("cmd-file-wait-project-finish-opening"));
            return Ok(());
        }
        if let Some(runtime_id) = self
            .workspace
            .active_project()
            .filter(|project| project.path.as_ref() == Some(&path))
            .map(|project| project.runtime_id)
        {
            self.editor.remove_project_after_close = true;
            self.request_close_project(runtime_id);
        } else {
            self.tracked_project_paths.retain(|tracked| tracked != &path);
            self.persist_session();
        }
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn remove_tracked_project(&mut self, project_id: crate::model::project::ProjectId) -> Result<()> {
        if self.browser_project_loads_pending.contains(&project_id) {
            userspace_warn!("{}", tr!("cmd-file-wait-browser-project-finish-opening"));
            return Ok(());
        }
        if let Some(runtime_id) = self.workspace.active_project().filter(|project| project.id == project_id).map(|project| project.runtime_id) {
            self.editor.remove_project_after_close = true;
            self.request_close_project(runtime_id);
            Ok(())
        } else {
            self.start_browser_project_delete(project_id, None)
        }
    }

    pub(crate) fn cancel_close_project(&mut self) {
        self.editor.pending_close_project = None;
        self.editor.remove_project_after_close = false;
    }

    pub(crate) fn choose_open_project(&mut self) {
        #[cfg(target_arch = "wasm32")]
        self.spawn_file_dialog(async {
            let handles = AsyncFileDialog::new().add_filter("Project", &["omf"]).pick_files().await?;
            let mut files = Vec::with_capacity(handles.len());
            for handle in handles {
                files.push(crate::model::input::read_browser_handle(handle).await);
            }
            Some(FileDialogAction::WebOpenProject(files))
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async {
            let paths = AsyncFileDialog::new()
                .add_filter("Project", &["omf"])
                .pick_files()
                .await?
                .into_iter()
                .map(FileHandleExt::into_path)
                .collect();
            Some(FileDialogAction::OpenProject(paths))
        });
    }

    pub(crate) fn import_dxf_paths_into(&mut self, paths: Vec<PathBuf>) -> Result<()> {
        // Haulage's own DXF button asks for roads; it lasts for that one
        // import, so the next ordinary one brings in design geometry again.
        let as_roads = std::mem::take(&mut self.editor.import_as_haul_roads);
        #[cfg(target_arch = "wasm32")]
        {
            let _ = paths;
            let files = self.take_web_import_files(DataMenu::Dxf)?;
            let project = self.workspace.active_project().with_context(|| tr!("err-file-no-active-project-import"))?;
            let runtime_id = project.runtime_id;
            let document_revision = project.project.document.revision();
            let compute = move |cancel: &crate::app::jobs::CancelFlag| {
                let mut parsed = Vec::with_capacity(files.len());
                for file in files {
                    if cancel.is_cancelled() {
                        anyhow::bail!(crate::app::jobs::Cancelled);
                    }
                    parsed.push((file.source.name.clone(), formats::dxf::document_from_bytes(&file.source.name, &file.bytes)?));
                }
                Ok(parsed)
            };
            let apply = move |app: &mut App, result: Result<Vec<(String, crate::model::Document)>>| {
                let parsed = match result {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        userspace_warn!("{}", tr!("cmd-file-dxf-import-failed-error", error = format!("{error:#}")));
                        return;
                    }
                };
                app.apply_dxf_imports(runtime_id, parsed, as_roads);
            };
            self.spawn_job(
                tr!("cmd-file-parsing-browser-dxf-import"),
                vec![crate::app::jobs::JobKey::Project { runtime_id, document_revision }],
                compute,
                apply,
            );
            Ok(())
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.execute_file_dialog_action(FileDialogAction::ImportDxfInto { paths, as_roads })
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn take_web_import_files(&mut self, kind: DataMenu) -> Result<Vec<crate::model::input::InputFile>> {
        match self.web_import_files.take() {
            Some((stored_kind, files)) if stored_kind == kind => {
                self.editor.import_source_paths.clear();
                self.editor.import_source_menu = DataMenu::None;
                Ok(files)
            }
            Some(other) => {
                self.web_import_files = Some(other);
                anyhow::bail!(tr!("err-file-choose-sources-again"))
            }
            None => anyhow::bail!(tr!("err-file-choose-sources")),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn take_current_web_import_files(&mut self) -> Result<(DataMenu, Vec<crate::model::input::InputFile>)> {
        let selected = self.web_import_files.take().with_context(|| tr!("err-file-choose-sources"))?;
        self.editor.import_source_paths.clear();
        self.editor.import_source_menu = DataMenu::None;
        Ok(selected)
    }

    /// Take the files picked for the drillhole CSV bundle being mapped.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn take_web_import_picked_files(&mut self) -> Vec<web_sys::File> {
        self.web_import_picked_files.take().unwrap_or_default()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn clear_browser_import_selection(&mut self, kind: DataMenu) {
        if kind == DataMenu::CsvDrillHole {
            self.web_import_picked_files = None;
        } else if self.web_import_files.as_ref().is_some_and(|(stored_kind, _)| *stored_kind == kind) {
            self.web_import_files = None;
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn import_web_triangulation_sources(&mut self) -> Result<()> {
        let (kind, files) = self.take_current_web_import_files()?;
        if !matches!(kind, DataMenu::Obj | DataMenu::Stl | DataMenu::Ply) {
            anyhow::bail!(tr!("err-file-choose-triangulations"));
        }
        for file in files {
            self.open_triangulation_input(file);
        }
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn import_web_point_cloud_sources(&mut self) -> Result<()> {
        let (kind, files) = self.take_current_web_import_files()?;
        if !matches!(kind, DataMenu::Las | DataMenu::Xyz | DataMenu::Pcd) {
            anyhow::bail!(tr!("err-file-choose-point-clouds"));
        }
        for file in files {
            let path = crate::app::browser_source_filename(&file.source.name);
            self.open_point_cloud_input(file, path);
        }
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn import_web_raster_sources(&mut self) -> Result<()> {
        let files = self.take_web_import_files(DataMenu::Geotiff)?;
        for file in files {
            let path = crate::app::browser_source_filename(&file.source.name);
            self.open_raster_input(file, path);
        }
        Ok(())
    }

    pub(crate) fn choose_import_source_files(&mut self, kind: DataMenu) {
        #[cfg(target_arch = "wasm32")]
        self.spawn_file_dialog(async move {
            let dialog = match kind {
                DataMenu::Dxf => AsyncFileDialog::new().add_filter("AutoCAD DXF", &["dxf"]),
                DataMenu::Omf => AsyncFileDialog::new().add_filter("Open Mining Format", &["omf"]),
                DataMenu::Obj => AsyncFileDialog::new().add_filter("Wavefront OBJ", &["obj"]),
                DataMenu::Stl => AsyncFileDialog::new().add_filter("STL", &["stl"]),
                DataMenu::Ply => AsyncFileDialog::new().add_filter("PLY", &["ply"]),
                DataMenu::Las => AsyncFileDialog::new().add_filter("LiDAR point cloud", &["las", "laz"]),
                DataMenu::Xyz => AsyncFileDialog::new().add_filter("ASCII point cloud", &["xyz", "pts"]),
                DataMenu::Pcd => AsyncFileDialog::new().add_filter("Point Cloud Data", &["pcd"]),
                DataMenu::CsvBlockModel => AsyncFileDialog::new().add_filter("CSV block model", &["csv"]),
                DataMenu::CsvDrillHole => AsyncFileDialog::new().add_filter("Drillhole CSV files", &["csv"]),
                DataMenu::QualityPoints => AsyncFileDialog::new().add_filter(tr!("io-quality-points-csv"), &["csv"]),
                DataMenu::Geotiff => AsyncFileDialog::new().add_filter("GeoTIFF", &["tif", "tiff"]),
                _ => AsyncFileDialog::new(),
            };
            let handles = if matches!(kind, DataMenu::CsvBlockModel | DataMenu::QualityPoints) {
                vec![dialog.pick_file().await?]
            } else {
                dialog.pick_files().await?
            };
            let (files, picked_files) = if kind == DataMenu::CsvDrillHole {
                // A bundle's geophysics file runs to gigabytes: only the
                // head is read here, for the mapping preview. The `File`
                // handles are kept so importing can read a table whole, or
                // stream a geophysics file, once a role is chosen for each.
                let picked: Vec<web_sys::File> = handles.iter().map(|handle| handle.inner().clone()).collect();
                let mut previews = Vec::with_capacity(picked.len());
                for file in &picked {
                    previews.push(crate::model::input::read_browser_head(file, crate::model::formats::csv_drill_hole::PREVIEW_HEAD_BYTES + 1).await);
                }
                // The files whose heads read, in step with the mapping.
                let picked_files = picked.into_iter().zip(&previews).filter_map(|(file, preview)| preview.is_ok().then_some(file)).collect();
                (previews, picked_files)
            } else {
                let mut files = Vec::with_capacity(handles.len());
                for handle in handles {
                    files.push(crate::model::input::read_browser_handle(handle).await);
                }
                (files, Vec::new())
            };
            Some(FileDialogAction::WebSetImportSourceFiles { kind, files, picked_files })
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let dialog = match kind {
                DataMenu::Dxf => AsyncFileDialog::new().add_filter("AutoCAD DXF", &["dxf"]),
                DataMenu::Omf => AsyncFileDialog::new().add_filter("Open Mining Format", &["omf"]),
                DataMenu::Obj => AsyncFileDialog::new().add_filter("Wavefront OBJ", &["obj"]),
                DataMenu::Stl => AsyncFileDialog::new().add_filter("STL", &["stl"]),
                DataMenu::Ply => AsyncFileDialog::new().add_filter("PLY", &["ply"]),
                DataMenu::Las => AsyncFileDialog::new().add_filter("LiDAR point cloud", &["las", "laz"]),
                DataMenu::Xyz => AsyncFileDialog::new().add_filter("ASCII point cloud", &["xyz", "pts"]),
                DataMenu::Pcd => AsyncFileDialog::new().add_filter("Point Cloud Data", &["pcd"]),
                DataMenu::CsvBlockModel => AsyncFileDialog::new().add_filter("CSV block model", &["csv"]),
                DataMenu::CsvDrillHole => AsyncFileDialog::new().add_filter("Drillhole CSV files", &["csv"]),
                DataMenu::QualityPoints => AsyncFileDialog::new().add_filter(tr!("io-quality-points-csv"), &["csv"]),
                DataMenu::Geotiff => AsyncFileDialog::new().add_filter("GeoTIFF", &["tif", "tiff"]),
                _ => AsyncFileDialog::new(),
            };
            let paths: Vec<PathBuf> = if matches!(kind, DataMenu::CsvBlockModel | DataMenu::QualityPoints) {
                vec![dialog.pick_file().await?.into_path()]
            } else {
                dialog.pick_files().await?.into_iter().map(FileHandleExt::into_path).collect()
            };
            Some(FileDialogAction::SetImportSourcePaths { kind, paths })
        });
    }

    /// Ask for geophysics files to link to a dataset, replacing any link it
    /// has. Several are linked in name order, `_2` before `_10`.
    pub(crate) fn choose_geophysics_file(&mut self, id: DrillHoleId) {
        if self.known_holes(id).is_none() {
            userspace_warn!("{}", tr!("common-load-drillholes-before-linking-geophysics"));
            return;
        }
        let filter = tr!("cmd-file-downhole-geophysics-csv");
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let mut paths: Vec<PathBuf> = AsyncFileDialog::new()
                .add_filter(filter, &["csv"])
                .pick_files()
                .await?
                .into_iter()
                .map(FileHandleExt::into_path)
                .collect();
            paths.sort_by(|a, b| crate::natural_sort::natural_cmp(&file_name(a), &file_name(b)));
            Some(FileDialogAction::LinkGeophysics { dataset: id, paths })
        });
        #[cfg(target_arch = "wasm32")]
        self.spawn_file_dialog(async move {
            let mut files: Vec<web_sys::File> = AsyncFileDialog::new()
                .add_filter(filter, &["csv"])
                .pick_files()
                .await?
                .into_iter()
                .map(|handle| handle.inner().clone())
                .collect();
            files.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name(), &b.name()));
            Some(FileDialogAction::WebLinkGeophysics { dataset: id, files })
        });
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn import_web_csv_block_model(&mut self, mapping: crate::model::formats::csv_block_model::CsvColumnMapping) -> Result<()> {
        let mut files = self.take_web_import_files(DataMenu::CsvBlockModel)?;
        let file = files.pop().with_context(|| tr!("err-file-choose-csv"))?;
        if !files.is_empty() {
            anyhow::bail!(tr!("err-file-one-csv"));
        }
        self.editor.import_csv_preview = None;
        self.editor.import_csv_error = None;
        let path = crate::app::browser_source_filename(&file.source.name);
        self.open_block_model_input(file, crate::model::block_model::BlockModelSource { path, csv_columns: Some(mapping) })
    }

    pub(crate) fn choose_export_haul_roads(&mut self) {
        let Some(project) = self.haul_roads_project() else { return };
        #[cfg(target_arch = "wasm32")]
        match crate::model::formats::dxf::export_bytes(&project, None) {
            Ok(bytes) => Self::trigger_browser_download("haul-roads.dxf".to_owned(), bytes, "application/dxf", tr!("err-file-desc-haul-roads")),
            Err(error) => userspace_warn!("{error:#}"),
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let path = AsyncFileDialog::new()
                .add_filter("DXF", &["dxf"])
                .set_file_name("haul-roads.dxf")
                .save_file()
                .await?
                .into_path();
            Some(FileDialogAction::ExportHaulRoads { project: Box::new(project), path })
        });
    }

    /// The haul roads as a project of one layer of polylines, ready to write
    /// as DXF. `None` with no project open.
    pub(crate) fn haul_roads_project(&self) -> Option<crate::model::project::ProjectFile> {
        let document = self.workspace.active_document()?;
        let mut project = crate::model::project::new_empty(None);
        let layer = project.document.add_layer(tr!("haul-roads"), None, [0.7, 0.8, 0.9, 1.0], true, 0.0);
        for road in &document.haulage().roads {
            let id = project.document.allocate_object_id();
            let verts = document.haulage().points(road).into_iter().map(crate::model::PolyVertex::straight).collect();
            project.document.insert_object(crate::model::Object::Polyline {
                id,
                layer,
                verts,
                closed: false,
                color: crate::model::ObjectColor::ByLayer,
                fill: crate::model::FillStyle::Clear,
                line_weight: 3.0,
            });
        }
        Some(project)
    }

    pub(crate) fn choose_export_project_dxf(&mut self, project_runtime_id: u32) {
        self.commit_export_move_if_needed(project_runtime_id);
        if self.workspace.project_index_for_runtime_id(project_runtime_id).is_none() {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        self.start_browser_export(FileDialogAction::WebDownloadDxf {
            project_runtime_id,
            layer: None,
            file_name: format!("{}.dxf", tr!("common-project")),
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let path: PathBuf = AsyncFileDialog::new()
                .add_filter("DXF", &["dxf"])
                .set_file_name(format!("{}.dxf", tr!("common-project")))
                .save_file()
                .await?
                .into_path();
            Some(FileDialogAction::ExportProjectDxf { project_runtime_id, path })
        });
    }

    /// Save a schedule report the Calendar built: a save dialog on the
    /// desktop, a download in the browser.
    pub(crate) fn choose_export_schedule_report(&mut self, file_name: String, text: String) {
        #[cfg(target_arch = "wasm32")]
        Self::trigger_browser_download(file_name, text.into_bytes(), "text/csv", tr!("err-file-desc-schedule-report"));
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let path = AsyncFileDialog::new().add_filter("CSV", &["csv"]).set_file_name(&file_name).save_file().await?.into_path();
            Some(FileDialogAction::ExportScheduleReport { path, text })
        });
    }

    pub(crate) fn choose_export_block_model_csv(&mut self, id: BlockModelId) {
        let Some(model) = self.block_models.iter().find(|model| model.id == id) else {
            userspace_warn!("{}", tr!("cmd-file-selected-block-model-no-longer"));
            return;
        };
        let stem = Path::new(&model.name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("block_model");
        let default_name = format!("{stem}.csv");
        #[cfg(target_arch = "wasm32")]
        self.start_browser_export(FileDialogAction::WebDownloadBlockModelCsv {
            id,
            file_name: default_name,
            close_after: false,
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let path = AsyncFileDialog::new()
                .add_filter("CSV block model", &["csv"])
                .set_file_name(&default_name)
                .save_file()
                .await?
                .into_path();
            Some(FileDialogAction::ExportBlockModelCsv { id, path })
        });
    }

    pub(crate) fn choose_export_drill_hole_csv(&mut self, id: DrillHoleId) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id) else {
            userspace_warn!("{}", tr!("cmd-file-selected-drillhole-dataset-no-longer"));
            return;
        };
        let stem = drill_hole_export_stem(&dataset.name);
        #[cfg(target_arch = "wasm32")]
        self.start_browser_export(FileDialogAction::WebDownloadDrillHoleCsv { id, stem });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let default_name = format!("{stem}_collars.csv");
            self.spawn_file_dialog(async move {
                let path = AsyncFileDialog::new()
                    .add_filter("CSV drillhole bundle", &["csv"])
                    .set_file_name(&default_name)
                    .save_file()
                    .await?
                    .into_path();
                Some(FileDialogAction::ExportDrillHoleCsv { id, path })
            });
        }
    }

    /// The three tables are written beside the name that was chosen, since a
    /// bundle is one dataset and a reader expects its parts together.
    #[cfg(not(target_arch = "wasm32"))]
    fn export_drill_hole_csv_to_path(&mut self, id: DrillHoleId, path: PathBuf) -> Result<()> {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.trim_end_matches("_collars").to_owned())
            .unwrap_or_else(|| "drillholes".to_owned());
        let directory = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let display = directory.clone();
        let paths = ["collars", "survey", "intervals"].map(|suffix| directory.join(format!("{stem}_{suffix}.csv"))).to_vec();
        self.spawn_drill_hole_tables_write(
            id,
            tr!("cmd-file-exporting-name", name = stem.clone()),
            paths,
            |dataset| {
                let bundle = crate::model::formats::csv_drill_hole::write_bundle(dataset);
                vec![bundle.collars, bundle.survey, bundle.intervals]
            },
            move |result| match result {
                Ok(()) => userspace_log!("{}", tr!("cmd-file-exported-three-drillhole-csvs-path", path = display.display().to_string())),
                Err(error) => userspace_warn!("{}", tr!("cmd-file-drillhole-csv-export-failed-error", error = format!("{error:#}"))),
            },
        )
    }

    pub(crate) fn choose_export_corrections_worksheet(&mut self, id: DrillHoleId) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id) else {
            userspace_warn!("{}", tr!("cmd-file-selected-drillhole-dataset-no-longer"));
            return;
        };
        if dataset.dataset.corrections.is_empty() {
            userspace_warn!("{}", tr!("cmd-file-worksheet-no-corrections", name = dataset.name.to_owned()));
            return;
        }
        let stem = drill_hole_export_stem(&dataset.name);
        #[cfg(target_arch = "wasm32")]
        self.start_browser_export(FileDialogAction::WebDownloadCorrectionsWorksheet { id, stem });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let default_name = format!("{stem}_worksheet.csv");
            self.spawn_file_dialog(async move {
                let path = AsyncFileDialog::new()
                    .add_filter("CSV corrections worksheet", &["csv"])
                    .set_file_name(&default_name)
                    .save_file()
                    .await?
                    .into_path();
                Some(FileDialogAction::ExportCorrectionsWorksheet { id, path })
            });
        }
    }

    /// The worksheet goes to the chosen path, the corrections file beside it
    /// (see [`corrections_path_beside`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn export_corrections_worksheet_to_path(&mut self, id: DrillHoleId, mut path: PathBuf) -> Result<()> {
        let dataset = self
            .drill_holes
            .iter()
            .find(|item| item.id == id)
            .with_context(|| tr!("cmd-file-selected-drillhole-dataset-no-longer"))?;
        // The records may have been undone while the save dialog was open.
        if dataset.dataset.corrections.is_empty() {
            userspace_warn!("{}", tr!("cmd-file-worksheet-no-corrections", name = dataset.name.to_owned()));
            return Ok(());
        }
        if path.extension().is_none() {
            path.set_extension("csv");
        }
        let records = corrections_path_beside(&path);
        let message = tr!(
            "cmd-file-exported-worksheet-path",
            path = path.display().to_string(),
            records = records.display().to_string()
        );
        self.spawn_drill_hole_tables_write(
            id,
            tr!("cmd-file-exporting-name", name = file_name(&path).to_string()),
            vec![path, records],
            |dataset| {
                let tables = crate::model::formats::csv_drill_hole::write_worksheet(dataset);
                vec![tables.worksheet, tables.corrections]
            },
            move |result| match result {
                Ok(()) => userspace_log!("{message}"),
                Err(error) => userspace_warn!("{}", tr!("cmd-file-worksheet-export-failed-error", error = format!("{error:#}"))),
            },
        )
    }

    /// One drillhole dataset as it stands, copied for a background export.
    fn drill_hole_export_snapshot(&self, id: DrillHoleId) -> Result<crate::model::drill_hole::OpenDrillHoleDataset> {
        self.drill_holes
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .with_context(|| tr!("cmd-file-selected-drillhole-dataset-no-longer"))
    }

    /// Write the tables `tables` makes of one drillhole dataset in the
    /// background, the n-th to the n-th of `paths`, each atomically.
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_drill_hole_tables_write(
        &mut self,
        id: DrillHoleId,
        label: String,
        paths: Vec<PathBuf>,
        tables: fn(&crate::model::drill_hole::DrillHoleDataset) -> Vec<String>,
        done: impl FnOnce(Result<()>) + 'static,
    ) -> Result<()> {
        let snapshot = self.drill_hole_export_snapshot(id)?;
        self.spawn_job(
            label,
            // Anonymous, not keyed on the dataset: the bytes are already
            // copied, so unloading the source must not cancel the write.
            vec![crate::app::jobs::JobKey::Anonymous],
            move |cancel| {
                if cancel.is_cancelled() {
                    anyhow::bail!(crate::app::jobs::Cancelled);
                }
                let crate::model::OpenItem::DrillHole(item) = crate::model::OpenItem::DrillHole(Box::new(snapshot)).materialize()? else {
                    unreachable!()
                };
                for (path, text) in paths.iter().zip(tables(&item.dataset)) {
                    crate::model::atomic_file::write_atomic(path, |file| {
                        use std::io::Write as _;
                        file.write_all(text.as_bytes()).map_err(anyhow::Error::new)
                    })?;
                }
                Ok(())
            },
            move |_app, result| done(result),
        );
        Ok(())
    }

    /// As [`Self::spawn_drill_hole_tables_write`] for the browser: one
    /// download per table, the n-th named by the n-th of `file_names`.
    #[cfg(target_arch = "wasm32")]
    fn spawn_drill_hole_tables_download(
        &mut self,
        id: DrillHoleId,
        label: String,
        file_names: Vec<String>,
        tables: fn(&crate::model::drill_hole::DrillHoleDataset) -> Vec<String>,
        what: String,
        done: impl FnOnce(Result<()>) + 'static,
    ) -> Result<()> {
        let snapshot = self.drill_hole_export_snapshot(id)?;
        self.spawn_job(
            label,
            vec![crate::app::jobs::JobKey::Anonymous],
            move |cancel| {
                if cancel.is_cancelled() {
                    anyhow::bail!(crate::app::jobs::Cancelled);
                }
                let crate::model::OpenItem::DrillHole(item) = crate::model::OpenItem::DrillHole(Box::new(snapshot)).materialize()? else {
                    unreachable!()
                };
                Ok(tables(&item.dataset))
            },
            move |_app, result| {
                done(result.map(|texts| {
                    for (file_name, text) in file_names.into_iter().zip(texts) {
                        Self::trigger_browser_download(file_name, text.into_bytes(), "text/csv", what.clone());
                    }
                }))
            },
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn export_block_model_csv_to_path(&mut self, id: BlockModelId, mut path: PathBuf) -> Result<()> {
        if path.extension().is_none() {
            path.set_extension("csv");
        }
        let block_model = self
            .block_models
            .iter()
            .find(|model| model.id == id)
            .with_context(|| tr!("err-file-block-model-not-loaded"))?;
        let snapshot = block_model.clone();
        let display_path = path.clone();
        self.spawn_job(
            tr!("cmd-file-exporting-name", name = file_name(&path).to_string()),
            vec![crate::app::jobs::JobKey::BlockModel(id)],
            move |cancel| {
                if cancel.is_cancelled() {
                    anyhow::bail!(crate::app::jobs::Cancelled);
                }
                let crate::model::OpenItem::BlockModel(item) = crate::model::OpenItem::BlockModel(Box::new(snapshot)).materialize()? else {
                    unreachable!()
                };
                crate::model::atomic_file::write_atomic(&path, |file| {
                    crate::model::formats::csv_block_model::write(&item.model, &item.blocks, &item.renderable_block_indices, file).map_err(anyhow::Error::new)
                })
            },
            move |_app, result| match result {
                Ok(()) => userspace_log!("{}", tr!("cmd-file-exported-block-model-csv-path", path = display_path.display().to_string())),
                Err(error) => userspace_warn!("{}", tr!("cmd-file-block-model-csv-export-failed", error = format!("{error:#}"))),
            },
        );
        Ok(())
    }

    pub(crate) fn choose_export_layer_dxf(&mut self, layer: LayerId) {
        if self.has_pending_move_delta() {
            self.commit_pending_move();
        }
        let Some(project_index) = self.workspace.project_index_for_layer(layer) else {
            return;
        };
        let project = &self.workspace.projects[project_index];
        let project_runtime_id = project.runtime_id;
        let layer_name = project.project.document.layer(layer).map(|layer| layer.name.clone()).unwrap_or_else(|| tr!("common-layer"));
        let default_name = format!("{}.dxf", sanitize_file_stem(&layer_name));
        #[cfg(target_arch = "wasm32")]
        self.start_browser_export(FileDialogAction::WebDownloadDxf {
            project_runtime_id,
            layer: Some(layer),
            file_name: default_name,
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let path: PathBuf = AsyncFileDialog::new()
                .add_filter("DXF", &["dxf"])
                .set_file_name(&default_name)
                .save_file()
                .await?
                .into_path();
            Some(FileDialogAction::ExportLayerDxf { project_runtime_id, layer, path })
        });
    }

    pub(crate) fn choose_export_triangulation_as(&mut self, id: TriangulationId, format: MeshFormat) {
        let stem = self
            .triangulations
            .iter()
            .find(|t| t.id == id)
            .map(|triangulation| sanitize_file_stem(&triangulation.name))
            .unwrap_or_else(|| tr!("ws-menubar-triangulation"));
        #[cfg(target_arch = "wasm32")]
        {
            let (_, extension) = mesh_format_name_and_extension(format);
            let default_name = format!("{stem}.{extension}");
            self.start_browser_export(FileDialogAction::WebDownloadTriangulation {
                id,
                format,
                file_name: default_name,
                close_after: false,
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let (name, extension) = mesh_format_name_and_extension(format);
            let default_name = format!("{stem}.{extension}");
            let path: PathBuf = AsyncFileDialog::new()
                .add_filter(name, &[extension])
                .set_file_name(default_name)
                .save_file()
                .await?
                .into_path();
            Some(FileDialogAction::ExportTriangulation { id, path })
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn spawn_save_project_as_dialog(&mut self, project_runtime_id: u32) {
        if self.project_revert_is_pending(project_runtime_id) {
            userspace_warn!("{}", tr!("cmd-file-wait-project-revert-finish-before"));
            return;
        }
        if self.project_save_is_pending(project_runtime_id) {
            userspace_warn!("{}", tr!("cmd-file-wait-current-project-save-finish"));
            return;
        }
        if self.workspace.active_project().is_some_and(|project| project.runtime_id == project_runtime_id) {
            self.commit_pending_move();
        }
        if self.workspace.project_index_for_runtime_id(project_runtime_id).is_none() {
            return;
        }
        self.spawn_file_dialog(async move {
            let path: PathBuf = AsyncFileDialog::new()
                .add_filter("Project", &["omf"])
                .set_file_name(format!("{}.omf", tr!("common-untitled")))
                .save_file()
                .await?
                .into_path();
            Some(FileDialogAction::SaveProjectAs { project_runtime_id, path })
        });
    }

    pub(crate) fn spawn_export_viewport_image_dialog(&mut self) {
        #[cfg(target_arch = "wasm32")]
        self.start_browser_export(FileDialogAction::WebViewportImage(format!("{}.png", tr!("cmd-file-viewport"))));
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let path: PathBuf = AsyncFileDialog::new()
                .add_filter("PNG image", &["png"])
                .set_file_name(format!("{}.png", tr!("cmd-file-viewport")))
                .save_file()
                .await?
                .into_path();
            Some(FileDialogAction::ExportViewportImage(path))
        });
    }

    /// Save the project when its stored copy is missing or out of date.
    /// Returns false when Save As is still pending for a never-saved project.
    pub(crate) fn save_dirty_project(&mut self) -> Result<bool> {
        // The playback deck's column is not the project's: never saved.
        self.close_field_animation();
        if self.has_pending_move_delta() {
            self.commit_pending_move();
        }
        if self.editor.text_editing_enabled {
            anyhow::bail!(tr!("err-file-text-edit-save-project"));
        }
        let dirty_ids: Vec<u32> = self
            .workspace
            .active_project()
            .filter(|project| self.project_content_is_dirty(project.runtime_id) || project_needs_first_save(project))
            .map(|project| project.runtime_id)
            .into_iter()
            .collect();
        for runtime_id in dirty_ids {
            let save_as_required = cfg!(not(target_arch = "wasm32"))
                && self
                    .workspace
                    .project_index_for_runtime_id(runtime_id)
                    .and_then(|index| self.workspace.projects.get(index))
                    .is_some_and(|project| project.path.is_none());
            let read_only = self
                .workspace
                .project_index_for_runtime_id(runtime_id)
                .and_then(|index| self.workspace.projects.get(index))
                .is_some_and(|project| project.read_only.is_some());
            self.save_project(runtime_id)?;
            if read_only {
                // The read-only save dialog is open; Save As from it
                // re-enters the deferred-save flow, and Cancel cancels it.
                return Ok(false);
            }
            if save_as_required {
                // A pathless project has opened a native Save As dialog. Its
                // completion re-enters the deferred-save flow.
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Enter the fatal-shutdown state after an unrecoverable renderer
    /// failure. Unlike the ordinary exit path there is no working surface to
    /// draw confirmation dialogs on, so dirty work is preserved by writing
    /// recovery copies immediately; `about_to_wait` then exits once atomic
    /// background writers have settled.
    pub(crate) fn begin_fatal_shutdown(&mut self, reason: &str) {
        log::error!("{}", tr!("cmd-file-fatal-renderer-failure-reason", reason = reason.to_string()));
        userspace_warn!("{}", tr!("cmd-file-fatal-renderer-failure-reason", reason = reason.to_string()));
        // Fold any live move preview into the documents so the recovery
        // copies capture what the user last saw.
        if self.has_pending_move_delta() {
            self.commit_pending_move();
        }
        #[cfg(not(target_arch = "wasm32"))]
        match crate::app::io::data_path("recovery") {
            Ok(recovery_dir) => match self
                .workspace
                .active_project()
                .map(|project| project.runtime_id)
                .filter(|runtime_id| self.project_content_is_dirty(*runtime_id))
            {
                Some(runtime_id) => match self.omf_save_snapshot() {
                    Ok(snapshot) => match write_recovery_copy(snapshot, runtime_id, &recovery_dir) {
                        Ok(report) => {
                            for path in &report.written {
                                log::error!("{}", tr!("cmd-file-recovery-copy-written-path", path = path.display().to_string()));
                                userspace_warn!("{}", tr!("cmd-file-recovery-copy-written-path", path = path.display().to_string()));
                            }
                            for failure in &report.failures {
                                log::error!("{}", tr!("cmd-file-recovery-copy-failed-error", error = failure.to_string()));
                                userspace_warn!("{}", tr!("cmd-file-recovery-copy-failed-failure", failure = failure.to_string()));
                            }
                            log::error!("{}", tr!("cmd-file-recovery-copies-path-reopen-them", path = recovery_dir.display().to_string()));
                        }
                        Err(error) => {
                            log::error!("{}", tr!("cmd-file-could-not-write-recovery-copies", error = format!("{error:#}")));
                        }
                    },
                    Err(error) => log::error!("{}", tr!("cmd-file-could-not-snapshot-dirty-project", error = format!("{error:#}"))),
                },
                None => log::error!("{}", tr!("cmd-file-no-unsaved-project-content-nothing")),
            },
            Err(error) => {
                log::error!("{}", tr!("cmd-file-no-recovery-directory", error = format!("{error:#}")));
            }
        }
        #[cfg(target_arch = "wasm32")]
        log::error!("{}", tr!("cmd-file-browser-recovery-unavailable"));
        self.persist_session();
        self.fatal_shutdown = true;
        self.redraw_requested = true;
    }

    pub(crate) fn request_exit(&mut self) -> Result<()> {
        // Browser tabs are closed by the browser; shutting down leaves an unusable canvas.
        if cfg!(target_arch = "wasm32") {
            return Ok(());
        }
        self.exit_after_pending_saves = false;
        self.discard_changes_on_deferred_exit = false;
        if self.has_unsaved_changes_for_exit() {
            self.editor.exit_confirm_open = true;
            userspace_log!("{}", tr!("cmd-file-user-requested-exit-project-export"));
        } else if !self.pending_saves.is_empty() {
            self.exit_after_pending_saves = true;
            self.discard_changes_on_deferred_exit = true;
            self.redraw_requested = true;
            userspace_log!("{}", tr!("cmd-file-exit-deferred-exports"));
        } else {
            self.persist_session();
            self.close_requested = true;
            userspace_log!("{}", tr!("cmd-file-exit-requested-no-unsaved-changes"));
        }
        Ok(())
    }

    pub(crate) fn save_and_exit(&mut self) -> Result<()> {
        // Browser tabs are closed by the browser; shutting down leaves an unusable canvas.
        if cfg!(target_arch = "wasm32") {
            return Ok(());
        }
        self.exit_after_pending_saves = true;
        self.discard_changes_on_deferred_exit = false;
        let started = self.save_dirty_project()?;
        // The exit prompt has done its job either way: from here the deferred
        // exit is driven by whatever the save is waiting on, and a lossy-OMF
        // confirmation draws its own dialog on top.
        self.editor.exit_confirm_open = false;
        // `save_dirty_project` reporting true only means no Save As dialog is
        // outstanding. The write itself may still be running in the background,
        // and an OMF Incline Design cannot round-trip replaces the save with a
        // confirmation prompt - exiting on that alone quits without writing.
        if started && !self.project_save_is_in_flight() && self.pending_file_dialogs.is_empty() && !self.has_unsaved_changes_for_exit() {
            self.finish_deferred_exit();
        }
        Ok(())
    }

    pub(crate) fn exit_without_saving(&mut self) {
        // Browser tabs are closed by the browser; shutting down leaves an unusable canvas.
        if cfg!(target_arch = "wasm32") {
            return;
        }
        self.editor.exit_confirm_open = false;
        if !self.pending_saves.is_empty() {
            self.exit_after_pending_saves = true;
            self.discard_changes_on_deferred_exit = true;
            self.redraw_requested = true;
            userspace_log!("{}", tr!("cmd-file-exit-deferred-exports"));
            return;
        }
        self.exit_after_pending_saves = false;
        self.discard_changes_on_deferred_exit = false;
        self.persist_session();
        self.close_requested = true;
        userspace_log!("{}", tr!("cmd-file-user-chose-exit-without-saving"));
    }

    pub(crate) fn cancel_exit_request(&mut self) {
        self.exit_after_pending_saves = false;
        self.discard_changes_on_deferred_exit = false;
        self.editor.exit_confirm_open = false;
    }

    pub(crate) fn has_unsaved_changes_for_exit(&self) -> bool {
        self.workspace.active_project().is_some_and(|project| self.project_content_is_dirty(project.runtime_id)) || self.editor.text_editing_enabled
    }

    /// Whether a project write that has already been handed off is still
    /// running. Native writes sit in `pending_saves`; browser writes report
    /// back through `AppEvent::BrowserProjectSaved` instead.
    pub(crate) fn project_save_is_in_flight(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            !self.pending_saves.is_empty() || !self.browser_saves_pending.is_empty()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            !self.pending_saves.is_empty()
        }
    }

    pub(crate) fn try_finish_deferred_exit(&mut self) {
        if !self.exit_after_pending_saves || !self.pending_file_dialogs.is_empty() || self.project_save_is_in_flight() {
            return;
        }
        // The lossy-OMF confirmation is waiting on the user; re-entering the
        // save path here would reopen it every frame.
        if self.editor.lossy_save_confirm_open {
            return;
        }
        if self.discard_changes_on_deferred_exit {
            self.finish_deferred_exit();
            return;
        }
        match self.save_dirty_project() {
            Ok(true) if !self.has_unsaved_changes_for_exit() => self.finish_deferred_exit(),
            Ok(_) => {}
            Err(error) => {
                userspace_warn!("{}", tr!("cmd-file-could-not-finish-saving-before", error = format!("{error:#}")));
                self.cancel_exit_request();
            }
        }
    }

    fn finish_deferred_exit(&mut self) {
        self.exit_after_pending_saves = false;
        self.discard_changes_on_deferred_exit = false;
        self.editor.exit_confirm_open = false;
        self.persist_session();
        self.close_requested = true;
    }

    pub(crate) fn save_project(&mut self, runtime_id: u32) -> Result<()> {
        // The playback deck's column is not the project's: never saved.
        self.close_field_animation();
        #[cfg(not(target_arch = "wasm32"))]
        if self.project_revert_is_pending(runtime_id) {
            anyhow::bail!(tr!("err-file-wait-revert-save"));
        }
        let index = self.workspace.project_index_for_runtime_id(runtime_id).with_context(|| tr!("err-file-project-closed"))?;
        // An OMF 1 file, or one someone else has: the read-only save dialog
        // asks where to save instead.
        if !self.may_save_in_place(runtime_id) {
            return Ok(());
        }
        if !self.workspace.projects[index].lossy_save_warnings.is_empty() && !self.workspace.projects[index].lossy_save_confirmed {
            self.pending_lossy_save_as = None;
            self.editor.lossy_save_confirm_open = true;
            self.redraw_requested = true;
            return Ok(());
        }
        if self.workspace.active_index == Some(index) && self.has_pending_move_delta() {
            self.commit_pending_move();
        }
        self.ensure_project_has_no_pending_text_edit(index)?;
        #[cfg(target_arch = "wasm32")]
        {
            // Never saved: ask for its name first, where a desktop build asks
            // for its file. A first save already running reports itself below.
            if project_needs_first_save(&self.workspace.projects[index]) && !self.browser_saves_pending.contains(&runtime_id) {
                self.editor.browser_project_name = self.workspace.projects[index].project.metadata.name.trim_end_matches(".omf").to_owned();
                self.editor.naming_browser_project = Some(runtime_id);
                self.redraw_requested = true;
                return Ok(());
            }
            self.save_browser_project(runtime_id)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(path) = self.workspace.projects[index].path.clone() else {
                self.spawn_save_project_as_dialog(runtime_id);
                return Ok(());
            };
            if self
                .pending_saves
                .iter()
                .any(|save| matches!(save.kind, PendingSaveKind::Project { runtime_id: pending, .. } if pending == runtime_id) || save.path == path)
            {
                return Ok(());
            }
            let (snapshot_hash, snapshot_layer_hashes) = {
                let project = &self.workspace.projects[index];
                (project.current_content_hash(), project.working_layer_hashes())
            };
            let snapshot = self.omf_save_snapshot()?;
            let asset_token = self.project_asset_save_token();
            let kind = PendingSaveKind::Project {
                runtime_id,
                snapshot_hash,
                snapshot_layer_hashes,
                asset_token: Box::new(asset_token),
                close_after: false,
                save_as_previous_name: None,
            };
            self.spawn_project_write(kind, snapshot, path);
            Ok(())
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn save_browser_project(&mut self, runtime_id: u32) -> Result<()> {
        let index = self.workspace.project_index_for_runtime_id(runtime_id).with_context(|| tr!("err-file-project-closed"))?;
        // Once deletion has been confirmed, it owns this project's storage
        // lifecycle. A concurrent Save must not recreate the IndexedDB record
        // after the delete transaction completes.
        let stored_project_delete_pending = match &self.workspace.projects[index].persistence {
            crate::model::project::ProjectPersistence::BrowserRecord(project_id) => self.browser_deletes_pending.contains(project_id),
            _ => false,
        };
        if stored_project_delete_pending || self.browser_delete_after_save.contains(&runtime_id) {
            return Ok(());
        }
        if self.browser_saves_pending.contains(&runtime_id) {
            // A window a person can hit now the encode is off the UI thread.
            userspace_warn!("{}", crate::i18n::tr!("cmd-file-save-project-already-running-save"));
            return Ok(());
        }
        self.ensure_project_has_no_pending_text_edit(index)?;
        let project_id = match self.workspace.projects[index].persistence {
            crate::model::project::ProjectPersistence::BrowserRecord(id) => id,
            _ => uuid::Uuid::new_v4(),
        };
        let (snapshot_hash, snapshot_layer_hashes) = {
            let project = &self.workspace.projects[index];
            (project.current_content_hash(), project.working_layer_hashes())
        };
        let asset_token = self.project_asset_save_token();
        let snapshot = self.omf_save_snapshot()?;
        let name = snapshot.name.clone();
        let proxy = self.web_event_loop_proxy.clone().with_context(|| tr!("err-file-browser-loop-unavailable"))?;
        self.browser_saves_pending.insert(runtime_id);
        let workspace = self.workspace_generation;
        // Encoding has to run on a worker: writing OMF reads back every item
        // the eviction pass unloaded, and only a worker may wait on that read.
        // The IndexedDB write stays here, with the event loop it reports to.
        let compute = move |_cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| {
            formats::omf::to_bytes(snapshot, formats::omf::Compression::Archive, &progress.phase(0.0, 1.0))
        };
        let apply = move |_app: &mut App, encoded: Result<Vec<u8>>| {
            let record = encoded.map(|omf_bytes| crate::app::web_storage::BrowserProjectRecord {
                id: project_id,
                name,
                omf_bytes,
                saved_at_ms: js_sys::Date::now() as u64,
            });
            write_browser_project_record(
                proxy,
                BrowserSaveResult {
                    runtime_id,
                    project_id,
                    snapshot_hash,
                    snapshot_layer_hashes,
                    asset_token,
                    workspace,
                },
                record,
            );
        };
        self.spawn_job_reporting_progress(
            tr!("cmd-file-saving-browser-storage"),
            vec![crate::app::jobs::JobKey::BrowserProjectSave { runtime_id }],
            compute,
            apply,
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_project_write(&mut self, kind: PendingSaveKind, snapshot: formats::omf::ProjectSnapshot, path: PathBuf) {
        let (ticket, progress) = self.begin_reported_task(save_label(&kind, &path));
        let (result_tx, result_rx) = mpsc::channel();
        self.pending_saves.push(PendingSave {
            ticket,
            console_report: crate::logging::retain_current_report(),
            kind,
            path: path.clone(),
            result_rx,
        });
        let window = self.window.clone();
        crate::app::jobs::spawn_io_task(move || {
            let result = crate::app::jobs::run_compute_catching_panic(|| {
                formats::omf::write_path(snapshot, &path, &progress.phase(0.0, 1.0)).with_context(|| tr!("err-file-save-project-failed", path = path.display().to_string()))
            });
            let _ = result_tx.send(result);
            if let Some(window) = window {
                window.request_redraw();
            }
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_dxf_write(&mut self, snapshot: project::ProjectFile, layer: Option<LayerId>, path: PathBuf, description: String) {
        let kind = PendingSaveKind::DxfExport { description };
        let (ticket, _progress) = self.begin_reported_task(save_label(&kind, &path));
        let (result_tx, result_rx) = mpsc::channel();
        self.pending_saves.push(PendingSave {
            ticket,
            console_report: crate::logging::retain_current_report(),
            kind,
            path: path.clone(),
            result_rx,
        });
        let window = self.window.clone();
        crate::app::jobs::spawn_io_task(move || {
            // The DXF writer builds and writes the whole drawing in one call,
            // so there is nothing to count: the bar stays a marquee.
            let result = crate::app::jobs::run_compute_catching_panic(|| match layer {
                Some(layer) => formats::dxf::export_layer(&snapshot, layer, &path),
                None => formats::dxf::export_project(&snapshot, &path),
            });
            let _ = result_tx.send(result);
            if let Some(window) = window {
                window.request_redraw();
            }
        });
    }

    pub(super) fn ensure_project_has_no_pending_text_edit(&self, project_index: usize) -> Result<()> {
        if self.editor.text_editing_enabled
            && self
                .editor
                .editing_labels_id
                .and_then(|object_id| self.workspace.project_index_for_object(object_id))
                .or(self.workspace.active_index)
                == Some(project_index)
        {
            anyhow::bail!(tr!("err-file-text-edit-save-this"));
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_project_save_path_available(&self, project_index: usize, path: &Path) -> Result<()> {
        let runtime_id = self.workspace.projects[project_index].runtime_id;
        if self.project_save_is_pending(runtime_id) {
            anyhow::bail!(tr!("err-file-wait-save"));
        }
        self.ensure_save_path_not_pending(path)?;
        if self
            .workspace
            .projects
            .iter()
            .enumerate()
            .any(|(index, project)| index != project_index && project.path.as_deref() == Some(path))
        {
            anyhow::bail!(tr!("err-file-path-in-use", path = path.display().to_string()));
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn save_path_is_pending(&self, path: &Path) -> bool {
        self.pending_saves.iter().any(|save| save.path == path) || self.pending_project_open_paths.contains(path)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_save_path_not_pending(&self, path: &Path) -> Result<()> {
        if self.save_path_is_pending(path) {
            anyhow::bail!(tr!("err-file-operation-in-progress", path = path.display().to_string()));
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn project_save_is_pending(&self, runtime_id: u32) -> bool {
        self.pending_saves.iter().any(|save| {
            matches!(
                save.kind,
                PendingSaveKind::Project {
                    runtime_id: pending,
                    ..
                } if pending == runtime_id
            )
        })
    }

    /// A running file write cannot be cancelled safely. Remember the close
    /// request on that write and finish it only after the result is known.
    #[cfg(not(target_arch = "wasm32"))]
    fn defer_project_close_until_save_finishes(&mut self, runtime_id: u32) -> bool {
        let mut deferred = false;
        for save in &mut self.pending_saves {
            if let PendingSaveKind::Project {
                runtime_id: pending, close_after, ..
            } = &mut save.kind
                && *pending == runtime_id
            {
                *close_after = true;
                deferred = true;
                break;
            }
        }
        if deferred {
            self.editor.pending_close_project = None;
        }
        deferred
    }

    pub(crate) fn request_close_project(&mut self, runtime_id: u32) {
        #[cfg(target_arch = "wasm32")]
        if !self.browser_project_loads_pending.is_empty() {
            userspace_warn!("{}", tr!("cmd-file-wait-current-project-switch-finish"));
            return;
        }
        let Some(index) = self.workspace.project_index_for_runtime_id(runtime_id) else {
            return;
        };
        #[cfg(target_arch = "wasm32")]
        {
            if self.project_content_is_dirty(runtime_id) || project_needs_first_save(&self.workspace.projects[index]) || self.editor.text_editing_enabled {
                self.editor.pending_close_project = Some(runtime_id);
            } else {
                self.close_project(runtime_id);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.defer_project_close_until_save_finishes(runtime_id) {
            userspace_log!("{}", tr!("cmd-file-project-closes-after-save"));
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.project_content_is_dirty(runtime_id) || self.pending_text_edit_project_index() == Some(index) {
            self.editor.pending_close_project = Some(runtime_id);
        } else {
            self.close_project(runtime_id);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_pending_project_actions(&mut self) -> Result<()> {
        let Some(runtime_id) = self.editor.pending_close_project else {
            return Ok(());
        };
        if self.project_save_is_pending(runtime_id) {
            return Ok(());
        }
        if self.project_content_is_dirty(runtime_id)
            || self
                .workspace
                .project_index_for_runtime_id(runtime_id)
                .is_some_and(|index| self.pending_text_edit_project_index() == Some(index))
        {
            return Ok(());
        }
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

    #[cfg(not(target_arch = "wasm32"))]
    fn project_revert_is_pending(&self, runtime_id: u32) -> bool {
        self.pending_jobs.iter().any(|job| {
            job.keys.iter().any(|key| {
                matches!(
                    key,
                    crate::app::jobs::JobKey::Project {
                        runtime_id: pending,
                        ..
                    } if *pending == runtime_id
                )
            })
        })
    }

    /// Revert a project to its last saved state by re-parsing it from disk. The
    /// reload happens on a job thread; the swap preserves the project's slot,
    /// active status, and loaded-layer set (matched by stable local layer id).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn discard_project_changes(&mut self, runtime_id: u32) -> Result<()> {
        self.editor.pending_discard_project = None;
        let index = self.workspace.project_index_for_runtime_id(runtime_id).with_context(|| tr!("err-file-project-closed"))?;
        if self.pending_saves.iter().any(|save| {
            matches!(
                save.kind,
                PendingSaveKind::Project {
                    runtime_id: pending,
                    ..
                } if pending == runtime_id
            )
        }) {
            anyhow::bail!(tr!("err-file-wait-save-discard"));
        }
        // Confirmation commits the intent to abandon any current draft. Do
        // this before capturing the job revision; cancelling a new text/move
        // draft may itself restore the document and advance that revision.
        if self.workspace.active_index == Some(index) {
            self.clear_editor_transient_state();
        }
        let path = self.workspace.projects[index].path.clone().with_context(|| tr!("err-file-revert-never-saved"))?;
        // Keyed to the current revision: if the user keeps editing while the
        // file re-parses, the stale revert is dropped instead of clobbering.
        let document_revision = self.workspace.projects[index].project.document.revision();
        let expected_hash = self.workspace.projects[index].current_content_hash();

        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| {
            if cancel.is_cancelled() {
                anyhow::bail!(crate::app::jobs::Cancelled);
            }
            let source_name = file_name(&path);
            let bundle = formats::omf::from_path(&source_name, &path, &progress.phase(0.0, 1.0))?;
            Ok((path, source_name, bundle))
        };
        let apply = move |app: &mut App, result: Result<(PathBuf, String, formats::omf::ImportBundle)>| {
            let (path, source_name, bundle) = match result {
                Ok(loaded) => loaded,
                Err(error) => {
                    userspace_warn!("{}", tr!("cmd-file-could-not-reload-project-from", error = format!("{error:#}")));
                    return;
                }
            };
            let Some(index) = app.workspace.project_index_for_runtime_id(runtime_id) else {
                return;
            };
            if app.workspace.projects[index].current_content_hash() != expected_hash {
                userspace_warn!("{}", tr!("cmd-file-discard-cancelled-project-changed"));
                return;
            }
            app.apply_opened_omf_bundle(Some(path.clone()), source_name, bundle, ViewOnOpen::Keep);
            userspace_log!("{}", tr!("cmd-file-discarded-changes-reloaded-path", path = path.display().to_string()));
        };
        self.spawn_job_reporting_progress(
            tr!("cmd-file-reverting-project"),
            vec![crate::app::jobs::JobKey::Project { runtime_id, document_revision }],
            compute,
            apply,
        );
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn request_discard_layer_changes(&mut self, layer_id: LayerId) {
        let Some(index) = self.workspace.project_index_for_layer(layer_id) else {
            return;
        };
        let project = &self.workspace.projects[index];
        if project.path.is_none() || !project.dirty_layer_ids().contains(&layer_id) {
            return;
        }
        if self.pending_saves.iter().any(|save| {
            matches!(
                save.kind,
                PendingSaveKind::Project {
                    runtime_id: pending,
                    ..
                } if pending == project.runtime_id
            )
        }) || self.project_revert_is_pending(project.runtime_id)
        {
            userspace_warn!("{}", tr!("cmd-file-wait-project-operation-finish-before"));
            return;
        }
        if let Some(layer) = project.project.document.layer(layer_id) {
            self.editor.pending_discard_layer = Some((layer_id, layer.name.clone()));
        }
    }

    /// Restore one layer from disk while carrying every other dirty layer into
    /// the freshly parsed project. Rebuilding from the saved project also handles
    /// newly created target layers correctly: if no saved layer has that local
    /// id, confirming discard removes it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn discard_layer_changes(&mut self, layer_id: LayerId) -> Result<()> {
        self.editor.pending_discard_layer = None;
        let index = self.workspace.project_index_for_layer(layer_id).with_context(|| tr!("err-file-layer-closed"))?;
        let runtime_id = self.workspace.projects[index].runtime_id;
        if self.pending_saves.iter().any(|save| {
            matches!(
                save.kind,
                PendingSaveKind::Project {
                    runtime_id: pending,
                    ..
                } if pending == runtime_id
            )
        }) || self.project_revert_is_pending(runtime_id)
        {
            anyhow::bail!(tr!("err-file-wait-operation-discard"));
        }

        const LOCAL_MASK: u64 = u32::MAX as u64;
        let target_local_id = layer_id.0 & LOCAL_MASK;
        let active_layer_local_id = (self.workspace.active_index == Some(index))
            .then_some(self.editor.active_layer)
            .flatten()
            .map(|active| active.0 & LOCAL_MASK);
        if self.workspace.active_index == Some(index) {
            self.clear_editor_transient_state();
        }

        let project = &self.workspace.projects[index];
        let path = project.path.clone().with_context(|| tr!("err-file-layers-never-saved"))?;
        let target_name = project
            .project
            .document
            .layer(layer_id)
            .map(|layer| layer.name.clone())
            .unwrap_or_else(|| tr!("common-layer"));
        let document_revision = project.project.document.revision();
        let content_epoch = project.content.epoch();

        // Convert the current document back to portable ids, then retain only
        // snapshots for other dirty layers. The target is deliberately omitted
        // so the copy loaded from disk wins.
        let preserved_local_ids = project
            .dirty_layer_ids()
            .into_iter()
            .map(|dirty| dirty.0 & LOCAL_MASK)
            .filter(|local| *local != target_local_id)
            .collect::<std::collections::HashSet<_>>();
        let mut portable_current = project.project.clone();
        portable_current.document.apply_runtime_namespace(0);
        // The reload below has to build on this same live registry, not a
        // fresh one decoded from the file, or `preserved_layers`' folder ids
        // would dangle.
        let live_folders = portable_current.folders.clone();
        // Scenarios are not layers: the reload keeps the live ones too.
        let live_optimization = portable_current.optimization.clone();
        let preserved_deferred = portable_current.document.deferred_layers.clone();
        let preserved_layers: Vec<LayerSnapshot> = portable_current
            .document
            .layers()
            .iter()
            .enumerate()
            .filter(|(_, layer)| preserved_local_ids.contains(&layer.id.0))
            .map(|(layer_index, layer)| {
                let objects = portable_current
                    .document
                    .objects()
                    .iter()
                    .enumerate()
                    .filter(|(_, object)| object.layer() == layer.id)
                    .map(|(object_index, object)| (object_index, object.clone()))
                    .collect();
                (layer_index, layer.clone(), objects)
            })
            .collect();

        let compute = move |cancel: &crate::app::jobs::CancelFlag| {
            if cancel.is_cancelled() {
                anyhow::bail!(crate::app::jobs::Cancelled);
            }
            let source_name = file_name(&path);
            let progress = crate::model::progress::Progress::new();
            let bundle = formats::omf::from_path(&source_name, &path, &progress.phase(0.0, 1.0))?;
            let mut design = project::new_empty(Some(path.clone()));
            design.metadata.name = bundle.project_name;
            // The live registry, not the file's, decides which folders exist:
            // a folder deleted since the last save must stay gone even
            // though the file on disk still names it.
            design.folders = live_folders;
            let scenarios_json = |file: &crate::model::optimization::ScenarioFile| {
                serde_json::to_string(&(&file.scenarios, &file.report_columns, &file.animation_speed, &file.schedule_columns, &file.constants)).unwrap_or_default()
            };
            let optimization_diverges = scenarios_json(&live_optimization) != scenarios_json(&bundle.optimization.unwrap_or_default());
            design.optimization = live_optimization;
            let folder_map = reloaded_folder_map(&design.folders, &bundle.folders);
            for imported in &bundle.designs {
                design.document.merge_reserve_fields_from(&imported.document);
                design.document.merge_solids_from(&imported.document);
                design.document.merge_schedule_from(&imported.document);
                design.document.merge_haulage_from(&imported.document);
            }
            for imported in bundle.designs {
                project::merge_document_preserve_ids(&mut design.document, &imported.document, &folder_map);
            }
            // `open_project` below is about to mark this registry saved. It is
            // the live one, not the file's, so capture whether the two differ
            // while both are still in hand; `apply` re-dirties after the fact.
            let folders_diverge = folders_diverge_from_file(&design.folders, &bundle.folders) || optimization_diverges;
            Ok((path, design, folders_diverge))
        };
        let apply = move |app: &mut App, result: Result<(PathBuf, project::ProjectFile, bool)>| {
            let (path, project, folders_diverge) = match result {
                Ok(loaded) => loaded,
                Err(error) => {
                    userspace_warn!("{}", tr!("cmd-file-could-not-reload-layer-from", error = format!("{error:#}")));
                    return;
                }
            };
            let Some(index) = app.workspace.project_index_for_runtime_id(runtime_id) else {
                return;
            };
            if reload_is_stale(document_revision, content_epoch, &app.workspace.projects[index]) {
                userspace_warn!("{}", tr!("cmd-file-layer-discard-was-cancelled-because"));
                return;
            }
            let mut replacement = match project::open_project(Some(path), project) {
                Ok(project) => project,
                Err(error) => {
                    userspace_warn!("{}", tr!("cmd-file-could-not-restore-layer-from", error = format!("{error:#}")));
                    return;
                }
            };
            // `open_project` just marked the live folder registry and scenarios
            // saved. Put that work back into unsaved state so it is not lost
            // silently the next time the project closes.
            if folders_diverge {
                replacement.touch_content();
            }
            for (layer_index, layer, objects) in preserved_layers {
                let id = layer.id;
                replacement.project.document.replace_layer_snapshot(layer_index, layer, objects);
                if let Some(stored) = preserved_deferred.get(&id) {
                    replacement.project.document.deferred_layers.insert(id, stored.clone());
                }
            }

            let was_active = app.workspace.active_index == Some(index);
            if was_active {
                app.clear_editor_transient_state();
            }
            app.cancel_jobs(|key| {
                matches!(
                    key,
                    crate::app::jobs::JobKey::Project {
                        runtime_id: dependency_id,
                        ..
                    } if *dependency_id == runtime_id
                )
            });
            app.history.remove_project(runtime_id);
            let Some(new_runtime_id) = app.workspace.replace_project(index, replacement) else {
                return;
            };
            if was_active {
                app.history.activate(new_runtime_id);
                // Loads started for the project as it was belong to the old
                // runtime id.
                app.cancel_drill_hole_loads_for_other_projects();
                app.editor.active_layer = active_layer_local_id.and_then(|local_id| {
                    app.workspace.projects[index]
                        .project
                        .document
                        .layers()
                        .iter()
                        .find(|layer| layer.id.0 & LOCAL_MASK == local_id)
                        .map(|layer| layer.id)
                });
            }
            app.invalidate_geometry();
            userspace_log!("{}", tr!("cmd-file-discarded-changes-layer-target-name", target_name = target_name.to_string()));
        };
        self.spawn_job(
            tr!("cmd-file-reverting-layer"),
            vec![crate::app::jobs::JobKey::Project { runtime_id, document_revision }],
            compute,
            apply,
        );
        Ok(())
    }

    pub(crate) fn save_and_close_project(&mut self, runtime_id: u32) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.defer_project_close_until_save_finishes(runtime_id) {
            return Ok(());
        }
        self.editor.pending_close_project = Some(runtime_id);
        self.save_project(runtime_id)?;
        #[cfg(not(target_arch = "wasm32"))]
        return self.finish_pending_project_actions();
        #[cfg(target_arch = "wasm32")]
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn delete_browser_project(&mut self, runtime_id: u32) -> Result<()> {
        let index = self
            .workspace
            .project_index_for_runtime_id(runtime_id)
            .with_context(|| tr!("err-file-browser-project-closed"))?;
        if self.browser_saves_pending.contains(&runtime_id) {
            self.browser_delete_after_save.insert(runtime_id);
            self.editor.pending_close_project = None;
            return Ok(());
        }

        let persistence = self.workspace.projects[index].persistence.clone();
        let crate::model::project::ProjectPersistence::BrowserRecord(project_id) = persistence else {
            self.close_project(runtime_id);
            return Ok(());
        };
        self.start_browser_project_delete(project_id, Some(runtime_id))
    }

    #[cfg(target_arch = "wasm32")]
    fn start_browser_project_delete(&mut self, project_id: crate::model::project::ProjectId, runtime_id: Option<u32>) -> Result<()> {
        let proxy = self.web_event_loop_proxy.clone().with_context(|| tr!("err-file-browser-loop-unavailable"))?;
        if !self.browser_deletes_pending.insert(project_id) {
            self.editor.pending_close_project = None;
            return Ok(());
        }
        self.editor.pending_close_project = None;
        wasm_bindgen_futures::spawn_local(async move {
            let result = crate::app::web_storage::delete_project(project_id).await;
            let _ = proxy.send_event(crate::app::AppEvent::BrowserProjectDeleted { project_id, runtime_id, result });
        });
        Ok(())
    }

    pub(crate) fn close_project(&mut self, runtime_id: u32) {
        #[cfg(target_arch = "wasm32")]
        if !self.browser_project_loads_pending.is_empty() {
            userspace_warn!("{}", tr!("cmd-file-wait-current-project-switch-finish"));
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.defer_project_close_until_save_finishes(runtime_id) {
            userspace_warn!("{}", tr!("cmd-file-the-project-closes-after-save"));
            return;
        }
        let Some(index) = self.workspace.project_index_for_runtime_id(runtime_id) else {
            return;
        };
        self.cancel_jobs(|key| {
            matches!(
                key,
                crate::app::jobs::JobKey::Project {
                    runtime_id: dependency_id,
                    ..
                } if *dependency_id == runtime_id
            )
        });
        self.editor.pending_close_project = None;
        let was_active = self.workspace.active_index == Some(index);
        if was_active {
            #[cfg(not(target_arch = "wasm32"))]
            if self.editor.remove_project_after_close {
                if let Some(path) = self.workspace.projects[index].path.as_ref() {
                    self.tracked_project_paths.retain(|tracked| tracked != path);
                }
                self.editor.remove_project_after_close = false;
            }
            #[cfg(target_arch = "wasm32")]
            if self.editor.remove_project_after_close {
                self.editor.remove_project_after_close = false;
                if let Err(error) = self.delete_browser_project(runtime_id) {
                    userspace_warn!("{}", tr!("cmd-file-could-not-remove-browser-project", error = format!("{error:#}")));
                }
                return;
            }
            self.clear_project_owned_data();
            self.startup_dialog_dismissed = false;
            self.persist_session();
            userspace_log!("{}", tr!("cmd-file-closed-project-runtime-id-runtime", runtime_id = runtime_id.to_string()));
            self.invalidate_geometry();
            // The scene the camera was framed on is gone, and the splash is
            // back: reset to the same view the app starts on.
            self.fit_view_to_extents();
            return;
        }
        self.history.remove_project(runtime_id);
        self.workspace.projects.remove(index);
        match self.workspace.active_index {
            Some(_) if was_active => self.workspace.active_index = None,
            Some(active) if active > index => self.workspace.active_index = Some(active - 1),
            _ => {}
        }
        // The closed project's drillhole loads stop here, with a line each.
        self.cancel_drill_hole_loads_for_other_projects();
        if was_active {
            self.history.deactivate();
            self.clear_editor_transient_state();
            self.startup_dialog_dismissed = false;
        } else {
            self.editor.selected_handles.retain(|handle| match handle {
                crate::model::SceneEntityId::Object(id) => self.workspace.project_index_for_object(*id).is_some(),
                _ => true,
            });
        }
        self.persist_session();
        userspace_log!("{}", tr!("cmd-file-closed-project-runtime-id-runtime", runtime_id = runtime_id.to_string()));
        self.invalidate_geometry();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn pending_text_edit_project_index(&self) -> Option<usize> {
        if !self.editor.text_editing_enabled {
            return None;
        }
        self.editor
            .editing_labels_id
            .and_then(|object_id| self.workspace.project_index_for_object(object_id))
            .or(self.workspace.active_index)
    }

    fn commit_export_move_if_needed(&mut self, project_runtime_id: u32) {
        if self.move_session_original.as_ref().is_some_and(|session| session.project_runtime_id == project_runtime_id) {
            self.commit_pending_move();
        }
    }
}

/// Normalize a browser project's name to a portable file stem, with any
/// `.omf` typed after it taken off: a project is named as a desktop one is
/// after its file, without the extension, which is added only where a file is
/// written. The naming dialog rejects blank input; the fallback keeps this
/// safe for other callers.
#[cfg(target_arch = "wasm32")]
fn sanitize_project_name(name: &str) -> String {
    let mut stem = name.trim();
    while stem.len() >= ".omf".len() {
        let suffix_start = stem.len() - ".omf".len();
        let Some(suffix) = stem.get(suffix_start..) else {
            break;
        };
        if !suffix.eq_ignore_ascii_case(".omf") {
            break;
        }
        stem = stem.get(..suffix_start).unwrap_or_default().trim_end();
    }
    if stem.is_empty() { tr!("common-project") } else { sanitize_file_stem(stem) }
}

/// Replace characters that are invalid in filenames across Windows, macOS, and
/// Linux. Falls back to `"layer"` when the result is empty (e.g. a blank name).
fn sanitize_file_stem(name: &str) -> String {
    const INVALID: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
    let cleaned: String = name.trim().chars().map(|c| if INVALID.contains(&c) { '_' } else { c }).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { tr!("common-layer") } else { trimmed.to_string() }
}

/// Show `path` in the platform's file manager.
///
/// Windows and macOS both have a way of opening the containing folder with the
/// file itself picked out, which is what makes this more useful than reading
/// the path off the title bar. Elsewhere there is no portable way to ask for
/// that - the freedesktop `ShowItems` interface needs a session bus and a file
/// manager that implements it - so the folder is opened and the file is left
/// for the user to spot.
///
/// The launcher is spawned rather than waited on: it hands the request to an
/// already-running file manager and its exit says nothing useful. Windows
/// `explorer.exe` in particular exits non-zero on success.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn show_in_file_manager(path: &Path) -> Result<()> {
    use std::process::Command;

    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("explorer.exe");
        // No space after the comma: `explorer` reads one as part of the path.
        command.arg(format!("/select,{}", path.display()));
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg("-R").arg(path);
        command
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = {
        let folder = path.parent().unwrap_or(Path::new("."));
        let mut command = Command::new("xdg-open");
        command.arg(folder);
        command
    };

    command.spawn().with_context(|| tr!("err-file-show-in-manager", path = path.display().to_string()))?;
    Ok(())
}

/// What the completion handler needs, carried across the encode job.
#[cfg(target_arch = "wasm32")]
struct BrowserSaveResult {
    runtime_id: u32,
    workspace: u64,
    project_id: crate::model::project::ProjectId,
    snapshot_hash: u64,
    snapshot_layer_hashes: std::collections::HashMap<u64, u64>,
    asset_token: crate::model::project::SaveToken,
}

/// Hand an encoded project to IndexedDB, a plain promise on the UI thread's
/// microtask queue. A failed encode takes the same exit, so the bookkeeping
/// has one.
#[cfg(target_arch = "wasm32")]
fn write_browser_project_record(
    proxy: winit::event_loop::EventLoopProxy<crate::app::AppEvent>,
    save: BrowserSaveResult,
    record: Result<crate::app::web_storage::BrowserProjectRecord>,
) {
    let BrowserSaveResult {
        runtime_id,
        project_id,
        snapshot_hash,
        snapshot_layer_hashes,
        asset_token,
        workspace,
    } = save;
    let record = match record {
        Ok(record) => record,
        Err(error) => {
            let _ = proxy.send_event(crate::app::AppEvent::BrowserProjectSaved {
                runtime_id,
                project_id,
                snapshot_hash,
                snapshot_layer_hashes,
                asset_token,
                workspace,
                result: Err(format!("{error:#}")),
            });
            return;
        }
    };
    wasm_bindgen_futures::spawn_local(async move {
        let result = crate::app::web_storage::put_project(&record).await;
        let _ = proxy.send_event(crate::app::AppEvent::BrowserProjectSaved {
            runtime_id,
            project_id,
            snapshot_hash,
            snapshot_layer_hashes,
            asset_token,
            workspace,
            result,
        });
    });
}
