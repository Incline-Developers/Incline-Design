//! Top-level UI module: egui state, rendering pipeline, and the main draw_ui entry point.
//!
//! The `Gui` struct owns the egui context, winit state, and wgpu renderer.
//! `render()` processes input, calls `draw_ui()`, and feeds paint jobs back to wgpu.

#[cfg(target_arch = "wasm32")]
mod canvas_glyphs;
pub(crate) mod chrome;
pub(crate) mod dialogs;
pub(crate) mod elements;
pub(crate) mod fonts;
mod scaling;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod secondary;
pub(crate) mod state;
pub(crate) mod widgets;

/// Select a themed icon by name, picking from `icons_dark/` or `icons_light/` based on `dark_mode`.
///
/// Expands to an `egui::ImageSource<'static>` suitable for `egui::Image::new(...)`.
macro_rules! themed_icon {
    ($ui:expr, $name:literal) => {{
        if $ui.visuals().dark_mode {
            egui::include_image!(concat!("../../../res/ui/icons_dark/", $name))
        } else {
            egui::include_image!(concat!("../../../res/ui/icons_light/", $name))
        }
    }};
}

/// Select an icon by name, picking from `icons/`.
///
/// Expands to an `egui::ImageSource<'static>` suitable for `egui::Image::new(...)`.
macro_rules! unthemed_icon {
    ($name:literal) => {{ egui::include_image!(concat!("../../../res/ui/icons/", $name)) }};
}

use egui_wgpu::ScreenDescriptor;
pub(crate) use themed_icon;
pub(crate) use unthemed_icon;
use winit::{event::WindowEvent, window::Window};

use crate::{
    i18n::tr,
    model::{Document, block_model::OpenBlockModel},
    rendering::color::{color32_to_rgba, rgba_to_color32},
    ui::{
        fonts::setup_custom_fonts,
        state::{ActiveTool, EditorState, UiCommand, UiFrameOutput, UiProjectView, UiTriangulationEntry, ViewportRect},
        widgets::viewport::{ViewportLabel, ViewportMessage},
    },
};

/// Linear-space equivalent of [`SELECTION_COLOR`] (sRGB 87, 163, 255) for the renderer.
pub(crate) const SELECTION_COLOR_F32: [f32; 4] = [0.0953, 0.3662, 1.0, 1.0];
pub(crate) const SELECTION_COLOR: egui::Color32 = egui::Color32::from_rgb(87, 163, 255);

/// Owned egui GUI state: context, winit bridge, and wgpu tessellation renderer.
///
/// Created once at application startup; mutated each frame via `handle_event`
/// and `render`.
pub(crate) struct Gui {
    ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    last_cursor_event: Option<WindowEvent>,
    #[cfg(target_arch = "wasm32")]
    pending_pastes: Vec<String>,
    /// The system has taken the held button to move or resize the window,
    /// and its release will go there rather than here. See
    /// [`Gui::release_pointer`].
    release_pointer: bool,
}

/// The layout rect covering `screen_size` physical pixels, expressed in the
/// point space `window_rect` implies. `None` when there is nothing to scale
/// from, in which case egui's own window-sized rect stands.
fn surface_screen_rect(window_rect: egui::Rect, window_width: u32, screen_size: [u32; 2]) -> Option<egui::Rect> {
    (window_rect.width() > 0.0 && window_width > 0).then(|| {
        let points_per_pixel = window_rect.width() / window_width as f32;
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(screen_size[0] as f32, screen_size[1] as f32) * points_per_pixel)
    })
}

/// Set a window's context up the way every Incline window has it: its
/// fonts, image loaders, spacing and hint timing, and the light theme until
/// the editor's own is applied.
fn configure_context(ctx: &egui::Context) {
    ctx.options_mut(|options| {
        options.zoom_with_keyboard = false;
        options.zoom_factor = scaling::zoom_factor(100.0);
    });
    setup_custom_fonts(ctx);
    egui_extras::install_image_loaders(ctx);
    ctx.all_styles_mut(|style| {
        // Tooltips wait out a deliberate hover rather than firing the moment the pointer
        // crosses a widget, but the grace time keeps them instant while sweeping along a
        // row of toolbar buttons that are already showing one.
        style.interaction.show_tooltips_only_when_still = false;
        style.interaction.tooltip_delay = 0.5;
        style.interaction.tooltip_grace_time = 0.2;
        // egui 0.37 made stock buttons roomier (8x2 padding, 20pt rows);
        // the panels are laid out for the tighter 0.36 spacing.
        style.spacing.button_padding = egui::vec2(4.0, 1.0);
        style.spacing.interact_size.y = 18.0;
    });
    ctx.set_visuals(theme_visuals(false, SELECTION_COLOR));
}

impl Gui {
    pub(crate) fn new(window: &Window, device: &wgpu::Device, surface_format: wgpu::TextureFormat) -> Self {
        let ctx = egui::Context::default();
        configure_context(&ctx);

        let state = egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, window, Some(window.scale_factor() as f32), window.theme(), None);
        let renderer = egui_wgpu::Renderer::new(device, surface_format, egui_wgpu::RendererOptions::default());

        Self {
            ctx,
            state,
            renderer,
            last_cursor_event: None,
            #[cfg(target_arch = "wasm32")]
            pending_pastes: Vec::new(),
            release_pointer: false,
        }
    }

    pub(crate) fn handle_event(&mut self, window: &Window, event: &WindowEvent) -> egui_winit::EventResponse {
        match event {
            WindowEvent::CursorMoved { .. } => self.last_cursor_event = Some(event.clone()),
            WindowEvent::CursorLeft { .. } => self.last_cursor_event = None,
            _ => {}
        }
        self.state.on_window_event(window, event)
    }

    fn update_scale(&mut self, window: &Window, size_percent: f64) {
        let zoom = scaling::zoom_factor(size_percent);
        let old_zoom = self.ctx.zoom_factor();
        if zoom == old_zoom {
            return;
        }
        // Apply before take_egui_input so it computes the current screen rect.
        // set_zoom_factor defers the change and replaces that rect with the
        // previous frame's dimensions, which causes a lag during live resizing.
        self.ctx.options_mut(|options| options.zoom_factor = zoom);
        scaling::rescale_events(&mut self.state.egui_input_mut().events, old_zoom / zoom);
        // Refresh egui-winit's cached pointer too: a click can follow a resize
        // without a physical mouse move. This also updates egui's hover position.
        if let Some(event) = &self.last_cursor_event {
            let _ = self.state.on_window_event(window, event);
        }
    }

    pub(crate) fn overlay_at_physical_position(&self, x: f32, y: f32) -> bool {
        let point = egui::pos2(x, y) / self.ctx.pixels_per_point();
        self.ctx.layer_id_at(point).is_some_and(|layer| layer.order != egui::Order::Background)
    }

    pub(crate) fn pointer_over_ui(&self) -> bool {
        self.ctx.is_pointer_over_egui()
    }

    /// Swap the fetched CJK faces in for the browser-drawn stand-ins.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn reload_fonts(&self) {
        setup_custom_fonts(&self.ctx);
    }

    /// Let go of the primary button at the next frame, unless it has been
    /// let go of by then.
    ///
    /// Once the window is being moved or resized the system holds the
    /// pointer, and on most platforms the release never reaches the window:
    /// egui would go on thinking the title bar was being dragged.
    pub(crate) fn release_pointer(&mut self) {
        self.release_pointer = true;
    }

    /// Queue text received from the browser's paste event for the next egui frame.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn queue_paste(&mut self, text: String) {
        let text = text.replace("\r\n", "\n");
        if !text.is_empty() {
            self.pending_pastes.push(text);
        }
    }

    /// Points to physical pixels in the window, as the last frame drew.
    pub(crate) fn pixels_per_point(&self) -> f32 {
        self.ctx.pixels_per_point()
    }

    /// The window's look, for another surface that has to match it.
    pub(crate) fn visuals(&self) -> egui::Visuals {
        self.ctx.global_style().visuals.clone()
    }

    pub(crate) fn register_native_texture(&mut self, device: &wgpu::Device, view: &wgpu::TextureView) -> egui::TextureId {
        self.renderer.register_native_texture(device, view, wgpu::FilterMode::Linear)
    }

    pub(crate) fn update_native_texture(&mut self, device: &wgpu::Device, id: egui::TextureId, view: &wgpu::TextureView) {
        self.renderer.update_egui_texture_from_wgpu_texture(device, view, wgpu::FilterMode::Linear, id);
    }

    /// Run the frame's UI: lay it out, take its commands and the scene's
    /// rect, and tessellate what it draws, which [`Self::paint`] puts on
    /// screen once the scene is under it.
    ///
    /// Laid out before the scene is drawn, so the scene fills the rect this
    /// frame's panels leave rather than last frame's: a panel that opens or
    /// goes would otherwise leave the scene a frame in the old place, and the
    /// ground the panel gave up bare.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout(
        &mut self,
        window: &Window,
        editor: &mut EditorState,
        document: &mut Document,
        project: &UiProjectView,
        block_models: &[OpenBlockModel],
        drill_holes: &[crate::model::drill_hole::OpenDrillHoleDataset],
        well_logs: &crate::model::geophysics::GeophysicsSession,
        screen_size: [u32; 2],
        orbit_marker: Option<(f32, f32)>,
        rotation_centre: Option<(f32, f32)>,
        camera_active: bool,
        camera_forward: [f32; 3],
        camera_up: [f32; 3],
        world_per_physical_pixel: Option<f64>,
    ) -> (UiFrameOutput, UiPaint) {
        self.update_scale(window, editor.ui_size_percent);
        let selection_color = SELECTION_COLOR;
        let visuals = &self.ctx.global_style().visuals;
        if visuals.dark_mode != editor.dark_mode || visuals.selection.stroke.color != selection_color {
            self.ctx.set_visuals(theme_visuals(editor.dark_mode, selection_color));
        }
        let mut raw_input = self.state.take_egui_input(window);
        // egui-winit lays the UI out for the window, but these shapes are
        // rendered into the surface texture, which a browser drag-resize
        // leaves rounded up past the window (see `App::take_resize_to_apply`).
        // Lay out for the surface instead, so the UI fills the buffer the
        // browser then scales onto the canvas; sized to the window it would
        // stop short of the edge and show a strip of bare scene past the
        // panels. Outside a drag the two agree and this changes nothing.
        if let Some(window_rect) = raw_input.screen_rect
            && let Some(surface_rect) = surface_screen_rect(window_rect, window.inner_size().width, screen_size)
        {
            raw_input.screen_rect = Some(surface_rect);
        }
        if std::mem::take(&mut self.release_pointer) {
            let released = raw_input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        ..
                    }
                )
            });
            let (down, pos) = self.ctx.input(|input| (input.pointer.primary_down(), input.pointer.latest_pos()));
            if down
                && !released
                && let Some(pos) = pos
            {
                raw_input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: self.ctx.input(|input| input.modifiers),
                });
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            // egui-winit's WASM build has only an in-process clipboard. Drop
            // its synthetic paste so the real DOM paste event below is never
            // applied a second time.
            raw_input.events.retain(|event| !matches!(event, egui::Event::Paste(_)));
            raw_input.events.extend(self.pending_pastes.drain(..).map(egui::Event::Paste));
        }
        let mut geometry_dirty = false;
        let mut commands = Vec::new();
        // egui may run the UI closure more than once while resolving layout.
        // Keep console rows identical across those passes, even if a warning is
        // logged while the frame is being built.
        crate::logging::set_console_scope(if project.has_active_project { project.active_session } else { 0 });
        let console_snapshot = crate::logging::console_snapshot();
        let frame_context = UiFrameContext {
            orbit_marker,
            rotation_centre,
            camera_active,
            camera_forward,
            camera_up,
            world_per_physical_pixel,
            console_snapshot: &console_snapshot,
        };
        let mut canvas_rect_logical = egui::Rect::NOTHING;
        let full_output = self.ctx.run_ui(raw_input, |ui| {
            geometry_dirty |= draw_ui(
                ui,
                editor,
                document,
                project,
                block_models,
                drill_holes,
                well_logs,
                &mut commands,
                frame_context,
                &mut canvas_rect_logical,
            );
        });

        let repaint_after = full_output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|output| output.repaint_delay)
            .filter(|delay| *delay != std::time::Duration::MAX);
        #[cfg(target_arch = "wasm32")]
        mirror_copy_text_to_browser_clipboard(&full_output.platform_output);
        self.state.handle_platform_output(window, full_output.platform_output);

        let pixels_per_point = full_output.pixels_per_point;
        // Read once the frame's widgets have run. A held button is the gesture:
        // `dragged_id` alone would miss the press before the pointer has moved
        // far enough for egui to call it a drag, and a colour wheel reports a
        // new value from that first frame.
        let pointer_gesture_active = self.ctx.input(|input| input.pointer.any_down()) || self.ctx.dragged_id().is_some();
        let paint_jobs = self.ctx.tessellate(full_output.shapes, pixels_per_point);
        let screen_descriptor = ScreenDescriptor {
            size_in_pixels: screen_size,
            pixels_per_point,
        };

        let canvas_rect = if editor.is_planning_setup() {
            ViewportRect { x: 0, y: 0, width: 0, height: 0 }
        } else if canvas_rect_logical.is_finite() && canvas_rect_logical.is_positive() {
            ViewportRect {
                x: (canvas_rect_logical.min.x * pixels_per_point).round().max(0.0) as u32,
                y: (canvas_rect_logical.min.y * pixels_per_point).round().max(0.0) as u32,
                width: ((canvas_rect_logical.width() * pixels_per_point).round().max(1.0)) as u32,
                height: ((canvas_rect_logical.height() * pixels_per_point).round().max(1.0)) as u32,
            }
        } else {
            ViewportRect::full(screen_size[0], screen_size[1])
        };

        let output = UiFrameOutput {
            repaint_after,
            geometry_dirty,
            commands,
            canvas_rect,
            pointer_gesture_active,
        };
        let paint = UiPaint {
            jobs: paint_jobs,
            textures: full_output.textures_delta,
            screen: screen_descriptor,
        };
        (output, paint)
    }

    /// Paint what [`Self::layout`] laid out over `target_view`, which holds
    /// the frame's scene.
    pub(crate) fn paint(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target_view: &wgpu::TextureView, paint: UiPaint) {
        paint_ui(&mut self.renderer, device, queue, encoder, target_view, paint, wgpu::LoadOp::Load);
    }
}

/// Upload what a frame's UI needs and paint it over `target_view`, loading
/// what is there as `load` says: the scene under the main window's UI, or a
/// clear for a window that has nothing under it.
fn paint_ui(
    renderer: &mut egui_wgpu::Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    target_view: &wgpu::TextureView,
    paint: UiPaint,
    load: wgpu::LoadOp<wgpu::Color>,
) {
    for (id, image_deltas) in &paint.textures.set {
        for image_delta in image_deltas {
            renderer.update_texture(device, queue, *id, image_delta);
        }
    }
    let extra_command_buffers = renderer.update_buffers(device, queue, encoder, &paint.jobs, &paint.screen);
    for command_buffer in extra_command_buffers {
        queue.submit(std::iter::once(command_buffer));
    }

    {
        let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("egui Render Pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        renderer.render(&mut render_pass.forget_lifetime(), &paint.jobs, &paint.screen);
    }

    for id in &paint.textures.free {
        renderer.free_texture(id);
    }
}

/// What a frame's UI draws, laid out and tessellated by [`Gui::layout`] and
/// waiting for [`Gui::paint`].
pub(crate) struct UiPaint {
    jobs: Vec<egui::ClippedPrimitive>,
    textures: egui::TexturesDelta,
    screen: ScreenDescriptor,
}

/// What the video export paints over each frame it renders: the destination
/// labels, the machine icons and the machines' names - the parts of
/// Animate's picture the viewport draws through egui rather than the scene
/// renderer. Either set of labels can be left out. Its own context and renderer, so the window's frame is
/// untouched by it and its font atlas never collides with the window's.
pub(crate) struct VideoOverlay {
    ctx: egui::Context,
    renderer: egui_wgpu::Renderer,
}

impl VideoOverlay {
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat, visuals: egui::Visuals) -> Self {
        let ctx = egui::Context::default();
        setup_custom_fonts(&ctx);
        ctx.set_visuals(visuals);
        Self {
            ctx,
            renderer: egui_wgpu::Renderer::new(device, format, egui_wgpu::RendererOptions::default()),
        }
    }

    /// Paint over `target`, `size` physical pixels, at `pixels_per_point`.
    /// The editor's projections (icons, pins, flows) must already be in this
    /// target's pixels.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        pixels_per_point: f32,
        editor: &EditorState,
        document: &Document,
        project: &UiProjectView,
        labels: crate::rendering::graphics::video_capture::VideoLabels,
    ) {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0] as f32, size[1] as f32) / pixels_per_point);
        let mut raw_input = egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        };
        raw_input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(pixels_per_point);
        let output = self.ctx.run_ui(raw_input, |ui| {
            let mut space = LabelSpace::new(rect, machine_icon_rects(ui, editor));
            if labels.destinations {
                draw_haul_pin_labels(ui, editor, project, document, rect, &mut space);
            }
            draw_machine_icons(ui, editor, rect);
            if labels.machines {
                draw_machine_labels(ui, editor, &project.schedule, rect, &mut space);
            }
        });
        for (id, deltas) in &output.textures_delta.set {
            for delta in deltas {
                self.renderer.update_texture(device, queue, *id, delta);
            }
        }
        let jobs = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = ScreenDescriptor {
            size_in_pixels: size,
            pixels_per_point: output.pixels_per_point,
        };
        for buffer in self.renderer.update_buffers(device, queue, encoder, &jobs, &screen) {
            queue.submit(std::iter::once(buffer));
        }
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Video overlay pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.renderer.render(&mut pass.forget_lifetime(), &jobs, &screen);
        }
        for id in &output.textures_delta.free {
            self.renderer.free_texture(id);
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn mirror_copy_text_to_browser_clipboard(platform_output: &egui::PlatformOutput) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let clipboard = window.navigator().clipboard();

    for command in &platform_output.commands {
        let egui::OutputCommand::CopyText(text) = command else {
            continue;
        };
        let write = clipboard.write_text(text);
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(error) = wasm_bindgen_futures::JsFuture::from(write).await {
                log::warn!("{}", crate::i18n::tr!("ui-could-not-copy-text-browser", error = format!("{error:?}")));
            }
        });
    }
}

/// Top-level UI layout: panels, toolbars, dialogs, and canvas overlay.
///
/// Returns `true` if geometry needs to be rebuilt (e.g. selection state changed).
#[derive(Clone, Copy)]
struct UiFrameContext<'a> {
    orbit_marker: Option<(f32, f32)>,
    /// Screen position of the fixed centre of rotation, while one is set.
    rotation_centre: Option<(f32, f32)>,
    /// Whether the camera is being driven by the pointer right now (a
    /// right-button drag). The drawn cursor stands down for a fly-mode look,
    /// where the pointer is grabbed to the window and has no position to sit at.
    camera_active: bool,
    camera_forward: [f32; 3],
    camera_up: [f32; 3],
    world_per_physical_pixel: Option<f64>,
    console_snapshot: &'a crate::logging::ConsoleSnapshot,
}

/// The prompt the viewport banner shows for the current tool and state, if any.
///
/// Each prompt names what to do; anything qualifying it - the keys it answers
/// to, the way out, why it is being asked - goes in `minor` rather than being
/// punctuated onto the end, so the banner can dim it. See [`ViewportMessage`].
fn viewport_message(editor: &EditorState) -> Option<ViewportMessage> {
    if editor
        .pit_design
        .as_ref()
        .is_some_and(|draft| draft.widening.is_some() || draft.grading.is_some() || draft.wall_drag.is_some())
    {
        return Some(ViewportMessage::text(tr!("pit-design-gizmo-dragging")).minor(tr!("pit-design-gizmo-fine")));
    }
    if editor.pit_design.as_ref().is_some_and(|draft| draft.adding_ramp.is_some()) {
        return Some(ViewportMessage::text(tr!("pit-design-ramp-add-prompt")).minor(tr!("ui-esc-cancels")));
    }
    if editor.pit_design.as_ref().is_some_and(|draft| draft.dragging_ramp.is_some()) {
        return Some(ViewportMessage::text(tr!("pit-design-ramp-drag-prompt")).minor(tr!("ui-esc-cancels")));
    }
    if editor.pit_design.as_ref().is_some_and(|draft| draft.picking_region) {
        return Some(ViewportMessage::text(tr!("pit-design-region-prompt")).minor(tr!("ui-esc-cancels")));
    }
    if editor.optimization.start_pick.is_some() {
        return Some(ViewportMessage::text(tr!("opt-pick-prompt")).minor(tr!("ui-esc-cancels")));
    }
    if editor.drill_pattern_awaiting_shape_pick {
        return Some(ViewportMessage::text(tr!("ui-click-closed-polyline-use-blast")).minor(tr!("ui-esc-cancels")));
    }
    // Ahead of the section's own message: the copy's picks are made there too.
    if let Some(copy) = state::copy_along_live(editor) {
        let step = if copy.first.is_none() {
            tr!("ui-click-copy-first-vertex")
        } else {
            tr!("ui-click-copy-last-vertex")
        };
        return Some(ViewportMessage::text(step).minor(tr!("ui-esc-cancels")));
    }
    let rework_step = match state::string_rework_live(editor) {
        Some(state::StringRework::Picking) if !editor.poly_finish_dialog => Some(tr!("ui-click-string-end")),
        Some(state::StringRework::PickingRun) if !editor.poly_finish_dialog => Some(tr!("ui-click-redraw-first-vertex")),
        Some(state::StringRework::Redraw { .. }) => Some(tr!("ui-click-redraw-last-vertex")),
        _ => None,
    };
    if let Some(step) = rework_step {
        return Some(ViewportMessage::text(step).minor(tr!("ui-esc-cancels")));
    }
    if editor.active_tool == ActiveTool::VerticalSlice {
        return Some(ViewportMessage::text(if editor.slice_pending_start.is_none() {
            tr!("ui-click-first-point-slice-line")
        } else {
            tr!("ui-click-second-point-slice-line")
        }));
    }

    if editor.active_tool == ActiveTool::MeasureDistance
        && let (Some(start), Some(end)) = (editor.measurement_start, editor.measurement_end)
    {
        let distance = tr!("ui-distance-meters", distance = format!("{:.3}", start.distance(end)));
        // Geology reads the line's slope as well: plan, rise, bearing, grade.
        return Some(ViewportMessage::text(
            match state::segment_readout(start, end, 0.0).filter(|_| editor.active_workspace == state::Workspace::Geology) {
                Some(readout) => segment_readout_text(&readout, distance),
                None => distance,
            },
        ));
    }
    // Nothing measured yet, Geology reads the string segment under the cursor.
    if editor.reads_segment_hover()
        && let Some((readout, _)) = editor.measure_segment_hover
    {
        let distance = tr!("ui-distance-meters", distance = format!("{:.3}", readout.length));
        return Some(ViewportMessage::text(segment_readout_text(&readout, distance)));
    }

    if editor.active_tool == ActiveTool::MeasureBatterAngle {
        if let Some(measurement) = state::batter_angle_measurement(editor.batter_angle_points.as_slice()) {
            // A reading, not an instruction: both figures are the answer, so
            // the strike leads and the dip follows it rather than either being
            // dimmed as an aside.
            let dip = tr!("ui-value-dip", value = format!("{:.2}", measurement.dip_degrees));
            return Some(match measurement.strike_degrees {
                Some(strike) => ViewportMessage::text(tr!("ui-strike-dip", strike = format!("{strike:06.2}"), dip = dip.to_string())),
                None => ViewportMessage::text(tr!("ui-dip-horizontal-no-strike", dip = dip.to_string())),
            });
        }
        // Geology measures a bed or a fault, not a bench, so its steps name
        // points on a plane.
        let geology = editor.active_workspace == state::Workspace::Geology;
        return Some(ViewportMessage::text(match (editor.batter_angle_points.len(), geology) {
            (0, true) => tr!("ui-pick-first-plane-point"),
            (1, true) => tr!("ui-pick-second-plane-point"),
            (_, true) => tr!("ui-pick-third-plane-point"),
            (0, false) => tr!("ui-select-first-crest-toe-point"),
            (1, false) => tr!("ui-select-second-crest-toe-point"),
            (_, false) => tr!("ui-select-opposite-berm-point"),
        }));
    }

    if editor.slice_mode_enabled {
        // A workspace editing on the section shows the tool's next step first.
        let prompt = (editor.active_workspace.edits_in_slice_view() && editor.active_tool.edits_in_slice_view())
            .then(|| tool_prompt(editor))
            .flatten();
        return Some(prompt.unwrap_or_else(|| ViewportMessage::text(tr!("ui-slice-view")).minor(tr!("slice-viewport-gestures"))));
    }

    if editor.active_tool == ActiveTool::MakeCircle {
        return Some(match editor.circle_draft.as_ref() {
            None => ViewportMessage::text(tr!("ui-click-circle-centre")),
            Some(draft) if draft.radius_text.is_empty() => ViewportMessage::text(tr!("ui-click-perimeter-point-type-radius")),
            Some(draft) if draft.typed_radius().is_some() => ViewportMessage::text(tr!("ui-press-enter-use-typed-radius")).minor(tr!("ui-click-use-pointer-radius")),
            Some(_) => ViewportMessage::text(tr!("ui-enter-positive-decimal-radius")),
        });
    }

    tool_prompt(editor)
}

/// The distance read, then the segment's plan length, rise, bearing and
/// grade: a reading, so all of it at full strength, as the strike and dip.
/// The rise, degrees and percent are signed unless they round to zero.
fn segment_readout_text(readout: &state::SegmentReadout, distance: String) -> String {
    let signed = |value: f64, places: usize| {
        let text = format!("{value:+.places$}");
        if text[1..].bytes().all(|byte| matches!(byte, b'0' | b'.')) {
            text[1..].to_owned()
        } else {
            text
        }
    };
    let rise = signed(readout.rise, 3);
    let grade = signed(readout.grade_degrees, 2);
    match (readout.bearing_degrees, readout.grade_percent) {
        (Some(bearing), Some(percent)) => tr!(
            "ui-segment-readout",
            distance = distance,
            plan = format!("{:.3}", readout.plan),
            rise = rise,
            bearing = format!("{bearing:06.2}"),
            grade = grade,
            percent = signed(percent, 1)
        ),
        _ => tr!("ui-segment-readout-vertical", distance = distance, rise = rise, grade = grade),
    }
}

/// The armed tool's next step, when it has one to say.
fn tool_prompt(editor: &EditorState) -> Option<ViewportMessage> {
    let message = match editor.active_tool {
        ActiveTool::Move if !editor.move_tool_has_targets() => ViewportMessage::text(tr!("ui-select-item")),
        ActiveTool::MoveCollar if !editor.move_tool_has_targets() => ViewportMessage::text(tr!("ui-select-drill-hole")),
        ActiveTool::RotateCollar if !editor.rotate_tool_has_targets() => ViewportMessage::text(tr!("ui-select-drill-hole")),
        ActiveTool::RotateCollar => ViewportMessage::text(tr!("ui-drag-ring-type-azimuth-dip")).minor(tr!("ui-each-hole-turns-about-its")),
        ActiveTool::SetInitiationPoint => ViewportMessage::text(tr!("ui-click-collar-add-edit-initiation")),
        ActiveTool::ChargeHoles => match editor.active_rule() {
            Some(rule) => ViewportMessage::text(tr!("ui-click-drag-over-holes-load-them", rule = rule.name.to_string())).minor(tr!("ui-hold-shift-unload")),
            None => ViewportMessage::text(tr!("ui-no-charge-rule-load")).minor(tr!("ui-right-click-charge-rules-heading-add")),
        },
        ActiveTool::PickRotationCentre => ViewportMessage::text(tr!("common-click-point-fix-centre-rotation")),
        // The palette selects its first product for you, so the only way to
        // reach the tool with nothing to tie with is to have deleted them
        // all. Say so up front rather than only in the console warning the
        // first click would earn - see `App::tie_holes_click`.
        ActiveTool::TieHoles if editor.active_product().is_none() => ViewportMessage::text(tr!("ui-no-delay-product-tie")).minor(tr!("ui-right-click-delay-palette-heading")),
        ActiveTool::OffsetElement if editor.offset_awaiting_side_pick => ViewportMessage::text(tr!("ui-choose-offset-side")),
        ActiveTool::OffsetElement if editor.offset_target_ids.is_empty() => ViewportMessage::text(tr!("ui-select-line-polyline")),
        ActiveTool::DrapeToTopology if editor.drape_phase == state::DrapePhase::Designs && editor.drape_along_triangles => {
            ViewportMessage::text(tr!("ui-select-designs")).minor(tr!("ui-drape-follows-triangles"))
        }
        ActiveTool::DrapeToTopology if editor.drape_phase == state::DrapePhase::Designs => ViewportMessage::text(tr!("ui-select-designs")),
        ActiveTool::DrapeToTopology if editor.drape_along_triangles => ViewportMessage::text(tr!("ui-select-topologies")).minor(tr!("ui-drape-follows-triangles")),
        ActiveTool::DrapeToTopology => ViewportMessage::text(tr!("ui-select-topologies")),
        ActiveTool::RelimitLine if editor.relimit_confirming_end => ViewportMessage::text(tr!("ui-choose-relimit-side")),
        ActiveTool::RelimitLine if editor.relimit_waiting_for_pick => ViewportMessage::text(tr!("relimit-select-boundary")),
        ActiveTool::RelimitLine if editor.relimit_source_id.is_none() || editor.relimit_awaiting_source_pick => ViewportMessage::text(tr!("ui-select-line-relimit")),
        ActiveTool::FuseIntoPolyline if editor.fuse_awaiting_endpoint.is_some() => ViewportMessage::text(tr!("ui-select-endpoint-join")),
        ActiveTool::FuseIntoPolyline if !editor.fuse_segments.is_empty() => ViewportMessage::text(tr!("ui-select-next-line-fuse")),
        ActiveTool::FuseIntoPolyline => ViewportMessage::text(tr!("ui-select-line-fuse")),
        ActiveTool::SplitAtPoints if editor.split_poly_id.is_none() => ViewportMessage::text(tr!("ui-select-polyline-open-line")),
        ActiveTool::SplitAtPoints if editor.split_selected_verts[0].is_none() => ViewportMessage::text(tr!("ui-select-split-point")),
        ActiveTool::SplitAtPoints if editor.split_selected_verts[1].is_none() => ViewportMessage::text(tr!("ui-select-second-split-point")),
        ActiveTool::Chamfer if editor.chamfer_corner_index.is_none() => ViewportMessage::text(tr!("ui-select-polyline-vertex")),
        ActiveTool::Bezier if editor.bezier_poly_id.is_none() => ViewportMessage::text(tr!("ui-select-polyline")),
        ActiveTool::Bezier if editor.bezier_selected_verts[0].is_none() => ViewportMessage::text(tr!("ui-click-first-vertex")),
        ActiveTool::Bezier if editor.bezier_selected_verts[1].is_none() => ViewportMessage::text(tr!("ui-click-second-vertex")),
        ActiveTool::ExplodePolyline | ActiveTool::ExplodePolylineToPoints => ViewportMessage::text(tr!("ui-select-polyline")),
        ActiveTool::PitDesign if editor.pit_drawing() && editor.pending_stroke.len() >= 3 => {
            ViewportMessage::text(tr!("pit-design-draw-close")).minor(tr!("pit-design-draw-close-minor"))
        }
        ActiveTool::PitDesign if editor.pit_drawing() => ViewportMessage::text(tr!("pit-design-draw-prompt")),
        ActiveTool::DeletePoints => ViewportMessage::text(tr!("ui-select-point")),
        ActiveTool::EditVertex => ViewportMessage::text(tr!("ui-select-polyline-vertex")),
        ActiveTool::InsertPoint => ViewportMessage::text(tr!("ui-click-string-insert-point")).minor(tr!("ui-esc-cancels")),
        ActiveTool::FillSegment => ViewportMessage::text(tr!("ui-click-segment-fill")).minor(tr!("ui-esc-cancels")),
        ActiveTool::SplitAtCrossings if editor.split_crossings_target.is_none() => ViewportMessage::text(tr!("ui-click-string-to-split")).minor(tr!("ui-esc-cancels")),
        ActiveTool::SplitAtCrossings => ViewportMessage::text(tr!("ui-click-crossing-string")).minor(tr!("ui-esc-cancels")),
        ActiveTool::RemoveBetweenCrossings => ViewportMessage::text(tr!("ui-click-piece-remove")).minor(tr!("ui-esc-cancels")),
        ActiveTool::Hide => ViewportMessage::text(tr!("ui-select-designs-to-hide")),
        _ => return None,
    };
    Some(message)
}

/// Draw the compact MakeCircle radius editor beside (but never under) the cursor.
/// How a value box floating in the viewport is drawn: at rest, picked out
/// (its handle hovered or dragged), or holding what cannot be taken.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewportInputState {
    Idle,
    Lit,
    Invalid,
}

/// The frame of a value box floating in the viewport, as every tool's is
/// (Make Circle's radius, Pit Design's gizmo values): the panel's fill with
/// a thin outline, the value's field and its unit inside.
pub(crate) fn viewport_input_frame(ui: &egui::Ui, state: ViewportInputState) -> egui::Frame {
    let stroke = match state {
        ViewportInputState::Idle => egui::Stroke::new(1.0, ui.visuals().widgets.inactive.bg_stroke.color),
        ViewportInputState::Lit => egui::Stroke::new(1.5, ui.visuals().selection.stroke.color),
        ViewportInputState::Invalid => egui::Stroke::new(1.5, egui::Color32::from_rgb(220, 70, 70)),
    };
    egui::Frame::new()
        .fill(ui.visuals().panel_fill)
        .stroke(stroke)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 4))
}

fn draw_circle_radius_input(ui: &mut egui::Ui, editor: &mut EditorState, commands: &mut Vec<UiCommand>, viewport_rect: egui::Rect) -> bool {
    if editor.active_tool != ActiveTool::MakeCircle {
        return false;
    }
    let (Some(draft), Some((cursor_x_px, cursor_y_px))) = (editor.circle_draft.as_ref(), editor.cursor_screen_px) else {
        return false;
    };

    const BOX_WIDTH: f32 = 132.0;
    const BOX_HEIGHT: f32 = 34.0;
    const CURSOR_GAP: f32 = 12.0;

    let pixels_per_point = ui.ctx().pixels_per_point();
    let cursor = egui::pos2(cursor_x_px / pixels_per_point, cursor_y_px / pixels_per_point);
    let max_x = (viewport_rect.right() - BOX_WIDTH).max(viewport_rect.left());
    let max_y = (viewport_rect.bottom() - BOX_HEIGHT).max(viewport_rect.top());
    let x = if cursor.x + CURSOR_GAP + BOX_WIDTH <= viewport_rect.right() {
        cursor.x + CURSOR_GAP
    } else {
        cursor.x - CURSOR_GAP - BOX_WIDTH
    }
    .clamp(viewport_rect.left(), max_x);
    let y = if cursor.y + CURSOR_GAP + BOX_HEIGHT <= viewport_rect.bottom() {
        cursor.y + CURSOR_GAP
    } else {
        cursor.y - CURSOR_GAP - BOX_HEIGHT
    }
    .clamp(viewport_rect.top(), max_y);

    let live_mouse_radius = draft.mouse_radius(editor.cursor_world).map_or_else(|| "0.000".to_string(), |radius| format!("{radius:.3}"));
    let typed_invalid = !draft.radius_text.is_empty() && draft.typed_radius().is_none();
    let cursor_screen_px = Some((cursor_x_px, cursor_y_px));
    let mut changed = false;
    let mut cancel_center = false;
    let mut commit_typed_radius = false;

    egui::Area::new(egui::Id::unique("make_circle_radius_input"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::pos2(x, y))
        .show(ui.ctx(), |ui| {
            viewport_input_frame(ui, if typed_invalid { ViewportInputState::Invalid } else { ViewportInputState::Idle }).show(ui, |ui| {
                let draft = editor.circle_draft.as_mut().expect("circle draft checked before drawing radius input");
                let was_empty = draft.radius_text.is_empty();
                ui.horizontal_centered(|ui| {
                    let response = ui.add_sized(
                        [94.0, 22.0],
                        egui::TextEdit::singleline(&mut draft.radius_text)
                            .id_source("make_circle_radius_text")
                            .hint_text(live_mouse_radius.as_str())
                            .char_limit(32),
                    );
                    ui.label(tr!("common-m"));

                    if draft.focus_requested || !response.has_focus() {
                        response.request_focus();
                        draft.focus_requested = false;
                    }
                    if response.changed() {
                        draft.note_radius_text_changed(was_empty, cursor_screen_px);
                        changed = true;
                    }

                    let enter_pressed = ui.input(|input| input.key_pressed(egui::Key::Enter));
                    let escape_pressed = ui.input(|input| input.key_pressed(egui::Key::Escape));
                    if response.has_focus() && enter_pressed && draft.typed_radius().is_some() {
                        commit_typed_radius = true;
                    }
                    if response.has_focus() && escape_pressed {
                        if draft.radius_text.is_empty() {
                            cancel_center = true;
                        } else {
                            draft.radius_text.clear();
                            draft.typing_origin_screen_px = None;
                            draft.focus_requested = true;
                            changed = true;
                        }
                    }
                });
            });
        });

    if cancel_center {
        editor.circle_draft = None;
        changed = true;
    } else if commit_typed_radius {
        commands.push(UiCommand::CommitCircleTypedRadius);
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn draw_ui(
    root_ui: &mut egui::Ui,
    editor: &mut EditorState,
    document: &mut Document,
    project: &UiProjectView,
    block_models: &[OpenBlockModel],
    drill_holes: &[crate::model::drill_hole::OpenDrillHoleDataset],
    well_logs: &crate::model::geophysics::GeophysicsSession,
    commands: &mut Vec<UiCommand>,
    frame_context: UiFrameContext<'_>,
    canvas_rect_out: &mut egui::Rect,
) -> bool {
    let mut geometry_dirty = false;

    // Every schedule page writes its times through this; see
    // `schedule_periods::set_clock`.
    elements::schedule_periods::set_clock(project.schedule.periods().start_date);

    // The window background sits behind every panel, but its shape depends on
    // where the scene ends up, which is only known once they have all been
    // drawn. Reserve its place at the back of the frame now and fill it in at
    // the end: see `chrome::paint_window_background`.
    let window_background = root_ui.painter().add(egui::Shape::Noop);

    // The window's edges, over everything: Incline draws its own frame. See
    // `elements::title_bar`.
    elements::title_bar::draw_resize_edges(root_ui.ctx(), &editor.window_frame, commands);
    elements::title_bar::draw_window_border(root_ui.ctx(), &editor.window_frame);

    // --- Panel layout: compute rects for all fixed panels ---
    let project_active = project.has_active_project;
    let editing_enabled = project.has_active_project && !editor.fly_mode_enabled;

    // On macOS the File and Project dropdowns are in the system menu bar
    // (`mac.rs`) instead, but the bar itself is still drawn: the mark and the
    // workspace tabs have nowhere else to go.
    let (main_menu_rect, workspace_tabs) = crate::ui::elements::main_menu::draw_main_menu(root_ui, editor, project, commands);

    // --- Draw all toolbar panels ---
    // The status bar spans the window, so it is claimed first.
    let status_bar_rect = elements::status_bar::draw_status_bar(root_ui, editor, commands);

    // Everything between those two bars is a rounded region with a gap of
    // window background around it. The left and right window edges get half a
    // gap so they read like the seam between two regions; the top and bottom
    // do not, because what is there is the two bars, which are that same
    // background already - see `chrome::Gap`.
    chrome::claim_gap(root_ui, "chrome_window_edge", chrome::Gap::Sides);

    // The bar spans the window, so it is claimed before the explorer: the
    // column, the tools and the scene all start below it.
    let viewport_bar_rect = elements::viewport_bar::draw_viewport_bar(root_ui, editor, project, document, commands);
    // The open workspace tab stands on the bar's top edge.
    let workspace_tabs = workspace_tabs.map(|tabs| tabs.standing_on(chrome::region_rect(viewport_bar_rect).top()));
    // Planning's page tabs, across the window under the bar and over every
    // page, so they are claimed before anything below them too.
    let planning_tabs = if editor.active_workspace == state::Workspace::Planning {
        Some(elements::planning_tabs::draw_planning_tabs(root_ui, editor, commands))
    } else if editor.has_water_tabs() {
        // A workspace with water runs open has the same row, for their tabs.
        Some(elements::planning_tabs::draw_water_tabs(root_ui, editor, commands))
    } else {
        None
    };
    if planning_tabs.is_none() {
        // `Panel::show` creates one direct child of `root_ui`. Keep the root
        // auto-id sequence identical in the workspaces without this row, or
        // every panel drawn after it receives a different unique id.
        root_ui.skip_ahead_auto_ids(1);
    }
    let planning_tabs_bottom = planning_tabs.as_ref().map_or(f32::NEG_INFINITY, |tabs| tabs.rect.bottom());
    // Geology's polyline tools, a row of small cells under the bar and any
    // tabs, for as long as the left column is Geology's.
    let polyline_row = elements::toolbars::polyline_row_shown(editor).then(|| elements::toolbars::draw_polyline_row(root_ui, editor, editing_enabled, commands));
    if polyline_row.is_none() {
        // Keep the root auto-id sequence identical without it, as above.
        root_ui.skip_ahead_auto_ids(1);
    }
    let polyline_row_bottom = polyline_row.as_ref().map_or(f32::NEG_INFINITY, |row| row.rect.bottom());

    if editor.is_planning_setup() {
        let explorer = if editor.is_schedule_pane() {
            elements::explorer::ExplorerLayout::empty()
        } else {
            elements::explorer::draw_explorer(root_ui, editor, project, document, commands)
        };
        let console_rect = (editor.show_console && !editor.is_popped_out(state::PanelKind::Console)).then(|| {
            let available_height = root_ui.available_height();
            let toolbar_height = elements::toolbars::bottom_toolbar_height();
            let (console_min, console_max) = chrome::panel_size_limits(available_height - toolbar_height);
            elements::console::draw_console(root_ui, console_min, console_max, frame_context.console_snapshot, commands)
        });
        let console = console_rect.unwrap_or(egui::Rect::NOTHING);
        let setup_group = editor.setup_group;
        let planning_layout = if editor.is_schedule_gantt() {
            // The schedule pages arrange islands as the Setup steps do: a
            // toolbar across the top and the page under it, with the Gantt's
            // Inspector beside it.
            elements::schedule_gantt::draw_details(root_ui, editor, project, document, commands)
        } else if editor.is_schedule_charts() {
            elements::schedule_charts::draw_details(root_ui, editor, project, document, commands)
        } else if editor.is_schedule_calendar() {
            elements::schedule_calendar::draw_details(root_ui, editor, project, document, commands)
        } else {
            elements::planning_setup::draw_details(root_ui, editor, project, document, block_models, commands, setup_group)
        };
        dialogs::about::draw_about_dialog(root_ui, editor);
        elements::properties::draw_preferences(
            root_ui,
            editor,
            project.has_active_project.then_some((project.active_session, &project.modelling)),
            commands,
        );
        if editor.renaming_item.is_some() {
            dialogs::editing::draw_rename_dialog(root_ui, commands, editor);
        }
        #[cfg(target_arch = "wasm32")]
        let naming_browser_project = editor.naming_browser_project.is_some();
        #[cfg(not(target_arch = "wasm32"))]
        let naming_browser_project = false;
        if project.needs_startup_dialog && !naming_browser_project {
            dialogs::editing::draw_select_project_dialog(root_ui, project, main_menu_rect.bottom(), commands);
        }
        *canvas_rect_out = egui::Rect::ZERO;
        geometry_dirty |= draw_global_dialogs(
            root_ui,
            editor,
            document,
            project,
            block_models,
            drill_holes,
            egui::Rect::ZERO,
            frame_context.console_snapshot,
            commands,
        );
        let ctx = root_ui.ctx();
        chrome::paint_window_background(ctx, window_background, egui::Rect::ZERO);
        chrome::paint_regions(
            ctx,
            [viewport_bar_rect, console].into_iter().chain(explorer.regions).chain(planning_layout.regions),
            status_bar_rect,
        );
        chrome::paint_grips(ctx, planning_layout.grips);
        if let Some(tabs) = &planning_tabs {
            tabs.paint(ctx);
        }
        if let Some(tabs) = &workspace_tabs {
            tabs.paint(ctx);
        }
        chrome::paint_grips(
            ctx,
            explorer
                .grips
                .into_iter()
                .chain([chrome::Grip::new(console, chrome::Edge::Top, root_ui.scope_id().with(elements::console::PANEL_ID))]),
        );
        return geometry_dirty;
    }

    // A rain simulation's tab shows nothing of the project's, so it has no
    // explorer to choose from.
    let explorer = if editor.is_water_run() {
        // As for the optional panels below: keep the root auto-id sequence
        // the same whether or not this one is drawn.
        root_ui.skip_ahead_auto_ids(1);
        elements::explorer::ExplorerLayout::empty()
    } else {
        elements::explorer::draw_explorer(root_ui, editor, project, document, commands)
    };

    // The console belongs below the bottom toolbar. Reserve the toolbar's height
    // before showing the console so dragging it to its maximum cannot starve the
    // toolbar (or the side panels drawn afterward) of layout space.
    let console_rect = (editor.show_console && !editor.is_popped_out(state::PanelKind::Console)).then(|| {
        let available_height = root_ui.available_height();
        let toolbar_height = elements::toolbars::bottom_toolbar_height();
        let (console_min, console_max) = chrome::panel_size_limits(available_height - toolbar_height);
        elements::console::draw_console(root_ui, console_min, console_max, frame_context.console_snapshot, commands)
    });
    if console_rect.is_none() {
        // `Panel::show` creates one direct child of `root_ui`. Keep the root
        // auto-id sequence identical when this optional panel is absent, or
        // every panel drawn after it receives a different unique id.
        root_ui.skip_ahead_auto_ids(1);
    }

    // A rain simulation shows its own copy of a surface, with nothing to
    // measure, snap to or draw on: its tab has neither toolbar, only its
    // timeline.
    let (bottom_toolbar_rect, cursor_modes_centre) = if editor.is_water_run() {
        // As for the optional panels around it: keep the root auto-id
        // sequence the same whether or not this one is drawn.
        root_ui.skip_ahead_auto_ids(1);
        (egui::Rect::NOTHING, root_ui.ctx().content_rect().center().x)
    } else {
        elements::toolbars::draw_bottom_toolbar(root_ui, editor, commands)
    };
    let animation_timeline_rect = if editor.is_schedule_animation() {
        elements::schedule_animation::draw_timeline(root_ui, editor, document, &project.schedule, commands)
    } else if editor.is_water_run() {
        // A water run's timeline takes the same place under the viewport.
        elements::water::draw_timeline(root_ui, editor)
    } else {
        // As above: keep the root auto-id sequence the same whether or not
        // this optional panel is drawn, so leaving Animate does not renumber
        // every panel after it.
        root_ui.skip_ahead_auto_ids(1);
        egui::Rect::NOTHING
    };

    // The planning cut steps', Road Network's and Reserves' panels, down the
    // right edge. Claimed after the
    // two strips below it, so it stops at the bottom toolbar's top and they
    // carry on underneath it, and after the viewport bar, so it starts
    // directly under it.
    // Its regions and seams: one of each for an island, more for a column
    // of panes.
    let planning_island: Option<(Vec<egui::Rect>, Vec<chrome::Grip>)> = if editor.is_planning_cut_step() {
        let island = if editor.is_dig_strips_step() {
            elements::dig_strips::draw_panel(root_ui, editor, document, commands)
        } else {
            elements::blasting::draw_panel(root_ui, editor, document, commands)
        };
        Some((island.regions, vec![island.grip]))
    } else if editor.is_haulage_page() {
        let column = elements::haulage::draw_panel(root_ui, editor, document, project, commands);
        Some((column.regions, column.grips))
    } else if editor.is_solids_view() {
        let column = elements::solids_view::draw_panel(root_ui, editor, project, document);
        Some((column.regions, column.grips))
    } else {
        None
    };
    if planning_island.is_none() {
        // `Panel::show` creates one direct child of `root_ui`. Keep the root
        // auto-id sequence identical in the workspaces without this panel, or
        // every panel drawn after it receives a different unique id.
        root_ui.skip_ahead_auto_ids(1);
    }

    // Down the right edge. Claimed after the two strips below it, so it stops
    // at the bottom toolbar's top and they carry on underneath it, and after
    // the viewport bar, so it starts directly under it. Geology's own panel:
    // shown there on a per-session switch from its viewport bar run.
    let borehole_inspector_rect = (editor.active_workspace == state::Workspace::Geology && editor.show_borehole_inspector)
        .then(|| elements::borehole_inspector::draw_borehole_inspector(root_ui, editor, drill_holes, well_logs, commands));
    if borehole_inspector_rect.is_none() {
        // `Panel::show` creates one direct child of `root_ui`. Keep the root
        // auto-id sequence identical when this panel is absent, or every
        // panel drawn after it receives a different unique id.
        root_ui.skip_ahead_auto_ids(1);
    }

    // The drawing tools are a docked column between the explorer and the
    // scene, so they are claimed before the scene's rect is worked out: what
    // they leave is where it starts. The column is one region the full height
    // of the workspace, like the explorer beside it.
    let left_toolbar_rect = if editor.is_water_run() {
        root_ui.skip_ahead_auto_ids(1);
        egui::Rect::NOTHING
    } else {
        elements::toolbars::draw_left_toolbar(root_ui, editor, project, editing_enabled, project_active, commands)
    };

    // --- Compute canvas rect (area not occupied by panels) ---
    let canvas_bottom = console_rect.map_or_else(
        || status_bar_rect.top().min(bottom_toolbar_rect.top()).min(animation_timeline_rect.top()),
        |rect| status_bar_rect.top().min(bottom_toolbar_rect.top()).min(animation_timeline_rect.top()).min(rect.top()),
    );
    // The scene is a region like any other, so it takes the same gap around it
    // as its neighbours do.
    // What is left of the root ui is the canvas, so its edges are already
    // inside the window-edge gap the chrome claimed.
    let scene_claimed = egui::Rect::from_min_max(
        egui::pos2(
            root_ui.available_rect_before_wrap().left(),
            main_menu_rect.bottom().max(viewport_bar_rect.bottom()).max(planning_tabs_bottom).max(polyline_row_bottom),
        ),
        egui::pos2(root_ui.available_rect_before_wrap().right(), canvas_bottom),
    );
    let scene_rect = chrome::region_rect(scene_claimed);
    // The scene's own margin, claimed like the window's so a scroll over the
    // gap around the viewport reaches the interface rather than the camera.
    chrome::claim_gap(root_ui, "chrome_scene_edge", chrome::Gap::All);
    // Nothing is docked inside the scene any more, so the canvas is the whole
    // of it: what everything that floats - the dialogs, the gizmo, the labels
    // - lays itself out in.
    let canvas_rect = scene_rect;
    *canvas_rect_out = canvas_rect;

    // Draw first so later overlays paint above it.
    widgets::viewport::draw_section_grid(root_ui, editor, canvas_rect);

    // The reviews' fields and lines first, so the initiation cards - the
    // points the whole round is read from - stay on top of them.
    elements::blast::draw_blast_overlays(root_ui, editor, drill_holes, canvas_rect);
    draw_initiation_cards(root_ui, editor, canvas_rect);
    elements::field_animation::draw_field_animation(root_ui, editor, canvas_rect, commands);

    if let (Some(start), Some(end)) = (editor.selection_box_start_px, editor.selection_box_current_px) {
        // Box selection: left-to-right = cross select (dashed green), right-to-left = window select
        // (solid blue).
        let cross_select = end.0 > start.0;
        let box_color = if cross_select {
            egui::Color32::from_rgb(80, 220, 100) // green for cross/touch select
        } else {
            SELECTION_COLOR // theme colour for window select
        };
        let pixels_per_point = root_ui.ctx().pixels_per_point();
        let selection_rect = egui::Rect::from_two_pos(
            egui::pos2(start.0 / pixels_per_point, start.1 / pixels_per_point),
            egui::pos2(end.0 / pixels_per_point, end.1 / pixels_per_point),
        )
        .intersect(canvas_rect);
        root_ui
            .painter()
            .rect_filled(selection_rect, 0.0, egui::Color32::from_rgba_unmultiplied(box_color.r(), box_color.g(), box_color.b(), 14));
        if cross_select {
            // Dashed border for cross selection
            let painter = root_ui.painter();
            let dash = 6.0;
            let gap = 4.0;
            let stroke = egui::Stroke::new(1.0, box_color);
            let r = selection_rect;
            for seg in dashed_rect_segments(r, dash, gap) {
                painter.line_segment(seg, stroke);
            }
        } else {
            root_ui
                .painter()
                .rect_stroke(selection_rect, 0.0, egui::Stroke::new(1.0, box_color), egui::StrokeKind::Inside);
        }
    }

    // Exact geometry attached to the currently open Create Triangulation
    // failure. Segments identify the contributing breaklines; high-contrast
    // markers locate the degenerate endpoints or XY conflict itself.
    if editor.tri_create_failure.is_some() && (!editor.tri_create_diagnostic_segments_screen_px.is_empty() || !editor.tri_create_diagnostic_markers_screen_px.is_empty()) {
        let pixels_per_point = root_ui.ctx().pixels_per_point();
        let painter = root_ui.painter().with_clip_rect(canvas_rect);
        let conflict_color = egui::Color32::from_rgb(245, 65, 65);
        for [start, end] in &editor.tri_create_diagnostic_segments_screen_px {
            if let (Some(start), Some(end)) = (start, end) {
                let segment = [
                    egui::pos2(start.0 / pixels_per_point, start.1 / pixels_per_point),
                    egui::pos2(end.0 / pixels_per_point, end.1 / pixels_per_point),
                ];
                painter.line_segment(segment, egui::Stroke::new(5.0, egui::Color32::BLACK));
                painter.line_segment(segment, egui::Stroke::new(3.0, conflict_color));
            }
        }
        for &(x, y) in &editor.tri_create_diagnostic_markers_screen_px {
            let position = egui::pos2(x / pixels_per_point, y / pixels_per_point);
            painter.circle_filled(position, 9.0, conflict_color);
            painter.circle_filled(position, 5.0, egui::Color32::YELLOW);
            painter.circle_stroke(position, 9.0, egui::Stroke::new(1.5, egui::Color32::WHITE));
        }
    }

    // Where strings go wrong, from a refused build or a clean: one ring per
    // place, the same size at any zoom, a dark rim under a bright one so it
    // reads on either theme and over the blue of the selected strings.
    // The painted list is clustered and capped when the view changes, see
    // `EditorState::project_string_rings`; here it is only walked.
    if !editor.string_ring_cache.paint_px.is_empty() {
        const RING_RADIUS: f32 = crate::ui::state::STRING_RING_RADIUS;
        let pixels_per_point = root_ui.ctx().pixels_per_point();
        let painter = root_ui.painter().with_clip_rect(canvas_rect);
        for &(x, y) in &editor.string_ring_cache.paint_px {
            let position = egui::pos2(x / pixels_per_point, y / pixels_per_point);
            painter.circle_stroke(position, RING_RADIUS, egui::Stroke::new(5.0, egui::Color32::BLACK));
            painter.circle_stroke(position, RING_RADIUS, egui::Stroke::new(3.0, egui::Color32::from_rgb(255, 220, 0)));
        }
    }

    // Either translate tool: the Blender-style gizmo and the numeric delta
    // panel, over whichever selection the active one moves.
    // Geology's Nudge RL panel takes the dock while it holds a vertex, or
    // asks for one with nothing to move; a selection moved whole keeps the
    // Move panel and its Apply and Cancel.
    let nudge_shown = editor.nudge_panel_open && (editor.move_vertex_target.is_some() || !editor.move_tool_has_targets());
    if editor.move_tool_has_targets() {
        draw_move_gizmo(root_ui, editor);
        if !nudge_shown {
            dialogs::editing::draw_move_panel(root_ui, editor, commands, canvas_rect);
        }
    }
    if nudge_shown {
        let held_rl = editor
            .move_vertex_target
            .and_then(|(id, point)| crate::app::commands::drawing::move_tool::move_target_position(document.get_object(id)?, point))
            .map(|position| position.z);
        dialogs::editing::draw_nudge_panel(root_ui, editor, commands, canvas_rect, held_rl);
    }

    let stored_spacing = project.has_active_project.then_some(project.modelling.fill_spacing);
    dialogs::editing::draw_fill_segment_panel(root_ui, editor, stored_spacing, commands, canvas_rect);

    // A string being drawn in Geology: its typed next vertex.
    if editor.next_vertex_panel.is_some() {
        let has_layer = crate::app::commands::drawing::next_vertex::layer_takes_strings(document, editor.active_layer);
        dialogs::editing::draw_next_vertex_panel(root_ui, editor, has_layer, commands, canvas_rect);
    }

    // Rotate Collar: the two-ring gizmo and its angle panel, over the holes it
    // would turn.
    if editor.rotate_tool_has_targets() {
        draw_rotate_gizmo(root_ui, editor);
        dialogs::editing::draw_rotate_collar_panel(root_ui, editor, commands, canvas_rect);
    }

    // Chamfer tool: gizmo overlay + dock panel
    if editor.active_tool == ActiveTool::Chamfer {
        // Hover sphere: show on nearest valid corner before the user clicks one
        if let Some(hover_px) = editor.chamfer_hover_corner_px {
            let ppp = root_ui.ctx().pixels_per_point();
            let pos = egui::pos2(hover_px.0 / ppp, hover_px.1 / ppp);
            root_ui.painter().with_clip_rect(canvas_rect).circle_filled(pos, 6.0, egui::Color32::from_rgb(255, 220, 50));
        }

        // Draw the radius gizmo: cylinder+cone arrow always visible from the corner outward.
        if let Some(corner_px) = editor.chamfer_gizmo_corner_px {
            let ppp = root_ui.ctx().pixels_per_point();
            let corner = egui::pos2(corner_px.0 / ppp, corner_px.1 / ppp);
            let painter = root_ui.painter();
            let color = if editor.chamfer_gizmo_hovered || editor.chamfer_gizmo_drag_start_px.is_some() {
                egui::Color32::WHITE
            } else {
                egui::Color32::from_rgb(255, 200, 50)
            };
            const CORNER_R: f32 = 5.0;
            const STUB_LEN: f32 = 40.0;
            const SHAFT_W: f32 = 3.5;
            const HEAD_LEN: f32 = 12.0;
            const HEAD_W: f32 = 7.0;
            const HANDLE_R: f32 = 6.0;

            if let Some(handle_px) = editor.chamfer_gizmo_handle_px {
                let handle = egui::pos2(handle_px.0 / ppp, handle_px.1 / ppp);
                let raw_vec = handle - corner;
                // Use the edge stub direction when radius ≈ 0 so the arrow is still visible.
                let dir = if raw_vec.length() > 4.0 {
                    raw_vec.normalized()
                } else if let Some(ed) = editor.chamfer_gizmo_bisector_px {
                    egui::vec2(ed.0, ed.1).normalized()
                } else {
                    egui::vec2(1.0, 0.0)
                };
                let tip = if raw_vec.length() > STUB_LEN { handle } else { corner + dir * STUB_LEN };
                // Shaft starts just past the corner circle so it doesn't overlap it.
                let shaft_start = corner + dir * (CORNER_R + 1.0);
                let shaft_end = tip - dir * HEAD_LEN;
                if (shaft_end - shaft_start).length() > 1.0 {
                    painter.line_segment([shaft_start, shaft_end], egui::Stroke::new(SHAFT_W, color));
                }
                let perp = egui::vec2(-dir.y, dir.x);
                painter.add(egui::Shape::convex_polygon(
                    vec![tip, shaft_end + perp * HEAD_W, shaft_end - perp * HEAD_W],
                    color,
                    egui::Stroke::NONE,
                ));
                // Handle circle only when radius > 0 and handle is away from corner.
                if raw_vec.length() > 4.0 {
                    painter.circle_filled(handle, HANDLE_R, color);
                }
            } else if let Some(ed) = editor.chamfer_gizmo_bisector_px {
                let dir = egui::vec2(ed.0, ed.1).normalized();
                let shaft_start = corner + dir * (CORNER_R + 1.0);
                let tip = corner + dir * STUB_LEN;
                let shaft_end = tip - dir * HEAD_LEN;
                painter.line_segment([shaft_start, shaft_end], egui::Stroke::new(SHAFT_W, color));
                let perp = egui::vec2(-dir.y, dir.x);
                painter.add(egui::Shape::convex_polygon(
                    vec![tip, shaft_end + perp * HEAD_W, shaft_end - perp * HEAD_W],
                    color,
                    egui::Stroke::NONE,
                ));
            }
            painter.circle_filled(corner, CORNER_R, color);
        }

        // Draw the chamfer preview polyline. A segment is drawn only when
        // both of its adjacent source vertices are visible, so clipped
        // vertices cannot cause previews to connect nonadjacent points.
        if !editor.chamfer_preview_screen_px.is_empty() {
            let ppp = root_ui.ctx().pixels_per_point();
            let pts: Vec<Option<egui::Pos2>> = editor
                .chamfer_preview_screen_px
                .iter()
                .map(|point| point.map(|(x, y)| egui::pos2(x / ppp, y / ppp)))
                .collect();
            let painter = root_ui.painter().with_clip_rect(canvas_rect);
            let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 220, 0));
            let n = pts.len();
            for i in 0..n {
                if let (Some(a), Some(b)) = (pts[i], pts[(i + 1) % n]) {
                    painter.line_segment([a, b], stroke);
                }
            }
        }

        dialogs::editing::draw_chamfer_panel(root_ui, editor, commands, canvas_rect);
    }

    // Split At Points tool: vertex dots and selected split points
    if editor.active_tool == ActiveTool::SplitAtPoints {
        let ppp = root_ui.ctx().pixels_per_point();
        let painter = root_ui.painter().with_clip_rect(canvas_rect);

        for &(x, y) in editor.split_poly_verts_screen_px.iter().flatten() {
            painter.circle_filled(egui::pos2(x / ppp, y / ppp), 5.0, egui::Color32::WHITE);
        }

        for selected in editor.split_selected_verts.iter().flatten() {
            if let Some(&Some((x, y))) = editor.split_poly_verts_screen_px.get(*selected) {
                let pos = egui::pos2(x / ppp, y / ppp);
                painter.circle_filled(pos, 7.0, SELECTION_COLOR);
                painter.circle_stroke(pos, 8.5, egui::Stroke::new(1.5, egui::Color32::WHITE));
            }
        }
    }

    // Bezier tool: source span, vertex dots, control handles, and dashed preview.
    if editor.active_tool == ActiveTool::Bezier {
        let ppp = root_ui.ctx().pixels_per_point();
        let painter = root_ui.painter().with_clip_rect(canvas_rect);

        // The exact source path that Apply will remove.
        for pair in editor.bezier_span_screen_px.windows(2) {
            if let [Some(a), Some(b)] = pair {
                painter.line_segment(
                    [egui::pos2(a.0 / ppp, a.1 / ppp), egui::pos2(b.0 / ppp, b.1 / ppp)],
                    egui::Stroke::new(3.0, egui::Color32::from_rgb(255, 150, 50)),
                );
            }
        }

        // All polyline vertices as white dots
        for &(x, y) in editor.bezier_poly_verts_screen_px.iter().flatten() {
            painter.circle_filled(egui::pos2(x / ppp, y / ppp), 5.0, egui::Color32::WHITE);
        }

        // Selected vertices in selection colour
        for slot in 0..2usize {
            if let Some(vi) = editor.bezier_selected_verts[slot]
                && let Some(&Some((x, y))) = editor.bezier_poly_verts_screen_px.get(vi)
            {
                painter.circle_filled(egui::pos2(x / ppp, y / ppp), 7.0, SELECTION_COLOR);
            }
        }

        // Dashed yellow replacement curve; segments need both endpoints visible.
        if !editor.bezier_preview_screen_px.is_empty() {
            let pts: Vec<Option<egui::Pos2>> = editor
                .bezier_preview_screen_px
                .iter()
                .map(|point| point.map(|(x, y)| egui::pos2(x / ppp, y / ppp)))
                .collect();
            let dash_stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 220, 0));
            for pair in pts.windows(2) {
                if let [Some(a), Some(b)] = pair {
                    for seg in dashed_line_segments(*a, *b, 6.0, 4.0) {
                        painter.line_segment(seg, dash_stroke);
                    }
                }
            }
        }

        // Control point gizmos (only when both vertices are selected)
        if let (Some(cp1_px), Some(cp2_px)) = (editor.bezier_cp1_screen_px, editor.bezier_cp2_screen_px) {
            // Tangent lines from anchor vertices to control points
            if let Some(vi) = editor.bezier_selected_verts[0]
                && let Some(&Some(v_px)) = editor.bezier_poly_verts_screen_px.get(vi)
            {
                painter.line_segment(
                    [egui::pos2(v_px.0 / ppp, v_px.1 / ppp), egui::pos2(cp1_px.0 / ppp, cp1_px.1 / ppp)],
                    egui::Stroke::new(1.5, egui::Color32::from_rgba_unmultiplied(255, 150, 50, 200)),
                );
            }
            if let Some(vj) = editor.bezier_selected_verts[1]
                && let Some(&Some(v_px)) = editor.bezier_poly_verts_screen_px.get(vj)
            {
                painter.line_segment(
                    [egui::pos2(v_px.0 / ppp, v_px.1 / ppp), egui::pos2(cp2_px.0 / ppp, cp2_px.1 / ppp)],
                    egui::Stroke::new(1.5, egui::Color32::from_rgba_unmultiplied(50, 150, 255, 200)),
                );
            }

            const HANDLE_R: f32 = 6.0;
            let cp1_active = editor.bezier_hover_cp == Some(0) || editor.bezier_dragging_cp == Some(0);
            let cp2_active = editor.bezier_hover_cp == Some(1) || editor.bezier_dragging_cp == Some(1);
            let cp1_color = if cp1_active { egui::Color32::WHITE } else { egui::Color32::from_rgb(255, 150, 50) };
            let cp2_color = if cp2_active { egui::Color32::WHITE } else { egui::Color32::from_rgb(50, 150, 255) };

            let cp1_pos = egui::pos2(cp1_px.0 / ppp, cp1_px.1 / ppp);
            let cp2_pos = egui::pos2(cp2_px.0 / ppp, cp2_px.1 / ppp);
            painter.circle_stroke(cp1_pos, HANDLE_R, egui::Stroke::new(2.0, cp1_color));
            painter.circle_filled(cp1_pos, 3.5, cp1_color);
            painter.circle_stroke(cp2_pos, HANDLE_R, egui::Stroke::new(2.0, cp2_color));
            painter.circle_filled(cp2_pos, 3.5, cp2_color);
        }

        if editor.bezier_dialog_open {
            dialogs::editing::draw_bezier_panel(root_ui, editor, commands, canvas_rect);
        }
    }

    // --- Startup & global dialogs ---
    #[cfg(target_arch = "wasm32")]
    let naming_browser_project = editor.naming_browser_project.is_some();
    #[cfg(not(target_arch = "wasm32"))]
    let naming_browser_project = false;
    if project.needs_startup_dialog && !naming_browser_project {
        dialogs::editing::draw_select_project_dialog(root_ui, project, main_menu_rect.bottom(), commands);
    }
    dialogs::files::draw_vertical_exaggeration_dialog(root_ui, editor, canvas_rect);
    dialogs::video_export::draw_video_export_dialog(root_ui, editor, canvas_rect, commands);
    dialogs::files::draw_grid_options_dialog(root_ui, editor, canvas_rect);
    dialogs::editing::draw_move_to_layer_dialog(root_ui, editor, project, commands);
    dialogs::editing::draw_move_to_axis_dialog(root_ui, editor, commands);
    dialogs::editing::draw_insert_point_at_elevation_dialog(root_ui, editor, commands);
    dialogs::editing::draw_thin_strings_dialog(root_ui, editor, commands);
    dialogs::editing::draw_insert_point_at_spacing_dialog(root_ui, editor, commands);
    dialogs::editing::draw_smooth_strings_dialog(root_ui, editor, commands);
    dialogs::object_edit::draw_object_edit_dialog(root_ui, editor, commands);
    dialogs::about::draw_about_dialog(root_ui, editor);
    elements::properties::draw_preferences(
        root_ui,
        editor,
        project.has_active_project.then_some((project.active_session, &project.modelling)),
        commands,
    );
    // Laid out before the block-model card, which decides whether it keeps
    // its place along the bottom edge; drawn below, with the other overlays.
    let world_per_point = frame_context.world_per_physical_pixel.map(|scale| scale * f64::from(root_ui.ctx().pixels_per_point()));
    let scale_bar = widgets::viewport::ViewportScaleBar::new("viewport_scale_bar", canvas_rect).layout(root_ui.ctx(), world_per_point, editor.renderer_background_color);
    let scale_bar_shown = elements::properties::draw_block_model_controls(root_ui, editor, block_models, commands, canvas_rect, scale_bar.as_ref().map(|bar| bar.rect()));
    elements::properties::draw_prismoid_grid_legend(root_ui, editor, project, block_models, commands, canvas_rect);

    // --- Canvas right-click context menu ---
    if editor.canvas_context_menu_open
        && let Some((px, py)) = editor.canvas_context_menu_px
    {
        if editor.canvas_context_menu_recent {
            dialogs::editing::draw_recent_functions_context(root_ui, editor, project, commands, px, py);
        } else {
            dialogs::editing::draw_right_click_context(root_ui, editor, project, commands, &mut geometry_dirty, document, px, py);
        }
    }

    // --- Tool-specific dialogs ---

    geometry_dirty |= draw_circle_radius_input(root_ui, editor, commands, canvas_rect);

    dialogs::products::draw_new_product_dialog(root_ui, editor, commands);
    dialogs::products::draw_initiation_dialog(root_ui, editor, commands);

    // Create Layer
    if editor.new_layer_dialog_open {
        dialogs::editing::draw_create_layer_dialog(root_ui, commands, editor, project, canvas_rect);
    }

    // Rename an explorer item
    if editor.renaming_item.is_some() {
        dialogs::editing::draw_rename_dialog(root_ui, commands, editor);
    }

    // Drape to Topology
    if editor.active_tool == ActiveTool::DrapeToTopology {
        dialogs::editing::draw_drape_selection_panel(root_ui, editor, commands, canvas_rect);
    }

    // Offset Element
    if editor.active_tool == ActiveTool::OffsetElement && !editor.offset_dialog_open && !editor.offset_awaiting_side_pick {
        commands.push(UiCommand::OpenOffsetDialog);
    }
    if editor.offset_dialog_open {
        dialogs::editing::draw_offset_dialog(root_ui, commands, editor, canvas_rect);
    }
    if editor.offset_awaiting_side_pick && !editor.offset_preview_screen_px.is_empty() {
        let ppp = root_ui.ctx().pixels_per_point();
        // Entries stay index-aligned with the world arrays; a clipped vertex
        // is `None` so preview ranges never shift onto different vertices.
        let pts: Vec<Option<egui::Pos2>> = editor
            .offset_preview_screen_px
            .iter()
            .map(|point| point.map(|(x, y)| egui::pos2(x / ppp, y / ppp)))
            .collect();
        let painter = root_ui.painter().with_clip_rect(canvas_rect);
        let yellow = egui::Color32::from_rgb(255, 220, 0);
        let stroke = egui::Stroke::new(2.0, yellow);
        for &(start, end, closed) in &editor.offset_preview_ranges {
            if start >= end || end > pts.len() {
                continue;
            }
            for i in start..end {
                let next = if closed { start + ((i - start + 1) % (end - start)) } else { i + 1 };
                if next < end
                    && let (Some(a), Some(b)) = (pts[i], pts[next])
                {
                    painter.line_segment([a, b], stroke);
                }
            }
        }
    }

    if let Some(message) = viewport_message(editor) {
        ViewportLabel::new("viewport_tool_label", message, canvas_rect).show(root_ui.ctx());
    }
    // Slice view: config dock + top-down minimap
    if editor.slice_mode_enabled {
        dialogs::editing::draw_slice_panel(root_ui, editor, commands, canvas_rect);
        widgets::viewport::ViewportMiniMap::new("slice_minimap", canvas_rect)
            .below_gizmo(elements::cursors::orientation_gizmo_rect(canvas_rect))
            .show(root_ui.ctx(), editor, commands);
    }
    // Pit Design
    if editor.active_tool == ActiveTool::PitDesign {
        dialogs::pit_design::draw_pit_design_panel(root_ui, editor, project, commands, canvas_rect);
    }
    // Relimit Line
    if editor.active_tool == ActiveTool::RelimitLine
        && !editor.relimit_dialog_open
        && !editor.relimit_awaiting_source_pick
        && !editor.relimit_waiting_for_pick
        && !editor.relimit_confirming_end
    {
        commands.push(UiCommand::OpenRelimitDialog);
    }
    if editor.relimit_dialog_open {
        dialogs::editing::draw_relimit_dialog(root_ui, commands, editor, canvas_rect);
    }
    // Sphere on the chosen resize endpoint (absolute / relative modes)
    if let Some(ep_px) = editor.relimit_resize_end_px {
        let ppp = root_ui.ctx().pixels_per_point();
        let pos = egui::pos2(ep_px.0 / ppp, ep_px.1 / ppp);
        root_ui.painter().with_clip_rect(canvas_rect).circle_filled(pos, 7.0, egui::Color32::from_rgb(255, 220, 0));
    }
    if editor.relimit_confirming_end
        && let (Some(from), Some(to)) = (editor.relimit_preview_from_px, editor.relimit_preview_to_px)
    {
        let ppp = root_ui.ctx().pixels_per_point();
        let color = if editor.relimit_preview_is_extension {
            egui::Color32::from_rgb(255, 220, 0) // yellow = growing
        } else {
            egui::Color32::from_rgb(220, 60, 60) // red = shrinking
        };
        root_ui
            .painter()
            .with_clip_rect(canvas_rect)
            .line_segment([egui::pos2(from.0 / ppp, from.1 / ppp), egui::pos2(to.0 / ppp, to.1 / ppp)], egui::Stroke::new(2.5, color));
    }

    // Text editing
    if editor.text_editing_enabled {
        dialogs::editing::draw_text_edit_dialog(root_ui, commands, editor, &mut geometry_dirty, canvas_rect);
    }

    // Polyline finish (MakePoly)
    if editor.poly_finish_dialog {
        dialogs::editing::draw_finish_polyline_menu(root_ui, commands, editor);
    }

    if editor.haul_draw
        && editor.is_haulage_page()
        && root_ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary) && i.pointer.hover_pos().is_some_and(|p| canvas_rect.contains(p)))
    {
        commands.push(UiCommand::FinishHaulRoad);
    }
    if let Some(handle) = editor
        .tri_hover_handles
        .iter()
        .find(|id| matches!(id, crate::model::SceneEntityId::HaulRoad(_) | crate::model::SceneEntityId::HaulNode(_)))
        && let Some(pos) = root_ui.ctx().pointer_hover_pos().filter(|p| canvas_rect.contains(*p))
    {
        let network = document.haulage();
        let text = match *handle {
            crate::model::SceneEntityId::HaulRoad(id) => network.road(id).map(|r| {
                let points = network.points(r);
                let length: f64 = points.windows(2).map(|p| p[0].distance(p[1])).sum();
                let grade = points.windows(2).map(|p| crate::model::haulage::network::grade(p[0], p[1]).abs()).fold(0.0, f64::max);
                format!(
                    "{} · {:.0} m · {:.1}% · {}",
                    r.name,
                    length,
                    grade * 100.0,
                    r.speed_limit_kph.map(|v| format!("{v:.0} km/h")).unwrap_or_else(|| tr!("haul-unlimited"))
                )
            }),
            crate::model::SceneEntityId::HaulNode(id) => network.node(id).map(|n| {
                format!(
                    "{} · {:.1} m RL · {}",
                    elements::haulage::role_label(&project.haul_destinations, n.role),
                    n.pos.z,
                    tr!("haul-drag-hint")
                )
            }),
            _ => None,
        };
        if let Some(text) = text {
            let painter = root_ui.painter().with_clip_rect(canvas_rect);
            let galley = painter.layout_no_wrap(text, egui::FontId::proportional(12.0), root_ui.visuals().text_color());
            let rect = egui::Rect::from_min_size(pos + egui::vec2(12.0, 18.0), galley.size() + egui::vec2(12.0, 8.0));
            painter.rect_filled(rect, widgets::toolbar::GROUP_CORNER_RADIUS, root_ui.visuals().window_fill());
            painter.galley(rect.min + egui::vec2(6.0, 4.0), galley, root_ui.visuals().text_color());
        }
    }
    let mut space = LabelSpace::new(canvas_rect, machine_icon_rects(root_ui, editor));
    draw_haul_pin_labels(root_ui, editor, project, document, canvas_rect, &mut space);
    // Under the flows' read-out, which is what the pointer is asking for.
    draw_machine_icons(root_ui, editor, canvas_rect);
    draw_machine_labels(root_ui, editor, &project.schedule, canvas_rect, &mut space);
    draw_haul_flows(root_ui, editor, canvas_rect);
    dialogs::pit_design::draw_pit_ground_tag(root_ui, editor, canvas_rect);
    if editor.is_schedule_animation()
        && let Some(frame) = editor.video_export_frame
    {
        draw_video_frame_marker(root_ui, frame, canvas_rect);
    }
    // --- Canvas overlays ---

    // Orbit marker (clipped to the 3D viewport)
    if let Some((ox, oy)) = frame_context.orbit_marker {
        elements::cursors::draw_orbit_marker(root_ui, ox, oy, canvas_rect);
    }
    if let Some((cx, cy)) = frame_context.rotation_centre {
        elements::cursors::draw_rotation_centre_marker(root_ui, cx, cy, canvas_rect);
    }

    let gizmo = elements::cursors::draw_orientation_gizmo(
        root_ui,
        egui::Id::unique("world_orientation_gizmo"),
        canvas_rect,
        frame_context.camera_forward,
        frame_context.camera_up,
        editor.slice_mode_enabled,
    );
    if let Some(view) = gizmo.clicked {
        commands.push(UiCommand::SetStandardView(view));
    }

    if editor.is_planning_cut_step() && editor.cut_labels() {
        let painter = root_ui.painter().with_clip_rect(canvas_rect);
        let scale = root_ui.ctx().pixels_per_point();
        for (name, (x, y), selected) in &editor.blast_labels {
            let center = egui::pos2(x / scale, y / scale);
            let galley = painter.layout_no_wrap(
                name.clone(),
                egui::FontId::proportional(15.0),
                if *selected { egui::Color32::from_rgb(255, 190, 40) } else { egui::Color32::WHITE },
            );
            let rect = egui::Rect::from_center_size(center, galley.size());
            painter.rect_filled(rect.expand2(egui::vec2(5.0, 3.0)), 3.0, egui::Color32::from_black_alpha(190));
            painter.galley(rect.min, galley, egui::Color32::WHITE);
        }
    }

    // The drawn cursor, and with it the decision to hide the system pointer.
    // It goes after everything that floats over the scene, because the areas
    // it asks about have to have registered themselves first, and because the
    // cursor egui reports for the frame is whoever asked last.
    elements::cursors::draw_tool_cursor(root_ui.ctx(), editor, canvas_rect, frame_context.camera_active);

    if scale_bar_shown && let Some(scale_bar) = scale_bar {
        scale_bar.show(root_ui.ctx());
    }

    geometry_dirty |= draw_global_dialogs(
        root_ui,
        editor,
        document,
        project,
        block_models,
        drill_holes,
        canvas_rect,
        frame_context.console_snapshot,
        commands,
    );

    // --- Window chrome ---
    // Last, so the corner masks cut back everything the regions drew into
    // their corners - nested panel fills, the tree's banding, the scene and
    // its overlays alike.
    let ctx = root_ui.ctx().clone();
    chrome::paint_window_background(&ctx, window_background, scene_rect);
    let console_claimed = console_rect.unwrap_or(egui::Rect::NOTHING);
    let (planning_regions, planning_grips) = planning_island.unwrap_or_default();
    let borehole_inspector_claimed = borehole_inspector_rect.unwrap_or(egui::Rect::NOTHING);
    chrome::paint_regions(
        &ctx,
        [
            viewport_bar_rect,
            left_toolbar_rect,
            bottom_toolbar_rect,
            animation_timeline_rect,
            console_claimed,
            borehole_inspector_claimed,
            scene_claimed,
        ]
        .into_iter()
        .chain(explorer.regions)
        .chain(planning_regions),
        status_bar_rect,
    );
    // Centre the explorer resize grip on its full-height column.
    let panel_id = |salt: &str| root_ui.scope_id().with(salt);
    chrome::paint_grips(
        &ctx,
        explorer
            .grips
            .into_iter()
            .chain([
                chrome::Grip::new(console_claimed, chrome::Edge::Top, panel_id(elements::console::PANEL_ID)).centred_at_x(cursor_modes_centre),
                chrome::Grip::new(borehole_inspector_claimed, chrome::Edge::Left, panel_id(elements::borehole_inspector::PANEL_ID)),
            ])
            // The island names its own seam, so the grip lights up for whichever
            // of the right-edge panels the workspace drew.
            .chain(planning_grips),
    );
    // Over the regions' chrome: the open workspace tab reaches down through
    // the gap to the viewport bar under it, and Planning's tabs sit in the
    // gap between two regions, whose seam bands would square their tiles off,
    // as they would Geology's polyline row's cells.
    if let Some(tabs) = &planning_tabs {
        tabs.paint(&ctx);
    }
    if let Some(row) = &polyline_row {
        row.paint();
    }
    if let Some(tabs) = &workspace_tabs {
        tabs.paint(&ctx);
    }

    geometry_dirty
}

/// How tall an initiation delay card stands in world units, measured at the
/// collar it labels. Sized against blast pattern spacing, so a card reads as a
/// tag on the pattern rather than as a fixture of the window.
const INITIATION_CARD_WORLD_HEIGHT: f32 = 2.0;
/// The card height the proportions in `draw_initiation_cards` are written at:
/// scale 1.0 reproduces the fixed-size card exactly.
const INITIATION_CARD_BASE_HEIGHT_POINTS: f32 = 22.0;
/// Below this the delay is unreadable, so the card is dropped rather than
/// drawn as a smear.
const INITIATION_CARD_MIN_HEIGHT_POINTS: f32 = 7.0;
/// The box keeps growing past this, but the glyphs stop, to bound how much
/// font atlas a deep zoom can ask for.
const INITIATION_CARD_MAX_FONT_POINTS: f32 = 96.0;

/// Paint each initiation as a compact red delay card above its collar. This is
/// egui geometry rather than scene geometry, so triangulations can never hide
/// the number the user needs to read.
///
/// The card belongs to the pattern rather than to the screen, so it is sized
/// in world units - [`INITIATION_CARD_WORLD_HEIGHT`] tall at the collar it labels - and
/// grows and shrinks with the collars around it as the view zooms.
fn draw_initiation_cards(ui: &egui::Ui, editor: &EditorState, canvas_rect: egui::Rect) {
    if editor.active_workspace != state::Workspace::DrillAndBlast {
        return;
    }
    let pixels_per_point = ui.ctx().pixels_per_point();
    let painter = ui.painter().with_clip_rect(canvas_rect);
    let fill = egui::Color32::from_rgb(205, 43, 52);
    let stroke_color = egui::Color32::from_rgb(112, 18, 25);
    for card in &editor.initiation_cards {
        // How much the card is stretched from the proportions below, which are
        // written at the size it used to be pinned to.
        let scale = card.px_per_world / pixels_per_point * INITIATION_CARD_WORLD_HEIGHT / INITIATION_CARD_BASE_HEIGHT_POINTS;
        if scale * INITIATION_CARD_BASE_HEIGHT_POINTS < INITIATION_CARD_MIN_HEIGHT_POINTS {
            // Zoomed out far enough that the number could not be read anyway,
            // and a pattern's worth of them would only be clutter.
            continue;
        }
        let collar = egui::pos2(card.screen_px.0 / pixels_per_point, card.screen_px.1 / pixels_per_point);
        let label = format!("{} ms", card.delay_ms);
        // Quantised: egui builds a font atlas entry per distinct size, so a
        // size that varied continuously would rebuild it throughout a zoom.
        let font = egui::FontId::proportional((12.0 * scale).round().clamp(INITIATION_CARD_MIN_HEIGHT_POINTS, INITIATION_CARD_MAX_FONT_POINTS));
        let galley = painter.layout_no_wrap(label, font, egui::Color32::WHITE);
        let size = egui::vec2((galley.size().x + 14.0 * scale).max(38.0 * scale), INITIATION_CARD_BASE_HEIGHT_POINTS * scale);
        let rect = egui::Rect::from_center_size(collar - egui::vec2(0.0, 20.0 * scale), size);
        let stroke = egui::Stroke::new(scale.max(1.0), stroke_color);
        let pointer = vec![
            egui::pos2(collar.x - 4.0 * scale, rect.bottom() - stroke.width),
            egui::pos2(collar.x + 4.0 * scale, rect.bottom() - stroke.width),
            egui::pos2(collar.x, collar.y - 6.0 * scale),
        ];
        painter.add(egui::Shape::convex_polygon(pointer, fill, stroke));
        painter.rect(rect, 3.0 * scale, fill, stroke, egui::StrokeKind::Inside);
        painter.galley(rect.center() - galley.size() * 0.5, galley, egui::Color32::WHITE);
    }
}

/// Draw dialogs after the workspace so modal lifecycle state is never hidden.
/// These dialogs are global application state even when their contents refer
/// to workspace data.
#[allow(clippy::too_many_arguments, reason = "the dialogs' shared inputs, as draw_ui's; the canvas is what a Results window covers")]
fn draw_global_dialogs(
    root_ui: &mut egui::Ui,
    editor: &mut EditorState,
    document: &mut Document,
    project: &UiProjectView,
    block_models: &[OpenBlockModel],
    drill_holes: &[crate::model::drill_hole::OpenDrillHoleDataset],
    canvas_rect: egui::Rect,
    console_snapshot: &crate::logging::ConsoleSnapshot,
    commands: &mut Vec<UiCommand>,
) -> bool {
    let mut geometry_dirty = false;
    dialogs::alerts::draw_alert_dialog(root_ui, editor, console_snapshot);
    #[cfg(target_arch = "wasm32")]
    dialogs::editing::draw_name_browser_project_dialog(root_ui, commands, editor);
    // An Improve run goes on whichever page is open, and so does its card.
    elements::improve_progress::draw_improve_card(root_ui, editor, commands);
    dialogs::survey::draw_definitions_dialog(root_ui, editor, commands);
    dialogs::survey::draw_transform_dialog(root_ui, editor, project.has_active_project, commands);
    dialogs::drill_hole::draw_drill_hole_color_dialog(root_ui, editor, drill_holes, commands);
    dialogs::drill_hole::draw_seam_rename_dialog(root_ui, editor, drill_holes, commands);
    dialogs::drill_hole::draw_name_shift_dialog(root_ui, editor, drill_holes, commands);
    dialogs::drill_hole::draw_boundary_move_dialog(root_ui, editor, drill_holes, commands);
    dialogs::drill_hole::draw_interval_insert_dialog(root_ui, editor, drill_holes, commands);
    dialogs::drill_hole::draw_interval_delete_dialog(root_ui, editor, drill_holes, commands);
    dialogs::reference_points::draw_reference_points_dialog(root_ui, editor, drill_holes, commands);
    dialogs::reference_surface::draw_reference_surface_dialog(root_ui, editor, project, commands);
    dialogs::thickness_points::draw_thickness_points_dialog(root_ui, editor, drill_holes, project, commands);
    dialogs::thickness_points::draw_thickness_table(root_ui, editor);
    dialogs::thickness_points::draw_hole_misfit_dialog(root_ui, editor, drill_holes, project, commands);
    dialogs::thickness_points::draw_hole_misfit_table(root_ui, editor);
    dialogs::thickness_points::draw_seam_surface_dialog(root_ui, editor, project, commands);
    dialogs::thickness_points::draw_seam_table(root_ui, editor);
    geometry_dirty |= dialogs::drill_pattern::draw_drill_pattern_dialog(root_ui, editor, document, commands);
    dialogs::charging::draw_charge_product_dialog(root_ui, editor, commands);
    dialogs::charging::draw_charge_rule_dialog(root_ui, editor, drill_holes, commands);
    dialogs::charging::draw_delete_blast_item_dialog(root_ui, editor, commands);

    // Exit confirmation
    if editor.exit_confirm_open {
        dialogs::confirmations::draw_exit_confirm_dialog(root_ui, commands, editor);
    }

    if editor.replace_project_confirm_open {
        dialogs::confirmations::draw_replace_project_dialog(root_ui, commands, editor);
    }

    if editor.lossy_save_confirm_open {
        dialogs::confirmations::draw_lossy_save_dialog(root_ui, commands, editor, project);
    }

    elements::haulage::draw_promote_dialog(root_ui, editor, project, commands);

    // Delete selection confirmation
    if editor.delete_confirm_open {
        dialogs::confirmations::draw_delete_confirm_dialog(root_ui, commands, editor);
    }

    // Delete layer confirmation
    if editor.pending_delete_layer.is_some() {
        dialogs::confirmations::draw_delete_layer_confirm_dialog(root_ui, commands, editor);
    }

    // Delete explorer item confirmation (triangulation, raster, point cloud, block model, drill hole)
    if editor.pending_delete_item.is_some() {
        dialogs::confirmations::draw_delete_item_confirm_dialog(root_ui, commands, editor);
    }

    // Delete several explorer rows at once
    if editor.pending_delete_rows.is_some() {
        dialogs::confirmations::draw_delete_rows_confirm_dialog(root_ui, commands, editor);
    }

    // Delete delay product confirmation
    if editor.pending_delete_delay_product.is_some() {
        dialogs::confirmations::draw_delete_delay_product_dialog(root_ui, commands, editor);
    }

    // Dirty project close confirmation
    if editor.pending_close_project.is_some() {
        dialogs::confirmations::draw_close_project_dialog(root_ui, commands, editor, project);
    }

    // Dirty project discard-changes confirmation
    if editor.pending_discard_project.is_some() {
        #[cfg(not(target_arch = "wasm32"))]
        dialogs::confirmations::draw_discard_project_dialog(root_ui, commands, editor, project);
    }

    // Dirty layer discard-changes confirmation
    if editor.pending_discard_layer.is_some() {
        #[cfg(not(target_arch = "wasm32"))]
        dialogs::confirmations::draw_discard_layer_dialog(root_ui, commands, editor);
    }

    // Create Triangulation (always mark geometry dirty while open)
    if editor.tri_create_open {
        geometry_dirty = true;
        dialogs::triangulation::draw_tri_create_main_dialog(root_ui, editor, document, commands);
    }

    if editor.tri_create_failure.is_some() {
        dialogs::triangulation::draw_tri_create_failure_dialog(root_ui, editor, commands);
    }

    if editor.tri_cut_poly_open {
        dialogs::triangulation::draw_cut_poly_dialog(root_ui, editor, document, project, commands);
    }

    if editor.tri_cut_z_open {
        dialogs::triangulation::draw_cut_z_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_cut_surface_open {
        dialogs::triangulation::draw_cut_surface_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_prismoid_trim_open {
        dialogs::triangulation::draw_trim_prismoid_grids_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_cut_to_open {
        dialogs::triangulation::draw_cut_to_surface_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_prismoid_open {
        dialogs::triangulation::draw_build_prismoid_grid_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_strata_open {
        dialogs::triangulation::draw_build_strata_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_prismoid_qualities_open {
        dialogs::triangulation::draw_add_prismoid_qualities_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_prismoid_surface_open {
        dialogs::triangulation::draw_prismoid_grid_surface_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_prismoid_difference_open {
        dialogs::triangulation::draw_difference_prismoid_grids_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_prismoid_mask_open {
        dialogs::triangulation::draw_mask_prismoid_grid_dialog(root_ui, editor, document, project, commands);
    }

    if editor.tri_prismoid_block_open {
        dialogs::triangulation::draw_prismoid_block_model_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_solid_open {
        dialogs::triangulation::draw_build_solid_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_cut_pitshell_open {
        dialogs::triangulation::draw_cut_topology_to_pit_shell_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_include_solid_open {
        dialogs::triangulation::draw_include_solid_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_difference_open {
        dialogs::triangulation::draw_difference_surfaces_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_merge_open {
        dialogs::triangulation::draw_merge_surfaces_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_clean_open {
        dialogs::triangulation::draw_clean_surface_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_smooth_open {
        dialogs::triangulation::draw_smooth_surface_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_join_open {
        dialogs::triangulation::draw_join_surfaces_dialog(root_ui, editor, project, commands);
    }

    if editor.tri_contour_open {
        dialogs::triangulation::draw_contour_dialog(root_ui, editor, project, commands);
    }
    if editor.simplify_dialog.open {
        dialogs::triangulation::draw_simplify_dialog(root_ui, editor, project, commands);
    }

    if editor.water_dialog.open {
        dialogs::triangulation::draw_water_dialog(root_ui, editor, project, commands);
    }
    if editor.point_cloud_tin_open {
        dialogs::triangulation::draw_point_cloud_tin_dialog(root_ui, editor, project, commands);
    }
    if editor.point_cloud_join_open {
        dialogs::point_cloud::draw_point_cloud_join_dialog(root_ui, editor, project, commands);
    }
    if editor.point_cloud_classify_open {
        dialogs::point_cloud::draw_point_cloud_classify_dialog(root_ui, editor, project, commands);
    }
    if editor.triangulation_pick_target.is_some() {
        dialogs::triangulation::draw_triangulation_pick_prompt(root_ui, editor);
    }
    dialogs::selection_pick::draw_selection_pick_prompt(root_ui, editor, commands);
    if editor.block_model_create_open {
        elements::block_model::draw_create_block_model_dialog(root_ui, editor, drill_holes, commands);
    }
    dialogs::optimization::draw_optimization_dialogs(root_ui, editor, block_models, project, canvas_rect, commands);
    widgets::toast::draw_toasts(root_ui.ctx(), &mut editor.toasts);
    if editor.ore_triangulation_open {
        elements::block_model::draw_ore_triangulation_dialog(root_ui, editor, block_models, commands);
    }
    if editor.regular_block_model_open {
        elements::block_model::draw_create_regular_block_model_dialog(root_ui, editor, project, commands);
    }

    // import export menus
    dialogs::import_export::draw_import_menu(root_ui, editor, project, commands);
    dialogs::import_export::draw_export_menu(root_ui, editor, project, drill_holes, commands);

    geometry_dirty
}

/// Generate dashed line segments along the four edges of a rect.
/// Returns pairs of `[Pos2; 2]` suitable for `painter.line_segment`.
fn dashed_rect_segments(r: egui::Rect, dash: f32, gap: f32) -> Vec<[egui::Pos2; 2]> {
    let mut segs = Vec::new();
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        let total = (b - a).length();
        let step = dash + gap;
        let mut t = 0.0f32;
        while t < total {
            let t_end = (t + dash).min(total);
            let frac_a = t / total;
            let frac_b = t_end / total;
            segs.push([a + (b - a) * frac_a, a + (b - a) * frac_b]);
            t += step;
        }
    }
    segs
}

fn dashed_line_segments(start: egui::Pos2, end: egui::Pos2, dash: f32, gap: f32) -> Vec<[egui::Pos2; 2]> {
    let delta = end - start;
    let length = delta.length();
    if length <= 0.0 {
        return Vec::new();
    }
    let dir = delta / length;
    let mut segments = Vec::new();
    let mut t = 0.0;
    while t < length {
        let a = start + dir * t;
        let b = start + dir * (t + dash).min(length);
        segments.push([a, b]);
        t += dash + gap;
    }
    segments
}

/// Axis colours, following the near-universal CAD convention: X red, Y green,
/// Z blue. Each is desaturated off the primary so three saturated handles never
/// sit against the scene at once.
const GIZMO_AXIS_COLORS: [egui::Color32; 3] = [
    egui::Color32::from_rgb(250, 58, 86),
    egui::Color32::from_rgb(132, 214, 10),
    egui::Color32::from_rgb(46, 138, 248),
];
/// Opacity of an idle handle; a hovered or dragged one goes fully opaque.
pub(crate) const GIZMO_IDLE_ALPHA: f32 = 0.6;
pub(crate) const GIZMO_HEAD_LENGTH: f32 = 13.0;
pub(crate) const GIZMO_HEAD_HALF_WIDTH: f32 = 4.5;

pub(crate) fn gizmo_color(color: egui::Color32, alpha: f32) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (alpha.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Draw the Move tool's translate gizmo: three foreshortened axis arrows, a
/// plane handle per axis pair, and a view-aligned ring at the centre. Handles
/// fade out as they turn towards the camera, so facing an axis head-on thins
/// the gizmo down instead of scattering it.
fn draw_move_gizmo(root_ui: &egui::Ui, editor: &EditorState) {
    let gizmo = &editor.move_gizmo;
    let Some(center_px) = gizmo.center_px else {
        return;
    };
    let ppp = root_ui.ctx().pixels_per_point();
    let to_pos = |point: (f32, f32)| egui::pos2(point.0 / ppp, point.1 / ppp);
    let center = to_pos(center_px);
    let ring_radius = gizmo.ring_radius_px / ppp;
    let painter = root_ui.painter();

    // Plane handles sit under the arrows and take the colour of the axis they
    // are normal to, as in Blender.
    for (index, normal_axis) in [2usize, 1, 0].into_iter().enumerate() {
        let fade = gizmo.plane_fade[index];
        let Some(quad) = gizmo.plane_quad_px[index] else {
            continue;
        };
        if fade <= 0.0 {
            continue;
        }
        let is_active = editor.move_gizmo_hovered_plane == Some(index as u8) || editor.gizmo_drag_plane_index == Some(index as u8);
        let color = if is_active { egui::Color32::WHITE } else { GIZMO_AXIS_COLORS[normal_axis] };
        let alpha = if is_active { fade } else { fade * GIZMO_IDLE_ALPHA };
        let points = quad.map(to_pos).to_vec();
        painter.add(egui::Shape::convex_polygon(
            points,
            gizmo_color(color, alpha * 0.5),
            egui::Stroke::new(if is_active { 2.0 } else { 1.0 }, gizmo_color(color, alpha)),
        ));
    }

    // View-aligned ring: drags translate in the camera plane.
    let ring_active = editor.move_gizmo_hovered_plane == Some(state::MOVE_GIZMO_VIEW_PLANE) || editor.gizmo_drag_plane_index == Some(state::MOVE_GIZMO_VIEW_PLANE);
    let ring_alpha = if ring_active { 1.0 } else { GIZMO_IDLE_ALPHA };
    painter.circle_stroke(
        center,
        ring_radius,
        egui::Stroke::new(if ring_active { 2.5 } else { 1.8 }, gizmo_color(egui::Color32::WHITE, ring_alpha)),
    );

    for (index, axis_color) in GIZMO_AXIS_COLORS.into_iter().enumerate() {
        let fade = gizmo.axis_fade[index];
        let Some(tip_px) = gizmo.axis_tip_px[index] else {
            continue;
        };
        if fade <= 0.0 {
            continue;
        }
        let tip = to_pos(tip_px);
        let delta = tip - center;
        let length = delta.length();
        // Nothing legible is left once the arrow no longer clears the ring.
        if length <= ring_radius + 2.0 {
            continue;
        }
        let direction = delta / length;
        let perpendicular = egui::vec2(-direction.y, direction.x);
        let start = center + direction * ring_radius;
        let head_length = GIZMO_HEAD_LENGTH.min(length - ring_radius);
        let head_base = tip - direction * head_length;

        let is_active = editor.move_gizmo_hovered_axis == Some(index as u8) || editor.gizmo_drag_axis_index == Some(index as u8);
        let color = if is_active { egui::Color32::WHITE } else { axis_color };
        let alpha = if is_active { fade } else { fade * GIZMO_IDLE_ALPHA };
        let drawn = gizmo_color(color, alpha);
        if head_base.distance(start) > 0.5 {
            painter.line_segment([start, head_base], egui::Stroke::new(if is_active { 3.0 } else { 2.0 }, drawn));
        }
        let half_width = GIZMO_HEAD_HALF_WIDTH * if is_active { 1.15 } else { 1.0 };
        painter.add(egui::Shape::convex_polygon(
            vec![tip, head_base + perpendicular * half_width, head_base - perpendicular * half_width],
            drawn,
            egui::Stroke::NONE,
        ));
    }
}

/// Ring colours for the Rotate Collar gizmo, azimuth then dip.
///
/// Azimuth takes the Z colour because it is a turn about Z, and the whole of
/// what it changes is a bearing on the flat. Dip takes amber rather than an
/// axis colour: the axis it turns about is not a world axis at all - it swings
/// with the bearing - so naming it after one would be a lie.
pub(crate) const ROTATE_RING_COLORS: [egui::Color32; 2] = [GIZMO_AXIS_COLORS[2], egui::Color32::from_rgb(247, 168, 34)];

/// Draw the Rotate Collar gizmo: an azimuth ring lying flat and a dip ring
/// standing in the vertical plane the holes point along, with a dot at the
/// centre marking the collars they turn about.
///
/// There is no third ring. A hole is a cylinder, so a spin about its own axis
/// is not something that can be drilled differently.
fn draw_rotate_gizmo(root_ui: &egui::Ui, editor: &EditorState) {
    use state::{ROTATE_GIZMO_AZIMUTH_RING, ROTATE_GIZMO_DIP_RING};
    let gizmo = &editor.rotate_gizmo;
    let Some(center_px) = gizmo.center_px else {
        return;
    };
    let ppp = root_ui.ctx().pixels_per_point();
    let to_pos = |point: (f32, f32)| egui::pos2(point.0 / ppp, point.1 / ppp);
    let painter = root_ui.painter();

    // The dip ring is drawn last so it reads as standing in front where the
    // two cross, which is the way round they are stacked in world space from
    // most working viewpoints.
    for ring in [ROTATE_GIZMO_AZIMUTH_RING, ROTATE_GIZMO_DIP_RING] {
        let index = usize::from(ring);
        let fade = gizmo.ring_fade[index];
        let points = &gizmo.ring_px[index];
        if fade <= 0.0 || points.len() < 2 {
            continue;
        }
        let is_active = editor.rotate_gizmo_hovered_ring == Some(ring) || editor.rotate_gizmo_drag_ring == Some(ring);
        let color = if is_active { egui::Color32::WHITE } else { ROTATE_RING_COLORS[index] };
        let alpha = if is_active { fade } else { fade * GIZMO_IDLE_ALPHA };
        let stroke = egui::Stroke::new(if is_active { 3.0 } else { 2.0 }, gizmo_color(color, alpha));
        let mut path: Vec<egui::Pos2> = points.iter().copied().map(to_pos).collect();
        // Close the loop by repeating the first sample: a ring is a closed
        // curve, and `line` draws an open one.
        path.push(path[0]);
        painter.add(egui::Shape::line(path, stroke));
    }

    // The collars themselves are the pivots; this only marks where the gizmo
    // is anchored, so it stays small and stays neutral.
    painter.circle_filled(to_pos(center_px), 3.0, gizmo_color(egui::Color32::WHITE, GIZMO_IDLE_ALPHA));
}

/// Build an `egui::Visuals` set with selection styling applied to the given theme.
/// The scene's clear colour in the `dark_mode` theme, as linear RGBA: the
/// panel surface, so with the regions rounded off around it the viewport is
/// one more island rather than a hole in the window.
pub(crate) fn scene_background_color(dark_mode: bool) -> [f32; 4] {
    let fill = theme_visuals(dark_mode, SELECTION_COLOR).panel_fill;
    let linear = crate::rendering::color::byte_to_linear_rgba;
    [linear(fill.r()), linear(fill.g()), linear(fill.b()), 1.0]
}

/// The look a window has before any preference changes it, for a surface
/// drawn with no window to match.
pub(crate) fn default_visuals() -> egui::Visuals {
    theme_visuals(false, SELECTION_COLOR)
}

fn theme_visuals(dark_mode: bool, selection_color: egui::Color32) -> egui::Visuals {
    let mut visuals = if dark_mode { egui::Visuals::dark() } else { egui::Visuals::light() };
    visuals.selection.bg_fill = selection_color.gamma_multiply(0.35);
    visuals.selection.stroke.color = selection_color;
    // Incline Design's UI is flat: no drop shadows on windows, popups, or menus.
    visuals.window_shadow = egui::epaint::Shadow::NONE;
    visuals.popup_shadow = egui::epaint::Shadow::NONE;
    // egui 0.37 rounds its stock widgets at 4-6; the window keeps one radius.
    let stock = &mut visuals.widgets;
    for state in [&mut stock.noninteractive, &mut stock.inactive, &mut stock.hovered, &mut stock.active, &mut stock.open] {
        state.corner_radius = egui::CornerRadius::same(widgets::toolbar::GROUP_CORNER_RADIUS);
    }
    if dark_mode {
        // egui 0.37 darkened dark-mode button fills and brightened their text;
        // keep the earlier greys the house widgets were tuned against.
        stock.inactive.weak_bg_fill = egui::Color32::from_gray(60);
        stock.inactive.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(180));
        stock.hovered.weak_bg_fill = egui::Color32::from_gray(70);
        stock.hovered.fg_stroke = egui::Stroke::new(1.5, egui::Color32::from_gray(240));
        stock.active.weak_bg_fill = egui::Color32::from_gray(55);
    }
    visuals
}

/// Animate's haul flows: the loaded routes trucks are on at the shown
/// instant. Stripes run from the loader towards the destination, faster and
/// wider - and the line under them warmer - the more tonnes per hour cross
/// that piece of road, so where the haulage concentrates reads at a glance.
/// Animate's machines too far off to draw as models: a badge each, on the
/// block or blast it works. Machines sharing one stand side by side.
/// The part of the viewport a video of `width` x `height` frames: the largest
/// centred rect of its shape. The rest is dimmed, so the shot can be set up
/// before recording and watched while it records.
fn draw_video_frame_marker(ui: &egui::Ui, (width, height): (u32, u32), canvas_rect: egui::Rect) {
    let aspect = width.max(1) as f32 / height.max(1) as f32;
    let size = if canvas_rect.aspect_ratio() > aspect {
        egui::vec2(canvas_rect.height() * aspect, canvas_rect.height())
    } else {
        egui::vec2(canvas_rect.width(), canvas_rect.width() / aspect)
    };
    let frame = egui::Rect::from_center_size(canvas_rect.center(), size);
    let painter = ui.painter().with_clip_rect(canvas_rect);
    let shade = egui::Color32::from_black_alpha(110);
    for outside in [
        egui::Rect::from_min_max(canvas_rect.min, egui::pos2(frame.left(), canvas_rect.bottom())),
        egui::Rect::from_min_max(egui::pos2(frame.right(), canvas_rect.top()), canvas_rect.max),
        egui::Rect::from_min_max(egui::pos2(frame.left(), canvas_rect.top()), egui::pos2(frame.right(), frame.top())),
        egui::Rect::from_min_max(egui::pos2(frame.left(), frame.bottom()), egui::pos2(frame.right(), canvas_rect.bottom())),
    ] {
        if outside.is_positive() {
            painter.rect_filled(outside, 0.0, shade);
        }
    }
    painter.rect_stroke(
        frame.shrink(1.0),
        0.0,
        egui::Stroke::new(1.5, egui::Color32::from_white_alpha(200)),
        egui::StrokeKind::Inside,
    );
}

/// Where Animate's labels go. Each takes the first of the places offered
/// for it that is on the canvas and clear of the machine icons and of every
/// label already placed, so labels move aside for one another rather than
/// stacking; one with nowhere clear near its point is left out.
struct LabelSpace {
    canvas: egui::Rect,
    taken: Vec<egui::Rect>,
}

impl LabelSpace {
    fn new(canvas: egui::Rect, obstacles: Vec<egui::Rect>) -> Self {
        Self { canvas, taken: obstacles }
    }

    fn place(&mut self, places: impl IntoIterator<Item = egui::Rect>) -> Option<egui::Rect> {
        let rect = places
            .into_iter()
            .find(|rect| self.canvas.contains_rect(*rect) && !self.taken.iter().any(|taken| taken.intersects(*rect)))?;
        self.taken.push(rect);
        Some(rect)
    }
}

/// Places for a label of `size` beside an obstacle `around`, nearest first:
/// below it, above it, to its right and left, then a label's height further
/// down and up.
fn label_places(around: egui::Rect, size: egui::Vec2) -> [egui::Rect; 6] {
    const GAP: f32 = 2.0;
    let centred = |top: f32| egui::Rect::from_min_size(egui::pos2(around.center().x - size.x / 2.0, top), size);
    let beside = |left: f32| egui::Rect::from_min_size(egui::pos2(left, around.center().y - size.y / 2.0), size);
    [
        centred(around.bottom() + GAP),
        centred(around.top() - GAP - size.y),
        beside(around.right() + GAP),
        beside(around.left() - GAP - size.x),
        centred(around.bottom() + 2.0 * GAP + size.y),
        centred(around.top() - 2.0 * GAP - 2.0 * size.y),
    ]
}

/// Destination points: the name, and what trucks do there, on a pill that
/// stays legible over pale ground, tied to its point by a leader. A label is
/// moved round its point to keep clear of the others.
fn draw_haul_pin_labels(ui: &egui::Ui, editor: &EditorState, project: &UiProjectView, document: &Document, canvas_rect: egui::Rect, space: &mut LabelSpace) {
    let scale = ui.ctx().pixels_per_point();
    for ((x, y), role) in &editor.haul_pins {
        use crate::model::{haulage::NodeRole, schedule::DestinationKind};
        let (name, kind) = match role.destination() {
            crate::model::schedule::DestinationId::Standalone(id) => project.schedule.routing().standalone(id).map(|d| (d.name.clone(), Some(d.kind))),
            crate::model::schedule::DestinationId::Solid(id) => document.solid(id).map(|d| (d.name.clone(), DestinationKind::of_solid(d.kind))),
        }
        .unwrap_or_else(|| (tr!("destination-unresolved"), None));
        // What the destination is; and for a stockpile dumped at one point
        // and reclaimed at another, which point this is.
        let what = match (kind, role) {
            (Some(DestinationKind::Stockpile), NodeRole::Dump(_)) => tr!("haul-pin-stockpile-dump"),
            (Some(DestinationKind::Stockpile), NodeRole::Reclaim(_)) => tr!("haul-pin-stockpile-reclaim"),
            (Some(kind), _) => kind.label(),
            (None, _) => String::new(),
        };
        let painter = ui.painter().with_clip_rect(canvas_rect);
        let visuals = ui.visuals();
        let mut job = egui::text::LayoutJob::default();
        job.append(&name, 0.0, egui::TextFormat::simple(egui::FontId::proportional(12.0), visuals.strong_text_color()));
        job.append(&what, 6.0, egui::TextFormat::simple(egui::FontId::proportional(11.0), visuals.weak_text_color()));
        let galley = painter.layout_job(job);
        let anchor = egui::pos2(x / scale, y / scale);
        let size = galley.size() + egui::vec2(12.0, 6.0);
        // Up and to the right, as it always was where there is room; then
        // round the point, and further up.
        let (rise, reach) = (14.0, 10.0);
        let places = [
            egui::vec2(reach, -size.y - rise),
            egui::vec2(-size.x - reach, -size.y - rise),
            egui::vec2(reach, rise),
            egui::vec2(-size.x - reach, rise),
            egui::vec2(reach, -2.0 * size.y - rise - 4.0),
            egui::vec2(-size.x - reach, -2.0 * size.y - rise - 4.0),
        ]
        .map(|offset| egui::Rect::from_min_size(anchor + offset, size));
        let Some(rect) = space.place(places) else { continue };
        let corner = [rect.left_top(), rect.right_top(), rect.left_bottom(), rect.right_bottom()]
            .into_iter()
            .min_by(|a, b| a.distance_sq(anchor).total_cmp(&b.distance_sq(anchor)))
            .unwrap_or(rect.left_bottom());
        painter.line_segment([anchor, corner], egui::Stroke::new(1.0, visuals.weak_text_color()));
        painter.rect(
            rect,
            widgets::toolbar::GROUP_CORNER_RADIUS,
            visuals.window_fill().gamma_multiply(0.92),
            visuals.window_stroke(),
            egui::StrokeKind::Inside,
        );
        painter.galley(rect.min + egui::vec2(6.0, 3.0), galley, visuals.text_color());
    }
}

/// The height a machine icon is drawn at, in points.
const MACHINE_ICON_HEIGHT: f32 = 30.0;

/// Animate's machine icons gathered by the job they stand on - machines
/// sharing a block or blast share its anchor - each group's in drawing
/// order, and the groups with a machine at work last, so theirs go on top.
fn machine_icon_groups(editor: &EditorState, scale: f32) -> Vec<(egui::Pos2, Vec<&crate::rendering::machines::MachineIcon>)> {
    let mut groups: Vec<(egui::Pos2, Vec<&crate::rendering::machines::MachineIcon>)> = Vec::new();
    for icon in &editor.animation_machine_icons {
        let at = egui::pos2(icon.at.0 / scale, icon.at.1 / scale);
        match groups.iter_mut().find(|(held, _)| held.distance(at) < 1.0) {
            Some((_, members)) => members.push(icon),
            None => groups.push((at, vec![icon])),
        }
    }
    groups.sort_by_key(|(_, members)| members.iter().any(|icon| icon.working));
    for (_, members) in &mut groups {
        members.sort_by_key(|icon| (icon.model, !icon.working, icon.agent));
    }
    groups
}

/// One job's machine icons as drawn: the job's anchor, its machines, and
/// each icon with where it goes.
type IconGroup<'a> = (egui::Pos2, Vec<&'a crate::rendering::machines::MachineIcon>, Vec<(egui::TextureHandle, egui::Rect)>);

/// Each icon group's icons, side by side and centred on the job they stand
/// on.
fn machine_icon_layout<'a>(ui: &egui::Ui, editor: &'a EditorState) -> Vec<IconGroup<'a>> {
    const GAP: f32 = 1.0;
    machine_icon_groups(editor, ui.ctx().pixels_per_point())
        .into_iter()
        .map(|(at, members)| {
            let badges: Vec<_> = members
                .iter()
                .filter_map(|icon| {
                    let texture = machine_icon_texture(ui.ctx(), icon.model, icon.working)?;
                    let size = texture.size_vec2();
                    Some((texture, MACHINE_ICON_HEIGHT * size.x / size.y.max(1.0)))
                })
                .collect();
            let width = badges.iter().map(|badge| badge.1 + GAP).sum::<f32>() - GAP;
            let mut left = at.x - width / 2.0;
            let placed = badges
                .into_iter()
                .map(|(texture, icon_width)| {
                    let rect = egui::Rect::from_min_size(egui::pos2(left, at.y - MACHINE_ICON_HEIGHT / 2.0), egui::vec2(icon_width, MACHINE_ICON_HEIGHT));
                    left += icon_width + GAP;
                    (texture, rect)
                })
                .collect();
            (at, members, placed)
        })
        .collect()
}

/// Where the machine icons stand, for labels to keep clear of.
fn machine_icon_rects(ui: &egui::Ui, editor: &EditorState) -> Vec<egui::Rect> {
    machine_icon_layout(ui, editor)
        .into_iter()
        .flat_map(|(.., icons)| icons.into_iter().map(|(_, rect)| rect))
        .collect()
}

fn draw_machine_icons(ui: &egui::Ui, editor: &EditorState, canvas_rect: egui::Rect) {
    if editor.animation_machine_icons.is_empty() {
        return;
    }
    let painter = ui.painter().with_clip_rect(canvas_rect);
    for (.., icons) in machine_icon_layout(ui, editor) {
        for (texture, rect) in icons {
            if canvas_rect.intersects(rect) {
                painter.image(texture.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
            }
        }
    }
}

/// Each machine's name: under the model of one drawn close up, and under
/// the icons of the rest - one line naming every machine on a job, in the
/// order its icons run. A label that would land on another is moved round
/// its machine, above or beside it, and is left out only when nothing near
/// is clear.
fn draw_machine_labels(ui: &egui::Ui, editor: &EditorState, plan: &crate::model::schedule::SchedulePlan, canvas_rect: egui::Rect, space: &mut LabelSpace) {
    let scale = ui.ctx().pixels_per_point();
    let name = |agent| plan.agent(agent).map(|agent| agent.name.as_str()).unwrap_or_default();
    // What each label is placed round: a close-up model's point, or a job's
    // row of icons.
    let mut lines: Vec<(egui::Rect, String)> = editor
        .animation_machine_labels
        .iter()
        .map(|label| {
            let at = egui::pos2(label.at.0 / scale, label.at.1 / scale);
            (egui::Rect::from_center_size(at, egui::vec2(0.0, 16.0)), name(label.agent).to_owned())
        })
        .collect();
    // Those at work last among the icons, as drawn, so they win a clash -
    // reversed here because the first label placed is the one kept.
    for (at, members, icons) in machine_icon_layout(ui, editor).into_iter().rev() {
        let names: Vec<&str> = members.iter().map(|icon| name(icon.agent)).filter(|name| !name.is_empty()).collect();
        let around = icons
            .iter()
            .map(|(_, rect)| *rect)
            .reduce(egui::Rect::union)
            .unwrap_or_else(|| egui::Rect::from_center_size(at, egui::Vec2::ZERO));
        lines.push((around, names.join(" · ")));
    }
    let painter = ui.painter().with_clip_rect(canvas_rect);
    let visuals = ui.visuals();
    for (around, text) in lines {
        if text.is_empty() {
            continue;
        }
        let galley = painter.layout_no_wrap(text, egui::FontId::proportional(11.0), visuals.strong_text_color());
        let Some(rect) = space.place(label_places(around, galley.size() + egui::vec2(10.0, 4.0))) else {
            continue;
        };
        painter.rect_filled(rect, widgets::toolbar::GROUP_CORNER_RADIUS, visuals.window_fill().gamma_multiply(0.85));
        painter.galley(rect.min + egui::vec2(5.0, 2.0), galley, visuals.strong_text_color());
    }
}

/// A machine's icon, uploaded once: in grey for a machine standing idle, and
/// ringed by a light halo so it reads over dark ground and light alike.
fn machine_icon_texture(ctx: &egui::Context, model: crate::rendering::machines::MachineModel, working: bool) -> Option<egui::TextureHandle> {
    use crate::rendering::machines::MachineModel;
    let id = egui::Id::unique(("machine-icon", model, working));
    if let Some(texture) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return Some(texture);
    }
    let bytes: &[u8] = match model {
        MachineModel::Excavator => include_bytes!("../../res/ui/icons/machine_excavator.png"),
        MachineModel::WheelLoader => include_bytes!("../../res/ui/icons/machine_wheel_loader.png"),
        MachineModel::Dozer => include_bytes!("../../res/ui/icons/machine_dozer.png"),
        MachineModel::DrillRig => include_bytes!("../../res/ui/icons/machine_drill.png"),
        MachineModel::Mpu => include_bytes!("../../res/ui/icons/machine_mpu.png"),
    };
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(info.buffer_size());
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    if !working {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let luma = 0.3 * f32::from(pixel[0]) + 0.59 * f32::from(pixel[1]) + 0.11 * f32::from(pixel[2]);
            let grey = (40.0 + 0.6 * luma) as u8;
            *pixel = [grey, grey, grey, pixel[3]];
        }
    }
    // The halo: the icon's shape grown by a few pixels, under the icon.
    const HALO: usize = 3;
    let halo = if working { [255.0, 255.0, 255.0] } else { [215.0, 215.0, 215.0] };
    let (width, height) = (info.width as usize, info.height as usize);
    let (wide, high) = (width + 2 * HALO, height + 2 * HALO);
    let alpha = |x: isize, y: isize| -> f32 {
        if x < 0 || y < 0 || x as usize >= width || y as usize >= height {
            return 0.0;
        }
        f32::from(pixels[(y as usize * width + x as usize) * 4 + 3]) / 255.0
    };
    let reach = HALO as isize;
    let mut ringed = vec![0u8; wide * high * 4];
    for y in 0..high {
        for x in 0..wide {
            let (sx, sy) = (x as isize - reach, y as isize - reach);
            let mut cover: f32 = 0.0;
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    if dx * dx + dy * dy <= reach * reach {
                        cover = cover.max(alpha(sx + dx, sy + dy));
                    }
                }
            }
            let halo_alpha = cover * 0.9;
            let icon_alpha = alpha(sx, sy);
            let out_alpha = icon_alpha + halo_alpha * (1.0 - icon_alpha);
            let at = (y * wide + x) * 4;
            if out_alpha > 0.0 {
                for channel in 0..3 {
                    let icon = if icon_alpha > 0.0 {
                        f32::from(pixels[(sy as usize * width + sx as usize) * 4 + channel])
                    } else {
                        0.0
                    };
                    ringed[at + channel] = ((icon * icon_alpha + halo[channel] * halo_alpha * (1.0 - icon_alpha)) / out_alpha) as u8;
                }
                ringed[at + 3] = (out_alpha * 255.0) as u8;
            }
        }
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([wide, high], &ringed);
    let texture = ctx.load_texture(format!("machine-icon-{model:?}-{working}"), image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    Some(texture)
}

fn draw_haul_flows(ui: &egui::Ui, editor: &EditorState, canvas_rect: egui::Rect) {
    // The flows themselves are scene strokes (`rebuild_flow_scene`), hidden
    // where solids stand in front of them; this adds the read-outs.
    let flows = &editor.animation_flows;
    if flows.is_empty() {
        return;
    }
    let scale = ui.ctx().pixels_per_point();
    let painter = ui.painter().with_clip_rect(canvas_rect);
    let busiest = flows.iter().map(|f| f.tph).fold(0.0, f64::max).max(1e-9);
    let pointer = ui.ctx().pointer_hover_pos().filter(|p| canvas_rect.contains(*p));
    let mut hovered: Option<f64> = None;
    if let Some(p) = pointer {
        for flow in flows {
            let a = egui::pos2(flow.a.0 / scale, flow.a.1 / scale);
            let b = egui::pos2(flow.b.0 / scale, flow.b.1 / scale);
            let length = a.distance(b);
            if length < 0.5 {
                continue;
            }
            let direction = (b - a) / length;
            let width = 3.0 + 4.0 * (flow.tph / busiest) as f32;
            let t = (p - a).dot(direction).clamp(0.0, length);
            if p.distance(a + direction * t) <= width + 4.0 {
                hovered = Some(hovered.map_or(flow.tph, |h: f64| h.max(flow.tph)));
            }
        }
    }
    if let (Some(tph), Some(p)) = (hovered, pointer) {
        let galley = painter.layout_no_wrap(
            tr!("haul-flow-hover", rate = format!("{tph:.0}")),
            egui::FontId::proportional(12.0),
            ui.visuals().text_color(),
        );
        let rect = egui::Rect::from_min_size(p + egui::vec2(12.0, 18.0), galley.size() + egui::vec2(12.0, 8.0));
        painter.rect_filled(rect, widgets::toolbar::GROUP_CORNER_RADIUS, ui.visuals().window_fill());
        painter.galley(rect.min + egui::vec2(6.0, 4.0), galley, ui.visuals().text_color());
    }
    ui.ctx().request_repaint();
}
