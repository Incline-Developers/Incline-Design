use crate::{
    app::App,
    i18n::tr,
    ui::state::{ActiveTool, DelayProduct, RECENT_FUNCTION_LIMIT, Workspace, note_recent},
    userspace_log, userspace_warn,
};

impl<'a> App<'a> {
    /// The toolbar's one button: release a set centre, else arm the pick (or
    /// disarm it: the toolbar toggles a tool handed twice).
    pub(crate) fn toggle_rotation_centre(&mut self) {
        if self.editor.rotation_centre.is_some() {
            self.clear_rotation_centre();
            userspace_log!("{}", tr!("cmd-view-released-centre-rotation"));
        } else if self.editor.fly_mode_enabled {
            userspace_warn!("{}", tr!("cmd-view-centre-rotation-not-available-flying"));
        } else {
            self.set_active_tool_from_toolbar(ActiveTool::PickRotationCentre);
        }
    }

    /// Geology's viewport bar switch for the borehole inspector; the panel
    /// only exists in Geology, so the key does nothing elsewhere.
    pub(crate) fn toggle_borehole_inspector(&mut self) {
        if self.editor.active_workspace == Workspace::Geology {
            self.editor.show_borehole_inspector = !self.editor.show_borehole_inspector;
            self.redraw_requested = true;
        }
    }

    /// The armed click: fix the centre where the cursor says it will land -
    /// the caught snap point when a snap mode holds one, else the closest
    /// point under the cursor - and stand the tool down.
    pub(crate) fn pick_rotation_centre_at_cursor(&mut self) {
        // The snap dot is a promise: the tool must fix the centre on the point
        // it drew, not on a second pick that lands somewhere else.
        let snapped = if self.editor.snapping_active() && self.editor.cursor_snapped {
            self.editor.cursor_world
        } else {
            None
        };
        let centre = if let Some(centre) = snapped {
            centre
        } else {
            self.refresh_snap_index();
            let drawn = crate::app::events::drawn_surfaces(
                &self.editor,
                self.showing_solid_preview(),
                crate::app::commands::prismoid_grid::with_prismoid_scene(&self.triangulations, &self.prismoid_scene),
                &self.solid_view_body,
                &self.reserves_scene,
                &self.schedule_animation,
                &self.water,
                self.solid_preview.as_ref(),
            );
            let overlay = if self.editor.is_haulage_page() { &self.haul_block_surface[..] } else { drawn.1 };
            let Some(graphics) = self.graphics.as_mut() else {
                return;
            };
            // No snap caught: one rule for every object, the closest point on
            // it to the cursor.
            let Some(centre) = graphics.pick_rotation_centre(
                drawn.0,
                overlay,
                &self.drill_holes,
                &self.editor.hidden_handles,
                &self.editor.orbit_frozen,
                &self.scene_document,
                &self.snap_index,
                self.editor.z_level,
                self.editor.xray_enabled,
            ) else {
                userspace_warn!("{}", tr!("cmd-view-no-point-under-cursor-fix"));
                return;
            };
            centre
        };
        self.editor.rotation_centre = Some(centre);
        self.editor.active_tool = ActiveTool::None;
        userspace_log!(
            "{}",
            tr!(
                "cmd-view-fixed-centre-rotation-x-y",
                x = format!("{:.3}", centre.x),
                y = format!("{:.3}", centre.y),
                z = format!("{:.3}", centre.z)
            )
        );
        self.redraw_requested = true;
    }

    /// Drop the fixed centre; plan orbits pivot on the cursor again, and the
    /// section's eye turns freely instead of about it.
    pub(crate) fn clear_rotation_centre(&mut self) {
        if self.editor.rotation_centre.take().is_some() {
            self.redraw_requested = true;
        }
    }

    pub(crate) fn set_topology_wireframes(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.editor.topology_wireframes_enabled = enabled;
        // Deliberately not persisted: this is a per-session view toggle.
        // The topology GPU cache detects the style change during the next
        // render; document geometry does not need rebuilding.
        self.redraw_requested = true;
        userspace_log!("{}", tr!("cmd-view-set-topology-wireframes-enabled", enabled = enabled.to_string()));
        Ok(())
    }

    pub(crate) fn set_topology_contours(&mut self, enabled: bool) -> anyhow::Result<()> {
        // A per-session view toggle like the wireframes, picked up by the
        // topology GPU cache's style check on the next render.
        self.editor.topology_contours_enabled = enabled;
        self.redraw_requested = true;
        userspace_log!("{}", tr!("cmd-view-set-topology-contours-enabled", enabled = enabled.to_string()));
        Ok(())
    }

    pub(crate) fn set_show_points(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.editor.show_points = enabled;
        // Deliberately not persisted: this is a per-session view toggle. The
        // dots are drawn with the lines, so the scene is drawn again.
        self.invalidate_geometry();
        self.redraw_requested = true;
        userspace_log!("{}", tr!("cmd-view-set-view-points-enabled", enabled = enabled.to_string()));
        Ok(())
    }

    /// Turn the presentation shading on or off. Like the other view switches
    /// this is per-session and unsaved; unlike them it changes what the scene
    /// pass itself draws, so the cached scene image has to be thrown away.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_cinematic_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.editor.cinematic_enabled = enabled;
        self.invalidate_geometry();
        self.redraw_requested = true;
        userspace_log!("{}", tr!("cmd-view-set-cinematic-view-enabled", enabled = enabled.to_string()));
        Ok(())
    }

    /// Show or hide the construction grid on the world XY plane.
    ///
    /// Deliberately not persisted: this is a per-session view toggle, shown
    /// again at the start of every run. Reached from the viewport bar alone -
    /// see [`Self::set_grid_shown`], which picks it or the section's RL grid.
    pub(crate) fn set_xy_grid_shown(&mut self, enabled: bool) {
        self.editor.show_xy_grid = enabled;
        self.redraw_requested = true;
        userspace_log!("{}", tr!("cmd-view-set-xy-grid-enabled", enabled = enabled.to_string()));
    }

    /// Flip one View menu switch and save it, exactly as the Interface tab
    /// would: the View menu is a shortcut to those settings, not a second
    /// place they are stored.
    pub(crate) fn toggle_view_option(&mut self, option: crate::ui::state::ViewToggle) -> anyhow::Result<()> {
        use crate::ui::state::ViewToggle;

        let value = !option.get(&self.editor);
        let mut preferences = self.editor.current_preferences();
        match option {
            ViewToggle::Console => preferences.show_console = value,
            ViewToggle::DarkMode => preferences.dark_mode = value,
        }
        self.apply_preferences(preferences)
    }

    /// Pop a panel out into a window of its own, or dock it back in the main
    /// window. The section preview's goes with the section view; the rest are
    /// saved with the preferences.
    pub(crate) fn set_panel_popped_out(&mut self, kind: crate::ui::state::PanelKind, popped_out: bool) -> anyhow::Result<()> {
        use crate::ui::state::PanelKind;

        let popped_out = popped_out && cfg!(not(target_arch = "wasm32"));
        let mut preferences = self.editor.current_preferences();
        match kind {
            PanelKind::Console => preferences.popped_out.console = popped_out,
            PanelKind::SectionPreview => {
                self.editor.slice_preview_detached = popped_out && self.editor.slice_mode_enabled;
                self.redraw_requested = true;
                return Ok(());
            }
        }
        self.redraw_requested = true;
        self.apply_preferences(preferences)
    }

    /// Switch the UI language from the status bar's picker.
    ///
    /// Routed through the preferences the same way the View menu's toggles are:
    /// the picker is a shortcut to a stored setting, not a second place it
    /// lives.
    pub(crate) fn set_language(&mut self, choice: crate::i18n::LanguageChoice) -> anyhow::Result<()> {
        let mut preferences = self.editor.current_preferences();
        preferences.language = choice;
        self.apply_preferences(preferences)
    }

    /// Change the borehole log's trace colours or scales, routed through the
    /// preferences the same way [`Self::set_language`] is.
    pub(crate) fn set_well_log_style(&mut self, style: crate::ui::widgets::log_traces::WellLogStyle) -> anyhow::Result<()> {
        let mut preferences = self.editor.current_preferences();
        preferences.well_log_style = style;
        self.apply_preferences(preferences)
    }

    pub(crate) fn apply_preferences(&mut self, mut preferences: crate::ui::state::PreferencesDraft) -> anyhow::Result<()> {
        // Clamp once, up front, so the saved config, the applied editor state
        // and the retained draft cannot diverge.
        preferences.well_log_style = preferences.well_log_style.sanitized();
        preferences.ui_size_percent = crate::app::io::finite_clamped(preferences.ui_size_percent, 50.0, 200.0, crate::app::io::default_ui_size_percent());
        preferences.snap_poll_rate = preferences.snap_poll_rate.clamp(5, 1000);
        preferences.frame_rate_cap = preferences.frame_rate_cap.clamp(20, 1000);
        preferences.resize_frame_rate_cap = preferences.resize_frame_rate_cap.clamp(20, 1000);
        preferences.block_model_interaction_resolution_divisor = preferences.block_model_interaction_resolution_divisor.clamp(1, 64);
        preferences.plan_orbit_sensitivity = crate::app::io::finite_clamped(preferences.plan_orbit_sensitivity, 0.0001, 0.02, crate::app::io::default_plan_orbit_sensitivity());
        preferences.plan_zoom_sensitivity = crate::app::io::finite_clamped(preferences.plan_zoom_sensitivity, 0.0001, 0.05, crate::app::io::default_plan_zoom_sensitivity());
        preferences.fly_field_of_view_degrees =
            crate::app::io::finite_clamped(preferences.fly_field_of_view_degrees, 20.0, 120.0, crate::app::io::default_fly_field_of_view_degrees());
        preferences.fly_mouse_look_sensitivity =
            crate::app::io::finite_clamped(preferences.fly_mouse_look_sensitivity, 0.0001, 0.02, crate::app::io::default_fly_mouse_look_sensitivity());
        preferences.fly_near_clip_limit = crate::app::io::finite_clamped(preferences.fly_near_clip_limit, 0.01, 100.0, crate::app::io::default_fly_near_clip_limit());
        preferences.fly_max_clip_span = crate::app::io::finite_clamped(preferences.fly_max_clip_span, 100.0, 1_000_000.0, crate::app::io::default_fly_max_clip_span());
        preferences.recent_functions_shown = preferences.recent_functions_shown.clamp(1, RECENT_FUNCTION_LIMIT as u32);

        // Apply to the editor before attempting to save. A save failure must
        // not leave the editor holding a stale style: a widget whose draft no
        // longer matches `self.editor.*` re-sends this command every frame,
        // so a persistent save error would otherwise repeat forever instead
        // of being reported once below.
        self.editor.well_log_style = preferences.well_log_style;
        self.editor.dark_mode = preferences.dark_mode;
        self.editor.show_console = preferences.show_console;
        self.editor.popped_out = preferences.popped_out;
        self.editor.ui_size_percent = preferences.ui_size_percent;
        self.editor.renderer_background_color = crate::ui::scene_background_color(preferences.dark_mode);
        self.editor.snap_poll_rate = preferences.snap_poll_rate;
        self.editor.vsync_enabled = preferences.vsync_enabled;
        self.editor.frame_rate_cap = preferences.frame_rate_cap;
        self.editor.resize_frame_rate_cap = preferences.resize_frame_rate_cap;
        self.editor.block_model_interaction_resolution_divisor = preferences.block_model_interaction_resolution_divisor;
        self.editor.show_block_model_boundary_highlights = preferences.show_block_model_boundary_highlights;
        self.editor.downscale_raster_previews = preferences.downscale_raster_previews;
        self.editor.debug_surface_chunks = preferences.debug_surface_chunks;
        if !preferences.debug_surface_chunks {
            self.editor.debug_surface_stats = None;
        }
        self.editor.debug_clip_planes = preferences.debug_clip_planes;
        self.editor.debug_point_cloud_chunks = preferences.debug_point_cloud_chunks;
        self.editor.plan_orbit_sensitivity = preferences.plan_orbit_sensitivity;
        self.editor.plan_zoom_sensitivity = preferences.plan_zoom_sensitivity;
        self.editor.plan_invert_vertical_look = preferences.plan_invert_vertical_look;
        self.editor.plan_invert_horizontal_look = preferences.plan_invert_horizontal_look;
        self.editor.fly_field_of_view_degrees = preferences.fly_field_of_view_degrees;
        self.editor.fly_mouse_look_sensitivity = preferences.fly_mouse_look_sensitivity;
        self.editor.fly_invert_vertical_look = preferences.fly_invert_vertical_look;
        self.editor.fly_invert_horizontal_look = preferences.fly_invert_horizontal_look;
        self.editor.fly_near_clip_limit = preferences.fly_near_clip_limit;
        self.editor.fly_max_clip_span = preferences.fly_max_clip_span;
        self.editor.recent_functions_shown = preferences.recent_functions_shown;
        // Language applies live. Nothing holds a translated string between
        // frames, so installing the bundle and asking for the redraw at the end
        // of this function is the whole switch - no restart, no font reload.
        if preferences.language != self.editor.language {
            self.editor.language = preferences.language;
            crate::i18n::select_language(preferences.language);
            // AppKit owns the menu bar's items outright, so unlike the egui
            // side nothing here re-reads translated strings each frame - the
            // whole native menu has to be rebuilt to pick up the new language.
            #[cfg(target_os = "macos")]
            crate::mac::install_menu_bar();
        }
        self.configure_graphics_camera_preferences();
        self.apply_present_mode_preference();
        self.editor.preferences_draft = Some(preferences);
        // Preferences apply live from the explorer's properties panel, so this
        // runs on every committed edit: too often for the activity console.
        log::debug!(
            "Applied preferences (dark_mode={}, snap_rate={}, fps_cap={}, debug_chunks={})",
            preferences.dark_mode,
            preferences.snap_poll_rate,
            preferences.frame_rate_cap,
            preferences.debug_surface_chunks
        );
        self.redraw_requested = true;

        // Saved last: the editor already holds the new preferences above, so
        // a failure here is reported once by the caller and does not leave
        // the draft and the editor disagreeing.
        crate::app::io::save_config(&config_from(
            &preferences,
            self.editor.delay_products.iter().map(DelayProduct::to_stored).collect(),
            self.editor.blast_library.clone(),
            self.editor.survey.definitions.clone(),
            self.editor.survey.local_system.clone(),
            self.editor.recent_functions.clone(),
            self.data_reference_paths(),
        ))?;

        Ok(())
    }

    /// Remember a menu function as just used and save the list with the rest
    /// of the config; no project is touched, so nothing turns dirty.
    pub(crate) fn note_recent_function(&mut self, row: crate::ui::elements::main_menu::MenuRow) -> anyhow::Result<()> {
        // Asked after the row's own command ran, which decided a tool's toggle.
        if !row.kept_as_recent(&self.editor, self.workspace.has_active_project()) || !note_recent(&mut self.editor.recent_functions, row) {
            return Ok(());
        }
        crate::app::io::save_config(&config_from(
            &self.editor.current_preferences(),
            self.editor.delay_products.iter().map(DelayProduct::to_stored).collect(),
            self.editor.blast_library.clone(),
            self.editor.survey.definitions.clone(),
            self.editor.survey.local_system.clone(),
            self.editor.recent_functions.clone(),
            self.data_reference_paths(),
        ))?;
        Ok(())
    }

    /// Hand the renderer the vsync preference, and read back whether this
    /// adapter can honour it.
    ///
    /// Called whenever the preference changes and once the renderer exists,
    /// since the surface is configured before any preference has been seen.
    pub(crate) fn apply_present_mode_preference(&mut self) {
        let enabled = self.editor.vsync_enabled;
        let Some(graphics) = self.graphics.as_mut() else {
            return;
        };
        let switchable = graphics.supports_vsync_off();
        graphics.set_vsync_enabled(enabled);
        self.editor.vsync_switchable = switchable;
        // A surface that cannot turn vsync off presents in step whatever the
        // stored preference says, so the cap must not be applied on top of it.
        if !switchable {
            self.editor.vsync_enabled = true;
        }
    }

    pub(crate) fn configure_graphics_camera_preferences(&mut self) {
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.configure_camera_preferences(
                self.editor.plan_orbit_sensitivity,
                self.editor.plan_zoom_sensitivity,
                self.editor.plan_invert_vertical_look,
                self.editor.plan_invert_horizontal_look,
                self.editor.fly_field_of_view_degrees,
                self.editor.fly_mouse_look_sensitivity,
                self.editor.fly_invert_vertical_look,
                self.editor.fly_invert_horizontal_look,
                self.editor.fly_near_clip_limit,
                self.editor.fly_max_clip_span,
            );
        }
    }

    /// The surfaces framing must measure: whatever the viewport is actually
    /// drawing, as [`crate::app::events::drawn_surfaces`] says for every page.
    ///
    /// Animate draws the solids for the instant on screen, Reserves its dig
    /// blocks and the Blasting steps their bench bodies, with the project's
    /// own surfaces hidden; measuring those framed nothing there, and the
    /// camera stayed put or swung to the world origin.
    pub(crate) fn framed_triangulations(&self) -> &[crate::model::triangulation::OpenTriangulation] {
        crate::app::events::drawn_surfaces(
            &self.editor,
            self.showing_solid_preview(),
            crate::app::commands::prismoid_grid::with_prismoid_scene(&self.triangulations, &self.prismoid_scene),
            &self.solid_view_body,
            &self.reserves_scene,
            &self.schedule_animation,
            &self.water,
            self.solid_preview.as_ref(),
        )
        .0
    }

    /// Work out what clicks, snaps and the orbit pivot skip this frame:
    /// [`EditorState::pick_frozen`] and [`EditorState::orbit_frozen`]. Rebuilt only when the page, the
    /// locks or the project's items change.
    pub(crate) fn sync_page_locks(&mut self) {
        use std::hash::{Hash, Hasher};

        use crate::model::SceneEntityId;
        let page = self.editor.page_locks_items();
        // Summed per entry: the sets do not iterate in a stable order.
        let unordered = |set: &std::collections::HashSet<SceneEntityId>| {
            set.iter().fold(set.len() as u64, |sum, entity| {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                entity.hash(&mut hasher);
                sum.wrapping_add(hasher.finish())
            })
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        page.hash(&mut hasher);
        self.editor.is_schedule_animation().hash(&mut hasher);
        unordered(&self.editor.frozen_handles).hash(&mut hasher);
        unordered(&self.editor.page_unlocked).hash(&mut hasher);
        if page {
            self.workspace
                .active_project()
                .map(|project| (project.runtime_id, project.project.document.revision()))
                .hash(&mut hasher);
            (self.triangulations.len(), self.block_models.len(), self.drill_holes.len(), self.point_clouds.len()).hash(&mut hasher);
        }
        let key = hasher.finish();
        if self.page_lock_key == Some(key) {
            return;
        }
        self.page_lock_key = Some(key);
        if !page {
            self.editor.pick_frozen = self.editor.frozen_handles.clone();
            self.editor.orbit_frozen = self.editor.frozen_handles.clone();
            self.sync_snap_frozen();
            return;
        }
        let unlocked = &self.editor.page_unlocked;
        // Design lines stay pickable on the Road Network: Convert Selection
        // turns them into roads, and they have no padlock of their own.
        let objects = self
            .workspace
            .active_project()
            .filter(|_| self.editor.is_schedule_animation())
            .map(|project| {
                project
                    .project
                    .document
                    .objects()
                    .iter()
                    .map(|object| SceneEntityId::Object(object.id()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let every = self
            .triangulations
            .iter()
            .map(|item| SceneEntityId::Triangulation(item.id))
            .chain(self.block_models.iter().map(|item| SceneEntityId::BlockModel(item.id)))
            .chain(self.drill_holes.iter().map(|item| SceneEntityId::DrillHole(item.id)))
            .chain(self.point_clouds.iter().map(|item| SceneEntityId::PointCloud(item.id)))
            .chain(objects)
            .chain(self.editor.frozen_handles.iter().copied());
        self.editor.pick_frozen = every.filter(|entity| !unlocked.contains(entity)).collect();
        self.editor.orbit_frozen = self.editor.frozen_handles.iter().copied().filter(|entity| !unlocked.contains(entity)).collect();
        self.sync_snap_frozen();
    }

    /// [`crate::ui::state::EditorState::snap_frozen`]: the pick set, with
    /// everything shown from a data reference let back in. The orbit set
    /// lets them back in too: they are locked against edits, not against
    /// being looked at, snapped to or turned about.
    fn sync_snap_frozen(&mut self) {
        use crate::model::SceneEntityId;
        let referenced_layers = self
            .workspace
            .active_project()
            .map(|project| {
                project
                    .project
                    .document
                    .layers()
                    .iter()
                    .filter(|layer| layer.reference.is_some())
                    .map(|layer| layer.id)
                    .collect::<std::collections::HashSet<_>>()
            })
            .unwrap_or_default();
        let referenced_items = self
            .triangulations
            .iter()
            .filter(|item| !item.state.is_working())
            .map(|item| item.entity_id())
            .chain(self.block_models.iter().filter(|item| !item.state.is_working()).map(|item| item.entity_id()))
            .chain(self.drill_holes.iter().filter(|item| !item.state.is_working()).map(|item| item.entity_id()))
            .chain(self.point_clouds.iter().filter(|item| !item.state.is_working()).map(|item| item.entity_id()))
            .chain(self.prismoid_grids.iter().filter(|item| !item.state.is_working()).map(|item| item.entity_id()))
            .collect::<std::collections::HashSet<_>>();
        if referenced_layers.is_empty() && referenced_items.is_empty() {
            self.editor.snap_frozen = self.editor.pick_frozen.clone();
            return;
        }
        let document = self.workspace.active_document();
        let unreferenced = |entity: &SceneEntityId| match entity {
            SceneEntityId::Object(id) => !document
                .and_then(|document| document.get_object(*id))
                .is_some_and(|object| referenced_layers.contains(&object.layer())),
            other => !referenced_items.contains(other),
        };
        self.editor.snap_frozen = self.editor.pick_frozen.iter().copied().filter(unreferenced).collect();
        self.editor.orbit_frozen.retain(unreferenced);
    }

    /// Open Animate on the whole site: once per project, and again whenever
    /// a page that frames what it draws - Reserves, Blasting, Dig Strips, the
    /// Road Network or another workspace - has had the camera since. Moving
    /// between Animate and the pages with no 3D view keeps the user's view.
    pub(crate) fn sync_animation_frame(&mut self) {
        let elsewhere = self.editor.active_workspace != crate::ui::state::Workspace::Planning || self.editor.is_solids_view() || self.editor.is_viewport_step();
        if elsewhere {
            self.editor.animation_framed_key = None;
            return;
        }
        if !self.editor.is_schedule_animation() {
            return;
        }
        let Some(runtime) = self.workspace.active_project().map(|project| project.runtime_id) else {
            return;
        };
        if self.editor.animation_framed_key == Some(runtime) {
            return;
        }
        // Wait for the scene, and for any swing of the view to land: a frame
        // taken before either would be undone.
        if self.schedule_animation.scene().is_empty() || self.graphics.as_ref().is_some_and(|graphics| graphics.view_transition_running()) {
            return;
        }
        self.editor.animation_framed_key = Some(runtime);
        let triangulations = self.framed_triangulations().to_vec();
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.zoom_to_extents(
                &self.scene_document,
                &triangulations,
                &self.block_models,
                &self.drill_holes,
                &self.point_clouds,
                &self.editor.hidden_handles,
            );
            self.redraw_requested = true;
        }
    }

    /// Reset the camera to a plan view that fits all visible content.
    pub(crate) fn reset_view(&mut self) {
        // Cloned before borrowing graphics mutably: the surfaces may come
        // from the project or from the schedule animation.
        let triangulations = self.framed_triangulations().to_vec();
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.fit_to_extents(
                &self.scene_document,
                &triangulations,
                &self.block_models,
                &self.drill_holes,
                &self.point_clouds,
                &self.raster_textures,
                &self.editor.hidden_handles,
            );
            self.redraw_requested = true;
        }
        userspace_log!("{}", tr!("cmd-view-reset-view-fit-extents"));
    }

    /// Fit all visible content while preserving the current orbit angle.
    pub(crate) fn zoom_to_extents(&mut self) {
        // The Layout is about its roads and blocks, which the scene's own
        // extents do not count.
        if self.editor.is_haulage_page()
            && let Some((min, max)) = self.haul_layout_bounds()
        {
            self.frame_haul(min, max);
            userspace_log!("{}", tr!("cmd-view-zoom-extents-preserving-angle"));
            return;
        }
        let triangulations = self.framed_triangulations().to_vec();
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.zoom_to_extents(
                &self.scene_document,
                &triangulations,
                &self.block_models,
                &self.drill_holes,
                &self.point_clouds,
                &self.editor.hidden_handles,
            );
            self.redraw_requested = true;
        }
        userspace_log!("{}", tr!("cmd-view-zoom-extents-preserving-angle"));
    }
}

/// The config file as it stands, from the preferences being applied and the
/// palette as it is now.
///
/// One place builds a [`crate::app::io::Config`], because the file is written
/// whole: a save that left a field out of the literal would drop whatever the
/// last one had put there. The products are passed in rather than read off the
/// draft because they are not a preference the settings tabs edit - the
/// palette owns them. Mine-grid definitions are also carried through every config write.
pub(crate) fn config_from(
    preferences: &crate::ui::state::PreferencesDraft,
    delay_products: Vec<crate::app::io::StoredDelayProduct>,
    blast_library: crate::model::blast::BlastLibrary,
    coordinate_systems: Vec<crate::model::survey::SystemDefinition>,
    mine_coordinate_system: Option<String>,
    recent_functions: Vec<String>,
    data_references: Vec<std::path::PathBuf>,
) -> crate::app::io::Config {
    crate::app::io::Config {
        language: preferences.language,
        well_log_style: preferences.well_log_style,
        dark_mode: preferences.dark_mode,
        show_console: preferences.show_console,
        popped_out: preferences.popped_out,
        ui_size_percent: preferences.ui_size_percent,
        snap_poll_rate: preferences.snap_poll_rate,
        vsync_enabled: preferences.vsync_enabled,
        frame_rate_cap: preferences.frame_rate_cap,
        resize_frame_rate_cap: preferences.resize_frame_rate_cap,
        block_model_interaction_resolution_divisor: preferences.block_model_interaction_resolution_divisor,
        show_block_model_boundary_highlights: preferences.show_block_model_boundary_highlights,
        downscale_raster_previews: preferences.downscale_raster_previews,
        debug_surface_chunks: preferences.debug_surface_chunks,
        debug_clip_planes: preferences.debug_clip_planes,
        debug_point_cloud_chunks: preferences.debug_point_cloud_chunks,
        plan_orbit_sensitivity: preferences.plan_orbit_sensitivity,
        plan_zoom_sensitivity: preferences.plan_zoom_sensitivity,
        plan_invert_vertical_look: preferences.plan_invert_vertical_look,
        plan_invert_horizontal_look: preferences.plan_invert_horizontal_look,
        fly_field_of_view_degrees: preferences.fly_field_of_view_degrees,
        fly_mouse_look_sensitivity: preferences.fly_mouse_look_sensitivity,
        fly_invert_vertical_look: preferences.fly_invert_vertical_look,
        fly_invert_horizontal_look: preferences.fly_invert_horizontal_look,
        fly_near_clip_limit: preferences.fly_near_clip_limit,
        fly_max_clip_span: preferences.fly_max_clip_span,
        delay_products,
        blast_library,
        coordinate_systems,
        mine_coordinate_system,
        recent_functions_shown: preferences.recent_functions_shown,
        recent_functions,
        data_references,
    }
}
