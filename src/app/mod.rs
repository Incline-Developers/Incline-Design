pub(crate) mod blast; // Drill & Blast's charging and pattern reviews
pub(crate) mod canvas; // Handles anything to do with dragging and stuff
pub(crate) mod commands; // Handles UI commands
pub(crate) mod data_references; // OMF files whose contents every project shows, read-only
pub(crate) mod events; // Handles window events
pub(crate) mod explorer_preview; // The explorer's hover card: a turning picture of the row under the pointer
pub(crate) mod geophysics; // Geophysics files linked to drill-hole datasets
#[cfg(target_arch = "wasm32")]
pub(crate) mod geophysics_web;
pub(crate) mod haulage_pipeline; // The Haulage workspace's Setup run/invalidation model
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod headless; // `incline-design mcp --headless`: Incline with no window, for one MCP client
pub(crate) mod io; /* Handles session serialisation */
pub(crate) mod jobs; // Reusable background-compute job queue
pub(crate) mod mcp; // The MCP server: started and stopped to follow Preferences, its requests answered here
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod mcp_tools; // The MCP server's tools
pub(crate) mod memory; // Allocator settings, and browser address-space budgeting for large allocations
pub(crate) mod memory_usage; // The status bar's memory and per-core CPU readouts
pub(crate) mod panel_windows; // Panels popped out of the main window into windows of their own
pub(crate) mod planning_pipeline; // The Solids workspace's six-stage run/invalidation model
pub(crate) mod project_lock; // Read-only projects, and the lock a project file is edited under
pub(crate) mod schedule_animation; // Schedule Animate's derived, scrubbed geometry
pub(crate) mod schedule_pipeline; // The Schedule workspace's Setup run/invalidation model
pub(crate) mod schedule_publish; // A validated solution, translated into the shared calculated schedule
pub(crate) mod schedule_run; // Run Period / Run All Periods: capture, solve, publish, currentness
pub(crate) mod schedule_solve; // One schedule run: validation, the hourly dispatch, and Improve where built
pub(crate) mod scip_blend; // Improve: the SCIP solve of one owned blended model, on the run's worker thread
pub(crate) mod step_pipeline; // The run/invalidation core shared by the Schedule and Haulage Setup pipelines
pub(crate) mod tie_in; // Drill & Blast's tie-in and initiation point
pub(crate) mod video_export; // Animate played through the viewport into a video file
pub(crate) mod water; // Water runs: a storm over a surface, each in a tab of its own
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_download;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_storage;
pub(crate) mod window_frame; // The window's own title bar: its state, title and actions

#[cfg(target_arch = "wasm32")]
use std::rc::Rc;
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::Result;
use glam::DVec3;
use web_time::Instant;
#[cfg(target_arch = "wasm32")]
use winit::event_loop::EventLoopProxy;
#[cfg(target_os = "linux")]
use winit::platform::wayland::WindowAttributesExtWayland;
#[cfg(target_arch = "wasm32")]
use winit::platform::web::WindowAttributesExtWebSys;
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, *},
    event_loop::ControlFlow,
    keyboard::ModifiersState,
    window::{Icon, Window},
};

#[cfg(target_arch = "wasm32")]
use crate::app::commands::omf::ViewOnOpen;
#[cfg(target_arch = "wasm32")]
use crate::userspace_error;
use crate::{
    app::commands::file::PendingFileDialog,
    model::{
        Command, Document, EditTarget, ItemRef, ItemStyle, LayerId, Object, ObjectId, SceneEntityId, SectionKind, StepEffects,
        block_model::{BlockModelSource, OpenBlockModel},
        drill_hole::{CollarRotation, DrillHoleRef, HolePlacement, OpenDrillHoleDataset},
        project::{OpenProject, ProjectStore, SaveToken},
        raster::OpenRasterTexture,
        spatial::ObjectSnapIndex,
        triangulation::{OpenTriangulation, TriangulationId},
    },
    rendering::graphics::Graphics,
    ui::state::{EditorState, UiBlockModelEntry, UiDrillHoleEntry, UiLayerEntry, UiPointCloudEntry, UiProjectEntry, UiProjectView, UiTrackedProjectEntry, UiTriangulationEntry},
    userspace_log, userspace_warn,
};

pub(crate) const PICK_THRESHOLD_PX: f32 = 8.0;

/// Cursor radius, in logical pixels, for grabbing an individual vertex with the
/// Move tool. Deliberately tight - just outside the drawn vertex marker - so a
/// vertex only grabs when the cursor is genuinely on it.
pub(crate) const MOVE_VERTEX_PICK_PX: f32 = 6.0;

/// Ceiling on how often a browser drag-resize reconfigures the surface and
/// rebuilds its attachments, whatever the configured resize cap. Matches the
/// lowest cap the properties panel offers, so it never contradicts a setting
/// the user can see.
const WEB_RESIZE_FRAME_RATE_CAP: u32 = 20;

/// How still the window must be for a drag-resize to count as finished.
const RESIZE_SETTLE_DELAY: Duration = Duration::from_millis(120);

/// Step the surface size is rounded up to while a drag is still moving.
/// Wide enough that dragging an edge crosses few steps, narrow enough that
/// the browser scaling the slightly oversized buffer onto the canvas is not
/// noticeable - at most this many pixels across the window.
const DRAG_SURFACE_QUANTUM: u32 = 64;

/// The surface extent to configure mid-drag, along one axis.
///
/// Grows as soon as the window outgrows the buffer, but shrinks only once the
/// window is two steps smaller, so jiggling an edge back and forth across a
/// step boundary does not reallocate on every frame. Returning the current
/// extent unchanged is what makes the reconfiguration a no-op.
fn drag_surface_extent(current: u32, requested: u32) -> u32 {
    if requested > current || current.saturating_sub(requested) >= 2 * DRAG_SURFACE_QUANTUM {
        requested.div_ceil(DRAG_SURFACE_QUANTUM) * DRAG_SURFACE_QUANTUM
    } else {
        current
    }
}

fn rate_interval(rate: u32) -> Duration {
    Duration::from_secs_f64(1.0 / f64::from(rate.clamp(1, 1000)))
}

fn window_icon() -> Option<Icon> {
    let image = egui_extras::image::load_svg_bytes(include_bytes!("../../res/logo.svg"), &Default::default())
        .map_err(|error| log::error!("{}", crate::i18n::tr!("app-failed-rasterize-window-icon-error", error = error.to_string())))
        .ok()?;
    let [width, height] = image.size;
    let rgba = image.pixels.iter().flat_map(egui::Color32::to_srgba_unmultiplied).collect();

    Icon::from_rgba(rgba, width as u32, height as u32)
        .map_err(|error| log::error!("{}", crate::i18n::tr!("app-failed-create-window-icon-error", error = error.to_string())))
        .ok()
}

struct DragState {
    object_id: ObjectId,
    before: Object,
    plane_z: f64,
    last_world: DVec3,
    moved: bool,
}

/// A press on a vertex under Geology's Move: where it was pressed, and the
/// cursor's world point then, on the level of the vertex or on the section.
#[derive(Clone, Copy)]
pub(crate) struct VertexDrag {
    pub(crate) press_px: (f32, f32),
    pub(crate) level: f64,
    pub(crate) start_world: DVec3,
    pub(crate) moved: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum GizmoDragConstraint {
    Axis {
        axis: DVec3,
        screen_dir: (f32, f32),
        px_per_world_unit: f64,
    },
    Plane {
        axes: [DVec3; 2],
        /// Projected physical-pixel vectors produced by one world unit along
        /// each constrained axis.
        screen_basis: [(f64, f64); 2],
    },
}

pub(crate) struct GizmoDragState {
    pub(crate) constraint: GizmoDragConstraint,
    pub(crate) start_cursor_screen_px: (f32, f32),
    pub(crate) start_delta: DVec3,
}

/// A live Rotate Collar ring drag.
///
/// Ring geometry is captured at drag start so preview changes cannot reverse
/// the gesture's coordinate frame.
pub(crate) struct CollarRotateDrag {
    /// Which ring is being dragged: see `ui::state::ROTATE_GIZMO_AZIMUTH_RING`.
    pub(crate) ring: u8,
    /// Gizmo centre the sweep is measured about, held for the length of the
    /// drag so a preview moving the collars cannot move the pivot under it.
    pub(crate) center_px: (f32, f32),
    /// Cursor angle last frame, for the step this frame is measured against.
    pub(crate) last_angle: Option<f64>,
    /// Total swept angle in ring radians, unwrapped, so a sweep past the
    /// angle wrap keeps going and a multi-turn sweep is honoured.
    pub(crate) swept: f64,
    /// The turn standing when the drag began, so grabbing a ring again
    /// continues the edit rather than restarting it from the originals.
    pub(crate) start: CollarRotation,
    /// Projected samples in increasing world ring angle, frozen during a drag.
    pub(crate) ring_px: Vec<(f32, f32)>,
    /// Ignore ambiguous cursor movement through the centre of the gizmo.
    pub(crate) dead_zone_px: f32,
}

/// A live Move preview belongs to the project whose objects were captured.
/// Keeping that identity with the originals prevents a later project switch
/// from committing or restoring the preview in a different document.
pub(crate) struct MoveSession {
    pub(crate) project_runtime_id: u32,
    pub(crate) originals: Vec<Object>,
}

/// The same for a live Move Collar preview, which moves holes inside a loaded
/// drillhole dataset rather than objects in the document. Where each hole
/// stood is kept together with the [`DrillHoleRef`] naming it, so a preview is
/// rewritten from the originals every frame instead of accumulating deltas.
/// Only the placement is captured, never the hole: copying interval values a
/// move cannot touch is what a drag would otherwise spend all its time on.
pub(crate) struct CollarMoveSession {
    pub(crate) project_runtime_id: u32,
    pub(crate) originals: Vec<(DrillHoleRef, HolePlacement)>,
    /// Content epoch of each dataset before the preview first wrote to it.
    /// A preview dirties the dataset on every pointer frame; putting these
    /// back is what stops a cancelled drag leaving the explorer starred.
    pub(crate) epochs: Vec<(crate::model::drill_hole::DrillHoleId, u64)>,
}

/// Stable identity for one background operation. Every pending receiver owns
/// exactly one ticket, so cancellation/completion can settle only its own
/// progress state instead of decrementing a shared counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BackgroundTaskTicket(u64);

type PendingLoad<S, T> = (BackgroundTaskTicket, S, mpsc::Receiver<Result<T>>, Option<crate::logging::ConsoleReportHandle>);

/// A background task the user should see in the status bar, with the live
/// progress its worker reports.
struct ReportedTask {
    ticket: BackgroundTaskTicket,
    label: String,
    progress: crate::model::progress::Progress,
    started: Instant,
}

#[derive(Default)]
struct BackgroundTaskState {
    next_ticket: u64,
    cpu_pending: HashSet<BackgroundTaskTicket>,
    awaiting_apply: HashSet<BackgroundTaskTicket>,
    gpu_pending: HashSet<BackgroundTaskTicket>,
    /// Tickets that carry a status-bar label, oldest first: the bar reports
    /// the longest-running task rather than flickering between concurrent ones.
    reported: Vec<ReportedTask>,
    /// Reported tasks that ran to completion since the editor last collected
    /// them, oldest first. Cancelled ones are not listed: they did not finish.
    completed: Vec<crate::ui::state::FinishedTask>,
    /// Tickets that asked not to announce themselves: no status-bar row and no
    /// busy pointer. Work that reruns on every drag of a slider is reported
    /// where the user is already looking, not by a readout and a cursor
    /// blinking on and off several times a second.
    quiet: HashSet<BackgroundTaskTicket>,
}

impl BackgroundTaskState {
    fn begin(&mut self) -> BackgroundTaskTicket {
        loop {
            let ticket = BackgroundTaskTicket(self.next_ticket);
            self.next_ticket = self.next_ticket.wrapping_add(1);
            if !self.awaiting_apply.contains(&ticket) && !self.gpu_pending.contains(&ticket) && self.cpu_pending.insert(ticket) {
                return ticket;
            }
        }
    }

    fn report(&mut self, ticket: BackgroundTaskTicket, label: String, progress: crate::model::progress::Progress) {
        self.reported.push(ReportedTask {
            ticket,
            label,
            progress,
            started: Instant::now(),
        });
    }

    fn stop_reporting(&mut self, ticket: BackgroundTaskTicket) -> Option<ReportedTask> {
        let index = self.reported.iter().position(|task| task.ticket == ticket)?;
        Some(self.reported.remove(index))
    }

    /// Every reported task still running, oldest first: the status bar gives
    /// each a ring and reads out the oldest.
    fn status_tasks(&self) -> Vec<crate::ui::state::StatusBarMessage> {
        self.reported
            .iter()
            .map(|task| {
                let snapshot = task.progress.snapshot();
                crate::ui::state::StatusBarMessage {
                    ticket: task.ticket.0,
                    text: task.label.clone(),
                    progress: snapshot.map(|snapshot| snapshot.fraction),
                    units: snapshot.and_then(|snapshot| snapshot.units),
                    started: task.started,
                }
            })
            .collect()
    }

    fn settle_cpu(&mut self, ticket: BackgroundTaskTicket, needs_gpu: bool) {
        if let Some(task) = self.stop_reporting(ticket) {
            let units = task.progress.snapshot().and_then(|snapshot| snapshot.units);
            self.completed
                .push(crate::ui::state::FinishedTask::new(ticket.0, &task.label, units, task.started.elapsed()));
        }
        if !self.cpu_pending.remove(&ticket) {
            debug_assert!(false, "unknown or double-completed background ticket {ticket:?}");
            return;
        }
        let inserted = self.awaiting_apply.insert(ticket);
        debug_assert!(inserted, "background ticket was already awaiting apply");
        let removed = self.awaiting_apply.remove(&ticket);
        debug_assert!(removed, "background apply ticket disappeared");
        if needs_gpu {
            let inserted = self.gpu_pending.insert(ticket);
            debug_assert!(inserted, "background ticket was already pending GPU upload");
        } else {
            self.quiet.remove(&ticket);
        }
    }

    fn cancel(&mut self, ticket: BackgroundTaskTicket) {
        self.stop_reporting(ticket);
        self.quiet.remove(&ticket);
        let removed = self.cpu_pending.remove(&ticket) || self.awaiting_apply.remove(&ticket) || self.gpu_pending.remove(&ticket);
        debug_assert!(removed, "unknown or double-cancelled background ticket {ticket:?}");
    }

    fn finish_gpu_uploads(&mut self) {
        for ticket in std::mem::take(&mut self.gpu_pending) {
            self.quiet.remove(&ticket);
        }
    }

    fn has_gpu_uploads(&self) -> bool {
        !self.gpu_pending.is_empty()
    }

    /// Whether the pointer should say the app is working. A quiet task is
    /// still running; it is just not something the user is waiting on.
    fn is_busy(&self) -> bool {
        [&self.cpu_pending, &self.awaiting_apply, &self.gpu_pending]
            .into_iter()
            .flatten()
            .any(|ticket| !self.quiet.contains(ticket))
    }
}

pub(crate) struct App<'a> {
    close_requested: bool,
    /// Set when the renderer failed unrecoverably. Distinct from the ordinary
    /// `close_requested` flag: fatal shutdown first writes recovery copies of
    /// the dirty project and waits for its background writer to settle.
    fatal_shutdown: bool,
    /// Consecutive surface-validation failures survived via reconfigure.
    /// Reset by a successful frame; beyond the bound the failure is fatal.
    render_validation_recovery_attempts: u32,
    exit_after_pending_saves: bool,
    discard_changes_on_deferred_exit: bool,
    redraw_requested: bool,
    /// Wake deadline requested by egui (cursor blink, tooltip delay, etc.).
    /// Keeping it in the application event loop prevents timed repaints from
    /// being discarded when there is otherwise no window activity.
    next_ui_repaint_deadline: Option<Instant>,
    /// The point in the history a rollback is stepping back to, until it is
    /// there (`continue_history_walk`).
    history_walk: Option<crate::model::HistoryMark>,
    /// Whether the walk is stepping now, so a step it takes does not start
    /// another.
    walking_history: bool,
    /// The MCP server, while it runs. See `mcp`.
    #[cfg(not(target_arch = "wasm32"))]
    mcp_server: Option<crate::mcp::Server>,
    /// Whether this Incline has no window, serving one MCP client (`headless`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) headless: bool,
    /// The warnings and errors in the activity log an MCP client has been
    /// told of, so each tool result can carry only the new ones. `None`
    /// until the first call, which takes the log as it stands as seen.
    #[cfg(not(target_arch = "wasm32"))]
    mcp_seen_warnings: Option<std::collections::HashSet<crate::logging::ConsoleEntryId>>,
    /// `get_tasks` calls waiting for the background work to finish.
    #[cfg(not(target_arch = "wasm32"))]
    mcp_waits: Vec<mcp_tools::PendingWait>,
    /// A schedule calculation an MCP client asked for while the Setup steps
    /// it needs were still running: started once they settle, rather than
    /// refused as the Gantt's button refuses it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) mcp_pending_schedule_run: Option<crate::app::schedule_run::ScheduleRunMode>,
    /// The schedule run serial when an MCP client last asked for a
    /// calculation: an attempt recorded after it is that calculation's.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) mcp_schedule_serial_asked: u64,
    /// Notifications a call raised while it was being answered, sent ahead
    /// of its answer.
    #[cfg(not(target_arch = "wasm32"))]
    mcp_outbox: Vec<serde_json::Value>,
    /// Named points in the undo history an MCP client can roll back to.
    #[cfg(not(target_arch = "wasm32"))]
    mcp_checkpoints: Vec<(String, crate::model::HistoryMark)>,
    /// The groups of tools an MCP client has loaded (`mcp_tools::groups`).
    #[cfg(not(target_arch = "wasm32"))]
    mcp_loaded_groups: std::collections::BTreeSet<&'static str>,
    /// Wakes the event loop from another thread: the MCP server's, when a
    /// request comes in.
    #[cfg(not(target_arch = "wasm32"))]
    event_loop_proxy: Option<winit::event_loop::EventLoopProxy<()>>,
    /// The popped-out panels' windows, in [`crate::ui::state::PanelKind::ALL`]'s
    /// order. See `panel_windows`.
    #[cfg(not(target_arch = "wasm32"))]
    panel_window_states: [panel_windows::PanelWindowState; 4],
    /// What the popped-out panels last showed of this window.
    #[cfg(not(target_arch = "wasm32"))]
    panel_view_key: panel_windows::PanelViewKey,
    window: Option<Arc<Window>>,
    /// The title last given to the window, so it is set only when it changes.
    window_title: String,
    /// Whether the window may have been maximised, made fullscreen or
    /// focused since its state was last mirrored. See `window_frame`.
    window_state_stale: bool,
    /// Precision touchpad pan and pinch, which winit does not report on Windows.
    #[cfg(target_os = "windows")]
    trackpad: Option<crate::windows_trackpad::Trackpad>,
    /// Snap Layouts on the title bar's maximise button.
    #[cfg(target_os = "windows")]
    maximize_button: Option<crate::windows_caption::MaximizeButton>,
    /// Frames still to draw after a fullscreen change. See `window_frame`.
    #[cfg(target_os = "macos")]
    fullscreen_settling: u8,
    graphics: Option<Graphics<'static>>,
    #[cfg(target_arch = "wasm32")]
    web_graphics_state: GraphicsState,
    #[cfg(target_arch = "wasm32")]
    web_graphics_result: Rc<RefCell<Option<Result<Graphics<'static>>>>>,
    #[cfg(target_arch = "wasm32")]
    web_event_loop_proxy: Option<EventLoopProxy<AppEvent>>,
    #[cfg(target_arch = "wasm32")]
    browser_saves_pending: HashSet<u32>,
    /// Counts workspace replacements, which is where runtime ids restart.
    workspace_generation: u64,
    #[cfg(target_arch = "wasm32")]
    browser_deletes_pending: HashSet<crate::model::project::ProjectId>,
    #[cfg(target_arch = "wasm32")]
    browser_delete_after_save: HashSet<u32>,
    #[cfg(target_arch = "wasm32")]
    browser_project_loads_pending: HashSet<crate::model::project::ProjectId>,
    #[cfg(target_arch = "wasm32")]
    tracked_browser_projects: Vec<crate::app::web_storage::BrowserProjectSummary>,
    #[cfg(not(target_arch = "wasm32"))]
    tracked_project_paths: Vec<PathBuf>,
    /// The tracked projects whose files were not there at the last look, and
    /// when that was. Files can be moved or deleted while the application
    /// runs, so the look is repeated rather than made once at startup.
    #[cfg(not(target_arch = "wasm32"))]
    missing_project_paths: Vec<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    missing_projects_checked_at: Option<Instant>,
    /// Whether each loaded dataset's linked geophysics files can be read
    /// this session, and the holes read from them lately. The links
    /// themselves are the datasets'.
    pub(crate) well_logs: crate::model::geophysics::GeophysicsSession,
    /// Geophysics files picked this session, by their identity, so a saved
    /// link finds its file again without another pick. A page cannot open a
    /// file by path.
    #[cfg(target_arch = "wasm32")]
    pub(crate) geophysics_files: Vec<(crate::model::geophysics::FileIdentity, web_sys::File)>,
    /// Latest non-zero window size awaiting surface reconfiguration. Resize
    /// events arrive in bursts while dragging, so intermediate sizes are
    /// deliberately replaced instead of configuring a swapchain for each one.
    pending_resize: Option<winit::dpi::PhysicalSize<u32>>,
    /// When the last resize event arrived, for deciding whether a drag is
    /// still moving. See `take_resize_to_apply`.
    last_resize_event: Option<Instant>,
    last_render_time: Option<Instant>,
    /// When the last rendered frame finished, and when a redraw was first
    /// wanted after it: the frame counter's clock. See `record_frame_time`.
    last_frame_end: Option<Instant>,
    frame_demanded_at: Option<Instant>,
    /// Feeds `EditorState::memory_usage` on its own timer.
    memory_sampler: memory_usage::MemorySampler,
    /// Feeds `EditorState::cpu_usage` on its own timer.
    #[cfg(not(target_arch = "wasm32"))]
    cpu_sampler: memory_usage::CpuSampler,
    surface_retry_pending: bool,
    last_scroll_instant: Option<Instant>,
    last_snap_poll_instant: Option<Instant>,
    /// What the section's surface lines were last cut from, `None` while none
    /// are drawn.
    section_surface_lines_key: Option<u64>,
    /// The colours those lines were last drawn in, one per shown surface.
    section_surface_colors: Vec<[f32; 4]>,
    /// The surfaces a confirmed Drape Following Triangles waits on for
    /// their trees; empty while none waits.
    drape_waiting_on: Vec<TriangulationId>,
    /// Whether that drape waits on a tree another builder claimed, which no
    /// job of its own reports.
    drape_waits_elsewhere: bool,
    /// The status row kept up while the drape waits on a tree a query is
    /// building in the background.
    drape_wait_shown: Option<BackgroundTaskTicket>,
    /// The status row kept up while the section lines wait on a tree a query
    /// is building in the background.
    section_lines_wait_shown: Option<BackgroundTaskTicket>,
    /// What the section's prismoid cells were last cut from, `None` while
    /// none are drawn.
    section_cells_key: Option<u64>,
    editor: EditorState,
    workspace: ProjectStore,
    /// Explorer/menu snapshot reused while its allocation-free source
    /// fingerprint is unchanged.
    ui_project_view_cache: RefCell<Option<(u64, Arc<UiProjectView>)>>,
    startup_dialog_dismissed: bool,
    triangulations: Vec<OpenTriangulation>,
    /// The data references from Preferences > Data. See `data_references`.
    data_references: Vec<data_references::DataReference>,
    next_reference_id: u32,
    /// This session's lock on the project file it has open for editing. See
    /// `crate::model::file_lock`.
    #[cfg(not(target_arch = "wasm32"))]
    project_lock: Option<crate::model::file_lock::ProjectLock>,
    #[cfg(not(target_arch = "wasm32"))]
    project_lock_refreshed_at: Option<Instant>,
    active_triangulation: Option<TriangulationId>,
    next_triangulation_id: u64,
    /// Thickness work's results, held for the session only.
    session: commands::session_results::SessionResults,
    /// An unloaded item read in for the explorer's hover card alone.
    pub(crate) explorer_preview_item: Option<explorer_preview::PreviewCopy>,
    /// An unloaded design layer read in for the explorer's hover card alone.
    pub(crate) explorer_preview_layer: Option<explorer_preview::HeldLayer>,
    /// Counts what the hover card has shown, so a read for one it has
    /// moved on from lands nowhere.
    pub(crate) explorer_preview_generation: u64,
    block_models: Vec<OpenBlockModel>,
    next_block_model_id: u64,
    drill_holes: Vec<OpenDrillHoleDataset>,
    next_drill_hole_id: u64,
    point_clouds: Vec<crate::model::point_cloud::OpenPointCloud>,
    next_point_cloud_id: u64,
    raster_textures: Vec<OpenRasterTexture>,
    next_raster_texture_id: u64,
    prismoid_grids: Vec<crate::model::prismoid_grid::OpenPrismoidGrid>,
    /// What the view draws of each grid; kept off Geology.
    prismoid_drawn: Vec<commands::prismoid_grid::DrawnPrismoidGrid>,
    /// The project's surfaces and the drawn grids, or empty when none is
    /// drawn: read through `with_prismoid_scene`.
    prismoid_scene: Vec<crate::model::triangulation::OpenTriangulation>,
    /// The same for rasters: the project's and the thickness maps.
    prismoid_rasters: Vec<OpenRasterTexture>,
    prismoid_scene_key: Option<u64>,
    /// Grids that will not be drawn as they are, each with why: one warning
    /// each, until the refusal no longer holds for the grid.
    prismoid_refused: std::collections::HashMap<crate::model::prismoid_grid::PrismoidGridId, commands::prismoid_grid::DrawRefusal>,
    next_prismoid_grid_id: u64,
    empty_document: Document,
    scene_document: Document,
    /// Layers of `scene_document` with at least one object on them, rebuilt
    /// with it. An explorer-selected layer with nothing on it has no objects
    /// to stay selected through - see `prune_selected_layers`.
    populated_layers: std::collections::HashSet<crate::model::LayerId>,
    snap_index: ObjectSnapIndex,
    /// Set by `invalidate_geometry`; the index rebuilds lazily on the next
    /// snap/orbit query via `refresh_snap_index`.
    snap_index_dirty: bool,
    /// `ProjectStore::composite_key()` of the last `scene_document` build;
    /// `None` forces the next invalidation to rebuild.
    scene_document_key: Option<u64>,
    /// Composite + locked-layer fingerprint of the last expansion of
    /// `EditorState::locked_layers` onto `EditorState::frozen_handles`, so
    /// invalidation only walks the document when one of the two changed.
    layer_lock_key: Option<(u64, u64)>,
    /// Remove Between Crossings: where the strings shown cross the string
    /// hovered, behind the key of what they were found from.
    removal_crossings: Option<(u64, commands::drawing::insert_point::CrossingCuts)>,
    /// The solid build failures already raised in a dialog; see
    /// [`App::warn_solid_failed`].
    solid_failures_warned: std::collections::HashSet<(crate::model::SolidId, String)>,
    /// What [`App::sync_page_locks`] last built its sets from.
    page_lock_key: Option<u64>,
    history: crate::model::History,
    /// Whether the pointer was still driving a widget when the last UI frame
    /// ended. Edits that arrive while it is set belong to an unfinished
    /// gesture: they extend one undo entry rather than pushing one each, and
    /// report to the console once rather than once a frame.
    ui_pointer_gesture_active: bool,
    /// UI commands already reported to the console during the current gesture.
    /// A colour wheel emits its command every frame it moves; the first is
    /// worth an entry, the rest are the same edit still happening.
    reported_during_gesture: Vec<std::mem::Discriminant<crate::ui::state::UiCommand>>,
    /// A log line held back until the gesture that produced it ends, so a drag
    /// writes one line carrying the value it settled on instead of one a frame.
    deferred_gesture_log: Option<String>,
    modifiers: ModifiersState,
    /// Enter or Escape, pressed over the viewport and not yet let go: tools
    /// step when it is released, as dialogs do (`handle_key_action`).
    held_step_key: Option<winit::keyboard::KeyCode>,
    drag: Option<DragState>,
    pub(crate) gizmo_drag: Option<GizmoDragState>,
    /// Geology's Move: a vertex pressed on, dragged once the mouse moves.
    pub(crate) vertex_drag: Option<VertexDrag>,
    /// Set only while a drag or nudge of a held vertex records itself: the
    /// revision it may extend, then the one it left.
    vertex_edit_revision: Option<Option<u64>>,
    /// Screen position where the right mouse button was pressed (physical px).
    /// Used to distinguish a quick context-menu click from a camera orbit drag.
    right_press_px: Option<(f32, f32)>,
    /// True after a pending right press has become an active camera orbit drag.
    right_orbit_active: bool,
    /// Pointer state owned by the detached slice-preview window. Kept out of
    /// `EditorState` because it is transient native-window input, not project
    /// or tool state.
    /// The Solids Setup page's inspection mesh, kept only while that page is
    /// showing it; see `App::sync_solid_preview`.
    pub(crate) solid_preview: Option<crate::app::commands::solids::SolidPreview>,
    /// The solid whose surfaces have already been asked back from storage, so
    /// a restore that fails is not retried every frame.
    pub(crate) solid_view_cache: std::collections::HashMap<crate::model::SolidId, crate::app::commands::solids_view::ViewSolid>,
    pub(crate) solid_view_body: Vec<crate::model::triangulation::OpenTriangulation>,
    /// The dig blocks the Reserves view draws, with their ground, for a drag
    /// box to test against.
    pub(crate) solid_view_shown_blocks: Vec<crate::app::commands::solids_view::ShownBlock>,
    pub(crate) solid_view_body_key: Option<u64>,
    /// What the Reserves page draws in the viewport: the open surfaces and
    /// the dig blocks together, assembled when either changes; see
    /// `App::refresh_reserves_scene`.
    pub(crate) reserves_scene: Vec<crate::model::triangulation::OpenTriangulation>,
    pub(crate) reserves_scene_key: Option<u64>,
    /// Every mesh of the solids' cached cuts, kept on the GPU between visits
    /// to the pages that draw them. `App::refresh_solid_view_retained`.
    pub(crate) solid_view_retained: std::collections::HashSet<crate::model::triangulation::TriangulationId>,
    solid_view_retained_key: Option<u64>,
    /// The Road Network's dig blocks as one flat surface at their flitch
    /// bases, for the orbit pivot and the rotation centre to land on. Never
    /// drawn: the blocks are filled in the document scene.
    pub(crate) haul_block_surface: Vec<crate::model::triangulation::OpenTriangulation>,
    /// Dig block identities, per solid, remembered across geometry rebuilds.
    ///
    /// Deliberately not inside `solid_view_cache`: that cache is thrown away
    /// whenever a solid's body is rebuilt, and ground that did not move must
    /// not be renamed underneath a schedule because of it.
    pub(crate) dig_block_identities: std::collections::HashMap<crate::model::SolidId, Vec<crate::app::commands::solids_view::DigBlockIdentity>>,
    /// The six-stage Solids pipeline's state for the active project; see
    /// [`crate::app::planning_pipeline`]. `None` until a project is open.
    pub(crate) planning_pipeline: Option<crate::app::planning_pipeline::PlanningPipeline>,
    /// The Schedule Setup pipeline's state for the active project; see
    /// [`crate::app::schedule_pipeline`]. `None` until a project is open.
    pub(crate) schedule_pipeline: Option<crate::app::schedule_pipeline::SchedulePipeline>,
    /// The Haulage Setup pipeline's state for the active project; see
    /// [`crate::app::haulage_pipeline`]. `None` until a project is open.
    pub(crate) haulage_pipeline: Option<crate::app::haulage_pipeline::HaulagePipeline>,
    /// The step a Run Step started from, so the step list moves on to the
    /// next one once it succeeds. Cleared when that step settles either way.
    pub(crate) planning_advance_after: Option<crate::ui::state::SolidsStep>,
    pub(crate) schedule_advance_after: Option<crate::ui::state::ScheduleStep>,
    /// Set on opening a cut step, until it has picked ground to open on or
    /// found the user already had some.
    pub(crate) planning_entry_pending: bool,
    /// The cut step last opened - `Some(true)` for Dig Strips - so moving
    /// between Blasting and Dig Strips picks ground for the new one too.
    pub(crate) planning_entry_step: Option<bool>,
    /// What the last accepted Run Period or Run All Periods calculated. Kept
    /// across edits and failed runs - an edit marks it stale, nothing but a
    /// newer accepted run or the project closing replaces it - so the pages
    /// can always say what was true when it was last run. Its indexes are
    /// built once, when it is published. See [`crate::app::schedule_run`].
    pub(crate) schedule_calculation: Option<std::sync::Arc<crate::model::schedule::result::CalculatedSchedule>>,
    /// Whether the held result reached the planning end when it was
    /// published. Such a schedule follows the end when it moves later; one
    /// run a period at a time stops where it was taken to.
    pub(crate) schedule_reached_end: bool,
    /// The Dig Strips step's count of every flitch's dig blocks, under the
    /// key of the ground and lines it counted. See
    /// [`crate::app::App::dig_block_count`].
    pub(crate) dig_block_count: Option<(u64, usize)>,
    /// A run in flight on the bounded worker pool. Dropping it and cancelling
    /// its job publishes nothing.
    pub(crate) pending_schedule_run: Option<crate::app::schedule_run::PendingScheduleRun>,
    /// Animate's video export while it is capturing frames.
    pub(crate) video_recording: Option<video_export::Recording>,
    /// Why the last run published nothing, owned by the semantic inputs it
    /// was made against.
    pub(crate) schedule_run_diagnostics: Option<crate::app::schedule_run::ScheduleAttempt>,
    pub(crate) schedule_report_cache: Option<crate::app::commands::schedule_readiness::ScheduleReportCache>,
    pub(crate) schedule_plan_revision_cache: std::cell::Cell<Option<(u32, u64, u64)>>,
    /// [`Self::schedule_semantic_key`], keyed by project, document revision
    /// and the Setup gate, because currentness is asked every frame.
    pub(crate) schedule_semantic_cache: std::cell::Cell<Option<(u32, u64, u64, u64)>>,
    pub(crate) schedule_report_key_cache: std::cell::Cell<Option<(u32, u64, u64, u64)>>,
    /// [`App::planning_fingerprints`], with the key it was computed for.
    pub(crate) planning_fingerprint_cache: std::cell::Cell<Option<(u64, [u64; crate::ui::state::SolidsStep::ALL.len()])>>,
    /// See [`App::schedule_fingerprints`].
    pub(crate) schedule_fingerprint_cache: std::cell::Cell<Option<(u64, [u64; crate::ui::state::ScheduleStep::ALL.len()])>>,
    /// See [`App::haulage_fingerprints`].
    pub(crate) haulage_fingerprint_cache: std::cell::Cell<Option<(u64, [u64; crate::ui::state::HaulageStep::ALL.len()])>>,
    /// The last snapshot handed out, by what it was assembled from. Building
    /// one copies every dig block's ground and reserves, and it is asked for
    /// several times a frame; see [`App::planning_snapshot`].
    pub(crate) planning_snapshot_cache: std::cell::RefCell<Option<(u64, std::sync::Arc<crate::app::commands::solids_view::PlanningSnapshot>)>>,
    /// Numbers the runs, so a result can be named rather than merely dated.
    pub(crate) schedule_run_serial: u64,
    /// The inputs a recalculation was last started (or a run last failed or
    /// was stopped) for, so one that cannot succeed is not retried until
    /// something changes. See [`Self::auto_recalculate_schedule`].
    pub(crate) schedule_auto_attempted: Option<u64>,
    /// The inputs last seen while waiting for edits to settle, and since when.
    pub(crate) schedule_auto_settle: Option<(u64, Instant)>,
    /// When the settled inputs are due a recalculation, so the event loop
    /// wakes for it with no further input.
    pub(crate) schedule_auto_deadline: Option<Instant>,
    /// Whether the Schedule Setup run in progress was asked for, and so may
    /// bring the Solids run up to date - Reserving included. A recalculation
    /// Auto started may not: it only reports that Solids needs running.
    pub(crate) schedule_setup_runs_solids: bool,
    /// The planning inputs Auto last started a run for (or found nothing
    /// to run), so a failed or cancelled run is not retried until they
    /// change. See [`Self::auto_run_planning`].
    pub(crate) planning_auto_attempted: Option<[u64; crate::ui::state::SolidsStep::ALL.len()]>,
    /// The planning inputs last seen while waiting for edits to settle, and since when.
    pub(crate) planning_auto_settle: Option<([u64; crate::ui::state::SolidsStep::ALL.len()], Instant)>,
    /// When the settled planning inputs are due a run, so the event loop
    /// wakes for it with no further input.
    pub(crate) planning_auto_deadline: Option<Instant>,
    /// The same three for the Haulage pipeline's Auto; see
    /// [`Self::auto_run_haulage`].
    pub(crate) haulage_auto_attempted: Option<[u64; crate::ui::state::HaulageStep::ALL.len()]>,
    pub(crate) haulage_auto_settle: Option<([u64; crate::ui::state::HaulageStep::ALL.len()], Instant)>,
    pub(crate) haulage_auto_deadline: Option<Instant>,
    /// When the UI last asked for anything, so the Auto runs above wait out
    /// an edit but not inputs that changed with nobody editing; see
    /// [`Self::editing_near`].
    pub(crate) last_ui_command_at: Option<Instant>,
    /// The Improve run in flight, or the last one until its progress card is
    /// put away, and the revision of it the editor last copied.
    pub(crate) improve_progress: Option<Arc<crate::app::schedule_run::ImproveFeed>>,
    pub(crate) improve_progress_seen: Option<u64>,
    /// Whether a Setup run was keeping unloaded items resident last frame;
    /// see [`Self::release_pipeline_residency`].
    pub(crate) residency_held_by_pipeline: bool,
    /// Until when a hidden block model read back for a reserve scan stays
    /// loaded. Edits come in runs, and reading a large model back takes far
    /// longer than the scan that needs it.
    pub(crate) scanned_model_kept_until: Option<Instant>,
    pub(crate) schedule_animation: crate::app::schedule_animation::ScheduleAnimation,
    /// The water runs whose tabs are open. Session-only.
    pub(crate) water: crate::app::water::WaterRuns,
    pub(crate) solid_preview_restore_requested: Option<crate::app::commands::solids::SolidPreviewKey>,
    pending_selection_click: Option<crate::rendering::graphics::camera::ScenePick>,
    /// The bench design last clicked with no tool up, and when: a second
    /// click on it soon after opens it in Bench Design.
    last_pit_click: Option<(crate::model::ObjectId, Instant)>,
    move_session_original: Option<MoveSession>,
    /// Captured collar placements, shared by Move Collar and Rotate Collar:
    /// both rewrite the same holes from the same originals, and only one of
    /// the two ever previews at a time.
    collar_move_session: Option<CollarMoveSession>,
    /// The turn a live Rotate Collar preview is standing at, `None` when no
    /// turn is previewed. Held beside the session rather than inside it so a
    /// move and a turn share one capture.
    pub(crate) collar_rotation: Option<CollarRotation>,
    pub(crate) collar_rotate_drag: Option<CollarRotateDrag>,
    background_tasks: BackgroundTaskState,
    pending_triangulation_loads: Vec<PendingLoad<PathBuf, crate::model::triangulation::LoadedTriangulation>>,
    pending_block_model_loads: Vec<PendingLoad<BlockModelSource, crate::model::block_model::LoadedBlockModel>>,
    pending_point_cloud_loads: Vec<PendingLoad<PathBuf, crate::model::point_cloud::LoadedPointCloud>>,
    pending_raster_loads: Vec<PendingLoad<PathBuf, crate::model::raster::LoadedRasterTexture>>,
    /// project paths currently being parsed. They remain reserved until the job
    /// applies so a Save As/New action cannot change the bytes underneath it.
    #[cfg(not(target_arch = "wasm32"))]
    pending_project_open_paths: HashSet<PathBuf>,
    pub(crate) pending_file_dialogs: Vec<PendingFileDialog>,
    /// New/Open action held while the active dirty project waits for an
    /// explicit Save/Discard/Cancel replacement decision.
    pending_project_replacement: Option<commands::file::FileDialogAction>,
    project_replacement_after_save: bool,
    project_replacement_bypass: bool,
    pending_lossy_save_as: Option<commands::file::FileDialogAction>,
    project_asset_baseline: SaveToken,
    /// Triangulation saves/exports running on background threads; drained by
    /// `poll_saves` each frame.
    pending_saves: Vec<commands::file::PendingSave>,
    /// Heavy compute jobs (include/cut/create) running on background threads;
    /// drained by `poll_jobs` each frame.
    pending_jobs: Vec<jobs::BackgroundJob<'a>>,
    /// How the last few reported jobs went, newest last, for the MCP server
    /// to tell the AI what its work made or why it failed (`JobOutcome`).
    #[cfg(not(target_arch = "wasm32"))]
    job_outcomes: std::collections::VecDeque<jobs::JobOutcome>,
    /// Why the job `poll_jobs` is settling failed: set by its poll step,
    /// taken by `poll_jobs`, as `applied_job_needs_gpu` is.
    #[cfg(not(target_arch = "wasm32"))]
    settled_job_error: Option<String>,
    /// Set by a job's apply step that handed the renderer new geometry to
    /// upload; read and cleared by `poll_jobs`, which keeps that job's busy
    /// state until the GPU upload finishes instead of settling it early.
    applied_job_needs_gpu: bool,
    #[cfg(target_arch = "wasm32")]
    web_import_files: Option<(crate::ui::state::DataMenu, Vec<crate::model::input::InputFile>)>,
    /// Files picked for the current drillhole CSV bundle, in the order of
    /// `EditorState::import_drill_csv`. Only their heads were read, for the
    /// mapping, so the import reads its tables from these and links its
    /// geophysics files.
    #[cfg(target_arch = "wasm32")]
    web_import_picked_files: Option<Vec<web_sys::File>>,
    window_focused: bool,
}

impl<'a> Default for App<'a> {
    fn default() -> Self {
        #[cfg(target_arch = "wasm32")]
        crate::model::asset_storage::initialize_browser();
        Self {
            close_requested: false,
            fatal_shutdown: false,
            render_validation_recovery_attempts: 0,
            exit_after_pending_saves: false,
            discard_changes_on_deferred_exit: false,
            redraw_requested: false,
            next_ui_repaint_deadline: None,
            #[cfg(not(target_arch = "wasm32"))]
            mcp_server: None,
            #[cfg(not(target_arch = "wasm32"))]
            headless: false,
            #[cfg(not(target_arch = "wasm32"))]
            mcp_seen_warnings: None,
            #[cfg(not(target_arch = "wasm32"))]
            mcp_waits: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            mcp_pending_schedule_run: None,
            #[cfg(not(target_arch = "wasm32"))]
            mcp_schedule_serial_asked: 0,
            #[cfg(not(target_arch = "wasm32"))]
            mcp_outbox: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            mcp_checkpoints: Vec::new(),
            history_walk: None,
            walking_history: false,
            #[cfg(not(target_arch = "wasm32"))]
            mcp_loaded_groups: std::collections::BTreeSet::new(),
            #[cfg(not(target_arch = "wasm32"))]
            event_loop_proxy: None,
            #[cfg(not(target_arch = "wasm32"))]
            panel_window_states: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            panel_view_key: Default::default(),
            window: None,
            window_title: String::new(),
            window_state_stale: true,
            #[cfg(target_os = "windows")]
            trackpad: None,
            #[cfg(target_os = "windows")]
            maximize_button: None,
            #[cfg(target_os = "macos")]
            fullscreen_settling: 0,
            graphics: None,
            #[cfg(target_arch = "wasm32")]
            web_graphics_state: GraphicsState::NotStarted,
            #[cfg(target_arch = "wasm32")]
            web_graphics_result: Rc::new(RefCell::new(None)),
            #[cfg(target_arch = "wasm32")]
            web_event_loop_proxy: None,
            #[cfg(target_arch = "wasm32")]
            browser_saves_pending: HashSet::new(),
            workspace_generation: 0,
            #[cfg(target_arch = "wasm32")]
            browser_deletes_pending: HashSet::new(),
            #[cfg(target_arch = "wasm32")]
            browser_delete_after_save: HashSet::new(),
            #[cfg(target_arch = "wasm32")]
            browser_project_loads_pending: HashSet::new(),
            #[cfg(target_arch = "wasm32")]
            tracked_browser_projects: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            tracked_project_paths: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            missing_project_paths: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            missing_projects_checked_at: None,
            well_logs: Default::default(),
            #[cfg(target_arch = "wasm32")]
            geophysics_files: Vec::new(),
            pending_resize: None,
            last_resize_event: None,
            last_render_time: None,
            last_frame_end: None,
            frame_demanded_at: None,
            memory_sampler: memory_usage::MemorySampler::new(),
            #[cfg(not(target_arch = "wasm32"))]
            cpu_sampler: memory_usage::CpuSampler::new(),
            surface_retry_pending: false,
            last_scroll_instant: None,
            last_snap_poll_instant: None,
            section_surface_lines_key: None,
            section_surface_colors: Vec::new(),
            drape_waiting_on: Vec::new(),
            drape_waits_elsewhere: false,
            drape_wait_shown: None,
            section_lines_wait_shown: None,
            section_cells_key: None,
            editor: EditorState::new(),
            workspace: ProjectStore::default(),
            ui_project_view_cache: RefCell::new(None),
            startup_dialog_dismissed: false,
            triangulations: Vec::new(),
            data_references: Vec::new(),
            next_reference_id: 0,
            #[cfg(not(target_arch = "wasm32"))]
            project_lock: None,
            #[cfg(not(target_arch = "wasm32"))]
            project_lock_refreshed_at: None,
            active_triangulation: None,
            next_triangulation_id: 0,
            session: commands::session_results::SessionResults::default(),
            explorer_preview_item: None,
            explorer_preview_layer: None,
            explorer_preview_generation: 0,
            block_models: Vec::new(),
            next_block_model_id: 0,
            drill_holes: Vec::new(),
            next_drill_hole_id: 0,
            point_clouds: Vec::new(),
            next_point_cloud_id: 0,
            raster_textures: Vec::new(),
            next_raster_texture_id: 0,
            prismoid_grids: Vec::new(),
            prismoid_drawn: Vec::new(),
            prismoid_scene: Vec::new(),
            prismoid_rasters: Vec::new(),
            prismoid_scene_key: None,
            prismoid_refused: std::collections::HashMap::new(),
            next_prismoid_grid_id: 0,
            empty_document: Document::new(),
            scene_document: Document::new(),
            populated_layers: std::collections::HashSet::new(),
            snap_index: ObjectSnapIndex::default(),
            snap_index_dirty: false,
            scene_document_key: None,
            layer_lock_key: None,
            removal_crossings: None,
            solid_failures_warned: Default::default(),
            page_lock_key: None,
            history: crate::model::History::new(),
            ui_pointer_gesture_active: false,
            reported_during_gesture: Vec::new(),
            deferred_gesture_log: None,
            modifiers: ModifiersState::empty(),
            held_step_key: None,
            drag: None,
            gizmo_drag: None,
            vertex_drag: None,
            vertex_edit_revision: None,
            right_press_px: None,
            right_orbit_active: false,
            solid_preview: None,
            solid_view_cache: Default::default(),
            solid_view_body: Vec::new(),
            solid_view_shown_blocks: Vec::new(),
            haul_block_surface: Vec::new(),
            solid_view_body_key: None,
            reserves_scene: Vec::new(),
            reserves_scene_key: None,
            solid_view_retained: std::collections::HashSet::new(),
            solid_view_retained_key: None,
            dig_block_identities: Default::default(),
            planning_pipeline: None,
            schedule_pipeline: None,
            haulage_pipeline: None,
            planning_advance_after: None,
            schedule_advance_after: None,
            planning_entry_pending: false,
            planning_entry_step: None,
            schedule_calculation: None,
            schedule_reached_end: false,
            dig_block_count: None,
            pending_schedule_run: None,
            video_recording: None,
            schedule_run_diagnostics: None,
            schedule_report_cache: None,
            schedule_plan_revision_cache: std::cell::Cell::new(None),
            schedule_semantic_cache: std::cell::Cell::new(None),
            schedule_report_key_cache: std::cell::Cell::new(None),
            planning_fingerprint_cache: std::cell::Cell::new(None),
            schedule_fingerprint_cache: std::cell::Cell::new(None),
            haulage_fingerprint_cache: std::cell::Cell::new(None),
            planning_snapshot_cache: std::cell::RefCell::new(None),
            schedule_run_serial: 0,
            schedule_auto_attempted: None,
            schedule_auto_settle: None,
            schedule_auto_deadline: None,
            schedule_setup_runs_solids: false,
            planning_auto_attempted: None,
            planning_auto_settle: None,
            planning_auto_deadline: None,
            haulage_auto_attempted: None,
            haulage_auto_settle: None,
            haulage_auto_deadline: None,
            last_ui_command_at: None,
            improve_progress: None,
            improve_progress_seen: None,
            residency_held_by_pipeline: false,
            scanned_model_kept_until: None,
            schedule_animation: Default::default(),
            water: Default::default(),
            solid_preview_restore_requested: None,
            pending_selection_click: None,
            last_pit_click: None,
            move_session_original: None,
            collar_move_session: None,
            collar_rotation: None,
            collar_rotate_drag: None,
            background_tasks: BackgroundTaskState::default(),
            pending_triangulation_loads: Vec::new(),
            pending_block_model_loads: Vec::new(),
            pending_point_cloud_loads: Vec::new(),
            pending_raster_loads: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            pending_project_open_paths: HashSet::new(),
            pending_file_dialogs: Vec::new(),
            pending_project_replacement: None,
            project_replacement_after_save: false,
            project_replacement_bypass: false,
            pending_lossy_save_as: None,
            project_asset_baseline: SaveToken::default(),
            pending_saves: Vec::new(),
            pending_jobs: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            job_outcomes: std::collections::VecDeque::new(),
            #[cfg(not(target_arch = "wasm32"))]
            settled_job_error: None,
            applied_job_needs_gpu: false,
            #[cfg(target_arch = "wasm32")]
            web_import_files: None,
            #[cfg(target_arch = "wasm32")]
            web_import_picked_files: None,
            window_focused: true,
        }
    }
}

impl<'a> App<'a> {
    #[cfg(target_os = "macos")]
    fn handle_mac_menu_action(&mut self, action: crate::mac::MacMenuAction) {
        use crate::{mac::MacMenuAction, ui::state::UiCommand};

        let active_project_id = self.workspace.active_project().map(|project| project.runtime_id);
        let command = match action {
            MacMenuAction::SaveProject => Some(UiCommand::SaveProject),
            MacMenuAction::SaveProjectAs => active_project_id.map(UiCommand::SaveProjectAs),
            MacMenuAction::NewProject => Some(UiCommand::NewProject),
            MacMenuAction::OpenProject => Some(UiCommand::OpenProject),
            // The row carries its index alone; `mac.rs` holds the list it was
            // built from.
            MacMenuAction::OpenRecent(index) => crate::mac::recent_project_path(index).map(UiCommand::ActivateTrackedProject),
            MacMenuAction::ShowProjectInFileManager => Some(UiCommand::ShowProjectInFileManager),
            MacMenuAction::OpenImport => {
                self.editor.show_import = true;
                self.editor.show_export = false;
                self.editor.import_as_haul_roads = false;
                None
            }
            MacMenuAction::OpenExport => {
                self.editor.show_import = false;
                self.editor.show_export = true;
                None
            }
            MacMenuAction::ExportViewportImage => Some(UiCommand::ExportViewportImage),
            MacMenuAction::OpenPreferences => Some(UiCommand::OpenPreferences),
            MacMenuAction::OpenAbout => {
                self.editor.show_about = true;
                None
            }
            MacMenuAction::RequestExit => Some(UiCommand::RequestExit),
            MacMenuAction::MenuRow(index) => match crate::ui::elements::main_menu::MenuRow::all().nth(index) {
                Some(row) => {
                    self.handle_ui_commands(vec![row.command(), UiCommand::NoteRecentFunction(row)]);
                    return;
                }
                None => None,
            },
            MacMenuAction::ToggleView(index) => crate::mac::VIEW_TOGGLES.get(index).copied().map(UiCommand::ToggleViewOption),
        };

        if let Some(command) = command {
            self.handle_ui_commands(vec![command]);
        } else {
            self.redraw_requested = true;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new() -> Result<Self> {
        let mut app = App::default();

        let session = match io::load_session() {
            Ok(session) => session,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => io::Session::default(),
            Err(e) => {
                userspace_warn!("{}", crate::i18n::tr!("app-failed-load-session-file-error", error = e.to_string()));
                io::Session::default()
            }
        };
        let config = match io::load_config() {
            Ok(config) => config,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => io::Config::default(),
            Err(e) => {
                userspace_warn!("{}", crate::i18n::tr!("app-failed-load-config-file-error", error = e.to_string()));
                io::Config::default()
            }
        };

        app.load_session_projects(&session);
        app.apply_config(config);
        // Blender-style: there is always a project to draw into. The welcome
        // splash sits over this one until it is dismissed, and `New Project`
        // from it lands on another just like it.
        app.start_untitled_project()?;
        app.startup_dialog_dismissed = false;

        Ok(app)
    }

    fn apply_config(&mut self, config: io::Config) {
        self.set_data_reference_paths(config.data_references.clone());
        // A definition naming a parent that is not in the list, or itself,
        // cannot be resolved and would fail on every use; it is dropped on the
        // way in so the rest of the list still works.
        let definitions: Vec<_> = config.coordinate_systems.into_iter().filter(|definition| !definition.name.trim().is_empty()).collect();
        self.editor.survey.definitions = definitions
            .iter()
            .filter(|definition| crate::model::survey::check_parents(&definition.name, &definitions).is_ok())
            .cloned()
            .collect();
        self.editor.survey.local_system = config
            .mine_coordinate_system
            .filter(|name| self.editor.survey.definitions.iter().any(|definition| &definition.name == name));
        self.refresh_axis_names();
        // The status bar's picker switches this live afterwards; here it just
        // installs what the last session (or the OS locale) left in the config.
        self.editor.language = config.language;
        crate::i18n::select_language(config.language);
        self.editor.well_log_style = config.well_log_style.sanitized();
        self.editor.dark_mode = config.dark_mode;
        self.editor.show_console = config.show_console;
        self.editor.popped_out = config.popped_out;
        self.editor.ui_size_percent = io::finite_clamped(config.ui_size_percent, 50.0, 200.0, io::default_ui_size_percent());
        self.editor.renderer_background_color = crate::ui::scene_background_color(config.dark_mode);
        self.editor.snap_poll_rate = config.snap_poll_rate.clamp(5, 1000);
        self.editor.vsync_enabled = config.vsync_enabled;
        self.editor.frame_rate_cap = config.frame_rate_cap.clamp(20, 1000);
        self.editor.resize_frame_rate_cap = config.resize_frame_rate_cap.clamp(20, 1000);
        self.editor.block_model_interaction_resolution_divisor = config.block_model_interaction_resolution_divisor.clamp(1, 64);
        self.editor.show_block_model_boundary_highlights = config.show_block_model_boundary_highlights;
        self.editor.downscale_raster_previews = config.downscale_raster_previews;
        self.editor.debug_surface_chunks = config.debug_surface_chunks;
        self.editor.debug_clip_planes = config.debug_clip_planes;
        self.editor.debug_point_cloud_chunks = config.debug_point_cloud_chunks;
        self.editor.plan_orbit_sensitivity = io::finite_clamped(config.plan_orbit_sensitivity, 0.0001, 0.02, io::default_plan_orbit_sensitivity());
        self.editor.plan_zoom_sensitivity = io::finite_clamped(config.plan_zoom_sensitivity, 0.0001, 0.05, io::default_plan_zoom_sensitivity());
        self.editor.plan_invert_vertical_look = config.plan_invert_vertical_look;
        self.editor.plan_invert_horizontal_look = config.plan_invert_horizontal_look;
        self.editor.fly_field_of_view_degrees = io::finite_clamped(config.fly_field_of_view_degrees, 20.0, 120.0, io::default_fly_field_of_view_degrees());
        self.editor.fly_mouse_look_sensitivity = io::finite_clamped(config.fly_mouse_look_sensitivity, 0.0001, 0.02, io::default_fly_mouse_look_sensitivity());
        self.editor.fly_invert_vertical_look = config.fly_invert_vertical_look;
        self.editor.fly_invert_horizontal_look = config.fly_invert_horizontal_look;
        self.editor.fly_near_clip_limit = io::finite_clamped(config.fly_near_clip_limit, 0.01, 100.0, io::default_fly_near_clip_limit());
        self.editor.fly_max_clip_span = io::finite_clamped(config.fly_max_clip_span, 100.0, 1_000_000.0, io::default_fly_max_clip_span());
        // Ids are handed out per run, so the palette's own counter starts
        // past whatever the file held.
        self.editor.delay_products = crate::ui::state::delay_products_from_stored(&config.delay_products);
        self.editor.next_delay_product_id = self.editor.delay_products.len() as u64;
        self.editor.active_delay_product = self.editor.delay_products.first().map(|product| product.id);
        self.editor.blast_library = config.blast_library.clone();
        self.editor.recent_functions_shown = config.recent_functions_shown.clamp(1, crate::ui::state::RECENT_FUNCTION_LIMIT as u32);
        // A key no row carries any more (a function since removed) is dropped.
        let mut recent = Vec::new();
        for row in config.recent_functions.iter().filter_map(|key| crate::ui::elements::main_menu::MenuRow::from_key(key)) {
            crate::ui::state::note_recent(&mut recent, row);
        }
        self.editor.recent_functions = recent;
        self.configure_graphics_camera_preferences();
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn web_new(event_loop_proxy: EventLoopProxy<AppEvent>) -> Result<Self> {
        crate::fonts::install_cjk_font_loader(event_loop_proxy.clone());
        let mut app = App {
            web_event_loop_proxy: Some(event_loop_proxy.clone()),
            ..App::default()
        };
        match io::load_config() {
            Ok(config) => app.apply_config(config),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => userspace_warn!("{}", crate::i18n::tr!("app-browser-preferences-load-failed", error = error.to_string())),
        }
        // As on the desktop, there is always a project to draw into: the
        // welcome splash sits over this one until it is dismissed, and its
        // name titles the window from the start.
        app.start_untitled_project()?;
        app.startup_dialog_dismissed = false;
        crate::app::web_storage::install_dirty_guard();
        crate::app::web_storage::install_paste_listener(event_loop_proxy.clone());
        {
            let proxy = event_loop_proxy.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let result = crate::app::web_storage::load_session_projects().await;
                let _ = proxy.send_event(AppEvent::BrowserProjectsRestored(result));
            });
        }
        Ok(app)
    }

    #[cfg(target_arch = "wasm32")]
    fn web_graphics_initialization(&mut self, window: Arc<Window>) {
        if !matches!(&self.web_graphics_state, GraphicsState::NotStarted) {
            return;
        }

        let Some(proxy) = self.web_event_loop_proxy.clone() else {
            let err = "browser event-loop is unavailable".to_string();
            userspace_error!("{err}");
            crate::show_web_startup_error(&err);

            self.web_graphics_state = GraphicsState::Failed;
            self.close_requested = true;
            return;
        };

        self.web_graphics_state = GraphicsState::Initializing;

        let result_slot = Rc::clone(&self.web_graphics_result);

        wasm_bindgen_futures::spawn_local(async move {
            let result = Graphics::new(window).await;

            *result_slot.borrow_mut() = Some(result);

            let _ = proxy.send_event(AppEvent::GraphicsInitializationFinished);
        });
    }

    fn active_document(&self) -> &Document {
        self.workspace.active_document().unwrap_or(&self.empty_document)
    }

    /// What the cursor is over at the standard pick threshold, honouring the
    /// editor's hidden and frozen sets and x-ray.
    pub(crate) fn pick_under_cursor(&self) -> Option<(SceneEntityId, DVec3)> {
        self.graphics.as_ref()?.pick_at_cursor(
            PICK_THRESHOLD_PX,
            crate::app::commands::prismoid_grid::with_prismoid_scene(&self.triangulations, &self.prismoid_scene),
            &self.editor.hidden_handles,
            &self.editor.frozen_handles,
            self.editor.xray_enabled,
        )
    }

    pub(crate) fn activate_project_for_object(&mut self, object_id: ObjectId) -> bool {
        let Some(index) = self.workspace.project_index_for_object(object_id) else {
            return false;
        };
        self.activate_project_index(index);
        true
    }

    pub(crate) fn activate_project_for_layer(&mut self, layer_id: LayerId) -> bool {
        let Some(index) = self.workspace.project_index_for_layer(layer_id) else {
            return false;
        };
        self.activate_project_index(index);
        true
    }

    fn active_layer(&self) -> Option<LayerId> {
        self.editor.active_layer.and_then(|layer| {
            self.workspace.active_project().and_then(|project| {
                // A referenced layer is read-only: nothing is drawn onto it.
                project
                    .project
                    .document
                    .layer(layer)
                    .is_some_and(|layer| layer.is_visible() && layer.reference.is_none())
                    .then_some(layer)
            })
        })
    }

    fn editing_ready(&self) -> bool {
        self.workspace.has_active_project() && !self.editor.fly_mode_enabled
    }

    fn set_active_project(&mut self, project: OpenProject) {
        self.clear_project_owned_data();
        let index = self.workspace.add_and_activate(project);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = self.workspace.projects[index].path.clone() {
            self.track_project_path(path);
        }
        self.clear_editor_transient_state();
        self.history.activate(self.workspace.projects[index].runtime_id);
        self.startup_dialog_dismissed = true;
        self.invalidate_geometry();
        self.persist_session();
        // The project's own items come in once this returns; the references'
        // land beside them on a later frame.
        self.reload_data_references();
    }

    /// Remember `path` as the most recently opened project.
    ///
    /// The list is kept in opening order, newest last, which is the order the
    /// splash's Recent block reverses to read top-down. A path that is already
    /// tracked moves to the end rather than staying where it first landed.
    #[cfg(not(target_arch = "wasm32"))]
    fn track_project_path(&mut self, path: PathBuf) {
        self.tracked_project_paths.retain(|tracked| tracked != &path);
        self.tracked_project_paths.push(path);
    }

    /// Look again for the tracked projects' files, at most every couple of
    /// seconds, so the Recent lists grey out a project that has been moved or
    /// deleted - whether before startup or since.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn refresh_missing_projects(&mut self) {
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

        let now = Instant::now();
        if self.missing_projects_checked_at.is_some_and(|checked| now.duration_since(checked) < INTERVAL) {
            return;
        }
        self.missing_projects_checked_at = Some(now);
        self.missing_project_paths = self.tracked_project_paths.iter().filter(|path| !path.is_file()).cloned().collect();
    }

    #[cfg(target_arch = "wasm32")]
    fn track_browser_project(&mut self, id: crate::model::project::ProjectId, name: String) {
        if let Some(project) = self.tracked_browser_projects.iter_mut().find(|project| project.id == id) {
            project.name = name;
        } else {
            self.tracked_browser_projects.push(crate::app::web_storage::BrowserProjectSummary { id, name });
        }
    }

    pub(super) fn touch_active_project_content(&mut self) {
        if let Some(project) = self.workspace.active_project_mut() {
            project.touch_content();
        }
    }

    /// The persisted presentation fields of one project item, as the `before`
    /// half of a style command.
    pub(crate) fn item_style(&self, item: ItemRef) -> Option<ItemStyle> {
        match item {
            ItemRef::Triangulation(id) => self.triangulations.iter().find(|entry| entry.id == id).map(ItemStyle::of_triangulation),
            ItemRef::BlockModel(id) => self.block_models.iter().find(|entry| entry.id == id).map(ItemStyle::of_block_model),
            ItemRef::DrillHole(id) => self.drill_holes.iter().find(|entry| entry.id == id).map(ItemStyle::of_drill_hole),
            ItemRef::PointCloud(id) => self.point_clouds.iter().find(|entry| entry.id == id).map(ItemStyle::of_point_cloud),
            ItemRef::Raster(id) => self.raster_textures.iter().find(|entry| entry.id == id).map(ItemStyle::of_raster),
            ItemRef::PrismoidGrid(id) => self.prismoid_grids.iter().find(|entry| entry.id == id).map(ItemStyle::of_prismoid_grid),
        }
    }

    /// Record a style change for one item, skipping the no-op case so an
    /// unchanged setting never lands on the undo stack.
    pub(crate) fn set_item_style(&mut self, item: ItemRef, after: ItemStyle) {
        let Some(before) = self.item_style(item) else {
            return;
        };
        if before == after {
            return;
        }
        self.execute_edit(Command::SetItemStyle { item, before, after });
    }

    /// Build a style command for one item without executing it, so several
    /// items can be changed as a single undo step.
    pub(crate) fn item_style_command(&self, item: ItemRef, change: impl FnOnce(ItemStyle) -> ItemStyle) -> Option<Command> {
        let before = self.item_style(item)?;
        let after = change(before.clone());
        (before != after).then_some(Command::SetItemStyle { item, before, after })
    }

    /// Delete one project item as an undo step, holding the item itself in the
    /// history so undo can put it back where it stood.
    ///
    /// Callers clear their own editor and dialog references first; undo goes
    /// through `drop_editor_references_to_missing_items` rather than trying to
    /// restore them, so a restored item comes back unselected.
    pub(crate) fn delete_project_item(&mut self, item: ItemRef) {
        if let Some(command) = Command::step(self.delete_item_commands(item)) {
            self.execute_edit(command);
        }
    }

    /// The commands deleting `item`, unlinking the solids that use it first
    /// so undo puts the item back before linking them to it again. Empty
    /// when the project has no such item.
    pub(crate) fn delete_item_commands(&self, item: ItemRef) -> Vec<Command> {
        if self.item_style(item).is_none() {
            return Vec::new();
        }
        let mut commands = self.workspace.active_document().map(|document| document.solid_unlinks(item)).unwrap_or_default();
        commands.push(Command::DeleteItem { item, index: 0, removed: None });
        commands
    }

    /// What the active project holds, by id, so [`Self::record_additions`]
    /// can tell what was added after.
    pub(crate) fn project_members(&self) -> ProjectMembers {
        let project = self.workspace.active_project();
        ProjectMembers {
            layers: project
                .map(|project| project.project.document.layers().iter().map(|layer| layer.id).collect())
                .unwrap_or_default(),
            folders: project
                .map(|project| {
                    SectionKind::ALL
                        .into_iter()
                        .flat_map(|section| project.project.folders.folders(section).iter().map(move |folder| (section, folder.id)))
                        .collect()
                })
                .unwrap_or_default(),
            items: (self.triangulations.iter().map(|item| ItemRef::Triangulation(item.id)))
                .chain(self.block_models.iter().map(|item| ItemRef::BlockModel(item.id)))
                .chain(self.drill_holes.iter().map(|item| ItemRef::DrillHole(item.id)))
                .chain(self.point_clouds.iter().map(|item| ItemRef::PointCloud(item.id)))
                .chain(self.raster_textures.iter().map(|item| ItemRef::Raster(item.id)))
                .collect(),
        }
    }

    /// Run `add`, which puts content into the project directly, and make
    /// everything it added one undo step.
    pub(crate) fn add_as_one_step<R>(&mut self, add: impl FnOnce(&mut Self) -> R) -> R {
        let before = self.project_members();
        let added = add(self);
        self.record_additions(&before, Vec::new());
        added
    }

    /// Take everything added to the active project since `before` (items,
    /// design layers with their objects, collections) back out, and put it
    /// back in as one undo step together with `also`. For an import, which
    /// installs what it reads piecemeal, so that one undo takes it all away.
    pub(crate) fn record_additions(&mut self, before: &ProjectMembers, also: Vec<Command>) {
        fn lift<T>(list: &mut Vec<T>, is_new: impl Fn(&T) -> bool, wrap: impl Fn(T) -> crate::model::OpenItem, into: &mut Vec<Command>) {
            let positions: Vec<usize> = list.iter().enumerate().filter(|(_, item)| is_new(item)).map(|(index, _)| index).collect();
            let mut lifted: Vec<(usize, T)> = positions.into_iter().rev().map(|index| (index, list.remove(index))).collect();
            // Put back lowest index first, each lands where it stood.
            lifted.reverse();
            into.extend(lifted.into_iter().map(|(index, item)| {
                let item = wrap(item);
                Command::AddItem {
                    item: item.item_ref(),
                    index,
                    added: Some(item),
                }
            }));
        }

        // Collections go first, so the layers and items in them find them
        // there when they come back, and last on undo.
        let mut commands = Vec::new();
        if let Some(project) = self.workspace.active_project_mut() {
            for section in SectionKind::ALL {
                let added: Vec<_> = project
                    .project
                    .folders
                    .folders(section)
                    .iter()
                    .filter(|folder| !before.folders.contains(&(section, folder.id)))
                    .cloned()
                    .collect();
                for folder in added {
                    project.project.folders.remove(section, folder.id);
                    commands.push(Command::AddFolder { section, folder });
                }
            }
            let document = &mut project.project.document;
            let added: Vec<LayerId> = document.layers().iter().map(|layer| layer.id).filter(|id| !before.layers.contains(id)).collect();
            for id in added {
                if let Some((layer, objects)) = document.take_layer_snapshot(id) {
                    commands.push(Command::AddLayerSnapshot { layer, objects });
                }
            }
        }
        let is_new = |item: ItemRef| !before.items.contains(&item);
        lift(
            &mut self.raster_textures,
            |item| is_new(ItemRef::Raster(item.id)),
            |item| crate::model::OpenItem::Raster(Box::new(item)),
            &mut commands,
        );
        lift(
            &mut self.triangulations,
            |item| is_new(ItemRef::Triangulation(item.id)),
            |item| crate::model::OpenItem::Triangulation(Box::new(item)),
            &mut commands,
        );
        lift(
            &mut self.block_models,
            |item| is_new(ItemRef::BlockModel(item.id)),
            |item| crate::model::OpenItem::BlockModel(Box::new(item)),
            &mut commands,
        );
        lift(
            &mut self.drill_holes,
            |item| is_new(ItemRef::DrillHole(item.id)),
            |item| crate::model::OpenItem::DrillHole(Box::new(item)),
            &mut commands,
        );
        lift(
            &mut self.point_clouds,
            |item| is_new(ItemRef::PointCloud(item.id)),
            |item| crate::model::OpenItem::PointCloud(Box::new(item)),
            &mut commands,
        );
        commands.extend(also);
        if let Some(command) = Command::step(commands) {
            self.execute_job_edit(command);
        }
    }

    /// Take the pointer state the UI frame ended in, and settle anything that
    /// was waiting for the gesture to finish.
    pub(crate) fn set_ui_pointer_gesture_active(&mut self, active: bool) {
        if self.ui_pointer_gesture_active && !active {
            self.history.end_interaction();
            self.reported_during_gesture.clear();
            if let Some(line) = self.deferred_gesture_log.take() {
                userspace_log!("{line}");
            }
        }
        self.ui_pointer_gesture_active = active;
    }

    /// Log `line`, or - if a pointer gesture is still running - hold it until
    /// the gesture ends, replacing whatever it was previously going to say.
    ///
    /// A drag reports a new value every frame; only the one it settles on is
    /// worth a console line, and it is not known to be the last until the
    /// pointer comes up.
    pub(crate) fn log_when_gesture_ends(&mut self, line: String) {
        if self.ui_pointer_gesture_active {
            self.deferred_gesture_log = Some(line);
        } else {
            userspace_log!("{line}");
        }
    }

    /// Whether this command should open a console report, or is a repeat of
    /// one the gesture in progress has already reported.
    fn should_report_to_console(&mut self, command: &crate::ui::state::UiCommand) -> bool {
        if !self.ui_pointer_gesture_active {
            return true;
        }
        let kind = std::mem::discriminant(command);
        if self.reported_during_gesture.contains(&kind) {
            return false;
        }
        self.reported_during_gesture.push(kind);
        true
    }

    /// Content epoch of the active project, for recording a command whose
    /// effect is already applied.
    pub(super) fn active_project_content_epoch(&self) -> u64 {
        self.workspace.active_project().map_or(0, |project| project.content.epoch())
    }

    /// Borrow the active project's document and content epoch together with
    /// the project items, and run `body` against the pair of that target and
    /// the history.
    ///
    /// The target is assembled here rather than behind an `edit_target()`
    /// accessor because it borrows five App fields at once: a method returning
    /// it would borrow all of `self` and so could not coexist with
    /// `&mut self.history`.
    fn with_edit_target<R>(&mut self, body: impl FnOnce(&mut crate::model::History, &mut EditTarget<'_>) -> R) -> Option<(R, StepEffects)> {
        let index = self.workspace.active_index?;
        let project = self.workspace.projects.get_mut(index)?;
        let mut target = EditTarget {
            document: &mut project.project.document,
            folders: &mut project.project.folders,
            content: &mut project.content,
            triangulations: &mut self.triangulations,
            block_models: &mut self.block_models,
            drill_holes: &mut self.drill_holes,
            point_clouds: &mut self.point_clouds,
            rasters: &mut self.raster_textures,
            prismoid_grids: &mut self.prismoid_grids,
            effects: StepEffects::default(),
        };
        let result = body(&mut self.history, &mut target);
        let effects = std::mem::take(&mut target.effects);
        Some((result, effects))
    }

    /// Whether the user was at work within `settle` of `since`, when an Auto
    /// run's inputs last changed. Only then is there an edit to wait out:
    /// inputs that changed with nobody editing - a project opening, a step
    /// finishing - are already settled.
    pub(crate) fn editing_near(&self, since: Instant, settle: std::time::Duration) -> bool {
        self.ui_pointer_gesture_active || self.last_ui_command_at.is_some_and(|at| at + settle >= since)
    }

    /// Apply `command` to the active project and record it as one undo step.
    ///
    /// Every persisted edit should come through here - or through
    /// [`Self::record_applied_edit`] for one already committed by a live drag -
    /// so that anything able to dirty the project can also be taken back.
    pub(crate) fn execute_edit(&mut self, command: Command) {
        self.execute_edit_continuing(command, true);
    }

    /// Same, for the result of a background job applied on the UI thread: an
    /// undo step of its own, never folded into a gesture the user happens to
    /// be making when the job finishes.
    pub(crate) fn execute_job_edit(&mut self, command: Command) {
        self.execute_edit_continuing(command, false);
    }

    /// `may_continue` lets the edit extend the gesture the pointer is still
    /// driving, if there is one.
    fn execute_edit_continuing(&mut self, command: Command, may_continue: bool) {
        if let Some(name) = self.referenced_changed_by(&command) {
            crate::userspace_warn!("{}", crate::i18n::tr!("cmd-referenced-read-only", name = name));
            return;
        }
        let mut layers = Vec::new();
        if let Some(document) = self.workspace.active_document() {
            command.required_layers(false, document, &mut layers);
            if layers.iter().any(|id| document.deferred_layers.contains_key(id)) {
                self.restore_layers_for(layers, move |app| app.execute_edit_continuing(command, may_continue));
                return;
            }
        }

        let mut needed = Vec::new();
        command.required_items(false, &mut needed);
        if needed.iter().any(|item| self.project_item_state(*item).is_some_and(|state| state.deferred.is_some())) {
            self.restore_items_for(needed, move |app| app.execute_edit_continuing(command, may_continue));
            return;
        }
        let continuing = may_continue && self.ui_pointer_gesture_active;
        // Loading, showing or styling what a data reference shows is no
        // unsaved work: none of it is saved with the project.
        let runtime = self.workspace.active_project().map(|project| project.runtime_id);
        let leaves_saved = self.only_styles_referenced(&command) && runtime.is_some_and(|runtime| !self.project_content_is_dirty(runtime));
        let Some(((), effects)) = self.with_edit_target(|history, target| history.execute(target, command, continuing)) else {
            return;
        };
        self.apply_step_effects(effects);
        if leaves_saved {
            self.mark_all_project_content_saved();
        }
    }

    /// Whether `command` only loads, shows, hides or restyles what data
    /// references show.
    fn only_styles_referenced(&self, command: &Command) -> bool {
        match command {
            Command::SetItemStyle { item, .. } => self.item_is_referenced(*item).is_some(),
            Command::SetLayerLoaded { id, .. } | Command::SetLayerHidden { id, .. } => self.layer_is_referenced(*id).is_some(),
            Command::Batch(commands) => !commands.is_empty() && commands.iter().all(|command| self.only_styles_referenced(command)),
            _ => false,
        }
    }

    /// Same, for a command produced by a project-scoped background job. The
    /// caller has already validated the open-project runtime token.
    pub(crate) fn execute_edit_for(&mut self, runtime_id: u32, command: Command) {
        if let Some(name) = self.referenced_changed_by(&command) {
            crate::userspace_warn!("{}", crate::i18n::tr!("cmd-referenced-read-only", name = name));
            return;
        }
        let Some(((), effects)) = self.with_edit_target(|history, target| history.execute_for(runtime_id, target, command)) else {
            return;
        };
        self.apply_step_effects(effects);
    }

    /// Record a document command whose effect the caller has already applied,
    /// such as an interactive drag committed on mouse release.
    pub(crate) fn record_applied_edit(&mut self, command: Command) {
        let epoch = self.active_project_content_epoch();
        // Geology's drag and nudge of one held vertex undo as one step.
        if let Some(onto) = self.vertex_edit_revision {
            self.vertex_edit_revision = Some(Some(self.history.push_applied_merging(epoch, command, onto)));
            return;
        }
        self.history.push_applied(epoch, command);
    }

    /// Drop editor references to items the project no longer holds.
    ///
    /// Undo and redo can add an item back or take one away, and unlike a
    /// deliberate delete there is no single call site to clean up after. The
    /// sets are keyed by scene entity, so one sweep covers every kind.
    fn drop_editor_references_to_missing_items(&mut self) {
        if self
            .editor
            .active_layer
            .is_some_and(|id| self.workspace.active_document().is_none_or(|document| document.layer(id).is_none_or(|layer| !layer.loaded)))
        {
            self.editor.active_layer = None;
        }
        let exists = |entity: &SceneEntityId| match entity {
            SceneEntityId::HaulRoad(id) => self.workspace.active_document().is_some_and(|d| d.haulage().road(*id).is_some()),
            SceneEntityId::HaulNode(id) => self.workspace.active_document().is_some_and(|d| d.haulage().node(*id).is_some()),
            SceneEntityId::Object(id) => self.workspace.active_document().is_some_and(|document| {
                document
                    .get_object(*id)
                    .is_some_and(|object| document.layer(object.layer()).is_some_and(|layer| layer.loaded))
            }),
            SceneEntityId::Triangulation(id) => self.triangulations.iter().any(|item| item.id == *id),
            SceneEntityId::BlockModel(id) => self.block_models.iter().any(|item| item.id == *id),
            SceneEntityId::DrillHole(id) => self.drill_holes.iter().any(|item| item.id == *id),
            SceneEntityId::PointCloud(id) => self.point_clouds.iter().any(|item| item.id == *id),
            SceneEntityId::Raster(id) => self.raster_textures.iter().any(|item| item.id == *id),
            SceneEntityId::PrismoidGrid(id) => self.prismoid_grids.iter().any(|item| item.id == *id),
        };
        let missing: Vec<SceneEntityId> = self
            .editor
            .selected_handles
            .iter()
            .chain(self.editor.hidden_handles.iter())
            .chain(self.editor.explicitly_frozen.iter())
            .chain(self.editor.frozen_handles.iter())
            .chain(self.editor.translucent_handles.iter())
            .filter(|entity| !exists(entity))
            .copied()
            .collect();
        for entity in missing {
            self.editor.selected_handles.remove(&entity);
            self.editor.hidden_handles.remove(&entity);
            self.editor.explicitly_frozen.remove(&entity);
            self.editor.frozen_handles.remove(&entity);
            self.editor.translucent_handles.remove(&entity);
        }
        if self.active_triangulation.is_some_and(|id| !self.triangulations.iter().any(|item| item.id == id)) {
            self.active_triangulation = None;
        }
        if self.editor.active_drill_hole.is_some_and(|id| !self.drill_holes.iter().any(|item| item.id == id)) {
            self.editor.active_drill_hole = None;
        }
        if self.editor.tie_anchor.is_some_and(|anchor| !self.drill_holes.iter().any(|item| item.id == anchor.dataset)) {
            self.editor.end_tie_chain();
        }
        let drill_holes = &self.drill_holes;
        self.editor.retain_drill_hole_datasets(|dataset| drill_holes.iter().any(|item| item.id == dataset));
        let (projects, triangulations) = (&self.workspace.projects, &self.triangulations);
        self.session.retain_live(
            |runtime_id, layer| {
                projects
                    .iter()
                    .any(|project| project.runtime_id == runtime_id && project.project.document.layer(layer).is_some())
            },
            |surface| triangulations.iter().any(|item| item.id == surface),
        );
        if self
            .editor
            .initiation_dialog
            .as_ref()
            .is_some_and(|dialog| !self.drill_holes.iter().any(|item| item.id == dialog.target.dataset))
        {
            self.editor.initiation_dialog = None;
        }
    }

    /// Carry out the follow-up work an applied or reverted command reported:
    /// what to invalidate, what to re-persist, what to decode again.
    fn apply_step_effects(&mut self, effects: StepEffects) {
        for item in effects.unloaded_items {
            match item {
                ItemRef::Triangulation(id) => self.release_triangulation_runtime(id),
                ItemRef::BlockModel(id) => self.release_blockmodel_runtime(id),
                ItemRef::DrillHole(id) => self.release_drillhole_runtime(id),
                ItemRef::PointCloud(id) => self.release_pointcloud_runtime(id),
                ItemRef::Raster(id) => self.release_raster_runtime(id),
                ItemRef::PrismoidGrid(_) => {}
            }
        }
        self.evict_unloaded_items();
        self.evict_unloaded_layers();
        self.drop_editor_references_to_missing_items();
        if effects.items_changed {
            self.sync_hidden_handles();
        }
        if effects.document_changed {
            self.invalidate_geometry();
        }
        if effects.items_changed {
            self.invalidate_topology_bounds_and_redraw();
            self.invalidate_overlay();
        }
        if effects.membership_changed {
            self.persist_session();
        }
        for id in effects.block_model_decodes {
            self.spawn_block_model_values_decode(id);
        }
        self.refresh_seam_surface_dialog(false);
        self.redraw_requested = true;
    }

    /// Dirty state for the complete OMF aggregate, including item revisions
    /// and collection membership as well as the Designs document. Keeping
    /// this check at the aggregate boundary ensures the title, close prompt,
    /// and Save command cannot overlook a dirty item row.
    pub(crate) fn project_content_is_dirty(&self, runtime_id: u32) -> bool {
        let Some(project) = self.workspace.active_project().filter(|project| project.runtime_id == runtime_id) else {
            return false;
        };
        let membership_changed = |current: &[u64], saved: &[(u64, u64)]| current.len() != saved.len() || current.iter().any(|id| !saved.iter().any(|(saved_id, _)| saved_id == id));
        project.has_unsaved_changes()
            || self.triangulations.iter().any(|item| item.state.is_dirty())
            || self.block_models.iter().any(|item| item.state.is_dirty())
            || self.drill_holes.iter().any(|item| item.state.is_dirty())
            || self.point_clouds.iter().any(|item| item.state.is_dirty())
            || self.raster_textures.iter().any(|item| item.state.is_dirty())
            || self.prismoid_grids.iter().any(|item| item.state.is_dirty())
            || membership_changed(
                &self.triangulations.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
                &self.project_asset_baseline.triangulations,
            )
            || membership_changed(
                &self.block_models.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
                &self.project_asset_baseline.block_models,
            )
            || membership_changed(
                &self.drill_holes.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
                &self.project_asset_baseline.drill_holes,
            )
            || membership_changed(
                &self.point_clouds.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
                &self.project_asset_baseline.point_clouds,
            )
            || membership_changed(
                &self.raster_textures.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
                &self.project_asset_baseline.rasters,
            )
            || membership_changed(
                &self.prismoid_grids.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
                &self.project_asset_baseline.prismoid_grids,
            )
    }

    pub(super) fn project_asset_save_token(&self) -> SaveToken {
        SaveToken {
            folders: Box::new(self.workspace.active_project().map(|project| project.project.folders.clone()).unwrap_or_default()),
            triangulations: self
                .triangulations
                .iter()
                .filter(|item| item.state.is_working())
                .map(|item| (item.id.0, item.state.epoch()))
                .collect(),
            block_models: self
                .block_models
                .iter()
                .filter(|item| item.state.is_working())
                .map(|item| (item.id.0, item.state.epoch()))
                .collect(),
            drill_holes: self
                .drill_holes
                .iter()
                .filter(|item| item.state.is_working())
                .map(|item| (item.id.0, item.state.epoch()))
                .collect(),
            point_clouds: self
                .point_clouds
                .iter()
                .filter(|item| item.state.is_working())
                .map(|item| (item.id.0, item.state.epoch()))
                .collect(),
            rasters: self
                .raster_textures
                .iter()
                .filter(|item| item.state.is_working())
                .map(|item| (item.id.0, item.state.epoch()))
                .collect(),
            prismoid_grids: self
                .prismoid_grids
                .iter()
                .filter(|item| item.state.is_working())
                .map(|item| (item.id.0, item.state.epoch()))
                .collect(),
        }
    }

    pub(super) fn mark_project_asset_snapshot_saved(&mut self, token: &SaveToken) {
        for (id, epoch) in &token.triangulations {
            if let Some(item) = self.triangulations.iter_mut().find(|item| item.id.0 == *id) {
                item.state.mark_snapshot_saved(*epoch);
            }
        }
        for (id, epoch) in &token.block_models {
            if let Some(item) = self.block_models.iter_mut().find(|item| item.id.0 == *id) {
                item.state.mark_snapshot_saved(*epoch);
            }
        }
        for (id, epoch) in &token.drill_holes {
            if let Some(item) = self.drill_holes.iter_mut().find(|item| item.id.0 == *id) {
                item.state.mark_snapshot_saved(*epoch);
            }
        }
        for (id, epoch) in &token.point_clouds {
            if let Some(item) = self.point_clouds.iter_mut().find(|item| item.id.0 == *id) {
                item.state.mark_snapshot_saved(*epoch);
            }
        }
        for (id, epoch) in &token.rasters {
            if let Some(item) = self.raster_textures.iter_mut().find(|item| item.id.0 == *id) {
                item.state.mark_snapshot_saved(*epoch);
            }
        }
        for (id, epoch) in &token.prismoid_grids {
            if let Some(item) = self.prismoid_grids.iter_mut().find(|item| item.id.0 == *id) {
                item.state.mark_snapshot_saved(*epoch);
            }
        }
        self.project_asset_baseline = token.clone();
    }

    pub(super) fn mark_all_project_content_saved(&mut self) {
        for item in &mut self.triangulations {
            item.state.mark_saved();
        }
        for item in &mut self.block_models {
            item.state.mark_saved();
        }
        for item in &mut self.drill_holes {
            item.state.mark_saved();
        }
        for item in &mut self.point_clouds {
            item.state.mark_saved();
        }
        for item in &mut self.raster_textures {
            item.state.mark_saved();
        }
        for item in &mut self.prismoid_grids {
            item.state.mark_saved();
        }
        if let Some(project) = self.workspace.active_project_mut() {
            project.mark_saved();
        }
        self.project_asset_baseline = self.project_asset_save_token();
    }

    /// Drop the single project's retained content and every derived runtime
    /// cache before New/Open installs a replacement project. File-dialog
    /// lifecycle code resolves unsaved-work confirmation before calling this.
    fn clear_project_owned_data(&mut self) {
        // The outgoing project's file is free for others to edit again.
        self.release_project_lock();
        self.clear_explorer_preview();
        // Drillhole loads are said by name, as a project switch says them;
        // the rest go silently.
        self.cancel_drill_hole_loads(|_| true);
        // A browser save already holds its own snapshot and still owes the
        // completion handler a result; cancelling it would strand the pending
        // flag and lose a save the user asked for.
        #[cfg(target_arch = "wasm32")]
        self.cancel_jobs(|key| !matches!(key, jobs::JobKey::BrowserProjectSave { .. }));
        #[cfg(not(target_arch = "wasm32"))]
        self.cancel_jobs(|_| true);
        // A calculated schedule describes one project's ground and does not
        // outlive it; a run in flight was cancelled with every other job above.
        self.pending_schedule_run = None;
        self.schedule_calculation = None;
        self.schedule_run_diagnostics = None;
        for (ticket, _, _, report) in std::mem::take(&mut self.pending_triangulation_loads) {
            self.cancel_background_task(ticket);
            if let Some(report) = report {
                report.cancel();
            }
        }
        for (ticket, _, _, report) in std::mem::take(&mut self.pending_block_model_loads) {
            self.cancel_background_task(ticket);
            if let Some(report) = report {
                report.cancel();
            }
        }
        for (ticket, _, _, report) in std::mem::take(&mut self.pending_point_cloud_loads) {
            self.cancel_background_task(ticket);
            if let Some(report) = report {
                report.cancel();
            }
        }
        for (ticket, _, _, report) in std::mem::take(&mut self.pending_raster_loads) {
            self.cancel_background_task(ticket);
            if let Some(report) = report {
                report.cancel();
            }
        }

        self.workspace = ProjectStore::default();
        // Runtime ids restart at one here; in-flight work must not follow.
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        #[cfg(target_arch = "wasm32")]
        self.browser_saves_pending.clear();
        self.history = crate::model::History::new();
        self.triangulations.clear();
        self.next_triangulation_id = 0;
        self.active_triangulation = None;
        // Keyed by ids that restart here, so they cannot outlive the project.
        self.session.clear();
        self.block_models.clear();
        self.next_block_model_id = 0;
        self.drill_holes.clear();
        self.well_logs.clear();
        self.next_drill_hole_id = 0;
        self.point_clouds.clear();
        self.next_point_cloud_id = 0;
        self.raster_textures.clear();
        self.next_raster_texture_id = 0;
        self.prismoid_grids.clear();
        self.prismoid_drawn.clear();
        self.prismoid_scene.clear();
        self.prismoid_rasters.clear();
        self.prismoid_scene_key = None;
        self.prismoid_refused.clear();
        self.next_prismoid_grid_id = 0;
        self.project_asset_baseline = SaveToken::default();
        self.clear_editor_transient_state();
        // Scenarios, runs and results belong to the outgoing project; the next
        // one's scenarios are read from it when the list first opens.
        self.editor.optimization = Default::default();
        // The playback deck played one of its block models: it goes with it.
        if let Some(animation) = self.editor.field_animation.take() {
            self.editor.isolated_entity = animation.restore.isolated_entity;
        }
        self.scene_document_key = None;
        self.section_surface_lines_key = None;
        self.section_surface_colors.clear();
        self.section_cells_key = None;
        // Item and object ids restart with the replacement project, so the
        // renderer's id-keyed caches would otherwise keep drawing this
        // project's geometry under the next one's items until something
        // that clears them (a view fit) happened to run.
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.clear_item_caches();
            // Leaving the section above cut nothing, so the lines and cells
            // go with their keys, or they stay drawn over the next project.
            graphics.set_section_surface_lines(Vec::new());
            graphics.set_section_cells(Vec::new());
        }
        self.redraw_requested = true;
    }

    fn activate_project_index(&mut self, index: usize) {
        if self.workspace.active_index == Some(index) {
            return;
        }
        let active_tool = self.editor.active_tool;
        self.clear_editor_transient_state();
        // Object interaction is allowed to retarget the current tool to a
        // different project. Its project-specific preview state was cleared
        // above, but the chosen tool itself remains armed.
        self.editor.active_tool = active_tool;
        self.workspace.set_active_index(index);
        self.history.activate(self.workspace.projects[index].runtime_id);
        self.cancel_drill_hole_loads_for_other_projects();
        self.persist_session();
        self.invalidate_overlay();
    }

    fn clear_editor_transient_state(&mut self) {
        self.clear_rotation_centre();
        // Resolve document-backed drafts while their source identity is still
        // available. These helpers locate the owning project explicitly, so
        // this is also safe when a newly opened project has already become
        // active.
        if self.has_pending_move_delta() {
            self.restore_move_session_original();
            // And the collar session beside it: a preview standing when the
            // project changes is written into its dataset already, so dropping
            // it below without this leaves the holes moved and the item
            // starred over an edit nothing can undo.
            self.restore_collar_session();
        }
        if self.editor.text_editing_enabled {
            self.cancel_text_edit();
        }
        // A section's plane and slab are in the coordinates of the project it was cut from, so it is left whenever the active project changes.
        self.leave_slice_mode();
        self.editor.clear_project_transients();
        self.pending_selection_click = None;
        // Clear any in-progress gesture so it cannot bleed into the new project.
        self.move_session_original = None;
        self.collar_move_session = None;
        self.collar_rotation = None;
        self.collar_rotate_drag = None;
        self.drag = None;
        self.gizmo_drag = None;
        self.editor.gizmo_drag_axis_index = None;
        self.editor.gizmo_drag_plane_index = None;
        self.editor.rotate_gizmo_drag_ring = None;
        self.editor.rotate_preview_active = false;
    }

    /// The surface size to configure for a pending resize, if one is due.
    ///
    /// Every configuration hands the browser a new canvas drawing buffer and
    /// swapchain, and those are released on its collection schedule rather
    /// than ours - a fast drag can outrun it and exhaust the tab's GPU memory
    /// even though the attachments we own are destroyed promptly. So while a
    /// drag is still moving the surface is configured to a coarsely rounded
    /// size and reused until the window outgrows it, which makes most frames
    /// of a drag reconfigure nothing at all. The browser scales that slightly
    /// oversized buffer onto the canvas, and the exact size is applied once
    /// the drag settles. Native windowing has no such collection delay, so it
    /// always takes the exact size.
    fn take_resize_to_apply(&mut self, now: Instant) -> Option<winit::dpi::PhysicalSize<u32>> {
        let requested = self.pending_resize?;
        let settled = self.last_resize_event.is_none_or(|last| now.duration_since(last) >= RESIZE_SETTLE_DELAY);
        let current = self.graphics.as_ref().map(Graphics::surface_size)?;
        if settled || !cfg!(target_arch = "wasm32") {
            self.pending_resize = None;
            return Some(requested);
        }
        // Left pending deliberately: the exact size still has to land when the
        // drag stops, and `about_to_wait` schedules the wake-up for it.
        Some(winit::dpi::PhysicalSize::new(
            drag_surface_extent(current.width, requested.width),
            drag_surface_extent(current.height, requested.height),
        ))
    }

    /// How long to hold off the next frame.
    ///
    /// While resizing, the resize cap deliberately renders below the display's
    /// rate: attachments are rebuilt every frame and the interaction stays
    /// responsive for costing fewer of them. In the browser each applied
    /// resize also reconfigures the surface, and the swapchain images that
    /// replaces are released on the browser's schedule rather than ours, so a
    /// fast drag there is capped harder still - the alternative is exhausting
    /// GPU memory and losing the device mid-drag. Otherwise the cap only applies
    /// with vsync off - with it on the display already paces presentation, and
    /// a cap the refresh rate does not divide evenly just makes every frame
    /// miss its slot and wait for the next one (144 on a 165 Hz display
    /// presents 82.5 times a second, not 144).
    /// Count one frame, begun at `frame_start`, toward the frame counter.
    ///
    /// Rendering is on demand, so the time between two frames is often the app
    /// waiting for input, not drawing. Only time from when a redraw was first
    /// wanted to when its frame finished counts: back-to-back frames still add
    /// up to the full display interval (the vsync wait and the frame limiter
    /// included), while a pause of any length adds nothing. A redraw asked for
    /// outside `about_to_wait` (winit, the compositor, a direct request) is
    /// timed from the frame's own start.
    ///
    /// Published once per window of busy time so the readout is legible;
    /// averaging instantaneous rates instead would be dominated by the short
    /// frame of each vsync pair (16 ms + 0.8 ms reads as 600+ fps).
    fn record_frame_time(&mut self, frame_start: Instant) {
        const WINDOW_SECONDS: f32 = 0.2;
        let end = Instant::now();
        let demanded = self.frame_demanded_at.take().unwrap_or(frame_start).min(frame_start);
        let busy_from = self.last_frame_end.map_or(demanded, |last_end| last_end.max(demanded));
        self.last_frame_end = Some(end);
        let (frames, elapsed) = &mut self.editor.frame_rate_window;
        *frames += 1;
        *elapsed += end.saturating_duration_since(busy_from).as_secs_f32();
        if *elapsed >= WINDOW_SECONDS {
            self.editor.measured_fps = Some(*frames as f32 / *elapsed);
            self.editor.frame_rate_window = (0, 0.0);
        }
    }

    fn frame_interval(&self) -> Duration {
        if self.surface_retry_pending {
            // Failed acquisition never reaches present, so vsync cannot pace it.
            Duration::from_millis(250)
        } else if self.pending_resize.is_some() {
            let cap = if cfg!(target_arch = "wasm32") {
                self.editor.resize_frame_rate_cap.min(WEB_RESIZE_FRAME_RATE_CAP)
            } else {
                self.editor.resize_frame_rate_cap
            };
            rate_interval(cap)
        } else if self.editor.vsync_enabled {
            Duration::ZERO
        } else {
            rate_interval(self.editor.frame_rate_cap)
        }
    }

    /// Mirror everything persisted as hidden - design objects, and project
    /// items hidden from the explorer's eye - into the editor's unified scene
    /// filter, which the renderer, picking and selection all read.
    fn sync_hidden_handles(&mut self) {
        self.editor.hidden_handles.clear();
        if let Some(project) = self.workspace.active_project() {
            self.editor.hidden_handles.extend(project.project.document.hidden_object_ids().map(SceneEntityId::Object));
        }
        let hidden = self
            .triangulations
            .iter()
            .filter(|item| item.state.hidden)
            .map(|item| item.entity_id())
            .chain(self.block_models.iter().filter(|item| item.state.hidden).map(|item| item.entity_id()))
            .chain(self.drill_holes.iter().filter(|item| item.state.hidden).map(|item| item.entity_id()))
            .chain(self.point_clouds.iter().filter(|item| item.state.hidden).map(|item| item.entity_id()))
            .chain(self.prismoid_grids.iter().filter(|item| item.state.hidden).map(|item| item.entity_id()))
            .chain(self.raster_textures.iter().filter(|item| item.state.hidden).map(|item| SceneEntityId::Raster(item.id)));
        self.editor.hidden_handles.extend(hidden);
        // One entity shown alone, hidden or not (a pick on it).
        if let Some(keep) = self.editor.isolated_entity {
            let everything = self
                .scene_document
                .objects()
                .iter()
                .map(|object| SceneEntityId::Object(object.id()))
                .chain(self.triangulations.iter().map(|item| item.entity_id()))
                .chain(self.block_models.iter().map(|item| item.entity_id()))
                .chain(self.drill_holes.iter().map(|item| item.entity_id()))
                .chain(self.point_clouds.iter().map(|item| item.entity_id()))
                .chain(self.prismoid_grids.iter().map(|item| item.entity_id()))
                .chain(self.raster_textures.iter().map(|item| SceneEntityId::Raster(item.id)))
                .filter(|entity| *entity != keep)
                .collect::<Vec<_>>();
            self.editor.hidden_handles.extend(everything);
            self.editor.hidden_handles.remove(&keep);
        }
    }

    fn invalidate_geometry(&mut self) {
        // Project-persistent design visibility is mirrored into the editor's
        // unified scene filter so selection tools that query the retained
        // document directly exclude the same objects as the rendered scene.
        self.sync_hidden_handles();
        // Many of the ~90 invalidation sites fire for editor-state reasons
        // (selection, tool changes) with the documents untouched; the
        // composite clone and snap index only need refreshing when the
        // workspace contents actually changed.
        let composite_key = self.workspace.composite_key();
        if Some(composite_key) != self.scene_document_key {
            self.scene_document = if self.editor.is_water_run() {
                // A rain simulation's tab shows its ground and its water,
                // and nothing of the project's.
                Document::new()
            } else if self.editor.is_planning_cut_step() {
                let mut scene = Document::new();
                if let Some(document) = self.workspace.active_document() {
                    scene.clone_reserve_fields_from(document);
                    scene.clone_solids_from(document);
                }
                scene
            } else {
                self.workspace.scene_document()
            };
            if let Some((solid, band)) = self.editor.planning_cut_target()
                && let Some(bench) = self
                    .workspace
                    .active_document()
                    .and_then(|doc| doc.solid(solid))
                    .and_then(|solid| solid.blasting.drawing(band.base, self.editor.is_dig_strips_step()))
                && let Some(layer) = &bench.planning_layer
            {
                self.scene_document.append_layer_snapshot_unindexed(
                    layer,
                    bench.cuts.iter().map(|cut| (cut, self.workspace.active_document().unwrap().object_revision(cut.id()))),
                );
                self.scene_document.rebuild_object_index();
            }
            self.editor.planning_cut_spacing_m = if self.editor.is_planning_cut_step() {
                crate::model::arrangement::typical_spacing(&crate::model::arrangement::cut_lines(self.scene_document.objects())) as f32
            } else {
                0.0
            };
            self.scene_document_key = Some(composite_key);
            self.populated_layers = self.scene_document.objects().iter().map(crate::model::Object::layer).collect();
            // The snap index rebuild is deferred to the next snap/orbit
            // query: many edits never snap before the next edit, and the
            // BVH build is the expensive part.
            self.snap_index_dirty = true;
        }
        self.expand_layer_locks(composite_key);
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.invalidate_geometry();
        }
        self.redraw_requested = true;
    }

    /// Mirror `EditorState::locked_layers` onto the individual object handles
    /// in `frozen_handles`.
    ///
    /// Picking, snapping and marquee selection all filter on that one set, so
    /// expanding the layer lock here keeps a layer lock from needing its own
    /// check at each of those sites. Objects frozen by name
    /// (`explicitly_frozen`) survive the rebuild; everything else on an
    /// unlocked layer is released.
    ///
    /// Walking the document is only worth doing when the lock set or the
    /// document contents actually changed, which is what `layer_lock_key`
    /// tracks - with no layer locked (the usual case) the whole pass is two
    /// hashes and a `retain` over a small set.
    fn expand_layer_locks(&mut self, composite_key: u64) {
        let locked_key = self.editor.locked_layers.iter().fold(self.editor.locked_layers.len() as u64, |acc, layer| {
            let mut hasher = DefaultHasher::new();
            layer.hash(&mut hasher);
            acc ^ hasher.finish()
        });
        if self.layer_lock_key == Some((composite_key, locked_key)) {
            return;
        }
        self.layer_lock_key = Some((composite_key, locked_key));
        self.editor
            .frozen_handles
            .retain(|handle| !matches!(handle, SceneEntityId::Object(_)) || self.editor.explicitly_frozen.contains(handle));
        if self.editor.locked_layers.is_empty() {
            return;
        }
        let Some(project) = self.workspace.active_project() else {
            return;
        };
        for object in project.project.document.objects() {
            if self.editor.locked_layers.contains(&object.layer()) {
                let handle = SceneEntityId::Object(object.id());
                self.editor.frozen_handles.insert(handle);
                self.editor.selected_handles.remove(&handle);
            }
        }
    }

    /// Request a redraw for topology-only style/selection changes without
    /// rebuilding the document vector scene.
    ///
    /// Triangulations and block models render from their own per-item GPU
    /// caches (`triangulation_gpu` / `block_model_gpu`), which re-sync every
    /// frame with per-id dirty checks.
    fn request_topology_redraw(&mut self) {
        self.redraw_requested = true;
    }

    /// Request a topology redraw and refresh cached scene bounds, without
    /// rebuilding the document vector scene.
    fn invalidate_topology_bounds_and_redraw(&mut self) {
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.invalidate_scene_bounds();
        }
        self.request_topology_redraw();
    }

    /// Rebuild the snap index from the current scene document if an edit
    /// invalidated it. Call before handing `self.snap_index` to a query.
    fn refresh_snap_index(&mut self) {
        if self.snap_index_dirty {
            self.snap_index = ObjectSnapIndex::build(&self.scene_document);
            self.snap_index_dirty = false;
        }
    }

    pub(crate) fn invalidate_overlay(&mut self) {
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.invalidate_overlay();
        }
        self.redraw_requested = true;
    }

    pub(crate) fn begin_topology_load(&mut self) -> BackgroundTaskTicket {
        let ticket = self.background_tasks.begin();
        self.update_background_task_cursor();
        self.redraw_requested = true;
        ticket
    }

    /// Begin a background task that reports itself in the status bar. The
    /// returned [`Progress`](crate::model::progress::Progress) is cloned into
    /// the worker, which reports through it; the bar samples it each frame and
    /// stops showing the task when its ticket settles or is cancelled.
    pub(crate) fn begin_reported_task(&mut self, label: impl Into<String>) -> (BackgroundTaskTicket, crate::model::progress::Progress) {
        let ticket = self.begin_topology_load();
        let progress = crate::model::progress::Progress::new();
        self.background_tasks.report(ticket, label.into(), progress.clone());
        (ticket, progress)
    }

    /// Begin a background task that says nothing about itself: no status-bar
    /// row, no busy pointer, and no frame held open on its behalf. For work
    /// whose progress the page it belongs to already shows, and for work that
    /// reruns often enough that a readout would be a flicker rather than a
    /// report.
    pub(crate) fn begin_quiet_task(&mut self) -> (BackgroundTaskTicket, crate::model::progress::Progress) {
        // Marked quiet before the pointer is set, or the busy pointer would
        // show from now until the task settles.
        let ticket = self.background_tasks.begin();
        self.background_tasks.quiet.insert(ticket);
        self.update_background_task_cursor();
        self.redraw_requested = true;
        (ticket, crate::model::progress::Progress::new())
    }

    /// Hand the status bar the reported tasks still running and those that
    /// finished since last frame. Called once per frame after the `poll_*`
    /// drains.
    pub(crate) fn refresh_status_message(&mut self) {
        let tasks = self.background_tasks.status_tasks();
        // Workers only wake the loop when they finish, so keep redrawing while
        // one is running: otherwise a determinate ring would freeze part-way
        // and only jump to its final value at the end.
        self.redraw_requested |= !tasks.is_empty();
        for finished in std::mem::take(&mut self.background_tasks.completed) {
            self.editor.record_finished_task(finished);
        }
        self.editor.status_tasks = tasks;
    }

    /// Move one CPU ticket through the UI-apply phase and either settle it or
    /// retain it until the renderer confirms its GPU upload is complete.
    pub(crate) fn finish_background_task(&mut self, ticket: BackgroundTaskTicket, needs_gpu: bool) {
        self.background_tasks.settle_cpu(ticket, needs_gpu);
        self.update_background_task_cursor();
    }

    pub(crate) fn cancel_background_task(&mut self, ticket: BackgroundTaskTicket) {
        self.background_tasks.cancel(ticket);
        self.update_background_task_cursor();
    }

    /// GPU-upload completion for the load pipeline: called after a render in
    /// which all renderer upload queues are empty.
    pub(crate) fn finish_topology_load(&mut self) {
        self.background_tasks.finish_gpu_uploads();
        self.update_background_task_cursor();
    }

    pub(crate) fn topology_uploads_pending(&self) -> bool {
        self.background_tasks.has_gpu_uploads()
    }

    /// Mirror the busy state into the editor, where `draw_ui` turns it into a
    /// cursor request. It goes through egui rather than `Window::set_cursor`
    /// so egui-winit's icon cache stays in step - see
    /// [`EditorState::background_busy`].
    fn update_background_task_cursor(&mut self) {
        self.editor.background_busy = self.background_tasks.is_busy();
    }

    fn fit_view_to_extents(&mut self) {
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.fit_to_extents(
                &self.scene_document,
                crate::app::commands::prismoid_grid::with_prismoid_scene(&self.triangulations, &self.prismoid_scene),
                &self.block_models,
                &self.drill_holes,
                &self.point_clouds,
                &self.raster_textures,
                &self.editor.hidden_handles,
            );
            self.redraw_requested = true;
        }
    }

    /// One definition of scene emptiness for load/apply and camera fitting.
    /// Evaluate immediately before installing a completed async result so
    /// concurrent loaders cannot all act on a stale start-time snapshot.
    pub(crate) fn scene_has_renderables(&self) -> bool {
        self.workspace.projects.iter().any(|project| {
            project
                .project
                .document
                .objects()
                .iter()
                .any(|object| project.project.document.layer(object.layer()).is_some_and(crate::model::Layer::is_visible))
        }) || self.triangulations.iter().any(|item| item.state.loaded)
            || self.block_models.iter().any(|item| item.state.loaded)
            || self.drill_holes.iter().any(|item| item.state.loaded)
            || self.point_clouds.iter().any(|item| item.state.loaded)
            || self.raster_textures.iter().any(|item| item.state.loaded)
            || !self.prismoid_scene.is_empty()
    }

    /// Apply what a precision touchpad gesture moved since the last loop
    /// iteration. Returns whether one is live, so the loop keeps polling.
    #[cfg(target_os = "windows")]
    fn poll_trackpad(&mut self) -> bool {
        let Some(trackpad) = self.trackpad.as_mut() else {
            return false;
        };
        if let Some(motion) = trackpad.poll()
            && let Some(graphics) = self.graphics.as_mut()
        {
            let (dx, dy) = motion.pan;
            let panned = (dx, dy) != (0.0, 0.0) && graphics.trackpad_pan(dx, dy);
            let zoomed = motion.magnification != 0.0 && graphics.trackpad_pinch(motion.magnification);
            self.redraw_requested |= panned || zoomed;
        }
        trackpad.active()
    }

    fn teardown_window(&mut self) {
        #[cfg(target_arch = "wasm32")]
        crate::app::web_storage::set_dirty(false);
        self.graphics = None;
        // A new renderer starts with no surface lines: cut them again for it.
        self.section_surface_lines_key = None;
        self.section_cells_key = None;
        #[cfg(target_os = "windows")]
        {
            self.trackpad = None;
        }
        self.window = None;
        self.pending_resize = None;
        self.last_render_time = None;
        self.surface_retry_pending = false;
        self.redraw_requested = false;
    }

    fn project_view_key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.workspace.active_index.hash(&mut hasher);
        self.startup_dialog_dismissed.hash(&mut hasher);
        self.session.tables_fingerprint().hash(&mut hasher);
        #[cfg(not(target_arch = "wasm32"))]
        self.tracked_project_paths.hash(&mut hasher);
        #[cfg(not(target_arch = "wasm32"))]
        self.missing_project_paths.hash(&mut hasher);
        #[cfg(target_arch = "wasm32")]
        for project in &self.tracked_browser_projects {
            project.id.hash(&mut hasher);
            project.name.hash(&mut hasher);
        }
        for project in &self.workspace.projects {
            project.runtime_id.hash(&mut hasher);
            project.path.hash(&mut hasher);
            #[cfg(target_arch = "wasm32")]
            matches!(project.persistence, crate::model::project::ProjectPersistence::BrowserRecord(_)).hash(&mut hasher);
            project.project.metadata.name.hash(&mut hasher);
            project.project.metadata.modelling.hash_into(&mut hasher);
            project.lossy_save_warnings.hash(&mut hasher);
            project.read_only.hash(&mut hasher);
            project.has_unsaved_changes().hash(&mut hasher);
            // Edits and successful async save completions can each change the
            // per-layer dirty set independently.
            project.project.document.revision().hash(&mut hasher);
            project.savepoint_revision().hash(&mut hasher);
            for layer in project.project.document.layers() {
                layer.hash_row(&mut hasher);
            }
            // Every section at once: the registry is shared project
            // content, not just the Designs tree's.
            project.project.folders.hash_into(&mut hasher);
        }

        self.hash_data_references(&mut hasher);
        self.active_triangulation.hash(&mut hasher);
        for triangulation in &self.triangulations {
            triangulation.id.hash(&mut hasher);
            triangulation.name.hash(&mut hasher);
            (triangulation.state.loaded && !self.editor.hidden_handles.contains(&triangulation.entity_id())).hash(&mut hasher);
            triangulation.raster_texture.hash(&mut hasher);
            triangulation.color.map(f32::to_bits).hash(&mut hasher);
            triangulation.quality.hash(&mut hasher);
            triangulation.state.hash_row(&mut hasher);
        }

        for model in &self.block_models {
            model.id.hash(&mut hasher);
            model.name.hash(&mut hasher);
            model.renderable_block_indices.len().hash(&mut hasher);
            model.model.color_variables().into_iter().filter(|variable| !variable.special).count().hash(&mut hasher);
            model.state.hash_row(&mut hasher);
        }

        for dataset in &self.drill_holes {
            dataset.id.hash(&mut hasher);
            dataset.name.hash(&mut hasher);
            dataset.dataset.holes.len().hash(&mut hasher);
            dataset.dataset.fields.len().hash(&mut hasher);
            dataset.state.hash_row(&mut hasher);
        }

        for cloud in &self.point_clouds {
            cloud.id.hash(&mut hasher);
            cloud.name.hash(&mut hasher);
            cloud.points.len().hash(&mut hasher);
            cloud.is_classified().hash(&mut hasher);
            cloud.state.hash_row(&mut hasher);
        }

        for raster in &self.raster_textures {
            raster.id.hash(&mut hasher);
            raster.name.hash(&mut hasher);
            raster.source_size.hash(&mut hasher);
            raster.driver_name.hash(&mut hasher);
            raster.projection.hash(&mut hasher);
            raster.state.hash_row(&mut hasher);
        }

        for grid in &self.prismoid_grids {
            grid.id.hash(&mut hasher);
            grid.name.hash(&mut hasher);
            Arc::as_ptr(&grid.grid).hash(&mut hasher);
            grid.state.hash_row(&mut hasher);
        }
        hasher.finish()
    }

    fn project_view(&self) -> Arc<UiProjectView> {
        let key = self.project_view_key();
        if let Some((cached_key, view)) = self.ui_project_view_cache.borrow().as_ref()
            && *cached_key == key
        {
            return Arc::clone(view);
        }
        let project_dirty = self.workspace.active_project().is_some_and(|project| self.project_content_is_dirty(project.runtime_id));
        let projects: Vec<UiProjectEntry> = self
            .workspace
            .projects
            .iter()
            .enumerate()
            .map(|(index, project)| {
                let dirty_layers = project.dirty_layer_ids();
                UiProjectEntry {
                    runtime_id: project.runtime_id,
                    name: project.project.metadata.name.clone(),
                    dirty: project_dirty,
                    designs_dirty: project.designs_dirty(&self.project_asset_baseline.folders),
                    lossy_save_warnings: project.lossy_save_warnings.clone(),
                    read_only: project.read_only.clone(),
                    is_active: self.workspace.active_index == Some(index),
                    #[cfg(target_arch = "wasm32")]
                    stored_in_browser: matches!(project.persistence, crate::model::project::ProjectPersistence::BrowserRecord(_)),
                    path: project.path.clone(),
                    layers: project
                        .project
                        .document
                        .layers()
                        .iter()
                        .map(|layer| UiLayerEntry {
                            id: layer.id,
                            name: layer.name.clone(),
                            is_loaded: layer.loaded,
                            is_hidden: layer.hidden,
                            dirty: dirty_layers.contains(&layer.id),
                            folder: layer.folder,
                            section: layer.section,
                            reference: layer.reference,
                        })
                        .collect(),
                }
            })
            .collect();
        #[cfg(not(target_arch = "wasm32"))]
        let mut tracked_projects = {
            let active = self.workspace.active_project();
            self.tracked_project_paths
                .iter()
                .map(|path| {
                    let is_active = active.and_then(|project| project.path.as_ref()).is_some_and(|active_path| active_path == path);
                    let name = if is_active {
                        active.map(|project| project.project.metadata.name.clone()).unwrap_or_else(|| file_name(path))
                    } else {
                        path.file_stem()
                            .and_then(|stem| stem.to_str())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| crate::i18n::tr!("common-project"))
                    };
                    UiTrackedProjectEntry {
                        name,
                        is_active,
                        dirty: is_active && project_dirty,
                        missing: self.missing_project_paths.contains(path),
                        path: path.clone(),
                    }
                })
                .collect::<Vec<_>>()
        };
        #[cfg(target_arch = "wasm32")]
        let mut tracked_projects = {
            let active = self.workspace.active_project();
            let mut entries = self
                .tracked_browser_projects
                .iter()
                .map(|stored| UiTrackedProjectEntry {
                    name: stored.name.clone(),
                    is_active: active.is_some_and(|project| project.id == stored.id),
                    dirty: active.is_some_and(|project| project.id == stored.id) && project_dirty,
                    id: stored.id,
                })
                .collect::<Vec<_>>();
            if let Some(active) = active
                && !entries.iter().any(|entry| entry.id == active.id)
            {
                entries.push(UiTrackedProjectEntry {
                    name: active.project.metadata.name.clone(),
                    is_active: true,
                    dirty: project_dirty,
                    id: active.id,
                });
            }
            entries
        };
        let mut triangulations = self
            .triangulations
            .iter()
            .map(|tri| UiTriangulationEntry {
                id: tri.id,
                name: tri.name.clone(),
                source_name: tri.state.source_name.clone(),
                is_loaded: tri.state.loaded,
                is_hidden: tri.state.hidden,
                dirty: tri.state.is_dirty(),
                color: tri.color,
                folder: tri.state.folder,
                section: tri.state.section,
                quality: tri.quality.clone(),
                reference: tri.state.reference,
            })
            .collect::<Vec<_>>();
        let mut block_models = self
            .block_models
            .iter()
            .map(|model| UiBlockModelEntry {
                id: model.id,
                name: model.name.clone(),
                source_name: model.state.source_name.clone(),
                is_loaded: model.state.loaded,
                is_hidden: model.state.hidden,
                dirty: model.state.is_dirty(),
                block_count: model
                    .state
                    .summary
                    .as_ref()
                    .map_or_else(|| model.renderable_block_indices.len(), |summary| summary.primary_count),
                variable_count: model.model.color_variables().into_iter().filter(|variable| !variable.special).count(),
                lower: model.world_bounds.map_or(model.model.metadata.lower, |(lower, _)| lower),
                upper: model.world_bounds.map_or(model.model.metadata.upper, |(_, upper)| upper),
                folder: model.state.folder,
                section: model.state.section,
                reference: model.state.reference,
            })
            .collect::<Vec<_>>();
        let mut drill_holes = self
            .drill_holes
            .iter()
            .map(|dataset| UiDrillHoleEntry {
                id: dataset.id,
                name: dataset.name.clone(),
                source_name: dataset.state.source_name.clone(),
                is_loaded: dataset.state.loaded,
                is_hidden: dataset.state.hidden,
                dirty: dataset.state.is_dirty(),
                hole_count: dataset.state.summary.as_ref().map_or_else(|| dataset.dataset.holes.len(), |summary| summary.primary_count),
                field_count: dataset
                    .state
                    .summary
                    .as_ref()
                    .map_or_else(|| dataset.dataset.fields.len(), |summary| summary.secondary_count),
                folder: dataset.state.folder,
                section: dataset.state.section,
                reference: dataset.state.reference,
            })
            .collect::<Vec<_>>();
        let mut point_clouds = self
            .point_clouds
            .iter()
            .map(|cloud| UiPointCloudEntry {
                id: cloud.id,
                name: cloud.name.clone(),
                source_name: cloud.state.source_name.clone(),
                is_loaded: cloud.state.loaded,
                is_hidden: cloud.state.hidden,
                dirty: cloud.state.is_dirty(),
                point_count: cloud.state.summary.as_ref().map_or_else(|| cloud.points.len(), |summary| summary.primary_count),
                folder: cloud.state.folder,
                section: cloud.state.section,
                reference: cloud.state.reference,
                is_classified: cloud.is_classified(),
            })
            .collect::<Vec<_>>();
        let draped_raster_ids: BTreeSet<_> = self.triangulations.iter().filter_map(|triangulation| triangulation.raster_texture).collect();
        let mut raster_textures = self
            .raster_textures
            .iter()
            .map(|raster| crate::ui::state::UiRasterTextureEntry {
                id: raster.id,
                name: raster.name.clone(),
                source_name: raster.state.source_name.clone(),
                is_loaded: raster.state.loaded,
                is_hidden: raster.state.hidden,
                dirty: raster.state.is_dirty(),
                is_draped: draped_raster_ids.contains(&raster.id),
                source_size: raster.source_size,
                driver_name: raster.driver_name.clone(),
                projection: raster.projection.clone(),
                folder: raster.state.folder,
                section: raster.state.section,
                reference: raster.state.reference,
            })
            .collect::<Vec<_>>();
        let sources = self.prismoid_sources();
        let mut prismoid_grids = self.prismoid_grids.iter().map(|grid| prismoid_grid_entry(grid, &sources)).collect::<Vec<_>>();

        // Explorer display order is natural (alphanumeric) by item name.
        // Sorting the view only leaves retained project order untouched.
        let mut projects = projects;
        for project in &mut projects {
            project.layers.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));
        }
        projects.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name).then_with(|| a.path.cmp(&b.path)));
        // Most recently opened first, so the splash's Recent block reads the
        // way such a list is expected to. Browser storage records no such
        // order, so there the list stays alphabetical.
        #[cfg(not(target_arch = "wasm32"))]
        tracked_projects.reverse();
        #[cfg(target_arch = "wasm32")]
        tracked_projects.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));
        triangulations.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));
        block_models.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));
        drill_holes.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));
        point_clouds.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));
        raster_textures.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));
        prismoid_grids.sort_by(|a, b| crate::natural_sort::natural_cmp(&a.name, &b.name));

        #[cfg(not(target_arch = "wasm32"))]
        let active_path = self.workspace.active_project().and_then(|p| p.path.clone());
        let modelling = self.workspace.active_project().map(|p| p.project.metadata.modelling).unwrap_or_default();
        let same_membership = |current: &[u64], saved: &[(u64, u64)]| current.len() == saved.len() && current.iter().all(|id| saved.iter().any(|(saved_id, _)| saved_id == id));
        // A section's item membership can stay byte-identical while its
        // folder list changes - a folder created and left empty, say - so
        // the heading needs this on top of `same_membership`: an empty
        // folder touches no item's epoch, and would otherwise never read as
        // unsaved work.
        let section_folders_dirty = |section: SectionKind| {
            self.workspace
                .active_project()
                .is_some_and(|project| project.project.folders.names(section) != self.project_asset_baseline.folders.names(section))
        };
        // Triangulations sit under two sections and the baseline records no
        // section, so an added or moved id marks the section it is in now,
        // and a deleted one marks every section its kind can sit in.
        let section_membership_dirty = |section: SectionKind, current: &[(u64, SectionKind)], saved: &[(u64, u64)]| {
            let added = current
                .iter()
                .any(|(id, item_section)| *item_section == section && !saved.iter().any(|(saved_id, _)| saved_id == id));
            let deleted = saved.iter().any(|(saved_id, _)| !current.iter().any(|(id, _)| id == saved_id));
            added || deleted
        };
        let triangulation_membership: Vec<(u64, SectionKind)> = self
            .triangulations
            .iter()
            .filter(|item| item.state.is_working())
            .map(|item| (item.id.0, item.state.section))
            .collect();
        let triangulations_membership_dirty = section_membership_dirty(SectionKind::Triangulations, &triangulation_membership, &self.project_asset_baseline.triangulations)
            || section_folders_dirty(SectionKind::Triangulations);
        let block_models_membership_dirty = !same_membership(
            &self.block_models.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
            &self.project_asset_baseline.block_models,
        ) || section_folders_dirty(SectionKind::BlockModels);
        let drill_holes_membership_dirty = !same_membership(
            &self.drill_holes.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
            &self.project_asset_baseline.drill_holes,
        ) || section_folders_dirty(SectionKind::DrillHoles);
        let point_clouds_membership_dirty = !same_membership(
            &self.point_clouds.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
            &self.project_asset_baseline.point_clouds,
        ) || section_folders_dirty(SectionKind::PointClouds);
        let rasters_membership_dirty = !same_membership(
            &self.raster_textures.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
            &self.project_asset_baseline.rasters,
        ) || section_folders_dirty(SectionKind::Rasters);
        let prismoid_grids_membership_dirty = !same_membership(
            &self.prismoid_grids.iter().filter(|item| item.state.is_working()).map(|item| item.id.0).collect::<Vec<_>>(),
            &self.project_asset_baseline.prismoid_grids,
        ) || section_folders_dirty(SectionKind::PrismoidGrids);
        let active_triangulation_for_menu = self
            .active_triangulation
            .and_then(|id| self.triangulations.iter().find(|tri| tri.id == id).map(|tri| (tri.id, tri.color)));
        let view = Arc::new(UiProjectView {
            tracked_projects,
            projects,
            triangulations,
            block_models,
            drill_holes,
            point_clouds,
            raster_textures,
            prismoid_grids,
            triangulations_membership_dirty,
            block_models_membership_dirty,
            drill_holes_membership_dirty,
            point_clouds_membership_dirty,
            rasters_membership_dirty,
            prismoid_grids_membership_dirty,
            has_active_project: self.workspace.has_active_project(),
            needs_startup_dialog: !self.startup_dialog_dismissed,
            #[cfg(not(target_arch = "wasm32"))]
            active_path,
            modelling,
            active_triangulation_for_menu,
            thickness_table_layers: self.session.thickness_tables.keys().copied().collect(),
            seam_table_surfaces: self.session.seam_tables.keys().copied().collect(),
            misfit_table_layers: self.session.misfit_tables.keys().copied().collect(),
            schedule: self.workspace.active_document().map(|document| document.schedule().clone()).unwrap_or_default(),
            haulage: self.workspace.active_document().map(|document| document.haulage().clone()).unwrap_or_default(),
            haul_points: self.workspace.active_document().map(|document| self.haul_destination_points(document)).unwrap_or_default(),
            haul_destinations: self
                .workspace
                .active_document()
                .map(|d| crate::model::schedule::destinations::available(d.solids(), d.schedule().routing()))
                .unwrap_or_default(),
            active_session: self.workspace.active_project().map_or(0, |project| project.runtime_id),
            folders: self.workspace.active_project().map(|project| project.project.folders.clone()).unwrap_or_default(),
            data_references: self.ui_data_references(),
        });
        *self.ui_project_view_cache.borrow_mut() = Some((key, Arc::clone(&view)));
        view
    }

    /// Restore the tracked native project catalog. The previously active
    /// project is deliberately *not* reopened: startup always begins on a
    /// fresh, never-saved project.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn load_session_projects(&mut self, session: &io::Session) {
        self.tracked_project_paths.clear();
        for path in &session.project_paths {
            self.track_project_path(path.clone());
        }
        if let Some(path) = session.current_project_path.clone() {
            self.track_project_path(path);
        }
        self.missing_projects_checked_at = None;
        self.refresh_missing_projects();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn persist_session(&self) {
        let session = io::Session {
            project_paths: self.tracked_project_paths.clone(),
            current_project_path: self.workspace.active_project().and_then(|project| project.path.clone()),
        };
        if let Err(e) = io::save_session(&session) {
            log::warn!("{}", crate::i18n::tr!("app-failed-save-session-error", error = e.to_string()));
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn persist_session(&self) {
        let id = self.workspace.active_project().and_then(|project| match project.persistence {
            crate::model::project::ProjectPersistence::BrowserRecord(id) => Some(id),
            _ => None,
        });
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(error) = crate::app::web_storage::save_session(id).await {
                userspace_warn!("{}", crate::i18n::tr!("app-failed-save-browser-session-error", error = error.to_string()));
            }
        });
    }
}

/// One prismoid grid's explorer row, its record checked against `sources`.
fn prismoid_grid_entry(grid: &crate::model::prismoid_grid::OpenPrismoidGrid, sources: &crate::model::prismoid_grid::ProjectSources<'_>) -> crate::ui::state::UiPrismoidGridEntry {
    use crate::app::commands::prismoid_grid::{built_rows, record_lines};

    let staleness = grid
        .built_from
        .as_ref()
        .map(|record| crate::model::prismoid_grid::staleness(record, &grid.grid.lattice, sources))
        .unwrap_or_default();
    let record_rows = grid.built_from.as_ref().map(|record| built_rows(record, &staleness, sources)).unwrap_or_default();
    crate::ui::state::UiPrismoidGridEntry {
        id: grid.id,
        name: grid.name.clone(),
        source_name: grid.state.source_name.clone(),
        is_loaded: grid.state.loaded,
        is_hidden: grid.state.hidden,
        dirty: grid.state.is_dirty(),
        summary: grid.summary.clone(),
        values: grid.grid.cell_values.iter().map(|values| (values.name.clone(), values.role)).collect(),
        regular: grid.grid.lattice.is_regular(),
        color: grid.color,
        color_by: grid.color_by.clone(),
        stratum: grid.stratum.clone(),
        folder: grid.state.folder,
        section: grid.state.section,
        reference: grid.state.reference,
        record_lines: record_lines(grid.built_from.as_ref(), &staleness, sources),
        record_rows,
        staleness,
        shaded: grid.shaded,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn browser_source_filename(name: &str) -> PathBuf {
    Path::new(name)
        .file_name()
        .filter(|name| !name.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("browser-file"))
}

impl<'a> ApplicationHandler<AppEvent> for App<'a> {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let window_attributes = window_frame::frameless(
            Window::default_attributes()
                .with_title(crate::APP_NAME.to_string())
                .with_window_icon(window_icon())
                .with_min_inner_size(winit::dpi::PhysicalSize::new(900, 500)),
            event_loop,
        );

        #[cfg(not(target_arch = "wasm32"))]
        let window_attributes = window_attributes.with_inner_size(winit::dpi::PhysicalSize::new(900, 500)).with_maximized(true);

        #[cfg(target_arch = "wasm32")]
        let window_attributes = window_attributes.with_append(true);

        #[cfg(target_os = "linux")]
        let window_attributes = window_attributes.with_name(crate::APP_ID, crate::APP_ID);

        let window = match event_loop.create_window(window_attributes) {
            Ok(window) => Arc::new(window),
            Err(e) => {
                log::error!("{}", crate::i18n::tr!("app-failed-create-window-error", error = e.to_string()));
                #[cfg(target_arch = "wasm32")]
                crate::show_web_startup_error(&crate::i18n::tr!("err-file-browser-window-failed", error = e.to_string()));
                self.close_requested = true;
                return;
            }
        };
        self.window = Some(window.clone());

        #[cfg(target_os = "macos")]
        crate::mac::install_menu_bar();

        // Without it a touchpad still scrolls, as a wheel: two fingers zoom.
        #[cfg(target_os = "windows")]
        {
            self.trackpad = crate::windows_trackpad::Trackpad::new(&window)
                .inspect_err(|error| log::warn!("Precision touchpad gestures are unavailable: {error}"))
                .ok();
            self.maximize_button = crate::windows_caption::MaximizeButton::new(&window)
                .inspect_err(|error| log::warn!("Snap Layouts are unavailable on the maximise button: {error}"))
                .ok();
        }

        #[cfg(not(target_arch = "wasm32"))]
        match pollster::block_on(Graphics::new(window.clone())) {
            Ok(graphics) => {
                self.graphics = Some(graphics);
                self.apply_present_mode_preference();
                self.redraw_requested = true;
                self.fit_view_to_extents();
            }
            Err(e) => {
                log::error!("{}", crate::i18n::tr!("app-failed-initialize-graphics-error", error = format!("{e:?}")));
                self.close_requested = true;
            }
        }

        #[cfg(target_arch = "wasm32")]
        self.web_graphics_initialization(window);
    }

    fn window_event(&mut self, event_loop: &winit::event_loop::ActiveEventLoop, _window_id: winit::window::WindowId, event: WindowEvent) {
        self.handle_window_event(event_loop, _window_id, event);
    }

    fn device_event(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop, _device_id: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event
            && let Some(graphics) = self.graphics.as_mut()
            && graphics.process_mouse_motion(delta.0, delta.1)
        {
            self.redraw_requested = true;
        }
    }

    fn about_to_wait(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        #[cfg(target_arch = "wasm32")]
        crate::app::web_storage::set_dirty(self.has_unsaved_changes_for_exit());
        #[cfg(target_os = "macos")]
        {
            for action in crate::mac::drain_actions() {
                self.handle_mac_menu_action(action);
            }
            for path in crate::mac::drain_opened_files() {
                self.open_project_from_system(path);
            }
            self.watch_fullscreen();
        }

        // Background writers must be observed before honoring an exit request;
        // otherwise a completed-but-unpolled export can be terminated here.
        self.poll_saves();
        if self.fatal_shutdown {
            // The renderer is unusable, recovery copies have already been
            // written; exit as soon as atomic background writers settle so an
            // active export is not terminated mid-write.
            if self.pending_saves.is_empty() {
                self.teardown_window();
                event_loop.exit();
            } else {
                event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16)));
            }
            return;
        }
        if self.close_requested {
            self.teardown_window();
            event_loop.exit();
            return;
        }

        self.poll_file_dialogs();
        self.sync_geophysics();
        #[cfg(target_os = "windows")]
        let trackpad_active = self.poll_trackpad();
        #[cfg(not(target_os = "windows"))]
        let trackpad_active = false;
        let now = Instant::now();
        if self.next_ui_repaint_deadline.is_some_and(|deadline| deadline <= now) {
            self.next_ui_repaint_deadline = None;
            self.redraw_requested = true;
        }
        // A drag that has stopped produces no further events, so the frame
        // that applies its exact size has to be asked for here.
        let resize_settle_deadline = self.pending_resize.and(self.last_resize_event).map(|last| last + RESIZE_SETTLE_DELAY);
        if resize_settle_deadline.is_some_and(|deadline| deadline <= now) {
            self.redraw_requested = true;
        }
        // A schedule recalculation waits for edits to settle and then needs a
        // frame to start in: asked for here, before the frame request below,
        // or the loop goes back to sleep with the frame still owed.
        if self.schedule_auto_deadline.is_some_and(|deadline| deadline <= now) {
            self.schedule_auto_deadline = None;
            self.redraw_requested = true;
        }
        if self.planning_auto_deadline.is_some_and(|deadline| deadline <= now) {
            self.planning_auto_deadline = None;
            self.redraw_requested = true;
        }
        if self.haulage_auto_deadline.is_some_and(|deadline| deadline <= now) {
            self.haulage_auto_deadline = None;
            self.redraw_requested = true;
        }
        if self.scanned_model_kept_until.is_some_and(|until| until <= now) {
            self.scanned_model_kept_until = None;
            self.evict_unloaded_items();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let panel_deadline = self.poll_panel_repaints(now);
        // A wait for the background work the MCP server is holding is
        // answered once the work is done, so the loop keeps coming back
        // until then.
        #[cfg(not(target_arch = "wasm32"))]
        let capture_deadline = self.poll_mcp_waits().then(|| now + Duration::from_millis(100));
        #[cfg(target_arch = "wasm32")]
        let capture_deadline: Option<Instant> = None;
        #[cfg(target_arch = "wasm32")]
        let panel_deadline: Option<Instant> = None;
        let continuous_redraw = self.graphics.as_ref().is_some_and(Graphics::needs_continuous_redraw);
        if self.redraw_requested || continuous_redraw {
            self.frame_demanded_at.get_or_insert(now);
        }

        if (self.redraw_requested || continuous_redraw)
            && let Some(window) = self.window.as_ref()
        {
            let frame_interval = self.frame_interval();
            if let Some(last_render) = self.last_render_time {
                let deadline = last_render + frame_interval;
                if now < deadline {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
                    return;
                }
            }
            self.redraw_requested = false;
            window.request_redraw();
        }

        let task_poll_deadline =
            (!self.pending_file_dialogs.is_empty() || !self.pending_saves.is_empty() || !self.pending_jobs.is_empty()).then(|| now + Duration::from_millis(16));
        let wake_deadline = match (task_poll_deadline, self.next_ui_repaint_deadline) {
            (Some(task), Some(ui)) => Some(task.min(ui)),
            (Some(deadline), None) | (None, Some(deadline)) => Some(deadline),
            (None, None) => None,
        };
        // A live touchpad gesture sends the window nothing, so the loop wakes itself to advance it.
        let trackpad_deadline = trackpad_active.then(|| now + Duration::from_millis(4));
        let wake_deadline = wake_deadline
            .into_iter()
            .chain(resize_settle_deadline)
            .chain(self.schedule_auto_deadline)
            .chain(self.planning_auto_deadline)
            .chain(self.haulage_auto_deadline)
            .chain(self.scanned_model_kept_until)
            .chain(trackpad_deadline)
            .chain(panel_deadline)
            .chain(capture_deadline)
            .min();
        if let Some(deadline) = wake_deadline {
            event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }

    fn exiting(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) {
        // SCIP polls this flag from its own thread; cancelling here lets a
        // solve in flight stop at its next callback instead of holding exit.
        self.cancel_schedule_run_calculation_quietly();
        self.teardown_window();
    }

    fn user_event(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop, event: AppEvent) {
        // On the desktop the only event is the MCP server's: a request is
        // waiting for the main thread.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let () = event;
            self.serve_mcp();
        }
        #[cfg(target_arch = "wasm32")]
        match event {
            AppEvent::GraphicsInitializationFinished => {
                let result = self.web_graphics_result.borrow_mut().take();

                match result {
                    Some(Ok(graphics)) => {
                        self.graphics = Some(graphics);
                        self.apply_present_mode_preference();
                        self.web_graphics_state = GraphicsState::Ready;
                        self.redraw_requested = true;
                        crate::show_web_startup_ready();

                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                    Some(Err(error)) => {
                        userspace_error!("failed to initialize WebGPU: {error:#}");
                        crate::show_web_startup_error(&crate::i18n::tr!("web-startup-no-graphics"));
                        self.web_graphics_state = GraphicsState::Failed;
                        self.close_requested = true;
                    }
                    None => {
                        let err = "graphics completion event had no result".to_string();
                        userspace_error!("{err}");
                        crate::show_web_startup_error(&err);
                        self.web_graphics_state = GraphicsState::Failed;
                        self.close_requested = true;
                    }
                }
            }
            AppEvent::BrowserProjectsRestored(result) => match result {
                Ok(restored) => {
                    // Only the catalog is restored; startup always begins with
                    // no active project, so the session's current project is
                    // left for the startup dialog to offer.
                    self.tracked_browser_projects = restored.projects;
                }
                Err(error) => userspace_warn!("{}", crate::i18n::tr!("app-could-not-restore-browser-project", error = error.to_string())),
            },
            AppEvent::BrowserProjectLoaded { project_id, ticket, result } => {
                self.finish_background_task(ticket, false);
                match result {
                    Ok(Some(record)) => {
                        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| {
                            if cancel.is_cancelled() {
                                anyhow::bail!(crate::app::jobs::Cancelled);
                            }
                            progress.set_fraction(0.1);
                            let source_name = format!("{}.omf", record.name.trim_end_matches(".omf"));
                            let bundle = crate::model::formats::omf::from_bytes(&source_name, record.omf_bytes, &progress.phase(0.1, 1.0))?;
                            Ok((record.id, record.name, source_name, bundle))
                        };
                        let apply = move |app: &mut App, result| {
                            app.browser_project_loads_pending.remove(&project_id);
                            match result {
                                Ok((record_id, record_name, source_name, bundle)) => {
                                    app.apply_opened_omf_bundle(None, source_name, bundle, ViewOnOpen::Fit);
                                    if let Some(project) = app.workspace.active_project_mut() {
                                        project.id = record_id;
                                        project.persistence = crate::model::project::ProjectPersistence::BrowserRecord(record_id);
                                    }
                                    app.persist_session();
                                    userspace_log!("{}", crate::i18n::tr!("app-activated-browser-project-name", name = ToString::to_string(&record_name)));
                                }
                                Err(error) => userspace_warn!("{}", crate::i18n::tr!("app-could-not-activate-browser-project", error = format!("{error:#}"))),
                            }
                        };
                        self.spawn_job_reporting_progress(crate::i18n::tr!("cmd-file-switching-project"), vec![crate::app::jobs::JobKey::Anonymous], compute, apply);
                    }
                    Ok(None) => {
                        self.browser_project_loads_pending.remove(&project_id);
                        userspace_warn!("{}", crate::i18n::tr!("app-browser-project-no-longer-exists"));
                    }
                    Err(error) => {
                        self.browser_project_loads_pending.remove(&project_id);
                        userspace_warn!("{}", crate::i18n::tr!("app-could-not-load-browser-project", error = error.to_string()));
                    }
                }
            }
            AppEvent::BrowserProjectSaved {
                runtime_id,
                project_id,
                snapshot_hash,
                snapshot_layer_hashes,
                asset_token,
                workspace,
                result,
            } => {
                if workspace != self.workspace_generation {
                    // Its project is gone and the id may be someone else's now,
                    // so nothing here is ours to clear.
                    if let Err(error) = result {
                        userspace_warn!("{}", crate::i18n::tr!("app-browser-save-failed-error", error = error.to_string()));
                    }
                    return;
                }
                self.browser_saves_pending.remove(&runtime_id);
                match result {
                    Ok(()) => {
                        if let Some(index) = self.workspace.project_index_for_runtime_id(runtime_id) {
                            self.mark_project_asset_snapshot_saved(&asset_token);
                            let name = {
                                let project = &mut self.workspace.projects[index];
                                project.id = project_id;
                                project.persistence = crate::model::project::ProjectPersistence::BrowserRecord(project_id);
                                project.path = None;
                                project.lossy_save_warnings.clear();
                                project.lossy_save_confirmed = false;
                                project.mark_snapshot_saved(snapshot_hash, snapshot_layer_hashes);
                                project.project.metadata.name.clone()
                            };
                            self.track_browser_project(project_id, name.clone());
                            userspace_log!("{}", crate::i18n::tr!("app-saved-name-browser-storage", name = name.to_string()));
                            self.persist_session();
                        }
                        if self.project_replacement_after_save
                            && self.workspace.active_project().is_some_and(|project| project.runtime_id == runtime_id)
                            && let Err(error) = self.continue_project_replacement()
                        {
                            userspace_warn!("{}", crate::i18n::tr!("common-could-not-replace-current-project", error = format!("{error:#}")));
                        }
                        if self.editor.pending_close_project == Some(runtime_id) {
                            self.close_project(runtime_id);
                        }
                    }
                    Err(error) => {
                        if self.project_replacement_after_save && self.workspace.active_project().is_some_and(|project| project.runtime_id == runtime_id) {
                            self.project_replacement_after_save = false;
                            self.editor.replace_project_confirm_open = true;
                        }
                        if let Some(index) = self.workspace.project_index_for_runtime_id(runtime_id)
                            && !self.workspace.projects[index].lossy_save_warnings.is_empty()
                        {
                            self.workspace.projects[index].lossy_save_confirmed = false;
                            self.editor.lossy_save_confirm_open = true;
                        }
                        userspace_warn!("{}", crate::i18n::tr!("app-browser-save-failed-error", error = error.to_string()));
                    }
                }

                if self.browser_delete_after_save.remove(&runtime_id)
                    && let Err(error) = self.delete_browser_project(runtime_id)
                {
                    userspace_warn!("{}", crate::i18n::tr!("app-could-not-delete-browser-project", error = format!("{error:#}")));
                }
                self.try_finish_deferred_exit();
            }
            AppEvent::BrowserProjectDeleted { project_id, runtime_id, result } => {
                self.browser_deletes_pending.remove(&project_id);
                match result {
                    Ok(()) => {
                        self.tracked_browser_projects.retain(|project| project.id != project_id);
                        if let Some(runtime_id) = runtime_id
                            && self.workspace.project_index_for_runtime_id(runtime_id).is_some()
                        {
                            self.close_project(runtime_id);
                        }
                        self.persist_session();
                        userspace_log!("{}", crate::i18n::tr!("app-deleted-browser-project"));
                    }
                    Err(error) => {
                        userspace_warn!("{}", crate::i18n::tr!("app-browser-project-delete-failed", error = error.to_string()));
                    }
                }
            }
            AppEvent::CjkFontsLoaded => {
                if let Some(graphics) = self.graphics.as_mut() {
                    graphics.reload_cjk_fonts();
                    self.redraw_requested = true;
                }
            }
            AppEvent::BrowserClipboardPasted(text) => {
                if let Some(graphics) = self.graphics.as_mut() {
                    graphics.queue_browser_paste(text);
                    self.redraw_requested = true;
                }
            }
            AppEvent::GeophysicsFileIdentified { dataset, files, report } => match report {
                Some(report) => report.scope(|| self.handle_geophysics_file_identified(dataset, files)),
                None => self.handle_geophysics_file_identified(dataset, files),
            },
            AppEvent::GeophysicsBundleIdentified { dataset, generation, result } => {
                self.handle_geophysics_bundle_identified(dataset, generation, result);
            }
            AppEvent::GeophysicsHoleRunsRead {
                dataset,
                generation,
                dhid,
                runs,
                reservation,
            } => {
                self.handle_geophysics_hole_runs_read(dataset, generation, dhid, runs, reservation);
            }
            AppEvent::DrillHoleTablesRead {
                key,
                source,
                geophysics,
                ticket,
                workspace,
                result,
            } => {
                let active_runtime_id = self.workspace.active_project().map(|project| project.runtime_id);
                if workspace != self.workspace_generation || jobs::drill_hole_load_is_stale(&key, active_runtime_id) {
                    let label = self
                        .background_tasks
                        .reported
                        .iter()
                        .find(|task| task.ticket == ticket)
                        .map(|task| task.label.clone())
                        .unwrap_or_else(|| crate::i18n::tr!("jobs-drillhole-import"));
                    self.cancel_background_task(ticket);
                    userspace_log!("{}", crate::i18n::tr!("jobs-cancelled-label-its-project-no", label = label.to_string()));
                    return;
                }
                self.finish_background_task(ticket, false);
                self.continue_web_drill_hole_import(key, source, geophysics, result);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{}.omf", crate::i18n::tr!("common-untitled")))
}

#[cfg(target_arch = "wasm32")]
enum GraphicsState {
    NotStarted,
    Initializing,
    Ready,
    Failed,
}

#[cfg(target_arch = "wasm32")]
pub(crate) enum AppEvent {
    GraphicsInitializationFinished,
    BrowserProjectsRestored(std::result::Result<crate::app::web_storage::BrowserSessionProjects, String>),
    BrowserProjectLoaded {
        project_id: crate::model::project::ProjectId,
        ticket: BackgroundTaskTicket,
        result: std::result::Result<Option<crate::app::web_storage::BrowserProjectRecord>, String>,
    },
    BrowserProjectSaved {
        runtime_id: u32,
        project_id: crate::model::project::ProjectId,
        snapshot_hash: u64,
        snapshot_layer_hashes: std::collections::HashMap<u64, u64>,
        asset_token: crate::model::project::SaveToken,
        /// Which workspace the snapshot came from; runtime ids are recycled.
        workspace: u64,
        result: std::result::Result<(), String>,
    },
    BrowserProjectDeleted {
        project_id: crate::model::project::ProjectId,
        runtime_id: Option<u32>,
        result: std::result::Result<(), String>,
    },
    BrowserClipboardPasted(String),
    /// The CJK faces finished downloading (`crate::fonts`).
    CjkFontsLoaded,
    /// Picked geophysics files' identities, computed on the page thread.
    GeophysicsFileIdentified {
        dataset: crate::model::drill_hole::DrillHoleId,
        files: Vec<(web_sys::File, std::result::Result<crate::model::geophysics::FileIdentity, String>)>,
        /// The pick's console report, which the handler's lines join.
        report: Option<crate::logging::ConsoleReportHandle>,
    },
    /// A freshly loaded CSV bundle's geophysics files' identities.
    GeophysicsBundleIdentified {
        dataset: crate::model::drill_hole::DrillHoleId,
        generation: u64,
        result: std::result::Result<
            Vec<(
                crate::model::formats::csv_drill_hole::CsvDrillFileMapping,
                web_sys::File,
                crate::model::geophysics::FileIdentity,
            )>,
            String,
        >,
    },
    /// One hole's geophysics run bytes, read from the linked files on the
    /// page thread and ready to parse on the job queue.
    GeophysicsHoleRunsRead {
        dataset: crate::model::drill_hole::DrillHoleId,
        generation: u64,
        dhid: String,
        runs: std::result::Result<Vec<Vec<u8>>, String>,
        /// Browser memory claimed for the bytes and their parse.
        reservation: crate::app::memory::MemoryReservation,
    },
    /// A browser drillhole CSV bundle's table files, read whole on the page
    /// thread with their mappings; ready to parse on the job queue.
    DrillHoleTablesRead {
        key: crate::app::jobs::JobKey,
        source: crate::model::drill_hole::DrillHoleSource,
        geophysics: Vec<(crate::model::formats::csv_drill_hole::CsvDrillFileMapping, web_sys::File)>,
        ticket: BackgroundTaskTicket,
        /// Which workspace the read started in; runtime ids are recycled.
        workspace: u64,
        result: std::result::Result<Vec<(crate::model::formats::csv_drill_hole::CsvDrillFileMapping, crate::model::input::InputFile)>, String>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
type AppEvent = ();

/// The ids the active project holds; see [`App::record_additions`].
pub(crate) struct ProjectMembers {
    layers: HashSet<LayerId>,
    folders: HashSet<(SectionKind, crate::model::folders::FolderId)>,
    items: HashSet<ItemRef>,
}
