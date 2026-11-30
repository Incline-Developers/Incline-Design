use super::*;
use crate::rendering::scene::{
    build::{
        self, DocumentSceneBuildInput, DynamicSceneBuildInput, FlowSceneBuildInput, rebuild_document_scene, rebuild_dynamic_scene, rebuild_flow_scene, restyle_document_scene,
    },
    overlays::{OverlaySceneBuildInput, rebuild_editor_overlay},
};

const VOLUME_FEEDBACK_INTERVAL_FRAMES: u64 = 8;

#[allow(clippy::too_many_arguments)]
fn main_scene_cache_key(
    camera_uniform: &CameraUniform,
    editor: &EditorState,
    document: &Document,
    triangulations: &[OpenTriangulation],
    block_models: &[OpenBlockModel],
    drill_holes: &[OpenDrillHoleDataset],
    point_clouds: &[OpenPointCloud],
    rasters: &[OpenRasterTexture],
    drill_hole_content_key: u64,
) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    slice_preview::slice_preview_scene_key(editor, document, triangulations, block_models, drill_holes, point_clouds, rasters, drill_hole_content_key).hash(&mut hasher);
    EditorSceneState::of(editor).hash(&mut hasher);
    hasher.write(bytemuck::bytes_of(camera_uniform));
    hasher.finish()
}

/// The editor state a cached scene image is only valid for.
///
/// Most editor state reaches the renderer by being pushed: hiding an object,
/// changing a selection and the other ~90 callers of `App::invalidate_geometry`
/// all mark the scene dirty, and the cache is rebuilt on the next frame. What
/// cannot work that way is state [`Graphics::render_scene_pass`] reads for
/// itself at draw time - the renderer decides from `editor` how to draw, so
/// nothing upstream knows the scene changed. **Every such read belongs in this
/// struct**, which is the whole of the scene pass's editor dependency.
///
/// Arming Tie Holes is the case that proved it: it lifts drill traces above the
/// topology and draws the surface connectors purely by being armed, and while
/// it was missing here the switch showed nothing until the camera next moved.
#[derive(Hash)]
struct EditorSceneState {
    /// Bit pattern: the level the design plane and z-cut draw at.
    z_level: u64,
    show_xy_grid: bool,
    slice_grid_enabled: bool,
    section_grid_style: crate::ui::state::SectionGridStyle,
    xy_grid_style: crate::ui::state::PlanGridStyle,
    fly_mode_enabled: bool,
    /// Tie Holes draws drill traces without the depth test (`draw_drill_holes`).
    tying_holes: bool,
    /// Drill & Blast alone draws the surface tie-in connectors.
    shows_tie_ins: bool,
    /// Cinematic view changes what the scene pass draws and what happens to
    /// the image afterwards, so a cached frame from the other mode is wrong.
    cinematic_enabled: bool,
    /// Survey draws classified point clouds in their class colours, which
    /// `PointCloudGpuCache::sync` resolves from the editor at draw time.
    colors_points_by_classification: bool,
    /// The chunk-bounds outline is rebuilt by the scene pass, so switching
    /// either chunk-debug view on has to force one.
    debug_surface_chunks: bool,
    debug_point_cloud_chunks: bool,
    /// The model envelope's outline is rebuilt by the scene pass too.
    model_envelope: Option<[u64; 7]>,
    /// The revision of the picked prismoids' outline, which the scene pass
    /// rebuilds; only in Geology, where it is drawn.
    cell_selection: Option<u64>,
    /// The key of the outline round the prismoids masked by hand, rebuilt by
    /// the scene pass as well.
    masked_cell_outline: Option<u64>,
}

impl EditorSceneState {
    fn of(editor: &EditorState) -> Self {
        Self {
            z_level: editor.z_level.to_bits(),
            show_xy_grid: editor.show_xy_grid,
            slice_grid_enabled: editor.slice_grid_enabled,
            section_grid_style: editor.section_grid_style,
            xy_grid_style: editor.xy_grid_style,
            fly_mode_enabled: editor.fly_mode_enabled,
            tying_holes: editor.tying_holes(),
            shows_tie_ins: editor.shows_tie_ins(),
            cinematic_enabled: editor.cinematic_enabled,
            colors_points_by_classification: editor.colors_points_by_classification(),
            debug_surface_chunks: editor.debug_surface_chunks,
            debug_point_cloud_chunks: editor.debug_point_cloud_chunks,
            model_envelope: passes::shown_model_envelope(editor).map(|envelope| envelope.bits()),
            cell_selection: editor
                .cell_selection
                .as_ref()
                .filter(|_| editor.active_workspace == crate::ui::state::Workspace::Geology)
                .map(|selection| selection.revision),
            masked_cell_outline: editor.masked_cell_outline.as_ref().map(|(key, _)| *key),
        }
    }
}

fn scene_cache_needs_render(cached_key: Option<u64>, next_key: u64, content_changed: bool, gpu_work_pending: bool) -> bool {
    cached_key != Some(next_key) || content_changed || gpu_work_pending
}

pub(crate) struct RenderInput<'frame> {
    pub(crate) editor: &'frame mut EditorState,
    pub(crate) document: &'frame mut Document,
    pub(crate) triangulations: &'frame [OpenTriangulation],
    pub(crate) block_models: &'frame [OpenBlockModel],
    pub(crate) drill_holes: &'frame [OpenDrillHoleDataset],
    /// Read by the borehole inspector's log, beside the inspected hole.
    pub(crate) well_logs: &'frame crate::model::geophysics::GeophysicsSession,
    pub(crate) point_clouds: &'frame [OpenPointCloud],
    pub(crate) rasters: &'frame [OpenRasterTexture],
    /// The Solids Setup page's inspection mesh, when one is being shown. It
    /// is not a project item, so it reaches the renderer beside the project's
    /// own triangulations rather than among them.
    /// The Solids Setup page's inspection meshes: the solid as one, or one
    /// closed mesh per flitch once it has a benching plan.
    pub(crate) solid_preview: &'frame [OpenTriangulation],
    /// An unloaded item read in for the explorer's hover card alone:
    /// uploaded beside the project's, and drawn only on the card.
    pub(crate) item_preview: Option<&'frame crate::model::OpenItem>,
    /// Surfaces to keep on the GPU though not drawn; see `TriangulationGpuCache::sync`.
    pub(crate) retained_surfaces: &'frame std::collections::HashSet<crate::model::triangulation::TriangulationId>,
    pub(crate) project: &'frame UiProjectView,
}

impl<'a> Graphics<'a> {
    pub(crate) fn render(&mut self, input: RenderInput<'_>) -> Result<UiFrameOutput, RenderSurfaceError> {
        let RenderInput {
            editor,
            document,
            triangulations,
            block_models,
            drill_holes,
            well_logs,
            point_clouds,
            rasters,
            solid_preview,
            item_preview,
            retained_surfaces,
            project,
        } = input;
        // Acquire before any queue writes: a hidden/unavailable surface can fail
        // indefinitely, and write_buffer staging allocations live until submit.
        // Only a renderer with a window draws frames; one without draws
        // only offscreen (`render_view`).
        let (Some(surface), Some(window)) = (self.surface.as_ref(), self.window.clone()) else {
            return Err(RenderSurfaceError::Lost);
        };
        let output = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(output) | wgpu::CurrentSurfaceTexture::Suboptimal(output) => output,
            wgpu::CurrentSurfaceTexture::Timeout => return Err(RenderSurfaceError::Timeout),
            wgpu::CurrentSurfaceTexture::Occluded => return Err(RenderSurfaceError::Occluded),
            wgpu::CurrentSurfaceTexture::Outdated => return Err(RenderSurfaceError::Outdated),
            wgpu::CurrentSurfaceTexture::Lost => return Err(RenderSurfaceError::Lost),
            wgpu::CurrentSurfaceTexture::Validation => return Err(RenderSurfaceError::Validation),
        };
        // Only scene content forces the cached scene to be re-rendered. The
        // editor overlay is drawn over the cache every frame by
        // `render_editor_overlay_pass`, so `overlay_dirty` deliberately does
        // not appear here - that is what keeps a cursor-following tool preview
        // off the critical path of a full scene render.
        // The inspector can be opened before the main viewport has ever fitted
        // the imported mine coordinates, leaving GPU coordinates at mine
        // magnitudes. Rebase towards the solid, but only once it is genuinely
        // far away, and snap to a coarse grid: the preview's bounds follow the
        // View selection, and an origin that tracked them exactly would clear
        // every GPU cache each time a bench was ticked.
        if !solid_preview.is_empty() {
            const REBASE_DISTANCE: f64 = 4096.0;
            const REBASE_GRID: f64 = 1024.0;
            let (center, _) = super::solid_preview::mesh_framing(solid_preview);
            let origin = (center / REBASE_GRID).round() * REBASE_GRID;
            if (center - self.scene_origin).abs().max_element() > REBASE_DISTANCE && self.scene_origin != origin {
                self.scene_origin = origin;
                self.triangulation_gpu.clear();
                self.block_model_gpu.clear();
                self.drill_hole_gpu.clear();
                self.geometry_dirty = true;
                self.scene_cache_key = None;
                self.solid_preview_key = None;
            }
        } else {
            // The preview places the origin by its own rule while it shows;
            // following the view as well could leave the two trading it.
            self.keep_scene_origin_near_view();
        }
        self.set_raster_footprints(rasters, &editor.hidden_handles);
        self.fit_camera(editor, document, triangulations, block_models, drill_holes, point_clouds);

        // The UI is laid out before the scene is drawn, so the scene fills the
        // rect this frame's panels leave (see `Gui::layout`). What the UI reads
        // of the view (labels, pins, icons and markers on the scene) is
        // projected first, through the camera as fitted to the rect the last
        // frame left; only a frame whose panels move it sees those a frame
        // late.
        let scale_factor = self.scale_factor() as f32;
        self.update_tool_projections(editor, document, drill_holes);
        // Animate's machines: each drawn as its model where it is close
        // enough to read, and otherwise as an icon the UI paints, held on the
        // block or blast it works.
        let (near_machines, icons, labels) = if editor.is_schedule_animation() {
            self.split_machines(&editor.animation_machines, scale_factor)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        editor.animation_machine_icons = icons;
        editor.animation_machine_labels = labels;
        let orbit_marker_screen = self.orbit_marker_screen_pos();
        let rotation_centre_screen = editor.rotation_centre.and_then(|centre| self.rotation_centre_screen_pos(centre));
        let camera_active = self.is_camera_active();
        let camera_forward = self.camera.forward();
        let camera_up = self.camera.up();
        let world_per_physical_pixel = (!self.projection.is_perspective()).then(|| 2.0 * self.projection.zoom / f64::from(self.viewport_rect.height.max(1)));
        let Some(gui) = self.gui.as_mut() else {
            return Err(RenderSurfaceError::Lost);
        };
        let (ui_output, ui_paint) = gui.layout(
            &window,
            editor,
            document,
            project,
            block_models,
            drill_holes,
            well_logs,
            [self.size.width, self.size.height],
            orbit_marker_screen,
            rotation_centre_screen,
            camera_active,
            [camera_forward.x as f32, camera_forward.y as f32, camera_forward.z as f32],
            [camera_up.x as f32, camera_up.y as f32, camera_up.z as f32],
            world_per_physical_pixel,
        );
        let canvas = ui_output.canvas_rect;
        if canvas.width != 0 && canvas.height != 0 && canvas != self.viewport_rect {
            self.apply_canvas_rect(canvas);
            self.fit_camera(editor, document, triangulations, block_models, drill_holes, point_clouds);
        }
        if ui_output.geometry_dirty {
            self.invalidate_geometry();
        }
        let mut scene_content_changed = self.geometry_dirty;
        self.write_grid_uniforms(editor);
        // Advance non-blocking volume-usage readbacks. Their callbacks only
        // send a small bitset through a channel; residency changes are applied
        // later by the normal streaming pass.
        if self.block_model_gpu.has_pending_feedback() {
            let _ = self.device.poll(wgpu::PollType::Poll);
            self.block_model_gpu.poll_volume_feedback();
        }
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.config.format.add_srgb_suffix()),
            ..Default::default()
        });
        // Non-sRGB view of the same texture for the egui pass; egui applies
        // gamma itself, so it wants raw byte writes (see `Gui::new`).
        let gui_view = output.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.config.format.remove_srgb_suffix()),
            ..Default::default()
        });
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Render Encoder") });

        // The card's item goes up to the GPU with the project's (a surface
        // with the Setup page's meshes, which are not project items either),
        // and is drawn only on the card: the scene's own pass below is given
        // the project's lists without it.
        let preview_lists = super::explorer_preview::PreviewLists::of(item_preview);
        // The card's cloud has to be on the GPU though the main view may not
        // be looking at it: its own copy, or the project's.
        self.point_cloud_gpu
            .set_preview_cloud(preview_lists.point_clouds.first().map(|cloud| cloud.id).or(match editor.explorer_preview.subject {
                Some(crate::ui::state::PreviewSubject::Item(crate::model::ItemRef::PointCloud(id))) => Some(id),
                _ => None,
            }));
        let mut with_preview = super::explorer_preview::WithPreview::default();
        let synced = with_preview.lists(&preview_lists, solid_preview, block_models, drill_holes, point_clouds);
        let (synced_content, gpu_work_was_pending) = self.sync_scene_content(
            &mut encoder,
            SceneContent {
                editor,
                document,
                triangulations,
                block_models: synced.block_models,
                drill_holes: synced.drill_holes,
                point_clouds: synced.point_clouds,
                rasters,
                solid_preview: synced.surfaces,
                retained_surfaces,
            },
            scale_factor,
        );
        scene_content_changed |= synced_content;
        let section_cuts = self.section_slab().is_some_and(|slab| slab.outlines);
        self.triangulation_gpu
            .sync_section_cuts(&self.device, &mut encoder, section_cuts, &self.section_cut_bind_group_layout);

        // Per-frame pass for the live drawing tools; the static scene above no
        // longer rebuilds while they run. Rebuilt while a tool is active and
        // once more after it deactivates (to clear the buffers).
        let dynamic_active = editor.pit_design.is_some();
        if dynamic_active || !self.dynamic_strokes.is_empty() {
            rebuild_dynamic_scene(DynamicSceneBuildInput {
                editor,
                dynamic_strokes: &mut self.dynamic_strokes,
                scene_origin: self.scene_origin,
                scale_factor,
            });
            Self::upload_instance_stream(
                &self.device,
                &self.queue,
                &mut self.dynamic_stroke_gpu,
                &mut self.dynamic_stroke_capacity,
                &mut self.dynamic_strokes,
                "Dynamic Scene Stroke Buffer",
            );
        }

        // Animate's haul flows move every frame while shown, and clear once
        // when they stop.
        // Drill and blast's blasts are drawn with them, at the shown hour.
        let time_s = self.flow_clock.elapsed().as_secs_f64();
        self.upload_flow_scene(editor, scale_factor, time_s);

        // The machines drawn as models, split from the icons above. Uploaded
        // when they move, not every frame.
        let near = near_machines;
        if !near.is_empty() && self.machines.is_none() {
            self.machines = Some(crate::rendering::machines::MachineGpu::new(&self.device).map_err(|error| {
                crate::userspace_error!("{error:#}");
            }));
        }
        if let Some(Ok(machines)) = &mut self.machines {
            machines.place(&self.device, &self.queue, &near, self.scene_origin);
        }

        // A rain simulation's water: uploaded when the instants it lies
        // between change. It ripples and runs only while its timeline plays,
        // and stands still with it.
        self.water.show(&self.device, &self.queue, editor.water.mesh.as_deref().filter(|_| editor.is_water_run()));
        let water_running = !self.water.is_empty() && editor.water.playing;
        if water_running {
            self.water_clock_s += (time_s - self.water_clock_last_s.unwrap_or(time_s)).clamp(0.0, 0.1);
            self.request_redraw();
        }
        self.water_clock_last_s = water_running.then_some(time_s);
        if !self.water.is_empty() {
            self.water
                .set_frame(&self.queue, self.scene_origin, self.water_clock_s, editor.water.blend, editor.water.raining);
        }

        let measurement_state = (
            matches!(
                editor.active_tool,
                crate::ui::state::ActiveTool::MeasureDistance | crate::ui::state::ActiveTool::MeasureBatterAngle
            ),
            editor.measurement_start,
            editor.measurement_end,
            editor.batter_angle_points.clone(),
            // A workspace switch puts the hovered segment's highlight down.
            editor.reads_segment_hover(),
        );
        if measurement_state != self.cached_measurement_state {
            self.cached_measurement_state = measurement_state;
            self.overlay_dirty = true;
        }
        if editor.poly_finish_dialog != self.cached_poly_finish_dialog {
            self.cached_poly_finish_dialog = editor.poly_finish_dialog;
            self.overlay_dirty = true;
        }
        let thin_preview = editor.thin_strings_dialog.as_ref().map(|dialog| dialog.preview_generation);
        if thin_preview != self.cached_thin_preview {
            self.cached_thin_preview = thin_preview;
            self.overlay_dirty = true;
        }

        if self.section_surface.refresh(self.scene_origin, scale_factor) {
            Self::upload_instance_stream(
                &self.device,
                &self.queue,
                &mut self.section_surface_gpu,
                &mut self.section_surface_capacity,
                self.section_surface.strokes_mut(),
                "Section Surface Line Buffer",
            );
        }
        if self.section_cells.refresh(self.scene_origin, self.camera.forward()) && !self.section_cells.indices().is_empty() {
            let (vertices, indices) = (self.section_cells.vertices(), self.section_cells.indices());
            Self::ensure_stream_capacity(
                &self.device,
                &mut self.section_cell_vertex_gpu,
                &mut self.section_cell_vertex_capacity,
                vertices.len(),
                size_of::<Vertex>(),
                wgpu::BufferUsages::VERTEX,
                "Section Cell Vertex Buffer",
            );
            Self::ensure_stream_capacity(
                &self.device,
                &mut self.section_cell_index_gpu,
                &mut self.section_cell_index_capacity,
                indices.len(),
                size_of::<u32>(),
                wgpu::BufferUsages::INDEX,
                "Section Cell Index Buffer",
            );
            self.queue.write_buffer(&self.section_cell_vertex_gpu, 0, bytemuck::cast_slice(vertices));
            self.queue.write_buffer(&self.section_cell_index_gpu, 0, bytemuck::cast_slice(indices));
        }

        if self.overlay_dirty {
            let overlay_vp = self.view_proj();
            let overlay_screen = self.screen_size();
            rebuild_editor_overlay(OverlaySceneBuildInput {
                editor,
                document,
                overlay_strokes: &mut self.overlay_strokes,
                view_proj: overlay_vp,
                screen_size: overlay_screen,
                scene_origin: self.scene_origin,
                scale_factor,
            });

            Self::upload_instance_stream(
                &self.device,
                &self.queue,
                &mut self.overlay_stroke_gpu,
                &mut self.overlay_stroke_capacity,
                &mut self.overlay_strokes,
                "Editor Overlay Stroke Buffer",
            );
            self.overlay_dirty = false;
        }

        let primary_frustum = frustum::Frustum::from_view_proj(glam::Mat4::from_cols_array_2d(&self.camera_uniform.view_proj));
        let scene_key = main_scene_cache_key(
            &self.camera_uniform,
            editor,
            document,
            triangulations,
            block_models,
            drill_holes,
            point_clouds,
            rasters,
            self.drill_hole_gpu.content_key(),
        );
        let gpu_work_pending = gpu_work_was_pending
            || self.point_cloud_gpu.has_pending_uploads()
            || self.block_model_gpu.has_pending_builds()
            || self.block_model_gpu.has_visible_pending_streaming(&primary_frustum, &editor.hidden_handles);
        let render_scene = !editor.is_planning_setup() && scene_cache_needs_render(self.scene_cache_key, scene_key, scene_content_changed, gpu_work_pending);
        let sample_volume_feedback = render_scene && self.frame_index.is_multiple_of(VOLUME_FEEDBACK_INTERVAL_FRAMES);
        if sample_volume_feedback {
            let phase = (self.frame_index / VOLUME_FEEDBACK_INTERVAL_FRAMES) % 64;
            self.block_model_gpu
                .clear_visible_volume_feedback(&self.queue, &mut encoder, phase as u32, &primary_frustum, &editor.hidden_handles);
        }

        // The scene renders into its own cache texture and is reused for as
        // long as its key holds; the overlay pass then puts this frame's
        // editor content over it and resolves the result to the surface. On a
        // cache hit that is the whole of the scene's cost.
        // Cinematic view renders its lit scene into targets of its own and
        // puts the finished image into the cache instead, so everything
        // downstream - the overlay pass, the cache hit next frame - is
        // unchanged. Never set in the browser build, where it does not exist.
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut cinematic_post_ran = false;
        if render_scene {
            #[cfg(not(target_arch = "wasm32"))]
            if editor.cinematic_enabled {
                // The light is fitted to the scene's extent, which in every
                // other view is only computed when something needs it.
                self.refresh_scene_bounds(document, triangulations, block_models, drill_holes, point_clouds, &editor.hidden_handles);
                cinematic_post_ran = self.render_cinematic_scene(&mut encoder, editor, triangulations, block_models, drill_holes, point_clouds, rasters);
            }
            if !cinematic_post_ran {
                let cache_view = self.scene_cache.view.clone();
                self.render_scene_pass(
                    &mut encoder,
                    &cache_view,
                    self.viewport_rect,
                    editor,
                    triangulations,
                    block_models,
                    drill_holes,
                    point_clouds,
                    rasters,
                    true,
                );
            }
            self.scene_cache_key = Some(scene_key);
        }
        if !editor.is_planning_setup() {
            // The overlay pass draws over whatever the multisample target holds.
            // After an ordinary scene pass that is the scene itself; after a
            // cinematic one it is the *ungraded* scene, because the graded image
            // went to the cache - so restore from the cache exactly as a frame
            // that skipped the scene pass would.
            self.render_editor_overlay_pass(&mut encoder, &view, self.viewport_rect, editor, !render_scene || cinematic_post_ran);
        } else {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Planning setup background"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }

        // One-shot viewport export: re-render the scene (without the egui
        // chrome) into an offscreen texture and queue a readback on this
        // frame's encoder; the PNG is written after submit below.
        let pending_screenshot = self
            .pending_screenshot
            .take()
            .map(|path| self.encode_screenshot_capture(&mut encoder, editor, triangulations, block_models, drill_holes, point_clouds, rasters, path));

        // Render the in-viewport plan preview through the same shaded scene
        // pass as the main and detached viewports. The egui panel samples this
        // offscreen texture below.
        self.render_embedded_slice_preview(document, triangulations, block_models, drill_holes, point_clouds, rasters, editor);
        self.render_solid_preview(
            solid_preview,
            super::solid_preview::SolidPreviewScene {
                document,
                triangulations,
                block_models,
                drill_holes,
                point_clouds,
                rasters,
            },
            editor,
        );
        self.render_explorer_preview(
            editor,
            super::explorer_preview::PreviewItems {
                triangulations,
                block_models,
                drill_holes,
                point_clouds,
                preview: preview_lists,
            },
        );

        // The UI, over the scene: laid out before it, at the top of the frame.
        if let Some(gui) = self.gui.as_mut() {
            gui.paint(&self.device, &self.queue, &mut encoder, &gui_view, ui_paint);
        }
        // Keep the startup view framed on the window the splash is centred
        // on, until the splash goes - see `track_startup_view_framing`.
        self.track_startup_view_framing(project.needs_startup_dialog);
        // Keep redrawing through the interaction cooldown so the volume
        // raycaster's reduced-quality frames are always followed by a
        // full-quality one once the camera settles / resizing stops.
        if self.interaction_active() {
            self.request_redraw();
        }
        // Continue draining the bounded point-cloud upload queue without
        // treating background upload progress as camera interaction.
        if self.point_cloud_gpu.has_pending_uploads()
            || self.block_model_gpu.has_pending_builds()
            || self.block_model_gpu.has_pending_feedback()
            || self.block_model_gpu.has_visible_pending_streaming(&primary_frustum, &editor.hidden_handles)
        {
            self.request_redraw();
        }

        // Last, over the UI too: see `window_corners`.
        if let Some(corners) = &self.window_corners {
            corners.draw(&self.queue, &mut encoder, &gui_view, [self.size.width, self.size.height]);
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        if sample_volume_feedback
            && self
                .block_model_gpu
                .schedule_visible_volume_feedback(&self.device, &self.queue, &primary_frustum, &editor.hidden_handles)
        {
            self.request_redraw();
        }
        self.queue.present(output);
        if let Some(capture) = pending_screenshot {
            self.finish_screenshot_capture(capture);
        }
        self.frame_index = self.frame_index.wrapping_add(1);
        self.release_retired_attachments();

        Ok(ui_output)
    }
}

/// What the scene is drawn from, for [`Graphics::sync_scene_content`].
#[derive(Clone, Copy)]
pub(crate) struct SceneContent<'frame> {
    pub(crate) editor: &'frame EditorState,
    pub(crate) document: &'frame Document,
    pub(crate) triangulations: &'frame [OpenTriangulation],
    pub(crate) block_models: &'frame [OpenBlockModel],
    pub(crate) drill_holes: &'frame [OpenDrillHoleDataset],
    pub(crate) point_clouds: &'frame [OpenPointCloud],
    pub(crate) rasters: &'frame [OpenRasterTexture],
    pub(crate) solid_preview: &'frame [OpenTriangulation],
    pub(crate) retained_surfaces: &'frame std::collections::HashSet<crate::model::triangulation::TriangulationId>,
}

impl Graphics<'_> {
    /// Write the plan and section grids' uniforms for the camera as it now
    /// stands.
    pub(super) fn write_grid_uniforms(&self, editor: &EditorState) {
        let grid_uniform = GridUniform::new(
            self.scene_origin,
            editor.renderer_background_color,
            &self.camera,
            &self.projection,
            self.vertical_exaggeration,
            f64::from(self.screen_size().1),
            &editor.xy_grid_style,
            self.scale_factor(),
        );
        self.queue.write_buffer(&self.grid_buffer, 0, bytemuck::bytes_of(&grid_uniform));
        if editor.slice_grid_enabled
            && let Some((axis, axis_spacing, elevation_spacing)) = self.section_grid_spacing(editor.section_grid_style.level_spacing)
        {
            let section_grid_uniform = SectionGridUniform::new(
                self.scene_origin,
                editor.renderer_background_color,
                axis,
                axis_spacing,
                elevation_spacing,
                &editor.section_grid_style,
                self.scale_factor(),
            );
            self.queue.write_buffer(&self.section_grid_buffer, 0, bytemuck::bytes_of(&section_grid_uniform));
        }
    }

    /// Bring what is on the GPU up to date with the project: surfaces, block
    /// models, drillholes, point clouds (at the detail the current camera
    /// asks for), rasters and the design objects, styled for the selection.
    /// Shared by the window's frame and the assistant's view, which draws
    /// without one. Returns whether the scene's content changed, and whether
    /// GPU work was already under way before this.
    pub(super) fn sync_scene_content(&mut self, encoder: &mut wgpu::CommandEncoder, content: SceneContent<'_>, scale_factor: f32) -> (bool, bool) {
        let SceneContent {
            editor,
            document,
            triangulations,
            block_models,
            drill_holes,
            point_clouds,
            rasters,
            solid_preview,
            retained_surfaces,
        } = content;
        let mut scene_content_changed = self.geometry_dirty;
        let gpu_work_was_pending = self.point_cloud_gpu.has_pending_uploads() || self.block_model_gpu.has_pending_builds();
        self.raster_gpu
            .sync(&self.device, &self.queue, self.scene_origin, rasters, &self.raster_surface_bind_group_layout);
        // A section builds a cut texture for every mesh in the cache, so while
        // one is up only what is drawn stays.
        let no_surfaces = std::collections::HashSet::new();
        let retained = if self.section_slab().is_some() { &no_surfaces } else { retained_surfaces };
        self.triangulation_gpu.sync(
            &self.device,
            &self.queue,
            self.scene_origin,
            scale_factor,
            triangulations,
            solid_preview,
            retained,
            rasters,
            editor,
            &self.surface_style_bind_group_layout,
            &self.surface_chunk_bind_group_layout,
            &self.edge_style_bind_group_layout,
        );
        self.block_model_gpu.sync(
            &self.device,
            &self.queue,
            self.scene_origin,
            scale_factor,
            block_models,
            editor,
            &self.surface_style_bind_group_layout,
            &self.block_model_volume_bind_group_layout,
        );
        self.drill_hole_gpu.sync(&self.device, &self.queue, self.scene_origin, drill_holes, editor);
        self.point_cloud_gpu.sync(
            &self.device,
            &self.queue,
            encoder,
            self.scene_origin,
            scale_factor,
            glam::Mat4::from_cols_array_2d(&self.camera_uniform.view_proj),
            (self.camera.position - self.scene_origin).as_vec3(),
            point_clouds,
            editor,
            &self.point_cloud_style_bind_group_layout,
        );
        self.design_point_gpu.sync(
            &self.device,
            &self.queue,
            document,
            &editor.hidden_handles,
            self.scene_origin,
            scale_factor,
            editor.show_points
                || matches!(
                    editor.active_tool,
                    crate::ui::state::ActiveTool::DeletePoints
                        | crate::ui::state::ActiveTool::EditVertex
                        | crate::ui::state::ActiveTool::InsertPoint
                        | crate::ui::state::ActiveTool::FillSegment
                ),
            self.geometry_dirty || self.cached_document_revision != document.revision(),
        );
        // Selection, hover and translucency only restyle: the shaders read
        // them from the style buffer. The key also covers hiding and
        // translucency, which change what is tessellated and what the static
        // chunks claim, so a geometry pass still runs; `document_scene_key`
        // keeps it from re-tessellating when nothing it bakes has changed.
        let render_style_key = editor.render_style_key();
        if self.cached_render_style_key != Some(render_style_key) {
            self.cached_render_style_key = Some(render_style_key);
            self.geometry_dirty = true;
            self.document_style_dirty = true;
            self.overlay_dirty = true;
        }
        let needs_geometry_rebuild = self.geometry_dirty || self.cached_document_revision != document.revision() || (self.cached_scale_factor - scale_factor).abs() > f32::EPSILON;

        if needs_geometry_rebuild {
            scene_content_changed = true;
            // Reconcile the static stroke chunks first so the stream rebuild
            // below knows which objects they own and can skip them.
            self.static_strokes
                .sync(&self.device, &self.queue, document, editor, &mut self.document_style_slots, self.scene_origin, scale_factor);
            // Most geometry passes come from editor-state invalidation with
            // the document untouched; tessellate only when an input changed.
            let scene_key = build::document_scene_key(document, editor, self.static_strokes.claimed_key(), self.scene_origin, scale_factor);
            if self.cached_document_scene_key != Some(scene_key) {
                rebuild_document_scene(DocumentSceneBuildInput {
                    editor,
                    document,
                    static_ids: self.static_strokes.claimed(),
                    fill_cache: &mut self.polyline_fill_cache,
                    text_system: &mut self.text_system,
                    slots: &mut self.document_style_slots,
                    lyon_buffer: &mut self.lyon_buffer,
                    strokes: &mut self.strokes,
                    text_vertex_buf: &mut self.text_vertex_buf,
                    text_index_buf: &mut self.text_index_buf,
                    text_draw_batches: &mut self.text_draw_batches,
                    pick_records: &mut self.pick_records,
                    text_pick_records: &mut self.text_pick_records,
                    object_ranges: &mut self.document_object_ranges,
                    scene_origin: self.scene_origin,
                    scale_factor,
                });
                self.upload_scene_stream_buffers();
                self.cached_document_scene_key = Some(scene_key);
            }
            if self.cached_document_revision != document.revision() {
                // Both slot holders have rebuilt against this document.
                self.document_style_slots.retain(document);
            }
            self.document_style_dirty = true;

            self.cached_scale_factor = scale_factor;
            self.cached_document_revision = document.revision();
            self.geometry_dirty = false;
        }

        if self.document_style_dirty {
            restyle_document_scene(
                &mut self.document_draw_batches,
                &self.document_object_ranges,
                editor,
                &self.strokes,
                &self.lyon_buffer.vertices,
                &self.lyon_buffer.indices,
            );
            let flags = self.document_style_slots.flags(editor);
            self.document_style.write(&self.device, &self.queue, &flags);
            let claimed = self.static_strokes.claimed();
            self.document_style.static_highlighted = editor
                .selected_handles
                .iter()
                .chain(&editor.tri_hover_handles)
                .filter_map(|handle| match handle {
                    SceneEntityId::Object(id) => Some(*id),
                    _ => None,
                })
                .chain(editor.tool_highlight_id)
                .any(|id| claimed.contains(&id));
            self.document_style_dirty = false;
        }

        if needs_geometry_rebuild && self.frame_index.wrapping_sub(self.last_text_cache_trim_frame) >= TEXT_CACHE_TRIM_INTERVAL_FRAMES {
            self.text_system.text_cache.trim();
            self.last_text_cache_trim_frame = self.frame_index;
        }

        (scene_content_changed, gpu_work_was_pending)
    }
}

impl Graphics<'_> {
    /// Fit the camera's depth range to what is shown (or to the section) and
    /// upload it, for the viewport as it now stands. Run again when the UI
    /// moves the viewport.
    fn fit_camera(
        &mut self,
        editor: &mut EditorState,
        document: &Document,
        triangulations: &[OpenTriangulation],
        block_models: &[OpenBlockModel],
        drill_holes: &[OpenDrillHoleDataset],
        point_clouds: &[OpenPointCloud],
    ) {
        self.haul_roads_in_bounds = editor.shows_haul_network();
        self.vertical_exaggeration = editor.vertical_exaggeration.clamp(0.1, 20.0);
        let slice_visible_half_length = slice_visible_half_length(self.projection.zoom, self.screen_size());
        if self.slice_view.is_some() {
            self.refresh_scene_bounds(document, triangulations, block_models, drill_holes, point_clouds, &editor.hidden_handles);
        }
        if let Some(slice) = self.slice_view.as_mut() {
            // Slice mode sets the clip planes itself; the scene-fitting passes below must not run.
            slice.width = editor.slice_width_input.clamp(0.1, 1.0e6);
            slice.move_speed = editor.slice_speed_input.clamp(0.0, 1.0e6);
            slice.rotate_speed = editor.slice_rotate_input.clamp(1.0, 720.0).to_radians();
            slice.set_outlines(editor.slice_outlines);
            // Camera's own depth range, not the slab (fragment shaders clip to that directly) - kept wide enough a tilted or overhead view won't clip away geometry the slab would show.
            let forward = self.camera.forward();
            let strike = DVec3::new(slice.direction.x, slice.direction.y, 0.0);
            // Scene bounds are model elevations, the slice centre a display one - stretch bounds by the vertical exaggeration before comparing.
            let origin_z = self.scene_origin.z;
            let exaggeration = self.vertical_exaggeration;
            let display_z = |z: f64| origin_z + (z - origin_z) * exaggeration;
            let bounds = self
                .cached_scene_bounds
                .map(|(min, max)| (DVec3::new(min.x, min.y, display_z(min.z)), DVec3::new(max.x, max.y, display_z(max.z))));
            self.projection
                .set_symmetric_depth_extent(slice_depth_half_extent(slice.center, strike, forward, slice.width * 0.5, bounds) + slice.view_offset.dot(forward).abs());
            editor.slice_center = [slice.center.x, slice.center.y, slice.center.z];
            editor.slice_direction = [slice.direction.x, slice.direction.y];
            editor.slice_half_length = slice_visible_half_length;
        } else {
            self.fit_depth_to_scene(document, triangulations, block_models, drill_holes, point_clouds, &editor.hidden_handles);
            self.include_tool_previews_in_depth(editor);
            self.include_blast_outlines_in_depth(editor);
            self.include_haul_blocks_in_depth(editor);
        }
        editor.debug_clip_plane_distances = Some(self.projection.clip_planes());
        // Uploaded every frame; outside a section this is `None`, which is what switches the shader clip off.
        self.upload_camera_uniform(editor.block_model_interaction_resolution_divisor);
    }
    /// Rebuild and upload Animate's haul flows and blast marks for the
    /// editor's current projections, `time_s` setting where the stripes have
    /// flowed to. Shared by the window's frame and the video export's.
    pub(super) fn upload_flow_scene(&mut self, editor: &EditorState, scale_factor: f32, time_s: f64) {
        let blasts = editor
            .is_schedule_animation()
            .then(|| editor.schedule_result.as_ref().and_then(|schedule| schedule.drill_blast.as_ref()))
            .flatten()
            .map(|result| (result, editor.schedule_animation_shown_h, editor.schedule_animation_blasts.as_slice()));
        if !editor.animation_flows.is_empty() || blasts.is_some() || !self.flow_strokes.is_empty() {
            let view_proj = self.view_proj();
            self.flow_underlay = rebuild_flow_scene(FlowSceneBuildInput {
                blasts,
                flows: &editor.animation_flows,
                flow_strokes: &mut self.flow_strokes,
                view_proj,
                scene_origin: self.scene_origin,
                scale_factor,
                time_s,
            });
            Self::upload_instance_stream(
                &self.device,
                &self.queue,
                &mut self.flow_stroke_gpu,
                &mut self.flow_stroke_capacity,
                &mut self.flow_strokes,
                "Haul Flow Stroke Buffer",
            );
        }
    }
}
