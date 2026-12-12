//! Reusable background-compute job plumbing.
//!
//! Generalizes the off-thread load/save pattern into a single queue so heavy,
//! discrete operations (include, cut, create) can run off the UI thread
//! without hand-rolling a
//! `pending_*` vec + poll fn per operation.
//!
//! The compute closure and its owned inputs live on a worker thread; the
//! apply closure stays App-side and runs on the UI thread when the result
//! arrives. Type information is captured inside each job's `poll` closure, so
//! one queue can hold jobs with heterogeneous result types.
//!
//! Compute runs on a small fixed worker pool (rather than one thread per
//! job), so rapidly re-triggering a heavy operation queues work instead of
//! stacking OS threads. Blocking file writes run on a separate small I/O pool
//! so a slow disk cannot starve compute jobs (or vice versa). Each job
//! carries a [`CancelFlag`] and a set of [`JobKey`] dependencies;
//! `cancel_jobs` sets the flag so a cancelled compute is skipped if it hasn't
//! started and can bail out early if it checks the flag mid-computation.
//!
//! A panicking task is converted into an error result and the worker loop
//! survives: repeated panics can never silently shrink the pool, and the
//! failed job is reported like any other error. Note this only holds for
//! builds with `panic = "unwind"` (all native builds); the wasm target
//! forces `panic = "abort"` for the web target, where any panic ends
//! execution before `catch_unwind` can intervene.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock};

use super::App;

/// How many finished jobs' outcomes are kept.
#[cfg(not(target_arch = "wasm32"))]
const JOB_OUTCOMES_KEPT: usize = 32;

/// Something a job's apply step added to the project.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MadeItem {
    Item(crate::model::ItemRef),
    Layer(crate::model::LayerId),
}

/// How a reported job went, for the MCP server to tell the AI without it
/// piecing it together from the tasks, the activity log and the project.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(crate) struct JobOutcome {
    pub(crate) ticket: crate::app::BackgroundTaskTicket,
    /// Its task label, without the trailing ellipsis.
    pub(crate) label: String,
    /// Why it failed, if it did: its own error, or why its result was
    /// thrown away. `None` when it did its work, or was cancelled.
    pub(crate) error: Option<String>,
    /// What it added, in the order the project lists them.
    pub(crate) made: Vec<MadeItem>,
    /// What it logged as it landed, when it did its work: what it made and
    /// anything to know about it.
    pub(crate) log: Vec<String>,
}
use crate::{
    i18n::tr,
    model::{progress::Progress, triangulation::TriangulationId},
};

/// Whether a job announces itself to the user while it runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Announce {
    /// Report in the bottom-right readout, turn the pointer to the busy
    /// cursor, and keep the frame redrawing so a percentage advances.
    StatusBar,
    /// As `StatusBar`, and the readout's list offers to stop the job.
    Cancellable,
    /// Say nothing anywhere.
    Quietly,
}

/// Identifies the sources a job derives from, so stale in-flight jobs can be
/// cancelled when their source changes or is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobKey {
    HistoryResidency {
        runtime_id: u32,
        revision: u64,
        restoring: bool,
    },
    LayerResidency {
        layer: crate::model::LayerId,
        runtime_id: u32,
        content_hash: u64,
        restoring: bool,
    },
    Residency {
        item: crate::model::ItemRef,
        runtime_id: u32,
        revision: u64,
        restoring: bool,
    },
    Triangulation(TriangulationId),
    PointCloud(crate::model::point_cloud::PointCloudId),
    BlockModel(crate::model::block_model::BlockModelId),
    /// A pit optimization run of the scenario with this id.
    OptimizationRun(u64),
    /// A run of the schedule with this id.
    NpvScheduleRun(u64),
    DrillHole(crate::model::drill_hole::DrillHoleId),
    /// Work on a snapshot of the project's objects, wanted as long as the
    /// project is open: its apply step checks the objects it read itself,
    /// so a change elsewhere in the project does not throw it away.
    ProjectOpen {
        runtime_id: u32,
    },
    /// The Solids Setup page's inspection mesh. Keyed by the solid, so
    /// selecting another one - or changing this one's surfaces - cancels the
    /// build already in flight for it.
    SolidPreview(crate::model::SolidId),
    /// An unloaded surface read in for the explorer's hover card, by the
    /// card's generation: hovering something else drops it.
    ExplorerPreview(u64),
    /// One attempt at building one of a solid's artifacts.
    ///
    /// The token identifies the *attempt*, not the inputs. Keying on an input
    /// fingerprint cannot tell a retry from the cancelled attempt it replaces,
    /// because identical inputs hash identically - so a result the cancelled
    /// attempt had already computed would satisfy the new request and publish.
    SolidArtifact {
        solid: crate::model::SolidId,
        kind: crate::app::commands::solids_view::SolidArtifact,
        token: u64,
    },
    /// One coalesced Schedule Animate geometry request.
    ScheduleAnimation {
        runtime: u32,
        run: u64,
        request: u64,
    },
    /// One explicit schedule calculation, owned by its project and serial.
    ScheduleRun {
        runtime: u32,
        serial: u64,
    },
    ReserveStats(crate::model::block_model::BlockModelId, u64),
    /// Reading geophysics files into a dataset. A new link to the dataset
    /// cancels it; stale once the dataset is gone.
    Geophysics {
        dataset: crate::model::drill_hole::DrillHoleId,
    },
    /// A drillhole bundle loading for the project with this runtime id,
    /// `source` a hash of the bundle's files and mappings. A second import of
    /// the same bundle is refused while one is in flight; the job is
    /// cancelled once its project stops being the active one, whether by a
    /// switch or a close (`App::cancel_drill_hole_loads_for_other_projects`);
    /// a result that still arrives for a project no longer active is
    /// discarded (`job_dependencies_are_current`).
    DrillHoleLoad {
        source: u64,
        runtime_id: u32,
    },
    Raster(crate::model::raster::RasterTextureId),
    /// The drawing of the prismoid grid with this id.
    PrismoidGrid(crate::model::prismoid_grid::PrismoidGridId),
    Project {
        runtime_id: u32,
        document_revision: u64,
    },
    /// A Clean Strings or Join run on the active project. Stale once that
    /// project is not the active one or its document has been edited, so the
    /// batch it would write never lands on strings that have moved on.
    StringClean {
        runtime_id: u32,
        document_revision: u64,
    },
    /// A browser project save whose OMF encoding runs on a worker. Never tied
    /// to the project's revision: the snapshot was taken when the save was
    /// asked for and has to reach storage even if the document has moved on.
    #[cfg(target_arch = "wasm32")]
    BrowserProjectSave {
        runtime_id: u32,
    },
    /// Animate's video export encoding the frames it is sent.
    VideoExport,
    /// The water run with this id, for as long as its tab is open.
    WaterRun(u64),
    /// The Dig Strips step's count of every flitch's dig blocks, `key`
    /// standing for the ground and lines counted.
    DigBlockCount {
        key: u64,
    },
    /// Pit Design's preview, built from its settings; each change of them
    /// starts another, which cancels the one before.
    PitDesignPreview(u64),
    /// A pit design object's benches worked out again.
    PitDesignRefresh(crate::model::ObjectId),
    /// A pit design object measured again.
    PitDesignEvaluation(crate::model::ObjectId),
    /// A job not tied to any tracked source (always applied).
    #[allow(dead_code)]
    Anonymous,
}

/// Shared cancellation signal for one background job. Compute closures should
/// poll [`CancelFlag::is_cancelled`] at convenient points in long loops and
/// return early (any error is fine - the result is discarded anyway).
#[derive(Clone, Default)]
pub(crate) struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) fn signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

/// The error a computation returns when its [`CancelFlag`] stops it:
/// `bail!(Cancelled)` or `ensure!(!cancel.is_cancelled(), Cancelled)`. Its text
/// is translated, so callers recognise it with [`is_cancelled`], never by text.
#[derive(Debug)]
pub(crate) struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::i18n::tr!("common-cancelled"))
    }
}

impl std::error::Error for Cancelled {}

/// Whether `error` is, or was caused by, a [`Cancelled`] computation.
pub(crate) fn is_cancelled(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<Cancelled>())
}

/// A heavy operation running on a background thread.
pub(crate) struct BackgroundJob<'a> {
    pub(crate) ticket: crate::app::BackgroundTaskTicket,
    /// Every source this job depends on; cancelling any of them cancels the job.
    pub(crate) keys: Vec<JobKey>,
    cancel: CancelFlag,
    /// Polls the worker channel. Returns `true` once the job has settled
    /// (result applied, or the worker vanished) and should be dropped.
    poll: Box<dyn FnMut(&mut App<'a>) -> bool + 'a>,
    /// Run when the user cancels this job from the status bar's list
    /// ([`App::cancel_task`]), and by no other cancellation.
    on_cancel: Option<CancelHook<'a>>,
}

type PoolTask = Box<dyn FnOnce() + Send>;

/// What a cancellable job runs on the UI thread when the user cancels it.
type CancelHook<'a> = Box<dyn FnOnce(&mut App<'a>) + 'a>;

#[cfg(not(target_arch = "wasm32"))]
fn build_pool(name: &'static str, workers: usize) -> mpsc::Sender<PoolTask> {
    let (tx, rx) = mpsc::channel::<PoolTask>();
    let rx = Arc::new(Mutex::new(rx));
    for index in 0..workers {
        let rx = Arc::clone(&rx);
        std::thread::Builder::new()
            .name(format!("{name}-{index}"))
            .spawn(move || {
                loop {
                    let task = match rx.lock() {
                        Ok(receiver) => receiver.recv(),
                        Err(_) => break,
                    };
                    match task {
                        // The worker loop must survive task panics: the task
                        // wrapper reports the failure through its own result
                        // channel, and anything escaping it is contained here
                        // so the pool never silently loses capacity.
                        Ok(task) => {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
                        }
                        Err(_) => break,
                    }
                }
            })
            .expect("failed to spawn worker thread");
    }
    tx
}

/// Fixed-size pool shared by all background compute jobs; bounds how many
/// heavy computes run at once no matter how fast jobs are spawned.
#[cfg(not(target_arch = "wasm32"))]
fn job_pool() -> &'static mpsc::Sender<PoolTask> {
    static POOL: OnceLock<mpsc::Sender<PoolTask>> = OnceLock::new();
    POOL.get_or_init(|| {
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4);
        build_pool("job-worker", workers)
    })
}

/// Small pool for blocking file I/O (mesh exports and other long writes),
/// kept separate so disk-bound work and CPU-bound work cannot starve each
/// other.
#[cfg(not(target_arch = "wasm32"))]
fn io_pool() -> &'static mpsc::Sender<PoolTask> {
    static POOL: OnceLock<mpsc::Sender<PoolTask>> = OnceLock::new();
    POOL.get_or_init(|| build_pool("io-worker", 2))
}

/// Queue a CPU-bound task on the bounded compute pool. Prefer this over
/// `std::thread::spawn` for loads/parses: a folder of files queues instead of
/// creating one OS thread (and one peak allocation) per file.
pub(crate) fn spawn_pool_task(task: impl FnOnce() + Send + 'static) {
    #[cfg(not(target_arch = "wasm32"))]
    let _ = job_pool().send(Box::new(task));
    #[cfg(target_arch = "wasm32")]
    rayon::spawn(task);
}

/// Queue a blocking-I/O task (file writes/exports) on the bounded I/O pool.
/// The browser has no filesystem to write to, so every caller is desktop-only.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn spawn_io_task(task: impl FnOnce() + Send + 'static) {
    #[cfg(not(target_arch = "wasm32"))]
    let _ = io_pool().send(Box::new(task));
    #[cfg(target_arch = "wasm32")]
    rayon::spawn(task);
}

/// Run `compute`, converting a panic into an error result so the caller's
/// channel always observes an outcome. Only effective under `panic =
/// "unwind"` (all native builds); on wasm, which forces `panic = "abort"`,
/// a panic ends execution instead.
pub(crate) fn run_compute_catching_panic<T>(compute: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(compute)).unwrap_or_else(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| tr!("err-file-unknown-panic"));
        Err(anyhow::anyhow!(tr!("err-file-task-panicked", message = message)))
    })
}

impl<'a> App<'a> {
    fn job_dependencies_are_current(&self, keys: &[JobKey]) -> bool {
        keys.iter().all(|key| match *key {
            JobKey::Triangulation(id) => self.triangulations.iter().any(|item| item.id == id),
            JobKey::PointCloud(id) => self.point_clouds.iter().any(|item| item.id == id),
            JobKey::BlockModel(id) => self.block_models.iter().any(|item| item.id == id),
            JobKey::DrillHole(id) => self.drill_holes.iter().any(|item| item.id == id),
            // The page may have moved to another solid, or off the step, while
            // the build ran; its result is only wanted for the solid still
            // being previewed.
            JobKey::ReserveStats(id, key) => self.block_models.iter().any(|model| model.id == id && model.reserve_totals_key == Some(key)),
            JobKey::SolidArtifact { solid, kind, token } => self.solid_view_cache.get(&solid).is_some_and(|cache| cache.accepts(kind, token)),
            JobKey::SolidPreview(solid) => self.solid_preview.as_ref().is_some_and(|preview| preview.solid() == solid),
            JobKey::ExplorerPreview(generation) => self.explorer_preview_generation == generation,
            JobKey::ScheduleAnimation { runtime, run, request } => self.schedule_animation.accepts(runtime, run, request),
            JobKey::ScheduleRun { runtime, serial } => self
                .pending_schedule_run
                .as_ref()
                .is_some_and(|pending| pending.runtime == runtime && pending.serial == serial),
            JobKey::Geophysics { dataset } => self.drill_holes.iter().any(|item| item.id == dataset && item.state.loaded),
            JobKey::DrillHoleLoad { runtime_id, .. } => self.workspace.active_project().is_some_and(|project| project.runtime_id == runtime_id),
            JobKey::ProjectOpen { runtime_id } => self.workspace.projects.iter().any(|project| project.runtime_id == runtime_id),
            JobKey::Raster(id) => self.raster_textures.iter().any(|item| item.id == id),
            JobKey::PrismoidGrid(id) => self.prismoid_grids.iter().any(|item| item.id == id),
            // Its result is a finished video, wanted whatever moved.
            JobKey::VideoExport => true,
            JobKey::WaterRun(id) => self.water.has(id),
            // Held under its key, which a reader checks against the ground
            // and lines it is counting.
            JobKey::DigBlockCount { .. } => true,
            JobKey::PitDesignPreview(_) | JobKey::PitDesignRefresh(_) | JobKey::PitDesignEvaluation(_) => true,
            JobKey::Project { runtime_id, document_revision } => self
                .workspace
                .projects
                .iter()
                .find(|project| project.runtime_id == runtime_id)
                .is_some_and(|project| project.project.document.revision() == document_revision),
            JobKey::StringClean { runtime_id, document_revision } => self
                .workspace
                .active_project()
                .is_some_and(|project| project.runtime_id == runtime_id && project.project.document.revision() == document_revision),
            JobKey::HistoryResidency { runtime_id, .. } => self.workspace.active_project().is_some_and(|project| project.runtime_id == runtime_id),
            JobKey::LayerResidency {
                layer, runtime_id, content_hash, ..
            } => self
                .workspace
                .active_project()
                .is_some_and(|project| project.runtime_id == runtime_id && project.current_layer_hashes().get(&(layer.0 & u64::from(u32::MAX))) == Some(&content_hash)),
            JobKey::Residency { item, runtime_id, revision, .. } => {
                self.workspace.active_project().is_some_and(|project| project.runtime_id == runtime_id)
                    && self.project_item_state(item).is_some_and(|state| state.revision() == revision)
            }
            #[cfg(target_arch = "wasm32")]
            JobKey::BrowserProjectSave { .. } => true,
            JobKey::OptimizationRun(_) | JobKey::NpvScheduleRun(_) => true,
            JobKey::Anonymous => true,
        })
    }

    /// Run `compute` on the background worker pool; when it finishes, `apply`
    /// runs on the UI thread with the result. Increments the shared progress
    /// counter (progress cursor + status bar) for the job's lifetime.
    ///
    /// `compute` must capture only owned data / `Arc`s - never `&self`, and
    /// should poll the passed [`CancelFlag`] in long loops. `apply` runs later
    /// with `&mut App`, so it must re-resolve anything by stable id: sources
    /// may have been edited or removed while the job ran.
    pub(crate) fn spawn_job<T, C, A>(&mut self, label: impl Into<String>, keys: Vec<JobKey>, compute: C, apply: A)
    where
        T: Send + 'static,
        C: FnOnce(&CancelFlag) -> anyhow::Result<T> + Send + 'static,
        A: FnOnce(&mut App<'a>, anyhow::Result<T>) + 'a,
    {
        self.spawn_announced_job(Announce::StatusBar, label, keys, move |cancel, _progress| compute(cancel), apply);
    }

    /// As [`App::spawn_job`], but the task never reaches the status bar or the
    /// busy pointer, and the frame is not held open while it runs.
    ///
    /// For work that reports itself where the user is already looking. The
    /// status bar keeps redrawing for as long as it has something to show, so
    /// a job that fires on every drag of a slider would otherwise keep the
    /// whole scene redrawing between the drags as well as during them. `label`
    /// is still carried, because a stale or lost result has to be able to name
    /// itself in the activity console.
    pub(crate) fn spawn_job_quietly<T, C, A>(&mut self, label: impl Into<String>, keys: Vec<JobKey>, compute: C, apply: A)
    where
        T: Send + 'static,
        C: FnOnce(&CancelFlag) -> anyhow::Result<T> + Send + 'static,
        A: FnOnce(&mut App<'a>, anyhow::Result<T>) + 'a,
    {
        self.spawn_announced_job(Announce::Quietly, label, keys, move |cancel, _progress| compute(cancel), apply);
    }

    /// As [`App::spawn_job`], but the compute closure also gets a
    /// [`Progress`] to report through, so the status bar shows a real
    /// percentage instead of a marquee. Use it whenever the work knows how
    /// much it has to do.
    pub(crate) fn spawn_job_reporting_progress<T, C, A>(&mut self, label: impl Into<String>, keys: Vec<JobKey>, compute: C, apply: A)
    where
        T: Send + 'static,
        C: FnOnce(&CancelFlag, &Progress) -> anyhow::Result<T> + Send + 'static,
        A: FnOnce(&mut App<'a>, anyhow::Result<T>) + 'a,
    {
        self.spawn_job_sharing_progress(label, keys, compute, apply);
    }

    /// As [`App::spawn_job_reporting_progress`], and the status bar's list
    /// offers a Cancel for it ([`App::cancel_task`]). Its apply never runs once
    /// cancelled, so `compute` should poll the flag and return early.
    pub(crate) fn spawn_cancellable_job<T, C, A>(&mut self, label: impl Into<String>, keys: Vec<JobKey>, compute: C, apply: A)
    where
        T: Send + 'static,
        C: FnOnce(&CancelFlag, &Progress) -> anyhow::Result<T> + Send + 'static,
        A: FnOnce(&mut App<'a>, anyhow::Result<T>) + 'a,
    {
        self.spawn_announced_job(Announce::Cancellable, label, keys, compute, apply);
    }

    /// As [`App::spawn_cancellable_job`], and `on_cancel` runs when the user
    /// cancels it from the status bar's list, so the caller can record that
    /// the work was declined. Cancels for any other reason (a source closing
    /// or changing) do not run it.
    pub(crate) fn spawn_cancellable_job_noting<T, C, A, N>(&mut self, label: impl Into<String>, keys: Vec<JobKey>, compute: C, apply: A, on_cancel: N)
    where
        T: Send + 'static,
        C: FnOnce(&CancelFlag, &Progress) -> anyhow::Result<T> + Send + 'static,
        A: FnOnce(&mut App<'a>, anyhow::Result<T>) + 'a,
        N: FnOnce(&mut App<'a>) + 'a,
    {
        self.spawn_announced_job(Announce::Cancellable, label, keys, compute, apply);
        if let Some(job) = self.pending_jobs.last_mut() {
            job.on_cancel = Some(Box::new(on_cancel));
        }
    }

    /// As [`App::spawn_job_reporting_progress`], returning the job's
    /// [`Progress`] so a dialog can show it too.
    pub(crate) fn spawn_job_sharing_progress<T, C, A>(&mut self, label: impl Into<String>, keys: Vec<JobKey>, compute: C, apply: A) -> Progress
    where
        T: Send + 'static,
        C: FnOnce(&CancelFlag, &Progress) -> anyhow::Result<T> + Send + 'static,
        A: FnOnce(&mut App<'a>, anyhow::Result<T>) + 'a,
    {
        self.spawn_announced_job(Announce::StatusBar, label, keys, compute, apply)
    }

    fn spawn_announced_job<T, C, A>(&mut self, announce: Announce, label: impl Into<String>, keys: Vec<JobKey>, compute: C, apply: A) -> Progress
    where
        T: Send + 'static,
        C: FnOnce(&CancelFlag, &Progress) -> anyhow::Result<T> + Send + 'static,
        A: FnOnce(&mut App<'a>, anyhow::Result<T>) + 'a,
    {
        let label = label.into();
        let (ticket, progress) = match announce {
            Announce::StatusBar => self.begin_reported_task(label.clone()),
            Announce::Cancellable => self.begin_reported_task_as(label.clone(), true),
            Announce::Quietly => self.begin_quiet_task(),
        };
        let shared = progress.clone();
        let mut console_report = crate::logging::retain_current_report();

        let (tx, rx) = mpsc::channel();
        let window = self.window.clone();
        let cancel = CancelFlag::default();
        let worker_cancel = cancel.clone();
        let worker_console_report = console_report.as_ref().map(crate::logging::ConsoleReportHandle::child);
        let task: PoolTask = Box::new(move || {
            // A job cancelled while still queued never starts computing;
            // dropping `tx` settles its poll via Disconnected.
            if !worker_cancel.is_cancelled() {
                let run = || run_compute_catching_panic(|| compute(&worker_cancel, &progress));
                let result = if let Some(report) = worker_console_report.as_ref() { report.scope(run) } else { run() };
                let _ = tx.send(result);
            }
            if let Some(window) = window {
                window.request_redraw();
            }
        });
        spawn_pool_task(task);

        let mut apply = Some(apply);
        let poll_label = label.clone();
        let poll_cancel = cancel.clone();
        let poll_keys = keys.clone();
        let poll = Box::new(move |app: &mut App<'a>| -> bool {
            let mut poll_once = || match rx.try_recv() {
                Ok(result) => {
                    if !app.job_dependencies_are_current(&poll_keys) {
                        let message = tr!("jobs-discarded-stale-result", poll_label = poll_label.clone().to_string());
                        crate::userspace_log!("{message}");
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            app.settled_job_error = Some(message);
                        }
                    } else if let Some(apply) = apply.take() {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            app.settled_job_error = result.as_ref().err().filter(|error| !error.is::<Cancelled>()).map(|error| format!("{error:#}"));
                        }
                        apply(app, result);
                    }
                    true
                }
                Err(mpsc::TryRecvError::Empty) => false,
                // Worker dropped the sender without a value. A cancelled job
                // settles silently; anything else is an unexpected loss and
                // must be visible rather than quietly treated as done.
                Err(mpsc::TryRecvError::Disconnected) => {
                    if !poll_cancel.is_cancelled() {
                        let message = tr!("jobs-background-task-poll-label-ended", poll_label = poll_label.clone().to_string());
                        crate::userspace_error!("{message}");
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            app.settled_job_error = Some(message);
                        }
                    }
                    true
                }
            };
            let settled = if let Some(report) = console_report.as_ref() {
                report.scope(&mut poll_once)
            } else {
                poll_once()
            };
            if settled {
                if poll_cancel.is_cancelled() {
                    if let Some(report) = console_report.take() {
                        report.cancel();
                    }
                } else {
                    drop(console_report.take());
                }
            }
            settled
        });

        self.pending_jobs.push(BackgroundJob {
            ticket,
            keys,
            cancel,
            poll,
            on_cancel: None,
        });
        shared
    }

    /// Called from a job's apply step when it handed the renderer data to
    /// upload, so the job's busy state lasts until that upload is done.
    pub(crate) fn job_needs_gpu_upload(&mut self) {
        self.applied_job_needs_gpu = true;
    }

    /// Whether any pending job lists `key` among its dependencies. Lets a
    /// caller refuse to start a second job for a source already in flight.
    pub(crate) fn job_pending(&self, key: &JobKey) -> bool {
        self.any_job_pending(|job| job == key)
    }

    /// Whether any pending job lists a dependency `matches` accepts.
    pub(crate) fn any_job_pending(&self, matches: impl Fn(&JobKey) -> bool) -> bool {
        self.pending_jobs.iter().any(|job| job.keys.iter().any(&matches))
    }

    /// Drain finished background jobs, running their apply closures on the UI
    /// thread. Call once per frame alongside the other polls.
    pub(crate) fn poll_jobs(&mut self) {
        #[cfg(target_arch = "wasm32")]
        crate::model::asset_storage::poll_browser();
        if self.pending_jobs.is_empty() {
            return;
        }

        let mut residency_settled = false;
        // Only the job being polled leaves the list. An apply closure has to
        // see every other job still in flight: one that asks whether a
        // restore is pending, or cancels a job, would otherwise find nothing -
        // which is how one surface landing used to fail a solid whose own
        // surfaces were still on their way. Follow-ups an apply spawns are
        // appended, and polled from the next frame.
        let tickets: Vec<_> = self.pending_jobs.iter().map(|job| job.ticket).collect();
        for ticket in tickets {
            // Gone already if an earlier apply cancelled it.
            let Some(index) = self.pending_jobs.iter().position(|job| job.ticket == ticket) else {
                continue;
            };
            let mut job = self.pending_jobs.remove(index);
            self.applied_job_needs_gpu = false;
            #[cfg(not(target_arch = "wasm32"))]
            let settled = self.poll_keeping_outcome(job.ticket, &mut *job.poll);
            #[cfg(target_arch = "wasm32")]
            let settled = (job.poll)(self);
            if settled {
                residency_settled |= job
                    .keys
                    .iter()
                    .any(|key| matches!(key, JobKey::Residency { .. } | JobKey::LayerResidency { .. } | JobKey::HistoryResidency { .. }));
                // Settled: balance the begin_topology_load() from spawn_job.
                let needs_gpu = std::mem::take(&mut self.applied_job_needs_gpu);
                self.finish_background_task(job.ticket, needs_gpu);
                self.redraw_requested = true;
            } else {
                let index = index.min(self.pending_jobs.len());
                self.pending_jobs.insert(index, job);
            }
        }
        // A rename/edit can invalidate a pending eviction. Reconcile the
        // remaining payloads after stale workers settle as well as on edits.
        if residency_settled {
            self.evict_unloaded_items();
            self.evict_unloaded_layers();
        }
        // Everything is done, so what the jobs built and threw away can go.
        #[cfg(not(target_arch = "wasm32"))]
        if self.pending_jobs.is_empty() {
            crate::app::memory::release_free_memory();
        }
        // The status bar is driven from the ticket registry (see
        // `App::refresh_status_message`), which each job joined when it began.
    }

    /// Every item and design layer in the project, to tell what a job's
    /// apply step added.
    #[cfg(not(target_arch = "wasm32"))]
    fn item_inventory(&self) -> Vec<MadeItem> {
        use crate::model::ItemRef;
        let mut items: Vec<MadeItem> = self.triangulations.iter().map(|item| MadeItem::Item(ItemRef::Triangulation(item.id))).collect();
        items.extend(self.block_models.iter().map(|item| MadeItem::Item(ItemRef::BlockModel(item.id))));
        items.extend(self.drill_holes.iter().map(|item| MadeItem::Item(ItemRef::DrillHole(item.id))));
        items.extend(self.point_clouds.iter().map(|item| MadeItem::Item(ItemRef::PointCloud(item.id))));
        items.extend(self.raster_textures.iter().map(|item| MadeItem::Item(ItemRef::Raster(item.id))));
        if let Some(document) = self.workspace.active_document() {
            items.extend(document.layers().iter().map(|layer| MadeItem::Layer(layer.id)));
        }
        items
    }

    /// Poll a job, and once it settles, keep how it went for the MCP server:
    /// what it added to the project, what it logged, and why it failed if
    /// it did. Whether it settled.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_keeping_outcome(&mut self, ticket: crate::app::BackgroundTaskTicket, poll: &mut (dyn FnMut(&mut App<'a>) -> bool + 'a)) -> bool {
        self.settled_job_error = None;
        let items_before = self.item_inventory();
        let (settled, log) = crate::logging::capturing(|| poll(self));
        if settled {
            let error = self.settled_job_error.take();
            self.record_job_outcome(ticket, &items_before, error, log);
        }
        settled
    }

    /// Keep how a reported job went: what it added beyond `before`, and why
    /// it failed if it did. A quiet job is not kept: nothing asked for it.
    #[cfg(not(target_arch = "wasm32"))]
    fn record_job_outcome(&mut self, ticket: crate::app::BackgroundTaskTicket, before: &[MadeItem], error: Option<String>, log: Vec<String>) {
        let Some(task) = self.background_tasks.reported.iter().find(|task| task.ticket == ticket) else {
            return;
        };
        let label = task.label.trim_end_matches(['.', '…', ' ']).to_owned();
        let made = self.item_inventory().into_iter().filter(|item| !before.contains(item)).collect();
        // A failure is said by its error; what it logged then only says it again.
        let log = if error.is_some() { Vec::new() } else { log };
        self.job_outcomes.push_back(JobOutcome { ticket, label, error, made, log });
        while self.job_outcomes.len() > JOB_OUTCOMES_KEPT {
            self.job_outcomes.pop_front();
        }
    }

    /// Cancel in-flight jobs where any dependency key matches `pred`: their
    /// cancel flag is set (so queued computes never start and running ones
    /// can bail) and their results are discarded. Settles the progress
    /// counter for each so the progress cursor doesn't stick.
    pub(crate) fn cancel_jobs(&mut self, pred: impl Fn(&JobKey) -> bool) {
        self.cancel_jobs_where(|job| job.keys.iter().any(&pred));
    }

    /// Stop the job running under `ticket` when it was started cancellable,
    /// from the status bar's list: its apply never runs, so nothing lands, and
    /// the console says it was cancelled. Any other ticket is left alone.
    pub(crate) fn cancel_task(&mut self, ticket: u64) {
        let Some(task) = self.background_tasks.reported.iter().find(|task| task.ticket.0 == ticket && task.cancellable) else {
            return;
        };
        let label = task.label.clone();
        let ticket = task.ticket;
        let before = self.pending_jobs.len();
        let noted = self.cancel_jobs_where(|job| job.ticket == ticket);
        if self.pending_jobs.len() < before {
            crate::userspace_log!("{}", tr!("jobs-task-cancelled", label = label.to_string()));
        }
        for note in noted {
            note(self);
        }
    }

    /// Drop the pending jobs `pred` picks: flag them cancelled, discard their
    /// results and settle their tasks. Returns the cancelled jobs' `on_cancel`
    /// hooks, for the caller to run or drop.
    fn cancel_jobs_where(&mut self, pred: impl Fn(&BackgroundJob<'a>) -> bool) -> Vec<CancelHook<'a>> {
        let mut cancelled_tickets = Vec::new();
        let mut notes = Vec::new();
        self.pending_jobs.retain_mut(|job| {
            if pred(job) {
                job.cancel.cancel();
                cancelled_tickets.push(job.ticket);
                notes.extend(job.on_cancel.take());
                false
            } else {
                true
            }
        });
        for ticket in cancelled_tickets {
            self.cancel_background_task(ticket);
        }
        notes
    }

    /// Cancel any drillhole bundle load left over for a project that is no
    /// longer the active one. Called wherever the active project changes,
    /// a close included, so a load does not run on for a project no one sees.
    pub(crate) fn cancel_drill_hole_loads_for_other_projects(&mut self) {
        let active_runtime_id = self.workspace.active_project().map(|project| project.runtime_id);
        self.cancel_drill_hole_loads(|key| drill_hole_load_is_stale(key, active_runtime_id));
    }

    /// Cancel the drillhole bundle loads `stale` picks, saying which.
    pub(crate) fn cancel_drill_hole_loads(&mut self, stale: impl Fn(&JobKey) -> bool) {
        let stale_tickets: Vec<crate::app::BackgroundTaskTicket> = self
            .pending_jobs
            .iter()
            .filter(|job| job.keys.iter().any(|key| matches!(key, JobKey::DrillHoleLoad { .. }) && stale(key)))
            .map(|job| job.ticket)
            .collect();
        let labels: Vec<String> = stale_tickets
            .iter()
            .map(|ticket| {
                self.background_tasks
                    .reported
                    .iter()
                    .find(|task| task.ticket == *ticket)
                    .map(|task| task.label.clone())
                    .unwrap_or_else(|| tr!("jobs-drillhole-import"))
            })
            .collect();
        self.cancel_jobs(|key| matches!(key, JobKey::DrillHoleLoad { .. }) && stale(key));
        for label in labels {
            crate::userspace_log!("{}", tr!("jobs-cancelled-label-its-project-no", label = label.to_string()));
        }
    }
}

/// Whether a `DrillHoleLoad` job belongs to a project other than
/// `active_runtime_id` (`None` when no project is active) and so should be
/// cancelled. Every other `JobKey` variant is never stale by this rule.
pub(crate) fn drill_hole_load_is_stale(key: &JobKey, active_runtime_id: Option<u32>) -> bool {
    matches!(key, JobKey::DrillHoleLoad { runtime_id, .. } if Some(*runtime_id) != active_runtime_id)
}
