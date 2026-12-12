use super::*;
use crate::model::progress::Phase;

/// Share of a triangulation load spent reading and parsing the file, before
/// its spatial index, edge list and draw order are built. Reading reports
/// exactly within its share; the stages after it are single calls, so they
/// step the bar at boundaries weighted by their typical relative cost.
const LOAD_READ_SHARE: f32 = 0.6;

/// Build the derived structures a loaded mesh needs for picking and draw
/// order, stepping `progress` as each finishes.
pub(super) fn build_triangulation_indexes(
    mesh: &std::sync::Arc<mesh_data::Triangulation>,
    progress: &Phase,
) -> (std::sync::Arc<crate::model::spatial::TriangleBvh>, std::sync::Arc<Vec<u32>>) {
    let spatial = std::sync::Arc::new(crate::model::spatial::TriangleBvh::for_surface(mesh));
    progress.set_fraction(0.7);
    let surface_face_order = std::sync::Arc::new(crate::model::triangulation::spatial_surface_face_order(mesh));
    progress.finish();
    (spatial, surface_face_order)
}

impl<'a> App<'a> {
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_triangulation_input(&mut self, input: crate::model::input::InputFile) {
        let source_name = input.source.name.clone();
        self.spawn_job_reporting_progress(
            crate::i18n::tr!("cmd-block-model-loading-name", name = source_name.to_string()),
            vec![crate::app::jobs::JobKey::Anonymous],
            move |cancel, progress| {
                if cancel.is_cancelled() {
                    anyhow::bail!(crate::app::jobs::Cancelled);
                }
                let crate::model::input::InputFile { source, bytes, reservation } = input;
                let source_name = source.name;
                let name = crate::model::project::imported_item_name(std::path::Path::new(&source_name), &crate::i18n::tr!("ws-menubar-triangulation"));
                // The bytes are already in memory here, so the read share of
                // the bar covers parsing alone.
                let mesh = formats::read_mesh_bytes(&source_name, &bytes, &progress.phase(0.0, LOAD_READ_SHARE))
                    .map_err(|error| anyhow::anyhow!(crate::i18n::tr!("err-surf-read-failed", name = source_name.to_string(), error = error.to_string())))?;
                // Parsing owns the resulting mesh, so release the potentially
                // large browser source before building its derived structures.
                drop(bytes);
                drop(reservation);
                let mesh = std::sync::Arc::new(mesh);
                let (spatial, surface_face_order) = build_triangulation_indexes(&mesh, &progress.phase(LOAD_READ_SHARE, 1.0));
                Ok(LoadedTriangulation {
                    path: std::path::PathBuf::from(&source_name),
                    name,
                    mesh,
                    spatial,
                    edges: Vec::new(),
                    surface_face_order,
                })
            },
            move |app, result| match result {
                Ok(loaded) => {
                    let should_fit = !app.scene_has_renderables();
                    app.add_as_one_step(|app| app.add_loaded_triangulation(loaded));
                    if should_fit {
                        app.fit_view_to_extents();
                    }
                    app.invalidate_topology_bounds_and_redraw();
                }
                Err(error) => userspace_warn!("{}", tr!("cmd-session-failed-load-triangulation-error", error = format!("{error:#}"))),
            },
        );
    }

    /// A loaded mesh into the project as a new surface, put in directly:
    /// callers make it an undo step with [`App::add_as_one_step`].
    fn add_loaded_triangulation(&mut self, loaded: LoadedTriangulation) {
        let id = TriangulationId(self.next_triangulation_id);
        self.next_triangulation_id += 1;
        let name = crate::model::project::unique_item_name(
            loaded.name,
            self.triangulations.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()),
        );
        self.triangulations.push(OpenTriangulation {
            id,
            state: crate::model::project::ProjectItemState::dirty(MemberKind::Triangulation, loaded.path.file_name().map(|name| name.to_string_lossy().into_owned())),
            name,
            geometry: crate::model::triangulation::GeometryVersion::mint(),
            mesh: loaded.mesh,
            spatial: loaded.spatial,
            edges: loaded.edges.into(),
            surface_face_order: loaded.surface_face_order,
            color: DEFAULT_TRIANGULATION_COLOR,
            line_color: [0.05, 0.08, 0.10, 1.0],
            line_weight: Some(1.0),
            raster_texture: None,
            raster_opacity: 1.0,
            flitch_style: None,
            cull_back_faces: false,
            always_show_edges: false,
            depth_shade: None,
            pattern_from: None,
            prismoid_grid: None,
            quality: None,
        });
    }

    fn clear_triangulation_entity_state(&mut self, handle: crate::model::SceneEntityId) {
        self.editor.selected_handles.remove(&handle);
        self.editor.hidden_handles.remove(&handle);
        self.editor.explicitly_frozen.remove(&handle);
        self.editor.frozen_handles.remove(&handle);
        self.editor.translucent_handles.remove(&handle);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_triangulation_path(&mut self, path: &std::path::Path) -> Result<()> {
        if self.pending_triangulation_loads.iter().any(|(_, pending_path, _, _)| pending_path == path) {
            return Ok(());
        }

        let source_name = file_name(path);
        let name = crate::model::project::imported_item_name(path, &crate::i18n::tr!("ws-menubar-triangulation"));
        let path = path.to_path_buf();
        let (ticket, progress) = self.begin_reported_task(tr!("cmd-block-model-loading-name", name = source_name.to_string()));

        let (tx, rx) = std::sync::mpsc::channel();
        let console_report = crate::logging::retain_current_report();
        let worker_console_report = console_report.as_ref().map(crate::logging::ConsoleReportHandle::child);
        self.pending_triangulation_loads.push((ticket, path.clone(), rx, console_report));

        let window = self.window.clone();
        crate::app::jobs::spawn_pool_task(move || {
            let compute = || {
                crate::app::jobs::run_compute_catching_panic(|| -> Result<LoadedTriangulation> {
                    let mesh = formats::read_mesh_with_progress(&path, &progress.phase(0.0, LOAD_READ_SHARE))
                        .map_err(|err| anyhow::anyhow!(crate::i18n::tr!("err-surf-read-failed", name = path.display().to_string(), error = err.to_string())))?;
                    userspace_log!(
                        "{}",
                        tr!(
                            "cmd-session-loaded-triangulation",
                            name = name.to_string(),
                            path = path.display().to_string(),
                            vertex_count = mesh.vertex_count().to_string(),
                            face_count = mesh.face_count().to_string()
                        )
                    );
                    let mesh = std::sync::Arc::new(mesh);
                    let (spatial, surface_face_order) = build_triangulation_indexes(&mesh, &progress.phase(LOAD_READ_SHARE, 1.0));
                    Ok(LoadedTriangulation {
                        name,
                        path,
                        mesh,
                        spatial,
                        edges: Vec::new(),
                        surface_face_order,
                    })
                })
            };
            let result = if let Some(report) = worker_console_report.as_ref() {
                report.scope(compute)
            } else {
                compute()
            };
            let _ = tx.send(result);
            if let Some(w) = window {
                w.request_redraw();
            }
        });

        Ok(())
    }

    /// Drain any completed background triangulation loads and integrate their results.
    /// Called at the start of each frame so results appear in the same render they arrive.
    pub(crate) fn poll_triangulation_loads(&mut self) {
        let receivers = std::mem::take(&mut self.pending_triangulation_loads);
        let mut still_pending = Vec::new();

        for (ticket, path, rx, console_report) in receivers {
            let result = rx.try_recv();
            if matches!(result, Err(std::sync::mpsc::TryRecvError::Empty)) {
                still_pending.push((ticket, path, rx, console_report));
                continue;
            }
            let complete = || match result {
                Ok(Ok(loaded)) => {
                    let should_fit = !self.scene_has_renderables();
                    self.add_as_one_step(|app| app.add_loaded_triangulation(loaded));
                    if should_fit {
                        self.fit_view_to_extents();
                    }
                    self.finish_background_task(ticket, true);
                    self.persist_session();
                    // The mesh renders from triangulation_gpu's per-id cache, not
                    // the document scene. A full invalidate_geometry here would
                    // re-upload every vector object per loaded tri.
                    self.invalidate_topology_bounds_and_redraw();
                }
                Ok(Err(e)) => {
                    let message = format!("{e:#}");
                    userspace_warn!("{}", tr!("cmd-session-failed-load-triangulation-message", message = message.to_string()));
                    self.finish_background_task(ticket, false);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => unreachable!(),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    userspace_warn!("{}", tr!("cmd-session-triangulation-load-no-result", path = path.display().to_string()));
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

        self.pending_triangulation_loads = still_pending;
    }

    pub(crate) fn close_triangulation(&mut self, id: TriangulationId) {
        self.set_item_loaded(crate::model::ItemRef::Triangulation(id), false);
    }

    pub(crate) fn release_triangulation_runtime(&mut self, id: TriangulationId) {
        let Some(tri) = self.triangulations.iter_mut().find(|tri| tri.id == id) else {
            return;
        };
        let name = tri.name.clone();
        let handle = tri.entity_id();
        self.editor.selected_handles.remove(&handle);
        self.editor.hidden_handles.remove(&handle);
        self.editor.translucent_handles.remove(&handle);
        self.clear_dialog_refs_to_triangulation(id);
        // In-flight jobs derived from this triangulation would otherwise
        // finish later and apply against a closed source.
        self.cancel_jobs(|key| *key == crate::app::jobs::JobKey::Triangulation(id));
        if self.active_triangulation == Some(id) {
            self.active_triangulation = None;
        }
        userspace_log!("{}", tr!("cmd-session-unloaded-triangulation-name", name = name.to_string()));
        self.invalidate_topology_bounds_and_redraw();
        self.persist_session();
    }

    /// Delete an embedded mesh from the active project.
    pub(crate) fn remove_triangulation(&mut self, id: TriangulationId) {
        if let Some(command) = Command::step(self.remove_triangulation_commands(id)) {
            self.execute_edit(command);
        }
    }

    /// [`Self::remove_triangulation`] as commands, for a tool that removes
    /// surfaces in the same undo step as it adds others. The editor's and
    /// dialogs' references to it are dropped now.
    pub(crate) fn remove_triangulation_commands(&mut self, id: TriangulationId) -> Vec<Command> {
        let Some(name) = self.triangulations.iter().find(|triangulation| triangulation.id == id).map(|tri| tri.name.clone()) else {
            return Vec::new();
        };
        self.clear_triangulation_entity_state(SceneEntityId::Triangulation(id));
        self.clear_dialog_refs_to_triangulation(id);
        self.cancel_jobs(|key| *key == crate::app::jobs::JobKey::Triangulation(id));
        if self.active_triangulation == Some(id) {
            self.active_triangulation = None;
        }
        // Rasters draped onto this surface are a property of the surface, so
        // they come back with it. The solids using it are unlinked in the
        // same step, and linked again by its undo.
        userspace_log!("{}", tr!("cmd-session-deleted-triangulation", name = name.to_string()));
        self.delete_item_commands(ItemRef::Triangulation(id))
    }

    fn clear_dialog_refs_to_triangulation(&mut self, id: TriangulationId) {
        // A picker may have been waiting for this (or another) loaded surface;
        // cancel it before changing the available target set.
        self.editor.triangulation_pick_target = None;
        self.editor.viewport_pick_hover_label = None;
        self.editor.tri_hover_handles.clear();
        if self.editor.tri_cut_poly_tri_id == Some(id) {
            self.editor.tri_cut_poly_tri_id = None;
            self.editor.tri_cut_poly_open = false;
        }
        if self.editor.tri_cut_z_tri_id == Some(id) {
            self.editor.tri_cut_z_tri_id = None;
            self.editor.tri_cut_z_open = false;
        }
        if self.editor.tri_cut_surface_target_id == Some(id) || self.editor.tri_cut_surface_reference_id == Some(id) {
            self.editor.tri_cut_surface_target_id = None;
            self.editor.tri_cut_surface_reference_id = None;
            self.editor.tri_cut_surface_open = false;
        }
        if self.editor.tri_cut_to_seam.contains(&Some(id)) {
            self.editor.tri_cut_to_seam = [None; 2];
            self.editor.tri_cut_to_open = false;
        }
        if self.editor.tri_cut_pitshell_topology_id == Some(id) || self.editor.tri_cut_pitshell_pitshell_id == Some(id) {
            self.editor.tri_cut_pitshell_topology_id = None;
            self.editor.tri_cut_pitshell_pitshell_id = None;
            self.editor.tri_cut_pitshell_open = false;
        }
        if self.editor.tri_include_solid_topology_id == Some(id) || self.editor.tri_include_solid_shape_id == Some(id) {
            self.editor.tri_include_solid_topology_id = None;
            self.editor.tri_include_solid_shape_id = None;
            self.editor.tri_include_solid_open = false;
        }
        if self.editor.tri_difference_upper_id == Some(id) || self.editor.tri_difference_lower_id == Some(id) {
            self.editor.tri_difference_upper_id = None;
            self.editor.tri_difference_lower_id = None;
            self.editor.tri_difference_open = false;
        }
        if self.editor.tri_merge_first_id == Some(id) || self.editor.tri_merge_second_id == Some(id) {
            self.editor.tri_merge_first_id = None;
            self.editor.tri_merge_second_id = None;
            self.editor.tri_merge_open = false;
        }
        if self.editor.tri_smooth_surface_id == Some(id) {
            self.editor.tri_smooth_surface_id = None;
            self.editor.tri_smooth_open = false;
        }
        if self.editor.tri_clean_surface_id == Some(id) {
            self.editor.tri_clean_surface_id = None;
            self.editor.tri_clean_open = false;
        }
        if self.editor.tri_contour_tri_id == Some(id) {
            self.editor.tri_contour_tri_id = None;
            self.editor.tri_contour_open = false;
        }
        if self.editor.water_dialog.surface == Some(id) {
            self.editor.water_dialog.surface = None;
        }
        if self.editor.simplify_dialog.surface == Some(id) {
            self.editor.simplify_dialog.surface = None;
        }
    }

    pub(crate) fn set_triangulation_color(&mut self, tri_id: TriangulationId, new_color: [f32; 4]) {
        let item = ItemRef::Triangulation(tri_id);
        if let Some(style) = self.item_style(item) {
            self.set_item_style(item, style.with_color(new_color));
        }
        self.log_when_gesture_ends(tr!(
            "cmd-session-set-triangulation-tri-id-color",
            tri_id = format!("{tri_id:?}"),
            color = format!("{new_color:?}")
        ));
        self.request_topology_redraw();
    }
    /// Apply the result of a background job that produces one triangulation
    /// with a single completion log line: log + insert on success, warn on
    /// failure. Shared by the backgrounded cut/create paths. `unload` names
    /// the sources the result replaces; they are unloaded only on success,
    /// once the job has finished and closing them can no longer cancel it,
    /// and in the same undo step as the result, so one undo brings them back.
    pub(crate) fn apply_generated_triangulation_job(&mut self, result: Result<crate::model::triangulation::GeneratedTriangulationLog>, unload: &[TriangulationId]) {
        match result {
            Ok(log) => {
                userspace_log!("{}", log.message);
                let unload = self.unload_triangulation_commands(unload);
                self.add_generated_triangulations(vec![new_triangulation(log.generated, SectionKind::natural_for(MemberKind::Triangulation))], unload, true);
            }
            Err(err) => {
                let message = format!("{err:#}");
                userspace_warn!("{}", tr!("cmd-session-triangulation-failed", message = message.to_string()));
            }
        }
    }

    /// The commands unloading each of `ids`, for a tool that hides its
    /// sources in the same undo step as what it made from them.
    pub(crate) fn unload_triangulation_commands(&mut self, ids: &[TriangulationId]) -> Vec<Command> {
        ids.iter().filter_map(|&id| self.unload_item_command(ItemRef::Triangulation(id))).collect()
    }

    /// UI-thread half of a generated-triangulation apply: add a pre-built
    /// mesh/BVH/edge bundle to the project as one undo step and select it.
    /// The heavy build (mesh assembly + BVH) is done by
    /// `build_generated_triangulation`, which can run on a worker thread.
    pub(crate) fn insert_generated_triangulation(&mut self, built: crate::model::triangulation::GeneratedTriangulation) {
        self.insert_generated_triangulation_in(built, SectionKind::natural_for(MemberKind::Triangulation));
    }

    /// The same, for a tool that knows where its surface belongs.
    ///
    /// A derived surface is born beside what it was derived from when that
    /// section can show one - see [`crate::model::SectionKind::derived_for`] -
    /// and always at the section root, never in one of its collections.
    pub(crate) fn insert_generated_triangulation_in(&mut self, built: crate::model::triangulation::GeneratedTriangulation, section: SectionKind) {
        self.add_generated_triangulations(vec![new_triangulation(built, section)], Vec::new(), true);
    }

    /// Add `surfaces` to the project as one undo step, together with `also`
    /// (applied after them; unloading the sources they were made from, say).
    /// With `select` they become the selection, and the last of them the
    /// active surface. A quality surface is never selected and is born
    /// hidden. Returns their ids, in order.
    pub(crate) fn add_generated_triangulations(&mut self, surfaces: Vec<NewTriangulation>, also: Vec<Command>, select: bool) -> Vec<TriangulationId> {
        let selectable: Vec<bool> = surfaces.iter().map(|surface| surface.built.quality.is_none()).collect();
        let any_quality = selectable.contains(&false);
        let (ids, mut commands) = self.add_triangulation_commands(surfaces);
        commands.extend(also);
        let selected: Vec<TriangulationId> = ids.iter().zip(&selectable).filter(|(_, selectable)| **selectable).map(|(&id, _)| id).collect();
        let cleared_object_selection = select && !selected.is_empty() && self.editor.selected_handles.iter().any(|handle| matches!(handle, SceneEntityId::Object(_)));
        let Some(command) = Command::step(commands) else {
            return ids;
        };
        self.execute_job_edit(command);
        if any_quality {
            // As the eye does: the draw passes go by the hidden handles.
            self.invalidate_geometry();
        }
        if select && let Some(&last) = selected.last() {
            self.active_triangulation = Some(last);
            self.editor.selected_handles.clear();
            self.editor.selected_handles.extend(selected.iter().map(|&id| SceneEntityId::Triangulation(id)));
            // The edit redrew the surfaces; the objects that were selected
            // drop their highlight only when the scene is rebuilt.
            if cleared_object_selection {
                self.invalidate_geometry();
            }
        }
        ids
    }

    /// One [`Command::AddItem`] for each of `surfaces`, appending them to the
    /// project in order, with their ids. Each gets a new id and a name no
    /// other surface has, these included; each creation is logged here.
    pub(crate) fn add_triangulation_commands(&mut self, surfaces: Vec<NewTriangulation>) -> (Vec<TriangulationId>, Vec<Command>) {
        let first_index = self.triangulations.len();
        let mut ids = Vec::with_capacity(surfaces.len());
        let mut names: Vec<String> = Vec::with_capacity(surfaces.len());
        let mut commands = Vec::with_capacity(surfaces.len());
        for NewTriangulation { built, state, color } in surfaces {
            let crate::model::triangulation::GeneratedTriangulation {
                name,
                mesh,
                spatial,
                edges,
                surface_face_order,
                surface_type,
                quality,
            } = built;
            let state = quality_insert(state, quality.as_ref());
            let id = TriangulationId(self.next_triangulation_id);
            self.next_triangulation_id += 1;
            let name = crate::model::project::unique_item_name(
                name,
                self.triangulations
                    .iter()
                    .filter(|item| item.state.is_working())
                    .map(|item| item.name.as_str())
                    .chain(names.iter().map(String::as_str)),
            );
            userspace_log!(
                "{}",
                tr!(
                    "cmd-session-created-triangulation",
                    name = name.to_string(),
                    vertex_count = mesh.vertex_count().to_string(),
                    face_count = mesh.face_count().to_string(),
                    surface_type = format!("{surface_type:?}")
                )
            );
            if let Some(quality) = &quality {
                userspace_log!("{}", tr!("cmd-session-quality-surface-hidden", name = name.clone(), quality = quality.label()));
            }
            commands.push(Command::AddItem {
                item: ItemRef::Triangulation(id),
                index: first_index + ids.len(),
                added: Some(OpenItem::Triangulation(Box::new(OpenTriangulation {
                    id,
                    state,
                    name: name.clone(),
                    geometry: crate::model::triangulation::GeometryVersion::mint(),
                    mesh,
                    spatial,
                    edges: edges.into(),
                    surface_face_order,
                    color,
                    line_color: [0.05, 0.08, 0.10, 1.0],
                    line_weight: Some(1.0),
                    raster_texture: None,
                    raster_opacity: 1.0,
                    flitch_style: None,
                    cull_back_faces: false,
                    always_show_edges: false,
                    depth_shade: None,
                    pattern_from: None,
                    prismoid_grid: None,
                    quality,
                }))),
            });
            names.push(name);
            ids.push(id);
        }
        (ids, commands)
    }
}

/// A generated surface on its way into the project, with where it goes and
/// its colour.
pub(crate) struct NewTriangulation {
    pub(crate) built: crate::model::triangulation::GeneratedTriangulation,
    pub(crate) state: crate::model::project::ProjectItemState,
    pub(crate) color: [f32; 4],
}

/// `built` at the root of `section`, in the default colour.
pub(crate) fn new_triangulation(built: crate::model::triangulation::GeneratedTriangulation, section: SectionKind) -> NewTriangulation {
    NewTriangulation {
        built,
        state: crate::model::project::ProjectItemState::dirty(MemberKind::Triangulation, None).with_section(section),
        color: DEFAULT_TRIANGULATION_COLOR,
    }
}

impl<'a> App<'a> {
    /// The command putting freshly generated geometry into triangulation `id`
    /// in place of what it held, keeping its id, name, colour, style and
    /// visibility - for a tool that regenerates the same item (an
    /// optimization rerun's shells). `None` when there is no such surface.
    pub(crate) fn replace_triangulation_command(&self, id: TriangulationId, built: crate::model::triangulation::GeneratedTriangulation) -> Option<Command> {
        let mut item = self.triangulations.iter().find(|item| item.id == id)?.clone();
        userspace_log!(
            "{}",
            tr!(
                "cmd-session-updated-triangulation",
                name = item.name.clone(),
                face_count = built.mesh.face_count().to_string()
            )
        );
        item.geometry = crate::model::triangulation::GeometryVersion::mint();
        item.mesh = built.mesh;
        item.spatial = built.spatial;
        item.edges = built.edges.into();
        item.surface_face_order = built.surface_face_order;
        item.raster_texture = None;
        // Whatever backed the old geometry (the archive, or a temporary file
        // after eviction) no longer matches it.
        item.state.deferred = None;
        item.state.payload_source = None;
        Some(Command::ReplaceItem {
            item: ItemRef::Triangulation(id),
            other: Some(OpenItem::Triangulation(Box::new(item))),
        })
    }
}

/// A quality surface's state: hidden, as its height is not an RL.
fn quality_insert(mut state: crate::model::project::ProjectItemState, quality: Option<&crate::model::triangulation::QualityMark>) -> crate::model::project::ProjectItemState {
    if quality.is_some() {
        state.hidden = true;
    }
    state
}

/// Refuse a quality surface where a tool takes RLs.
pub(crate) fn refuse_quality(name: &str, quality: Option<&crate::model::triangulation::QualityMark>) -> Result<()> {
    if let Some(quality) = quality {
        anyhow::bail!("{}", tr!("cmd-session-quality-surface", name = name.to_owned(), quality = quality.label()));
    }
    Ok(())
}

/// The mark a surface made from two others carries: the first's, when both
/// are heights or both one quality in one unit; refused when they differ. A
/// blank unit is not known, so it agrees with any, and the unit given is kept.
pub(crate) fn shared_quality(
    (first, first_mark): (&str, Option<&crate::model::triangulation::QualityMark>),
    (second, second_mark): (&str, Option<&crate::model::triangulation::QualityMark>),
) -> Result<Option<crate::model::triangulation::QualityMark>> {
    match (first_mark, second_mark) {
        (None, None) => Ok(None),
        (Some(mark), Some(other)) if mark.same_quality(other) && (mark.unit.trim() == other.unit.trim() || other.unit.trim().is_empty()) => Ok(Some(mark.clone())),
        (Some(mark), Some(other)) if mark.same_quality(other) && mark.unit.trim().is_empty() => Ok(Some(other.clone())),
        (Some(mark), _) => anyhow::bail!(
            "{}",
            tr!("cmd-session-mixed-qualities", name = first.to_owned(), quality = mark.label(), other = second.to_owned())
        ),
        (None, Some(mark)) => anyhow::bail!(
            "{}",
            tr!("cmd-session-mixed-qualities", name = second.to_owned(), quality = mark.label(), other = first.to_owned())
        ),
    }
}

/// Worker-thread half of a generated-triangulation apply: assemble the mesh,
/// build its BVH and edge list. Pure (no `App`), so it can run off the UI
/// thread; the result is handed to `insert_generated_triangulation`.
pub(crate) fn build_generated_triangulation(
    name: String,
    tri_vertices: Vec<mesh_data::Vertex>,
    tri_faces: Vec<[u32; 3]>,
    surface_type: TriSurfaceType,
    build_edges: impl FnOnce(&mesh_data::Triangulation) -> Vec<[u32; 2]>,
) -> Result<crate::model::triangulation::GeneratedTriangulation> {
    if tri_faces.is_empty() {
        anyhow::bail!(crate::i18n::tr!("err-surf-no-faces"));
    }
    let mesh = mesh_data::Triangulation::from_vertices_and_faces(tri_vertices, tri_faces)?;
    let spatial = std::sync::Arc::new(crate::model::spatial::TriangleBvh::build(&mesh));
    let edges = build_edges(&mesh);
    let surface_face_order = std::sync::Arc::new(crate::model::triangulation::spatial_surface_face_order(&mesh));
    Ok(crate::model::triangulation::GeneratedTriangulation {
        name,
        mesh: std::sync::Arc::new(mesh),
        spatial,
        edges,
        surface_face_order,
        surface_type,
        quality: None,
    })
}
