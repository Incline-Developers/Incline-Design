//! Editor state, UI commands, and project view data types.
//!
//! `EditorState` is the central mutable state struct shared between the
//! rendering pipeline and every UI draw call.  `UiCommand` carries actions
//! back to the application core; `UiProjectView` is a flattened snapshot
//! of the project tree built each frame by the app layer.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use glam::DVec3;
use strum::{Display, EnumIter};

use crate::{
    i18n::tr,
    logging::CommandReportSpec,
    model::{
        Axis, FillStyle, FolderId, FolderMember, FolderRegistry, LayerId, Object, ObjectColor, ObjectId, ObjectPoint, SceneEntityId, SectionKind,
        block_model::{BlockModelId, ColorTransferFunction, FIRST_CUSTOM_COLOR_STOP_ID},
        drill_hole::{DrillCategoryColor, DrillColorPreset, DrillColorStop, DrillHoleId, DrillHoleRef, DrillHoleSource, DrillHoleStyle, DrillPatternLayout},
        formats::{
            MeshFormat,
            csv_block_model::{CsvColumnMapping, CsvPreview},
            csv_drill_hole::{CsvDrillFileMapping, CsvDrillPreview},
        },
        optimization::{ConstantsRow, OptimizationScenario},
        point_cloud::PointCloudId,
        prismoid_grid::{PrismoidColorBy, PrismoidGridId, PrismoidGridSummary},
        raster::RasterTextureId,
        triangulation::TriangulationId,
    },
    ui::{
        elements::main_menu::{MenuRow, workspace_menus},
        widgets::editable_grid::{GridAction, apply_flat},
    },
};

type OptionalScreenPointPx = Option<(f32, f32)>;

/// Radius in points of the ring drawn where a string goes wrong; a right
/// click this close to one opens the canvas menu on it.
pub(crate) const STRING_RING_RADIUS: f32 = 14.0;

/// Why a string ring is drawn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StringRingKind {
    /// Build Surface refused a control string for its shape here.
    Refused,
    /// In the way of a build, as Clean Strings' final check names it.
    Left(crate::model::string_clean::ProblemKind),
}

/// One ring on the canvas: a place where a string goes wrong, kept until the
/// next build, a clean of its strings, an undo or redo, Clear rings or the
/// project is left; an edit of its string carries it across or drops it.
/// Drawn only: never saved, and no part of the project or its undo history.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StringRing {
    pub(crate) at: DVec3,
    pub(crate) kind: StringRingKind,
    /// The strings it concerns, each with its vertex at the ring (from zero)
    /// when it has one there.
    pub(crate) sides: Vec<(ObjectId, Option<usize>)>,
    /// The header of the canvas menu opened on it, for a ring of two
    /// strings or more: their numbers and miss as the console names them.
    pub(crate) title: Option<String>,
    /// For a crossing, every string meeting at the ring.
    pub(crate) meeting: Option<RingMeeting>,
}

/// The strings meeting at a crossing ring, two or more, and how far apart
/// their heights are, highest minus lowest.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RingMeeting {
    pub(crate) strings: Vec<ObjectId>,
    pub(crate) miss: f64,
    /// All on one layer: Join at halfway joins a layer at a time.
    pub(crate) one_layer: bool,
}

impl StringRing {
    /// Strings meeting here close enough in height for Join at halfway: all
    /// those of its meeting together, on one layer, else the ring's two.
    pub(crate) fn joinable(&self) -> bool {
        let limit = crate::model::string_clean::JOIN_ON_REQUEST;
        match (&self.kind, &self.meeting) {
            (StringRingKind::Left(crate::model::string_clean::ProblemKind::Crossing { .. }), Some(meeting)) => meeting.one_layer && meeting.miss <= limit,
            (StringRingKind::Left(crate::model::string_clean::ProblemKind::Crossing { miss }), None) => *miss <= limit,
            _ => false,
        }
    }

    /// The numbers, from one and in order, a join here names its strings by
    /// in `numbers`: only where more than two meet and every one has one.
    pub(crate) fn join_numbers(&self, numbers: &std::collections::HashMap<ObjectId, usize>) -> Option<Vec<usize>> {
        let strings = self.join_strings();
        if strings.len() <= 2 {
            return None;
        }
        let mut named: Vec<usize> = strings.iter().map(|id| numbers.get(id).map(|number| number + 1)).collect::<Option<_>>()?;
        named.sort_unstable();
        named.dedup();
        Some(named)
    }

    /// The strings a join here moves: every one of its meeting, else its own.
    pub(crate) fn join_strings(&self) -> Vec<ObjectId> {
        match &self.meeting {
            Some(meeting) => meeting.strings.clone(),
            None => self.sides.iter().map(|&(id, _)| id).collect(),
        }
    }

    /// The number, from one, the ring's rows name side `id` by: on a ring of
    /// two strings or more, the one the console gave it in `numbers`.
    pub(crate) fn side_number(&self, numbers: &std::collections::HashMap<ObjectId, usize>, id: ObjectId) -> Option<usize> {
        if self.sides.len() < 2 {
            return None;
        }
        numbers.get(&id).map(|number| number + 1)
    }
}

/// The slot of the ring drawn nearest `px` within `radius_px`, all in
/// physical px; a slot holding `None` is not drawn and never hit.
pub(crate) fn nearest_ring_within(slots: &[OptionalScreenPointPx], px: (f32, f32), radius_px: f32) -> Option<usize> {
    slots
        .iter()
        .enumerate()
        .filter_map(|(index, slot)| slot.map(|(x, y)| (index, (x - px.0).hypot(y - px.1))))
        .filter(|&(_, distance)| distance <= radius_px)
        .min_by(|(_, left), (_, right)| left.total_cmp(right))
        .map(|(index, _)| index)
}

/// After vertex `vertex` of string `id` was deleted: a ring naming that
/// vertex goes, and later vertices of the string move down by one. Rings
/// and their screen slots stay in step.
pub(crate) fn forget_deleted_vertex(rings: &mut Vec<StringRing>, slots: &mut Vec<OptionalScreenPointPx>, id: ObjectId, vertex: usize) {
    let mut index = 0;
    while index < rings.len() {
        if rings[index].sides.contains(&(id, Some(vertex))) {
            rings.remove(index);
            if index < slots.len() {
                slots.remove(index);
            }
            continue;
        }
        for side in &mut rings[index].sides {
            if let (side_id, Some(side_vertex)) = side
                && *side_id == id
                && *side_vertex > vertex
            {
                *side_vertex -= 1;
            }
        }
        index += 1;
    }
}

/// Most rings painted in one view. A view more crowded than that paints the
/// first ones found; zooming in paints the rest, and a right click still
/// finds every ring.
pub(crate) const MAX_PAINTED_STRING_RINGS: usize = 512;

/// What the canvas last saw of one ringed string, so that a frame can tell
/// cheaply whether anything under its rings changed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RingedString {
    pub(crate) id: ObjectId,
    /// [`crate::model::Document::object_revision`] when its rings were last
    /// checked against it.
    pub(crate) revision: u64,
    /// Its vertices then; `None` while it has not been seen in the scene.
    pub(crate) verts: Option<Vec<crate::model::PolyVertex>>,
    /// In the scene and not hidden: only then are its rings drawn.
    pub(crate) shown: bool,
    /// Frozen, or on a locked layer: its rings are drawn but offer nothing
    /// that edits it.
    pub(crate) locked: bool,
}

/// The canvas side of [`EditorState::string_rings`]: the strings under them
/// and what is painted for the current view, rebuilt only when either
/// changes, never every frame.
#[derive(Clone, Debug, Default)]
pub(crate) struct StringRingCache {
    /// Each ringed string once, ordered by id.
    pub(crate) strings: Vec<RingedString>,
    /// Fingerprint of the view the slots were last projected for; `None`
    /// projects them again on the next frame.
    pub(crate) view_key: Option<u64>,
    /// Where rings are painted this view, physical px: one per cell of a
    /// ring's width, as rings closer than that read as one, and at most
    /// [`MAX_PAINTED_STRING_RINGS`].
    pub(crate) paint_px: Vec<(f32, f32)>,
    cells: HashSet<(i32, i32)>,
}

impl StringRingCache {
    fn forget(&mut self) {
        self.strings.clear();
        self.view_key = None;
        self.paint_px.clear();
        self.cells.clear();
    }

    fn string(&self, id: ObjectId) -> Option<&RingedString> {
        self.strings.binary_search_by_key(&id.0, |string| string.id.0).ok().map(|index| &self.strings[index])
    }

    fn string_mut(&mut self, id: ObjectId) -> Option<&mut RingedString> {
        self.strings.binary_search_by_key(&id.0, |string| string.id.0).ok().map(|index| &mut self.strings[index])
    }

    /// Every string of `ring` is shown.
    fn ring_shown(&self, ring: &StringRing) -> bool {
        ring.sides.iter().all(|&(id, _)| self.string(id).is_some_and(|string| string.shown))
    }
}

/// The vertices of polyline `id` in `document` and whether it is closed;
/// none for anything else.
fn polyline_in(document: &crate::model::Document, id: ObjectId) -> (&[crate::model::PolyVertex], bool) {
    match document.get_object(id) {
        Some(Object::Polyline { verts, closed, .. }) => (verts, *closed),
        _ => (&[], false),
    }
}

/// For each vertex of `old`, its index in `new`, when `new` is `old` with
/// some vertices deleted and nothing else changed; `None` when it is not.
pub(crate) fn surviving_vertices(old: &[crate::model::PolyVertex], new: &[crate::model::PolyVertex]) -> Option<Vec<Option<usize>>> {
    if new.len() > old.len() {
        return None;
    }
    let mut next = 0;
    let map = old
        .iter()
        .map(|vertex| {
            let kept = (new.get(next) == Some(vertex)).then_some(next);
            next += usize::from(kept.is_some());
            kept
        })
        .collect();
    (next == new.len()).then_some(map)
}

/// The segment of a string through `old` nearest `at` in plan, as its two
/// vertex indices; the closing one counts on a closed string.
fn nearest_segment(old: &[crate::model::PolyVertex], closed: bool, at: DVec3) -> Option<(usize, usize)> {
    let count = old.len();
    let segments = if closed && count > 2 { count } else { count.saturating_sub(1) };
    (0..segments)
        .map(|start| (start, (start + 1) % count))
        .map(|(start, end)| {
            let (a, b, p) = (old[start].pos.truncate(), old[end].pos.truncate(), at.truncate());
            let span = b - a;
            let along = if span.length_squared() > 0.0 {
                ((p - a).dot(span) / span.length_squared()).clamp(0.0, 1.0)
            } else {
                0.0
            };
            ((start, end), p.distance_squared(a + span * along))
        })
        .min_by(|(_, left), (_, right)| left.total_cmp(right))
        .map(|(segment, _)| segment)
}

/// Keep the rings `keep` accepts, their screen slots and the ring the canvas
/// menu is open on staying in step.
fn retain_rings(rings: &mut Vec<StringRing>, slots: &mut Vec<OptionalScreenPointPx>, menu_ring: &mut Option<usize>, mut keep: impl FnMut(&mut StringRing) -> bool) {
    let in_step = slots.len() == rings.len();
    let mut write = 0;
    let mut menu = None;
    for read in 0..rings.len() {
        if !keep(&mut rings[read]) {
            continue;
        }
        rings.swap(read, write);
        if in_step {
            slots.swap(read, write);
        }
        if *menu_ring == Some(read) {
            menu = Some(write);
        }
        write += 1;
    }
    rings.truncate(write);
    if in_step {
        slots.truncate(write);
    } else {
        slots.clear();
    }
    *menu_ring = menu;
}

/// Carry the rings on string `id` across an edit of it from `old` to `new`
/// vertices. A deletion keeps the rings at the vertices and on the segments
/// it left alone, renumbered; a ring at a deleted vertex or on a changed
/// segment goes, and so does every ring on a string edited any other way
/// (moved, reshaped, vertices added). A ring whose meeting the string only
/// joins goes on any edit of it, as its meeting may have changed.
pub(crate) fn carry_rings_across_edit(
    rings: &mut Vec<StringRing>,
    slots: &mut Vec<OptionalScreenPointPx>,
    menu_ring: &mut Option<usize>,
    id: ObjectId,
    old: &[crate::model::PolyVertex],
    new: &[crate::model::PolyVertex],
    closed: bool,
) {
    let map = surviving_vertices(old, new);
    retain_rings(rings, slots, menu_ring, |ring| {
        if !ring.sides.iter().any(|&(side, _)| side == id) {
            return !ring.meeting.as_ref().is_some_and(|meeting| meeting.strings.contains(&id));
        }
        let Some(map) = &map else {
            return false;
        };
        let at = ring.at;
        ring.sides.iter_mut().filter(|(side, _)| *side == id).all(|(_, vertex)| match vertex {
            Some(index) => match map.get(*index).copied().flatten() {
                Some(moved) => {
                    *index = moved;
                    true
                }
                None => false,
            },
            None => nearest_segment(old, closed, at).is_some_and(|(start, end)| map[start].is_some() && map[end].is_some()),
        })
    });
}

/// Unsaved preference values currently being edited in the Preferences window.
///
/// When the user clicks "Save Changes" these values are applied to `EditorState`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PreferencesDraft {
    /// UI language. Not edited in the Preferences panel: the status bar's
    /// picker sends [`UiCommand::SetLanguage`], which comes through here so the
    /// language is saved with everything else - see [`crate::i18n`].
    pub(crate) language: crate::i18n::LanguageChoice,
    /// Colours and scales for the borehole log's trace columns. Not edited in
    /// the Preferences panel: the log's own colour pickers send
    /// [`UiCommand::SetWellLogStyle`], which comes through here so a style
    /// tweak is saved with everything else.
    pub(crate) well_log_style: crate::ui::widgets::log_traces::WellLogStyle,
    pub(crate) dark_mode: bool,
    pub(crate) show_console: bool,
    pub(crate) popped_out: PoppedOutPanels,
    pub(crate) ui_size_percent: f64,
    pub(crate) snap_poll_rate: u32,
    pub(crate) vsync_enabled: bool,
    pub(crate) frame_rate_cap: u32,
    pub(crate) resize_frame_rate_cap: u32,
    pub(crate) block_model_interaction_resolution_divisor: u32,
    pub(crate) show_block_model_boundary_highlights: bool,
    pub(crate) downscale_raster_previews: bool,
    pub(crate) debug_surface_chunks: bool,
    pub(crate) debug_clip_planes: bool,
    pub(crate) debug_point_cloud_chunks: bool,
    pub(crate) plan_orbit_sensitivity: f64,
    pub(crate) plan_zoom_sensitivity: f64,
    pub(crate) plan_invert_vertical_look: bool,
    pub(crate) plan_invert_horizontal_look: bool,
    pub(crate) fly_field_of_view_degrees: f64,
    pub(crate) fly_mouse_look_sensitivity: f64,
    pub(crate) fly_invert_vertical_look: bool,
    pub(crate) fly_invert_horizontal_look: bool,
    pub(crate) fly_near_clip_limit: f64,
    pub(crate) fly_max_clip_span: f64,
    /// How many lines a recent functions list shows.
    pub(crate) recent_functions_shown: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MoveToLayerDialog {
    pub(crate) object_ids: Vec<ObjectId>,
    pub(crate) target_layer: Option<LayerId>,
    pub(crate) copy: bool,
}

impl Default for PreferencesDraft {
    fn default() -> Self {
        Self {
            language: crate::app::io::default_language(),
            well_log_style: crate::ui::widgets::log_traces::WellLogStyle::default(),
            dark_mode: crate::app::io::default_dark_mode(),
            show_console: crate::app::io::default_show_console(),
            popped_out: PoppedOutPanels::default(),
            ui_size_percent: crate::app::io::default_ui_size_percent(),
            snap_poll_rate: crate::app::io::default_snap_poll_rate(),
            vsync_enabled: crate::app::io::default_vsync_enabled(),
            frame_rate_cap: crate::app::io::default_frame_rate_cap(),
            resize_frame_rate_cap: crate::app::io::default_resize_frame_rate_cap(),
            block_model_interaction_resolution_divisor: crate::app::io::default_block_model_interaction_resolution_divisor(),
            show_block_model_boundary_highlights: crate::app::io::default_show_block_model_boundary_highlights(),
            downscale_raster_previews: crate::app::io::default_downscale_raster_previews(),
            debug_surface_chunks: false,
            debug_clip_planes: false,
            debug_point_cloud_chunks: false,
            plan_orbit_sensitivity: crate::app::io::default_plan_orbit_sensitivity(),
            plan_zoom_sensitivity: crate::app::io::default_plan_zoom_sensitivity(),
            plan_invert_vertical_look: false,
            plan_invert_horizontal_look: false,
            fly_field_of_view_degrees: crate::app::io::default_fly_field_of_view_degrees(),
            fly_mouse_look_sensitivity: crate::app::io::default_fly_mouse_look_sensitivity(),
            fly_invert_vertical_look: false,
            fly_invert_horizontal_look: false,
            fly_near_clip_limit: crate::app::io::default_fly_near_clip_limit(),
            fly_max_clip_span: crate::app::io::default_fly_max_clip_span(),
            recent_functions_shown: crate::app::io::default_recent_functions_shown(),
        }
    }
}

impl EditorState {
    /// The Auto switches as the pages show them, mirrored from the project.
    pub(crate) fn auto_run(&self) -> crate::model::schedule::AutoRun {
        crate::model::schedule::AutoRun {
            solids: self.planning_auto_run,
            haulage: self.haulage_auto_run,
            schedule: self.schedule_auto_recalculate,
        }
    }

    /// Whether the Planning workspace is showing `view`.
    pub(crate) fn is_planning_view(&self, view: PlanningView) -> bool {
        self.active_workspace == Workspace::Planning && self.planning_view == view
    }

    /// Whether Setup is open on one of `group`'s steps.
    pub(crate) fn is_setup_group(&self, group: SetupGroup) -> bool {
        self.is_planning_view(PlanningView::Setup) && self.setup_group == group
    }

    /// Open Setup on a Solids step.
    pub(crate) fn open_solids_step(&mut self, step: SolidsStep) {
        self.planning_view = PlanningView::Setup;
        self.setup_group = SetupGroup::Solids;
        self.planning_solids_step = step;
    }

    /// Open Setup on a Haulage step.
    pub(crate) fn open_haulage_step(&mut self, step: HaulageStep) {
        self.planning_view = PlanningView::Setup;
        self.setup_group = SetupGroup::Haulage;
        self.haulage_setup_step = step;
    }

    /// Whether the schedule's own pages are what the Planning workspace is
    /// on: a Schedule Setup step, or any view of the calculated schedule.
    pub(crate) fn is_schedule_context(&self) -> bool {
        match self.planning_view {
            PlanningView::Setup => self.setup_group == SetupGroup::Schedule,
            PlanningView::Reserves => false,
            PlanningView::Calendar | PlanningView::Gantt | PlanningView::Charts | PlanningView::Animate => true,
        }
    }

    /// Whether the Solids Setup page is on its Blasting step.
    ///
    /// Blasting is the one Setup step that needs the viewport: its shapes are
    /// drawn with the same tools as any other design geometry, which pick,
    /// snap and orbit against the real scene. So it reverses both of the
    /// predicates below rather than adding a layout branch of its own.
    pub(crate) fn is_blasting_step(&self) -> bool {
        self.is_setup_group(SetupGroup::Solids) && self.planning_solids_step == SolidsStep::Blasting
    }

    /// Whether the open cut step labels its blasts or dig blocks.
    pub(crate) fn cut_labels(&self) -> bool {
        if self.is_dig_strips_step() { self.dig_strip_labels } else { self.planning_cut_labels }
    }

    /// The Labels switch of whichever cut step is open.
    pub(crate) fn cut_labels_mut(&mut self) -> &mut bool {
        if self.is_dig_strips_step() {
            &mut self.dig_strip_labels
        } else {
            &mut self.planning_cut_labels
        }
    }

    /// Whether the open Setup step draws the offscreen solid preview in place
    /// of the viewport: the Solids and Benching steps. The viewport bar's
    /// camera buttons drive that preview there.
    pub(crate) fn shows_solid_preview(&self) -> bool {
        self.is_setup_group(SetupGroup::Solids) && matches!(self.planning_solids_step, SolidsStep::Solids | SolidsStep::Benching)
    }

    pub(crate) fn is_dig_strips_step(&self) -> bool {
        self.is_setup_group(SetupGroup::Solids) && self.planning_solids_step == SolidsStep::DigStrips
    }
    pub(crate) fn is_planning_cut_step(&self) -> bool {
        self.is_blasting_step() || self.is_dig_strips_step()
    }

    pub(crate) fn planning_cut_target(&self) -> Option<(crate::model::SolidId, BenchSelection)> {
        if !self.is_planning_cut_step() {
            return None;
        }
        match self.solids_view_selection.as_slice() {
            [row] => row.band.filter(|band| band.is_flitch == self.is_dig_strips_step()).map(|band| (row.solid, band)),
            _ => None,
        }
    }

    /// Whether a Setup step that frames the 3D viewport, rather than owning
    /// the window, is open: the two cut steps, and the Road Network.
    pub(crate) fn is_viewport_step(&self) -> bool {
        self.is_planning_cut_step() || self.is_haulage_page()
    }

    /// Whether this page locks the project's items until they are unlocked
    /// on it. Animate and the Road Network show the site to be watched or
    /// drawn over, where a click selecting the terrain under it would only
    /// paint its wireframe across the view. The lock is the page's own - see
    /// [`Self::page_unlocked`] - and leaves the production views alone.
    pub(crate) fn page_locks_items(&self) -> bool {
        self.is_schedule_animation() || self.is_haulage_page()
    }

    /// Whether `entity` shows as locked in the trees: on a page that locks
    /// items, its own lock; anywhere else, the item's.
    pub(crate) fn shows_locked(&self, entity: SceneEntityId) -> bool {
        self.pick_frozen.contains(&entity)
    }

    /// Whether a Planning page that owns the whole window - rather than
    /// framing the 3D viewport - is on screen. Every Setup step but the
    /// viewport ones is laid out that way, and so is every view but Reserves
    /// and Animate.
    pub(crate) fn is_planning_setup(&self) -> bool {
        self.active_workspace == Workspace::Planning && !matches!(self.planning_view, PlanningView::Reserves | PlanningView::Animate) && !self.is_viewport_step()
    }

    pub(crate) fn is_schedule_gantt(&self) -> bool {
        self.is_planning_view(PlanningView::Gantt)
    }

    pub(crate) fn is_schedule_charts(&self) -> bool {
        self.is_planning_view(PlanningView::Charts)
    }

    /// Whether a Schedule page that lays out its own whole pane - the
    /// Calendar, the Gantt or the Charts - is showing.
    pub(crate) fn is_schedule_pane(&self) -> bool {
        self.is_schedule_gantt() || self.is_schedule_calendar() || self.is_schedule_charts()
    }

    pub(crate) fn is_schedule_calendar(&self) -> bool {
        self.is_planning_view(PlanningView::Calendar)
    }

    /// Whether the Schedule Setup page is showing the Destinations step, the
    /// one page whose choices are drawn from the Solids run's own bands.
    /// Whether the page on screen offers the ground and category values rules
    /// and opening chunks choose from.
    pub(crate) fn shows_routing_choices(&self) -> bool {
        self.is_setup_group(SetupGroup::Schedule)
            && matches!(
                self.schedule_setup_step,
                ScheduleStep::Stockpiles | ScheduleStep::Destinations | ScheduleStep::TruckingRules | ScheduleStep::Cashflow
            )
    }

    pub(crate) fn is_schedule_animation(&self) -> bool {
        self.is_planning_view(PlanningView::Animate)
    }

    /// Whether the floating sequence editor is on screen.
    ///
    /// It is the Gantt's own editor, so it is shown - and owns the shared
    /// preview camera, the pick and the display list - only while the Gantt
    /// is the page being drawn. Navigating away leaves the draft alone and
    /// hands the Solids pages their preview back untouched; coming back shows
    /// the same draft again.
    pub(crate) fn blast_sequence_active(&self) -> bool {
        self.blast_bar_dialog.is_some() && self.is_schedule_gantt()
    }

    pub(crate) fn sequence_editor_active(&self) -> bool {
        self.sequence_editor.is_some() && self.is_schedule_gantt()
    }

    /// What the offscreen preview's framing is being held still for, if
    /// anything is holding it.
    ///
    /// Framing is measured from the meshes on screen, and digging a block
    /// takes its mesh out of them. Measured afresh every frame, the camera
    /// would creep in towards whatever ground was left each time a block was
    /// clicked or the order preview moved - which reads as the view wandering
    /// off on its own. So while the sequence editor owns the preview the
    /// framing is pinned to one editing session against one run, and only a
    /// reload or a rerun starts it over. The Solids pages keep re-fitting
    /// theirs: there the display list *is* the tree selection, and following
    /// it is the whole point.
    pub(crate) fn preview_framing_hold(&self) -> Option<PreviewFramingHold> {
        if let Some(draft) = self.blast_bar_dialog.as_ref().filter(|_| self.is_schedule_gantt()) {
            return Some(PreviewFramingHold {
                // Held across bench changes too: the framing only grows, so
                // stepping down the pit keeps the camera where it was.
                edition: draft.edition,
                generation: self.blast_sequence_generation,
            });
        }
        self.sequence_editor.as_ref().filter(|_| self.is_schedule_gantt()).map(|draft| PreviewFramingHold {
            edition: draft.edition,
            generation: self.sequence_generation,
        })
    }

    /// The orbit the offscreen preview is drawn with.
    ///
    /// One image, and whichever pane is showing it owns the camera. The
    /// sequence editor keeps its own, so opening it moves nothing on the
    /// Solids pages and closing it hands them back exactly the view they had.
    pub(crate) fn preview_camera(&self) -> SolidPreviewView {
        if let Some(draft) = self.blast_bar_dialog.as_ref().filter(|_| self.is_schedule_gantt()) {
            return draft.view;
        }
        match self.sequence_editor.as_ref().filter(|_| self.is_schedule_gantt()) {
            Some(draft) => draft.view,
            None => self.solid_preview_view,
        }
    }

    /// Discard the draft and everything mirrored for it.
    pub(crate) fn close_sequence_editor(&mut self) {
        self.sequence_editor = None;
        self.sequence_members.clear();
        self.sequence_generation = None;
        self.sequence_unavailable = None;
        self.sequence_list_drag = None;
        self.sequence_paint = None;
        // A click made in the session being closed is nobody's: left pending,
        // it could only be answered into whatever is drawn over the Gantt next.
        if matches!(self.solid_preview_pick.map(|pick| pick.owner), Some(SolidPreviewPickOwner::SequenceEditor { .. })) {
            self.solid_preview_pick = None;
        }
        if matches!(
            self.solid_preview_pick_result.map(|result| result.request.owner),
            Some(SolidPreviewPickOwner::SequenceEditor { .. })
        ) {
            self.solid_preview_pick_result = None;
        }
    }

    /// The draft a completed sequence-editor pick still belongs to, if any.
    ///
    /// Every refusal here is a click that outlived its context: the project it
    /// was made in, the Gantt it was made on, the draft instance it was made
    /// in, or a discard question now standing between the user and the draft.
    /// Such a pick is dropped - never reinterpreted against the editor that
    /// happens to be open now, and never allowed to edit a draft the user is
    /// being asked whether to keep.
    pub(crate) fn sequence_pick_target(&self, session: u32, request: &SolidPreviewPickRequest) -> Option<&SequenceDraft> {
        let draft = self.sequence_editor.as_ref()?;
        if !self.is_schedule_gantt() || draft.session != session || request.session != session {
            return None;
        }
        match request.owner {
            SolidPreviewPickOwner::SequenceEditor { bar, edition, .. } => (draft.bar == bar && draft.edition == edition && !draft.confirming_close).then_some(draft),
            SolidPreviewPickOwner::BlastSequence { .. } => None,
        }
    }

    /// Whether the Reserves view, of what the Solids steps generated, is showing.
    pub(crate) fn is_solids_view(&self) -> bool {
        self.is_planning_view(PlanningView::Reserves)
    }

    /// Remember a reported task that ran to completion, newest first, keeping
    /// the last [`TASK_HISTORY_LEN`] for the status bar's list.
    pub(crate) fn record_finished_task(&mut self, task: FinishedTask) {
        self.task_history.push_front(task);
        self.task_history.truncate(TASK_HISTORY_LEN);
    }

    /// The active pattern and the holes selected in it, in order.
    pub(crate) fn selected_pattern_holes(&self) -> Option<(crate::model::drill_hole::DrillHoleId, Vec<usize>)> {
        let id = self.active_drill_hole?;
        let mut holes: Vec<usize> = self.selected_drill_holes.iter().filter(|hole| hole.dataset == id).map(|hole| hole.hole).collect();
        holes.sort_unstable();
        Some((id, holes))
    }

    /// Drop everything selected, in every workspace's terms: whole scene
    /// entities and the individual drill holes Drill & Blast picks.
    pub(crate) fn clear_scene_selection(&mut self) {
        self.selected_handles.clear();
        self.selected_drill_holes.clear();
        self.selected_tie_ins.clear();
    }

    fn replace_selection(&mut self, handle: SceneEntityId) {
        self.clear_scene_selection();
        self.selected_handles.insert(handle);
    }

    fn add_selection(&mut self, handle: SceneEntityId) {
        self.selected_handles.insert(handle);
    }

    fn toggle_selection(&mut self, handle: SceneEntityId) {
        if !self.selected_handles.remove(&handle) {
            self.selected_handles.insert(handle);
        }
    }

    /// Surface Lines on Section is on where it has a row, in Geology: the
    /// lines are drawn, and can be saved, whenever a section is up.
    pub(crate) fn section_surface_lines_on(&self) -> bool {
        self.section_surface_lines && self.active_workspace == Workspace::Geology
    }

    /// Whether a tool that took its input from the selection is open.
    ///
    /// These tools read the selection once, as they open, so the viewport and
    /// the explorer tree both stop taking selection while one is up: a click
    /// that appeared to add or drop an input would not reach the run. What
    /// the tool works on is changed in its dialog instead: a list, a field
    /// pick in the viewport (which is not a selection), or, for the tools
    /// working on design objects and holes, its Pick button, which hands the
    /// selection back for as long as [`SelectionPick`] is up.
    pub(crate) fn selection_locked_by_tool(&self) -> bool {
        if self.selection_pick.is_some() {
            return false;
        }
        self.tri_create_open
            || self.move_to_axis_dialog.is_some()
            || self.insert_point_at_elevation_dialog.is_some()
            || self.tri_cut_poly_open
            || self.tri_cut_z_open
            || self.tri_contour_open
            || self.tri_smooth_open
            || self.tri_clean_open
            || self.water_dialog.open
            || self.simplify_dialog.open
            || self.is_water_run()
            || self.point_cloud_tin_open
            || self.point_cloud_join_open
            || self.tri_join_open
            || self.point_cloud_classify_open
            || self.block_model_create_open
            || self.ore_triangulation_open
            || self.reference_points_dialog.is_some()
            || self.reference_surface_dialog.is_some()
            || self.thickness_points_dialog.is_some()
            || self.hole_misfit_dialog.is_some()
            || self.seam_surface_dialog.is_some()
            || self.thin_strings_dialog.is_some()
            // Its limits are picked from the view, so the lock lifts while a
            // pick is armed.
            || (self.tri_cut_to_open && self.triangulation_pick_target.is_none())
            || self.insert_point_at_spacing_dialog.is_some()
            || self.smooth_strings_dialog.is_some()
            || self.tri_prismoid_qualities_open
            || self.tri_prismoid_surface_open
            || self.tri_prismoid_difference_open
            || self.tri_prismoid_mask_open
            // Its topography is picked from the view, as Clip to Surface's
            // limits are, so the lock lifts while that pick is armed.
            || (self.tri_prismoid_trim_open && self.triangulation_pick_target.is_none())
            || self.tri_prismoid_block_open
            || self.regular_block_model_open
    }

    /// Lock or unlock one scene entity by name. Layer locks go through
    /// [`Self::locked_layers`] instead, and both are folded into
    /// `frozen_handles` by `App::invalidate_geometry`.
    pub(crate) fn set_entity_locked(&mut self, handle: SceneEntityId, locked: bool) {
        if locked {
            self.explicitly_frozen.insert(handle);
            self.frozen_handles.insert(handle);
            self.selected_handles.remove(&handle);
            if let SceneEntityId::DrillHole(dataset) = handle {
                self.selected_drill_holes.retain(|hole| hole.dataset != dataset);
            }
        } else {
            self.explicitly_frozen.remove(&handle);
            self.frozen_handles.remove(&handle);
        }
    }

    /// Lock or unlock one entity on the page that locks items by default,
    /// leaving its lock in the production views alone.
    pub(crate) fn set_page_locked(&mut self, handle: SceneEntityId, locked: bool) {
        if locked {
            self.page_unlocked.remove(&handle);
            self.selected_handles.remove(&handle);
        } else {
            self.page_unlocked.insert(handle);
        }
    }

    /// Order-independent fingerprint of every editor field baked into the
    /// static document geometry (selection colour, hidden/frozen skips,
    /// translucency, tool highlights).
    ///
    /// `Graphics::render` compares this itself each frame, so selection and
    /// project transitions rebuild the scene even when the mutation site only
    /// requested an overlay refresh - the class of stale-geometry bug this
    /// removes cannot depend on callers picking the right invalidation.
    pub(crate) fn render_style_key(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        fn set_key<T: Hash>(handles: &HashSet<T>) -> u64 {
            // XOR-fold per-element hashes: HashSet iteration order is
            // unstable, so the combination must be commutative.
            handles.iter().fold(handles.len() as u64, |acc, handle| {
                let mut hasher = DefaultHasher::new();
                handle.hash(&mut hasher);
                acc ^ hasher.finish()
            })
        }
        let mut hasher = DefaultHasher::new();
        set_key(&self.selected_handles).hash(&mut hasher);
        set_key(&self.selected_drill_holes).hash(&mut hasher);
        set_key(&self.selected_tie_ins).hash(&mut hasher);
        set_key(&self.hidden_handles).hash(&mut hasher);
        set_key(&self.frozen_handles).hash(&mut hasher);
        set_key(&self.translucent_handles).hash(&mut hasher);
        set_key(&self.tri_hover_handles).hash(&mut hasher);
        self.tool_highlight_id.hash(&mut hasher);
        self.editing_labels_id.hash(&mut hasher);
        // Haul roads are in the scene only where the network is shown, so
        // arriving at those pages or leaving them has to redraw it.
        self.shows_haul_network().hash(&mut hasher);
        // The route check overlay draws only beside the Layout panel.
        self.is_haulage_page().hash(&mut hasher);
        hasher.finish()
    }
}

/// What the user-entered value means for an angled offset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OffsetMeasure {
    /// Direct horizontal (XY-plane) distance.
    Distance,
    /// The Z component (height).
    Height(HeightMode),
    /// Same as Distance - kept for naming clarity in the UI.
    Width,
}

/// Whether a height value is a relative delta or an absolute reduced level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HeightMode {
    Relative,
    AbsoluteRL,
}

/// Surface/solid type for a created triangulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriSurfaceType {
    /// Plain open surface
    Surface,
    /// Fully closed solid
    SolidClosed,
}

/// The Solids Setup's steps, in the order the step tree lists them:
/// the project-wide Field List, each block model's mapping onto it, then the
/// solids those reserves are computed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SolidsStep {
    FieldList,
    BlockModels,
    Solids,
    Benching,
    /// Dividing each bench into the shapes it is blasted in. Unlike the other
    /// steps this one frames the 3D viewport rather than owning the window,
    /// because the blast outlines are drawn with the ordinary design tools.
    Blasting,
    /// Dividing each flitch into dig blocks along its strips. Checked in plan
    /// alone, so editing a strip costs nothing until the blocks are cut.
    DigStrips,
    /// Cutting the dig blocks out of the solids and measuring their reserves:
    /// the expensive half of the subdivision, run only when asked for.
    Reserving,
}

impl SolidsStep {
    /// Every step, in the order the step tree lists them.
    pub(crate) const ALL: [Self; 7] = [
        Self::FieldList,
        Self::BlockModels,
        Self::Solids,
        Self::Benching,
        Self::Blasting,
        Self::DigStrips,
        Self::Reserving,
    ];

    /// The step whose completion makes a run schedulable.
    pub(crate) const LAST: Self = Self::Reserving;
}

/// One derived blast shape, ready to draw and to list.
///
/// The rings are the face's own boundary: `rings[0]` is its outer ring and
/// any that follow are holes through it. Derived from the bench outline each
/// time it changes, so nothing here is the source of truth except the name.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlastOutline {
    pub(crate) solid: crate::model::SolidId,
    /// RL at the bottom of the bench this blast divides.
    pub(crate) bench_base: f64,
    /// The elevation the outline was traced at - the bench crest, which is
    /// the surface its holes would be collared on.
    pub(crate) plane: f64,
    pub(crate) name: String,
    /// The point the name was matched on, carried so the panel addresses the
    /// stored blast by exactly the value the derivation stored.
    pub(crate) anchor: [f64; 2],
    pub(crate) rings: Vec<Vec<glam::DVec3>>,
    /// Plan area, outer ring less its holes.
    pub(crate) area: f64,
    /// The blast a dig block lies in, by name; `None` for a blast itself.
    pub(crate) blast: Option<String>,
    /// Out of mining, on its own or with the bench or blast it lies in.
    pub(crate) excluded: bool,
}

/// What the Blasting step borrows from the rest of the editor while it is
/// open: the camera, the drawing target and the working elevation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BlastingRestore {
    pub(crate) forward: glam::DVec3,
    pub(crate) up: glam::DVec3,
    pub(crate) layer: Option<crate::model::LayerId>,
    pub(crate) z_level: f64,
    pub(crate) z_input: f64,
}

/// What the properties panel says about a selected dig block.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DigBlockInfo {
    pub(crate) id: crate::model::DigBlockId,
    pub(crate) solid: crate::model::SolidId,
    pub(crate) name: String,
    pub(crate) plan_area: f64,
    /// The bench and flitch it belongs to, named rather than re-derived.
    pub(crate) bench: BenchSelection,
    pub(crate) flitch: BenchSelection,
    pub(crate) blast: Option<BlastShapeRef>,
    pub(crate) volume: Option<f64>,
    /// Identities this block's ground used to be held under.
    pub(crate) replaces: Vec<crate::model::DigBlockId>,
}

/// The prismoids picked on one drawn grid, with what the view outlines,
/// derived App-side at each change.
#[derive(Clone, Debug)]
pub(crate) struct CellSelection {
    pub(crate) entity: SceneEntityId,
    pub(crate) grid: std::sync::Arc<crate::model::prismoid_grid::PrismoidGrid>,
    /// The grid's name as the rows read it, followed on a rename.
    pub(crate) name: String,
    /// The grid's place in its strata, copied when the selection is made:
    /// a record never changes after the build.
    pub(crate) stratum: Option<crate::model::prismoid_grid::Stratum>,
    /// One flag per cell, in cell order.
    pub(crate) cells: Vec<bool>,
    pub(crate) count: usize,
    /// How many of the cells are masked by hand.
    pub(crate) masked: usize,
    /// Moves on every change, so the outline is rebuilt only then.
    pub(crate) revision: u64,
    /// Roof and floor segments round the rim of the selected cells.
    pub(crate) outline: Vec<[DVec3; 2]>,
    pub(crate) rows: InspectorRows,
    /// The rows on the grid's build record, as the project view last made
    /// them; empty for a grid without a record.
    pub(crate) built: Vec<InspectorRow>,
}

/// What the inspector reads out about a pick, formatted App-side: one
/// table of properties and one of contents.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct InspectorRows {
    /// The properties table's title.
    pub(crate) title: String,
    pub(crate) properties: Vec<InspectorRow>,
    pub(crate) contents: Vec<InspectorRow>,
}

/// One read-only row: a key, a value, its unit, and a note on the value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InspectorRow {
    pub(crate) key: String,
    pub(crate) value: String,
    pub(crate) unit: Option<String>,
    pub(crate) note: Option<String>,
}

/// One stage's status as the step tree reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlanningStageView {
    pub(crate) state: crate::app::planning_pipeline::StageState,
    pub(crate) message: Option<String>,
    pub(crate) diagnostics: Vec<crate::app::planning_pipeline::StageDiagnostic>,
    pub(crate) last_success: Option<crate::app::planning_pipeline::StageSummary>,
    /// The earlier stage that has to run first, when this one cannot.
    pub(crate) blocked_by: Option<SolidsStep>,
}

/// The outcome of one resolved click on a planning preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SolidPick {
    Hit(crate::model::triangulation::TriangulationId),
    /// The ray reached nothing. Distinct from "no pick has been resolved yet".
    Miss,
}

/// Which pane a click on the shared solid preview belongs to.
///
/// The blast and dig sequence editors draw through the same offscreen image,
/// so the click alone cannot say who made it - and a click one pane made must
/// never be answered into the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SolidPreviewPickOwner {
    BlastSequence {
        edition: u64,
    },
    /// The floating sequence editor, building one bar's dig order.
    SequenceEditor {
        bar: crate::model::schedule::BarId,
        /// The draft instance the click was made in. Each opened draft gets a
        /// fresh one, so a click from a closed editor - or from the same bar
        /// reopened, or a reloaded draft - cannot land in the one on screen now.
        edition: u64,
        /// Made by a drag stroke rather than a click, so it is held to the
        /// stroke's flitch even when it is answered after the button is up.
        stroke: bool,
    },
}

/// A click on the solid preview, addressed from the moment it is made.
///
/// The click is resolved frames later, by the renderer, against the caches and
/// camera of a frame the user has never seen. Carrying the click's own context
/// with it - rather than reading whatever is current at each later stage - is
/// what keeps an old click from being reinterpreted as a new one: every gate
/// along the way compares against *these* values, and a mismatched result is
/// dropped rather than relabelled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SolidPreviewPickRequest {
    /// The project session the click happened in.
    pub(crate) session: u32,
    pub(crate) owner: SolidPreviewPickOwner,
    /// The run generation the clicked image depicted. `None` where the pane
    /// picks displayed geometry without a scheduling gate (the Reserves view
    /// page may pick out benches before any dig-block run exists).
    pub(crate) generation: Option<u64>,
    /// The revision of the displayed image the click was made on. The renderer
    /// re-numbers the image whenever its content changes - geometry, scene or
    /// camera - so a click naming an image that is no longer on screen is
    /// rejected instead of resolved against the new one.
    pub(crate) image: u64,
    /// Where in the image the click landed, as a fraction of it. The renderer
    /// sizes its target within limits of its own, so a fraction - not pane
    /// pixels - is what survives between the two.
    pub(crate) uv: [f32; 2],
}

/// A completed pick, still carrying the request that produced it.
///
/// The provenance travels with the outcome because the outcome alone cannot be
/// checked afterwards: a block id that exists in the current run proves the
/// block exists *now*, not that the click came from this run, this project or
/// this editor instance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SolidPreviewPickResult {
    pub(crate) request: SolidPreviewPickRequest,
    pub(crate) outcome: SolidPick,
}

/// A row of the Reserves view tree: a solid, one of its benches, or one flitch
/// inside a bench. The kind heading a group is not itself selectable - it
/// stands for every solid under it, which selecting those says better.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SolidsViewRow {
    pub(crate) solid: crate::model::SolidId,
    /// The slice of that solid, or `None` for the solid as a whole.
    pub(crate) band: Option<BenchSelection>,
}

/// What a Solids Navigation tree has hidden: whole solids, bench or flitch
/// rows, and blasts. Session-only, and separate per page, so hiding ground to
/// pick a block on Haulage leaves Animate showing it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SolidsVisibility {
    pub(crate) solids: HashSet<crate::model::SolidId>,
    pub(crate) rows: Vec<SolidsViewRow>,
    pub(crate) blasts: HashSet<BlastShapeRef>,
    /// One flitch under one blast, by the flitch base's bits: a flitch runs
    /// under every blast of its bench, and its eye under one blast is that
    /// blast's alone.
    pub(crate) flitches: HashSet<(BlastShapeRef, u64)>,
}

impl SolidsVisibility {
    pub(crate) fn hides(&self, solid: crate::model::SolidId, bench: BenchSelection, flitch: BenchSelection, blast: Option<BlastShapeRef>) -> bool {
        self.solids.contains(&solid)
            || self.rows.contains(&SolidsViewRow { solid, band: Some(bench) })
            || self.rows.contains(&SolidsViewRow { solid, band: Some(flitch) })
            || blast.is_some_and(|blast| self.blasts.contains(&blast) || self.hides_flitch(blast, flitch.base))
    }

    /// Whether this flitch is hidden under this blast on its own.
    pub(crate) fn hides_flitch(&self, blast: BlastShapeRef, flitch_base: f64) -> bool {
        self.flitches.contains(&(blast, flitch_base.to_bits()))
    }
}

/// What a schedule hauls along one route: where from, where to, in what.
pub(crate) type HaulFlowKey = (
    crate::model::schedule::result::WorkSource,
    crate::model::schedule::DestinationId,
    crate::model::schedule::TruckClassId,
);

/// One straight piece of a loaded haul, from `from` to `to` in the world
/// and `a` to `b` on screen in window pixels, with the tonnes per hour
/// crossing it. `offset` is how far along its route it starts on screen, so
/// the stripes run on unbroken from one piece to the next.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HaulFlowSegment {
    pub(crate) from: DVec3,
    pub(crate) to: DVec3,
    pub(crate) a: (f32, f32),
    pub(crate) b: (f32, f32),
    pub(crate) offset: f32,
    pub(crate) tph: f64,
}

/// One dig block as the Road Network shows it: its outline, and how it
/// meets the road network.
#[derive(Clone, Debug)]
pub(crate) struct HaulBlock {
    pub(crate) id: crate::model::DigBlockId,
    pub(crate) solid: crate::model::SolidId,
    pub(crate) bench: BenchSelection,
    pub(crate) flitch: BenchSelection,
    pub(crate) blast: Option<BlastShapeRef>,
    pub(crate) name: String,
    pub(crate) anchor: [f64; 2],
    /// The footprint in plan, which a block link is matched against.
    pub(crate) face: std::sync::Arc<crate::model::arrangement::Face>,
    /// The footprint at the flitch base, for drawing.
    pub(crate) rings: Vec<Vec<glam::DVec3>>,
    /// Whether it is dug, rather than part of a dump or stockpile.
    pub(crate) dug: bool,
    /// Its blast's ground path, `Pit A/392/1`, which issues group it under.
    pub(crate) area: String,
    /// The nodes it is held to, when it is not left to the nearest road,
    /// with where each is.
    pub(crate) links: Vec<(crate::model::haulage::NodeId, glam::DVec3)>,
    /// Where it meets the network when left to the nearest road, and the
    /// grade-limited drive there.
    pub(crate) join: Option<glam::DVec3>,
    pub(crate) access_m: f64,
    pub(crate) connected: bool,
}

impl HaulBlock {
    /// Where trucks load: the anchor, at the flitch base.
    pub(crate) fn point(&self) -> glam::DVec3 {
        glam::DVec3::new(self.anchor[0], self.anchor[1], self.flitch.base)
    }
    pub(crate) fn reference(&self) -> HaulBlockRef {
        HaulBlockRef {
            solid: self.solid,
            flitch_base: self.flitch.base,
            face: self.face.clone(),
            probe: self.anchor,
        }
    }
}

/// What the Copy To dialog of a cut step has ticked: benches or flitches, by
/// solid and the bit pattern of their base RL.
#[derive(Clone, Debug, Default)]
pub(crate) struct CopyCutsDialog {
    pub(crate) targets: std::collections::HashSet<(crate::model::SolidId, u64)>,
}

impl CopyCutsDialog {
    pub(crate) fn set(&mut self, solid: crate::model::SolidId, base: f64, on: bool) {
        if on {
            self.targets.insert((solid, base.to_bits()));
        } else {
            self.targets.remove(&(solid, base.to_bits()));
        }
    }
}

/// A row of the Benching step's results: one bench, or one flitch inside it.
/// Selecting a row picks that slice of the solid out in the preview.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BenchSelection {
    /// RL at the bottom of the slice, which is also what names it.
    pub(crate) base: f64,
    pub(crate) top: f64,
    /// Whether the row is a flitch rather than a whole bench.
    pub(crate) is_flitch: bool,
}

/// What the Solids Setup page has to say about its preview, mirrored out of
/// `App` each frame so the page - which only ever reads editor state - can
/// caption the render window without reaching into the preview itself.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SolidPreviewSummary {
    /// No run has produced geometry for this solid yet. Distinct from Empty,
    /// which means a completed run found nothing.
    NotRun,
    /// Nothing to show: no solid selected, or it has no surfaces yet.
    Empty,
    /// The solid names surfaces, but none of them are loaded - unloading an
    /// item frees its geometry, so there is nothing to draw until it is
    /// loaded again.
    Unloaded,
    /// A build is running. `showing_previous` means the solid it is replacing
    /// is still on screen, so the caption should read as an update rather than
    /// as an empty pane.
    Building {
        showing_previous: bool,
    },
    /// A surface the solid needs is being read back from storage before the
    /// build can start.
    LoadingInputs {
        showing_previous: bool,
    },
    /// Ready to inspect. `volume` is present only for a built solid; a lone
    /// design surface encloses nothing. `waiting_on_unloaded` marks the
    /// half-built case: one of the two surfaces is loaded and the other is
    /// not, so this shows the design on its own rather than the volume.
    Ready {
        volume: Option<f64>,
        faces: usize,
        waiting_on_unloaded: bool,
    },
    Failed(String),
}

/// What the explorer's hover card pictures: a design layer or a project item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PreviewSubject {
    Layer(crate::model::LayerId),
    Item(crate::model::ItemRef),
}

/// How far the explorer's hover card has got with its picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum PreviewStatus {
    /// Nothing is being previewed.
    #[default]
    Idle,
    /// An unloaded surface is being read for the picture.
    Loading,
    /// The picture is drawn: by the renderer into
    /// [`ExplorerPreview::texture`], or, for a design layer, from
    /// [`ExplorerPreview::lines`] by the card itself.
    Ready,
    /// Not loaded, and not a kind the card reads in for itself.
    NotLoaded,
    /// Loaded, with nothing in it to draw.
    Empty,
    Failed(String),
}

/// One string of a design layer as its hover card draws it.
#[derive(Clone, Debug)]
pub(crate) struct PreviewLine {
    pub(crate) points: Vec<DVec3>,
    pub(crate) color: egui::Color32,
}

/// The explorer's hover card: a small picture of the row under the pointer,
/// turning slowly about it.
///
/// The explorer says what is hovered ([`Self::hovered`], each frame its
/// card is open); the app settles what can be drawn of it and reads an
/// unloaded surface in for it; the renderer draws an item into
/// [`Self::texture`]. A design layer's strings the card draws itself.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExplorerPreview {
    /// Set by the explorer while a row's card is open, taken by the app.
    pub(crate) hovered: Option<PreviewSubject>,
    pub(crate) subject: Option<PreviewSubject>,
    pub(crate) status: PreviewStatus,
    /// When the card opened on `subject`: the orbit's clock.
    pub(crate) started: Option<web_time::Instant>,
    /// The box the picture frames.
    pub(crate) bounds: Option<(DVec3, DVec3)>,
    pub(crate) lines: std::sync::Arc<Vec<PreviewLine>>,
    /// A raster's image, which the card shows flat as it is.
    pub(crate) image: Option<std::sync::Arc<egui::ColorImage>>,
    pub(crate) texture: Option<egui::TextureId>,
    /// The scene's background, behind a layer's strings as behind an item.
    pub(crate) background: egui::Color32,
}

impl ExplorerPreview {
    /// The card's picture, in points.
    pub(crate) const SIZE: egui::Vec2 = egui::vec2(240.0, 150.0);
    /// Looking down on the subject at this angle, in radians.
    pub(crate) const PITCH: f64 = 0.55;
    /// One turn about the subject every this many seconds.
    const TURN_SECONDS: f64 = 14.0;

    /// The orbit's heading now: a quarter turn off north to start, turning
    /// steadily from when the card opened.
    pub(crate) fn yaw(&self) -> f64 {
        let elapsed = self.started.map_or(0.0, |started| started.elapsed().as_secs_f64());
        -std::f64::consts::FRAC_PI_4 + elapsed * std::f64::consts::TAU / Self::TURN_SECONDS
    }

    /// The picture's centre, and how far it reaches from there to its top
    /// in world units, so that `bounds` fits at every heading: across, by
    /// its plan diagonal; up and down, by that diagonal foreshortened and its
    /// height.
    pub(crate) fn framing((lower, upper): (DVec3, DVec3)) -> (DVec3, f64) {
        const MARGIN: f64 = 1.08;
        let size = upper - lower;
        let across = size.truncate().length();
        let aspect = f64::from(Self::SIZE.x / Self::SIZE.y);
        let (sin_pitch, cos_pitch) = Self::PITCH.sin_cos();
        let half_height = (across / (2.0 * aspect)).max((across * sin_pitch + size.z * cos_pitch) / 2.0) * MARGIN;
        ((lower + upper) * 0.5, half_height.max(1e-6))
    }

    /// The direction the orbit looks in now.
    pub(crate) fn forward(&self) -> DVec3 {
        let (sin_pitch, cos_pitch) = Self::PITCH.sin_cos();
        let (sin_yaw, cos_yaw) = self.yaw().sin_cos();
        DVec3::new(cos_pitch * cos_yaw, cos_pitch * sin_yaw, -sin_pitch)
    }
}

/// How the Solids Setup page's preview is looking at its solid: an orbit
/// around the mesh's own centre, plus a zoom multiplier on the framing that
/// fits it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SolidPreviewView {
    /// Rotation about the vertical axis, in radians.
    pub(crate) yaw: f64,
    /// Elevation above the horizon, in radians, clamped short of the poles so
    /// the view never gimbals onto its up vector.
    pub(crate) pitch: f64,
    /// 1.0 frames the whole mesh; larger moves in.
    pub(crate) zoom_multiplier: f64,
    /// Offset of the framed centre from the mesh's own centre, in screen
    /// right/up units of the orbit's own basis, as a fraction of the framing
    /// radius - so a pan holds its place on screen as the view is zoomed.
    pub(crate) pan: [f64; 2],
}

impl Default for SolidPreviewView {
    /// Looking straight down with north up, the whole mesh framed: where the
    /// main viewport starts too.
    fn default() -> Self {
        Self {
            yaw: Self::NORTH_UP_LOOKING_DOWN,
            pitch: Self::MAX_PITCH,
            zoom_multiplier: 1.0,
            pan: [0.0; 2],
        }
    }
}

impl SolidPreviewView {
    /// Widest elevation either side of the horizon. Stopping short of
    /// straight down keeps the camera's up vector well defined.
    const MAX_PITCH: f64 = std::f64::consts::FRAC_PI_2 * 0.98;
    /// The yaw that puts north at the top of the image looking down; looking
    /// up, the opposite yaw does.
    const NORTH_UP_LOOKING_DOWN: f64 = std::f64::consts::FRAC_PI_2;

    /// Room left round the mesh at a zoom of one: the image's half-height is
    /// this many framing radii.
    pub(crate) const FRAMING_MARGIN: f64 = 1.15;

    fn orbit_by_pixels(&mut self, delta: [f64; 2], frame_height: f64) {
        // A drag across the full frame is half a turn, so the whole solid can
        // be walked around without the pointer leaving the panel.
        let scale = std::f64::consts::PI / frame_height.max(1.0);
        self.yaw -= delta[0] * scale;
        self.pitch = (self.pitch + delta[1] * scale).clamp(-Self::MAX_PITCH, Self::MAX_PITCH);
    }

    pub(crate) fn zoom_by_scroll(&mut self, scroll: f64) {
        self.zoom_multiplier = (self.zoom_multiplier * (scroll / 400.0).exp()).clamp(0.1, 40.0);
    }

    /// Orbit as the main viewport does: about `pivot`, a point given in
    /// framing radii from the mesh's centre, which holds its place on screen
    /// while the view turns round it. Without one, about the framed centre.
    pub(crate) fn orbit_about(&mut self, delta: [f64; 2], frame_height: f64, pivot: Option<glam::DVec3>) {
        // Where the pivot sits on screen, in framing radii from the image's
        // centre: its offset along the view's right and up axes, less the pan.
        let held = pivot.map(|pivot| {
            let (right, up) = self.screen_basis();
            (pivot, [pivot.dot(right) - self.pan[0], pivot.dot(up) - self.pan[1]])
        });
        self.orbit_by_pixels(delta, frame_height);
        if let Some((pivot, screen)) = held {
            let (right, up) = self.screen_basis();
            self.pan = [pivot.dot(right) - screen[0], pivot.dot(up) - screen[1]];
        }
    }

    /// Zoom with the point under `anchor` held still, as the main viewport's
    /// zoom towards the cursor does. `anchor` is the pointer's place in the
    /// image, `0..1` across and down, and `aspect` the image's width over its
    /// height.
    pub(crate) fn zoom_at(&mut self, scroll: f64, anchor: [f64; 2], aspect: f64) {
        // The pointer's offset from the image's centre, in framing radii:
        // the image is `FRAMING_MARGIN / zoom` radii from its centre to its top.
        let offset = |zoom: f64| {
            let half_height = Self::FRAMING_MARGIN / zoom.max(0.05);
            [(anchor[0] - 0.5) * 2.0 * half_height * aspect, (0.5 - anchor[1]) * 2.0 * half_height]
        };
        let before = offset(self.zoom_multiplier);
        self.zoom_by_scroll(scroll);
        let after = offset(self.zoom_multiplier);
        self.pan[0] += before[0] - after[0];
        self.pan[1] += before[1] - after[1];
    }

    /// Slide the view across the frame. The drag is divided by the zoom, so
    /// the point under the pointer stays under it at any magnification.
    pub(crate) fn pan_by_pixels(&mut self, delta: [f64; 2], frame_height: f64) {
        let scale = 2.0 / (frame_height.max(1.0) * self.zoom_multiplier.max(0.05));
        self.pan[0] -= delta[0] * scale;
        self.pan[1] += delta[1] * scale;
    }

    /// The framed point, given the mesh's own centre and framing radius.
    pub(crate) fn framed_center(self, center: glam::DVec3, radius: f64) -> glam::DVec3 {
        let (right, up) = self.screen_basis();
        center + (right * self.pan[0] + up * self.pan[1]) * radius
    }

    /// The view direction this orbit looks along, matching the one the
    /// renderer builds from the same angles.
    pub(crate) fn forward(self) -> glam::DVec3 {
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        glam::DVec3::new(cos_pitch * cos_yaw, cos_pitch * sin_yaw, -sin_pitch).normalize()
    }

    /// Screen right and up vectors of this view, for projecting world axes
    /// onto the preview image.
    pub(crate) fn screen_basis(self) -> (glam::DVec3, glam::DVec3) {
        let forward = self.forward();
        let right = forward.cross(glam::DVec3::Z).normalize_or_zero();
        let right = if right == glam::DVec3::ZERO { glam::DVec3::X } else { right };
        (right, right.cross(forward))
    }

    /// Swing the orbit round to one of the gizmo's named directions, matching
    /// the view directions `Graphics::set_standard_view` gives the main
    /// camera so both cameras answer a gizmo click the same way.
    pub(crate) fn face(&mut self, view: StandardView) {
        let (yaw, pitch) = match view {
            StandardView::Up => (Self::NORTH_UP_LOOKING_DOWN, Self::MAX_PITCH),
            StandardView::Down => (-Self::NORTH_UP_LOOKING_DOWN, -Self::MAX_PITCH),
            StandardView::North => (-std::f64::consts::FRAC_PI_2, 0.0),
            StandardView::South => (std::f64::consts::FRAC_PI_2, 0.0),
            StandardView::West => (0.0, 0.0),
            StandardView::East => (std::f64::consts::PI, 0.0),
        };
        self.yaw = yaw;
        self.pitch = pitch;
    }

    pub(crate) fn hash_into(self, hasher: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.yaw.to_bits().hash(hasher);
        self.pitch.to_bits().hash(hasher);
        self.zoom_multiplier.to_bits().hash(hasher);
        self.pan[0].to_bits().hash(hasher);
        self.pan[1].to_bits().hash(hasher);
    }
}

/// What a held preview framing is held for: one editing session of the
/// sequence editor, measured against one Solids run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreviewFramingHold {
    pub(crate) edition: u64,
    pub(crate) generation: Option<u64>,
}

/// Which of the two volumes a design surface and a topography enclose is
/// wanted, when they cross each other.
///
/// A design surface rarely stays on one side of the ground: a pit shell
/// carries a crest that runs out over natural surface, a dump design toes out
/// into a hillside. Where it crosses, the two surfaces bound *two* volumes -
/// the ground cut away below the design, and the material placed above it -
/// and a solid is one or the other, never both. Taking both is what merges
/// the two surfaces into an unusable shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SolidRegion {
    /// Where the design lies below the topography: the excavated volume of a
    /// pit or a cut.
    Cut,
    /// Where the design lies above the topography: the placed volume of a
    /// dump or a stockpile.
    Fill,
}

impl SolidRegion {
    pub(crate) const ALL: [Self; 2] = [Self::Cut, Self::Fill];

    /// The region a solid of this kind is made of: ground taken out for a pit,
    /// material placed on top for a dump or stockpile.
    pub(crate) fn of_solid(kind: crate::model::SolidKind) -> Self {
        match kind {
            crate::model::SolidKind::Pit => Self::Cut,
            crate::model::SolidKind::Dump | crate::model::SolidKind::Stockpile => Self::Fill,
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Cut => tr!("common-cut"),
            Self::Fill => tr!("common-fill"),
        }
    }

    /// One line describing what the region covers, for the tool's help panel.
    pub(crate) fn description(self) -> String {
        match self {
            Self::Cut => tr!("state-volume-below-design-surface"),
            Self::Fill => tr!("state-volume-above-design-surface"),
        }
    }
}

/// Which of two merged surfaces Merge Surfaces keeps where both lie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MergeKeep {
    Lower,
    Upper,
}

/// Which sheet Clean Surface keeps where a surface folds over itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CleanFoldKeep {
    #[default]
    Upper,
    Lower,
}

/// Which side of a reference topology to remove from a surface being trimmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriSurfaceCutSide {
    /// Remove geometry above the reference topology; keep geometry below it.
    CutTop,
    /// Remove geometry below the reference topology; keep geometry above it.
    CutBottom,
}

/// Where a Clip to Surface limit comes from, as chosen in its dialog row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TriCutSource {
    /// A surface picked in the dialog or the view, the usual choice.
    #[default]
    Surface,
    /// A typed RL, the same height everywhere.
    Level,
    /// A typed depth below a surface (Keep above only).
    Depth,
}

/// The Keep below limit of Clip to Surface: a surface, or an RL.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TriUpperCut {
    Surface(TriangulationId),
    Level(f64),
}

/// The Keep above limit of Clip to Surface: a surface, an RL, or a depth
/// below a ground surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TriLowerCut {
    Surface(TriangulationId),
    Level(f64),
    Depth { ground: TriangulationId, depth: f64 },
}

/// Which part of a surface to retain when clipping it with an XY polyline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TriPolylineClipMode {
    #[default]
    KeepInside,
    KeepOutside,
}

/// Destination for generated contour polylines in the active project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContourOutputLayer {
    New(String),
    Existing(LayerId),
}

/// What the current scene selection offers the tools that run on it.
///
/// Counting here rather than where it is shown keeps the document out of the
/// UI code and the scan off the frame: `App::refresh_selection_counts` fills
/// this in once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SelectionCounts {
    /// Selected design objects of any kind.
    pub(crate) objects: usize,
    /// Selected polylines; circles are not among them.
    pub(crate) polylines: usize,
    /// Selected pit designs, and closed polylines that could become one:
    /// what the Pit Design tool opens.
    pub(crate) pit_designable: usize,
    /// Selected design objects able to contribute an edge to a triangulation.
    pub(crate) triangulation_sources: usize,
    /// Selected design points and open-string vertices, which a surface can
    /// be built from.
    pub(crate) surface_points: usize,
    /// Selected triangulations that are loaded, and so have a mesh to work on.
    pub(crate) triangulations: usize,
    /// Selected point clouds that are loaded, and so have points to work on.
    pub(crate) point_clouds: usize,
    /// Loaded drill-hole datasets the selection reaches, whole or by
    /// individually picked holes, and so with intervals to estimate from.
    pub(crate) drill_holes: usize,
    /// Selected holes, a dataset taken whole standing for every hole in it,
    /// which reference points are placed on.
    pub(crate) reference_holes: usize,
    /// Selected block models that are loaded, and so have blocks to work on.
    pub(crate) block_models: usize,
    /// Selected design polylines that are not closed, which Clean Strings
    /// works on.
    pub(crate) open_strings: usize,
    /// Selected prismoids, which Mask Prismoids masks or unmasks.
    pub(crate) prismoid_cells: usize,
    /// Of those, the ones masked by hand.
    pub(crate) masked_prismoid_cells: usize,
    /// The prismoids masked by hand in the selected loaded grids, which
    /// Unmask All Prismoids unmasks.
    pub(crate) grid_masked_cells: usize,
    /// Selected points on quality-marked layers, which Misfit at Holes
    /// compares; counted only while its pick is up.
    pub(crate) quality_points: usize,
}

/// The tools that work on a set of design objects or holes, which have no
/// names to list: their dialogs state the set and change it with Pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionPickTool {
    SetAxis,
    InsertAtElevation,
    /// Has no dialog: opens straight into the pick when the selection holds
    /// too little to run on, and runs on Done.
    InsertAtIntersection,
    CreateTriangulation,
    ReferencePoints,
    ReferenceSurface,
    /// The holes and quality points compared; the grid is chosen apart.
    HoleMisfit,
    /// Has no dialog: opens straight into the pick when no prismoid is
    /// selected, and masks or unmasks on Done.
    MaskPrismoids,
    /// The holes measured; the surface is chosen apart.
    ThicknessPoints,
    InsertAtSpacing,
    Thin,
    Smooth,
    /// Reverse and Clean Strings have no dialog: each opens straight into
    /// the pick when the selection holds nothing for it, and runs on Done.
    Reverse,
    CleanStrings,
}

/// A tool's Pick in progress. Its dialog is hidden and the viewport selects
/// again, a click adding or dropping one item and a box adding what it
/// takes; Done hands the selection to the tool, and cancelling puts back the
/// selection the pick started from.
#[derive(Clone, Debug)]
pub(crate) struct SelectionPick {
    pub(crate) tool: SelectionPickTool,
    pub(crate) handles_before: HashSet<SceneEntityId>,
    pub(crate) holes_before: HashSet<DrillHoleRef>,
}

/// A triangulation tool's input temporarily being filled from a viewport
/// click: a surface, or the clip tool's boundary polyline.
/// Keeping one shared mode prevents overlapping dialogs from competing for a
/// click and lets Escape cancel the pick without closing the owning tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriangulationPickTarget {
    TrimTopology,
    TrimSurface,
    CutPitTopology,
    CutPitShell,
    IncludeTopology,
    IncludeShape,
    ClipToUpper,
    ClipToLower,
    /// The design surface half of the Build Solid tool.
    SolidDesign,
    /// The topography half of the Build Solid tool.
    SolidTopography,
    /// The closed polyline the clip tool cuts its surface along.
    ClipBoundary,
    /// The surface the clip tool cuts.
    ClipSurface,
    /// The surface Slice by Z cuts.
    SliceSurface,
    /// The surface contour lines are generated from.
    ContourSurface,
    /// The surface Smooth Surface smooths.
    SmoothSurface,
    /// The surface Clean Surface repairs.
    CleanSurface,
    /// The upper surface of Difference between Surfaces.
    DifferenceUpper,
    /// The lower surface of Difference between Surfaces.
    DifferenceLower,
    /// The first surface of Merge Surfaces.
    MergeFirst,
    /// The second surface of Merge Surfaces.
    MergeSecond,
    /// The roof half of the Build Prismoid Grid tool.
    PrismoidRoof,
    /// The floor half of the Build Prismoid Grid tool.
    PrismoidFloor,
    /// The topography Trim Prismoid Grids to Topography trims to.
    PrismoidTrimTopology,
    /// The closed polyline Mask Prismoid Grid by Polyline masks along.
    PrismoidMaskBoundary,
    /// One of the seam's two surfaces Clip to Surface clips.
    ClipToSeam,
    /// The seam's other surface.
    ClipToSeamOther,
    /// The surface Thickness Points measures against.
    ThicknessSurface,
    /// The surface Thickness Surfaces hangs the seam's other surface from.
    SeamSurface,
    /// The surface Rain Simulation rains on.
    WaterSurface,
    /// The surface Simplify thins.
    SimplifySurface,
}

/// What a tool works on, chosen in its dialog. The app derives what follows
/// from it (the output's name, the elevation range, the variables on offer),
/// exactly as it does for a subject taken from the selection at open.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ToolSubject {
    ClipSurface(TriangulationId),
    SliceSurface(TriangulationId),
    ContourSurface(TriangulationId),
    SmoothSurface(TriangulationId),
    CleanSurface(TriangulationId),
    WaterSurface(TriangulationId),
    SimplifySurface(TriangulationId),
    OreBlockModel(BlockModelId),
    /// The whole collection: a subset of its holes comes only from holes
    /// picked in the viewport before the dialog opened.
    BlockModelDrillholes(crate::model::drill_hole::DrillHoleId),
    TinPointCloud(PointCloudId),
    ClassifyPointClouds(Vec<PointCloudId>),
    PrismoidQualities(PrismoidGridId),
    PrismoidSurface(PrismoidGridId),
    MisfitGrid(PrismoidGridId),
    /// The grids ticked for a regular block model, in any order.
    RegularBlockGrids(Vec<PrismoidGridId>),
    MaskGrid(PrismoidGridId),
    ThicknessSurface(TriangulationId),
    SeamSurface(TriangulationId),
}

impl TriangulationPickTarget {
    pub(crate) fn prompt(self) -> String {
        match self {
            Self::TrimTopology | Self::CutPitTopology | Self::IncludeTopology | Self::PrismoidTrimTopology => tr!("state-click-topology-viewport"),
            Self::CutPitShell => tr!("state-click-pit-shell-viewport"),
            Self::IncludeShape => tr!("state-click-pit-stockpile-solid-viewport"),
            Self::SolidDesign => tr!("state-click-design-surface-viewport"),
            Self::SolidTopography => tr!("state-click-topography-viewport"),
            Self::TrimSurface
            | Self::ClipSurface
            | Self::SliceSurface
            | Self::ContourSurface
            | Self::WaterSurface
            | Self::SimplifySurface
            | Self::SmoothSurface
            | Self::CleanSurface
            | Self::DifferenceUpper
            | Self::DifferenceLower
            | Self::MergeFirst
            | Self::MergeSecond
            | Self::ClipToUpper
            | Self::ClipToLower
            | Self::PrismoidRoof
            | Self::PrismoidFloor => tr!("state-click-surface-viewport"),
            Self::ClipBoundary | Self::PrismoidMaskBoundary => tr!("state-click-closed-polyline-viewport"),
            Self::ClipToSeam | Self::ClipToSeamOther | Self::ThicknessSurface | Self::SeamSurface => tr!("state-click-surface-viewport"),
        }
    }

    /// Whether the click picks a closed polyline rather than a surface.
    pub(crate) fn picks_boundary(self) -> bool {
        matches!(self, Self::ClipBoundary | Self::PrismoidMaskBoundary)
    }
}

/// The default metres within which Trim Prismoid Grids takes the topography
/// as on a roof or floor (GPS pickups are good to a few centimetres).
pub(crate) const PRISMOID_TRIM_ALLOWANCE: f64 = 0.05;

const SLICE_PREVIEW_DEFAULT_WIDTH_POINTS: f64 = 220.0;
const SLICE_PREVIEW_DEFAULT_FILL: f64 = 0.72;
const SLICE_PREVIEW_ZOOM_SENSITIVITY: f64 = 0.005;
const SLICE_PREVIEW_MIN_ZOOM_MULTIPLIER: f64 = 0.01;
const SLICE_PREVIEW_MAX_ZOOM_MULTIPLIER: f64 = 100.0;

/// Independent plan-camera navigation for the vertical-slice overview.
///
/// This state deliberately stores only an XY camera offset and zoom scale. It
/// never mutates the slice centre, direction, width, or line length used by
/// the section view itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SlicePreviewNavigation {
    center_offset_xy: [f64; 2],
    zoom_multiplier: f64,
}

impl Default for SlicePreviewNavigation {
    fn default() -> Self {
        Self {
            center_offset_xy: [0.0; 2],
            zoom_multiplier: 1.0,
        }
    }
}

impl SlicePreviewNavigation {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn center_offset_xy(self) -> [f64; 2] {
        self.center_offset_xy
    }

    pub(crate) fn zoom_multiplier(self) -> f64 {
        self.zoom_multiplier
    }

    /// Pan in physical pixels. The map follows the pointer, matching the main
    /// plan viewport's middle-drag behaviour.
    pub(crate) fn pan_by_pixels(&mut self, delta_px: [f64; 2], current_zoom: f64, viewport_height_px: f64) -> bool {
        if !delta_px.iter().all(|value| value.is_finite()) || !current_zoom.is_finite() || current_zoom <= 0.0 || !viewport_height_px.is_finite() || viewport_height_px <= 0.0 {
            return false;
        }
        let world_per_pixel = 2.0 * current_zoom / viewport_height_px;
        self.center_offset_xy[0] -= delta_px[0] * world_per_pixel;
        self.center_offset_xy[1] += delta_px[1] * world_per_pixel;
        delta_px != [0.0; 2]
    }

    /// Apply a wheel delta while keeping the world point under `cursor_px`
    /// stationary. Positive scroll zooms in, matching the main plan camera.
    pub(crate) fn zoom_at_pixel(&mut self, scroll: f64, cursor_px: [f64; 2], viewport_px: [f64; 2], fitted_zoom: f64) -> bool {
        if !scroll.is_finite()
            || scroll == 0.0
            || !cursor_px.iter().all(|value| value.is_finite())
            || !viewport_px.iter().all(|value| value.is_finite())
            || viewport_px[0] <= 0.0
            || viewport_px[1] <= 0.0
            || !fitted_zoom.is_finite()
            || fitted_zoom <= 0.0
        {
            return false;
        }

        let scale = if scroll > 0.0 {
            1.0 / (1.0 + SLICE_PREVIEW_ZOOM_SENSITIVITY * scroll)
        } else {
            1.0 - SLICE_PREVIEW_ZOOM_SENSITIVITY * scroll
        };
        let old_multiplier = self.zoom_multiplier;
        let new_multiplier = (old_multiplier * scale).clamp(SLICE_PREVIEW_MIN_ZOOM_MULTIPLIER, SLICE_PREVIEW_MAX_ZOOM_MULTIPLIER);
        if new_multiplier == old_multiplier {
            return false;
        }

        let old_zoom = fitted_zoom * old_multiplier;
        let new_zoom = fitted_zoom * new_multiplier;
        let ndc_x = -1.0 + 2.0 * cursor_px[0] / viewport_px[0];
        let ndc_y = 1.0 - 2.0 * cursor_px[1] / viewport_px[1];
        let aspect = viewport_px[0] / viewport_px[1];
        let zoom_delta = old_zoom - new_zoom;
        self.center_offset_xy[0] += ndc_x * aspect * zoom_delta;
        self.center_offset_xy[1] += ndc_y * zoom_delta;
        self.zoom_multiplier = new_multiplier;
        true
    }
}

/// Fitted half-height for the slice overview's stable logical-point scale.
/// Increasing a preview dimension reveals more terrain instead of stretching
/// the same fitted extent.
pub(crate) fn fitted_slice_preview_zoom(slice_half_length: f64, viewport_height_px: u32, scale_factor: f64) -> f64 {
    let half_length = slice_half_length.max(1.0);
    let world_per_point = (half_length * 2.0) / (SLICE_PREVIEW_DEFAULT_WIDTH_POINTS * SLICE_PREVIEW_DEFAULT_FILL);
    let logical_height = f64::from(viewport_height_px.max(1)) / scale_factor.max(1.0e-6);
    (world_per_point * logical_height * 0.5).max(1.0e-4)
}

impl TriPolylineClipMode {
    pub(crate) fn label(self) -> String {
        match self {
            Self::KeepInside => tr!("state-keep-inside"),
            Self::KeepOutside => tr!("state-keep-outside"),
        }
    }
}

impl TriSurfaceCutSide {
    /// User-facing result label. These describe the side the output retains,
    /// which is less ambiguous than the historical "cut top/bottom" wording.
    pub(crate) fn trim_label(self) -> String {
        match self {
            Self::CutTop => tr!("state-trim-below"),
            Self::CutBottom => tr!("state-trim-above"),
        }
    }

    pub(crate) fn retained_relation(self) -> String {
        match self {
            Self::CutTop => tr!("state-below"),
            Self::CutBottom => tr!("state-above"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OreFilterMode {
    GreaterOrEqual,
    LessOrEqual,
    Between,
}

/// Phase of the Create Triangulation workflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriCreatePhase {
    MainDialog,
}

/// A failed Create Triangulation run, retained for the failure dialog.
#[derive(Clone, Debug)]
pub(crate) struct TriCreateFailure {
    pub(crate) message: String,
    pub(crate) name: String,
    pub(crate) object_ids: Vec<ObjectId>,
    pub(crate) surface_type: TriSurfaceType,
    /// True when welding endpoints at the coarse tolerance would change the
    /// input, i.e. a retry is worth offering.
    pub(crate) weld_retry_available: bool,
    /// True when an open terrain surface can be retried by retaining the
    /// higher of conflicting breakline edges.
    pub(crate) upper_surface_retry_available: bool,
    /// Whether this failed attempt already included the optional coarse weld.
    /// An upper-surface retry must preserve that weld or it can regress to the
    /// preceding near-vertex failure.
    pub(crate) coarse_weld_applied: bool,
    /// Exact failed-input geometry to highlight while this failure is open.
    pub(crate) diagnostic: TriCreateDiagnostic,
}

/// World-space geometry associated with a Create Triangulation failure.
/// Keeping this authoritative lets camera changes reproject the highlight
/// without rerunning or guessing from the human-readable error message.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TriCreateDiagnostic {
    pub(crate) markers_world: Vec<DVec3>,
    pub(crate) segments_world: Vec<[DVec3; 2]>,
}

/// Which sub-mode the Relimit Line tool is operating in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RelimitMode {
    Intersect,
    AbsoluteLength,
    RelativeLength,
}

/// Which endpoint of a line the Relimit tool will move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TrimEnd {
    Start,
    End,
}

/// Named orientations selectable from the orientation gizmo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StandardView {
    Up,
    Down,
    North,
    South,
    West,
    East,
}

impl StandardView {
    /// Localised name used in user-facing activity reports.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Up => tr!("common-up"),
            Self::Down => tr!("common-down"),
            Self::North => tr!("state-north"),
            Self::South => tr!("state-south"),
            Self::West => tr!("state-west"),
            Self::East => tr!("state-east"),
        }
    }
}

/// One candidate relimit operation, stored entirely in world space so its
/// screen-space hit region and preview can be reprojected every frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RelimitCandidate {
    /// Which source endpoint this operation moves.
    pub(crate) end: TrimEnd,
    /// World-space destination for that endpoint.
    pub(crate) target: DVec3,
    /// True if the line grows (extend, yellow); false if it shrinks (trim, red).
    pub(crate) is_extension: bool,
}

/// One segment in a Fuse-into-polyline chain.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FuseSegment {
    pub(crate) object_id: ObjectId,
    /// When true, the segment's vertices are consumed end→start instead of start→end.
    pub(crate) reversed: bool,
    /// Vertex at which a closed polyline is opened for insertion into the chain.
    pub(crate) start_index: usize,
    pub(crate) closed: bool,
    /// When true, the segment's first ordered vertex was designated as the
    /// join with the chain tail and sits (visually) on it, so commit drops it
    /// instead of keeping a doubled point / micro edge.
    pub(crate) weld_start: bool,
}

/// A transient message shown in the bottom status bar. Generic shape so any
/// background task (save, contour generation, etc.) can drive the same UI slot
/// without per-task plumbing.
#[derive(Clone, Debug)]
pub(crate) struct StatusBarMessage {
    /// The task's ticket, which is what follows it from frame to frame.
    pub(crate) ticket: u64,
    pub(crate) text: String,
    /// `Some(f)` in `0.0..=1.0` fills the bar to that fraction and labels it
    /// with the percentage; `None` is indeterminate (marquee, no percentage).
    pub(crate) progress: Option<f32>,
    /// `Some((done, total))` when the task counts discrete items (mesh
    /// vertices/faces), appending "(x of y)" to the percentage.
    pub(crate) units: Option<(u64, u64)>,
    /// When the task began, for the time it has been running.
    pub(crate) started: web_time::Instant,
    /// Whether the task can be stopped from the status bar's list.
    pub(crate) cancellable: bool,
}

/// How many finished tasks the status bar's list keeps.
pub(crate) const TASK_HISTORY_LEN: usize = 10;

/// A reported task that ran to completion. The newest is what the idle bar
/// shows at 100%; the last few are listed when the readout is clicked.
#[derive(Clone, Debug)]
pub(crate) struct FinishedTask {
    /// The ticket it ran under, matching its [`StatusBarMessage::ticket`].
    pub(crate) ticket: u64,
    /// Task label without its trailing ellipsis, e.g. "Generating contours".
    pub(crate) text: String,
    /// Item count the task worked through, shown as "(y of y)" when known.
    pub(crate) total_units: Option<u64>,
    /// How long it ran.
    pub(crate) duration: std::time::Duration,
}

impl FinishedTask {
    pub(crate) fn new(ticket: u64, label: &str, units: Option<(u64, u64)>, duration: std::time::Duration) -> Self {
        Self {
            ticket,
            // Labels are written as "Generating contours…"; drop the trailing
            // ellipsis so the idle text isn't "Generating contours…: Finished".
            text: label.trim_end_matches(['.', '…', ' ']).to_owned(),
            // Progress reports are throttled, so the last one received can be
            // short of the total even though the task ran to completion. Only
            // the total is kept; the idle bar shows it as "y of y".
            total_units: units.map(|(_done, total)| total),
            duration,
        }
    }
}

/// The plane through the three picked points, as the Strike and Dip tool
/// reports it.
///
/// Dip and strike are read off the plane itself rather than off the section
/// the picks happen to cut, so the pair is the plane's own attitude however
/// the three points were placed. Picking a level crest line and a toe point -
/// the way a bench face is measured - gives the batter angle as the dip, which
/// is what this measured before it was named for the plane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BatterAngleMeasurement {
    /// Dip: the plane's steepest slope, in degrees below horizontal.
    pub(crate) dip_degrees: f64,
    /// Strike: the bearing of the plane's horizontal line, in degrees
    /// clockwise from grid north, by the right-hand rule - the dip falls 90°
    /// clockwise of it. `None` for a horizontal plane, which has no strike.
    pub(crate) strike_degrees: Option<f64>,
    /// Closest point on the infinite 3D line through the first two picks.
    /// The overlay draws the perpendicular connector out to here.
    pub(crate) projection: DVec3,
}

pub(crate) fn batter_angle_measurement(points: &[DVec3]) -> Option<BatterAngleMeasurement> {
    let [a, b, c] = points.get(..3)? else {
        return None;
    };
    let ab = *b - *a;
    let ab_len_sq = ab.length_squared();
    if ab_len_sq <= 1.0e-12 {
        return None;
    }

    // Project in 3D so sloping and vertical baselines get the shortest
    // connector, just as level crest/toe lines do.
    let t = (*c - *a).dot(ab) / ab_len_sq;
    let projection = *a + ab * t;
    if c.distance_squared(projection) <= 1.0e-18 {
        return None;
    }

    // Turned upward, so its horizontal part points down the dip: the plane is
    // z = z0 - (n.x·dx + n.y·dy) / n.z, whose steepest descent runs along
    // (n.x, n.y) once n.z is positive.
    let mut normal = (*b - *a).cross(*c - *a);
    if normal.z < 0.0 {
        normal = -normal;
    }
    let down_dip = normal.truncate();
    let dip_degrees = down_dip.length().atan2(normal.z.abs()).to_degrees();
    // A horizontal plane dips nowhere, so it has no line of strike to name.
    let strike_degrees = (down_dip.length() > 1.0e-12).then(|| {
        // Bearings run clockwise from grid north, which is +Y: east over
        // north, rather than the north-over-east of a mathematical angle.
        let dip_direction = down_dip.x.atan2(down_dip.y).to_degrees();
        (dip_direction - 90.0).rem_euclid(360.0)
    });

    Some(BatterAngleMeasurement {
        dip_degrees,
        strike_degrees,
        projection,
    })
}

/// A segment's figures from its first end to its second: the rise and grade
/// are positive uphill that way. An arc is measured along itself in plan, as
/// `polyline_length` does, and end to end for its rise and bearing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SegmentReadout {
    /// Length in 3D, along an arc.
    pub(crate) length: f64,
    pub(crate) plan: f64,
    pub(crate) rise: f64,
    /// Degrees clockwise from grid north; `None` for a vertical segment.
    pub(crate) bearing_degrees: Option<f64>,
    /// Degrees above level, signed as the rise: 90 when vertical.
    pub(crate) grade_degrees: f64,
    /// Rise over plan length in percent; `None` for a vertical segment.
    pub(crate) grade_percent: Option<f64>,
}

/// The readout from `start` to `end`, `bulge` making it an arc; `None` for a
/// segment of no length.
pub(crate) fn segment_readout(start: DVec3, end: DVec3, bulge: f64) -> Option<SegmentReadout> {
    let chord = end - start;
    let plan = match crate::model::geometry::bulge_arc_parameters(start, end, bulge) {
        Some((_, _, sweep, radius)) => radius * sweep.abs(),
        None => chord.truncate().length(),
    };
    let length = plan.hypot(chord.z);
    if length <= 1.0e-9 {
        return None;
    }
    // Relative, so a vertical edge far from the origin keeps its form.
    let vertical = plan <= 1.0e-6 * length.max(1.0);
    Some(SegmentReadout {
        length,
        plan,
        rise: chord.z,
        // Clockwise from grid north, as the strike above, at the two places
        // shown, a hair west of north reading 0 rather than 360.
        bearing_degrees: (!vertical).then(|| {
            let bearing = (chord.x.atan2(chord.y).to_degrees().rem_euclid(360.0) * 100.0).round() / 100.0;
            if bearing >= 360.0 { 0.0 } else { bearing + 0.0 }
        }),
        grade_degrees: chord.z.atan2(plan).to_degrees(),
        grade_percent: (!vertical).then_some(100.0 * chord.z / plan),
    })
}

pub(crate) const CIRCLE_TYPED_RESET_DISTANCE_POINTS: f32 = 8.0;

/// Copy Along a String, a step inside the Polyline tool: the stroke's first
/// vertex when it was started, and the run's first pick once made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CopyAlong {
    /// A finished or restarted stroke no longer starts here, and ends it.
    pub(crate) anchor: Option<DVec3>,
    /// The string, its vertex and where that vertex is.
    pub(crate) first: Option<(ObjectId, usize, DVec3)>,
}

/// The copy along a string under way, if it still belongs to the Polyline
/// tool and the stroke it was started on.
pub(crate) fn copy_along_live(editor: &EditorState) -> Option<&CopyAlong> {
    editor.copy_along.as_ref().filter(|copy| {
        editor.active_tool == ActiveTool::MakePoly
            && !editor.poly_finish_dialog
            && editor.active_workspace.has_drawing_aids()
            && editor.pending_stroke.first().copied() == copy.anchor
    })
}

/// Carry On a String or Redraw Between Vertices, a step inside the Polyline
/// tool: waiting for a string's vertex to be picked, then drawing from it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StringRework {
    Picking,
    /// Drawing on from vertex `start` of string `id`, which read `before`
    /// when picked; the stroke starts at that vertex, `anchor`.
    From {
        id: ObjectId,
        start: usize,
        before: Object,
        anchor: DVec3,
    },
    PickingRun,
    /// As `From`; a click on another vertex of the string ends the run.
    Redraw {
        id: ObjectId,
        start: usize,
        before: Object,
        anchor: DVec3,
    },
}

/// The carry on or redraw under way, if it still belongs to the Polyline
/// tool and, once picked, to the stroke that starts at the string's vertex.
pub(crate) fn string_rework_live(editor: &EditorState) -> Option<&StringRework> {
    editor.string_rework.as_ref().filter(|rework| {
        editor.active_tool == ActiveTool::MakePoly
            && editor.active_workspace.has_drawing_aids()
            && match rework {
                StringRework::Picking | StringRework::PickingRun => editor.pending_stroke.is_empty(),
                StringRework::From { anchor, .. } | StringRework::Redraw { anchor, .. } => editor.pending_stroke.first() == Some(anchor),
            }
    })
}

impl EditorState {
    /// Draw on from vertex `start` of `string`: the stroke starts at that
    /// vertex. A closed string has no end: false, and the carry on ends.
    pub(crate) fn carry_on_from(&mut self, string: Object, start: usize) -> bool {
        let Object::Polyline { id, verts, closed: false, .. } = &string else {
            self.string_rework = None;
            return false;
        };
        let (id, Some(anchor)) = (*id, verts.get(start).map(|vertex| vertex.pos)) else {
            return false;
        };
        self.line_chain.clear();
        self.copy_along = None;
        self.pending_stroke = vec![anchor];
        self.string_rework = Some(StringRework::From {
            id,
            start,
            before: string,
            anchor,
        });
        true
    }

    /// Redraw string `string` from its vertex `start`: the stroke starts at
    /// that vertex. Unlike a carry on, a closed string is taken.
    pub(crate) fn redraw_from(&mut self, string: Object, start: usize) -> bool {
        let Object::Polyline { id, verts, .. } = &string else {
            return false;
        };
        let (id, Some(anchor)) = (*id, verts.get(start).map(|vertex| vertex.pos)) else {
            return false;
        };
        self.line_chain.clear();
        self.copy_along = None;
        self.pending_stroke = vec![anchor];
        self.string_rework = Some(StringRework::Redraw {
            id,
            start,
            before: string,
            anchor,
        });
        true
    }

    /// Undo or redo ends a carry on or redraw, and the stroke drawn from the
    /// string with it: the step may change the string, and the next click
    /// starts afresh. True when there was one to end.
    pub(crate) fn end_string_rework_for_history_step(&mut self) -> bool {
        let Some(rework) = string_rework_live(self) else {
            return false;
        };
        if matches!(rework, StringRework::From { .. } | StringRework::Redraw { .. }) {
            self.pending_stroke.clear();
            self.poly_finish_dialog = false;
            self.poly_finish_dialog_px = None;
        }
        self.string_rework = None;
        true
    }
}

/// What the Next Vertex panel holds: a point to add as typed, and a step
/// from the last vertex by bearing, level distance and dip.
#[derive(Clone, Debug, Default)]
pub(crate) struct NextVertexPanel {
    pub(crate) point: [f64; 3],
    /// Degrees clockwise from grid north.
    pub(crate) bearing: f64,
    pub(crate) distance: f64,
    /// Degrees above level; 0 keeps the last vertex's height.
    pub(crate) dip: f64,
    /// The section up while the panel is open, set each frame, so a typed
    /// point is tested where it would land on it.
    pub(crate) section: Option<crate::rendering::camera::SectionSlab>,
}

/// Transient state for the centre-to-radius phase of MakeCircle.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CircleDraft {
    pub(crate) center: DVec3,
    pub(crate) radius_text: String,
    /// Physical-pixel cursor position at the first typed character.
    pub(crate) typing_origin_screen_px: Option<(f32, f32)>,
    pub(crate) focus_requested: bool,
}

impl CircleDraft {
    pub(crate) fn new(center: DVec3) -> Self {
        Self {
            center,
            radius_text: String::new(),
            typing_origin_screen_px: None,
            focus_requested: true,
        }
    }

    /// A typed radius is deliberately limited to unsigned decimal notation.
    pub(crate) fn typed_radius(&self) -> Option<f64> {
        let text = self.radius_text.as_str();
        let valid_decimal = !text.is_empty()
            && text.chars().any(|ch| ch.is_ascii_digit())
            && text.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
            && text.chars().filter(|&ch| ch == '.').count() <= 1;
        if !valid_decimal {
            return None;
        }
        text.parse::<f64>().ok().filter(|radius| radius.is_finite() && *radius > f64::EPSILON)
    }

    pub(crate) fn mouse_radius(&self, cursor: Option<DVec3>) -> Option<f64> {
        cursor
            .map(|cursor| cursor.truncate().distance(self.center.truncate()))
            .filter(|radius| radius.is_finite() && *radius > f64::EPSILON)
    }

    pub(crate) fn preview_radius(&self, cursor: Option<DVec3>) -> Option<f64> {
        self.typed_radius().or_else(|| self.mouse_radius(cursor))
    }

    pub(crate) fn pointer_commit_radius(&self, cursor: Option<DVec3>) -> Option<f64> {
        self.mouse_radius(cursor)
    }

    pub(crate) fn note_radius_text_changed(&mut self, was_empty: bool, cursor_screen_px: Option<(f32, f32)>) {
        if self.radius_text.is_empty() {
            self.typing_origin_screen_px = None;
        } else if was_empty {
            self.typing_origin_screen_px = cursor_screen_px;
        }
    }

    /// Clear typed-radius mode after a deliberate, DPI-independent pointer move.
    pub(crate) fn reset_typed_for_pointer_movement(&mut self, cursor_screen_px: Option<(f32, f32)>, pixels_per_point: f32) -> bool {
        let (Some(origin), Some(cursor)) = (self.typing_origin_screen_px, cursor_screen_px) else {
            return false;
        };
        let dx = cursor.0 - origin.0;
        let dy = cursor.1 - origin.1;
        let threshold_px = CIRCLE_TYPED_RESET_DISTANCE_POINTS * pixels_per_point.max(1.0);
        if dx * dx + dy * dy <= threshold_px * threshold_px {
            return false;
        }
        self.radius_text.clear();
        self.typing_origin_screen_px = None;
        self.focus_requested = true;
        true
    }
}

/// How a Rotate Collar edit reads in the activity console: the angles it set,
/// or the angles it turned by.
pub(crate) fn describe_collar_rotation(rotation: crate::model::drill_hole::CollarRotation) -> String {
    use crate::model::drill_hole::CollarRotation;
    match rotation {
        CollarRotation::Absolute(orientation) => tr!(
            "state-rotate-to-azimuth-dip",
            azimuth = format!("{:.1}", orientation.azimuth),
            dip = format!("{:.1}", orientation.dip)
        ),
        CollarRotation::Delta { azimuth, dip } => tr!("state-rotate-by-azimuth-dip", azimuth = format!("{azimuth:+.1}"), dip = format!("{dip:+.1}")),
    }
}

/// Horizontal axis of an upright section-grid line: `Easting` lines run at constant E, `Northing` at constant N.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SectionGridAxis {
    Easting,
    Northing,
}

/// Kind of section-grid line: `Level` at constant elevation, `Upright` where the cut crosses a world easting/northing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SectionGridLineKind {
    Level,
    Upright(SectionGridAxis),
}

/// The section grid's look; not persisted with the project.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SectionGridStyle {
    /// `None` picks a colour that contrasts the background.
    pub(crate) color: Option<egui::Color32>,
    /// Line width in pixels.
    pub(crate) thickness: f64,
    /// Metres between RL levels; `None` sizes them from the zoom, as the
    /// easting/northing lines always are.
    pub(crate) level_spacing: Option<f64>,
}

impl Default for SectionGridStyle {
    fn default() -> Self {
        Self {
            color: None,
            thickness: 1.0,
            level_spacing: None,
        }
    }
}

impl std::hash::Hash for SectionGridStyle {
    /// Every field: a change must re-render the cached scene the grid is in.
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.color.hash(state);
        self.thickness.to_bits().hash(state);
        self.level_spacing.map(f64::to_bits).hash(state);
    }
}

/// The plan view's XY grid look. Spacing isn't overridden; it stays the
/// automatic level rule. Not persisted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlanGridStyle {
    /// `None` keeps the colours picked against the background.
    pub(crate) color: Option<egui::Color32>,
    /// Line width in pixels; 1 is the width the grid has always had.
    pub(crate) thickness: f64,
}

impl Default for PlanGridStyle {
    fn default() -> Self {
        Self { color: None, thickness: 1.0 }
    }
}

impl std::hash::Hash for PlanGridStyle {
    /// Every field: a change must re-render the cached scene the grid is in.
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.color.hash(state);
        self.thickness.to_bits().hash(state);
    }
}

/// The grid options dialog's fields, for the RL grid in a section or the XY
/// grid in plan; Cancel drops them, an earlier Apply stays.
#[derive(Clone, Debug)]
pub(crate) struct GridOptionsDialog {
    /// The plan grid: no spacing fields, its level rule is not overridden.
    pub(crate) plan: bool,
    pub(crate) auto_color: bool,
    pub(crate) color: egui::Color32,
    pub(crate) thickness: f64,
    pub(crate) auto_spacing: bool,
    pub(crate) spacing: f64,
}

impl GridOptionsDialog {
    const COLOR_SEED: egui::Color32 = egui::Color32::from_rgba_unmultiplied_const(140, 146, 152, 115);

    /// Open on the section grid's style; `spacing_now` seeds the manual
    /// spacing with what the zoom chose.
    pub(crate) fn open_section(style: SectionGridStyle, spacing_now: f64) -> Self {
        Self {
            plan: false,
            auto_color: style.color.is_none(),
            color: style.color.unwrap_or(Self::COLOR_SEED),
            thickness: style.thickness,
            auto_spacing: style.level_spacing.is_none(),
            spacing: style.level_spacing.unwrap_or(spacing_now),
        }
    }

    pub(crate) fn open_plan(style: PlanGridStyle) -> Self {
        Self {
            plan: true,
            auto_color: style.color.is_none(),
            color: style.color.unwrap_or(Self::COLOR_SEED),
            thickness: style.thickness,
            auto_spacing: true,
            spacing: 0.0,
        }
    }

    pub(crate) fn section_style(&self) -> SectionGridStyle {
        SectionGridStyle {
            color: (!self.auto_color).then_some(self.color),
            thickness: self.thickness,
            level_spacing: (!self.auto_spacing).then_some(self.spacing),
        }
    }

    pub(crate) fn plan_style(&self) -> PlanGridStyle {
        PlanGridStyle {
            color: (!self.auto_color).then_some(self.color),
            thickness: self.thickness,
        }
    }
}

/// One frame's screen-space projection of a section-grid line, in physical pixels matching `cursor_screen_px`.
#[derive(Clone, Copy)]
pub(crate) struct SectionGridLine {
    pub(crate) from_px: (f32, f32),
    pub(crate) to_px: (f32, f32),
    /// World coordinate in metres: elevation for a level line, easting or northing for an upright one.
    pub(crate) value: f64,
    pub(crate) kind: SectionGridLineKind,
}

/// Plane-handle index used for the Move gizmo's view-aligned ring, which
/// translates in the camera plane instead of a world-axis plane.
pub(crate) const MOVE_GIZMO_VIEW_PLANE: u8 = 3;

/// One frame's screen-space projection of the Move gizmo. Pixel values are
/// physical pixels, matching `cursor_screen_px`, so hit tests and drawing share
/// one source of truth.
#[derive(Clone, Copy)]
pub(crate) struct MoveGizmoScreen {
    pub(crate) center_px: Option<(f32, f32)>,
    /// Arrow tips for X, Y and Z. Foreshortened with the axis, so an axis
    /// tilting away from the camera visibly shortens instead of being forced
    /// out to a fixed length in an unstable direction.
    pub(crate) axis_tip_px: [Option<(f32, f32)>; 3],
    /// Screen pixels spanned by one world unit along each axis.
    pub(crate) axis_px_per_world: [f64; 3],
    /// Per-axis opacity. An axis pointing at the camera fades out and stops
    /// being clickable rather than collapsing to a degenerate stub.
    pub(crate) axis_fade: [f32; 3],
    /// XY, XZ and YZ plane handles, projected from world-space corners.
    pub(crate) plane_quad_px: [Option<[(f32, f32); 4]>; 3],
    /// Per-plane opacity, fading out as the plane turns edge-on.
    pub(crate) plane_fade: [f32; 3],
    /// Radius of the view-plane ring drawn around the centre.
    pub(crate) ring_radius_px: f32,
    /// Camera-plane world axes for a ring drag, with the screen vector one
    /// world unit along each produces.
    pub(crate) view_axes: Option<[DVec3; 2]>,
    pub(crate) view_basis_px: [(f64, f64); 2],
    /// Physical pixels per logical point at the time of projection, so hit
    /// tests can size their slack the same way the gizmo is sized.
    pub(crate) scale_factor: f32,
}

impl Default for MoveGizmoScreen {
    fn default() -> Self {
        Self {
            center_px: None,
            axis_tip_px: [None; 3],
            axis_px_per_world: [1.0; 3],
            axis_fade: [0.0; 3],
            plane_quad_px: [None; 3],
            plane_fade: [0.0; 3],
            ring_radius_px: 0.0,
            view_axes: None,
            view_basis_px: [(1.0, 0.0), (0.0, 1.0)],
            scale_factor: 1.0,
        }
    }
}

/// The Rotate Collar gizmo's two rings, in the order they are indexed.
pub(crate) const ROTATE_GIZMO_AZIMUTH_RING: u8 = 0;
pub(crate) const ROTATE_GIZMO_DIP_RING: u8 = 1;

/// One frame's screen-space projection of the Rotate Collar gizmo: an azimuth
/// ring lying flat and a dip ring standing in the plane the holes currently
/// point along. Pixel values are physical pixels, matching `cursor_screen_px`,
/// so hit tests and drawing share one source of truth - the same contract
/// [`MoveGizmoScreen`] keeps.
///
/// There is deliberately no third ring. A hole is a cylinder, so spinning one
/// about its own axis changes nothing that can be drilled, and a ring offering
/// it would only produce orientations no rig can be set to.
#[derive(Clone)]
pub(crate) struct RotateGizmoScreen {
    pub(crate) center_px: Option<(f32, f32)>,
    /// Each ring as a closed screen polyline, azimuth first. Built in world
    /// space and projected point by point, so perspective shapes them.
    pub(crate) ring_px: [Vec<(f32, f32)>; 2],
    /// Per-ring opacity. A ring turning edge-on fades out and stops being
    /// clickable rather than collapsing to a line the cursor cannot follow.
    pub(crate) ring_fade: [f32; 2],
    /// Physical pixels per logical point at the time of projection, so hit
    /// tests can size their slack the same way the gizmo is sized.
    pub(crate) scale_factor: f32,
}

impl Default for RotateGizmoScreen {
    fn default() -> Self {
        Self {
            center_px: None,
            ring_px: [Vec::new(), Vec::new()],
            ring_fade: [0.0; 2],
            scale_factor: 1.0,
        }
    }
}

/// Explorer item whose name is being edited.
///
/// Design layers live in the `Document` and rename through the undo history;
/// every other kind is an App-owned project item renamed in place, so the one
/// dialog has to carry which of the two it is addressing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenameTarget {
    Layer(LayerId),
    Triangulation(TriangulationId),
    Raster(RasterTextureId),
    PointCloud(PointCloudId),
    BlockModel(BlockModelId),
    PrismoidGrid(PrismoidGridId),
    DrillHole(DrillHoleId),
    /// A Solids Reserves setup Field List entry. Not undoable, like the rest
    /// of that config - see `App::rename_reserve_field`.
    ReserveField(crate::model::ReserveFieldId),
    /// A Solids setup solid, renamed in place like the Field List beside it.
    Solid(crate::model::SolidId),
    /// One blast shape of one bench. Blasts are derived from geometry, so
    /// what is renamed is the stored name held against the face's anchor.
    BlastShape(BlastShapeRef),
    Folder(SectionKind, FolderId),
}

/// A stable, copyable reference to one stored blast name.
///
/// Keyed by the anchor rather than a list index: the list is rewritten
/// whenever a face gains or loses a name, and an index would then point at a
/// different blast than the one the dialog was opened on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BlastShapeRef {
    pub(crate) solid: crate::model::SolidId,
    /// Bit pattern of the bench's base RL, so the reference stays `Copy` and
    /// compares exactly against the value it was taken from.
    pub(crate) bench: u64,
    pub(crate) anchor: [u64; 2],
}

impl BlastShapeRef {
    pub(crate) fn new(solid: crate::model::SolidId, bench_base: f64, anchor: [f64; 2]) -> Self {
        Self {
            solid,
            bench: bench_base.to_bits(),
            anchor: [anchor[0].to_bits(), anchor[1].to_bits()],
        }
    }

    pub(crate) fn bench_base(self) -> f64 {
        f64::from_bits(self.bench)
    }

    pub(crate) fn anchor(self) -> [f64; 2] {
        [f64::from_bits(self.anchor[0]), f64::from_bits(self.anchor[1])]
    }
}

/// The ground the current Solids run still mines: every bench, blast and
/// blast's flitch holding at least one dig block not excluded from mining.
/// Navigation trees that pick ground to dig leave out the rest.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MinedGround {
    benches: HashSet<(crate::model::SolidId, u64)>,
    blasts: HashSet<BlastShapeRef>,
    flitches: HashSet<(BlastShapeRef, u64)>,
}

impl MinedGround {
    pub(crate) fn insert(&mut self, solid: crate::model::SolidId, bench: f64, blast: Option<BlastShapeRef>, flitch: f64) {
        self.benches.insert((solid, bench.to_bits()));
        if let Some(blast) = blast {
            self.blasts.insert(blast);
            self.flitches.insert((blast, flitch.to_bits()));
        }
    }

    pub(crate) fn bench(&self, solid: crate::model::SolidId, base: f64) -> bool {
        self.benches.contains(&(solid, base.to_bits()))
    }

    pub(crate) fn blast(&self, blast: BlastShapeRef) -> bool {
        self.blasts.contains(&blast)
    }

    pub(crate) fn flitch(&self, blast: BlastShapeRef, base: f64) -> bool {
        self.flitches.contains(&(blast, base.to_bits()))
    }
}

impl RenameTarget {
    pub(crate) fn kind_label(self) -> String {
        match self {
            Self::Layer(_) => tr!("common-layer"),
            Self::Triangulation(_) => tr!("ws-menubar-triangulation"),
            Self::Raster(_) => tr!("ws-menubar-raster"),
            Self::PointCloud(_) => tr!("ws-menubar-point-cloud"),
            Self::BlockModel(_) => tr!("ws-menubar-block-model"),
            Self::PrismoidGrid(_) => tr!("common-prismoid-grid"),
            Self::DrillHole(_) => tr!("ws-menubar-drillholes"),
            Self::ReserveField(_) => tr!("destination-condition-field"),
            Self::Solid(_) => tr!("tri-type-solid-closed"),
            Self::BlastShape(_) => tr!("solids-blast"),
            Self::Folder(..) => tr!("common-collection"),
        }
    }

    /// The command that actually performs deletion of this item, issued once
    /// the delete-confirmation dialog is accepted.
    pub(crate) fn remove_command(self) -> UiCommand {
        match self {
            Self::Layer(id) => UiCommand::DeleteLayer(id),
            Self::Triangulation(id) => UiCommand::RemoveTriangulation(id),
            Self::Raster(id) => UiCommand::RemoveRaster(id),
            Self::PointCloud(id) => UiCommand::RemovePointCloud(id),
            Self::BlockModel(id) => UiCommand::RemoveBlockModel(id),
            Self::PrismoidGrid(id) => UiCommand::RemovePrismoidGrid(id),
            Self::DrillHole(id) => UiCommand::RemoveDrillHole(id),
            Self::ReserveField(id) => UiCommand::DeleteReserveField(id),
            Self::Solid(id) => UiCommand::DeleteSolid(id),
            // A blast cannot be deleted - it is ground, and it exists as long
            // as the lines around it do. Clearing its name is the nearest
            // thing: it goes back to being numbered automatically.
            Self::BlastShape(blast) => UiCommand::ResetBlastName(blast),
            Self::Folder(section, id) => UiCommand::DeleteFolderAndContents { section, folder: id },
        }
    }
}

/// Draft "type" choice in the Solids Setup's New Field dialog - the UI-only
/// counterpart of [`crate::model::ReserveAggregation`]. An average is weighted
/// by block volume, or by the `Sum` field picked beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReserveFieldKind {
    Sum,
    Average,
    /// A grouping label, e.g. "Rock Type" - see [`crate::model::ReserveAggregation::Category`].
    Category,
}

/// One selectable row in the explorer tree.
///
/// A design layer is not a scene entity - it is a container - but it selects
/// like one: clicking it takes everything standing on it. Carrying both
/// shapes in the row list lets a Shift-click run across the two without the
/// tree having to know what each row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ExplorerRow {
    Entity(SceneEntityId),
    /// A design layer, which stands for every object on it.
    Layer(LayerId),
}

/// Central mutable editor state.
///
/// Shared between the render pipeline and every UI draw call. Fields are grouped
/// into logical sections below for navigability.
pub(crate) struct EditorState {
    // Selection & visibility
    pub(crate) selected_handles: HashSet<SceneEntityId>,
    /// Every selectable row the explorer tree drew this frame, in the order it
    /// drew them, with collapsed sections left out.
    ///
    /// A Shift-click selects the run of rows between the last click and this
    /// one, which is a question only the tree can answer: it alone knows which
    /// sections are open and how the rows read down the panel. It is rebuilt
    /// each time the tree is drawn, so the click that reads it is always
    /// resolved against the rows the user was looking at.
    pub(crate) explorer_rows: Vec<ExplorerRow>,
    /// The row a Shift-click measures its run from: the last row clicked
    /// without Shift.
    pub(crate) explorer_anchor: Option<ExplorerRow>,
    /// Layer rows taken into the selection from the explorer. A layer is a
    /// container rather than a scene entity, so its row's membership is held
    /// here; an unloaded or hidden layer has nothing in the scene to stand
    /// for it. A visible layer drops out once none of its objects are
    /// selected - see `App::refresh_selection_counts`.
    pub(crate) selected_layers: HashSet<LayerId>,
    /// Individually selected drill holes - see [`DrillHoleRef`]. A canvas
    /// click lands here in every workspace; the explorer selects a dataset
    /// whole into [`Self::selected_handles`] instead, which draws every hole
    /// in it as selected whatever this holds.
    pub(crate) selected_drill_holes: HashSet<DrillHoleRef>,
    /// Surface connectors selected directly in Drill & Blast. They are not
    /// scene entities in their own right, so their stable dataset/hole pair
    /// lives beside the individual-hole selection.
    pub(crate) selected_tie_ins: HashSet<TieInRef>,
    /// The hole the inspector reads, held while the panel is locked and kept
    /// out of the selection so inspecting never changes what is selected.
    pub(crate) inspected_hole: Option<DrillHoleRef>,
    /// Holds the inspector on the hole it has, so the holes around it can be
    /// picked and worked on without the panel following the cursor away.
    pub(crate) borehole_inspector_locked: bool,
    /// Entities removed from view (skipped by the renderer).
    pub(crate) hidden_handles: HashSet<SceneEntityId>,
    /// While set, the only entity shown, whatever the explorer's eyes say -
    /// a hidden one too (the optimization's start-point pick). Transient:
    /// applied by `App::sync_hidden_handles`, so a rebuild keeps it, and
    /// clearing it brings the saved visibility back.
    pub(crate) isolated_entity: Option<SceneEntityId>,
    /// The playback deck, when a block model is being played through.
    pub(crate) field_animation: Option<FieldAnimation>,
    /// Short messages fading out above the status bar (`widgets::toast`).
    pub(crate) toasts: crate::ui::widgets::toast::Toasts,
    /// Warnings and errors raised as dialogs (`dialogs::alerts`).
    pub(crate) alerts: crate::ui::dialogs::alerts::Alerts,
    /// Entities frozen: still visible, but excluded from editing and snapping.
    ///
    /// Derived: the union of [`Self::explicitly_frozen`] and every design
    /// object sitting on a layer in [`Self::locked_layers`], recomputed by
    /// `App::invalidate_geometry`. Everything that filters picks, snaps and
    /// marquee hits reads this one set, so layer locks need no separate check.
    pub(crate) frozen_handles: HashSet<SceneEntityId>,
    /// Entities the user froze by name: Display > Freeze Selection, or the
    /// explorer's per-row padlock.
    pub(crate) explicitly_frozen: HashSet<SceneEntityId>,
    /// Entities unlocked on the pages that lock every item by default -
    /// Animate and the Road Network ([`Self::page_locks_items`]). Their
    /// padlocks set this, not [`Self::frozen_handles`], so locking or
    /// unlocking there leaves the production views as they were.
    pub(crate) page_unlocked: HashSet<SceneEntityId>,
    /// Derived each frame: what a click or a marquee may not select and the
    /// cursor may not snap to. Off the locking pages, [`Self::frozen_handles`]; on them, every item but those
    /// unlocked there.
    pub(crate) pick_frozen: HashSet<SceneEntityId>,
    /// Derived with [`Self::pick_frozen`]: what the cursor may not snap to.
    /// The same, less what is shown from a data reference, which is read-only
    /// but as good a place to snap to as anything the project holds.
    pub(crate) snap_frozen: HashSet<SceneEntityId>,
    /// Derived each frame: what the camera may not orbit about. A page's own
    /// lock leaves that alone, so the view still turns about the ground on
    /// the locking pages; an item locked by name stays out unless it is
    /// unlocked there.
    pub(crate) orbit_frozen: HashSet<SceneEntityId>,
    /// Design layers locked against selection and editing.
    pub(crate) locked_layers: HashSet<LayerId>,
    /// Rasters locked against draping and deletion. Rasters are not scene
    /// entities, so their lock is enforced in the explorer's menus rather than
    /// through [`Self::frozen_handles`].
    pub(crate) locked_rasters: HashSet<RasterTextureId>,
    /// Entities dimmed toward the background colour.
    pub(crate) translucent_handles: HashSet<SceneEntityId>,
    /// Show wireframes on all topology meshes, in the selection colour on
    /// selected ones; selection itself is shown by hatching either way.
    pub(crate) topology_wireframes_enabled: bool,
    /// Draw contour bands on all topology meshes, at an interval that
    /// follows zoom, in the wireframe's colour.
    pub(crate) topology_contours_enabled: bool,
    /// Show a dot at every vertex of polylines and pit designs, in their own
    /// colours, drawn with the lines.
    pub(crate) show_points: bool,
    /// The UI language in force, which the status bar's picker changes live.
    /// Read only to tick the running language in that picker - what the strings
    /// themselves come from is the loader in [`crate::i18n`].
    pub(crate) language: crate::i18n::LanguageChoice,
    /// Use dark UI visuals and icons (the default) instead of the light theme.
    pub(crate) dark_mode: bool,
    /// Show the console underneath the bottom toolbar.
    pub(crate) show_console: bool,
    /// Show the Borehole Inspector panel. Only the Geology workspace draws it.
    /// A per-session view switch like the others on the viewport bar: not
    /// saved, and off at every launch.
    pub(crate) show_borehole_inspector: bool,
    /// Show the Inspector down the right of the Gantt and Charts pages, rather
    /// than the strip it collapses to. Per-session: open at every launch.
    pub(crate) show_schedule_inspector: bool,
    /// Which tab of the Borehole Inspector panel is showing. Transient: not
    /// persisted, always starts back on [`BoreholeInspectorTab::Data`].
    pub(crate) borehole_inspector_tab: BoreholeInspectorTab,
    /// The field the Log tab's strat column reads, for each dataset it was
    /// chosen on: a choice about one set's columns says nothing about
    /// another's. A set with none reads its default. Transient, like the tab.
    pub(crate) borehole_log_strat_field: HashMap<DrillHoleId, String>,
    /// What the Log tab's left, then right, trace column shows, for each
    /// dataset it was chosen on; a set with none shows the defaults.
    /// Transient, like the strat field.
    pub(crate) borehole_log_curves: HashMap<DrillHoleId, [crate::ui::widgets::log_traces::ColumnCurve<String>; 2]>,
    /// The last strat column check of each set and field, for the Column
    /// tab. Transient: an import or Check makes one; a project opened
    /// starts with none.
    pub(crate) strat_checks: Vec<StratCheckReport>,
    /// Colours and scales for the borehole log's trace columns. App-wide,
    /// saved with the preferences - see [`crate::ui::widgets::log_traces`].
    pub(crate) well_log_style: crate::ui::widgets::log_traces::WellLogStyle,
    pub(crate) ui_size_percent: f64,
    /// Show the construction grid on the world XY plane at Z=0. Never written
    /// to the config, and on at launch.
    pub(crate) show_xy_grid: bool,
    /// Linear RGBA clear colour used behind the rendered scene: the panel
    /// surface of the current theme, so the viewport reads as one more region.
    /// Follows `dark_mode` - see [`crate::ui::scene_background_color`].
    pub(crate) renderer_background_color: [f32; 4],
    /// Whether the Preferences window is open.
    pub(crate) show_preferences: bool,
    /// Values the Preferences window is editing.
    ///
    /// Settings apply as each edit lands, so this only differs from the live
    /// preferences while a `DragValue` is mid-drag - which is exactly why it
    /// has to survive between frames. `None` means "no edit in flight": the
    /// panel seeds it from the live values.
    pub(crate) preferences_draft: Option<PreferencesDraft>,
    pub(crate) snap_poll_rate: u32,
    /// Present in step with the display. With this on the display paces the
    /// frame rate and `frame_rate_cap` is not applied.
    pub(crate) vsync_enabled: bool,
    /// Whether this adapter's surface offers a present mode to turn vsync off
    /// at all. Set from the renderer once it exists; the preference is hidden
    /// where it cannot be honoured (a browser surface always presents in step).
    pub(crate) vsync_switchable: bool,
    pub(crate) frame_rate_cap: u32,
    pub(crate) resize_frame_rate_cap: u32,
    pub(crate) block_model_interaction_resolution_divisor: u32,
    /// Show the Fresnel rim highlight at block-model material boundaries.
    pub(crate) show_block_model_boundary_highlights: bool,
    /// Downscale large GeoTIFFs before retaining and uploading their pixel data.
    pub(crate) downscale_raster_previews: bool,
    pub(crate) measured_fps: Option<f32>,
    /// What the app holds against the machine's memory, refreshed by
    /// `App` every `memory_usage::SAMPLE_PERIOD`. `None` until the first
    /// reading, or where the platform cannot say.
    pub(crate) memory_usage: Option<crate::app::memory_usage::MemoryUsage>,
    /// The window the UI is drawn in. See [`WindowFrame`].
    pub(crate) window_frame: WindowFrame,
    /// Which panels are popped out into windows of their own. A preference.
    pub(crate) popped_out: PoppedOutPanels,
    /// The MCP server. See [`McpState`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) mcp: McpState,
    /// The popped-out panels' windows, as their title bars need them.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) panel_frames: PanelWindowFrames,
    /// Each processor core's load, `0.0..=1.0`, refreshed by `App` every
    /// `memory_usage::CPU_SAMPLE_PERIOD`. Empty until the first reading, and
    /// always on the web, where a browser does not say.
    pub(crate) cpu_usage: Vec<f32>,
    /// Frames and busy seconds counted towards the next `measured_fps`, which
    /// is published once per window rather than every frame. See
    /// `App::record_frame_time`.
    pub(crate) frame_rate_window: (u32, f32),
    /// Developer view of surface chunking: colour each chunk distinctly,
    /// outline its culling AABB, and show the chunk-cull readout.
    pub(crate) debug_surface_chunks: bool,
    /// Last frame's surface faces and chunks after culling; shown in the
    /// status bar while `debug_surface_chunks` is on.
    pub(crate) debug_surface_stats: Option<crate::rendering::scene::gpu_cache::SurfaceRenderStats>,
    /// Current projection near/far values, shown in the status bar when the
    /// developer clip-plane readout is enabled.
    pub(crate) debug_clip_plane_distances: Option<(f64, f64)>,
    pub(crate) debug_clip_planes: bool,
    /// Last frame's point-cloud draw against the LOD target, shown in the
    /// status bar when the developer point readout is enabled.
    pub(crate) debug_point_stats: Option<crate::rendering::scene::point_cloud_cache::PointRenderStats>,
    /// Developer view of point-cloud chunking: colour each chunk distinctly,
    /// outline its culling AABB, and show the point readout.
    pub(crate) debug_point_cloud_chunks: bool,
    pub(crate) plan_orbit_sensitivity: f64,
    pub(crate) plan_zoom_sensitivity: f64,
    pub(crate) plan_invert_vertical_look: bool,
    pub(crate) plan_invert_horizontal_look: bool,
    pub(crate) fly_field_of_view_degrees: f64,
    pub(crate) fly_mouse_look_sensitivity: f64,
    pub(crate) fly_invert_vertical_look: bool,
    pub(crate) fly_invert_horizontal_look: bool,
    pub(crate) fly_near_clip_limit: f64,
    pub(crate) fly_max_clip_span: f64,
    /// Whether a background task is running, mirrored from `App` so the UI can
    /// ask egui for the busy cursor. The window's cursor is egui's to set: a
    /// `winit::Window::set_cursor` call from App-side would desync
    /// egui-winit's icon cache and strand whatever the pointer is showing -
    /// including the hidden cursor the viewport draws its own crosshair over.
    pub(crate) background_busy: bool,
    /// Reported background tasks still running (e.g. "Saving to …"), oldest
    /// first, refreshed each frame by `App::refresh_status_message`. Empty
    /// means idle.
    pub(crate) status_tasks: Vec<StatusBarMessage>,
    /// The last few reported tasks to finish, newest first (see
    /// [`EditorState::record_finished_task`]). The newest is shown as
    /// "…: Finished" at 100% while idle; until one finishes, and with nothing
    /// running, the readout is not drawn at all.
    pub(crate) task_history: std::collections::VecDeque<FinishedTask>,
    pub(crate) active_tool: ActiveTool,
    /// Shared cursor mode, selected from the Production workspace's toolbar
    /// and used in every workspace.
    pub(crate) cursor_mode: CursorMode,
    pub(crate) tool_line_color: [f32; 4],
    pub(crate) tool_line_weight: f32,
    pub(crate) tool_hatch: ToolHatch,
    /// Active drawing layer, if any.
    pub(crate) active_layer: Option<LayerId>,
    /// The destination for new tie-ins and initiation points, and the dataset
    /// used for blast simulation. Independent of selected holes. `None` until one is
    /// picked, and dropped again when that dataset is closed or removed.
    pub(crate) active_drill_hole: Option<DrillHoleId>,
    /// Draggable blast-pattern builder and its document-backed boundary.
    pub(crate) drill_pattern_open: bool,
    pub(crate) drill_pattern_awaiting_shape_pick: bool,
    pub(crate) drill_pattern_boundary_id: Option<ObjectId>,
    pub(crate) drill_pattern_boundary_name: String,
    pub(crate) drill_pattern_burden: f64,
    pub(crate) drill_pattern_spacing: f64,
    pub(crate) drill_pattern_rotation_deg: f64,
    pub(crate) drill_pattern_offset_x: f64,
    pub(crate) drill_pattern_offset_y: f64,
    /// User-facing hole diameter in millimetres. Drillhole model geometry is
    /// stored in metres, so this is converted when previewing and creating.
    pub(crate) drill_pattern_diameter_mm: f64,
    pub(crate) drill_pattern_depth: f64,
    pub(crate) drill_pattern_layout: DrillPatternLayout,
    pub(crate) drill_pattern_name: String,
    /// Exact collar positions used both by the world-space preview and by the
    /// eventual create command, so committing cannot differ from the preview.
    pub(crate) drill_pattern_preview_collars: Vec<DVec3>,
    pub(crate) drill_pattern_preview_depth: f64,
    pub(crate) drill_pattern_preview_diameter: f64,
    pub(crate) drill_pattern_preview_error: Option<String>,
    /// Inputs the cached preview collars were generated from. The dialog is
    /// redrawn every frame but the pattern only changes when one of these
    /// does, and filling a dense boundary is far too costly to redo blind.
    pub(crate) drill_pattern_preview_key: Option<crate::ui::dialogs::drill_pattern::PatternPreviewKey>,
    /// Live world coordinate under the cursor (z on the active pick plane).
    pub(crate) cursor_world: Option<DVec3>,
    pub(crate) haul_draw: bool,
    pub(crate) haul_delete_node: Option<crate::model::haulage::NodeId>,
    /// The Promote to Destination dialog, while it is open.
    pub(crate) haul_promote: Option<HaulPromote>,
    pub(crate) import_as_haul_roads: bool,
    pub(crate) haul_points: Vec<DVec3>,
    pub(crate) haul_block_cache_key: Option<(u32, u64, Option<u64>, u64)>,
    pub(crate) haul_view_revision: u64,
    pub(crate) haul_issues: Vec<crate::model::haulage::network::NetworkIssue>,
    pub(crate) haul_blocks: Vec<HaulBlock>,
    /// The dig blocks selected on the Layout, in the order they were picked.
    pub(crate) haul_selected_blocks: Vec<crate::model::DigBlockId>,
    /// While set, clicks on the roads pick the nodes the selected blocks are
    /// held to, gathered in `haul_link_points` until they are joined.
    pub(crate) haul_link_pick: bool,
    pub(crate) haul_link_points: Vec<DVec3>,
    /// What the block tint was last drawn for: the hidden ground and the
    /// selected blocks. Compared each frame so a change redraws it.
    pub(crate) haul_display_drawn: (SolidsVisibility, Vec<crate::model::DigBlockId>),
    /// Whether the scene was last built showing the Layout's block tint, so
    /// leaving the page by any route clears it.
    pub(crate) haul_page_drawn: bool,
    /// The Layout's own Solids Navigation.
    pub(crate) haul_hidden: SolidsVisibility,
    pub(crate) haul_navigation_selection: Vec<SolidsViewRow>,
    /// What the sequence editors' Solids Navigation has hidden from their
    /// preview. Shared by the dig and blast sequence editors, and kept
    /// between editing sessions so reopening one finds the ground as it was.
    pub(crate) sequence_hidden: SolidsVisibility,
    /// Where the next road point would land: on a road or node to join it,
    /// on the surface under the cursor, or level with the previous point.
    pub(crate) haul_cursor: Option<DVec3>,
    pub(crate) haul_drag: Option<HaulDrag>,
    /// The road point right-clicked to open the canvas menu, where Split
    /// cuts. The live cursor has moved onto the menu by then.
    pub(crate) haul_menu_point: Option<DVec3>,
    /// The bend point of a road right-clicked near, which the menu offers
    /// to promote to a node.
    pub(crate) haul_menu_bend: Option<(crate::model::haulage::RoadId, DVec3)>,
    pub(crate) haul_pins: Vec<((f32, f32), crate::model::haulage::NodeRole)>,
    /// Animate's haul routes: the loaded path of each source, destination
    /// and truck class the schedule moves material by, worked out once per
    /// schedule and network rather than per frame.
    pub(crate) animation_routes: HashMap<HaulFlowKey, Vec<DVec3>>,
    pub(crate) animation_routes_key: Option<(usize, u64)>,
    /// The road segments trucks are loaded on at the shown instant, projected
    /// to the window each frame like the other tool overlays.
    pub(crate) animation_flows: Vec<HaulFlowSegment>,
    /// Animate's machines where they work at the instant shown.
    pub(crate) animation_machines: Vec<crate::rendering::machines::MachinePlacement>,
    /// Those too small on screen to draw as models, as icons; set by the
    /// renderer each frame.
    pub(crate) animation_machine_icons: Vec<crate::rendering::machines::MachineIcon>,
    /// Where the machines drawn as models are labelled; set with the icons.
    pub(crate) animation_machine_labels: Vec<crate::rendering::machines::MachineLabel>,
    pub(crate) haul_route: Option<crate::model::haulage::routing::RouteCheck>,
    /// The never-saved browser project whose first Save is asking for its
    /// name: a browser has no file dialog to name it in. See
    /// `dialogs::editing::draw_name_browser_project_dialog`.
    #[cfg(target_arch = "wasm32")]
    pub(crate) naming_browser_project: Option<u32>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) browser_project_name: String,
    pub(crate) new_layer_dialog_open: bool,
    pub(crate) new_layer_name: String,
    /// Active explorer rename: (target, name_buffer).
    pub(crate) renaming_item: Option<(RenameTarget, String)>,
    /// Layer awaiting destructive deletion confirmation: (layer_id, display_name).
    pub(crate) pending_delete_layer: Option<(LayerId, String)>,
    /// Non-layer explorer item (triangulation, raster, point cloud, block
    /// model, drill hole dataset) awaiting destructive deletion confirmation.
    pub(crate) pending_delete_item: Option<(RenameTarget, String)>,
    /// Several explorer rows awaiting deletion together: the commands that
    /// delete each, issued once confirmed.
    pub(crate) pending_delete_rows: Option<Vec<UiCommand>>,
    /// Vertices accumulated for an in-progress MakeLine / MakePoly stroke.
    pub(crate) pending_stroke: Vec<DVec3>,
    pub(crate) circle_draft: Option<CircleDraft>,
    /// The Next Vertex panel beside a string being drawn, while it is open.
    pub(crate) next_vertex_panel: Option<NextVertexPanel>,
    /// Copy Along a String, while its picks are being made.
    pub(crate) copy_along: Option<CopyAlong>,
    /// Carry On a String, from its arming until the string is written.
    pub(crate) string_rework: Option<StringRework>,
    /// Where each segment the Line tool saved in the run being drawn starts,
    /// newest last, so Backspace can take one back.
    pub(crate) line_chain: Vec<DVec3>,
    /// Set when Backspace gives back a vertex: until the mouse moves, the
    /// leg to the cursor would retrace the segment just removed, so it is
    /// drawn broken.
    pub(crate) stroke_leg_broken: bool,
    pub(crate) measurement_start: Option<DVec3>,
    pub(crate) measurement_end: Option<DVec3>,
    /// Geology's readout of the string segment under the cursor while
    /// Measure Distance waits for its first point, and that segment's two
    /// vertices for the overlay to light.
    pub(crate) measure_segment_hover: Option<(SegmentReadout, [crate::model::PolyVertex; 2])>,
    pub(crate) batter_angle_points: Vec<DVec3>,

    // Text editing
    /// Chars accumulated for an in-progress MakeText.
    pub(crate) pending_text: String,
    pub(crate) pending_text_height: f64,
    pub(crate) pending_text_rotation_degrees: f64,
    pub(crate) text_edit_dialog_px: Option<(f32, f32)>,
    /// Keep the text menu anchored while egui initializes its window state.
    pub(crate) text_edit_position_frames: u8,
    pub(crate) text_edit_focus_requested: bool,
    pub(crate) text_edit_created: bool,
    /// Dirty state of the active project before the new-text AddObject was committed.
    /// Whether the text properties popup is open.
    pub(crate) text_editing_enabled: bool,
    /// The ObjectId of the actively edited text label.
    pub(crate) editing_labels_id: Option<ObjectId>,

    // Cursor & snapping
    /// Z plane used for placement (point, line, poly vertices) outside the slice view.
    pub(crate) z_level: f64,
    /// Editable Z level value used by the toolbar and Design > Move to > Set Z.
    pub(crate) z_input: f64,
    /// True when the current `cursor_world` is a snapped position (not raw ray).
    pub(crate) cursor_snapped: bool,
    /// Where the snapped point lands on the window, in physical pixels, while
    /// [`EditorState::cursor_snapped`] is set. Projected in
    /// `update_tool_projections` like every other tool overlay, and read by
    /// the drawn cursor so it can mark the target it caught rather than only
    /// reporting that it caught one.
    pub(crate) snap_marker_px: Option<(f32, f32)>,
    /// Physical-pixel cursor position, updated on every CursorMoved event.
    pub(crate) cursor_screen_px: Option<(f32, f32)>,

    // Dialog state (position snapshots)
    /// When true, show the polyline finish (Open / Closed) menu near the cursor.
    pub(crate) poly_finish_dialog: bool,
    /// Screen position (physical px) where the polyline finish dialog was opened.
    /// Snapshotted once so the dialog doesn't follow the cursor.
    pub(crate) poly_finish_dialog_px: Option<(f32, f32)>,
    /// When true, show the canvas right-click context menu.
    pub(crate) canvas_context_menu_open: bool,
    /// Physical-pixel position where the canvas context menu was opened.
    pub(crate) canvas_context_menu_px: Option<(f32, f32)>,
    /// The drill hole under the cursor when the canvas context menu was
    /// opened; its hole-specific rows act on this hole, not the selection.
    pub(crate) canvas_context_menu_hole: Option<DrillHoleRef>,
    /// The blast or dig block under the cursor when the canvas context menu
    /// was opened on Blasting or Dig Strips; the menu is then that ground's.
    pub(crate) canvas_context_menu_ground: Option<BlastShapeRef>,
    /// The canvas menu was opened on empty space, so it is the recent
    /// functions list rather than the menu for what was picked.
    pub(crate) canvas_context_menu_recent: bool,
    /// Selected polylines and the in-progress line-weight value for the
    /// selection appearance menu. The value must survive across frames while its
    /// `DragValue` is being dragged.
    pub(crate) design_line_weight_input: Option<(Vec<ObjectId>, f32)>,
    pub(crate) move_to_layer_dialog: Option<MoveToLayerDialog>,
    pub(crate) move_to_axis_dialog: Option<crate::ui::dialogs::MoveToAxisDialog>,
    /// How much of the scene selection each selection-driven tool can act on,
    /// refreshed by `App::refresh_selection_counts` before each frame's UI.
    /// The pick prompt reports from this, and never sees the document the
    /// counts are derived from.
    pub(crate) selection_counts: SelectionCounts,
    /// A tool's Pick is up: the viewport selects for that tool until Done.
    pub(crate) selection_pick: Option<SelectionPick>,
    pub(crate) insert_point_at_elevation_dialog: Option<crate::ui::dialogs::InsertPointAtElevationDialog>,
    pub(crate) thin_strings_dialog: Option<crate::ui::dialogs::ThinStringsDialog>,
    /// The tolerance Thin Strings opens with: the last one applied.
    pub(crate) thin_tolerance: f64,
    pub(crate) insert_point_at_spacing_dialog: Option<crate::ui::dialogs::InsertPointAtSpacingDialog>,
    /// Last spacing applied by Insert Points at Spacing, offered on reopening.
    pub(crate) insert_point_spacing: f64,
    /// Smooth Strings, open on the strings it was opened with.
    pub(crate) smooth_strings_dialog: Option<crate::ui::dialogs::SmoothStringsDialog>,
    /// Last tolerance applied by Smooth Strings, offered on reopening.
    pub(crate) smooth_tolerance: f64,
    /// Pit Design, open while it holds its settings and preview.
    pub(crate) pit_design: Option<crate::ui::dialogs::pit_design::PitDesignDraft>,
    /// Pit design objects whose benches are being worked out again in the
    /// background, by what they are worked out from; and what the active
    /// project looked like when last checked for any that need it.
    pub(crate) pit_refreshes: std::collections::HashMap<ObjectId, u64>,
    pub(crate) pit_refresh_checked: Option<u64>,
    /// The cursor mode Pit Design put aside while it is up, to give back
    /// when it is put down: its strings are drawn level, so it snaps to
    /// nothing.
    pub(crate) pit_held_cursor_mode: Option<CursorMode>,
    /// The same for measuring them.
    pub(crate) pit_evaluations: std::collections::HashMap<ObjectId, u64>,
    pub(crate) pit_evaluation_checked: Option<u64>,
    /// Whether the string drawn with Pit Design has its corners rounded to
    /// arcs of `pit_corner_radius` when it closes.
    pub(crate) pit_round_corners: bool,
    pub(crate) pit_corner_radius: f64,
    /// While a pit's string is drawn: the topography's RL under the pointer,
    /// `Some(None)` off it, and `None` with no topography to read.
    pub(crate) pit_ground_under_cursor: Option<Option<f64>>,
    /// The settings of the pit last edited, which the next one drawn starts
    /// with.
    pub(crate) pit_last_settings: Option<crate::model::pit_design::settings::PitDesignSettings>,
    /// The "Edit Object" dialog, holding a working copy of one design object
    /// until Apply or OK hands it back to the document.
    pub(crate) object_edit_dialog: Option<crate::ui::dialogs::object_edit::ObjectEditDialog>,

    // Display overrides
    pub(crate) xray_enabled: bool,
    /// Presentation shading: sky, ambient occlusion, sun shadows and a filmic
    /// grade over the ordinary scene pass. A view mode, not a tool - every
    /// tool keeps working with it on, and nothing about it is saved. On by
    /// default natively; the browser build has no post chain at all.
    pub(crate) cinematic_enabled: bool,
    pub(crate) vertical_exaggeration_dialog_open: bool,
    pub(crate) vertical_exaggeration: f64,
    pub(crate) vertical_exaggeration_input: f64,
    pub(crate) fly_mode_enabled: bool, // Not sure if this belongs here

    // Vertical slice view
    /// First click of the slice-line placement, if any.
    pub(crate) slice_pending_start: Option<DVec3>,
    /// Mirror of the graphics slice mode (like `fly_mode_enabled`).
    pub(crate) slice_mode_enabled: bool,
    /// True while the full-resolution plan preview is in a native window.
    pub(crate) slice_preview_detached: bool,
    /// GPU texture rendered with the normal shaded plan-view scene pass.
    pub(crate) slice_preview_texture: Option<egui::TextureId>,
    /// The same picture, as the section preview's own window knows it while
    /// it is popped out (`app/panel_windows.rs`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) slice_preview_window_texture: Option<egui::TextureId>,
    /// Offscreen image of the solid being inspected on the Solids Setup page,
    /// the frame size it is asked to fill, and how it is being orbited.
    pub(crate) solid_preview_texture: Option<egui::TextureId>,
    /// The explorer's hover card; see [`ExplorerPreview`].
    pub(crate) explorer_preview: ExplorerPreview,
    pub(crate) solid_preview_size_px: [u32; 2],
    pub(crate) solid_preview_view: SolidPreviewView,
    pub(crate) solid_preview_summary: SolidPreviewSummary,
    /// Lowest and highest RL the previewed solid reaches, mirrored out of
    /// `App` so the Benching step can leave out benches the solid never
    /// occupies.
    /// The blast outlines currently derived for the Blasting step, in the
    /// order the panel lists them. Rebuilt only when the geometry, the
    /// selection or the stored names change - never per frame.
    pub(crate) blasting_outlines: Vec<BlastOutline>,
    pub(crate) dig_outlines: Vec<BlastOutline>,
    pub(crate) dig_outlines_key: Option<u64>,
    /// The dig outlines and their key from the last visit to Dig Strips,
    /// put back on the next one if nothing they depend on has changed.
    pub(crate) dig_outlines_parked: Option<(u64, Vec<BlastOutline>)>,
    /// How far apart the cut lines in view on a Blasting or Dig Strips step
    /// typically run, in metres, so they fade together as the camera pulls
    /// back rather than merging into ink. Mirrored out of `App` with the
    /// scene; zero elsewhere.
    pub(crate) planning_cut_spacing_m: f32,
    /// Flitches whose ground Blasting took wholly out of mining, by solid and
    /// base RL bits: Dig Strips leaves them out, as nothing on them is dug.
    pub(crate) dig_excluded_flitches: std::collections::HashSet<(crate::model::SolidId, u64)>,
    /// The dig blocks picked: one at a time on Dig Strips, any number in the
    /// Reserves view, where ctrl adds a block, shift toggles one and a drag
    /// box takes every block it holds.
    pub(crate) selected_dig_blocks: Vec<BlastShapeRef>,
    /// A click on the solid preview, waiting for the renderer to say what it
    /// landed on - addressed, so it can only ever be answered as the click it
    /// was (see [`SolidPreviewPickRequest`]).
    pub(crate) solid_preview_pick: Option<SolidPreviewPickRequest>,
    /// The completed result of that click, echoing its request's provenance.
    /// A miss is a result, not an absence: it clears the selection the way
    /// clicking empty space in the viewport does, which an
    /// `Option<TriangulationId>` could not express.
    pub(crate) solid_preview_pick_result: Option<SolidPreviewPickResult>,
    /// Where a right-drag on the solid preview started, `0..1` across and
    /// down the image, waiting for the renderer to find the ground under it.
    pub(crate) solid_preview_pivot_request: Option<[f32; 2]>,
    /// The point that drag orbits about, in framing radii from the mesh's
    /// centre - see [`SolidPreviewView::orbit_about`].
    pub(crate) solid_preview_pivot: Option<glam::DVec3>,
    /// The content revision of the image currently in the preview texture.
    /// Incremented by the renderer whenever it actually redraws to new content
    /// (geometry, surrounding scene or camera), so a click can name the exact
    /// image it was made on, and a click on a superseded image can be told
    /// apart from one on the image being drawn now.
    pub(crate) solid_preview_image_revision: u64,
    /// The selected dig blocks as the figures panel reports them: identity,
    /// parents and what each is worth. Mirrored out of the committed artifacts.
    pub(crate) selected_dig_block_infos: Vec<DigBlockInfo>,
    /// The prismoids picked on a drawn grid, in Geology.
    pub(crate) cell_selection: Option<CellSelection>,
    /// Roof and floor segments round the drawn grids' prismoids masked by
    /// hand, with the key they were made for; only while Mask Prismoids'
    /// pick is up, in Geology.
    pub(crate) masked_cell_outline: Option<(u64, Vec<[DVec3; 2]>)>,
    /// Lines copied in a planning cut step, and whether they came from Dig
    /// Strips (flitch strips) or Blasting (bench blast lines): each pastes
    /// only into the step it was copied from.
    pub(crate) cut_clipboard: (bool, Vec<crate::model::Object>),
    /// The open Copy To dialog of a cut step.
    pub(crate) copy_cuts_dialog: Option<CopyCutsDialog>,
    pub(crate) selected_blast: Option<BlastShapeRef>,
    pub(crate) scroll_to_blast: bool,
    pub(crate) blast_labels: Vec<(String, (f32, f32), bool)>,
    pub(crate) blasting_outlines_key: Option<u64>,
    /// The bench selection the view was last framed on, so picking a bench
    /// zooms to it once rather than fighting the user's pan every frame.
    pub(crate) blasting_framed_key: Option<u64>,
    /// The project the Road Network was last framed on, so it fits the
    /// network once when opened rather than fighting the user's pan.
    pub(crate) haulage_framed_key: Option<u32>,
    /// The project Animate last framed the whole site for. Cleared when
    /// another page that frames what it draws takes the camera, so Animate
    /// opens on the site again rather than on a bench or a road.
    pub(crate) animation_framed_key: Option<u32>,
    /// What the Blasting step took over on entry and puts back on leaving, so
    /// popping in to check a bench costs the user neither the view nor the
    /// drawing settings they had set up.
    pub(crate) blasting_restore: Option<BlastingRestore>,
    /// The bench the active layer and working elevation were last pointed at,
    /// so they follow the selection without being reapplied every frame.
    pub(crate) blasting_bench_key: Option<u64>,
    /// The bench or flitch a cut step is drawing on, named by its ground
    /// path, for the viewport bar, which has no document to name it from.
    pub(crate) planning_cut_name: Option<String>,
    /// Open the Benches tree down to the selection on its next draw: set when
    /// a cut step picks ground itself, which may be under closed rows.
    pub(crate) solids_tree_reveal: bool,
    /// The six-stage pipeline's status, mirrored out of `App` each frame so
    /// the step tree can mark each step without reaching into the pipeline.
    /// Indexed by [`SolidsStep::index`].
    pub(crate) planning_stages: [PlanningStageView; SolidsStep::ALL.len()],
    /// Whether a run is queued or in flight, so the controls can offer Cancel.
    pub(crate) planning_run_active: bool,
    pub(crate) solid_view_reserves: Option<crate::model::solid_reserves::ReserveTotals>,
    pub(crate) solid_view_reserve_status: Option<String>,
    /// Why each absent reserve field is absent, so every dash in the figures
    /// panel can say what is wrong with it rather than looking like a zero.
    pub(crate) solid_view_reserve_issues: std::collections::HashMap<crate::model::ReserveFieldId, String>,
    /// How much of the shown geometric volume the block model actually covers,
    /// 0..1. A partly covered solid must not read as fully measured.
    pub(crate) solid_view_coverage: Option<f64>,
    pub(crate) solid_view_bands: std::collections::HashMap<crate::model::SolidId, Vec<BenchSelection>>,
    pub(crate) solid_preview_z_range: Option<(f64, f64)>,
    /// The bench or flitch picked out in the Benching step's results, and so
    /// highlighted in the preview.
    pub(crate) planning_selected_bench: Option<BenchSelection>,
    /// Physical pixel size requested by the embedded preview on its last UI frame.
    pub(crate) slice_preview_size_px: [u32; 2],
    /// Pan/zoom of the plan preview only; independent of the slice geometry.
    pub(crate) slice_preview_navigation: SlicePreviewNavigation,
    /// Slab thickness in metres, live-applied from the slice panel.
    pub(crate) slice_width_input: f64,
    /// 2D section: surfaces draw as the line they cut through the plane
    /// rather than as a 3D slab. Live-applied from the slice panel.
    pub(crate) slice_outlines: bool,
    /// W/S slab movement speed (m/s).
    pub(crate) slice_speed_input: f64,
    /// Q/E rotation rate (degrees per second).
    pub(crate) slice_rotate_input: f64,
    /// Current slice centre (display space), mirrored per frame for the plan preview.
    pub(crate) slice_center: [f64; 3],
    /// Current slice-line direction in XY, mirrored per frame for the plan preview.
    pub(crate) slice_direction: [f64; 2],
    /// Half-width of the section currently visible in the main viewport.
    pub(crate) slice_half_length: f64,
    /// Whether the section shows the world grid (constant-elevation and easting/northing lines).
    pub(crate) slice_grid_enabled: bool,
    /// Whether a section in Geology draws where each shown surface cuts it.
    /// Not persisted with the project.
    pub(crate) section_surface_lines: bool,
    pub(crate) section_grid_px: Vec<SectionGridLine>,
    /// The section grid's look, from the grid button's right-click dialog.
    pub(crate) section_grid_style: SectionGridStyle,
    /// The plan grid's look, from the same button's right click in plan.
    pub(crate) xy_grid_style: PlanGridStyle,
    pub(crate) grid_dialog: Option<GridOptionsDialog>,
    /// The RL spacing in force this frame, chosen or automatic.
    pub(crate) section_grid_level_spacing: f64,

    // Selection box
    /// Physical-pixel bounds of an in-progress box selection.
    pub(crate) selection_box_start_px: Option<(f32, f32)>,
    pub(crate) selection_box_current_px: Option<(f32, f32)>,

    // Drape to Topology tool
    pub(crate) drape_phase: DrapePhase,
    /// Design objects retained while the second selection step chooses surfaces.
    pub(crate) drape_object_ids: Vec<ObjectId>,
    /// Whether this drape also follows the surface between vertices.
    pub(crate) drape_along_triangles: bool,

    // Offset Element tool
    pub(crate) offset_dialog_open: bool,
    pub(crate) offset_target_id: Option<ObjectId>,
    pub(crate) offset_target_ids: Vec<ObjectId>,
    pub(crate) offset_angle_degrees: f64,
    pub(crate) offset_measure: OffsetMeasure,
    pub(crate) offset_value_input: f64,
    /// The distance typed on a section, kept apart from the plan value.
    pub(crate) offset_section_distance: f64,
    /// Phase 2: dialog closed, waiting for canvas click to pick side.
    pub(crate) offset_awaiting_side_pick: bool,
    /// Absolute horizontal offset distance (sign determined by cursor position).
    pub(crate) offset_horiz_dist: f64,
    /// Z shift to apply to all vertices (0 for horizontal, ±height for batter).
    pub(crate) offset_z_delta: f64,
    /// When set, overrides `offset_horiz_dist`/`offset_z_delta`: project each vertex
    /// individually (by its own elevation) along `tan(angle)` so the whole result
    /// lands flat at `target_rl`. Fields are `(tan_angle, target_rl)`.
    pub(crate) offset_project_to_rl: Option<(f64, f64)>,
    /// Clamp offset vertices to the first visible triangulation they hit along
    /// the requested offset vector.
    pub(crate) offset_collide_with_triangulation: bool,
    /// Preview polyline vertices in world coordinates.
    pub(crate) offset_preview_world: Vec<DVec3>,
    /// Preview polyline vertices projected to physical-pixel screen
    /// coordinates this frame. One entry per preview vertex; `None` marks a
    /// vertex outside the camera depth range so indexed consumers stay
    /// aligned with `offset_preview_world`.
    pub(crate) offset_preview_screen_px: Vec<Option<(f32, f32)>>,
    /// Preview screen ranges as `(start, end, closed)` so multiple offset
    /// previews are drawn independently.
    pub(crate) offset_preview_ranges: Vec<(usize, usize, bool)>,
    /// Whether the preview geometry is closed (polyline) or open (polyline).
    pub(crate) offset_preview_closed: bool,

    // Relimit Line tool
    pub(crate) relimit_dialog_open: bool,
    pub(crate) relimit_source_id: Option<ObjectId>,
    pub(crate) relimit_mode: RelimitMode,
    pub(crate) relimit_value_input: f64,
    /// Phase 0: tool active, no source selected yet - waiting for canvas click to pick source.
    pub(crate) relimit_awaiting_source_pick: bool,
    /// Phase 1: source selected, dialog closed - waiting for canvas click to pick target line.
    pub(crate) relimit_waiting_for_pick: bool,
    /// Phase 2: intersection computed, user confirms which end to move.
    pub(crate) relimit_confirming_end: bool,
    pub(crate) relimit_second_id: Option<ObjectId>,
    /// All valid relimit operations for the current source/target pair. The
    /// user selects one by hovering near its projected changed segment.
    pub(crate) relimit_candidates: Vec<RelimitCandidate>,
    /// Currently active intersection (set from hover zone, used for commit).
    pub(crate) relimit_intersection_3d: Option<DVec3>,
    pub(crate) relimit_hover_end: TrimEnd,
    /// Phase 2 - preview segment: moving endpoint → intersection, yellow=extension red=reduction.
    pub(crate) relimit_preview_from_px: Option<(f32, f32)>,
    pub(crate) relimit_preview_to_px: Option<(f32, f32)>,
    pub(crate) relimit_preview_is_extension: bool,
    /// Which end to move in AbsoluteLength / RelativeLength modes (default End).
    pub(crate) relimit_resize_end: TrimEnd,
    /// Screen position of the chosen resize endpoint sphere indicator (raw pixels).
    pub(crate) relimit_resize_end_px: Option<(f32, f32)>,

    // Fuse Into Polyline tool
    pub(crate) fuse_segments: Vec<FuseSegment>,
    /// Line that has been picked but is waiting for the user to click one of its endpoint markers.
    pub(crate) fuse_awaiting_endpoint: Option<ObjectId>,
    /// Selectable vertices for `fuse_awaiting_endpoint`. Open lines expose their
    /// two endpoints; closed polylines expose every vertex.
    pub(crate) fuse_endpoint_markers: Vec<(usize, DVec3)>,
    /// The open tail of the current chain - where the next segment will attach.
    pub(crate) fuse_chain_tail: Option<DVec3>,
    /// Opposite endpoint offered to close a single open source polyline.
    pub(crate) fuse_close_marker: Option<DVec3>,
    // Split At Points tool
    pub(crate) split_poly_id: Option<ObjectId>,
    pub(crate) split_selected_verts: [Option<usize>; 2],
    /// One entry per polyline vertex; `None` marks a vertex outside the camera
    /// depth range, keeping `split_selected_verts` indices aligned.
    pub(crate) split_poly_verts_screen_px: Vec<Option<(f32, f32)>>,

    // Chamfer tool
    pub(crate) chamfer_radius: f64,
    pub(crate) chamfer_segments: u32,
    /// Maximum chamfer radius for the currently selected corner (f64::MAX = unlimited).
    pub(crate) chamfer_max_radius: f64,
    /// Which closed polyline is being chamfered (set on corner click).
    pub(crate) chamfer_poly_id: Option<ObjectId>,
    /// Which vertex index of `chamfer_poly_id` is the selected corner.
    pub(crate) chamfer_corner_index: Option<usize>,
    /// Preview of chamfered polyline projected to screen (raw pixels). Computed each frame by
    /// the renderer. One entry per preview vertex (`None` = clipped) so segments
    /// between visible neighbours stay adjacent.
    pub(crate) chamfer_preview_screen_px: Vec<Option<(f32, f32)>>,
    /// Screen position of the nearest hoverable chamfer corner (raw pixels, before a corner is
    /// picked).
    pub(crate) chamfer_hover_corner_px: Option<(f32, f32)>,
    /// Screen position of the vertex that Move or Delete would act on (raw pixels).
    pub(crate) tool_hover_vertex_px: Option<(f32, f32)>,
    /// Same vertex in world space, so the overlay can draw the shared point marker for it.
    pub(crate) tool_hover_vertex_world: Option<DVec3>,
    /// The vertices Fill Segment would add to the segment under the cursor.
    pub(crate) fill_segment_preview: Vec<DVec3>,
    /// The string Split at Crossings cuts, as it read when picked.
    pub(crate) split_crossings_target: Option<Object>,
    /// The piece Remove Between Crossings would take out under the cursor.
    pub(crate) removable_piece: Vec<crate::model::PolyVertex>,
    /// Screen position of the first chamfer corner vertex (raw pixels).
    pub(crate) chamfer_gizmo_corner_px: Option<(f32, f32)>,
    /// Screen direction of the gizmo bisector (used when radius=0 so arrow is still visible).
    pub(crate) chamfer_gizmo_bisector_px: Option<(f32, f32)>,
    /// Screen position of the radius handle (raw pixels).
    pub(crate) chamfer_gizmo_handle_px: Option<(f32, f32)>,
    pub(crate) chamfer_gizmo_hovered: bool,
    /// Normalised screen direction of the reference edge (raw pixels).
    pub(crate) chamfer_gizmo_edge_screen_dir: Option<(f32, f32)>,
    pub(crate) chamfer_gizmo_px_per_world: f64,
    pub(crate) chamfer_gizmo_drag_start_px: Option<(f32, f32)>,
    pub(crate) chamfer_gizmo_drag_start_radius: f64,

    // Move tool gizmo
    pub(crate) move_vertex_target: Option<(ObjectId, ObjectPoint)>,
    /// Geology's Nudge RL panel beside Move, while it is open.
    pub(crate) nudge_panel_open: bool,
    /// How far one nudge raises or lowers the held vertex, in metres: the
    /// last step used.
    pub(crate) nudge_step: f64,
    /// The vertex Geology's drags and nudges are working on, and the history
    /// revision the last of them left: while it stands they undo as one step.
    /// Ended by Esc, a tool, workspace or project switch, and undo or redo.
    pub(crate) vertex_edit_run: Option<((ObjectId, ObjectPoint), u64)>,
    /// Where the vertex the last drag or nudge held was left, so a string
    /// renumbered since (reversed, thinned) cannot turn a nudge on another.
    pub(crate) held_vertex_at: Option<((ObjectId, ObjectPoint), DVec3)>,
    /// Projected Move gizmo for the current frame.
    pub(crate) move_gizmo: MoveGizmoScreen,
    pub(crate) move_gizmo_hovered_axis: Option<u8>,
    /// Hovered plane handle: 0 = XY, 1 = XZ, 2 = YZ, `MOVE_GIZMO_VIEW_PLANE` = ring.
    pub(crate) move_gizmo_hovered_plane: Option<u8>,
    pub(crate) gizmo_drag_axis_index: Option<u8>,
    pub(crate) gizmo_drag_plane_index: Option<u8>,

    // Rotate Collar gizmo and panel
    //
    /// Projected Rotate Collar gizmo for the current frame.
    pub(crate) rotate_gizmo: RotateGizmoScreen,
    /// Preview bearing before canonical dip readout folds at vertical.
    pub(crate) rotate_gizmo_azimuth: Option<f64>,
    pub(crate) rotate_gizmo_hovered_ring: Option<u8>,
    pub(crate) rotate_gizmo_drag_ring: Option<u8>,
    /// Panel values, in degrees. Absolute rather than a delta: a round is
    /// drilled at one angle, so Apply points every selected hole this way.
    pub(crate) rotate_panel_azimuth: f64,
    pub(crate) rotate_panel_dip: f64,
    /// Whether the selected holes already disagree about where they point, so
    /// the panel can say that the values shown are the anchor hole's rather
    /// than the selection's.
    pub(crate) rotate_panel_mixed: bool,
    /// The angles the tool last previewed at, so a value the user typed can be
    /// told from one the readout itself wrote back.
    pub(crate) rotate_panel_last_preview: [f64; 2],
    /// Whether a Rotate Collar preview is standing. While one is, the panel
    /// values are the edit being made and must not be re-seeded from the holes
    /// the preview is itself rewriting.
    pub(crate) rotate_preview_active: bool,
    pub(crate) move_panel_delta: [f64; 3],
    /// Last delta that was actually applied as a preview (to avoid redundant rebuilds).
    pub(crate) move_panel_last_preview: [f64; 3],

    /// Shared tool-highlight - draws this object in the selection colour regardless of selection.
    /// Used by tools for selected targets and canvas hover feedback.
    pub(crate) tool_highlight_id: Option<ObjectId>,

    /// Color to use when creating or editing text (populated from the object on edit start).
    pub(crate) pending_text_color: [f32; 4],

    /// When true, show the "save before quit?" confirmation dialog.
    pub(crate) exit_confirm_open: bool,
    pub(crate) delete_confirm_open: bool,
    pub(crate) can_undo: bool,
    pub(crate) can_redo: bool,
    /// Dirty project awaiting save/discard confirmation before it is closed.
    pub(crate) pending_close_project: Option<u32>,
    /// The pending close was started by Remove Project in the explorer. Once
    /// the close is allowed to proceed, desktop forgets the tracked path and
    /// the browser deletes the project's persisted record.
    pub(crate) remove_project_after_close: bool,
    /// A New/Open action is waiting for a Save/Discard/Cancel choice.
    pub(crate) replace_project_confirm_open: bool,
    pub(crate) lossy_save_confirm_open: bool,
    /// The project whose Save found it read-only, while the read-only save
    /// dialog asks what to do instead.
    pub(crate) read_only_save_prompt: Option<u32>,
    /// Dirty project awaiting confirmation before its changes are discarded
    /// (reverted to the last saved state on disk).
    pub(crate) pending_discard_project: Option<u32>,
    /// Dirty layer awaiting confirmation before only that layer is restored
    /// from its owning project on disk: (layer id, display name).
    pub(crate) pending_discard_layer: Option<(LayerId, String)>,

    // Create Triangulation workflow
    pub(crate) tri_create_open: bool,
    pub(crate) tri_create_phase: TriCreatePhase,
    /// A failed Create Triangulation run, kept so the failure dialog can
    /// offer a coarse-weld retry with the same inputs.
    pub(crate) tri_create_failure: Option<TriCreateFailure>,
    /// Per-frame projections of the current failure's world-space diagnostic.
    pub(crate) tri_create_diagnostic_markers_screen_px: Vec<(f32, f32)>,
    pub(crate) tri_create_diagnostic_segments_screen_px: Vec<[OptionalScreenPointPx; 2]>,
    /// Where strings go wrong, ringed on the canvas until the next build, a
    /// clean of their strings, an undo or redo, Clear rings, or the project
    /// is left: what the last Build Surface refused or left out, and what
    /// Clean Strings left. [`Self::settle_string_rings`] keeps them in step
    /// with edits of their strings.
    pub(crate) string_rings: Vec<StringRing>,
    /// The number, counting from zero, each ringed string goes by in the
    /// report of the run that ringed it.
    pub(crate) string_numbers: std::collections::HashMap<ObjectId, usize>,
    /// Projections of [`Self::string_rings`] for the current view, one slot
    /// per ring, `None` where the ring is not drawn: on a hidden string,
    /// outside the section or off the window. Whoever replaces the rings
    /// clears this, which is how the next frame knows they are new.
    pub(crate) string_rings_screen_px: Vec<OptionalScreenPointPx>,
    /// The strings under the rings and what is painted for them; see
    /// [`StringRingCache`].
    pub(crate) string_ring_cache: StringRingCache,
    /// The ring the canvas context menu was opened on, by index into
    /// [`Self::string_rings`]; its rows act on that ring.
    pub(crate) canvas_context_menu_ring: Option<usize>,
    /// Frozen cursor position (physical px) where the picker Area was opened.
    pub(crate) tri_create_picker_px: Option<(f32, f32)>,
    /// Objects highlighted yellow on canvas during selection hover.
    pub(crate) tri_hover_handles: HashSet<SceneEntityId>,
    /// Individually confirmed objects for triangulation.
    pub(crate) tri_selected_object_ids: Vec<ObjectId>,
    /// Confirmed layers - all their objects will be triangulated.
    pub(crate) tri_selected_layer_ids: Vec<LayerId>,
    pub(crate) tri_name_input: String,
    pub(crate) tri_surface_type: TriSurfaceType,

    /// Active viewport-to-field triangulation picker, if any.
    pub(crate) triangulation_pick_target: Option<TriangulationPickTarget>,
    /// Live description of the valid object under the cursor while a dialog
    /// field is being filled from the viewport.
    pub(crate) viewport_pick_hover_label: Option<String>,

    // Cut Triangulation by Polyline
    pub(crate) tri_cut_poly_open: bool,
    pub(crate) tri_cut_poly_tri_id: Option<TriangulationId>,
    pub(crate) tri_cut_poly_object_id: Option<ObjectId>,
    pub(crate) tri_cut_poly_object_name: String,
    pub(crate) tri_cut_poly_mode: TriPolylineClipMode,
    pub(crate) tri_cut_poly_name_input: String,
    pub(crate) tri_cut_poly_unload_source: bool,

    // Cut Triangulation by Z Range
    pub(crate) tri_cut_z_open: bool,
    pub(crate) tri_cut_z_tri_id: Option<TriangulationId>,
    pub(crate) tri_cut_z_min_input: f64,
    pub(crate) tri_cut_z_max_input: f64,
    /// The source surface's elevation extent, which the range moves within.
    pub(crate) tri_cut_z_limits: (f64, f64),
    pub(crate) tri_cut_z_name_input: String,
    pub(crate) tri_cut_z_unload_source: bool,

    // Trim Surface to Topology
    pub(crate) tri_cut_surface_open: bool,
    pub(crate) tri_cut_surface_target_id: Option<TriangulationId>,
    pub(crate) tri_cut_surface_reference_id: Option<TriangulationId>,
    pub(crate) tri_cut_surface_side: TriSurfaceCutSide,
    pub(crate) tri_cut_surface_name_input: String,
    pub(crate) tri_cut_surface_name_auto: bool,
    /// Build Solid from Surfaces: the two inputs and the output name.
    pub(crate) tri_solid_open: bool,
    pub(crate) tri_solid_design_id: Option<TriangulationId>,
    pub(crate) tri_solid_topography_id: Option<TriangulationId>,
    pub(crate) tri_solid_region: SolidRegion,
    pub(crate) tri_solid_name_input: String,
    pub(crate) tri_solid_name_auto: bool,
    pub(crate) tri_prismoid_open: bool,
    pub(crate) tri_prismoid_roof_id: Option<TriangulationId>,
    pub(crate) tri_prismoid_floor_id: Option<TriangulationId>,
    /// How many of the surfaces' cells each prismoid spans along a side.
    pub(crate) tri_prismoid_step: std::num::NonZeroUsize,
    pub(crate) tri_prismoid_name_input: String,
    pub(crate) tri_prismoid_name_auto: bool,
    /// Build Strata: the horizons top first, and the interval below each
    /// by position, so a moved horizon leaves the names of intervals behind.
    pub(crate) tri_strata_open: bool,
    pub(crate) tri_strata_rows: Vec<StrataRowDraft>,
    pub(crate) tri_strata_intervals: Vec<IntervalDraft>,
    pub(crate) tri_strata_selected: Option<usize>,
    pub(crate) tri_strata_step: std::num::NonZeroUsize,
    pub(crate) tri_strata_name_input: String,
    pub(crate) tri_strata_name_auto: bool,
    /// Add Qualities: the grid, the quality surfaces ticked in the order
    /// ticked, and the one chosen as the density.
    pub(crate) tri_prismoid_qualities_open: bool,
    pub(crate) tri_prismoid_qualities_grid: Option<PrismoidGridId>,
    pub(crate) tri_prismoid_qualities_ticked: Vec<TriangulationId>,
    pub(crate) tri_prismoid_qualities_density: Option<TriangulationId>,
    /// Prismoid Grid to Surface: the grid, the value the surface's height is
    /// (`None` for vertical thickness) and its name.
    pub(crate) tri_prismoid_surface_open: bool,
    pub(crate) tri_prismoid_surface_grid: Option<PrismoidGridId>,
    pub(crate) tri_prismoid_surface_value: Option<String>,
    pub(crate) tri_prismoid_surface_name_input: String,
    pub(crate) tri_prismoid_surface_name_auto: bool,
    /// Difference between Prismoid Grids: this grid, the other grid, the
    /// quantity compared (`None` for vertical thickness) and the name the
    /// difference is kept under on this grid.
    pub(crate) tri_prismoid_difference_open: bool,
    pub(crate) tri_prismoid_difference_grid: Option<PrismoidGridId>,
    pub(crate) tri_prismoid_difference_other: Option<PrismoidGridId>,
    pub(crate) tri_prismoid_difference_value: Option<String>,
    pub(crate) tri_prismoid_difference_name_input: String,
    pub(crate) tri_prismoid_difference_name_auto: bool,
    /// Mask Prismoid Grid by Polyline: the grid, the closed polyline, which
    /// side of it stays active, and whether it masks or unmasks.
    pub(crate) tri_prismoid_mask_open: bool,
    pub(crate) tri_prismoid_mask_grid: Option<PrismoidGridId>,
    pub(crate) tri_prismoid_mask_object_id: Option<ObjectId>,
    pub(crate) tri_prismoid_mask_object_name: String,
    pub(crate) tri_prismoid_mask_mode: TriPolylineClipMode,
    pub(crate) tri_prismoid_mask_unmask: bool,
    /// Trim Prismoid Grids to Topography: the grids ticked, the topography,
    /// the side kept and, for one grid, the new grid's name.
    pub(crate) tri_prismoid_trim_open: bool,
    pub(crate) tri_prismoid_trim_grids: Vec<PrismoidGridId>,
    pub(crate) tri_prismoid_trim_topology: Option<TriangulationId>,
    pub(crate) tri_prismoid_trim_side: TriSurfaceCutSide,
    pub(crate) tri_prismoid_trim_name_input: String,
    pub(crate) tri_prismoid_trim_name_auto: bool,
    /// How near a roof or floor the topography is taken as on it, in metres.
    pub(crate) tri_prismoid_trim_allowance: f64,
    /// Create Block Model from Prismoid Grid: the grids ticked, whose
    /// prismoids become its blocks.
    pub(crate) tri_prismoid_block_open: bool,
    pub(crate) tri_prismoid_block_grids: Vec<PrismoidGridId>,
    /// Create Regular Block Model from Prismoid Grids: the grids ticked, in
    /// the order their categories take codes, and the block size and name,
    /// each following the ticks until typed over.
    pub(crate) regular_block_model_open: bool,
    pub(crate) regular_block_model_grids: Vec<RegularBlockGrid>,
    pub(crate) regular_block_model_size: f64,
    pub(crate) regular_block_model_size_auto: bool,
    pub(crate) regular_block_model_name_input: String,
    pub(crate) regular_block_model_name_auto: bool,
    /// The active project's model envelope, mirrored each frame for the
    /// view's outline.
    pub(crate) model_envelope: Option<crate::model::project::ModelEnvelope>,
    pub(crate) tri_cut_surface_unload_source: bool,

    // Clip to Surface: the seam's roof and floor, in either slot, and its
    // limits
    pub(crate) tri_cut_to_open: bool,
    pub(crate) tri_cut_to_seam: [Option<TriangulationId>; 2],
    /// Keep below: a surface, or an RL as typed.
    pub(crate) tri_cut_to_upper_source: TriCutSource,
    pub(crate) tri_cut_to_upper_id: Option<TriangulationId>,
    pub(crate) tri_cut_to_upper_level_input: String,
    /// Keep above: a surface, an RL as typed, or a depth below a surface.
    pub(crate) tri_cut_to_lower_source: TriCutSource,
    pub(crate) tri_cut_to_lower_id: Option<TriangulationId>,
    pub(crate) tri_cut_to_lower_level_input: String,
    /// The depth in metres as typed; empty until one is typed.
    pub(crate) tri_cut_to_depth_input: String,

    // Cut Topology to Pit Shell
    pub(crate) tri_cut_pitshell_open: bool,
    pub(crate) tri_cut_pitshell_topology_id: Option<TriangulationId>,
    pub(crate) tri_cut_pitshell_pitshell_id: Option<TriangulationId>,
    pub(crate) tri_cut_pitshell_name_input: String,
    pub(crate) tri_cut_pitshell_name_auto: bool,
    pub(crate) tri_cut_pitshell_unload_source: bool,

    // Include Pit/Stockpile Solid in Topology
    pub(crate) tri_include_solid_open: bool,
    pub(crate) tri_include_solid_topology_id: Option<TriangulationId>,
    pub(crate) tri_include_solid_shape_id: Option<TriangulationId>,
    pub(crate) tri_include_solid_name_input: String,
    pub(crate) tri_include_solid_name_auto: bool,
    pub(crate) tri_include_solid_save_as_two: bool,
    /// Hide and unload the source topology and solid once the merge completes.
    pub(crate) tri_include_solid_hide_old: bool,

    // Smooth Surface
    pub(crate) tri_smooth_open: bool,
    pub(crate) tri_smooth_surface_id: Option<TriangulationId>,
    pub(crate) tri_smooth_passes: u32,
    pub(crate) tri_smooth_name_input: String,
    pub(crate) tri_smooth_name_auto: bool,

    // Clean Surface
    pub(crate) tri_clean_open: bool,
    pub(crate) tri_clean_surface_id: Option<TriangulationId>,
    pub(crate) tri_clean_keep: CleanFoldKeep,
    pub(crate) tri_clean_name_input: String,
    pub(crate) tri_clean_name_auto: bool,

    // Difference between Surfaces
    pub(crate) tri_difference_open: bool,
    pub(crate) tri_difference_upper_id: Option<TriangulationId>,
    pub(crate) tri_difference_lower_id: Option<TriangulationId>,
    pub(crate) tri_difference_name_input: String,
    pub(crate) tri_difference_name_auto: bool,

    // Merge Surfaces
    pub(crate) tri_merge_open: bool,
    pub(crate) tri_merge_first_id: Option<TriangulationId>,
    pub(crate) tri_merge_second_id: Option<TriangulationId>,
    pub(crate) tri_merge_keep: MergeKeep,
    pub(crate) tri_merge_name_input: String,
    pub(crate) tri_merge_name_auto: bool,
    pub(crate) tri_merge_unload_source: bool,

    // Join Surfaces
    pub(crate) tri_join_open: bool,
    /// The surfaces ticked, in the order ticked.
    pub(crate) tri_join_sources: Vec<TriangulationId>,
    pub(crate) tri_join_name_input: String,
    /// Unload the surfaces joined once the joined one is in.
    pub(crate) tri_join_unload_sources: bool,

    // Contour Generation
    pub(crate) tri_contour_open: bool,
    pub(crate) tri_contour_tri_id: Option<TriangulationId>,
    pub(crate) tri_contour_major_interval_input: f64,
    pub(crate) tri_contour_minor_interval_input: f64,
    pub(crate) tri_contour_major_color: [f32; 4],
    pub(crate) tri_contour_minor_color: [f32; 4],
    pub(crate) tri_contour_use_z_range: bool,
    pub(crate) tri_contour_z_min_input: f64,
    pub(crate) tri_contour_z_max_input: f64,
    /// The source surface's elevation extent, which the range moves within.
    pub(crate) tri_contour_z_limits: (f64, f64),
    /// `None` creates a new layer; `Some` appends to an existing active project layer.
    pub(crate) tri_contour_target_layer: Option<LayerId>,
    pub(crate) tri_contour_layer_name_input: String,
    pub(crate) tri_contour_layer_name_auto: bool,
    pub(crate) tri_contour_labels: bool,
    pub(crate) point_cloud_tin_open: bool,
    pub(crate) point_cloud_tin_cloud_id: Option<PointCloudId>,
    pub(crate) point_cloud_tin_name_input: String,
    /// Maximum terrain TIN edge length. 0 disables edge filtering.
    pub(crate) point_cloud_tin_max_edge: f64,
    /// Budget entered as a percentage of the cloud rather than an absolute count.
    pub(crate) point_cloud_tin_budget_is_percent: bool,
    /// Percentage of the source cloud sampled for terrain reconstruction.
    pub(crate) point_cloud_tin_percent: f64,
    /// Absolute vertex budget when not entering a percentage.
    pub(crate) point_cloud_tin_limit: u32,
    /// Which sampler distributes the vertex budget.
    pub(crate) point_cloud_tin_sampler: crate::app::commands::triangulation::TerrainSampler,
    /// Candidate fine cells per budgeted vertex for the adaptive sampler.
    pub(crate) point_cloud_tin_candidate_mult: u32,
    /// Bridge holes and boundary concavities narrower than this (0 = only gaps).
    pub(crate) point_cloud_tin_hole_fill: f64,
    /// Reconstruct the terrain from classified ground points alone. On by
    /// default, and honoured only by a classified cloud: a delivery that has
    /// been through a ground filter is meant to be used through it.
    pub(crate) point_cloud_tin_ground_only: bool,
    /// Ground points in the cloud the dialog opened on, counted then, so the
    /// budget and memory estimate describe what a ground-only build surfaces.
    pub(crate) point_cloud_tin_ground_count: Option<(PointCloudId, usize)>,
    pub(crate) point_cloud_join_open: bool,
    /// Clouds ticked for joining, in the order the explorer lists them.
    pub(crate) point_cloud_join_sources: Vec<PointCloudId>,
    pub(crate) point_cloud_join_name_input: String,
    /// Remove the sources once the joined cloud is in the project.
    pub(crate) point_cloud_join_remove_sources: bool,
    pub(crate) point_cloud_classify_open: bool,
    /// Clouds the Classify dialog opened on, in the order the explorer lists them.
    pub(crate) point_cloud_classify_sources: Vec<PointCloudId>,
    pub(crate) point_cloud_classify_params: crate::model::ground_filter::GroundFilterParams,
    /// Plan spacing of the sparsest selected cloud, measured when the dialog
    /// opens, from which the cloth resolution is recommended.
    pub(crate) point_cloud_classify_spacing: Option<f64>,
    /// Plan extent of each selected cloud, from which the dialog estimates
    /// the cloth's memory.
    pub(crate) point_cloud_classify_extents: Vec<(PointCloudId, glam::DVec2)>,

    // Block Models
    pub(crate) block_model_table_pages: HashMap<BlockModelId, usize>,
    /// Model edited by the viewport filter controls; retained after deselection.
    pub(crate) viewport_block_model_id: Option<BlockModelId>,
    /// The fixed centre of rotation while one is set (world space);
    /// transient, cleared on section exit and project open.
    pub(crate) rotation_centre: Option<DVec3>,
    pub(crate) block_model_variable_ranges: HashMap<(BlockModelId, String), Option<(f64, f64)>>,
    pub(crate) next_color_stop_id: u64,
    /// Dataset owning the movable drillhole colour popup, when open.
    pub(crate) drill_hole_color_dialog: Option<DrillHoleId>,
    /// The reference points dialog's working choices while it is open.
    pub(crate) reference_points_dialog: Option<ReferencePointsDraft>,
    /// The build surface dialog's snapshot of its input while it is open.
    pub(crate) reference_surface_dialog: Option<ReferenceSurfaceDraft>,
    /// Whether the Modelling Settings dialog is open.
    pub(crate) modelling_settings_open: bool,
    /// The grid spacing Build Surface last used, kept for the session.
    pub(crate) reference_surface_spacing: f64,
    /// The thickness points dialog's surface and pairs file while it is open.
    pub(crate) thickness_points_dialog: Option<ThicknessPointsDraft>,
    /// The seam last chosen in Reference Points or Thickness Points, which
    /// the next of either dialog starts from.
    pub(crate) last_seam: Option<SeamChoice>,
    /// The thickness table shown, until closed.
    pub(crate) thickness_table: Option<std::sync::Arc<ThicknessTable>>,
    /// Misfit at Holes' snapshot of its inputs while it is open.
    pub(crate) hole_misfit_dialog: Option<HoleMisfitDraft>,
    /// The misfit table shown, until closed.
    pub(crate) hole_misfit_table: Option<std::sync::Arc<HoleMisfitTable>>,
    /// The thickness surfaces dialog's surface while it is open.
    pub(crate) seam_surface_dialog: Option<SeamSurfaceDraft>,
    /// The thickness grid table shown, until closed.
    pub(crate) seam_table: Option<std::sync::Arc<SeamTable>>,
    /// The rename seam dialog's seam and entries while it is open.
    pub(crate) seam_rename_dialog: Option<SeamRenameDraft>,
    /// The shift names dialog's hole, direction and reason while it is open.
    pub(crate) name_shift_dialog: Option<NameShiftDraft>,
    /// The move boundary dialog's boundary and entries while it is open.
    pub(crate) boundary_move_dialog: Option<BoundaryMoveDraft>,
    /// The insert interval dialog's interval and entries while it is open.
    pub(crate) interval_insert_dialog: Option<IntervalInsertDraft>,
    /// The delete interval dialog's interval and reason while it is open.
    pub(crate) interval_delete_dialog: Option<IntervalDeleteDraft>,
    pub(crate) optimization: OptimizationState,
    pub(crate) block_model_create_open: bool,
    pub(crate) kriging_drill_hole_id: Option<DrillHoleId>,
    /// The holes picked in that dataset when the dialog opened, or `None`
    /// when it was selected whole.
    pub(crate) kriging_holes: Option<Vec<usize>>,
    pub(crate) kriging_variables: Vec<String>,
    pub(crate) kriging_name_input: String,
    pub(crate) kriging_lower: DVec3,
    pub(crate) kriging_upper: DVec3,
    pub(crate) kriging_cell: DVec3,
    pub(crate) kriging_range: f64,
    pub(crate) kriging_sill: f64,
    pub(crate) kriging_nugget: f64,
    pub(crate) kriging_min_samples: u32,
    pub(crate) kriging_max_samples: u32,
    pub(crate) ore_triangulation_open: bool,
    pub(crate) ore_block_model_id: Option<BlockModelId>,
    pub(crate) ore_variable: String,
    pub(crate) ore_filter_mode: OreFilterMode,
    pub(crate) ore_min_input: f64,
    pub(crate) ore_max_input: f64,
    pub(crate) ore_name_input: String,

    // Bezier tool
    pub(crate) bezier_poly_id: Option<ObjectId>,
    /// Whether the selected source is a closed polyline rather than an open polyline.
    pub(crate) bezier_poly_closed: bool,
    /// Directed [span start, span end] indices of the path being replaced.
    pub(crate) bezier_selected_verts: [Option<usize>; 2],
    /// For a closed polyline, replace the longer of the two paths between the
    /// selected vertices. Open polylines have only one path, so this is ignored.
    pub(crate) bezier_replace_longer: bool,
    /// World-space coordinates of control point 1 (near the first selected vertex).
    pub(crate) bezier_cp1: [f64; 3],
    /// World-space coordinates of control point 2 (near the second selected vertex).
    pub(crate) bezier_cp2: [f64; 3],
    /// Number of line segments used to approximate the bezier curve.
    pub(crate) bezier_segments: u32,
    /// Screen-space positions of every vertex in the selected polyline (for
    /// white dot indicators). One entry per source vertex (`None` = clipped)
    /// so `bezier_selected_verts` indices always address the right vertex.
    pub(crate) bezier_poly_verts_screen_px: Vec<Option<(f32, f32)>>,
    pub(crate) bezier_cp1_screen_px: Option<(f32, f32)>,
    pub(crate) bezier_cp2_screen_px: Option<(f32, f32)>,
    /// Screen-space positions of the source span that the curve will replace.
    pub(crate) bezier_span_screen_px: Vec<Option<(f32, f32)>>,
    /// Screen-space positions of the dashed yellow replacement curve, one
    /// entry per sample (`None` = clipped).
    pub(crate) bezier_preview_screen_px: Vec<Option<(f32, f32)>>,
    /// Which CP handle is being dragged (0 = cp1, 1 = cp2), None if not dragging.
    pub(crate) bezier_dragging_cp: Option<u8>,
    /// Which CP handle is hovered (0 = cp1, 1 = cp2), None if neither.
    pub(crate) bezier_hover_cp: Option<u8>,
    pub(crate) bezier_dialog_open: bool,
    /// Selected Preferences section.
    pub(crate) active_property_tab: PropertyTab,
    /// The workspace tab selected in the menu bar.
    pub(crate) active_workspace: Workspace,
    pub(crate) water_dialog: WaterDialog,
    pub(crate) simplify_dialog: SimplifyDialog,
    pub(crate) water: WaterView,
    /// The Planning tab showing.
    pub(crate) planning_view: PlanningView,
    /// Which group's step Setup has open. Each group remembers its own step.
    pub(crate) setup_group: SetupGroup,
    pub(crate) haulage_setup_step: HaulageStep,
    /// Rows picked out in the Reserves view tree.
    pub(crate) solids_view_selection: Vec<SolidsViewRow>,
    /// Selected row in the Solids Setup's Block Models step.
    pub(crate) planning_selected_block_model: Option<BlockModelId>,
    /// Whether the New Field dialog (Solids Setup's Field List step) is open,
    /// and its draft contents.
    pub(crate) new_reserve_field_open: bool,
    pub(crate) new_reserve_field_name: String,
    pub(crate) new_reserve_field_kind: ReserveFieldKind,
    pub(crate) new_reserve_field_weight_field: Option<crate::model::ReserveFieldId>,
    /// Selected step in the Solids Setup's step tree. Held here
    /// rather than in egui's temporary data because `App` reads it too: the
    /// solid preview is only built while the Solids step is on screen.
    pub(crate) planning_solids_step: SolidsStep,
    /// Selected row in the Solids Setup's Solids step.
    pub(crate) planning_selected_solid: Option<crate::model::SolidId>,
    /// Whether the New Solid dialog (Solids Setup's Solids step) is open, and
    /// its draft contents.
    pub(crate) new_solid_open: bool,
    /// The Update Topography dialog, while it is open.
    pub(crate) topography_update: Option<TopographyUpdate>,
    pub(crate) new_solid_name: String,
    pub(crate) new_solid_kind: crate::model::SolidKind,
    pub(crate) new_solid_surface: Option<TriangulationId>,
    pub(crate) new_solid_topography: Option<TriangulationId>,
    pub(crate) new_solid_block_model: Option<BlockModelId>,
    /// Which entry of the Schedule Setup tree is selected.
    pub(crate) schedule_setup_step: ScheduleStep,
    /// The Schedule Setup pipeline's status, mirrored out of `App` each frame
    /// so the step tree can mark each step without reaching into the pipeline.
    /// Indexed by [`ScheduleStep::index`].
    pub(crate) schedule_stages: [ScheduleStageView; ScheduleStep::ALL.len()],
    /// The Haulage Setup pipeline's steps, mirrored like the Schedule ones.
    pub(crate) haulage_stages: [HaulageStageView; HaulageStep::ALL.len()],
    /// Whether the project has no reserve fields yet, mirrored with the
    /// Schedule stages: its first step then waits rather than fails.
    pub(crate) schedule_no_fields: bool,
    pub(crate) haulage_run_active: bool,
    /// Rerun the Haulage steps on their own once edits settle. Mirrored
    /// from the project's [`crate::model::schedule::AutoRun`] each frame.
    pub(crate) haulage_auto_run: bool,
    /// Whether a Schedule Setup run is queued or in flight, so the controls
    /// can offer Cancel.
    pub(crate) schedule_run_active: bool,
    /// What the Gantt would be told if it asked to calculate right now: empty
    /// while a current Schedule Setup run stands, and otherwise the one unmet
    /// prerequisite, named. Inspection never consults it - only calculation is
    /// gated.
    pub(crate) schedule_calculation_blocked: Option<String>,
    /// How many dig blocks Schedule Setup's Solids step last counted as 0 t.
    pub(crate) schedule_zero_blocks: usize,
    /// The dig blocks that step last found with no tonnage, so its page can
    /// show where they are.
    pub(crate) schedule_unmeasured_blocks: Vec<crate::model::DigBlockId>,
    /// Dig blocks the Reserves view marks out - the ones the Blocks step
    /// could not measure - until a selection there replaces them.
    pub(crate) solids_view_marked: Vec<crate::model::DigBlockId>,
    /// Frame the marked blocks once they are drawn.
    pub(crate) solids_view_frame_marked: bool,
    /// What the current Solids run still mines, while a tree that picks
    /// ground to dig is on screen; `None` elsewhere, and before a run.
    pub(crate) mined_ground: Option<std::sync::Arc<MinedGround>>,
    pub(crate) mined_ground_key: Option<u64>,
    /// Typed text for the Optimisation settings, so a partly typed number is
    /// not committed and not lost.
    pub(crate) schedule_experiment_draft: Option<ScheduleExperimentDraft>,
    /// Selected rows in the two loader editors, and the drafts of the cells
    /// being typed into. Drafts are held rather than rebuilt each frame so an
    /// invalid entry stays on screen with its error instead of snapping back
    /// to the last committed value.
    pub(crate) schedule_selected_class: Option<crate::model::schedule::LoaderClassId>,
    pub(crate) schedule_selected_agent: Option<crate::model::schedule::LoaderAgentId>,
    pub(crate) schedule_class_draft: Option<ScheduleClassDraft>,
    pub(crate) schedule_agent_draft: Option<ScheduleAgentDraft>,
    pub(crate) schedule_name_draft: Option<ScheduleNameDraft>,
    /// The selected row on the Stockpiles, Dumps and Crushers pages, and the
    /// capacity being typed into it. One selection across the three pages: a
    /// destination is one thing whichever page it is listed on.
    pub(crate) schedule_selected_destination: Option<crate::model::schedule::DestinationId>,
    pub(crate) schedule_destination_draft: Option<ScheduleDestinationDraft>,
    /// The selected truck class and the cells being typed into it.
    pub(crate) schedule_selected_truck_class: Option<crate::model::schedule::TruckClassId>,
    pub(crate) schedule_truck_class_draft: Option<ScheduleTruckClassDraft>,
    /// The selected trucking rule and the name being typed into it.
    pub(crate) schedule_selected_truck_rule: Option<crate::model::schedule::TruckingRuleId>,
    pub(crate) schedule_truck_rule_draft: Option<ScheduleRuleNameDraft>,
    /// The selected cashflow rule and the cells being typed into its editor.
    pub(crate) schedule_selected_cashflow_rule: Option<crate::model::schedule::CashflowRuleId>,
    pub(crate) schedule_cashflow_draft: Option<ScheduleCashflowDraft>,
    /// The selected opening-inventory lot on the Stockpiles page, and the cells
    /// being typed into it. One selection, like the destination one: a lot
    /// belongs to whichever stockpile is selected beside it.
    pub(crate) schedule_selected_lot: Option<crate::model::schedule::OpeningLotId>,
    pub(crate) schedule_lot_draft: Option<ScheduleLotDraft>,
    /// The selected routing rule and the cells being typed into its editor.
    pub(crate) schedule_selected_rule: Option<crate::model::schedule::RuleId>,
    pub(crate) schedule_rule_draft: Option<ScheduleRuleDraft>,
    /// The condition being added or edited in the rule editor, while one is
    /// being edited. Held apart from the rule's committed conditions so a
    /// half-typed bound is never a routing decision.
    pub(crate) schedule_condition_draft: Option<ScheduleConditionDraft>,
    /// Which groups of the source picker are folded shut, keyed by the band
    /// itself rather than by its row: the list is rebuilt from the run every
    /// time it opens, and a row index would fold a different bench each time
    /// the ground changed.
    pub(crate) schedule_source_expanded: Vec<(u64, u64, u64)>,
    /// The source scopes a rule can name, as the last completed Solids run
    /// describes them: every pit, its benches, and their flitches. Mirrored
    /// out of the run rather than read from the document, because which bands
    /// exist is the run's answer and not the benching plan's.
    pub(crate) schedule_routing_sources: std::sync::Arc<Vec<SourceScopeView>>,
    /// The category values each categorical field was actually measured
    /// holding, per field, so a condition offers what the models map rather
    /// than free text. A saved selection that no longer occurs is still shown -
    /// see [`crate::model::schedule::ConditionTest::Category`].
    pub(crate) schedule_category_values: std::sync::Arc<std::collections::BTreeMap<crate::model::ReserveFieldId, Vec<String>>>,
    /// The selected Gantt bars: one from a click, several from a drag box or
    /// a Ctrl-click. The selected member is a position rather than a block
    /// reference: the order is what is being edited, and two positions can
    /// hold ground that resolves to nothing at all.
    pub(crate) schedule_selected_bars: std::collections::BTreeSet<crate::model::schedule::BarId>,
    /// The delay type, list or roster open on the Delays page.
    pub(crate) schedule_selected_delay: Option<DelaySelection>,
    /// What is being typed on the Delays page, until it is committed.
    pub(crate) schedule_delay_draft: Option<DelayDraft>,
    pub(crate) schedule_selected_member: Option<usize>,
    /// The New Bar / Rename Bar dialog, while one is open. One dialog serves
    /// both: they ask the same question, and the target is what says which.
    pub(crate) bar_name_dialog: Option<BarNameDialog>,
    /// Add or edit a reclaim bar. The draft stays outside the project until
    /// Apply, so a half-typed limit or cancelled dialog changes nothing.
    pub(crate) reclaim_bar_dialog: Option<ReclaimBarDialog>,
    /// The Add / Edit blast bar dialog, while open.
    pub(crate) blast_bar_dialog: Option<BlastBarDialog>,
    pub(crate) blast_window_dialog: Option<BlastWindowDialog>,
    pub(crate) blast_sequence_generation: Option<u64>,
    /// Every blast of the Solids run, for the Drill & Blast page and the
    /// blast bar dialog; refreshed by the app when the run or project moves.
    pub(crate) schedule_blasts: Vec<BlastListEntry>,
    pub(crate) schedule_blasts_key: Option<(u32, u64, Option<u64>, u64)>,
    /// The blast selected on the Drill & Blast page.
    pub(crate) schedule_selected_blast: Option<crate::model::schedule::BlastRef>,
    /// The Drill & Blast settings as typed.
    pub(crate) drill_blast_draft: Option<DrillBlastDraft>,
    /// The selected blast's own pattern as typed.
    pub(crate) blast_pattern_draft: Option<BlastPatternDraft>,
    /// The numeric work-window dialog, while one is open. Dragging an edge is
    /// quick and imprecise; this is the same edit said exactly.
    pub(crate) bar_window_dialog: Option<BarWindowDialog>,
    /// The bar being dragged along the Gantt, and where its earliest start
    /// stood when the drag began. Held so a drag reads as one continuous
    /// movement from a fixed origin rather than accumulating rounding at every
    /// frame, and so releasing outside the canvas leaves the bar where the
    /// last committed edit put it.
    pub(crate) gantt_drag: Option<GanttDrag>,
    /// A palette chip being dragged onto the Gantt to make a bar.
    pub(crate) gantt_palette_drag: Option<GanttPaletteItem>,
    /// A delay bar dropped on the Gantt, waiting for its type to be chosen.
    pub(crate) gantt_delay_drop: Option<DelayDrop>,
    /// A follow bar dropped on the Gantt, waiting for its leader.
    pub(crate) gantt_follow_drop: Option<DelayDrop>,
    /// A drag box being drawn over the Gantt's empty space to select bars:
    /// where it started, in screen points.
    pub(crate) gantt_marquee: Option<egui::Pos2>,
    /// Every bar's readiness against the current run, mirrored from
    /// [`crate::app::commands::schedule_readiness`] while the Gantt is on
    /// screen and empty otherwise. Read where the bars and their diagnostics
    /// are drawn, so the Gantt never holds a report that outlived the run it
    /// was measured against.
    pub(crate) schedule_bar_reports: Vec<ScheduleBarView>,
    /// What the last accepted run calculated, mirrored only while it is
    /// still current. One shared, immutable result: the Gantt and the
    /// Calendar read the same figures, and its per-period aggregates were
    /// built once when it was published. Authored bars remain separate and
    /// editable; an edit that changes what the run read takes this off the
    /// pages until the schedule is run again, while the held result itself is
    /// kept and labelled rather than destroyed.
    pub(crate) schedule_result: Option<std::sync::Arc<crate::model::schedule::result::CalculatedSchedule>>,
    /// What the run controls say: which run is on screen and how it was
    /// solved, that it is out of date, or why one cannot be started.
    pub(crate) schedule_run_status: String,
    /// The on-demand detail behind the status: value, bound and gap, timings,
    /// and the approximations the result rests on.
    pub(crate) schedule_run_details: Vec<String>,
    /// Whether a held result exists but no longer describes the project. The
    /// calculated bands are hidden while this is set.
    pub(crate) schedule_run_stale: bool,
    /// Whether a schedule run is in flight, so the controls can offer Cancel.
    pub(crate) schedule_run_working: bool,
    /// Whether the run in flight is showing its day-by-day schedule while
    /// the whole-horizon solve looks for a better one, so Cancel keeps it.
    pub(crate) schedule_run_improving: bool,
    /// Whether the run in flight is an Improve run, so its control shows it.
    pub(crate) schedule_run_improve: bool,
    /// The Improve run in flight, or the last one until its card is put
    /// away: what its progress card shows.
    pub(crate) improve_progress: Option<std::sync::Arc<crate::model::schedule::optimisation::progress::ImproveProgress>>,
    /// Whether the progress card is folded down to its title.
    pub(crate) improve_card_collapsed: bool,
    /// Minutes the search may go without a better schedule before the run is
    /// finished on its own; `None` to let it run to its limit.
    pub(crate) improve_stop_after_stall_min: Option<u32>,
    /// Whether the schedule recalculates on its own once edits settle. On by
    /// default: the first schedule takes a fraction of a second. Mirrored
    /// from the project's [`crate::model::schedule::AutoRun`] each frame.
    pub(crate) schedule_auto_recalculate: bool,
    /// Whether the Planning steps rerun on their own once edits settle. On
    /// by default, like the schedule's: only the stale steps run, and an
    /// edit made meanwhile restarts them. Mirrored from the project's
    /// [`crate::model::schedule::AutoRun`] each frame.
    pub(crate) planning_auto_run: bool,
    /// Whether Blasting names its blasts over the viewport. On by default.
    pub(crate) planning_cut_labels: bool,
    /// Whether Dig Strips numbers its dig blocks over the viewport. Off by
    /// default: a flitch has hundreds of blocks, and their numbers bury the
    /// strips being drawn.
    pub(crate) dig_strip_labels: bool,
    /// Where the current Run prerequisite can be repaired, including the
    /// exact selected step on the Schedule or Solids setup page.
    pub(crate) schedule_run_repair: Option<ScheduleRepairTarget>,
    /// Schedule Animate is session-only: selection and visibility here never
    /// move the Reserves view or alter saved project item visibility.
    pub(crate) schedule_animation_selection: Vec<SolidsViewRow>,
    pub(crate) schedule_animation_hidden: SolidsVisibility,
    /// The schedule's time slider, in hours from the origin: one instant
    /// shared by the Gantt's slider, the Inspector beside it and Animate's
    /// scrubber, so moving any of them moves the others. Session-only, and
    /// kept across recalculations - a planner inspecting day 3 who edits a
    /// bar is still looking at day 3 when the new schedule lands.
    pub(crate) schedule_time_h: f64,
    /// The instant the geometry on screen was actually cut for, which trails
    /// the cursor while a batch is in flight.  The readout names this rather
    /// than the cursor, so the number never claims ground the view is not
    /// showing yet.
    pub(crate) schedule_animation_shown_h: f64,
    /// Animate's playback: whether the cursor is moving on its own, and how
    /// fast - `schedule_animation_play_span` of the schedule in
    /// `schedule_animation_play_seconds` of real time. Session-only.
    pub(crate) schedule_animation_playing: bool,
    pub(crate) schedule_animation_play_span: PlaybackSpan,
    pub(crate) schedule_animation_play_seconds: f64,
    /// The UI clock at the last frame playback moved the cursor, so the next
    /// one moves it by the real time between them; `None` until it has.
    pub(crate) schedule_animation_play_clock: Option<f64>,
    /// Animate's Record Video dialog, while it is open.
    pub(crate) video_export_dialog: Option<crate::ui::dialogs::video_export::VideoExportDialog>,
    /// A recording's frames captured and to capture, mirrored from the app
    /// while one runs; the timeline shows it in place of playback.
    pub(crate) video_export_progress: Option<(usize, usize)>,
    /// The video's size while the Record Video dialog is open or a video
    /// records: the viewport marks the part of the view it frames.
    pub(crate) video_export_frame: Option<(u32, u32)>,
    /// How Animate draws each drill and blast blast, by its position in the
    /// run's blasts: the ground its marks lie on.
    pub(crate) schedule_animation_blasts: Vec<crate::model::schedule::animation::AnimatedBlast>,
    pub(crate) schedule_animation_horizon_h: f64,
    pub(crate) schedule_animation_enabled: bool,
    pub(crate) schedule_animation_pending: bool,
    /// Set while a block that would not cut is on screen holding an older cut.
    /// The view is then not the instant it names, and says so, for as long as
    /// that stands.
    pub(crate) schedule_animation_degraded: bool,
    pub(crate) schedule_animation_status: String,
    /// The floating 3D sequence editor's draft, while one is open.
    pub(crate) sequence_editor: Option<SequenceDraft>,
    /// What the current run says about each draft member, in draft order.
    /// Mirrored while the editor is open and empty otherwise.
    pub(crate) sequence_members: Vec<SequenceMemberView>,
    /// The run generation the mirror above was measured against, and why
    /// there is not one. The editor states this rather than picking against a
    /// run it cannot name.
    pub(crate) sequence_generation: Option<u64>,
    pub(crate) sequence_unavailable: Option<String>,
    /// The press being held in the sequence editor's dig order, while one is.
    pub(crate) sequence_list_drag: Option<SequenceListDrag>,
    /// The stroke being drawn across the sequence editor's 3D pane, while one
    /// is being drawn.
    pub(crate) sequence_paint: Option<SequencePaint>,
    /// Whether the New Loader Class / New Loader Agent dialogs are open, and
    /// their draft contents. A draft is not in the project until it is valid
    /// and committed, so cancelling one leaves nothing behind.
    pub(crate) new_loader_class_open: bool,
    pub(crate) new_loader_class_name: String,
    pub(crate) new_loader_class_rate: String,
    pub(crate) new_loader_class_kind: crate::model::schedule::MachineKind,
    pub(crate) new_loader_agent_open: bool,
    pub(crate) new_loader_agent_name: String,
    pub(crate) new_loader_agent_class: Option<crate::model::schedule::LoaderClassId>,
    /// A machine waiting on the delete confirmation, asked only when
    /// deleting it would strand Gantt work.
    pub(crate) pending_delete_agent: Option<crate::model::schedule::LoaderAgentId>,
    /// The reserve field whose Delete is being confirmed.
    pub(crate) pending_delete_field: Option<crate::model::ReserveFieldId>,
    /// The solid whose Delete is being confirmed.
    pub(crate) pending_delete_solid: Option<crate::model::SolidId>,
    /// The periods selected on the Periods step (Day 1 is 0), and the one a
    /// Shift-click extends from. A colour picked on any selected row marks
    /// them all.
    pub(crate) schedule_selected_periods: std::collections::BTreeSet<u32>,
    pub(crate) schedule_period_anchor: Option<u32>,
    /// The New Destination dialog: whether it is open, and its draft. The kind
    /// comes from the page it was opened on, so there is no kind to choose.
    pub(crate) new_destination_open: bool,
    pub(crate) new_destination_name: String,
    pub(crate) new_destination_kind: crate::model::schedule::DestinationKind,
    /// Where the Gantt is looking: see [`GanttView`].
    pub(crate) gantt: GanttView,
    /// The bar height a drag on a row's edge in the Gantt's name column is
    /// showing, until it is let go and written to the plan.
    pub(crate) gantt_bar_height_drag: Option<f32>,
    /// Downward scroll of the Charts page's rows, in points.
    pub(crate) schedule_charts_scroll: f32,
    /// How the Calendar's report export groups its rows.
    pub(crate) schedule_report_grouping: crate::ui::elements::schedule_report::ReportGrouping,
    pub(crate) schedule_calendar: ScheduleCalendarView,
    /// Whether each destination and pit reaches the roads, as the Schedule's
    /// Haulage step last found it.
    pub(crate) schedule_haul_connections: Option<crate::app::commands::haulage::HaulConnections>,
    pub(crate) survey: crate::ui::dialogs::survey::SurveyState,
    /// Every workspace's recent functions by [`MenuRow::key`], newest last.
    /// One list: a row belongs to one workspace, so each workspace's list is
    /// the rows of its own in here.
    pub(crate) recent_functions: Vec<String>,
    pub(crate) recent_functions_shown: u32,
    /// The Drill & Blast workspace's stored products, in the order the palette
    /// lays them out.
    pub(crate) delay_products: Vec<DelayProduct>,
    /// Id the next product added to that palette takes.
    pub(crate) next_delay_product_id: u64,
    /// The product a tie-in is laid with: the card standing selected in the
    /// palette. `None` only while the palette is empty.
    pub(crate) active_delay_product: Option<DelayProductId>,
    /// The hole a tie-in chain is running from. Set by the first click of a
    /// tie-in and moved to the far end of every leg confirmed after it, so a
    /// row ties in with one click per leg; cleared by Escape, by a right
    /// click, and by anything that changes what is being tied.
    pub(crate) tie_anchor: Option<DrillHoleRef>,
    /// The legs a click would lay right now, refreshed each frame from the
    /// anchor and the cursor - see `App::refresh_tie_preview`. The commit
    /// reads the same list, so what is drawn is exactly what is tied.
    pub(crate) tie_preview: Vec<TiePreviewLeg>,
    /// Where the anchor stands, for the overlay to mark it: a chain waiting
    /// for its next leg has to be visible with the pointer over nothing.
    pub(crate) tie_anchor_world: Option<DVec3>,
    /// World point under the pointer that the screen-space snap corridor ends
    /// at. The preview paints the whole corridor, not only the holes it found.
    pub(crate) tie_path_end_world: Option<DVec3>,
    /// What the active dataset's tie-in adds up to, for the product sections.
    pub(crate) blast_round: BlastRoundSummary,
    /// The dataset and revision [`Self::blast_round`] was worked out from, so
    /// a pattern is only walked again when its content has moved on.
    pub(crate) blast_round_key: Option<(u64, u64)>,
    /// Collar currently being edited by the initiation dialog.
    pub(crate) initiation_dialog: Option<InitiationDialog>,
    /// Projected initiation cards, rebuilt from all visible drill datasets
    /// each frame so the UI can keep them above scene depth.
    pub(crate) initiation_cards: Vec<InitiationCard>,
    /// Product awaiting destructive deletion confirmation: (id, row label).
    pub(crate) pending_delete_delay_product: Option<(DelayProductId, String)>,
    /// The charge products and loading rules. Configuration rather than
    /// project data, like the delay palette.
    pub(crate) blast_library: crate::model::blast::BlastLibrary,
    /// Name of the rule the Charge Holes tool loads with. Falls back to the
    /// first rule whenever it names none.
    pub(crate) active_charge_rule: Option<String>,
    pub(crate) charge_product_dialog: Option<ChargeProductDialog>,
    pub(crate) charge_rule_dialog: Option<ChargeRuleDialog>,
    /// Library entry awaiting deletion confirmation.
    pub(crate) pending_delete_blast_item: Option<BlastLibraryItem>,
    /// Which reviews of the fired pattern are showing, and the timeline's playhead.
    pub(crate) blast_review: BlastReview,
    /// The active dataset read back - see `App::refresh_blast_round`.
    pub(crate) blast_analysis: Option<std::sync::Arc<crate::model::blast::BlastAnalysis>>,
    /// Contours of equal time projected to the window, refreshed each frame
    /// while they are showing.
    pub(crate) blast_contours_px: Vec<ProjectedContour>,
    /// The hole under the pointer, for the hole card.
    pub(crate) blast_hover: Option<BlastHover>,
    /// Every collar of the active dataset in window pixels, refreshed each
    /// frame while a review is showing; `None` for one off screen.
    pub(crate) blast_collars_px: Vec<Option<(f32, f32)>>,
    /// Window pixels one world unit spans at the pattern, for sizing the
    /// timeline's marks against the collars they sit on.
    pub(crate) blast_px_per_world: f32,
    /// Whether the palette's New Product dialog is open.
    pub(crate) new_delay_product_open: bool,
    /// What that dialog has been filled in with so far.
    pub(crate) new_delay_product_delay_ms: u32,
    pub(crate) new_delay_product_name: String,
    pub(crate) new_delay_product_color: egui::Color32,
    pub(crate) show_import: bool,
    pub(crate) show_export: bool,
    /// Whether the About dialog is open.
    pub(crate) show_about: bool,
    /// What filetype should be selected in the import/export menu
    pub(crate) data_menu: DataMenu,
    pub(crate) import_source_menu: DataMenu,
    pub(crate) import_source_paths: Vec<PathBuf>,
    pub(crate) import_csv_preview: Option<CsvPreview>,
    pub(crate) import_quality_preview: Option<crate::model::formats::csv_quality_points::QualityPreview>,
    pub(crate) import_csv_error: Option<String>,
    pub(crate) import_drill_csv: Vec<(CsvDrillFileMapping, CsvDrillPreview)>,
    pub(crate) export_dxf_layer: bool,
    /// Runtime id of the open project selected for whole-project export.
    pub(crate) export_project: Option<u32>,
    pub(crate) export_layer: Option<LayerId>,
    pub(crate) export_triangulation: Option<TriangulationId>,
    pub(crate) export_block_model: Option<BlockModelId>,
    pub(crate) export_drill_hole: Option<DrillHoleId>,
    /// What the whole-project OMF export writes.
    pub(crate) export_omf: OmfExportSelection,
}

/// One section of the OMF export checklist: the whole kind, or named items of
/// it.
///
/// A section starts whole, which is why its items' own boxes are disabled
/// while it stands ticked - they would have nothing left to decide. Unticking
/// it hands the choice back to them, and their earlier ticks are still here.
#[derive(Clone, Debug)]
pub(crate) struct OmfExportSection<Id> {
    /// Take everything in this section, whatever `items` holds.
    pub(crate) all: bool,
    pub(crate) items: HashSet<Id>,
}

/// Written out rather than derived: a derived `PartialEq` would only bound
/// `Id: PartialEq`, which is not enough to compare the `HashSet`.
impl<Id: Eq + std::hash::Hash> PartialEq for OmfExportSection<Id> {
    fn eq(&self, other: &Self) -> bool {
        self.all == other.all && self.items == other.items
    }
}

impl<Id> Default for OmfExportSection<Id> {
    fn default() -> Self {
        Self { all: true, items: HashSet::new() }
    }
}

impl<Id: Copy + Eq + std::hash::Hash> OmfExportSection<Id> {
    /// Whether this section writes `id`.
    pub(crate) fn includes(&self, id: Id) -> bool {
        self.all || self.items.contains(&id)
    }

    /// Tick or untick the section as a whole, taking its items with it.
    pub(crate) fn set_all(&mut self, ticked: bool) {
        self.all = ticked;
        self.items.clear();
    }

    /// Tick or untick one item, keeping the heading in step: unticking an item
    /// unticks the heading and leaves the item's neighbours as they were, and
    /// ticking the last missing one makes the section whole again.
    ///
    /// `every` is the section's full contents, needed because `all` stands for
    /// the section rather than for a list of what is in it.
    pub(crate) fn set_item(&mut self, id: Id, ticked: bool, every: &[Id]) {
        if self.all {
            // The section stood whole: spell out what that covered before
            // taking this one out of it.
            self.items = every.iter().copied().collect();
            self.all = false;
        }
        if ticked {
            self.items.insert(id);
        } else {
            self.items.remove(&id);
        }
        if !every.is_empty() && every.iter().all(|id| self.items.contains(id)) {
            self.all = true;
            self.items.clear();
        }
    }

    /// Whether the section writes nothing at all.
    pub(crate) fn is_empty(&self) -> bool {
        !self.all && self.items.is_empty()
    }
}

/// What a whole-project OMF export writes, one section of the data explorer's
/// tree at a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OmfExportSelection {
    pub(crate) designs: OmfExportSection<LayerId>,
    pub(crate) triangulations: OmfExportSection<TriangulationId>,
    pub(crate) rasters: OmfExportSection<RasterTextureId>,
    pub(crate) point_clouds: OmfExportSection<PointCloudId>,
    pub(crate) block_models: OmfExportSection<BlockModelId>,
    pub(crate) prismoid_grids: OmfExportSection<PrismoidGridId>,
    pub(crate) drill_holes: OmfExportSection<crate::model::drill_hole::DrillHoleId>,
}

impl OmfExportSelection {
    /// Whether every section is empty, leaving nothing to export.
    pub(crate) fn is_empty(&self) -> bool {
        self.designs.is_empty()
            && self.triangulations.is_empty()
            && self.rasters.is_empty()
            && self.point_clouds.is_empty()
            && self.block_models.is_empty()
            && self.prismoid_grids.is_empty()
            && self.drill_holes.is_empty()
    }
}

/// Why the canvas may not edit an object ([`EditorState::canvas_refusal`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CanvasRefusal {
    Gone,
    LayerLocked,
    Locked,
    Hidden,
}

impl EditorState {
    /// Pit Design is drawing the string of a new pit, rather than editing
    /// one in its panel.
    pub(crate) fn pit_drawing(&self) -> bool {
        self.active_tool == ActiveTool::PitDesign && self.pit_design.as_ref().is_none_or(|draft| draft.object_id().is_none())
    }

    /// A closed string is being drawn: a polyline, or a pit's toe or crest.
    pub(crate) fn draws_closed_stroke(&self) -> bool {
        self.active_tool == ActiveTool::MakePoly || self.pit_drawing()
    }

    /// The cursor sits on the first vertex of the polyline being drawn, so a
    /// click there closes it.
    pub(crate) fn poly_close_hovered(&self) -> bool {
        self.draws_closed_stroke()
            && !self.poly_finish_dialog
            && self.pending_stroke.len() >= 2
            // Carrying on or redrawing a string, the first vertex is the
            // string's own, not a place to close.
            && string_rework_live(self).is_none()
            && self
                .pending_stroke
                .first()
                .zip(self.cursor_world)
                .is_some_and(|(first, cursor)| (*first - cursor).length_squared() <= 1.0e-16)
    }

    pub(crate) fn overlay_follows_cursor(&self) -> bool {
        !self.pending_stroke.is_empty() || self.measurement_start.is_some() || !self.batter_angle_points.is_empty() || self.circle_draft.is_some()
    }

    /// Whether the viewport shows the haul network: its roads, node pins and
    /// route check belong to the Haulage steps and Animate, which draws what
    /// travels on them, and nowhere else.
    pub(crate) fn shows_haul_network(&self) -> bool {
        self.is_setup_group(SetupGroup::Haulage) || self.is_schedule_animation()
    }

    /// Whether the Road Network step - the road network over the viewport,
    /// where roads are drawn and joined - is showing.
    pub(crate) fn is_haulage_page(&self) -> bool {
        self.is_setup_group(SetupGroup::Haulage) && self.haulage_setup_step == HaulageStep::Network
    }

    /// Open the Calendar on `address`: its group unfolded, the cell selected
    /// and scrolled into view.
    pub(crate) fn open_calendar_cell(&mut self, address: CalendarCellAddress) {
        self.planning_view = PlanningView::Calendar;
        self.schedule_calendar.collapsed.remove(&address.owner);
        self.schedule_calendar.selection = Some(CalendarSelection { anchor: address, focus: address });
        self.schedule_calendar.draft = None;
        self.schedule_calendar.reveal = Some(address);
    }

    /// Open the step that repairs a Schedule Setup step. What the Road
    /// Access step reports is a truck class's, and is repaired in Haulage's
    /// Truck Classes.
    pub(crate) fn open_schedule_step(&mut self, step: ScheduleStep) {
        if step == ScheduleStep::Haulage {
            self.open_haulage_step(HaulageStep::TruckClasses);
        } else {
            self.planning_view = PlanningView::Setup;
            self.setup_group = SetupGroup::Schedule;
            self.schedule_setup_step = step;
        }
    }

    /// Put down whatever road edit is in progress. A road is drawn over the
    /// Road Network's viewport, so leaving it must not leave the next click
    /// in another workspace placing road points.
    pub(crate) fn cancel_haul_edit(&mut self) {
        self.haul_draw = false;
        self.haul_points.clear();
        self.haul_cursor = None;
        self.haul_drag = None;
        self.haul_link_pick = false;
        self.haul_link_points.clear();
        self.haul_route = None;
    }

    /// Placing a road point or dragging one: the cursor snaps as a drawing
    /// tool's does.
    pub(crate) fn haul_placing(&self) -> bool {
        self.haul_draw || self.haul_drag.is_some_and(|drag| drag.pos.is_some())
    }

    /// Whether a snap mode is up. The section snaps as the plan does: its
    /// targets are the ones inside the slab, and off them the cursor falls
    /// back to the section plane like any unsnapped pick.
    /// Whether the cursor modes are held at Regular: while Pit Design is up,
    /// which draws its strings level at their RL.
    pub(crate) fn cursor_modes_held(&self) -> bool {
        self.active_tool == ActiveTool::PitDesign
    }

    pub(crate) fn snapping_active(&self) -> bool {
        self.cursor_mode.snaps()
    }

    /// Whether Measure Distance reads the segment under the cursor: in
    /// Geology, until its first point is set.
    pub(crate) fn reads_segment_hover(&self) -> bool {
        self.active_tool == ActiveTool::MeasureDistance && self.measurement_start.is_none() && self.active_workspace == Workspace::Geology
    }

    pub(crate) fn view_mode_owns_canvas_click(&self) -> bool {
        self.fly_mode_enabled || (self.slice_mode_enabled && self.active_tool.section_refuses(self.active_workspace))
    }

    /// Dialogs that take Enter as their confirm shortcut.
    ///
    /// The GUI only reports a key press as consumed when a text field holds
    /// focus, so without asking here the viewport tools would act on the same
    /// press before the dialog is drawn. Keep this in step with the dialogs
    /// that call [`crate::ui::widgets::menu::dialog_confirmed`].
    pub(crate) fn dialog_owns_confirm_key(&self) -> bool {
        if self.viewport_pick_in_progress() {
            return false;
        }
        self.poly_finish_dialog || self.dialog_owns_both_keys()
    }

    /// Dialogs that take Escape as their cancel shortcut. The startup splash
    /// is absent on purpose: nothing in the tool chain reacts to Escape while
    /// it is up, so its own handler is enough.
    ///
    /// The "Edit Object" dialog is here but not in
    /// [`Self::dialog_owns_confirm_key`]: Escape must close it rather than
    /// run the viewport tool-cancel chain and drop the user out of slice
    /// view, while Enter belongs to the cell being edited, which commits on it.
    /// Modelling Settings likewise: Escape closes it, and it has no use for
    /// Enter beyond its fields.
    pub(crate) fn dialog_owns_cancel_key(&self) -> bool {
        if self.viewport_pick_in_progress() {
            return false;
        }
        self.object_edit_dialog.is_some() || self.modelling_settings_open || self.poly_finish_dialog || self.dialog_owns_both_keys()
    }

    /// A dialog is parked waiting on a click in the 3D viewport. Escape belongs
    /// to the pick (it returns to the dialog), and Enter means nothing.
    fn viewport_pick_in_progress(&self) -> bool {
        self.triangulation_pick_target.is_some()
            || self.optimization.start_pick.is_some()
            || self.drill_pattern_awaiting_shape_pick
            || self.canvas_context_menu_open
            || self.text_editing_enabled
    }

    /// Whether a drill hole correction dialog is open: rename, shift names,
    /// move a boundary, insert or delete. While one is, the log offers no
    /// other, as each takes Enter and Escape and an edit by one closes the rest.
    pub(crate) fn correction_dialog_open(&self) -> bool {
        self.seam_rename_dialog.is_some()
            || self.name_shift_dialog.is_some()
            || self.boundary_move_dialog.is_some()
            || self.interval_insert_dialog.is_some()
            || self.interval_delete_dialog.is_some()
    }

    /// The common case: a dialog that confirms on Enter and cancels on Escape.
    fn dialog_owns_both_keys(&self) -> bool {
        self.alerts.is_showing()
            || self.selection_pick.is_some()
            || self.copy_cuts_dialog.is_some()
            || self.grid_dialog.is_some()
            || self.exit_confirm_open
            || self.replace_project_confirm_open
            || self.lossy_save_confirm_open
            || self.read_only_save_prompt.is_some()
            || self.delete_confirm_open
            || self.pending_delete_layer.is_some()
            || self.pending_delete_item.is_some()
            || self.pending_delete_rows.is_some()
            || self.pending_delete_delay_product.is_some()
            || self.pending_close_project.is_some()
            || self.pending_discard_project.is_some()
            || self.pending_discard_layer.is_some()
            || self.show_about
            || self.show_import
            || self.show_export
            || self.drill_hole_color_dialog.is_some()
            || self.reference_points_dialog.is_some()
            || self.reference_surface_dialog.is_some()
            || self.thickness_points_dialog.is_some()
            || self.seam_surface_dialog.is_some()
            || self.tri_cut_to_open
            || self.drill_pattern_open
            || self.move_to_layer_dialog.is_some()
            || self.move_to_axis_dialog.is_some()
            || self.insert_point_at_elevation_dialog.is_some()
            || self.thin_strings_dialog.is_some()
            || self.insert_point_at_spacing_dialog.is_some()
            || self.smooth_strings_dialog.is_some()
            || self.new_layer_dialog_open
            || self.survey.definitions_open
            || self.survey.transform_open
            || self.new_delay_product_open
            || self.initiation_dialog.is_some()
            || self.renaming_item.is_some()
            || self.seam_rename_dialog.is_some()
            || self.name_shift_dialog.is_some()
            || self.boundary_move_dialog.is_some()
            || self.interval_insert_dialog.is_some()
            || self.interval_delete_dialog.is_some()
            || self.haul_promote.is_some()
            || self.tri_create_open
            || self.tri_create_failure.is_some()
            || self.tri_cut_poly_open
            || self.tri_prismoid_qualities_open
            || self.tri_prismoid_surface_open
            || self.tri_prismoid_difference_open
            || self.hole_misfit_dialog.is_some()
            || self.tri_prismoid_mask_open
            || self.tri_prismoid_trim_open
            || self.tri_cut_z_open
            || self.tri_cut_surface_open
            || self.tri_solid_open
            || self.tri_prismoid_open
            || self.tri_strata_open
            || self.tri_cut_pitshell_open
            || self.tri_include_solid_open
            || self.tri_join_open
            || self.tri_contour_open
            || self.tri_smooth_open
            || self.tri_clean_open
            || self.tri_difference_open
            || self.tri_merge_open
            || self.point_cloud_tin_open
            || self.point_cloud_join_open
            || self.point_cloud_classify_open
            || self.block_model_create_open
            || self.ore_triangulation_open
            || self.regular_block_model_open
            || self.tri_prismoid_block_open
            || self.optimization.dialog_open()
            || {
                #[cfg(target_arch = "wasm32")]
                {
                    self.naming_browser_project.is_some()
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    false
                }
            }
    }

    /// Open the palette's New Product dialog on a blank entry.
    ///
    /// The last one entered is not kept: a product is added once and the next
    /// one is a different delay, so the dialog starts where the built-ins do
    /// rather than on whatever was typed last.
    pub(crate) fn begin_new_delay_product(&mut self) {
        self.new_delay_product_delay_ms = 0;
        self.new_delay_product_name.clear();
        self.new_delay_product_color = NEW_DELAY_PRODUCT_COLOR;
        self.new_delay_product_open = true;
    }

    /// Open a fresh pattern session while retaining the user's useful numeric
    /// defaults from the previous run.
    pub(crate) fn begin_drill_pattern(&mut self) {
        self.drill_pattern_boundary_id = None;
        self.drill_pattern_boundary_name.clear();
        self.drill_pattern_preview_collars.clear();
        self.drill_pattern_preview_depth = self.drill_pattern_depth;
        self.drill_pattern_preview_diameter = self.drill_pattern_diameter_mm / 1_000.0;
        self.drill_pattern_preview_error = None;
        self.drill_pattern_preview_key = None;
        self.drill_pattern_awaiting_shape_pick = false;
        // The dialog owns the tool highlight while it is open, so start it clear
        // rather than inheriting whatever the previous tool left standing.
        self.tool_highlight_id = None;
        if self.drill_pattern_name.trim().is_empty() {
            self.drill_pattern_name = tr!("state-drill-pattern");
        }
        self.drill_pattern_open = true;
    }

    pub(crate) fn close_drill_pattern(&mut self) {
        self.drill_pattern_open = false;
        self.drill_pattern_awaiting_shape_pick = false;
        self.drill_pattern_boundary_id = None;
        self.drill_pattern_boundary_name.clear();
        self.drill_pattern_preview_collars.clear();
        self.drill_pattern_preview_depth = self.drill_pattern_depth;
        self.drill_pattern_preview_diameter = self.drill_pattern_diameter_mm / 1_000.0;
        self.drill_pattern_preview_error = None;
        self.drill_pattern_preview_key = None;
        self.viewport_pick_hover_label = None;
        self.tool_highlight_id = None;
    }

    pub(crate) fn update_contour_layer_name_from_surface(&mut self, surface_name: &str) {
        if !self.tri_contour_layer_name_auto {
            return;
        }
        let stem = std::path::Path::new(surface_name)
            .file_stem()
            .and_then(|value| value.to_str())
            .filter(|value| !value.trim().is_empty())
            .map(str::trim)
            .map(str::to_owned)
            .unwrap_or_else(|| tr!("tri-type-open-surface"));
        self.tri_contour_layer_name_input = tr!("state-stem-contours", stem = stem.to_string());
    }

    /// Drop every string ring.
    pub(crate) fn clear_string_rings(&mut self) {
        self.string_rings.clear();
        self.string_rings_screen_px.clear();
        self.string_ring_cache.forget();
        self.canvas_context_menu_ring = None;
    }

    /// Bring the rings into line with `document`, the scene the canvas
    /// shows, once a frame before they are drawn: the one place every edit
    /// of a ringed string reaches, whichever tool made it. A string edited
    /// since its rings were last checked has them carried across the edit
    /// ([`carry_rings_across_edit`]); one hidden or locked since has them
    /// drawn or offered accordingly. Cheap when nothing changed: one look
    /// per ringed string, nothing allocated. Returns whether anything drawn
    /// changed.
    pub(crate) fn settle_string_rings(&mut self, document: &crate::model::Document) -> bool {
        let cache = &mut self.string_ring_cache;
        if self.string_rings.is_empty() {
            let had = !cache.strings.is_empty() || !cache.paint_px.is_empty() || !self.string_rings_screen_px.is_empty();
            cache.forget();
            self.string_rings_screen_px.clear();
            return had;
        }
        let (hidden, frozen) = (&self.hidden_handles, &self.frozen_handles);
        let shown = |id: ObjectId| document.get_object(id).is_some() && !hidden.contains(&SceneEntityId::Object(id));
        let locked = |id: ObjectId| frozen.contains(&SceneEntityId::Object(id));
        if self.string_rings_screen_px.len() != self.string_rings.len() {
            // New rings, made against what the project holds now.
            let mut ids: Vec<ObjectId> = self.string_rings.iter().flat_map(StringRing::join_strings).collect();
            ids.sort_unstable_by_key(|id| id.0);
            ids.dedup();
            cache.strings = ids
                .into_iter()
                .map(|id| RingedString {
                    id,
                    revision: document.object_revision(id),
                    verts: document.get_object(id).map(|_| polyline_in(document, id).0.to_vec()),
                    shown: shown(id),
                    locked: locked(id),
                })
                .collect();
            self.string_rings_screen_px.clear();
            self.string_rings_screen_px.resize(self.string_rings.len(), None);
            cache.view_key = None;
            return true;
        }
        let mut changed = false;
        let mut index = 0;
        while index < cache.strings.len() {
            let string = &mut cache.strings[index];
            index += 1;
            let id = string.id;
            if (shown(id), locked(id)) != (string.shown, string.locked) {
                (string.shown, string.locked) = (shown(id), locked(id));
                changed = true;
            }
            // A string out of the scene (hidden, its layer unloaded, or
            // deleted) is looked at again when it comes back.
            if document.get_object(id).is_none() || document.object_revision(id) == string.revision {
                continue;
            }
            string.revision = document.object_revision(id);
            let (new, closed) = polyline_in(document, id);
            let Some(old) = string.verts.replace(new.to_vec()).filter(|old| old.as_slice() != new) else {
                continue;
            };
            carry_rings_across_edit(
                &mut self.string_rings,
                &mut self.string_rings_screen_px,
                &mut self.canvas_context_menu_ring,
                id,
                &old,
                new,
                closed,
            );
            changed = true;
        }
        if changed {
            cache.view_key = None;
        }
        changed
    }

    /// Project the rings for the view `view_key` names, once per view: each
    /// ring's slot through `project` (window px, `None` outside the section),
    /// `None` too when one of its strings is hidden or it lands outside
    /// `bounds` (left, top, right, bottom); then the painted rings, one per
    /// cell `2 * ring_px` across, at most [`MAX_PAINTED_STRING_RINGS`].
    pub(crate) fn project_string_rings(&mut self, view_key: u64, ring_px: f32, bounds: [f32; 4], project: impl Fn(DVec3) -> Option<(f32, f32)>) {
        let cache = &mut self.string_ring_cache;
        if cache.view_key == Some(view_key) && self.string_rings_screen_px.len() == self.string_rings.len() {
            return;
        }
        cache.view_key = Some(view_key);
        let [left, top, right, bottom] = bounds;
        self.string_rings_screen_px.resize(self.string_rings.len(), None);
        for (slot, ring) in self.string_rings_screen_px.iter_mut().zip(&self.string_rings) {
            *slot = cache
                .ring_shown(ring)
                .then(|| project(ring.at))
                .flatten()
                .filter(|&(x, y)| (left..=right).contains(&x) && (top..=bottom).contains(&y));
        }
        cache.paint_px.clear();
        cache.cells.clear();
        let cell = (2.0 * ring_px).max(1.0);
        for &(x, y) in self.string_rings_screen_px.iter().flatten() {
            if cache.paint_px.len() >= MAX_PAINTED_STRING_RINGS {
                break;
            }
            if cache.cells.insert(((x / cell).floor() as i32, (y / cell).floor() as i32)) {
                cache.paint_px.push((x, y));
            }
        }
    }

    /// Ring `index` is drawn: every string it names is shown.
    pub(crate) fn string_ring_shown(&self, index: usize) -> bool {
        self.string_rings.get(index).is_some_and(|ring| self.string_ring_cache.ring_shown(ring))
    }

    /// Ring `index` may be joined at halfway from the canvas: a crossing
    /// close enough in height, drawn, and no string meeting there locked.
    pub(crate) fn string_ring_joinable(&self, index: usize) -> bool {
        self.string_rings
            .get(index)
            .is_some_and(|ring| ring.joinable() && self.string_ring_shown(index) && ring.join_strings().into_iter().all(|id| self.ringed_string_editable(id)))
    }

    /// The ring menu may offer rows that edit ringed string `id`: it is
    /// shown and not locked, as the last frame found it.
    pub(crate) fn ringed_string_editable(&self, id: ObjectId) -> bool {
        self.string_ring_cache.string(id).is_some_and(|string| string.shown && !string.locked)
    }

    /// Whether the canvas may edit object `id` of `document`, the active
    /// project's: it is there, shown, and not locked, which is what picking
    /// asks of anything it hands a tool.
    pub(crate) fn canvas_edits_object(&self, document: &crate::model::Document, id: ObjectId) -> bool {
        self.canvas_refusal(document, id).is_none()
    }

    /// Why the canvas may not edit object `id` of `document`, or None when
    /// it may. A layer lock is told first: it is mirrored onto the objects.
    pub(crate) fn canvas_refusal(&self, document: &crate::model::Document, id: ObjectId) -> Option<CanvasRefusal> {
        let handle = SceneEntityId::Object(id);
        let Some(object) = document.get_object(id) else {
            return Some(CanvasRefusal::Gone);
        };
        if self.locked_layers.contains(&object.layer()) {
            return Some(CanvasRefusal::LayerLocked);
        }
        if self.frozen_handles.contains(&handle) {
            return Some(CanvasRefusal::Locked);
        }
        let shown = document.layer(object.layer()).is_some_and(crate::model::Layer::is_visible) && !document.is_object_hidden(id) && !self.hidden_handles.contains(&handle);
        (!shown).then_some(CanvasRefusal::Hidden)
    }

    /// The index of the ring drawn nearest `px` (physical px) within
    /// `radius_px`, if any.
    pub(crate) fn string_ring_near(&self, px: (f32, f32), radius_px: f32) -> Option<usize> {
        nearest_ring_within(&self.string_rings_screen_px, px, radius_px).filter(|&index| index < self.string_rings.len())
    }

    /// After a vertex of a string that is `closed` or open was deleted: the
    /// rings are carried across the deletion as [`carry_rings_across_edit`]
    /// does, so a ring on a segment the deletion removed goes too; a string
    /// the cache does not hold falls back to [`forget_deleted_vertex`]. The
    /// cache drops the vertex too, so the next frame finds the string as the
    /// rings now describe it and does not carry them a second time.
    pub(crate) fn forget_deleted_ring_vertex_of(&mut self, id: ObjectId, vertex: usize, closed: bool) {
        match self.string_ring_cache.string_mut(id).and_then(|string| string.verts.as_mut()) {
            Some(verts) if vertex < verts.len() => {
                let old = verts.clone();
                verts.remove(vertex);
                carry_rings_across_edit(
                    &mut self.string_rings,
                    &mut self.string_rings_screen_px,
                    &mut self.canvas_context_menu_ring,
                    id,
                    &old,
                    verts,
                    closed,
                );
            }
            _ => forget_deleted_vertex(&mut self.string_rings, &mut self.string_rings_screen_px, id, vertex),
        }
        self.string_ring_cache.view_key = None;
        self.canvas_context_menu_ring = None;
    }

    /// Clear every project/object-owned interaction session in one lifecycle
    /// transition. Numeric tool preferences remain intact, but no source id,
    /// preview geometry, projected handle, or modal draft can refer to the
    /// project that was just left.
    pub(crate) fn clear_project_transients(&mut self) {
        self.selected_blast = None;
        self.selected_dig_blocks.clear();
        self.dig_outlines.clear();
        self.dig_outlines_key = None;
        self.dig_outlines_parked = None;
        self.dig_excluded_flitches.clear();
        self.blasting_outlines.clear();
        self.blast_labels.clear();
        self.blasting_outlines_key = None;
        self.blasting_bench_key = None;
        self.blasting_framed_key = None;
        self.haulage_framed_key = None;
        self.selected_handles.clear();
        self.selected_drill_holes.clear();
        self.selected_tie_ins.clear();
        self.inspected_hole = None;
        self.borehole_log_strat_field.clear();
        self.borehole_log_curves.clear();
        self.strat_checks.clear();
        self.borehole_inspector_locked = false;
        self.hidden_handles.clear();
        self.frozen_handles.clear();
        self.explicitly_frozen.clear();
        self.page_unlocked.clear();
        self.pick_frozen.clear();
        self.snap_frozen.clear();
        self.orbit_frozen.clear();
        self.locked_layers.clear();
        self.locked_rasters.clear();
        self.translucent_handles.clear();
        self.active_layer = None;
        self.active_drill_hole = None;
        self.close_drill_pattern();
        self.end_tie_chain();
        self.initiation_dialog = None;
        self.initiation_cards.clear();
        self.active_tool = ActiveTool::None;
        #[cfg(target_arch = "wasm32")]
        {
            self.naming_browser_project = None;
        }
        self.new_layer_dialog_open = false;
        self.renaming_item = None;
        self.pending_delete_layer = None;
        self.pending_delete_item = None;
        self.pending_delete_delay_product = None;
        self.pending_discard_layer = None;
        self.selection_box_start_px = None;
        self.selection_box_current_px = None;
        self.drape_phase = DrapePhase::Designs;
        self.drape_object_ids.clear();
        self.pending_stroke.clear();
        self.copy_along = None;
        self.string_rework = None;
        self.vertex_edit_run = None;
        self.haul_draw = false;
        self.haul_points.clear();
        self.haul_route = None;
        self.haul_block_cache_key = None;
        self.haul_issues.clear();
        self.haul_blocks.clear();
        self.haul_cursor = None;
        self.haul_drag = None;
        self.haul_menu_point = None;
        self.haul_menu_bend = None;
        self.haul_delete_node = None;
        self.haul_promote = None;
        self.haul_selected_blocks.clear();
        self.haul_link_pick = false;
        self.haul_link_points.clear();
        self.haul_hidden = SolidsVisibility::default();
        self.sequence_hidden = SolidsVisibility::default();
        self.haul_navigation_selection.clear();
        self.haul_pins.clear();
        self.circle_draft = None;
        self.poly_finish_dialog = false;
        self.poly_finish_dialog_px = None;
        self.canvas_context_menu_open = false;
        self.canvas_context_menu_px = None;
        self.canvas_context_menu_hole = None;
        self.canvas_context_menu_ground = None;
        self.design_line_weight_input = None;
        self.move_to_layer_dialog = None;
        self.move_to_axis_dialog = None;
        self.insert_point_at_elevation_dialog = None;
        self.thin_strings_dialog = None;
        self.insert_point_at_spacing_dialog = None;
        self.smooth_strings_dialog = None;
        self.pit_design = None;
        self.object_edit_dialog = None;
        self.measurement_start = None;
        self.measurement_end = None;
        self.measure_segment_hover = None;
        self.batter_angle_points.clear();
        self.text_editing_enabled = false;
        self.editing_labels_id = None;
        self.pending_text.clear();
        self.text_edit_dialog_px = None;
        self.text_edit_position_frames = 0;
        self.text_edit_focus_requested = false;
        self.text_edit_created = false;
        self.slice_pending_start = None;
        self.slice_preview_navigation.reset();

        // Schedule setup selections and drafts name ids of the project that
        // is going away, and the Gantt is looking at its timeline.
        self.schedule_selected_class = None;
        self.schedule_selected_agent = None;
        self.schedule_class_draft = None;
        self.schedule_agent_draft = None;
        self.schedule_name_draft = None;
        self.schedule_selected_destination = None;
        self.schedule_destination_draft = None;
        self.schedule_selected_truck_class = None;
        self.schedule_truck_class_draft = None;
        self.schedule_selected_truck_rule = None;
        self.schedule_truck_rule_draft = None;
        self.schedule_selected_cashflow_rule = None;
        self.schedule_cashflow_draft = None;
        self.schedule_selected_lot = None;
        self.schedule_lot_draft = None;
        self.schedule_selected_delay = None;
        self.schedule_delay_draft = None;
        self.schedule_selected_rule = None;
        self.schedule_rule_draft = None;
        self.schedule_condition_draft = None;
        self.schedule_source_expanded.clear();
        self.schedule_routing_sources = Default::default();
        self.schedule_category_values = Default::default();
        self.new_destination_open = false;
        self.new_destination_name.clear();
        self.schedule_selected_bars.clear();
        self.schedule_selected_member = None;
        self.bar_name_dialog = None;
        self.reclaim_bar_dialog = None;
        self.bar_window_dialog = None;
        self.blast_window_dialog = None;
        self.blast_bar_dialog = None;
        self.gantt_drag = None;
        self.schedule_bar_reports.clear();
        self.schedule_result = None;
        self.schedule_run_status.clear();
        self.schedule_run_details.clear();
        self.schedule_run_stale = false;
        self.schedule_run_working = false;
        self.schedule_run_improving = false;
        self.schedule_run_improve = false;
        self.improve_progress = None;
        self.schedule_run_repair = None;
        self.close_sequence_editor();
        self.new_loader_class_open = false;
        self.new_loader_class_name.clear();
        self.new_loader_class_rate.clear();
        self.new_loader_agent_open = false;
        self.new_loader_agent_class = None;
        self.pending_delete_agent = None;
        self.pending_delete_field = None;
        self.pending_delete_solid = None;
        self.schedule_selected_periods.clear();
        self.schedule_period_anchor = None;
        self.new_loader_agent_name.clear();
        self.gantt = GanttView::default();
        self.schedule_calendar = ScheduleCalendarView::default();

        self.offset_dialog_open = false;
        self.offset_target_id = None;
        self.offset_target_ids.clear();
        self.offset_awaiting_side_pick = false;
        self.offset_project_to_rl = None;
        self.offset_preview_world.clear();
        self.offset_preview_screen_px.clear();
        self.offset_preview_ranges.clear();

        self.relimit_dialog_open = false;
        self.relimit_source_id = None;
        self.relimit_awaiting_source_pick = false;
        self.relimit_waiting_for_pick = false;
        self.relimit_confirming_end = false;
        self.relimit_second_id = None;
        self.relimit_candidates.clear();
        self.relimit_intersection_3d = None;
        self.relimit_preview_from_px = None;
        self.relimit_preview_to_px = None;
        self.relimit_resize_end_px = None;

        self.fuse_segments.clear();
        self.fuse_awaiting_endpoint = None;
        self.fuse_endpoint_markers.clear();
        self.fuse_chain_tail = None;
        self.fuse_close_marker = None;
        self.split_poly_id = None;
        self.split_selected_verts = [None, None];
        self.split_poly_verts_screen_px.clear();

        self.chamfer_poly_id = None;
        self.chamfer_corner_index = None;
        self.chamfer_preview_screen_px.clear();
        self.chamfer_hover_corner_px = None;
        self.tool_hover_vertex_px = None;
        self.tool_hover_vertex_world = None;
        self.fill_segment_preview.clear();
        self.split_crossings_target = None;
        self.removable_piece.clear();
        self.chamfer_gizmo_corner_px = None;
        self.chamfer_gizmo_bisector_px = None;
        self.chamfer_gizmo_handle_px = None;
        self.chamfer_gizmo_hovered = false;
        self.chamfer_gizmo_edge_screen_dir = None;
        self.chamfer_gizmo_drag_start_px = None;

        self.move_vertex_target = None;
        self.move_gizmo = MoveGizmoScreen::default();
        self.move_gizmo_hovered_axis = None;
        self.move_gizmo_hovered_plane = None;
        self.gizmo_drag_axis_index = None;
        self.gizmo_drag_plane_index = None;
        self.move_panel_delta = [0.0; 3];
        self.move_panel_last_preview = [0.0; 3];
        self.rotate_gizmo = RotateGizmoScreen::default();
        self.rotate_gizmo_azimuth = None;
        self.rotate_gizmo_hovered_ring = None;
        self.rotate_gizmo_drag_ring = None;
        self.rotate_panel_azimuth = 0.0;
        self.rotate_panel_dip = -90.0;
        self.rotate_panel_mixed = false;
        self.rotate_panel_last_preview = [0.0, -90.0];
        self.rotate_preview_active = false;
        self.tool_highlight_id = None;

        self.bezier_poly_id = None;
        self.bezier_poly_closed = false;
        self.bezier_selected_verts = [None, None];
        self.bezier_replace_longer = false;
        self.bezier_poly_verts_screen_px.clear();
        self.bezier_cp1_screen_px = None;
        self.bezier_cp2_screen_px = None;
        self.bezier_span_screen_px.clear();
        self.bezier_preview_screen_px.clear();
        self.bezier_dragging_cp = None;
        self.bezier_hover_cp = None;
        self.bezier_dialog_open = false;

        self.tri_hover_handles.clear();
        self.tri_selected_object_ids.clear();
        self.tri_selected_layer_ids.clear();
        self.tri_create_failure = None;
        self.tri_create_diagnostic_markers_screen_px.clear();
        self.tri_create_diagnostic_segments_screen_px.clear();
        self.clear_string_rings();
        self.string_numbers.clear();
        self.triangulation_pick_target = None;
        self.selection_pick = None;
        self.viewport_pick_hover_label = None;
        self.tri_cut_poly_open = false;
        self.tri_cut_poly_object_id = None;
        self.tri_cut_poly_object_name.clear();
        self.tri_prismoid_mask_open = false;
        self.tri_prismoid_mask_object_id = None;
        self.tri_prismoid_trim_open = false;
        self.tri_prismoid_trim_grids.clear();
        self.tri_prismoid_trim_topology = None;
        self.tri_prismoid_qualities_open = false;
        self.tri_prismoid_surface_open = false;
        self.tri_prismoid_surface_grid = None;
        self.tri_prismoid_difference_open = false;
        self.tri_prismoid_difference_grid = None;
        self.tri_prismoid_difference_other = None;
        self.tri_prismoid_block_open = false;
        self.tri_prismoid_block_grids.clear();
        self.regular_block_model_open = false;
        self.regular_block_model_grids.clear();
        // Snapshotted object ids, and a hold on the selection while it is up:
        // neither can outlive the project they were taken from.
        self.reference_points_dialog = None;
        self.reference_surface_dialog = None;
        self.thickness_points_dialog = None;
        self.thickness_table = None;
        self.hole_misfit_dialog = None;
        self.hole_misfit_table = None;
        self.seam_surface_dialog = None;
        self.tri_cut_to_open = false;
        self.tri_smooth_open = false;
        self.tri_clean_open = false;
        self.tri_difference_open = false;
        self.tri_merge_open = false;
        self.tri_cut_to_seam = [None; 2];
        self.seam_table = None;
        self.seam_rename_dialog = None;
        self.name_shift_dialog = None;
        self.boundary_move_dialog = None;
        self.interval_insert_dialog = None;
        self.interval_delete_dialog = None;
    }

    /// Whether `kind` is showing at all, docked or not.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn panel_shown(&self, kind: PanelKind) -> bool {
        match kind {
            PanelKind::Console => self.show_console,
            PanelKind::SectionPreview => self.slice_mode_enabled,
        }
    }

    /// Whether `kind` is in a window of its own rather than docked. Never in
    /// the browser, which has one window.
    pub(crate) fn is_popped_out(&self, kind: PanelKind) -> bool {
        cfg!(not(target_arch = "wasm32"))
            && match kind {
                PanelKind::Console => self.popped_out.console,
                PanelKind::SectionPreview => self.slice_preview_detached,
            }
    }

    /// Whether `kind` wants a window of its own now: showing, and popped out.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn wants_panel_window(&self, kind: PanelKind) -> bool {
        self.panel_shown(kind) && self.is_popped_out(kind)
    }

    pub(crate) fn current_preferences(&self) -> PreferencesDraft {
        PreferencesDraft {
            language: self.language,
            well_log_style: self.well_log_style,
            dark_mode: self.dark_mode,
            show_console: self.show_console,
            popped_out: self.popped_out,
            ui_size_percent: self.ui_size_percent,
            snap_poll_rate: self.snap_poll_rate,
            vsync_enabled: self.vsync_enabled,
            frame_rate_cap: self.frame_rate_cap,
            resize_frame_rate_cap: self.resize_frame_rate_cap,
            block_model_interaction_resolution_divisor: self.block_model_interaction_resolution_divisor,
            show_block_model_boundary_highlights: self.show_block_model_boundary_highlights,
            downscale_raster_previews: self.downscale_raster_previews,
            debug_surface_chunks: self.debug_surface_chunks,
            debug_clip_planes: self.debug_clip_planes,
            debug_point_cloud_chunks: self.debug_point_cloud_chunks,
            plan_orbit_sensitivity: self.plan_orbit_sensitivity,
            plan_zoom_sensitivity: self.plan_zoom_sensitivity,
            plan_invert_vertical_look: self.plan_invert_vertical_look,
            plan_invert_horizontal_look: self.plan_invert_horizontal_look,
            fly_field_of_view_degrees: self.fly_field_of_view_degrees,
            fly_mouse_look_sensitivity: self.fly_mouse_look_sensitivity,
            fly_invert_vertical_look: self.fly_invert_vertical_look,
            fly_invert_horizontal_look: self.fly_invert_horizontal_look,
            fly_near_clip_limit: self.fly_near_clip_limit,
            fly_max_clip_span: self.fly_max_clip_span,
            recent_functions_shown: self.recent_functions_shown,
        }
    }

    pub(crate) fn allocate_color_stop_id(&mut self) -> u64 {
        let id = self.next_color_stop_id;
        self.next_color_stop_id = self.next_color_stop_id.saturating_add(1);
        id
    }

    pub(crate) fn new() -> Self {
        Self {
            selected_handles: HashSet::new(),
            explorer_rows: Vec::new(),
            explorer_anchor: None,
            selected_layers: HashSet::new(),
            selected_drill_holes: HashSet::new(),
            selected_tie_ins: HashSet::new(),
            inspected_hole: None,
            borehole_inspector_locked: false,
            hidden_handles: HashSet::new(),
            isolated_entity: None,
            field_animation: None,
            toasts: Default::default(),
            alerts: Default::default(),
            frozen_handles: HashSet::new(),
            explicitly_frozen: HashSet::new(),
            page_unlocked: HashSet::new(),
            pick_frozen: HashSet::new(),
            snap_frozen: HashSet::new(),
            orbit_frozen: HashSet::new(),
            locked_layers: HashSet::new(),
            locked_rasters: HashSet::new(),
            translucent_handles: HashSet::new(),
            topology_wireframes_enabled: false,
            topology_contours_enabled: false,
            show_points: false,
            language: crate::app::io::default_language(),
            dark_mode: crate::app::io::default_dark_mode(),
            show_console: crate::app::io::default_show_console(),
            popped_out: PoppedOutPanels::default(),
            show_borehole_inspector: false,
            show_schedule_inspector: true,
            borehole_inspector_tab: BoreholeInspectorTab::default(),
            borehole_log_strat_field: HashMap::new(),
            borehole_log_curves: HashMap::new(),
            strat_checks: Vec::new(),
            well_log_style: Default::default(),
            ui_size_percent: crate::app::io::default_ui_size_percent(),
            show_xy_grid: true,
            renderer_background_color: crate::ui::scene_background_color(crate::app::io::default_dark_mode()),
            show_preferences: false,
            preferences_draft: None,
            snap_poll_rate: crate::app::io::default_snap_poll_rate(),
            vsync_enabled: crate::app::io::default_vsync_enabled(),
            vsync_switchable: false,
            frame_rate_cap: crate::app::io::default_frame_rate_cap(),
            resize_frame_rate_cap: crate::app::io::default_resize_frame_rate_cap(),
            block_model_interaction_resolution_divisor: crate::app::io::default_block_model_interaction_resolution_divisor(),
            show_block_model_boundary_highlights: crate::app::io::default_show_block_model_boundary_highlights(),
            downscale_raster_previews: crate::app::io::default_downscale_raster_previews(),
            measured_fps: None,
            memory_usage: None,
            window_frame: WindowFrame::default(),
            panel_frames: PanelWindowFrames::default(),
            mcp: McpState::default(),
            cpu_usage: Vec::new(),
            frame_rate_window: (0, 0.0),
            debug_surface_chunks: false,
            debug_surface_stats: None,
            debug_clip_plane_distances: None,
            debug_clip_planes: false,
            debug_point_stats: None,
            debug_point_cloud_chunks: false,
            plan_orbit_sensitivity: crate::app::io::default_plan_orbit_sensitivity(),
            plan_zoom_sensitivity: crate::app::io::default_plan_zoom_sensitivity(),
            plan_invert_vertical_look: false,
            plan_invert_horizontal_look: false,
            fly_field_of_view_degrees: crate::app::io::default_fly_field_of_view_degrees(),
            fly_mouse_look_sensitivity: crate::app::io::default_fly_mouse_look_sensitivity(),
            fly_invert_vertical_look: false,
            fly_invert_horizontal_look: false,
            fly_near_clip_limit: crate::app::io::default_fly_near_clip_limit(),
            fly_max_clip_span: crate::app::io::default_fly_max_clip_span(),
            background_busy: false,
            status_tasks: Vec::new(),
            task_history: std::collections::VecDeque::new(),
            active_tool: ActiveTool::None,
            cursor_mode: CursorMode::Select,
            tool_line_color: [1.0, 1.0, 1.0, 1.0],
            tool_line_weight: 1.0,
            tool_hatch: ToolHatch::Clear,
            active_layer: None,
            active_drill_hole: None,
            drill_pattern_open: false,
            drill_pattern_awaiting_shape_pick: false,
            drill_pattern_boundary_id: None,
            drill_pattern_boundary_name: String::new(),
            drill_pattern_burden: 3.0,
            drill_pattern_spacing: 3.5,
            drill_pattern_rotation_deg: 0.0,
            drill_pattern_offset_x: 0.0,
            drill_pattern_offset_y: 0.0,
            drill_pattern_diameter_mm: 165.0,
            drill_pattern_depth: 10.0,
            drill_pattern_layout: DrillPatternLayout::Square,
            drill_pattern_name: tr!("state-drill-pattern"),
            drill_pattern_preview_collars: Vec::new(),
            drill_pattern_preview_depth: 10.0,
            drill_pattern_preview_diameter: 0.165,
            drill_pattern_preview_error: None,
            drill_pattern_preview_key: None,
            cursor_world: None,
            haul_draw: false,
            haul_delete_node: None,
            haul_promote: None,
            import_as_haul_roads: false,
            haul_points: Vec::new(),
            haul_block_cache_key: None,
            haul_view_revision: 0,
            haul_issues: Vec::new(),
            haul_blocks: Vec::new(),
            haul_selected_blocks: Vec::new(),
            haul_link_pick: false,
            haul_link_points: Vec::new(),
            haul_display_drawn: Default::default(),
            haul_page_drawn: false,
            haul_hidden: SolidsVisibility::default(),
            haul_navigation_selection: Vec::new(),
            sequence_hidden: SolidsVisibility::default(),
            haul_cursor: None,
            haul_drag: None,
            haul_menu_point: None,
            haul_menu_bend: None,
            haul_pins: Vec::new(),
            animation_routes: HashMap::new(),
            animation_routes_key: None,
            animation_flows: Vec::new(),
            animation_machines: Vec::new(),
            animation_machine_icons: Vec::new(),
            animation_machine_labels: Vec::new(),
            haul_route: None,
            #[cfg(target_arch = "wasm32")]
            naming_browser_project: None,
            #[cfg(target_arch = "wasm32")]
            browser_project_name: String::new(),
            new_layer_dialog_open: false,
            new_layer_name: tr!("ws-menubar-design"),
            renaming_item: None,
            pending_delete_layer: None,
            pending_delete_rows: None,
            pending_delete_item: None,
            pending_stroke: Vec::new(),
            circle_draft: None,
            next_vertex_panel: None,
            copy_along: None,
            string_rework: None,
            line_chain: Vec::new(),
            stroke_leg_broken: false,
            measurement_start: None,
            measurement_end: None,
            measure_segment_hover: None,
            batter_angle_points: Vec::new(),
            pending_text: String::new(),
            pending_text_height: 15.0,
            pending_text_rotation_degrees: 0.0,
            text_edit_dialog_px: None,
            text_edit_position_frames: 0,
            text_edit_focus_requested: false,
            text_edit_created: false,
            text_editing_enabled: false,
            editing_labels_id: None,
            cursor_snapped: false,
            snap_marker_px: None,
            z_level: 0.0,
            z_input: 0.0,
            cursor_screen_px: None,
            poly_finish_dialog: false,
            poly_finish_dialog_px: None,
            canvas_context_menu_open: false,
            canvas_context_menu_px: None,
            canvas_context_menu_hole: None,
            canvas_context_menu_ground: None,
            canvas_context_menu_recent: false,
            design_line_weight_input: None,
            move_to_layer_dialog: None,
            move_to_axis_dialog: None,
            selection_counts: SelectionCounts::default(),
            selection_pick: None,
            insert_point_at_elevation_dialog: None,
            thin_strings_dialog: None,
            thin_tolerance: crate::app::commands::drawing::thin::DEFAULT_THIN_TOLERANCE,
            insert_point_at_spacing_dialog: None,
            insert_point_spacing: 10.0,
            smooth_strings_dialog: None,
            smooth_tolerance: 0.5,
            pit_design: None,
            pit_refreshes: std::collections::HashMap::new(),
            pit_refresh_checked: None,
            pit_held_cursor_mode: None,
            pit_evaluations: std::collections::HashMap::new(),
            pit_evaluation_checked: None,
            pit_round_corners: true,
            pit_corner_radius: 15.0,
            pit_ground_under_cursor: None,
            pit_last_settings: None,
            object_edit_dialog: None,
            xray_enabled: false,
            cinematic_enabled: false,
            vertical_exaggeration_dialog_open: false,
            vertical_exaggeration: 1.0,
            vertical_exaggeration_input: 1.,
            fly_mode_enabled: false,
            slice_pending_start: None,
            slice_mode_enabled: false,
            slice_preview_detached: false,
            slice_preview_texture: None,
            slice_preview_window_texture: None,
            solid_preview_texture: None,
            explorer_preview: ExplorerPreview::default(),
            solid_preview_size_px: [420, 420],
            solid_preview_view: SolidPreviewView::default(),
            solid_preview_summary: SolidPreviewSummary::Empty,
            blasting_outlines: Vec::new(),
            dig_outlines: Vec::new(),
            planning_cut_spacing_m: 0.0,
            dig_outlines_key: None,
            dig_outlines_parked: None,
            dig_excluded_flitches: Default::default(),
            selected_dig_blocks: Vec::new(),
            solid_preview_pick: None,
            solid_preview_pick_result: None,
            solid_preview_pivot_request: None,
            solid_preview_pivot: None,
            solid_preview_image_revision: 0,
            selected_dig_block_infos: Vec::new(),
            cell_selection: None,
            masked_cell_outline: None,
            cut_clipboard: (false, Vec::new()),
            copy_cuts_dialog: None,
            selected_blast: None,
            scroll_to_blast: false,
            blast_labels: Vec::new(),
            blasting_outlines_key: None,
            haulage_framed_key: None,
            blasting_framed_key: None,
            animation_framed_key: None,
            blasting_restore: None,
            blasting_bench_key: None,
            planning_cut_name: None,
            solids_tree_reveal: false,
            planning_stages: Default::default(),
            planning_run_active: false,
            solid_view_reserves: None,
            solid_view_reserve_issues: Default::default(),
            solid_view_coverage: None,
            solid_view_reserve_status: None,
            solid_view_bands: Default::default(),
            solid_preview_z_range: None,
            planning_selected_bench: None,
            slice_preview_size_px: [440, 440],
            slice_preview_navigation: SlicePreviewNavigation::default(),
            slice_width_input: 3.0,
            slice_outlines: true,
            slice_speed_input: 20.0,
            slice_rotate_input: 45.0,
            slice_center: [0.0; 3],
            slice_direction: [1.0, 0.0],
            slice_half_length: 0.0,
            slice_grid_enabled: false,
            section_surface_lines: false,
            section_grid_px: Vec::new(),
            section_grid_style: SectionGridStyle::default(),
            xy_grid_style: PlanGridStyle::default(),
            grid_dialog: None,
            section_grid_level_spacing: 10.0,
            selection_box_start_px: None,
            selection_box_current_px: None,
            drape_phase: DrapePhase::Designs,
            drape_along_triangles: false,
            drape_object_ids: Vec::new(),
            offset_dialog_open: false,
            offset_target_id: None,
            offset_target_ids: Vec::new(),
            offset_angle_degrees: 60.0,
            offset_measure: OffsetMeasure::Distance,
            offset_value_input: 0.0,
            offset_section_distance: 0.0,
            offset_awaiting_side_pick: false,
            offset_horiz_dist: 0.0,
            offset_z_delta: 0.0,
            offset_project_to_rl: None,
            offset_collide_with_triangulation: false,
            offset_preview_world: Vec::new(),
            offset_preview_screen_px: Vec::new(),
            offset_preview_ranges: Vec::new(),
            offset_preview_closed: false,
            relimit_dialog_open: false,
            relimit_source_id: None,
            relimit_mode: RelimitMode::Intersect,
            relimit_value_input: 0.0,
            relimit_awaiting_source_pick: false,
            relimit_waiting_for_pick: false,
            relimit_confirming_end: false,
            relimit_candidates: Vec::new(),
            relimit_preview_from_px: None,
            relimit_preview_to_px: None,
            relimit_preview_is_extension: true,
            relimit_resize_end: TrimEnd::End,
            relimit_resize_end_px: None,
            relimit_second_id: None,
            relimit_intersection_3d: None,
            relimit_hover_end: TrimEnd::End,
            fuse_segments: Vec::new(),
            fuse_awaiting_endpoint: None,
            fuse_endpoint_markers: Vec::new(),
            fuse_chain_tail: None,
            fuse_close_marker: None,
            split_poly_id: None,
            split_selected_verts: [None; 2],
            split_poly_verts_screen_px: Vec::new(),
            chamfer_radius: 1.0,
            chamfer_segments: 8,
            chamfer_max_radius: f64::MAX,
            chamfer_poly_id: None,
            chamfer_corner_index: None,
            chamfer_preview_screen_px: Vec::new(),
            chamfer_hover_corner_px: None,
            tool_hover_vertex_px: None,
            tool_hover_vertex_world: None,
            fill_segment_preview: Vec::new(),
            split_crossings_target: None,
            removable_piece: Vec::new(),
            chamfer_gizmo_corner_px: None,
            chamfer_gizmo_bisector_px: None,
            chamfer_gizmo_handle_px: None,
            chamfer_gizmo_hovered: false,
            chamfer_gizmo_edge_screen_dir: None,
            chamfer_gizmo_px_per_world: 1.0,
            chamfer_gizmo_drag_start_px: None,
            chamfer_gizmo_drag_start_radius: 0.0,
            move_vertex_target: None,
            nudge_panel_open: false,
            nudge_step: 0.1,
            vertex_edit_run: None,
            held_vertex_at: None,
            move_gizmo: MoveGizmoScreen::default(),
            move_gizmo_hovered_axis: None,
            move_gizmo_hovered_plane: None,
            gizmo_drag_axis_index: None,
            gizmo_drag_plane_index: None,
            rotate_gizmo: RotateGizmoScreen::default(),
            rotate_gizmo_azimuth: None,
            rotate_gizmo_hovered_ring: None,
            rotate_gizmo_drag_ring: None,
            rotate_panel_azimuth: 0.0,
            rotate_panel_dip: -90.0,
            rotate_panel_mixed: false,
            rotate_panel_last_preview: [0.0, -90.0],
            rotate_preview_active: false,
            move_panel_delta: [0.0; 3],
            move_panel_last_preview: [f64::NAN; 3],
            tool_highlight_id: None,
            pending_text_color: [1.0, 1.0, 1.0, 1.0],
            exit_confirm_open: false,
            delete_confirm_open: false,
            can_undo: false,
            can_redo: false,
            pending_close_project: None,
            remove_project_after_close: false,
            replace_project_confirm_open: false,
            lossy_save_confirm_open: false,
            read_only_save_prompt: None,
            pending_discard_project: None,
            pending_discard_layer: None,
            tri_create_open: false,
            tri_create_phase: TriCreatePhase::MainDialog,
            tri_create_failure: None,
            tri_create_diagnostic_markers_screen_px: Vec::new(),
            tri_create_diagnostic_segments_screen_px: Vec::new(),
            string_rings: Vec::new(),
            string_numbers: std::collections::HashMap::new(),
            string_rings_screen_px: Vec::new(),
            string_ring_cache: StringRingCache::default(),
            canvas_context_menu_ring: None,
            tri_create_picker_px: None,
            tri_hover_handles: HashSet::new(),
            tri_selected_object_ids: Vec::new(),
            tri_selected_layer_ids: Vec::new(),
            tri_name_input: String::new(),
            tri_surface_type: TriSurfaceType::Surface,
            triangulation_pick_target: None,
            viewport_pick_hover_label: None,
            tri_cut_poly_open: false,
            tri_cut_poly_tri_id: None,
            tri_cut_poly_object_id: None,
            tri_cut_poly_object_name: String::new(),
            tri_cut_poly_mode: TriPolylineClipMode::KeepInside,
            tri_cut_poly_name_input: String::new(),
            tri_cut_poly_unload_source: true,
            tri_cut_z_open: false,
            tri_cut_z_tri_id: None,
            tri_cut_z_min_input: 0.0,
            tri_cut_z_max_input: 100.0,
            tri_cut_z_limits: (0.0, 100.0),
            tri_cut_z_name_input: String::new(),
            tri_cut_z_unload_source: true,
            tri_cut_surface_open: false,
            tri_cut_surface_target_id: None,
            tri_cut_surface_reference_id: None,
            tri_cut_surface_side: TriSurfaceCutSide::CutTop,
            tri_cut_surface_name_input: String::new(),
            tri_cut_surface_name_auto: true,
            tri_solid_open: false,
            tri_solid_design_id: None,
            tri_solid_topography_id: None,
            tri_solid_region: SolidRegion::Cut,
            tri_solid_name_input: String::new(),
            tri_solid_name_auto: true,
            tri_prismoid_open: false,
            tri_prismoid_roof_id: None,
            tri_prismoid_floor_id: None,
            tri_prismoid_step: std::num::NonZeroUsize::MIN,
            tri_prismoid_name_input: String::new(),
            tri_prismoid_name_auto: true,
            tri_strata_open: false,
            tri_strata_rows: Vec::new(),
            tri_strata_intervals: Vec::new(),
            tri_strata_selected: None,
            tri_strata_step: std::num::NonZeroUsize::MIN,
            tri_strata_name_input: String::new(),
            tri_strata_name_auto: true,
            tri_prismoid_qualities_open: false,
            tri_prismoid_qualities_grid: None,
            tri_prismoid_qualities_ticked: Vec::new(),
            tri_prismoid_qualities_density: None,
            tri_prismoid_surface_open: false,
            tri_prismoid_surface_grid: None,
            tri_prismoid_surface_value: None,
            tri_prismoid_surface_name_input: String::new(),
            tri_prismoid_surface_name_auto: true,
            tri_prismoid_difference_open: false,
            tri_prismoid_difference_grid: None,
            tri_prismoid_difference_other: None,
            tri_prismoid_difference_value: None,
            tri_prismoid_difference_name_input: String::new(),
            tri_prismoid_difference_name_auto: true,
            tri_prismoid_mask_open: false,
            tri_prismoid_mask_grid: None,
            tri_prismoid_mask_object_id: None,
            tri_prismoid_mask_object_name: String::new(),
            tri_prismoid_mask_mode: TriPolylineClipMode::KeepInside,
            tri_prismoid_mask_unmask: false,
            tri_prismoid_trim_open: false,
            tri_prismoid_trim_grids: Vec::new(),
            tri_prismoid_trim_topology: None,
            tri_prismoid_trim_side: TriSurfaceCutSide::CutTop,
            tri_prismoid_trim_name_input: String::new(),
            tri_prismoid_trim_name_auto: true,
            tri_prismoid_trim_allowance: PRISMOID_TRIM_ALLOWANCE,
            tri_prismoid_block_open: false,
            tri_prismoid_block_grids: Vec::new(),
            regular_block_model_open: false,
            regular_block_model_grids: Vec::new(),
            regular_block_model_size: 10.0,
            regular_block_model_size_auto: true,
            regular_block_model_name_input: String::new(),
            regular_block_model_name_auto: true,
            model_envelope: None,
            tri_cut_surface_unload_source: true,
            tri_cut_to_open: false,
            tri_cut_to_seam: [None; 2],
            tri_cut_to_upper_source: TriCutSource::Surface,
            tri_cut_to_upper_id: None,
            tri_cut_to_upper_level_input: String::new(),
            tri_cut_to_lower_source: TriCutSource::Surface,
            tri_cut_to_lower_id: None,
            tri_cut_to_lower_level_input: String::new(),
            tri_cut_to_depth_input: String::new(),
            tri_cut_pitshell_open: false,
            tri_cut_pitshell_topology_id: None,
            tri_cut_pitshell_pitshell_id: None,
            tri_cut_pitshell_name_input: String::new(),
            tri_cut_pitshell_name_auto: true,
            tri_cut_pitshell_unload_source: true,
            tri_include_solid_open: false,
            tri_include_solid_topology_id: None,
            tri_include_solid_shape_id: None,
            tri_include_solid_name_input: String::new(),
            tri_include_solid_name_auto: true,
            tri_include_solid_save_as_two: false,
            tri_include_solid_hide_old: true,
            tri_smooth_open: false,
            tri_smooth_surface_id: None,
            tri_smooth_passes: 3,
            tri_smooth_name_input: String::new(),
            tri_smooth_name_auto: true,
            tri_clean_open: false,
            tri_clean_surface_id: None,
            tri_clean_keep: CleanFoldKeep::Upper,
            tri_clean_name_input: String::new(),
            tri_clean_name_auto: true,
            tri_difference_open: false,
            tri_difference_upper_id: None,
            tri_difference_lower_id: None,
            tri_difference_name_input: String::new(),
            tri_difference_name_auto: true,
            tri_merge_open: false,
            tri_merge_first_id: None,
            tri_merge_second_id: None,
            tri_merge_keep: MergeKeep::Lower,
            tri_merge_name_input: String::new(),
            tri_merge_name_auto: true,
            tri_merge_unload_source: true,
            tri_join_open: false,
            tri_join_sources: Vec::new(),
            tri_join_name_input: String::new(),
            tri_join_unload_sources: true,
            tri_contour_open: false,
            tri_contour_tri_id: None,
            tri_contour_major_interval_input: 10.0,
            tri_contour_minor_interval_input: 2.0,
            tri_contour_major_color: [1.0, 0.5, 0.0, 1.0],
            tri_contour_minor_color: [0.8, 0.8, 0.8, 1.0],
            tri_contour_use_z_range: false,
            tri_contour_z_min_input: 0.0,
            tri_contour_z_max_input: 100.0,
            tri_contour_z_limits: (0.0, 100.0),
            tri_contour_target_layer: None,
            tri_contour_layer_name_input: tr!("common-surface-contours"),
            tri_contour_layer_name_auto: true,
            tri_contour_labels: false,
            point_cloud_tin_open: false,
            point_cloud_tin_cloud_id: None,
            point_cloud_tin_name_input: tr!("tri-type-open-surface"),
            point_cloud_tin_max_edge: 0.0,
            point_cloud_tin_budget_is_percent: true,
            point_cloud_tin_percent: 1.0,
            point_cloud_tin_limit: 1_000_000,
            point_cloud_tin_sampler: crate::app::commands::triangulation::TerrainSampler::Adaptive,
            point_cloud_tin_candidate_mult: 2,
            point_cloud_tin_hole_fill: 0.0,
            point_cloud_tin_ground_only: true,
            point_cloud_tin_ground_count: None,
            point_cloud_join_open: false,
            point_cloud_join_sources: Vec::new(),
            point_cloud_join_name_input: tr!("common-joined-cloud"),
            point_cloud_join_remove_sources: true,
            point_cloud_classify_open: false,
            point_cloud_classify_sources: Vec::new(),
            point_cloud_classify_params: crate::model::ground_filter::GroundFilterParams::default(),
            point_cloud_classify_spacing: None,
            point_cloud_classify_extents: Vec::new(),
            block_model_table_pages: HashMap::new(),
            viewport_block_model_id: None,
            rotation_centre: None,
            block_model_variable_ranges: HashMap::new(),
            next_color_stop_id: FIRST_CUSTOM_COLOR_STOP_ID,
            drill_hole_color_dialog: None,
            reference_points_dialog: None,
            reference_surface_dialog: None,
            modelling_settings_open: false,
            reference_surface_spacing: crate::model::rbf::DEFAULT_SPACING,
            thickness_points_dialog: None,
            last_seam: None,
            thickness_table: None,
            hole_misfit_dialog: None,
            hole_misfit_table: None,
            seam_surface_dialog: None,
            seam_table: None,
            seam_rename_dialog: None,
            name_shift_dialog: None,
            boundary_move_dialog: None,
            interval_insert_dialog: None,
            interval_delete_dialog: None,
            optimization: OptimizationState::default(),
            block_model_create_open: false,
            kriging_drill_hole_id: None,
            kriging_holes: None,
            kriging_variables: Vec::new(),
            kriging_name_input: tr!("state-kriged-block-model"),
            kriging_lower: DVec3::ZERO,
            kriging_upper: DVec3::splat(100.0),
            kriging_cell: DVec3::splat(10.0),
            kriging_range: 100.0,
            kriging_sill: 1.0,
            kriging_nugget: 0.0,
            kriging_min_samples: 4,
            kriging_max_samples: 16,
            ore_triangulation_open: false,
            ore_block_model_id: None,
            ore_variable: String::new(),
            ore_filter_mode: OreFilterMode::GreaterOrEqual,
            ore_min_input: 0.0,
            ore_max_input: 1.0,
            ore_name_input: String::new(),
            bezier_poly_id: None,
            bezier_poly_closed: false,
            bezier_selected_verts: [None; 2],
            bezier_replace_longer: false,
            bezier_cp1: [0.0; 3],
            bezier_cp2: [0.0; 3],
            bezier_segments: 16,
            bezier_poly_verts_screen_px: Vec::new(),
            bezier_cp1_screen_px: None,
            bezier_cp2_screen_px: None,
            bezier_span_screen_px: Vec::new(),
            bezier_preview_screen_px: Vec::new(),
            bezier_dragging_cp: None,
            bezier_hover_cp: None,
            bezier_dialog_open: false,
            active_property_tab: PropertyTab::Interface,
            active_workspace: Workspace::Production,
            water_dialog: Default::default(),
            simplify_dialog: Default::default(),
            water: Default::default(),
            planning_view: PlanningView::Setup,
            setup_group: SetupGroup::Solids,
            haulage_setup_step: HaulageStep::Network,
            solids_view_selection: Vec::new(),
            planning_selected_block_model: None,
            new_reserve_field_open: false,
            new_reserve_field_name: String::new(),
            new_reserve_field_kind: ReserveFieldKind::Sum,
            new_reserve_field_weight_field: None,
            planning_solids_step: SolidsStep::FieldList,
            planning_selected_solid: None,
            new_solid_open: false,
            topography_update: None,
            new_solid_name: String::new(),
            new_solid_kind: crate::model::SolidKind::Pit,
            new_solid_surface: None,
            new_solid_topography: None,
            new_solid_block_model: None,
            schedule_setup_step: ScheduleStep::Configuration,
            schedule_stages: Default::default(),
            schedule_run_active: false,
            haulage_stages: Default::default(),
            haulage_run_active: false,
            schedule_no_fields: false,
            haulage_auto_run: true,
            schedule_calculation_blocked: None,
            schedule_zero_blocks: 0,
            schedule_unmeasured_blocks: Vec::new(),
            solids_view_marked: Vec::new(),
            solids_view_frame_marked: false,
            mined_ground: None,
            mined_ground_key: None,
            schedule_experiment_draft: None,
            schedule_selected_class: None,
            schedule_selected_agent: None,
            schedule_class_draft: None,
            schedule_selected_destination: None,
            schedule_destination_draft: None,
            schedule_selected_truck_class: None,
            schedule_truck_class_draft: None,
            schedule_selected_truck_rule: None,
            schedule_truck_rule_draft: None,
            schedule_selected_cashflow_rule: None,
            schedule_cashflow_draft: None,
            schedule_selected_lot: None,
            schedule_lot_draft: None,
            schedule_selected_rule: None,
            schedule_rule_draft: None,
            schedule_condition_draft: None,
            schedule_source_expanded: Vec::new(),
            schedule_routing_sources: Default::default(),
            schedule_category_values: Default::default(),
            schedule_agent_draft: None,
            schedule_name_draft: None,
            schedule_selected_bars: Default::default(),
            schedule_selected_delay: None,
            schedule_delay_draft: None,
            schedule_selected_member: None,
            bar_name_dialog: None,
            reclaim_bar_dialog: None,
            blast_bar_dialog: None,
            blast_window_dialog: None,
            blast_sequence_generation: None,
            schedule_blasts: Vec::new(),
            schedule_blasts_key: None,
            schedule_selected_blast: None,
            drill_blast_draft: None,
            blast_pattern_draft: None,
            bar_window_dialog: None,
            gantt_drag: None,
            gantt_palette_drag: None,
            gantt_delay_drop: None,
            gantt_follow_drop: None,
            gantt_marquee: None,
            schedule_bar_reports: Vec::new(),
            schedule_result: None,
            schedule_run_status: String::new(),
            schedule_run_details: Vec::new(),
            schedule_run_stale: false,
            schedule_run_working: false,
            schedule_run_improving: false,
            schedule_run_improve: false,
            improve_progress: None,
            improve_card_collapsed: false,
            improve_stop_after_stall_min: None,
            schedule_auto_recalculate: true,
            planning_auto_run: true,
            planning_cut_labels: true,
            dig_strip_labels: false,
            schedule_run_repair: None,
            schedule_animation_selection: Vec::new(),
            schedule_animation_hidden: SolidsVisibility::default(),
            schedule_time_h: 0.0,
            schedule_animation_shown_h: 0.0,
            schedule_animation_playing: false,
            schedule_animation_play_span: PlaybackSpan::Day,
            schedule_animation_play_seconds: 15.0,
            schedule_animation_play_clock: None,
            video_export_dialog: None,
            video_export_progress: None,
            video_export_frame: None,
            schedule_animation_blasts: Vec::new(),
            schedule_animation_horizon_h: 0.0,
            schedule_animation_enabled: false,
            schedule_animation_pending: false,
            schedule_animation_degraded: false,
            schedule_animation_status: String::new(),
            sequence_editor: None,
            sequence_members: Vec::new(),
            sequence_generation: None,
            sequence_unavailable: None,
            sequence_list_drag: None,
            sequence_paint: None,
            new_loader_class_open: false,
            new_loader_class_name: String::new(),
            new_loader_class_rate: String::new(),
            new_loader_class_kind: crate::model::schedule::MachineKind::Loader,
            new_loader_agent_open: false,
            new_loader_agent_name: String::new(),
            new_loader_agent_class: None,
            pending_delete_agent: None,
            pending_delete_field: None,
            pending_delete_solid: None,
            schedule_selected_periods: std::collections::BTreeSet::new(),
            schedule_period_anchor: None,
            new_destination_open: false,
            new_destination_name: String::new(),
            new_destination_kind: crate::model::schedule::DestinationKind::Stockpile,
            gantt: GanttView::default(),
            gantt_bar_height_drag: None,
            schedule_charts_scroll: 0.0,
            schedule_report_grouping: Default::default(),
            schedule_calendar: ScheduleCalendarView::default(),
            schedule_haul_connections: None,
            recent_functions: Vec::new(),
            recent_functions_shown: crate::app::io::default_recent_functions_shown(),
            survey: Default::default(),
            delay_products: builtin_delay_products(),
            next_delay_product_id: builtin_delay_products().len() as u64,
            active_delay_product: builtin_delay_products().first().map(|product| product.id),
            tie_anchor: None,
            tie_preview: Vec::new(),
            tie_anchor_world: None,
            tie_path_end_world: None,
            blast_round: BlastRoundSummary::default(),
            blast_round_key: None,
            initiation_dialog: None,
            initiation_cards: Vec::new(),
            pending_delete_delay_product: None,
            blast_library: crate::model::blast::BlastLibrary::default(),
            active_charge_rule: None,
            charge_product_dialog: None,
            charge_rule_dialog: None,
            pending_delete_blast_item: None,
            blast_review: BlastReview::default(),
            blast_analysis: None,
            blast_contours_px: Vec::new(),
            blast_hover: None,
            blast_collars_px: Vec::new(),
            blast_px_per_world: 0.0,
            new_delay_product_open: false,
            new_delay_product_delay_ms: 0,
            new_delay_product_name: String::new(),
            new_delay_product_color: NEW_DELAY_PRODUCT_COLOR,
            show_import: false,
            show_export: false,
            show_about: false,
            data_menu: DataMenu::None,
            import_source_menu: DataMenu::None,
            import_source_paths: Vec::new(),
            import_csv_preview: None,
            import_quality_preview: None,
            import_csv_error: None,
            import_drill_csv: Vec::new(),
            export_dxf_layer: false,
            export_project: None,
            export_layer: None,
            export_triangulation: None,
            export_block_model: None,
            export_drill_hole: None,
            export_omf: OmfExportSelection::default(),
        }
    }

    /// Left-click that landed on empty space: clears the selection.
    pub(crate) fn on_canvas_click(&mut self, _world: DVec3) {
        self.clear_scene_selection();
    }

    /// Left-click that landed on entity geometry: selects it and reports the
    /// picked world point (with the geometry's true Z), except in the slice view.
    pub(crate) fn on_canvas_pick(&mut self, handle: SceneEntityId, world: DVec3, mode: SelectionMode) {
        if !self.slice_mode_enabled {
            self.cursor_world = Some(world);
        }
        match mode {
            SelectionMode::Replace => self.replace_selection(handle),
            SelectionMode::Add => self.add_selection(handle),
            SelectionMode::Toggle => self.toggle_selection(handle),
        }
    }

    /// Left-click that landed on one drill hole, in a workspace that works a
    /// hole at a time: selects the hole rather than the dataset holding it.
    pub(crate) fn on_drill_hole_pick(&mut self, hole: DrillHoleRef, world: DVec3, mode: SelectionMode) {
        if !self.slice_mode_enabled {
            self.cursor_world = Some(world);
        }
        match mode {
            SelectionMode::Replace => {
                self.clear_scene_selection();
                self.selected_drill_holes.insert(hole);
            }
            SelectionMode::Add => {
                self.selected_drill_holes.insert(hole);
            }
            SelectionMode::Toggle => {
                if !self.selected_drill_holes.remove(&hole) {
                    self.selected_drill_holes.insert(hole);
                }
            }
        }
    }

    /// The one place a pick moves the inspector: any pick, left or right,
    /// unless the panel is locked. A pick with no hole leaves it alone.
    pub(crate) fn show_picked_hole(&mut self, picked: Option<DrillHoleRef>) {
        if let Some(hole) = picked
            && self.inspector_follows_selection()
        {
            self.inspected_hole = Some(hole);
        }
    }

    /// Whether a pick may move the inspector; false while it is locked.
    pub(crate) const fn inspector_follows_selection(&self) -> bool {
        !self.borehole_inspector_locked
    }

    /// Forget every hole `keep` no longer vouches for: what is selected,
    /// what the inspector reads, the context menu's hole, and the strat
    /// field and curves the log was set to for a dataset it drops.
    pub(crate) fn retain_drill_hole_datasets(&mut self, keep: impl Fn(DrillHoleId) -> bool) {
        self.borehole_log_strat_field.retain(|id, _| keep(*id));
        self.borehole_log_curves.retain(|id, _| keep(*id));
        self.selected_drill_holes.retain(|hole| keep(hole.dataset));
        self.selected_tie_ins.retain(|tie| keep(tie.dataset));
        self.inspected_hole = self.inspected_hole.filter(|hole| keep(hole.dataset));
        self.canvas_context_menu_hole = self.canvas_context_menu_hole.filter(|hole| keep(hole.dataset));
    }

    /// Put down whatever tie-in chain is running: the anchor it would carry
    /// on from and the preview of the leg it would lay. Report whether there
    /// was one, so a caller that has to redraw only does so when something
    /// left the screen.
    pub(crate) fn end_tie_chain(&mut self) -> bool {
        let running = self.tie_anchor.is_some() || !self.tie_preview.is_empty();
        self.tie_anchor = None;
        self.tie_preview.clear();
        self.tie_anchor_world = None;
        self.tie_path_end_world = None;
        running
    }

    /// The product a tie-in laid now would be made of.
    pub(crate) fn active_product(&self) -> Option<&DelayProduct> {
        let id = self.active_delay_product?;
        self.delay_products.iter().find(|product| product.id == id)
    }

    /// The rule the Charge Holes tool loads with.
    pub(crate) fn active_rule(&self) -> Option<&crate::model::blast::ChargeRule> {
        let rules = &self.blast_library.rules;
        self.active_charge_rule
            .as_ref()
            .and_then(|name| rules.iter().find(|rule| &rule.name == name))
            .or_else(|| rules.first())
    }

    /// Whether a review of the fired pattern - timeline, heatmap or contours -
    /// is showing over `dataset`. Its ties are muted while one is, so what the
    /// review draws over them reads, and its collars are projected each
    /// frame for that drawing.
    pub(crate) fn review_showing_over(&self, dataset: DrillHoleId) -> bool {
        let review = &self.blast_review;
        (review.timeline || review.relief || review.contours) && self.reviewing(dataset) && self.blast_analysis.is_some()
    }

    fn reviewing(&self, dataset: DrillHoleId) -> bool {
        self.active_workspace == Workspace::DrillAndBlast && self.active_drill_hole == Some(dataset)
    }

    /// Whether loaded decks are drawn down the holes: charging is blasting
    /// content, shown where it is worked on, as tie-ins are.
    pub(crate) fn shows_charges(&self) -> bool {
        self.active_workspace == Workspace::DrillAndBlast
    }

    /// Whether the Drill & Blast Tie Holes tool owns canvas clicks.
    pub(crate) fn tying_holes(&self) -> bool {
        self.active_workspace == Workspace::DrillAndBlast && self.active_tool == ActiveTool::TieHoles
    }

    /// Whether surface connectors are drawn.
    ///
    /// A tie-in is blasting content, not ground: it describes a firing order
    /// rather than anything that exists on the bench, and over a pit design it
    /// is a mesh of lines across the very geometry the other workspaces are
    /// there to look at. So it is shown only where it is worked on. Selecting
    /// one is already Drill & Blast's alone - see `App::select_tie_at_cursor`
    /// and the marquee in `App::finish_blast_box_selection` - and this is the
    /// same rule for drawing them, so nothing is ever pickable unseen.
    pub(crate) fn shows_tie_ins(&self) -> bool {
        self.active_workspace == Workspace::DrillAndBlast
    }

    /// Whether classified point clouds draw in their ASPRS class colours.
    ///
    /// Survey's reading of a cloud - what a delivery's ground filter decided -
    /// rather than a property of the cloud, so it applies in that workspace
    /// alone. Read by the renderer at draw time rather than pushed to it, so
    /// it is also part of `EditorSceneState` - the editor state a cached scene
    /// image is only valid for.
    pub(crate) fn colors_points_by_classification(&self) -> bool {
        self.active_workspace == Workspace::Survey
    }

    /// Whether the active translate tool has anything to move: design
    /// entities for Move Design, individually picked holes for Move Collar.
    /// Both tools' overlays hang off this, so neither draws a gizmo over an
    /// empty selection.
    pub(crate) fn move_tool_has_targets(&self) -> bool {
        match self.active_tool {
            // Document objects only: the whole-scene entities are selected in
            // the same set, and neither tool moves those.
            ActiveTool::Move => self.selected_handles.iter().any(|handle| matches!(handle, SceneEntityId::Object(_))),
            ActiveTool::MoveCollar => !self.selected_drill_holes.is_empty(),
            _ => false,
        }
    }

    /// Whether Rotate Collar has holes to turn. Its gizmo and panel hang off
    /// this the way both translate tools' hang off `move_tool_has_targets`.
    pub(crate) fn rotate_tool_has_targets(&self) -> bool {
        self.active_tool == ActiveTool::RotateCollar && !self.selected_drill_holes.is_empty()
    }

    /// Apply a display action to the current selection. Returns `true` when the
    /// rendered geometry must be rebuilt.
    pub(crate) fn apply_action(&mut self, action: EditorAction) -> bool {
        match action {
            EditorAction::FreezeSelection => {
                let newly_frozen = std::mem::take(&mut self.selected_handles);
                let count = newly_frozen.len();
                self.frozen_handles.extend(newly_frozen.iter().copied());
                self.explicitly_frozen.extend(newly_frozen.iter().copied());
                self.tri_selected_object_ids.retain(|object_id| !newly_frozen.contains(&SceneEntityId::Object(*object_id)));
                crate::logging::report_completed_action(
                    CommandReportSpec::new(tr!("common-lock-selection"), tr!("common-count-object-s", count = count.to_string())),
                    tr!("state-locked-count-object-s", count = count.to_string()),
                );
                // Deselecting removes selection highlights and can move a
                // cached stroke between scene streams, so rebuild geometry.
                count > 0
            }
        }
    }
}

/// How a canvas pick modifies the selection set.
#[derive(Clone, Copy)]
pub(crate) enum SelectionMode {
    Replace,
    Add,
    Toggle,
}

/// Current selection step of the Drape to Topology tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrapePhase {
    Designs,
    Topologies,
}

/// Currently active tool or `None` when no tool is engaged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveTool {
    None,
    MakePoint,
    MakeLine,
    MakePoly,
    MakeCircle,
    MakeText,
    DeletePoints,
    MeasureDistance,
    MeasureBatterAngle,
    /// Click or box over designs to hide them. Show All Hidden brings them back.
    Hide,
    OffsetElement,
    DrapeToTopology,
    RelimitLine,
    ExplodePolyline,
    FuseIntoPolyline,
    SplitAtPoints,
    Move,
    /// Drill & Blast's translate tool, which moves the holes it is given the
    /// way [`Self::Move`] moves design geometry.
    MoveCollar,
    /// Drill & Blast's turn tool: the holes it is given each swing about their
    /// own collar, so a pattern is re-aimed without being re-laid.
    RotateCollar,
    /// Lay a product along the visible screen-space corridor between collars.
    TieHoles,
    /// Drill & Blast's initiation tool: a click puts the point a round starts
    /// at on the hole under the cursor, at the delay the product sections hold.
    SetInitiationPoint,
    /// Load holes with the active charge rule: click one, or drag a box over
    /// several. Shift unloads instead.
    ChargeHoles,
    /// One click fixes the centre both views orbit about.
    PickRotationCentre,
    Chamfer,
    /// Click a closed polyline to make it a pit design, or a pit design to
    /// edit it in the docked panel.
    PitDesign,
    Bezier,
    VerticalSlice,
    /// Open the vertex sheet of the string under the cursor at the vertex
    /// nearest it.
    EditVertex,
    /// Geology's: add a vertex where a click lands on a string's segment.
    InsertPoint,
    /// Geology's: cut the clicked segment into equal parts with new vertices.
    FillSegment,
    /// Geology's: cut a string wherever a second one crosses it.
    SplitAtCrossings,
    /// Geology's: take out the piece of a string between two crossings.
    RemoveBetweenCrossings,
    /// Geology's sibling of [`Self::ExplodePolyline`]: a point object at each
    /// vertex of a string, in its place.
    ExplodePolylineToPoints,
}

impl ActiveTool {
    /// The console activity what the tool does reports under, opened only if
    /// it reports something (`logging::with_deferred_report`).
    pub(crate) fn report_spec(self) -> Option<crate::logging::CommandReportSpec> {
        let title = match self {
            Self::None => return None,
            Self::MakePoint => tr!("common-create-point"),
            Self::MakeLine => tr!("common-create-line"),
            Self::MakePoly => tr!("common-create-polyline"),
            Self::MakeCircle => tr!("common-create-circle"),
            Self::MakeText => tr!("toolbars-create-text"),
            Self::DeletePoints => tr!("toolbars-delete-points"),
            Self::MeasureDistance => tr!("toolbars-measure-distance"),
            Self::MeasureBatterAngle => tr!("toolbars-strike-dip"),
            Self::Hide => tr!("toolbars-hide"),
            Self::OffsetElement => tr!("common-offset"),
            Self::DrapeToTopology => tr!("common-drape-topology"),
            Self::RelimitLine => tr!("common-relimit-line"),
            Self::ExplodePolyline => tr!("toolbars-explode-polyline-lines"),
            Self::FuseIntoPolyline => tr!("toolbars-fuse-polylines"),
            Self::SplitAtPoints => tr!("toolbars-split-polyline-points"),
            Self::Move => tr!("common-move-design"),
            Self::MoveCollar => tr!("common-move-collar"),
            Self::RotateCollar => tr!("common-rotate-collar"),
            Self::TieHoles => tr!("common-tie-holes"),
            Self::SetInitiationPoint => tr!("common-set-initiation-point"),
            Self::ChargeHoles => tr!("common-charge-holes"),
            Self::PickRotationCentre => tr!("viewport-bar-fix-centre-rotation"),
            Self::Chamfer => tr!("toolbars-chamfer-polyline-corners"),
            Self::PitDesign => tr!("pit-design-title"),
            Self::Bezier => tr!("toolbars-bezier-polyline"),
            Self::VerticalSlice => tr!("viewport-bar-vertical-slice-view"),
            Self::EditVertex => tr!("toolbars-edit-vertex"),
            Self::InsertPoint => tr!("ws-menubar-geology-insert-point"),
            Self::FillSegment => tr!("ws-menubar-geology-fill-segment"),
            Self::SplitAtCrossings => tr!("ws-menubar-geology-split-at-crossings"),
            Self::RemoveBetweenCrossings => tr!("ws-menubar-geology-remove-between-crossings"),
            Self::ExplodePolylineToPoints => tr!("ws-menubar-geology-explode-to-points"),
        };
        Some(crate::logging::CommandReportSpec::new(title, String::new()))
    }

    /// Tools that place new design geometry on the active layer. Derived
    /// edits such as offsetting retain their source object's layer.
    pub(crate) fn requires_active_layer(self) -> bool {
        matches!(
            self,
            Self::MakePoint | Self::MakeLine | Self::MakePoly | Self::MakeCircle | Self::MakeText | Self::FuseIntoPolyline | Self::PitDesign
        )
    }

    /// The two translate tools: production's Move Design and Drill & Blast's
    /// Move Collar. They share the gizmo, the numeric panel and every drag
    /// path there is - what differs is only what they translate - so the
    /// places that run that shared machinery ask this rather than naming one.
    pub(crate) fn translates(self) -> bool {
        matches!(self, Self::Move | Self::MoveCollar)
    }

    /// Drill & Blast's Rotate Collar, the turn counterpart to Move Collar. It
    /// has a gizmo and a numeric panel of its own rather than sharing the
    /// translate ones, so the places that run that machinery ask this.
    pub(crate) fn rotates(self) -> bool {
        matches!(self, Self::RotateCollar)
    }

    /// Whether a press over open ground starts a box rather than reaching the
    /// tool as a click: with no tool armed, under the transform tools, whose
    /// targets are picked by box, and under Charge Holes, which loads every
    /// hole a box takes.
    pub(crate) fn box_selects_from_open_ground(self) -> bool {
        self == Self::None || self == Self::ChargeHoles || self.translates() || self.rotates()
    }

    /// Either collar gesture. Both work on individually picked holes rather
    /// than on whole datasets, and so want the same selection, the same picks
    /// and the same session capture.
    pub(crate) fn acts_on_collars(self) -> bool {
        matches!(self, Self::MoveCollar | Self::RotateCollar)
    }

    /// Tools whose click takes the world point under the cursor, and so want
    /// the snap poll running while they are armed. Everything else picks an
    /// entity or drives a gizmo, where a snapped cursor means nothing.
    pub(crate) fn snaps_cursor(self) -> bool {
        matches!(
            self,
            Self::MakePoint
                | Self::MakeLine
                | Self::MakePoly
                | Self::MakeCircle
                | Self::MakeText
                | Self::PitDesign
                | Self::MeasureDistance
                | Self::MeasureBatterAngle
                | Self::VerticalSlice
                | Self::PickRotationCentre
        )
    }

    pub(crate) fn works_in_slice_view(self) -> bool {
        matches!(
            self,
            Self::MeasureDistance | Self::MeasureBatterAngle | Self::MakePoint | Self::MakeLine | Self::MakePoly | Self::PickRotationCentre
        )
    }

    /// Pit Design and the distance measure, which only production carries.
    pub(crate) fn designs_pit(self) -> bool {
        matches!(self, Self::PitDesign | Self::MeasureDistance)
    }

    /// The editing tools that keep a string on its section.
    pub(crate) fn edits_in_slice_view(self) -> bool {
        matches!(
            self,
            Self::Move
                | Self::DrapeToTopology
                | Self::Bezier
                | Self::DeletePoints
                | Self::ExplodePolyline
                | Self::SplitAtPoints
                | Self::FuseIntoPolyline
                | Self::EditVertex
                | Self::InsertPoint
                | Self::FillSegment
                | Self::SplitAtCrossings
                | Self::RemoveBetweenCrossings
                | Self::ExplodePolylineToPoints
                | Self::OffsetElement
                | Self::RelimitLine
                | Self::Chamfer
        )
    }

    pub(crate) fn section_refuses(self, workspace: Workspace) -> bool {
        self != Self::None && !self.works_in_slice_view() && !(workspace.edits_in_slice_view() && self.edits_in_slice_view())
    }
}

/// Immediate commands applied to the current selection (or whole drawing).
#[derive(PartialEq, Clone, Copy)]
pub(crate) enum EditorAction {
    FreezeSelection,
}

/// Cursor interaction mode for canvas picks.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CursorMode {
    Select,
    SnapToSurface,
    SnapToLine,
    SnapToPoint,
}

impl CursorMode {
    pub(crate) fn snaps(self) -> bool {
        matches!(self, CursorMode::SnapToPoint | CursorMode::SnapToLine | CursorMode::SnapToSurface)
    }

    pub(crate) fn next(self) -> Self {
        match self {
            CursorMode::Select => CursorMode::SnapToSurface,
            CursorMode::SnapToSurface => CursorMode::SnapToLine,
            CursorMode::SnapToLine => CursorMode::SnapToPoint,
            CursorMode::SnapToPoint => CursorMode::Select,
        }
    }

    pub(crate) fn previous(self) -> Self {
        match self {
            CursorMode::Select => CursorMode::SnapToPoint,
            CursorMode::SnapToSurface => CursorMode::Select,
            CursorMode::SnapToLine => CursorMode::SnapToSurface,
            CursorMode::SnapToPoint => CursorMode::SnapToLine,
        }
    }
}

/// Fill pattern for closed polylines.
#[derive(PartialEq, Clone, Copy, EnumIter, Debug, Display)]
pub(crate) enum ToolHatch {
    Clear,
    Crosses,
    Slashes,
    Solid,
}

impl ToolHatch {
    pub(crate) fn to_fill_style(self) -> FillStyle {
        match self {
            ToolHatch::Clear => FillStyle::Clear,
            ToolHatch::Crosses => FillStyle::Crosses,
            ToolHatch::Slashes => FillStyle::Slashes,
            ToolHatch::Solid => FillStyle::Solid,
        }
    }
}

/// One of the view preferences the View menu switches on and off.
///
/// The View menu carries the few that are reached often enough to want a row
/// of their own; the whole set stays in the Interface preferences tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewToggle {
    Console,
    DarkMode,
}

impl ViewToggle {
    pub(crate) fn label(self) -> String {
        match self {
            Self::Console => tr!("state-show-console"),
            Self::DarkMode => tr!("state-dark-mode"),
        }
    }

    /// Read this toggle's live value. Taken off the editor, which applying
    /// the preferences keeps in step with them, rather than off a whole
    /// [`PreferencesDraft`] built to read one bool out of.
    pub(crate) fn get(self, editor: &EditorState) -> bool {
        match self {
            Self::Console => editor.show_console,
            Self::DarkMode => editor.dark_mode,
        }
    }
}

/// Which tab of the Borehole Inspector panel is showing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BoreholeInspectorTab {
    #[default]
    Data,
    Log,
    /// The strat column of the field the log reads, for the whole set.
    Column,
}

/// Commands sent from the UI back to the application core.
///
/// Each variant represents an action the user triggered through the UI
/// (button clicks, menu selections, dialog confirmations).  The app layer
/// matches on these in its event loop.
/// What a press on a road node or shape point grabbed. It becomes a move
/// only once the pointer travels; a still press stays an ordinary selection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HaulDragTarget {
    Node(crate::model::haulage::NodeId),
    Shape(crate::model::haulage::RoadId, usize),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HaulDrag {
    pub(crate) target: HaulDragTarget,
    pub(crate) origin: DVec3,
    pub(crate) start_px: (f32, f32),
    /// `None` until the pointer has moved far enough to count as a drag.
    pub(crate) pos: Option<DVec3>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum HaulEdit {
    /// Several edits as one undo step.
    Many(Vec<HaulEdit>),
    Draw(Vec<DVec3>),
    ConvertSelection,
    MoveNode(crate::model::haulage::NodeId, DVec3),
    MoveShape(crate::model::haulage::RoadId, usize, DVec3),
    DeleteRoad(crate::model::haulage::RoadId),
    DeleteNode(crate::model::haulage::NodeId),
    /// Remove a node where two roads meet, making them one road.
    RemoveNode(crate::model::haulage::NodeId),
    Join(crate::model::haulage::NodeId, crate::model::haulage::NodeId),
    Split(crate::model::haulage::RoadId, DVec3),
    Role(crate::model::haulage::NodeId, Option<crate::model::haulage::NodeRole>),
    RoadProperties(Vec<crate::model::haulage::RoadId>, Option<String>, Option<f64>),
    Settings(crate::model::haulage::network::HaulSettings),
    /// Add a node where a destination meets the road, giving it that role.
    Pin(crate::model::haulage::NodeRole, DVec3),
    /// Hold dig blocks to nodes, or with no `at` leave them to the nearest
    /// road. Each of `at` is a node's position or a point on a road, which
    /// becomes a node.
    LinkBlocks {
        blocks: Vec<HaulBlockRef>,
        at: Vec<DVec3>,
    },
}

/// What the Promote to Destination dialog has chosen for a node: which
/// destination, and for a stockpile which of its points the node becomes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HaulPromote {
    pub(crate) node: crate::model::haulage::NodeId,
    pub(crate) target: HaulPromoteTarget,
    pub(crate) point: HaulPromotePoint,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HaulPromoteTarget {
    Existing(crate::model::schedule::DestinationId),
    New(crate::model::schedule::DestinationKind),
}

/// Which of a stockpile's points a node becomes; anything else is only
/// tipped at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HaulPromotePoint {
    DumpAndReclaim,
    Dump,
    Reclaim,
}

/// A dig block as a link names it: see [`crate::model::haulage::network::BlockLink`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HaulBlockRef {
    pub(crate) solid: crate::model::SolidId,
    pub(crate) flitch_base: f64,
    pub(crate) face: std::sync::Arc<crate::model::arrangement::Face>,
    pub(crate) probe: [f64; 2],
}

/// The window around the UI, as the title bar drawn across its top needs it.
///
/// Incline draws its own title bar (`elements::title_bar`). `App` mirrors the
/// window's state in before each frame; the fields marked as the UI's are
/// written by the bar for `App` to hand on to the platform after it.
#[derive(Clone, Debug, Default)]
pub(crate) struct WindowFrame {
    pub(crate) maximized: bool,
    pub(crate) fullscreen: bool,
    pub(crate) focused: bool,
    /// Whether the UI draws the window's border: where nothing else frames
    /// the window, and it does not fill the screen.
    pub(crate) border: bool,
    /// The window's corner radius in points, where the window cuts its own
    /// corners (`rendering/graphics/window_corners.rs`) and the border must
    /// follow them. Zero for square corners, or where the system rounds them.
    pub(crate) corner_radius: u8,
    /// Where the system's own window buttons end, from the window's left
    /// edge, in points: macOS keeps its red, yellow and green buttons over
    /// the bar, and the bar's contents start after them. Zero elsewhere.
    pub(crate) leading_inset: f32,
    /// Whether the pointer is over, or pressing, the maximise button. On
    /// Windows the button is hit-tested by the system, for Snap Layouts, so
    /// egui never sees the pointer there and these say what it would have.
    #[cfg_attr(any(target_os = "macos", target_arch = "wasm32"), allow(dead_code))]
    pub(crate) maximize_hovered: bool,
    #[cfg_attr(any(target_os = "macos", target_arch = "wasm32"), allow(dead_code))]
    pub(crate) maximize_pressed: bool,
    /// The UI's: where it drew the maximise button this frame.
    pub(crate) maximize_button: Option<egui::Rect>,
    /// The UI's: the height the workspace tabs' names are centred at, which
    /// the system's window buttons on macOS are centred at too.
    pub(crate) buttons_centre_y: f32,
}

/// A panel that can leave the main window for a window of its own, on the
/// desktop: popped out with the button in its corner, and docked again by
/// closing that window. See `app/panel_windows.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PanelKind {
    Console,
    /// The section view's top-down preview.
    SectionPreview,
}

#[cfg(not(target_arch = "wasm32"))]
impl PanelKind {
    pub(crate) const ALL: [Self; 2] = [Self::Console, Self::SectionPreview];

    /// The name its window goes by.
    pub(crate) fn title(self) -> String {
        match self {
            Self::Console => tr!("panel-console"),
            Self::SectionPreview => tr!("panel-section-preview"),
        }
    }
}

/// Which panels are popped out into windows of their own. Saved with the
/// preferences, so they come back where they were left. The section
/// preview's is not: it goes with the section view, which is not saved
/// either (`EditorState::slice_preview_detached`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct PoppedOutPanels {
    pub(crate) console: bool,
}

/// One popped-out panel's window, as its title bar needs it: mirrored in as
/// the main window's is into [`EditorState::window_frame`].
#[derive(Clone, Debug, Default)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct PanelWindowFrames {
    pub(crate) console: WindowFrame,
    pub(crate) section_preview: WindowFrame,
}

#[cfg(not(target_arch = "wasm32"))]
impl PanelWindowFrames {
    pub(crate) fn get_mut(&mut self, kind: PanelKind) -> &mut WindowFrame {
        match kind {
            PanelKind::Console => &mut self.console,
            PanelKind::SectionPreview => &mut self.section_preview,
        }
    }
}

/// The MCP server (`mcp`), as Preferences > MCP shows it. `App` keeps it in step with the server (`app/mcp.rs`). The browser
/// cannot run one, and leaves it off.
#[derive(Clone, Debug, Default)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct McpState {
    pub(crate) enabled: bool,
    pub(crate) port: u16,
    /// What a client must send as its bearer token.
    pub(crate) token: String,
    pub(crate) status: McpStatus,
}

/// Whether the MCP server is running.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum McpStatus {
    #[default]
    Off,
    Running,
    /// It was switched on but could not start, for this reason (the port in
    /// use, most often).
    Failed(String),
}

/// Something the title bar asks of the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WindowAction {
    /// Move the window with the pointer, the primary button being held.
    Drag,
    /// Resize the window from one of its edges or corners, likewise.
    /// macOS resizes its own window, and has its own buttons.
    #[cfg_attr(any(target_os = "macos", target_arch = "wasm32"), allow(dead_code))]
    Resize(winit::window::ResizeDirection),
    #[cfg_attr(any(target_os = "macos", target_arch = "wasm32"), allow(dead_code))]
    Minimize,
    #[cfg_attr(any(target_os = "macos", target_arch = "wasm32"), allow(dead_code))]
    ToggleMaximize,
    /// Whatever a double-click on a title bar does on this platform.
    TitleDoubleClick,
    /// The system's window menu, at this point in the window.
    ShowMenu(egui::Pos2),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UiCommand {
    Window(WindowAction),
    Haulage {
        project: u32,
        edit: HaulEdit,
    },
    RefreshHaulOverlay,
    StartHaulRoad,
    OpenHaulImport,
    EditHaulProperties,
    FinishHaulRoad,
    /// Hold the selected Layout blocks to nodes at these points, or with
    /// none leave them to the nearest road.
    LinkHaulBlocks(Vec<DVec3>),
    ConvertHaulSelection,
    /// Frame a haul feature: the box from `min` to `max`, padded.
    FrameHaul(DVec3, DVec3),
    NewHaulDestination {
        node: crate::model::haulage::NodeId,
        kind: crate::model::schedule::DestinationKind,
    },
    ExportHaulRoads,

    SetActiveTool(ActiveTool),
    /// Open/close the Drill & Blast pattern builder from its toolbar cell.
    ToggleCreateDrillPattern,
    /// Give the next viewport click to the pattern boundary picker.
    BeginDrillPatternShapePick,
    /// Materialise the exact live preview as a new loaded drillhole dataset.
    CreateDrillPattern {
        name: String,
        collars: Vec<DVec3>,
        depth: f64,
        diameter: f64,
    },
    /// Drop everything selected, and rebuild the geometry that was drawing it
    /// as selected. Switching workspaces sends this: a selection belongs to
    /// the discipline it was made in, and the tabs are not a way of carrying
    /// one across.
    ClearSelection,
    /// Add the ground of these Solids Navigation rows to the open dig order or
    /// blast order, narrowed to one blast when there is one.
    AddToSequence {
        rows: Vec<SolidsViewRow>,
        blast: Option<BlastShapeRef>,
    },
    /// Copy the cut lines selected on a cut step to these benches or flitches.
    CopyCutsTo(Vec<(crate::model::SolidId, BenchSelection)>),
    SetFlyModeEnabled(bool),
    SetSliceModeEnabled(bool),
    NewProject,
    /// Save a never-saved browser project under `name`, from the dialog its
    /// first Save opened.
    #[cfg(target_arch = "wasm32")]
    SaveBrowserProjectAs {
        runtime_id: u32,
        name: String,
    },
    /// Close that dialog without saving, and drop what was waiting on the save.
    #[cfg(target_arch = "wasm32")]
    CancelBrowserProjectSave,
    OpenProject,
    #[cfg(not(target_arch = "wasm32"))]
    ActivateTrackedProject(PathBuf),
    #[cfg(target_arch = "wasm32")]
    ActivateTrackedProject(crate::model::project::ProjectId),
    #[cfg(not(target_arch = "wasm32"))]
    RemoveTrackedProject(PathBuf),
    #[cfg(target_arch = "wasm32")]
    RemoveTrackedProject(crate::model::project::ProjectId),
    /// Open the file manager on the active project's own file. Nothing the
    /// browser can do, so it is not offered there.
    #[cfg(not(target_arch = "wasm32"))]
    ShowProjectInFileManager,
    /// Open the file manager on a remembered project's file, from the
    /// splash's Recent list.
    #[cfg(not(target_arch = "wasm32"))]
    ShowTrackedProjectInFileManager(PathBuf),
    CloseStartupDialog,
    ImportOmfPaths(Vec<PathBuf>),
    ImportDxfPathsInto(Vec<PathBuf>),
    ImportTriangulationPaths(Vec<PathBuf>),
    ImportPointCloudPaths(Vec<PathBuf>),
    ImportRasterPaths(Vec<PathBuf>),
    LoadRaster(RasterTextureId),
    UnloadRaster(RasterTextureId),
    /// Lock/unlock a raster against draping, undraping and deletion.
    ToggleRasterLocked(RasterTextureId),
    RemoveRaster(RasterTextureId),
    DrapeRaster(RasterTextureId),
    UndrapeRaster(RasterTextureId),
    /// Undrape every raster from every triangulation it covers.
    UndrapeAllRasters,
    ClearActiveTriangulationRaster,
    LoadPointCloud(PointCloudId),
    ClosePointCloud(PointCloudId),
    RemovePointCloud(PointCloudId),
    ChooseImportSourceFiles(DataMenu),
    #[cfg(target_arch = "wasm32")]
    ClearBrowserImportSelection(DataMenu),
    ImportCsvBlockModel {
        path: PathBuf,
        mapping: CsvColumnMapping,
    },
    ImportQualityPoints {
        path: PathBuf,
        mapping: crate::model::formats::csv_quality_points::QualityMapping,
    },
    /// Boxed: the selection carries six sets, and every other variant is small.
    ExportOmf(Box<OmfExportSelection>),
    ExportProjectDxf(u32),
    ExportViewportImage,
    ExportLayerDxf(LayerId),
    ExportTriangulationAs(TriangulationId, MeshFormat),
    ExportBlockModelCsv(BlockModelId),
    /// Save the schedule report the Calendar built, as CSV, under a suggested
    /// file name. Boxed: the report text is the payload.
    ExportScheduleReport(Box<(String, String)>),
    /// One drillhole dataset out as the three tables it was read from.
    ExportDrillHoleCsv(DrillHoleId),
    /// One drillhole dataset's corrections out as a worksheet for a senior
    /// to decide on, and the records beside it.
    ExportCorrectionsWorksheet(DrillHoleId),
    #[cfg(not(target_arch = "wasm32"))]
    RequestExit,
    SaveAndExit,
    ExitWithoutSaving,
    CancelExit,
    SaveAndReplaceProject,
    DiscardAndReplaceProject,
    CancelProjectReplacement,
    ConfirmLossyProjectSave,
    CancelLossyProjectSave,
    CreateLayer {
        name: String,
    },
    /// Create a collection under a section, named Collection, Collection (2), etc.
    CreateFolder(SectionKind),
    /// Remove a folder. The items it held return to the section root.
    DeleteFolder {
        section: SectionKind,
        folder: FolderId,
    },
    /// Delete a folder and everything in it, as one undo step.
    DeleteFolderAndContents {
        section: SectionKind,
        folder: FolderId,
    },
    /// Move an item into a collection of `section`, or to that section's root
    /// with `None`.
    ///
    /// `section` is where the item is going, which need not be where it is:
    /// any section admitting the member's kind may hold it.
    MoveToFolder {
        member: FolderMember,
        section: SectionKind,
        folder: Option<FolderId>,
    },
    /// Add a product to the Drill & Blast palette, as the New Product dialog
    /// filled it in.
    AddDelayProduct {
        delay_ms: u32,
        name: String,
        color: egui::Color32,
    },
    /// Drop one stored product from that palette.
    DeleteDelayProduct(DelayProductId),
    /// Add a field to the Solids Reserves setup's Field List, as the New
    /// Field dialog filled it in.
    AddReserveField {
        name: String,
        aggregation: crate::model::ReserveAggregation,
    },
    RequestDeleteReserveField(crate::model::ReserveFieldId),
    DeleteReserveField(crate::model::ReserveFieldId),
    /// Add a field named after a block model column, mapped onto that column
    /// in every block model that has one by that name.
    AddReserveFieldFromColumn {
        column: String,
        categorical: bool,
    },
    /// Change how a field combines: summed, or averaged by a Sum field.
    SetReserveFieldAggregation {
        field: crate::model::ReserveFieldId,
        aggregation: crate::model::ReserveAggregation,
    },
    /// Map one block model's own column, or a constant, onto one Reserves
    /// field. `None` clears an existing mapping.
    SetReserveMapping {
        block_model: BlockModelId,
        field: crate::model::ReserveFieldId,
        source: Option<crate::model::block_model::ReserveMappingSource>,
    },
    /// Opt one block model in or out of the project's Reserves.
    SetReserveModelIncluded {
        block_model: BlockModelId,
        included: bool,
    },
    /// Add a solid to the Solids setup, as the New Solid dialog filled it in.
    AddSolid {
        name: String,
        kind: crate::model::SolidKind,
        surface: Option<TriangulationId>,
        topography: Option<TriangulationId>,
        block_model: Option<BlockModelId>,
    },
    /// Clear a blast's stored name so it is numbered automatically again.
    ResetBlastName(BlastShapeRef),
    SelectBlast(Option<BlastShapeRef>),
    SelectDigBlock(BlastShapeRef),
    DeleteSolid(crate::model::SolidId),
    /// Add the solid currently being previewed to the project as a
    /// triangulation, so it can be rendered, edited and saved like any other.
    SaveSolidPreviewToProject,
    /// Return the Solids preview to the orbit it opens at.
    ResetSolidPreviewView,
    /// Ask for one block model's whole-model reserve statistics again, after
    /// a scan that failed or could not load its inputs.
    RecomputeReserveStats(BlockModelId),
    /// Reset pipeline status and rerun from the first step through this stage.
    RunPlanningStage(SolidsStep),
    /// Reset pipeline status and rerun all six stages.
    RunAllPlanningStages,
    /// Stop a run in flight, leaving completed stages alone.
    CancelPlanningRun,
    /// Reset the Schedule Setup pipeline and rerun from its first step through
    /// this one.
    RunScheduleStage(ScheduleStep),
    /// Solve from hour zero through one more day than the held current
    /// result, or through day one when there is none.
    RunSchedulePeriod,
    /// Solve from hour zero through the planning end day.
    RunAllSchedulePeriods,
    /// Look for a better schedule than the hourly one over the held
    /// result's horizon, with the whole-horizon optimiser.
    ImproveSchedule,
    /// Stop a schedule run in flight. The held result is untouched.
    CancelScheduleCalculation,
    /// End the Improve run in flight early and publish the best schedule it
    /// has found.
    FinishImprove,
    /// Put away the progress card of an Improve run that has ended.
    CloseImproveProgress,
    /// Reset the Schedule Setup pipeline and rerun every step.
    RunAllScheduleStages,
    /// Stop a Schedule Setup run in flight. A cancelled run publishes nothing:
    /// whatever result the last completed run left stands untouched.
    CancelScheduleRun,
    /// Reset the Haulage Setup pipeline and rerun from its first step through
    /// this one.
    RunHaulageStage(HaulageStep),
    RunAllHaulageStages,
    /// Turn the Auto switches on or off, in the active project.
    SetAutoRun(crate::model::schedule::AutoRun),
    /// Ask where to save Animate's video, then record it.
    ExportVideo(VideoExportRequest),
    /// Stop a video recording and discard what it wrote.
    CancelVideoExport,
    CancelHaulageRun,
    /// Stop the running task with this ticket, from the status bar's list.
    CancelTask(u64),
    /// One edit to a project's loader fleet.
    ///
    /// Addressed rather than implicit: `project` is the runtime id of the
    /// project whose fleet the UI drew this from, and the handler refuses it
    /// if that is no longer the project being edited. Ids alone could not
    /// tell the two apart - a fresh project numbers its first class `0` as
    /// well.
    Schedule {
        project: u32,
        edit: ScheduleEdit,
    },
    /// Change one field of a solid from its property table.
    UpdateSolid {
        solid: crate::model::SolidId,
        edit: crate::model::SolidEdit,
    },
    /// Measure several solids against one topography at once: a new survey
    /// replacing the surface they were cut from.
    SetSolidsTopography {
        solids: Vec<crate::model::SolidId>,
        topography: Option<crate::model::triangulation::TriangulationId>,
    },
    /// Apply or remove one collar's initiation delay after its dialog closes.
    SetInitiation {
        target: DrillHoleRef,
        delay_ms: Option<u32>,
    },
    /// Add a charge product, or replace the one named `original`.
    SaveChargeProduct {
        original: Option<String>,
        product: crate::model::blast::ChargeProduct,
    },
    /// Add a loading rule, or replace the one named `original`.
    SaveChargeRule {
        original: Option<String>,
        rule: crate::model::blast::ChargeRule,
        /// Also reload the active pattern's holes that were loaded with it.
        reload: bool,
    },
    DeleteBlastLibraryItem(BlastLibraryItem),
    /// Load holes of a dataset with the named rule, or unload them with
    /// `None`.
    ChargeHoles {
        dataset: crate::model::drill_hole::DrillHoleId,
        holes: Vec<usize>,
        rule: Option<String>,
    },
    FinishPolyClose,
    CommitStrokeOpen,
    /// Give back the last vertex of the string being drawn.
    RemoveLastStrokeVertex,
    OpenNextVertexPanel,
    /// Arm Move for dragging a vertex, unless it is armed already.
    ArmDragVertex,
    OpenNudgePanel,
    /// Raise the vertex Move holds by this many metres; negative lowers it.
    NudgeHeldVertex(f64),
    /// Fill Segment's spacing in metres, kept with the active project.
    SetFillSegmentSpacing(f64),
    /// Take the next two clicks as a run of an existing string to copy.
    ArmCopyAlongString,
    /// Take the next click as the end of a string to draw on from.
    ArmCarryOnString,
    /// Take the next click as the vertex a string is redrawn from.
    ArmRedrawRun,
    /// Add this point to the string being drawn.
    AddTypedStrokeVertex(DVec3),
    /// Add the vertex a step from the last: bearing and dip in degrees,
    /// distance on the level in metres.
    AddStrokeVertexAlongBearing {
        bearing: f64,
        distance: f64,
        dip: f64,
    },
    CommitCircleTypedRadius,
    CancelOffset,
    ConfirmDrapeSelection,
    CancelRelimit,
    /// Frame everything visible from square on. Sliced, square on means the
    /// section plane, and the mode is kept - the section is the view.
    ResetView,
    /// Arm a click that fixes the centre of rotation, or release the one that is set.
    ToggleRotationCentre,
    /// The grid button: the RL grid in a section, the XY grid in plan.
    SetGridShown(bool),
    /// Surface Lines on Section: flip the switch.
    ToggleSectionSurfaceLines,
    /// Save Surface Lines as Strings: the drawn lines to a new layer.
    SaveSectionSurfaceLines,
    SetTopologyWireframes(bool),
    SetTopologyContours(bool),
    SetShowPoints(bool),
    /// Presentation shading over the scene pass. Native only.
    #[cfg(not(target_arch = "wasm32"))]
    SetCinematicEnabled(bool),
    SetStandardView(StandardView),
    OpenPreferences,
    ApplyPreferences(PreferencesDraft),
    SetPlanningView(PlanningView),
    FocusScheduleAnimationSolid(crate::model::SolidId),
    OpenSurveyDefinitions,
    OpenSurveyTransform,
    /// Move items and design objects from one coordinate system to another.
    TransformSurvey {
        entities: Vec<SceneEntityId>,
        from: Option<String>,
        to: Option<String>,
    },
    /// Write one coordinate system to the config, replacing `target` if it
    /// names an existing system and adding one otherwise. The edit travels
    /// with the command so switching rows mid-edit cannot drop it.
    SaveSurveyDefinition {
        target: Option<String>,
        definition: crate::model::survey::SystemDefinition,
    },
    DeleteSurveyDefinition(String),
    /// Mark one saved system as the site's mine coordinate system, or the
    /// reference frame with `None`.
    SetSurveyLocalSystem(Option<String>),
    /// Select one explorer row. Every row in the tree sends this, whatever it
    /// names, and `App` reads the modifiers to decide whether the click
    /// replaces the selection, adds the row to it or takes the run between
    /// two. The tools that run on a selection are reached this way as well as
    /// from the viewport.
    SelectExplorerRow(ExplorerRow),
    /// Switch the UI language from the status bar's picker. Applied live and
    /// saved into the config, exactly as any other preference is.
    SetLanguage(crate::i18n::LanguageChoice),
    /// Change the borehole log's trace colours or scales. Applied live and
    /// saved into the config, exactly as any other preference is.
    SetWellLogStyle(crate::ui::widgets::log_traces::WellLogStyle),
    /// Flip one view preference from the View menu. The application reads the
    /// current value rather than the UI sending one, so the row and the
    /// Interface tab cannot disagree about what is being toggled.
    ToggleViewOption(ViewToggle),
    /// Pop a panel out into a window of its own (`true`), or dock it back.
    SetPanelPoppedOut(PanelKind, bool),
    /// Switch the MCP server on or off.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    SetMcpEnabled(bool),
    /// Move the MCP server to another port.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    SetMcpPort(u16),
    /// The read-only save dialog's Save As (an OMF 2 file, for an OMF 1
    /// project).
    ReadOnlySaveAs,
    /// The read-only save dialog's Take Over and Save.
    #[cfg(not(target_arch = "wasm32"))]
    TakeOverAndSave,
    CancelReadOnlySave,
    /// Preferences > Data: pick an OMF file to reference.
    #[cfg(not(target_arch = "wasm32"))]
    ChooseDataReference,
    RemoveDataReference(crate::model::project::ReferenceId),
    ReloadDataReference(crate::model::project::ReferenceId),
    /// Make a layer or item shown from a data reference the project's own.
    BringIntoProject(crate::app::data_references::ReferencedRef),
    /// Bring something a data reference shows into the project, into
    /// `section`'s root (`folder` `None`) or one of its collections: what
    /// dragging it out onto the project's rows does.
    BringIntoProjectAt {
        target: crate::app::data_references::ReferencedRef,
        section: crate::model::SectionKind,
        folder: Option<crate::model::FolderId>,
    },
    SaveProject,
    #[cfg(not(target_arch = "wasm32"))]
    SaveProjectAs(u32),
    SaveAndCloseProject(u32),
    CloseProjectForce(u32),
    CancelCloseProject,
    #[cfg(not(target_arch = "wasm32"))]
    DiscardProjectChanges(u32),
    #[cfg(not(target_arch = "wasm32"))]
    RequestDiscardLayerChanges(LayerId),
    #[cfg(not(target_arch = "wasm32"))]
    DiscardLayerChanges(LayerId),
    RequestDeleteLayer(LayerId),
    DeleteLayer(LayerId),
    /// Open the destructive-deletion confirmation for a non-layer explorer item.
    RequestDeleteItem(RenameTarget),
    DuplicateLayer(LayerId),
    RenameItem {
        target: RenameTarget,
        new_name: String,
    },
    BeginRenameItem(RenameTarget),
    /// Preview the move delta without committing (updates the live document view).
    PreviewMoveDelta(DVec3),
    /// Apply a world-space delta to all selected objects.
    ApplyChamfer,
    CancelChamfer,
    ApplyBezier,
    CancelBezier,
    ApplyMoveDelta(DVec3),
    CancelMoveDelta,
    /// Preview a Rotate Collar turn without committing it.
    PreviewCollarRotation(crate::model::drill_hole::CollarRotation),
    /// Settle whatever turn the tool is previewing onto the undo stack - the
    /// delta a ring drag built, or the angles the panel was typed to. Which of
    /// the two it is, is the tool's own business, so this carries neither.
    ApplyCollarRotation,
    CancelCollarRotation,
    LoadLayer(LayerId),
    UnloadLayer(LayerId),
    /// The explorer's eye on a layer: hide it while leaving it loaded, or
    /// show it, loading it first when it is unloaded.
    SetLayerVisible(LayerId, bool),
    /// The same for a project item.
    SetItemVisible(crate::model::ItemRef, bool),
    /// Ask before deleting several explorer rows at once; carries the
    /// commands that delete each.
    RequestDeleteRows(Vec<UiCommand>),
    /// Lock/unlock every object on a design layer against selection and editing.
    ToggleLayerLocked(LayerId),
    /// Lock/unlock one scene entity against selection and editing.
    ToggleEntityLocked(SceneEntityId),
    /// Show or hide every loaded item in one explorer section.
    SetSectionVisible(ExplorerSection, bool),
    /// Show or hide everything filed in one explorer folder (collection).
    SetFolderVisible {
        section: SectionKind,
        folder: FolderId,
        visible: bool,
    },
    /// Lock or unlock every loaded item in one explorer section.
    SetSectionLocked(ExplorerSection, bool),
    SelectAllObjectsInLayer(LayerId),
    CloseTriangulation(TriangulationId),
    /// Batch variants - produce a single history entry for multi-select changes.
    BatchSetObjectColor(Vec<ObjectId>, ObjectColor),
    BatchSetPolylineClosed(Vec<ObjectId>, bool),
    BatchSetObjectFill(Vec<ObjectId>, FillStyle),
    BatchSetPolylineLineWeight(Vec<ObjectId>, f32),
    MoveObjectsToLayer {
        object_ids: Vec<ObjectId>,
        target_layer: LayerId,
        copy: bool,
    },
    BatchSetAxisValue(Vec<ObjectId>, Axis, f64),
    CommitTextEdit(ObjectId, String, f64, f64, [f32; 4]),
    CancelTextEdit,
    SetTriangulationColor(TriangulationId, [f32; 4]),
    CloseCanvasContextMenu,
    /// Remember a menu function as just used.
    NoteRecentFunction(MenuRow),
    /// Point an open tool at the item chosen in its dialog.
    SetToolSubject(ToolSubject),
    /// Open the Rain Simulation dialog.
    OpenWaterSimulation,
    /// Run a storm over a surface, in a tab of its own.
    RunWaterSimulation {
        surface: TriangulationId,
        settings: crate::model::water::WaterSettings,
    },
    /// Open the Simplify dialog.
    OpenSimplifyTriangulation,
    /// Thin a surface to fewer triangles, as a new surface.
    SimplifyTriangulation {
        surface: TriangulationId,
        /// The share of the triangles to stop at, 0 to 1.
        keep: f64,
        max_deviation: Option<f64>,
        name: String,
        unload_source: bool,
    },
    /// Close a water run's tab, which discards the run.
    CloseWaterRun(u64),
    /// Hide a tool's dialog and select its input in the viewport.
    BeginSelectionPick(SelectionPickTool),
    /// Hand the picked selection to the tool.
    FinishSelectionPick,
    /// Put the pick down and the selection back as it was.
    CancelSelectionPick,
    /// Empty the selection being picked.
    ClearSelectionPick,
    LoadTriangulation(TriangulationId),
    LoadBlockModel(BlockModelId),
    CloseBlockModel(BlockModelId),
    RemoveBlockModel(BlockModelId),
    LoadPrismoidGrid(PrismoidGridId),
    ClosePrismoidGrid(PrismoidGridId),
    RemovePrismoidGrid(PrismoidGridId),
    SetBlockModelColorVariable {
        id: BlockModelId,
        variable: String,
    },
    /// Replace the active variable's colormap wholesale. The legend edits a
    /// copy and hands the whole thing back, so one command covers moving a
    /// boundary, recolouring a band, and switching colormap kind.
    SetBlockModelColorTransfer {
        id: BlockModelId,
        transfer: ColorTransferFunction,
    },
    /// Discard the active variable's ramp and rebuild it from the data.
    ResetBlockModelColorTransfer {
        id: BlockModelId,
    },
    SetBlockModelSlice {
        id: BlockModelId,
        slice: Option<crate::model::block_model::BlockModelSlice>,
    },
    ImportDrillHole(DrillHoleSource),
    LoadDrillHole(DrillHoleId),
    CloseDrillHole(DrillHoleId),
    RemoveDrillHole(DrillHoleId),
    OpenDrillHoleColorDialog(DrillHoleId),
    /// Link a geophysics CSV to a loaded drillhole dataset, replacing any
    /// link it has.
    LinkGeophysics(DrillHoleId),
    OpenReferencePoints,
    OpenReferenceSurface,
    /// A new triangulation from the selected points the command was opened
    /// on, made to pass through the selected open strings, clipped to an
    /// optional closed-string extent, gridded at `spacing` metres.
    BuildReferenceSurface {
        points: Vec<ObjectId>,
        controls: Vec<ObjectId>,
        extent: Option<ObjectId>,
        spacing: f64,
        name: String,
    },
    OpenThicknessPoints,
    /// Ask for a measured pairs file for the open thickness points dialog.
    ChooseThicknessPairs,
    /// A new set of thickness points for the seam chosen, measured against
    /// `surface`, on `holes` (none: every loaded hole holding the section),
    /// with the measured pairs given, if any.
    MakeThicknessPoints {
        surface: TriangulationId,
        holes: Vec<DrillHoleRef>,
        field: String,
        target: crate::model::drill_hole::ReferenceTarget,
        side: crate::model::drill_hole::ReferenceSide,
        pairs: Option<PairsFile>,
        /// Then make the seam's other surface from the run.
        then_surface: bool,
    },
    OpenSeamSurface,
    /// The seam's other surface, hung from `surface` by its latest
    /// thickness points.
    MakeSeamSurface {
        surface: TriangulationId,
    },
    /// Show again the table of a thickness points layer made this session.
    ShowThicknessTable {
        runtime_id: u32,
        layer: crate::model::LayerId,
    },
    /// Show again the thickness grid behind a surface Thickness Surfaces
    /// made this session.
    ShowSeamTable(TriangulationId),
    /// Show again the table of the run that made a misfit layer this session.
    ShowHoleMisfitTable {
        runtime_id: u32,
        layer: crate::model::LayerId,
    },
    /// Open the Modelling Settings dialog on the active project.
    OpenModellingSettings,
    /// The project's modelling settings, whole, sent only when valid.
    SetModellingSettings(crate::model::project::ModellingSettings),
    /// One point per hole at the chosen boundary of a working section, as a
    /// new layer, on the holes the command was opened on.
    BuildReferencePoints {
        holes: Vec<DrillHoleRef>,
        field: String,
        target: crate::model::drill_hole::ReferenceTarget,
        side: crate::model::drill_hole::ReferenceSide,
    },
    /// One point per hole at its collar, as a new layer, on the holes the
    /// command was opened on.
    BuildCollarPoints {
        holes: Vec<DrillHoleRef>,
    },
    /// Sends one named hole to the inspector and shows the panel, bypassing
    /// the lock since this is an explicit request.
    InspectDrillHole(DrillHoleRef),
    SetDrillHoleColorField {
        id: DrillHoleId,
        field: Option<String>,
    },
    SetDrillHoleColorPreset {
        id: DrillHoleId,
        preset: DrillColorPreset,
    },
    /// How wide a dataset's holes are drawn: a multiple of the drilled
    /// diameter, and the narrowest the eye is ever shown.
    SetDrillHoleWidth {
        id: DrillHoleId,
        radius_scale: f64,
        min_pixel_diameter: f32,
    },
    /// Switch a dataset between a true-diameter cylinder and a string with
    /// discs.
    SetDrillHoleStyle {
        id: DrillHoleId,
        style: DrillHoleStyle,
    },
    /// The disc diameter and string width used when a dataset is drawn as
    /// string and discs.
    SetDrillHoleDiscs {
        id: DrillHoleId,
        disc_diameter: f64,
        string_pixel_width: f32,
    },
    SetDrillHoleColorStops {
        id: DrillHoleId,
        stops: Vec<DrillColorStop>,
    },
    SetDrillHoleCategoryColors {
        id: DrillHoleId,
        categories: Vec<DrillCategoryColor>,
    },
    /// Rename a seam, proposing one value correction per interval renamed.
    RenameSeam {
        dataset: DrillHoleId,
        field: String,
        from: String,
        to: String,
        scope: crate::model::drill_hole::RenameScope,
        reason: String,
    },
    /// Move a roof or floor of one interval of one hole, proposing one
    /// boundary correction; a touching interval on the other side follows.
    MoveBoundary {
        dataset: DrillHoleId,
        edit: crate::model::drill_hole::BoundaryMove,
        reason: String,
    },
    /// Insert an interval into one hole, proposing its insertion and the
    /// trims and split it makes as one undo step.
    InsertInterval {
        dataset: DrillHoleId,
        edit: crate::model::drill_hole::IntervalInsert,
        reason: String,
    },
    /// Take one interval of one hole out of the interpreted data, every field
    /// it holds with it, proposing one deletion correction as one undo step.
    DeleteInterval {
        dataset: DrillHoleId,
        edit: crate::model::drill_hole::IntervalDelete,
        reason: String,
    },
    /// Replace one categorical field's strat column, top first, as one undo
    /// step.
    SetStratColumn {
        id: DrillHoleId,
        field: String,
        codes: Vec<String>,
    },
    /// Work out the order most holes give one categorical field's codes and
    /// the holes that disagree; an empty strat column is filled with it.
    CheckStratColumn {
        id: DrillHoleId,
        field: String,
    },
    /// Slide one hole's names one run along the hole, every run or, with
    /// `from`, the clicked interval's run and those on the side the names
    /// move to, proposing one value correction per interval renamed.
    ShiftStratColumn {
        dataset: DrillHoleId,
        hole: usize,
        field: String,
        direction: crate::model::drill_hole::ShiftDirection,
        from: Option<usize>,
        reason: String,
    },
    /// Replace a dataset's working sections, every field's, as one undo step.
    SetDrillHoleWorkingSections {
        id: DrillHoleId,
        sections: Vec<crate::model::drill_hole::WorkingSection>,
    },
    /// Colour a dataset by the working sections of one categorical field.
    SetDrillHoleColorByWorkingSection {
        id: DrillHoleId,
        field: String,
    },
    /// Open Create Block Model on the selected drill holes. Like the other
    /// select-first tools it takes its input from the scene selection, so the
    /// command carries nothing.
    /// Show the Optimization scenarios list.
    OpenOptimizationScenarios,
    /// Start a new scenario in the editor, hiding the list.
    AddOptimizationScenario,
    /// Open the scenario with this id in the editor, hiding the list.
    EditOptimizationScenario(u64),
    /// Keep the edited scenario and hand the scenarios to the project. The editor stays
    /// open unless `then_close`.
    SaveOptimizationScenario {
        scenario: Box<OptimizationScenario>,
        then_close: bool,
    },
    /// Open the global constants in place of the optimization dialog that asked.
    OpenOptimizationConstants,
    /// Keep the edited global constants and hand the scenarios to the
    /// project. The window stays open unless `then_close`.
    SaveOptimizationConstants {
        rows: Vec<ConstantsRow>,
        then_close: bool,
    },
    DeleteOptimizationScenario(u64),
    /// Write every scenario to a JSON file the user chooses.
    ExportOptimizationScenarios,
    /// Add the scenarios in a JSON file the user chooses to the list.
    ImportOptimizationScenarios,
    /// Choose the folder the reports are written to.
    ChooseOptimizationReportsFolder,
    /// Save the report the Results window shows as a CSV file the user chooses.
    ExportOptimizationReport,
    /// Read an optimization report CSV into the Results window.
    OpenOptimizationReport,
    /// Write the Results table's column choices (with the scenarios).
    SaveOptimizationReportColumns,
    /// The answer to "load the unloaded inputs?": load them and go on, or not.
    ConfirmOptimizationLoad(bool),
    /// Copy scenario `id` into a new one beside it that runs just these
    /// revenue factors, typed in (the Results window's filtered shells).
    CopyScenarioWithShells {
        id: u64,
        factors: Vec<f64>,
    },
    /// Hide everything but the scenario's block model, show it in plan view
    /// and wait for a click that sets the directional shells' starting point.
    BeginShellStartPick,
    /// Copy a scenario into a new one beside it, with an amended name.
    DuplicateOptimizationScenario(u64),
    /// Run the saved scenario with this id (queued if enough are running).
    RunOptimizationScenario(u64),
    /// Stop the scenario's run, or take it out of the queue.
    CancelOptimizationScenario(u64),
    RenameOptimizationScenario {
        id: u64,
        name: String,
    },
    /// Start a new schedule of scenario `parent` in the schedule editor.
    AddNpvSchedule(u64),
    /// Open a schedule in the schedule editor.
    EditNpvSchedule {
        parent: u64,
        id: u64,
    },
    /// Keep the edited schedule in its scenario and hand the scenarios to the
    /// project. The editor stays open unless `then_close`.
    SaveNpvSchedule {
        parent: u64,
        schedule: Box<crate::model::npv_schedule::NpvSchedule>,
        then_close: bool,
    },
    DeleteNpvSchedule {
        parent: u64,
        id: u64,
    },
    /// Copy a schedule to a new one right after it, in the same scenario.
    DuplicateNpvSchedule {
        parent: u64,
        id: u64,
    },
    RenameNpvSchedule {
        parent: u64,
        id: u64,
        name: String,
    },
    /// Move a schedule from scenario `from` to scenario `to` (dropped there).
    MoveNpvSchedule {
        id: u64,
        from: u64,
        to: u64,
    },
    /// Copy a schedule of scenario `from` into scenario `to` (dropped there).
    CopyNpvScheduleTo {
        id: u64,
        from: u64,
        to: u64,
    },
    /// Run a schedule on its scenario's run of this session.
    RunNpvSchedule {
        parent: u64,
        id: u64,
    },
    /// Run every schedule of this scenario, side by side.
    RunAllNpvSchedules(u64),
    /// Play a schedule's mining on its block model (the playback deck).
    PlayNpvScheduleAnimation {
        parent: u64,
        id: u64,
    },
    /// Show the playback deck's step on the block model.
    ApplyFieldAnimation,
    /// Open the schedule Results window on a schedule's last run.
    OpenNpvScheduleResults {
        parent: u64,
        id: u64,
    },
    /// Save the schedule Results window's CSV files where the user picks.
    ExportNpvScheduleReport,
    /// Read a schedule's periods CSV into the Results window.
    OpenNpvScheduleReport,
    /// Keep the schedule Results tables' column choices, with the scenarios.
    SaveNpvScheduleColumns,
    /// A copy of schedule `id` mining the shells of `factors` as its pushbacks.
    NpvScheduleFromPushbacks {
        parent: u64,
        id: u64,
        factors: Vec<f64>,
    },
    /// Close the playback deck, putting the view back.
    CloseFieldAnimation,
    OpenCreateBlockModel,
    ExecuteCreateBlockModel {
        drill_hole_id: DrillHoleId,
        /// Only these holes' intervals, or every hole when `None`.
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
    },
    OpenCreateOreTriangulation,
    ExecuteCreateOreTriangulation {
        block_model_id: BlockModelId,
        variable: String,
        mode: OreFilterMode,
        min: f64,
        max: f64,
        name: String,
    },
    RemoveTriangulation(TriangulationId),
    HideSelection,
    /// Show again every object of the active project hidden from the canvas,
    /// whichever layer holds it, as one undo step.
    UnhideAll,
    /// Show every design object hidden on its own, leaving hidden layers and items alone.
    ShowAllHidden,
    ZoomToExtents,
    /// Dialog "Apply" pressed - begin the canvas side-pick phase.
    BeginOffsetPick {
        object_ids: Vec<ObjectId>,
        /// Absolute horizontal offset distance (sign determined by cursor).
        horiz_dist: f64,
        /// Z shift to apply to all new vertices.
        z_delta: f64,
        /// When set, overrides `horiz_dist`/`z_delta`: project each vertex
        /// individually along `(tan_angle, target_rl)` so it lands flat at
        /// `target_rl` (angled batter projection to an absolute RL).
        project_to_rl: Option<(f64, f64)>,
        /// Clamp each offset vertex to the first visible triangulation hit
        /// between the source vertex and the requested offset endpoint.
        collide_with_triangulation: bool,
    },
    RelimitLineResize {
        source_id: ObjectId,
        mode: RelimitMode,
        value: f64,
    },
    /// Triggers the app to select the first valid polyline from the selection and open the offset
    /// dialog.
    OpenOffsetDialog,
    /// Triggers the app to select the first valid line from the selection and open the relimit
    /// dialog.
    OpenRelimitDialog,
    /// Open the Create Triangulation main dialog.
    OpenCreateTriangulation,
    /// Open the Move to dialog that sets one axis of every selected object.
    OpenMoveToAxisDialog(Axis),
    /// Insert vertices at every plan-view crossing between selected polylines,
    /// or start picking them when fewer than two are selected.
    InsertPointsAtIntersections,
    /// Reverse the direction of every selected polyline.
    ReverseSelectedStrings,
    /// Arm Drape so that strings follow the surface between their vertices.
    ArmDrapeAlongTriangles,
    /// Insert vertices at every plan-view crossing between these polylines:
    /// the MCP server's, where the window works on its selection.
    #[cfg(not(target_arch = "wasm32"))]
    InsertPointsAtCrossings {
        object_ids: Vec<ObjectId>,
    },
    /// Open the elevation input for inserting vertices into selected polylines.
    OpenInsertPointAtElevationDialog,
    /// Take up the Pit Design tool: on the pit design selected, or on a
    /// closed polyline selected, which becomes one.
    OpenPitDesign,
    /// Done with the pit in Pit Design's panel: the tool is put down.
    FinishPitDesign,
    /// Turn a pit design object into polylines.
    ExplodePitDesign(ObjectId),
    /// Wait for a click on a closed polyline, a new Pit Design slope
    /// region's outline.
    BeginPitRegionPick,
    /// What the pointer rests on in Pit Design's checks and bench table,
    /// for the viewport to pick out.
    PitDesignHover(crate::ui::dialogs::pit_design::PitHover),
    /// Turn the view to one of Pit Design's flags, by its place in the
    /// preview's design.
    FramePitFlag(usize),
    /// Insert vertices where selected polylines cross an elevation.
    InsertPointsAtElevation {
        object_ids: Vec<ObjectId>,
        elevation: f64,
    },
    /// Open Thin Strings on the selected strings.
    OpenThinStringsDialog,
    /// Preview Thin Strings at a new tolerance.
    SetThinTolerance(f64),
    /// Drop the vertices each string does not need within `tolerance`.
    ThinStrings {
        object_ids: Vec<ObjectId>,
        tolerance: f64,
    },
    /// Open the spacing input for densifying selected polylines.
    OpenInsertPointAtSpacingDialog,
    /// Insert vertices so no selected polyline segment exceeds `spacing`.
    InsertPointsAtSpacing {
        object_ids: Vec<ObjectId>,
        spacing: f64,
    },
    /// Open the tolerance input for rounding the corners of selected strings.
    OpenSmoothStringsDialog,
    /// Round the corners of the strings, each within `tolerance`.
    SmoothStrings {
        object_ids: Vec<ObjectId>,
        tolerance: f64,
    },
    /// Run CDT on the supplied object list and add the result as a loaded triangulation.
    ExecuteCreateTriangulation {
        name: String,
        object_ids: Vec<ObjectId>,
        surface_type: TriSurfaceType,
    },
    /// Retry a failed Create Triangulation with breakline endpoints welded
    /// at the coarse (cm-scale) tolerance the failure dialog offered.
    ExecuteCreateTriangulationWithWeld {
        name: String,
        object_ids: Vec<ObjectId>,
        surface_type: TriSurfaceType,
    },
    /// Retry a failed terrain triangulation by enforcing the higher edge at
    /// conflicting plan-view crossings and omitting the lower edge segment.
    ExecuteCreateTriangulationUpperSurface {
        name: String,
        object_ids: Vec<ObjectId>,
        surface_type: TriSurfaceType,
        coarse_weld: bool,
    },
    /// Open the point cloud terrain TIN dialog (Survey menu).
    OpenPointCloudTin,
    /// Reconstruct a terrain TIN from a point cloud.
    ExecutePointCloudTin {
        cloud_id: PointCloudId,
        params: crate::app::commands::triangulation::TerrainTinParams,
    },
    /// Open the "Join Point Clouds" dialog (Point Cloud menu).
    OpenPointCloudJoin,
    /// Concatenate several loaded clouds into one new cloud.
    ExecutePointCloudJoin {
        cloud_ids: Vec<PointCloudId>,
        name: String,
        /// Delete the sources from the project once the join lands.
        remove_sources: bool,
    },
    /// Open the "Classify Point Clouds" dialog (Point Cloud menu).
    OpenPointCloudClassify,
    /// Classify ground and noise in each cloud, rewriting its codes in place.
    ExecutePointCloudClassify {
        cloud_ids: Vec<PointCloudId>,
        params: crate::model::ground_filter::GroundFilterParams,
    },
    /// User confirmed deletion of all selected objects via the confirm dialog.
    ConfirmDeleteSelection,
    /// Open the "Cut Triangulation by Polyline" dialog.
    OpenCutTriangulationByPolyline,
    /// Enter polyline-pick mode for the cut-by-polyline tool.
    /// Execute the clip against the polyline boundary in XY.
    ExecuteCutTriangulationByPolyline {
        tri_id: TriangulationId,
        polyline_id: ObjectId,
        mode: TriPolylineClipMode,
        name: String,
        /// Unload the source surface once the clip lands.
        unload_source: bool,
    },
    /// Open the "Cut Triangulation by Z Range" dialog.
    OpenCutTriangulationByZ,
    /// Execute the Z-range cut, clipping faces at the boundary planes.
    ExecuteCutTriangulationByZ {
        tri_id: TriangulationId,
        z_min: f64,
        z_max: f64,
        name: String,
        /// Unload the source surface once the slice lands.
        unload_source: bool,
    },
    /// Open the "Clip to Surface" dialog, on the seam's two surfaces when
    /// the selection holds exactly two.
    OpenCutTriangulationToSurface,
    /// Clip the seam whose roof and floor are `targets` to the limits, Keep
    /// below first, into a new roof, floor and solid on the same lattice.
    ExecuteCutTriangulationToSurface {
        targets: Vec<TriangulationId>,
        upper: Option<TriUpperCut>,
        lower: Option<TriLowerCut>,
    },
    /// Open the "Trim to Topology" dialog.
    OpenCutTriangulationBySurface,
    /// Open the Build Solid from Surfaces tool.
    OpenBuildSolidFromSurfaces,
    /// Open the Build Prismoid Grid tool.
    OpenBuildPrismoidGrid,
    /// Build a prismoid grid between a roof surface and a floor surface,
    /// each prismoid `step` of their cells along a side.
    ExecuteBuildPrismoidGrid {
        roof_id: TriangulationId,
        floor_id: TriangulationId,
        step: std::num::NonZeroUsize,
        name: String,
    },
    /// Open the Build Strata tool.
    OpenBuildStrata,
    /// Build a prismoid grid for every interval between neighbouring
    /// horizons, each a surface and its name, listed top first.
    ExecuteBuildStrata {
        horizons: Vec<(TriangulationId, String)>,
        intervals: Vec<String>,
        step: std::num::NonZeroUsize,
        name: String,
    },
    /// Open Create Block Model from Prismoid Grid with the loaded prismoid
    /// grids selected ticked.
    OpenCreateBlockModelFromPrismoidGrid,
    /// Create one block model from `grids`.
    CreateBlockModelFromPrismoidGrids(Vec<PrismoidGridId>),
    /// Open Add Qualities, on the one prismoid grid selected if any.
    OpenAddPrismoidQualities,
    /// Read quality surfaces into a prismoid grid's cells, `density` as its
    /// density.
    ExecuteAddPrismoidQualities {
        grid: PrismoidGridId,
        surfaces: Vec<TriangulationId>,
        density: Option<TriangulationId>,
    },
    /// Open Prismoid Grid to Surface, on the one prismoid grid selected if
    /// any.
    OpenPrismoidGridToSurface,
    /// Make a surface whose height is one of a prismoid grid's values, or
    /// its vertical thickness with `None`, marked as that quality.
    ExecutePrismoidGridToSurface {
        grid: PrismoidGridId,
        value: Option<String>,
        name: String,
    },
    /// Open Difference between Prismoid Grids, on the one or two prismoid
    /// grids selected if any.
    OpenDifferencePrismoidGrids,
    /// Keep `grid` less `other`, cell by cell, as a value named `name` on
    /// `grid`: one of their values, or vertical thickness with `None`.
    ExecuteDifferencePrismoidGrids {
        grid: PrismoidGridId,
        other: PrismoidGridId,
        value: Option<String>,
        name: String,
    },
    /// Open Misfit at Holes, on the one prismoid grid selected if any, with
    /// any holes and quality points selected beside it.
    OpenHoleMisfit,
    /// List `grid` less the picks of the seam at `holes` (none: every
    /// loaded hole), and less the values of `quality_points`. Without a
    /// seam (its field and target), the quality points alone.
    ExecuteHoleMisfit {
        grid: PrismoidGridId,
        holes: Vec<DrillHoleRef>,
        quality_points: Vec<ObjectId>,
        seam: Option<(String, crate::model::drill_hole::ReferenceTarget)>,
    },
    /// Mask the selected prismoids by hand, or unmask them when every one
    /// is masked by hand; with none selected, pick them first.
    TogglePrismoidMask,
    /// Unmask every prismoid masked by hand in each selected loaded grid.
    UnmaskAllPrismoids,
    /// Open Mask Prismoid Grid by Polyline, on the one grid and the one
    /// closed polyline selected if any.
    OpenMaskPrismoidGridByPolyline,
    /// Mask by hand every active prismoid of `grid` whose centre falls on
    /// the side of the polyline `mode` does not keep; with `unmask`, unmask
    /// every one masked by hand on the side it keeps.
    ExecuteMaskPrismoidGridByPolyline {
        grid: PrismoidGridId,
        polyline_id: ObjectId,
        mode: TriPolylineClipMode,
        unmask: bool,
    },
    /// Open Trim Prismoid Grids to Topography with the loaded prismoid grids
    /// selected ticked.
    OpenTrimPrismoidGrids,
    /// Make a new grid from each of `grids`, keeping the ground on `side`
    /// of `surface`; `name` names it when there is one grid.
    ExecuteTrimPrismoidGrids {
        grids: Vec<PrismoidGridId>,
        surface: TriangulationId,
        side: TriSurfaceCutSide,
        name: Option<String>,
        /// Metres within which the surface is taken as on a roof or floor.
        allowance: f64,
    },
    /// Open Create Regular Block Model from Prismoid Grids with the loaded
    /// prismoid grids selected ticked.
    OpenCreateRegularBlockModel,
    /// Create a regular block model of cubes of side `size` across the model
    /// envelope from `grids`, named `name`.
    ExecuteCreateRegularBlockModel {
        grids: Vec<PrismoidGridId>,
        size: f64,
        name: String,
    },
    /// Colour a prismoid grid by one of its values, or by its vertical
    /// thickness with `None`.
    SetPrismoidGridColorValue {
        id: PrismoidGridId,
        value: Option<String>,
    },
    SetPrismoidGridColorPreset {
        id: PrismoidGridId,
        preset: DrillColorPreset,
    },
    /// Draw a prismoid grid as a shaded body, or as its lattice lines.
    SetPrismoidGridShaded {
        id: PrismoidGridId,
        shaded: bool,
    },
    /// Build a closed solid from a design surface and the topography it meets.
    ExecuteBuildSolidFromSurfaces {
        design_id: TriangulationId,
        topography_id: TriangulationId,
        region: SolidRegion,
        name: String,
    },
    /// Trim one surface against a topology in the vertical direction.
    ExecuteCutTriangulationBySurface {
        target_id: TriangulationId,
        reference_id: TriangulationId,
        side: TriSurfaceCutSide,
        name: String,
        /// Unload the trimmed surface's source once the trim lands; the topology stays.
        unload_source: bool,
    },
    /// Open the "Cut Topology to Pit Shell" dialog.
    OpenCutTopologyByPitShell,
    /// Trim a topology to the region outside a pit shell's true 3D footprint.
    ExecuteCutTopologyByPitShell {
        topology_id: TriangulationId,
        pit_shell_id: TriangulationId,
        name: String,
        /// Unload the source topology once the cut lands; the pit shell stays for the merge.
        unload_source: bool,
    },
    /// Open the "Include Pit/Stockpile Solid" dialog.
    OpenIncludeSolidInTopology,
    /// Replace the topology footprint with a pit or stockpile solid.
    ExecuteIncludeSolidInTopology {
        topology_id: TriangulationId,
        shape_id: TriangulationId,
        name: String,
        save_as_two: bool,
        hide_old: bool,
    },
    /// Open the Join Surfaces dialog on the selected surfaces.
    OpenJoinSurfaces,
    /// Join surfaces into one new surface, sharing the points where they meet.
    ExecuteJoinSurfaces {
        surface_ids: Vec<TriangulationId>,
        name: String,
        /// Unload the surfaces joined, in the same undo step.
        unload_sources: bool,
    },
    /// Open the "Generate Contour Lines" dialog.
    OpenContourTriangulation,
    /// Open the "Smooth Surface" dialog.
    OpenSmoothSurface,
    /// Open the "Difference between Surfaces" dialog.
    OpenDifferenceSurfaces,
    /// Make the height of the upper surface above the lower into a new surface.
    ExecuteDifferenceSurfaces {
        upper_id: TriangulationId,
        lower_id: TriangulationId,
        name: String,
    },
    /// Open the "Merge Surfaces" dialog.
    OpenMergeSurfaces,
    /// Make the two surfaces one, the lower or the upper where both lie.
    ExecuteMergeSurfaces {
        first_id: TriangulationId,
        second_id: TriangulationId,
        keep: MergeKeep,
        name: String,
        unload_source: bool,
    },
    /// Smooth the surface's heights, rim held, into a new surface.
    ExecuteSmoothSurface {
        surface: TriangulationId,
        passes: u32,
        name: String,
    },
    /// Open the "Clean Surface" dialog.
    OpenCleanSurface,
    /// Repair the surface into a new one: welded, one sheet where it folds,
    /// flat holes closed.
    ExecuteCleanSurface {
        surface: TriangulationId,
        keep: CleanFoldKeep,
        name: String,
    },
    Undo,
    Redo,
    /// Execute contour generation and store lines in the requested active project layer.
    ExecuteContourTriangulation {
        tri_id: TriangulationId,
        major_interval: f64,
        minor_interval: f64,
        major_color: [f32; 4],
        minor_color: [f32; 4],
        /// Optional `(min, max)` RL band to contour instead of the full mesh.
        z_range: Option<(f64, f64)>,
        /// Write each major line's height on it as text.
        contour_labels: bool,
        output_layer: ContourOutputLayer,
    },

    /// Open the "Edit Object" dialog on one design object, seeding its working
    /// copy from the document.
    OpenObjectEditDialog(ObjectId),
    /// Open the "Edit Object" dialog on a polyline at its Vertices tab, the
    /// row (counting from zero) selected and scrolled into view.
    ShowObjectVertex {
        id: ObjectId,
        row: usize,
    },
    /// Clean the selected open strings of the active project, layer by layer.
    CleanStrings,
    /// Clean one string alone, from a ring's menu.
    CleanString(ObjectId),
    /// Join at the halfway height every ring where two strings meet close
    /// enough in height.
    JoinAllAtHalfway,
    /// Join at the halfway height the one ring at this index.
    JoinHereAtHalfway(usize),
    /// Remove the rings; strings and what is hidden stay as they are.
    ClearRings,
    /// Delete one vertex of a string as the canvas Delete Vertex does, from a
    /// ring's menu, and update the rings.
    DeleteRingVertex {
        id: ObjectId,
        vertex: usize,
    },
    /// Write the dialog's working copy back as one undoable replace; `close`
    /// shuts the dialog once the write went through (OK), Apply leaves it open.
    ApplyObjectEdit {
        id: ObjectId,
        object: Box<Object>,
        close: bool,
    },
}

impl UiCommand {
    /// One fleet edit, addressed to the project session it was drawn from.
    pub(crate) fn schedule(project: u32, edit: ScheduleEdit) -> Self {
        Self::Schedule { project, edit }
    }

    /// Friendly activity-console metadata for meaningful user actions.
    ///
    /// This match is deliberately exhaustive: adding a command requires an
    /// explicit decision to report it or treat it as transient UI plumbing.
    pub(crate) fn console_report_spec(&self) -> Option<crate::logging::CommandReportSpec> {
        use crate::logging::CommandReportSpec;

        fn report(title: impl Into<String>, summary: impl Into<String>) -> Option<CommandReportSpec> {
            Some(CommandReportSpec::new(title, summary))
        }
        match self {
            Self::Window(_)
            | Self::SetActiveTool(_)
            | Self::RemoveLastStrokeVertex
            | Self::OpenNextVertexPanel
            | Self::ArmDragVertex
            | Self::OpenNudgePanel
            | Self::NudgeHeldVertex(_)
            | Self::SetFillSegmentSpacing(_)
            | Self::ArmCopyAlongString
            | Self::ArmCarryOnString
            | Self::ArmRedrawRun
            | Self::AddTypedStrokeVertex(_)
            | Self::AddStrokeVertexAlongBearing { .. }
            | Self::ToggleCreateDrillPattern
            | Self::BeginDrillPatternShapePick
            | Self::ClearSelection
            | Self::AddToSequence { .. }
            | Self::CopyCutsTo(_)
            | Self::CloseStartupDialog
            | Self::CancelCloseProject
            | Self::CancelExit
            | Self::CancelProjectReplacement
            | Self::CancelLossyProjectSave
            | Self::CancelOffset
            | Self::ConfirmDrapeSelection
            | Self::CancelRelimit
            | Self::OpenPreferences
            | Self::ApplyPreferences(_)
            | Self::SetPlanningView(_)
            | Self::FocusScheduleAnimationSolid(_)
            | Self::SetWellLogStyle(_)
            | Self::OpenSurveyDefinitions
            | Self::OpenSurveyTransform
            | Self::SaveSurveyDefinition { .. }
            | Self::DeleteSurveyDefinition(_)
            | Self::SetSurveyLocalSystem(_)
            | Self::SelectExplorerRow(_)
            | Self::TransformSurvey { .. }
            | Self::ToggleViewOption(_)
            | Self::SetPanelPoppedOut(..)
            | Self::SetMcpEnabled(_)
            | Self::SetMcpPort(_)
            | Self::ReadOnlySaveAs
            | Self::CancelReadOnlySave
            | Self::RemoveDataReference(_)
            | Self::ReloadDataReference(_)
            | Self::BringIntoProject(_)
            | Self::BringIntoProjectAt { .. }
            | Self::SetInitiation { .. }
            | Self::ChargeHoles { .. }
            | Self::BeginRenameItem(_)
            | Self::PreviewMoveDelta(_)
            | Self::PreviewCollarRotation(_)
            | Self::CancelChamfer
            | Self::CancelBezier
            | Self::CancelMoveDelta
            | Self::CancelCollarRotation
            | Self::CancelTextEdit
            | Self::CloseCanvasContextMenu
            | Self::NoteRecentFunction(_)
            | Self::SetToolSubject(_)
            | Self::OpenWaterSimulation
            | Self::OpenSimplifyTriangulation
            | Self::CloseWaterRun(_)
            | Self::BeginSelectionPick(_)
            | Self::FinishSelectionPick
            | Self::CancelSelectionPick
            | Self::ClearSelectionPick
            | Self::OpenModellingSettings
            | Self::OpenOptimizationScenarios
            | Self::OpenOptimizationConstants
            | Self::AddOptimizationScenario
            | Self::EditOptimizationScenario(_)
            | Self::RenameOptimizationScenario { .. }
            | Self::ChooseOptimizationReportsFolder
            | Self::ExportOptimizationReport
            | Self::OpenOptimizationReport
            | Self::SaveOptimizationReportColumns
            | Self::ConfirmOptimizationLoad(_)
            | Self::CopyScenarioWithShells { .. }
            | Self::BeginShellStartPick
            | Self::RunOptimizationScenario(_)
            | Self::CancelOptimizationScenario(_)
            | Self::AddNpvSchedule(_)
            | Self::EditNpvSchedule { .. }
            | Self::RenameNpvSchedule { .. }
            | Self::RunNpvSchedule { .. }
            | Self::RunAllNpvSchedules(_)
            | Self::PlayNpvScheduleAnimation { .. }
            | Self::ApplyFieldAnimation
            | Self::OpenNpvScheduleResults { .. }
            | Self::ExportNpvScheduleReport
            | Self::OpenNpvScheduleReport
            | Self::SaveNpvScheduleColumns
            | Self::NpvScheduleFromPushbacks { .. }
            | Self::CloseFieldAnimation
            | Self::OpenCreateBlockModel
            | Self::OpenCreateOreTriangulation
            | Self::OpenOffsetDialog
            | Self::OpenRelimitDialog
            | Self::OpenCreateTriangulation
            | Self::OpenMoveToAxisDialog(_)
            | Self::OpenInsertPointAtElevationDialog
            | Self::OpenThinStringsDialog
            | Self::SetThinTolerance(_)
            | Self::OpenInsertPointAtSpacingDialog
            | Self::OpenSmoothStringsDialog
            | Self::OpenPitDesign
            | Self::FinishPitDesign
            | Self::BeginPitRegionPick
            | Self::PitDesignHover(_)
            | Self::FramePitFlag(_)
            | Self::OpenObjectEditDialog(_)
            | Self::ShowObjectVertex { .. }
            | Self::ArmDrapeAlongTriangles
            | Self::OpenPointCloudTin
            | Self::OpenPointCloudJoin
            | Self::OpenPointCloudClassify
            | Self::OpenCutTriangulationByPolyline
            | Self::OpenCutTriangulationByZ
            | Self::OpenCutTriangulationBySurface
            | Self::OpenBuildSolidFromSurfaces
            | Self::OpenBuildPrismoidGrid
            | Self::OpenBuildStrata
            | Self::OpenMaskPrismoidGridByPolyline
            | Self::OpenTrimPrismoidGrids
            | Self::OpenAddPrismoidQualities
            | Self::OpenPrismoidGridToSurface
            | Self::OpenDifferencePrismoidGrids
            | Self::OpenHoleMisfit
            | Self::OpenCreateBlockModelFromPrismoidGrid
            | Self::OpenCreateRegularBlockModel
            | Self::OpenCutTopologyByPitShell
            | Self::OpenIncludeSolidInTopology
            | Self::OpenJoinSurfaces
            | Self::OpenContourTriangulation
            | Self::OpenSmoothSurface
            | Self::OpenCleanSurface
            | Self::OpenDifferenceSurfaces
            | Self::OpenMergeSurfaces
            | Self::SetBlockModelColorTransfer { .. }
            | Self::ResetBlockModelColorTransfer { .. }
            | Self::SetDrillHoleColorStops { .. }
            | Self::SetDrillHoleCategoryColors { .. }
            | Self::SetDrillHoleWorkingSections { .. }
            | Self::CheckStratColumn { .. }
            | Self::OpenDrillHoleColorDialog(_)
            | Self::OpenReferencePoints
            | Self::OpenReferenceSurface
            | Self::OpenThicknessPoints
            | Self::ChooseThicknessPairs
            | Self::OpenSeamSurface
            | Self::OpenCutTriangulationToSurface
            | Self::ShowThicknessTable { .. }
            | Self::ShowSeamTable(_)
            | Self::ShowHoleMisfitTable { .. }
            | Self::InspectDrillHole(_)
            | Self::SetBlockModelSlice { .. }
            | Self::ChooseImportSourceFiles(_)
            | Self::RequestDeleteLayer(_)
            | Self::RequestDeleteItem(_)
            | Self::SetReserveMapping { .. }
            | Self::SetReserveFieldAggregation { .. }
            | Self::SetReserveModelIncluded { .. }
            | Self::SetSolidsTopography { .. }
            | Self::UpdateSolid { .. }
            | Self::Haulage { .. }
            | Self::RefreshHaulOverlay
            | Self::StartHaulRoad
            | Self::OpenHaulImport
            | Self::EditHaulProperties
            | Self::FinishHaulRoad
            | Self::LinkHaulBlocks(_)
            | Self::ConvertHaulSelection
            | Self::FrameHaul(..)
            | Self::NewHaulDestination { .. }
            | Self::ExportHaulRoads
            | Self::ResetSolidPreviewView
            | Self::RecomputeReserveStats(_)
            | Self::RunPlanningStage(_)
            | Self::RunAllPlanningStages
            | Self::CancelPlanningRun
            | Self::RunScheduleStage(_)
            | Self::RunAllScheduleStages
            | Self::CancelScheduleRun
            | Self::RunHaulageStage(_)
            | Self::RunAllHaulageStages
            | Self::CancelHaulageRun
            | Self::SetAutoRun(_)
            | Self::ExportVideo(_)
            | Self::CancelVideoExport
            | Self::CancelTask(_)
            | Self::RunSchedulePeriod
            | Self::RunAllSchedulePeriods
            | Self::ImproveSchedule
            | Self::CancelScheduleCalculation
            | Self::FinishImprove
            | Self::CloseImproveProgress => None,

            #[cfg(target_arch = "wasm32")]
            Self::ClearBrowserImportSelection(_) => None,

            #[cfg(not(target_arch = "wasm32"))]
            Self::RequestDiscardLayerChanges(_) => None,

            #[cfg(not(target_arch = "wasm32"))]
            Self::TakeOverAndSave | Self::ChooseDataReference => None,
            Self::SetLanguage(choice) => report(tr!("status-language"), choice.endonym().to_owned()),
            Self::SetFlyModeEnabled(enabled) => report(tr!("common-fly-mode"), if *enabled { tr!("state-enabled") } else { tr!("state-disabled") }),
            Self::SetSliceModeEnabled(enabled) => report(tr!("state-slice-mode"), if *enabled { tr!("state-enabled") } else { tr!("state-disabled") }),
            Self::NewProject => report(tr!("state-create-project"), tr!("state-untitled-project")),
            #[cfg(target_arch = "wasm32")]
            #[cfg(target_arch = "wasm32")]
            Self::SaveBrowserProjectAs { name, .. } => report(tr!("state-save-project"), name.clone()),
            #[cfg(target_arch = "wasm32")]
            Self::CancelBrowserProjectSave => None,
            Self::OpenProject => report(tr!("state-open-project"), tr!("state-choose-one-more-files")),
            #[cfg(not(target_arch = "wasm32"))]
            Self::ActivateTrackedProject(path) => report(tr!("state-activate-project"), path.display().to_string()),
            #[cfg(target_arch = "wasm32")]
            Self::ActivateTrackedProject(id) => report(tr!("state-activate-project"), id.to_string()),
            #[cfg(not(target_arch = "wasm32"))]
            Self::RemoveTrackedProject(path) => report(tr!("common-remove-project"), path.display().to_string()),
            #[cfg(target_arch = "wasm32")]
            Self::RemoveTrackedProject(id) => report(tr!("common-remove-project"), id.to_string()),
            #[cfg(not(target_arch = "wasm32"))]
            Self::ShowProjectInFileManager => report(tr!("state-show-project"), tr!("state-open-containing-folder")),
            #[cfg(not(target_arch = "wasm32"))]
            Self::ShowTrackedProjectInFileManager(path) => report(tr!("state-show-project"), path.display().to_string()),
            Self::ImportOmfPaths(paths) => report(tr!("state-import-omf"), tr!("state-count-file-s", count = paths.len().to_string())),
            Self::ImportDxfPathsInto(paths) => report(tr!("common-import-dxf"), tr!("state-count-file-s", count = paths.len().to_string())),
            Self::ImportTriangulationPaths(paths) => report(tr!("state-import-triangulation"), tr!("state-count-file-s", count = paths.len().to_string())),
            Self::ImportPointCloudPaths(paths) => report(tr!("state-import-point-cloud"), tr!("state-count-file-s", count = paths.len().to_string())),
            Self::ImportRasterPaths(paths) => report(tr!("state-import-raster"), tr!("state-count-file-s", count = paths.len().to_string())),
            Self::LoadRaster(_) => report(tr!("state-load-raster"), String::new()),
            Self::UnloadRaster(_) => report(tr!("state-unload-raster"), String::new()),
            Self::ToggleRasterLocked(_) => report(tr!("state-set-raster-lock"), String::new()),
            Self::RemoveRaster(_) => report(tr!("state-remove-raster"), String::new()),
            Self::DrapeRaster(_) => report(tr!("state-drape-raster"), String::new()),
            Self::UndrapeRaster(_) => report(tr!("state-undrape-raster"), String::new()),
            Self::UndrapeAllRasters => report(tr!("state-undrape-rasters"), tr!("state-removed-from-every-triangulation")),
            Self::ClearActiveTriangulationRaster => report(tr!("state-clear-raster"), tr!("state-removed-from-active-triangulation")),
            Self::LoadPointCloud(_) => report(tr!("state-load-point-cloud"), String::new()),
            Self::ClosePointCloud(_) => report(tr!("state-unload-point-cloud"), String::new()),
            Self::RemovePointCloud(_) => report(tr!("state-remove-point-cloud"), String::new()),
            Self::ImportCsvBlockModel { path, .. } => report(tr!("common-import-csv-block-model"), path.display().to_string()),
            Self::ImportQualityPoints { path, .. } => report(tr!("state-import-quality-points"), path.display().to_string()),
            Self::ExportOmf(selection) => report(
                tr!("state-export-omf"),
                if *selection.as_ref() == OmfExportSelection::default() {
                    tr!("state-all-open-incline-design-data")
                } else {
                    tr!("state-data-ticked-export-checklist")
                },
            ),
            Self::ExportProjectDxf(id) => report(tr!("state-export-project-dxf"), tr!("state-project-id", id = id.to_string())),
            Self::ExportViewportImage => report(tr!("state-export-viewport-image"), tr!("state-choose-destination")),
            Self::ExportLayerDxf(_) => report(tr!("state-export-layer-dxf"), String::new()),
            Self::ExportTriangulationAs(_, format) => report(tr!("state-export-triangulation"), format!("{format:?}")),
            Self::ExportBlockModelCsv(_) => report(tr!("state-export-block-model-csv"), String::new()),
            Self::ExportScheduleReport(export) => report(tr!("report-export-title"), export.0.clone()),
            Self::ExportDrillHoleCsv(_) => report(tr!("state-export-drillhole-csv"), String::new()),
            Self::ExportCorrectionsWorksheet(_) => report(tr!("state-export-corrections-worksheet"), String::new()),
            #[cfg(not(target_arch = "wasm32"))]
            Self::RequestExit => report(tr!("state-exit-incline-design"), tr!("state-checking-unsaved-work")),
            Self::SaveAndExit => report(tr!("common-save-exit"), tr!("state-saving-current-project")),
            Self::ExitWithoutSaving => report(tr!("common-exit-without-saving"), tr!("state-discarding-unsaved-changes")),
            Self::CreateLayer { name } => report(tr!("common-create-layer"), name.clone()),
            Self::AddReserveField { name, .. } => report(tr!("reserve-add-field"), name.clone()),
            Self::AddReserveFieldFromColumn { column, .. } => report(tr!("reserve-add-field"), column.clone()),
            Self::RequestDeleteReserveField(_) => report(tr!("planning-delete-field"), String::new()),
            Self::DeleteReserveField(_) => report(tr!("planning-delete-field"), String::new()),
            Self::AddSolid { name, .. } => report(tr!("solids-add-solid"), name.clone()),
            // The fleet editors report additions and deletions, which are
            // structural (a deletion's name is filled in App-side, by
            // `schedule_report_subject`, which can still read it), but not renames or rate edits: those are cell edits
            // and a console line per keystroke-commit would bury the log.
            Self::Schedule { edit, .. } => match edit {
                ScheduleEdit::AddClass { name, rate_tph, kind } => report(tr!("schedule-new-class"), format!("{name} · {rate_tph} {}", kind.rate_unit())),
                ScheduleEdit::DeleteClass(_) => report(tr!("schedule-delete-class"), String::new()),
                ScheduleEdit::AddAgent { name, .. } => report(tr!("schedule-new-agent"), name.clone()),
                ScheduleEdit::DeleteAgent(_) => report(tr!("schedule-delete-agent"), String::new()),
                ScheduleEdit::AddCalendarView(view) => report(tr!("calendar-view-save"), view.name.clone()),
                ScheduleEdit::DeleteCalendarView(_) => report(tr!("calendar-view-delete"), String::new()),
                ScheduleEdit::SetCalendarCells { edits } => report(tr!("schedule-calendar-edit"), tr!("schedule-calendar-cells-updated", count = edits.len())),
                ScheduleEdit::AddBar { name, .. } => report(tr!("schedule-new-bar"), name.clone()),
                ScheduleEdit::AddReclaimBar { name, .. } => report(tr!("reclaim-add-bar"), name.clone()),
                ScheduleEdit::AddOpeningLot { name, tonnes_t, .. } => report(tr!("inventory-new-lot"), format!("{name} · {tonnes_t} t")),
                ScheduleEdit::DuplicateOpeningLot { .. } => report(tr!("inventory-duplicate-lot"), String::new()),
                ScheduleEdit::DeleteOpeningLot { .. } => report(tr!("inventory-delete-lot"), String::new()),
                ScheduleEdit::AddOpeningPortion { tonnes_t, .. } => report(tr!("inventory-new-portion"), format!("{tonnes_t} t")),
                ScheduleEdit::DeleteOpeningPortion { .. } => report(tr!("inventory-delete-portion"), String::new()),
                ScheduleEdit::CopyBar(_) => report(tr!("schedule-copy-bar"), String::new()),
                ScheduleEdit::DeleteBars(_) => report(tr!("schedule-delete-bar"), String::new()),
                // Applying a sequence edit is a deliberate, single act on a
                // whole dig order, unlike the per-block edits below it.
                ScheduleEdit::SetBarMembers { members, .. } => report(tr!("schedule-bar-edit-sequence"), tr!("sequence-applied-blocks", count = members.len().to_string())),
                ScheduleEdit::AddDestination { name, kind } => report(tr!("destination-new"), format!("{name} · {}", kind.label())),
                ScheduleEdit::DeleteDestination(_) => report(tr!("destination-delete"), String::new()),
                ScheduleEdit::AddRule { name, .. } => report(tr!("destination-new-rule"), name.clone()),
                ScheduleEdit::DuplicateRule(_) => report(tr!("destination-duplicate-rule"), String::new()),
                ScheduleEdit::DeleteRule(_) => report(tr!("destination-delete-rule"), String::new()),
                ScheduleEdit::SetCrusherCells { edits } => report(tr!("destination-crusher-edit"), tr!("schedule-calendar-cells-updated", count = edits.len())),
                ScheduleEdit::SetStockpileOperating { .. } => report(tr!("pile-operating-edit"), String::new()),
                ScheduleEdit::SetPileModeCells { edits } => report(tr!("pile-mode-edit"), tr!("schedule-calendar-cells-updated", count = edits.len())),
                ScheduleEdit::AddTruckClass { name } => report(tr!("truck-new-class"), name.clone()),
                ScheduleEdit::DuplicateTruckClass(_) => report(tr!("truck-duplicate-class"), String::new()),
                ScheduleEdit::DeleteTruckClass(_) => report(tr!("truck-delete-class"), String::new()),
                ScheduleEdit::AddTruckingRule { name, .. } => report(tr!("truck-new-rule"), name.clone()),
                ScheduleEdit::DuplicateTruckingRule(_) => report(tr!("truck-duplicate-rule"), String::new()),
                ScheduleEdit::DeleteTruckingRule(_) => report(tr!("truck-delete-rule"), String::new()),
                ScheduleEdit::SetTruckCells { edits } => report(tr!("schedule-truck-calendar-edit"), tr!("schedule-calendar-cells-updated", count = edits.len())),
                ScheduleEdit::AddCashflowRule { name } => report(tr!("cashflow-new-rule"), name.clone()),
                ScheduleEdit::DuplicateCashflowRule(_) => report(tr!("cashflow-duplicate-rule"), String::new()),
                ScheduleEdit::DeleteCashflowRule(_) => report(tr!("cashflow-delete-rule"), String::new()),
                ScheduleEdit::AddDelayBar { .. } => report(tr!("delay-add-bar"), String::new()),
                ScheduleEdit::AddFollowBar { .. } => report(tr!("schedule-add-follow-bar"), String::new()),
                ScheduleEdit::AddBlastBar { .. } => report(tr!("blast-add-bar"), String::new()),
                ScheduleEdit::SetClassKind { .. }
                | ScheduleEdit::SetClassLoaderType { .. }
                | ScheduleEdit::SetDrillBlast(_)
                | ScheduleEdit::SetBlastWindows(_)
                | ScheduleEdit::SetBlastStatus { .. }
                | ScheduleEdit::SetBlastPattern { .. }
                | ScheduleEdit::SetBlastMembers { .. } => None,
                ScheduleEdit::AddDelayType { name, .. } => report(tr!("delay-new-type"), name.clone()),
                ScheduleEdit::DeleteDelayType(_) => report(tr!("delay-delete-type"), String::new()),
                ScheduleEdit::AddDelayList { title } => report(tr!("delay-new-list"), title.clone()),
                ScheduleEdit::DeleteDelayList(_) => report(tr!("delay-delete-list"), String::new()),
                ScheduleEdit::AddRoster { name } => report(tr!("delay-new-roster"), name.clone()),
                ScheduleEdit::DeleteRoster(_) => report(tr!("delay-delete-roster"), String::new()),
                // Delay cell edits: the Delays page and the bar's menu show
                // the result in place.
                ScheduleEdit::SetDelayBarType { .. }
                | ScheduleEdit::SetFollowLeader { .. }
                | ScheduleEdit::RenameDelayType { .. }
                | ScheduleEdit::SetDelayTypeColor { .. }
                | ScheduleEdit::RenameDelayList { .. }
                | ScheduleEdit::SetDelayListType { .. }
                | ScheduleEdit::SetDelayListEntries { .. }
                | ScheduleEdit::SetRoster(_) => None,
                ScheduleEdit::SetName(_)
                | ScheduleEdit::RenameClass { .. }
                | ScheduleEdit::SetClassRate { .. }
                | ScheduleEdit::RenameAgent { .. }
                | ScheduleEdit::SetAgentClass { .. }
                | ScheduleEdit::MoveMachineGroup { .. }
                | ScheduleEdit::MoveMachine { .. }
                | ScheduleEdit::SetCalendarView(_)
                | ScheduleEdit::RenameBar { .. }
                | ScheduleEdit::SetTonnageField(_)
                | ScheduleEdit::SetUnmeasuredAsZero(_)
                | ScheduleEdit::SetBarHeight(_)
                | ScheduleEdit::SetAutoRun(_)
                // Assignment, lane and earliest-start edits are cell edits of
                // one bar, and dragging one produces a stream of them: the
                // Gantt shows the result in place, and a console line per
                // frame of a drag would bury the log.
                | ScheduleEdit::SetBarAgent { .. }
                | ScheduleEdit::SetBarPriority { .. }
                | ScheduleEdit::SetBarWindow { .. }
                | ScheduleEdit::SetBarPlacement { .. }
                // Membership edits are cell edits of the dig order: the bar's
                // own panel shows the result, and a console line per block
                // would bury the log once a bar is picked out of a viewport.
                | ScheduleEdit::AddMember { .. }
                | ScheduleEdit::RemoveMember { .. }
                | ScheduleEdit::MoveMember { .. }
                // Routing cell edits: the rule table and its editor show the
                // result in place, and a line per keystroke-commit would bury
                // the log the same way a rename would.
                | ScheduleEdit::RenameDestination { .. }
                | ScheduleEdit::SetGradeTargetCells { .. }
                | ScheduleEdit::SetDestinationCapacity { .. }
                | ScheduleEdit::RenameRule { .. }
                | ScheduleEdit::SetRuleEnabled { .. }
                | ScheduleEdit::SetRuleDestinations { .. }
                | ScheduleEdit::SetRuleLoaders { .. }
                | ScheduleEdit::SetRuleSources { .. }
                | ScheduleEdit::SetRuleConditions { .. }
                | ScheduleEdit::MoveRule { .. }
                // Truck cell edits, for the same reason: the class editor and
                // the rule editor show the result where it was typed.
                | ScheduleEdit::RenameTruckClass { .. }
                | ScheduleEdit::SetTruckClassPayload { .. }
                | ScheduleEdit::SetTruckClassHaulage { .. }
                | ScheduleEdit::SetClassSpotTime { .. }
                | ScheduleEdit::SetDestinationDumpTime { .. }
                | ScheduleEdit::RenameTruckingRule { .. }
                | ScheduleEdit::SetTruckingRuleEnabled { .. }
                | ScheduleEdit::SetTruckingRuleLoaders { .. }
                | ScheduleEdit::SetTruckingRuleSources { .. }
                | ScheduleEdit::SetTruckingRuleDestinations { .. }
                | ScheduleEdit::SetTruckingRuleClasses { .. }
                // Cashflow cell edits: the rule editor shows the result where
                // it was typed.
                | ScheduleEdit::RenameCashflowRule { .. }
                | ScheduleEdit::SetCashflowRuleEnabled { .. }
                | ScheduleEdit::SetCashflowRuleActivity { .. }
                | ScheduleEdit::SetCashflowRuleLoaders { .. }
                | ScheduleEdit::SetCashflowRuleSources { .. }
                | ScheduleEdit::SetCashflowRuleDestinations { .. }
                | ScheduleEdit::SetCashflowRuleConditions { .. }
                | ScheduleEdit::SetCashflowRuleValue { .. }
                // Inventory and reclaim cell edits: the Stockpiles page and the
                // bar's own menu show the result where it was typed.
                | ScheduleEdit::SetClassReclaimRate { .. }
                | ScheduleEdit::SetReclaimOrder { .. }
                | ScheduleEdit::RenameOpeningLot { .. }
                | ScheduleEdit::MoveOpeningLot { .. }
                | ScheduleEdit::SetOpeningPortionTonnes { .. }
                | ScheduleEdit::SetOpeningPortionValue { .. }
                | ScheduleEdit::SetReclaim { .. }
                // Experimental optimiser settings: the Optimisation section
                // and the stockpile's own page show the result where it was
                // typed.
                | ScheduleEdit::SetExperimentHorizon { .. }
                | ScheduleEdit::SetStartDate(_)
                | ScheduleEdit::SetPeriodColors { .. }
                | ScheduleEdit::SetExperimentSolveLimits { .. }
                | ScheduleEdit::SetExperimentGradeUnit { .. }
                | ScheduleEdit::SetStockpileRepresentation { .. }
                | ScheduleEdit::SetStockpileChunkSize { .. }
                | ScheduleEdit::SetOpeningBlend { .. } => None,
            },
            Self::DeleteSolid(_) => report(tr!("planning-delete-solid"), String::new()),
            Self::SelectBlast(_) | Self::SelectDigBlock(_) => None,
            Self::ResetBlastName(blast) => report(tr!("planning-reset-blast-name"), format!("RL {:.2}", blast.bench_base())),
            Self::SaveSolidPreviewToProject => report(tr!("planning-save-solid-project"), tr!("state-solids-preview")),
            Self::CreateFolder(section) => report(
                tr!("state-create-collection"),
                tr!("state-new-collection-under-section", section = ExplorerSection::from_kind(*section).label().to_string()),
            ),
            Self::DeleteFolder { section, .. } => report(tr!("explorer-remove-collection"), ExplorerSection::from_kind(*section).label().to_string()),
            Self::DeleteFolderAndContents { section, .. } => report(tr!("common-delete-collection"), ExplorerSection::from_kind(*section).label().to_string()),
            Self::MoveToFolder { section, .. } => report(tr!("common-move-collection"), ExplorerSection::from_kind(*section).label().to_string()),
            Self::AddDelayProduct { delay_ms, name, .. } => report(tr!("common-add-product"), format!("{delay_ms} ms · {name}")),
            Self::DeleteDelayProduct(_) => report(tr!("common-delete-product"), String::new()),
            Self::SaveChargeProduct { product, .. } => report(tr!("state-save-charge-product"), product.name.clone()),
            Self::SaveChargeRule { rule, .. } => report(tr!("state-save-charge-rule"), rule.name.clone()),
            Self::DeleteBlastLibraryItem(item) => report(tr!("state-delete-charge-library-entry"), item.name().to_owned()),
            Self::FinishPolyClose => report(tr!("common-create-polyline"), tr!("state-finish-closed-polyline")),
            Self::CommitStrokeOpen => report(tr!("common-create-line"), tr!("state-finish-open-polyline")),
            Self::CommitCircleTypedRadius => report(tr!("common-create-circle"), tr!("state-use-typed-radius")),
            Self::ResetView => report(tr!("common-reset-view"), tr!("state-fit-extents")),
            Self::ToggleRotationCentre => report(tr!("state-centre-rotation"), tr!("state-fix-release-centre-both-views")),
            Self::SetTopologyWireframes(enabled) => report(tr!("state-set-topology-wireframes"), if *enabled { tr!("state-shown") } else { tr!("state-hidden") }),
            Self::SetTopologyContours(enabled) => report(tr!("state-set-topology-contours"), if *enabled { tr!("state-shown") } else { tr!("state-hidden") }),
            Self::ToggleSectionSurfaceLines => report(tr!("ws-menubar-geology-surface-lines"), tr!("state-show-hide-section-surface-lines")),
            Self::SaveSectionSurfaceLines => report(tr!("ws-menubar-geology-save-surface-lines"), tr!("state-save-section-surface-lines-as-strings")),
            Self::SetGridShown(shown) => report(tr!("state-set-grid"), if *shown { tr!("state-shown") } else { tr!("state-hidden") }),
            Self::SetShowPoints(enabled) => report(tr!("state-set-point-visibility"), if *enabled { tr!("state-shown") } else { tr!("state-hidden") }),
            #[cfg(not(target_arch = "wasm32"))]
            Self::SetCinematicEnabled(enabled) => report(tr!("state-set-cinematic-view"), if *enabled { tr!("state-enabled") } else { tr!("state-disabled") }),
            Self::SetStandardView(view) => report(tr!("state-set-standard-view"), view.label()),
            Self::SaveProject => report(tr!("menu-file-save-project"), tr!("state-current-project")),
            Self::SaveAndReplaceProject => report(tr!("state-save-replace-project"), tr!("state-current-project")),
            Self::DiscardAndReplaceProject => report(tr!("state-discard-replace-project"), tr!("state-current-project")),
            Self::ConfirmLossyProjectSave => report(tr!("common-confirm-omf-rewrite"), tr!("state-save-despite-unsupported-content")),
            #[cfg(not(target_arch = "wasm32"))]
            Self::SaveProjectAs(id) => report(tr!("state-save-project"), tr!("state-project-id", id = id.to_string())),
            Self::CloseProjectForce(id) => report(tr!("state-close-project"), tr!("state-project-id", id = id.to_string())),
            Self::SaveAndCloseProject(id) => report(tr!("state-save-close-project"), tr!("state-project-id", id = id.to_string())),
            #[cfg(not(target_arch = "wasm32"))]
            Self::DiscardProjectChanges(id) => report(tr!("state-discard-project-changes"), tr!("state-project-id", id = id.to_string())),
            #[cfg(not(target_arch = "wasm32"))]
            Self::DiscardLayerChanges(_) => report(tr!("common-discard-layer-changes"), String::new()),
            Self::DeleteLayer(_) => report(tr!("common-delete-layer"), String::new()),
            Self::DuplicateLayer(_) => report(tr!("state-duplicate-layer"), String::new()),
            Self::RenameItem { target, new_name } => report(tr!("state-rename-kind", kind = target.kind_label().to_string()), new_name.to_string()),
            Self::ApplyChamfer => report(tr!("common-chamfer"), tr!("state-apply-selection")),
            Self::ApplyBezier => report(tr!("common-create-bezier-curve"), tr!("state-apply-selection")),
            Self::ApplyMoveDelta(delta) => report(tr!("common-move-selection"), format!("{delta}")),
            Self::ApplyCollarRotation => report(tr!("common-rotate-collar"), tr!("state-apply-selection")),
            Self::LoadLayer(_) => report(tr!("state-load-layer"), String::new()),
            Self::UnloadLayer(_) => report(tr!("state-unload-layer"), String::new()),
            Self::SetLayerVisible(_, visible) => report(tr!("state-set-visibility"), if *visible { tr!("state-shown") } else { tr!("state-hidden") }),
            Self::RequestDeleteRows(rows) => report(tr!("explorer-delete-selected", count = rows.len().to_string()), String::new()),
            Self::SetItemVisible(_, visible) => report(tr!("state-set-visibility"), if *visible { tr!("state-shown") } else { tr!("state-hidden") }),
            Self::ToggleLayerLocked(_) => report(tr!("state-set-layer-lock"), String::new()),
            Self::ToggleEntityLocked(_) => report(tr!("state-set-entity-lock"), String::new()),
            Self::SetSectionVisible(section, visible) => report(
                if *visible { tr!("common-reveal-all") } else { tr!("common-hide-all") },
                tr!("state-section-name", section = section.label().to_string()),
            ),
            Self::SetFolderVisible { section, visible, .. } => report(
                if *visible { tr!("common-reveal-all") } else { tr!("common-hide-all") },
                ExplorerSection::from_kind(*section).label().to_string(),
            ),
            Self::SetSectionLocked(section, locked) => report(
                if *locked { tr!("common-lock-all") } else { tr!("common-unlock-all") },
                tr!("state-section-name", section = section.label().to_string()),
            ),
            Self::SelectAllObjectsInLayer(_) => report(tr!("state-select-layer-objects"), String::new()),
            Self::CloseTriangulation(_) => report(tr!("state-unload-triangulation"), String::new()),
            Self::BatchSetObjectColor(ids, _) => report(tr!("state-set-object-colour"), tr!("common-count-object-s", count = ids.len().to_string())),
            Self::BatchSetPolylineClosed(ids, closed) => report(
                tr!("state-set-polyline-closed"),
                tr!("state-count-object-s-closed", count = ids.len().to_string(), closed = closed.to_string()),
            ),
            Self::BatchSetObjectFill(ids, _) => report(tr!("state-set-object-fill"), tr!("common-count-object-s", count = ids.len().to_string())),
            Self::BatchSetPolylineLineWeight(ids, weight) => report(
                tr!("state-set-line-weight"),
                tr!("state-count-object-s-weight", count = ids.len().to_string(), weight = weight.to_string()),
            ),
            Self::MoveObjectsToLayer { object_ids, copy, .. } => report(
                if *copy { tr!("state-copy-objects-layer") } else { tr!("state-move-objects-layer") },
                tr!("state-count-objects", count = object_ids.len().to_string()),
            ),
            Self::BatchSetAxisValue(ids, axis, value) => report(
                tr!("state-move-axis-value"),
                tr!(
                    "state-count-object-s-axis-value",
                    count = ids.len().to_string(),
                    axis = axis.label().to_string(),
                    value = value.to_string()
                ),
            ),
            Self::CommitTextEdit(_, _, _, _, _) => report(tr!("common-edit-text"), String::new()),
            Self::SetTriangulationColor(_, _) => report(tr!("state-set-triangulation-colour"), String::new()),
            Self::LoadTriangulation(_) => report(tr!("state-load-triangulation"), String::new()),
            Self::LoadBlockModel(_) => report(tr!("state-load-block-model"), String::new()),
            Self::CloseBlockModel(_) => report(tr!("state-unload-block-model"), String::new()),
            Self::RemoveBlockModel(_) => report(tr!("state-remove-block-model"), String::new()),
            Self::LoadPrismoidGrid(_) => report(tr!("state-load-prismoid-grid"), String::new()),
            Self::ClosePrismoidGrid(_) => report(tr!("state-unload-prismoid-grid"), String::new()),
            Self::RemovePrismoidGrid(_) => report(tr!("state-remove-prismoid-grid"), String::new()),
            Self::SetBlockModelColorVariable { variable, .. } => report(tr!("state-set-block-model-variable"), variable.clone()),
            Self::ImportDrillHole(source) => report(tr!("state-import-drillholes"), source.display_name()),
            Self::LinkGeophysics(_) => report(tr!("state-link-geophysics"), tr!("state-choose-one-more-files")),
            Self::CreateDrillPattern { name, collars, .. } => report(
                tr!("common-create-drill-pattern"),
                tr!("state-name-count-holes", name = name.to_string(), count = collars.len().to_string()),
            ),
            Self::LoadDrillHole(_) => report(tr!("state-load-drillholes"), String::new()),
            Self::CloseDrillHole(_) => report(tr!("state-unload-drillholes"), String::new()),
            Self::RemoveDrillHole(_) => report(tr!("state-remove-drillholes"), String::new()),
            Self::SetDrillHoleColorField { field, .. } => report(tr!("state-colour-drillholes"), field.clone().unwrap_or_else(|| tr!("common-uniform-white"))),
            Self::SetDrillHoleColorByWorkingSection { field, .. } => report(tr!("state-colour-drillholes-working-section"), field.clone()),
            Self::SetDrillHoleColorPreset { preset, .. } => report(tr!("state-set-drillhole-colour-preset"), preset.label()),
            Self::SetDrillHoleWidth {
                radius_scale, min_pixel_diameter, ..
            } => report(tr!("state-set-drillhole-width"), format!("{radius_scale:.2}x, {min_pixel_diameter:.1} px")),
            Self::SetDrillHoleStyle { style, .. } => report(tr!("state-set-drillhole-style"), style.label()),
            Self::SetDrillHoleDiscs {
                disc_diameter,
                string_pixel_width,
                ..
            } => report(tr!("state-set-drillhole-discs"), format!("{disc_diameter:.2} m, {string_pixel_width:.1} px")),
            Self::BuildReferencePoints { holes, target, side, .. } => {
                report(tr!("state-build-reference-points"), format!("{} {}, {} hole(s)", target.label(), side.label(), holes.len()))
            }
            Self::RenameSeam { from, to, .. } => report(tr!("state-rename-seam"), tr!("state-rename-seam-from-to", from = from.clone(), to = to.clone())),
            Self::MoveBoundary { edit, .. } => report(
                match edit.side {
                    crate::model::drill_hole::BoundarySide::Roof => tr!("state-move-roof"),
                    crate::model::drill_hole::BoundarySide::Floor => tr!("state-move-floor"),
                },
                tr!("state-move-boundary-from-to", from = format!("{:.2}", edit.at), to = format!("{:.2}", edit.to)),
            ),
            Self::InsertInterval { edit, .. } => report(
                tr!("state-insert-interval"),
                tr!(
                    "state-insert-interval-at",
                    code = edit.code.trim().to_owned(),
                    from = format!("{:.2}", edit.from),
                    to = format!("{:.2}", edit.to)
                ),
            ),
            Self::DeleteInterval { edit, .. } => report(
                tr!("state-delete-interval"),
                tr!("state-move-boundary-from-to", from = format!("{:.2}", edit.row.from), to = format!("{:.2}", edit.row.to)),
            ),
            Self::ShiftStratColumn { field, direction, from, .. } => report(
                tr!("state-shift-names"),
                match (direction, from) {
                    (crate::model::drill_hole::ShiftDirection::Up, None) => tr!("state-shift-names-up", field = field.clone()),
                    (crate::model::drill_hole::ShiftDirection::Down, None) => tr!("state-shift-names-down", field = field.clone()),
                    (crate::model::drill_hole::ShiftDirection::Up, Some(_)) => tr!("state-shift-names-up-from-here", field = field.clone()),
                    (crate::model::drill_hole::ShiftDirection::Down, Some(_)) => tr!("state-shift-names-down-from-here", field = field.clone()),
                },
            ),
            Self::SetStratColumn { field, codes, .. } => report(
                tr!("state-set-strat-column"),
                tr!("state-field-strat-names", field = field.clone(), count = codes.len().to_string()),
            ),
            Self::BuildReferenceSurface { points, controls, extent, .. } => report(
                tr!("common-build-surface"),
                match extent {
                    Some(_) => tr!("state-points-controls-clipped", count = points.len().to_string(), controls = controls.len().to_string()),
                    None => tr!("state-points-controls-outline", count = points.len().to_string(), controls = controls.len().to_string()),
                },
            ),
            Self::MakeSeamSurface { .. } => report(tr!("common-thickness-surfaces"), tr!("state-seam-surface-from-thickness")),
            Self::ExecuteCutTriangulationToSurface { targets, .. } => report(tr!("tri-clip-to-surface"), tr!("state-clip-to-surface-count", count = targets.len().to_string())),
            Self::BuildCollarPoints { holes } => report(tr!("state-build-reference-points"), tr!("state-collar-points-holes", count = holes.len().to_string())),
            Self::MakeThicknessPoints { pairs, .. } => report(
                tr!("common-thickness-points"),
                match pairs {
                    Some(file) => tr!("state-thickness-points-with-pairs", name = file.name.clone()),
                    None => tr!("state-thickness-points-holes-only"),
                },
            ),
            Self::SetModellingSettings(settings) => report(tr!("state-set-modelling-settings"), settings.summary()),
            Self::SaveOptimizationScenario { scenario, .. } => report(tr!("opt-save-scenario"), scenario.name.clone()),
            Self::SaveOptimizationConstants { rows, .. } => report(
                tr!("opt-constants-save"),
                tr!("opt-constants-summary", count = rows.iter().filter_map(ConstantsRow::constant).count().to_string()),
            ),
            Self::ExportOptimizationScenarios => report(tr!("opt-export-json"), tr!("opt-export-summary")),
            Self::ImportOptimizationScenarios => report(tr!("opt-import-json"), tr!("opt-import-summary")),
            Self::DuplicateOptimizationScenario(id) => report(tr!("opt-duplicate-scenario"), id.to_string()),
            Self::DeleteOptimizationScenario(id) => report(tr!("opt-delete-scenario"), id.to_string()),
            Self::SaveNpvSchedule { schedule, .. } => report(tr!("sched-save"), schedule.name.clone()),
            Self::DeleteNpvSchedule { id, .. } => report(tr!("sched-delete"), id.to_string()),
            Self::DuplicateNpvSchedule { id, .. } => report(tr!("sched-duplicate"), id.to_string()),
            Self::MoveNpvSchedule { id, .. } => report(tr!("sched-move-here"), id.to_string()),
            Self::CopyNpvScheduleTo { id, .. } => report(tr!("sched-duplicate-here"), id.to_string()),
            Self::ExecuteCreateBlockModel { name, .. } => report(tr!("common-create-block-model"), name.clone()),
            Self::ExecuteCreateOreTriangulation { name, .. } => report(tr!("common-create-ore-triangulation"), name.clone()),
            Self::RemoveTriangulation(_) => report(tr!("state-remove-triangulation"), String::new()),
            Self::HideSelection => report(tr!("common-hide-selection"), tr!("state-selected-scene-elements")),
            Self::UnhideAll => report(tr!("common-unhide-all"), tr!("state-hidden-objects")),
            Self::ShowAllHidden => report(tr!("toolbars-show-all-hidden"), tr!("state-individually-hidden-designs")),
            Self::ZoomToExtents => report(tr!("common-zoom-extents"), tr!("state-preserve-view-angle")),
            Self::BeginOffsetPick { object_ids, .. } => report(tr!("common-offset"), tr!("common-count-object-s", count = object_ids.len().to_string())),
            Self::RelimitLineResize { .. } => report(tr!("common-relimit-line"), String::new()),
            Self::ExplodePitDesign(_) => report(tr!("pit-design-title"), tr!("pit-design-report-explode")),
            Self::InsertPointsAtIntersections => report(tr!("state-insert-intersection-points"), tr!("state-selected-polylines")),
            Self::ReverseSelectedStrings => report(tr!("toolbars-reverse-strings"), tr!("state-selected-polylines")),
            #[cfg(not(target_arch = "wasm32"))]
            Self::InsertPointsAtCrossings { object_ids } => report(tr!("state-insert-intersection-points"), tr!("common-count-object-s", count = object_ids.len().to_string())),
            Self::ApplyObjectEdit { object, .. } => report(tr!("common-edit-object"), object.kind_name()),
            Self::CleanStrings => report(tr!("cmd-string-clean-clean-strings"), tr!("state-selected-polylines")),
            Self::CleanString(_) => report(tr!("cmd-string-clean-clean-this-string"), String::new()),
            Self::JoinAllAtHalfway => report(tr!("cmd-string-clean-join-all-at-halfway"), tr!("cmd-string-clean-rings")),
            Self::JoinHereAtHalfway(_) => report(tr!("cmd-string-clean-join-here-at-halfway"), tr!("cmd-string-clean-rings")),
            Self::ClearRings => report(tr!("cmd-string-clean-clear-rings"), tr!("cmd-string-clean-rings")),
            Self::DeleteRingVertex { .. } => report(tr!("cmd-selection-delete-vertex"), String::new()),
            Self::InsertPointsAtElevation { object_ids, elevation } => report(
                tr!("state-insert-points-elevation"),
                tr!("state-count-object-s-z-elevation", count = object_ids.len().to_string(), elevation = elevation.to_string()),
            ),
            Self::ThinStrings { object_ids, tolerance } => report(
                tr!("state-thin-strings"),
                tr!("state-count-object-s-tolerance", count = object_ids.len().to_string(), tolerance = tolerance.to_string()),
            ),
            Self::InsertPointsAtSpacing { object_ids, spacing } => report(
                tr!("state-insert-points-spacing"),
                tr!("state-count-object-s-spacing", count = object_ids.len().to_string(), spacing = spacing.to_string()),
            ),
            Self::SmoothStrings { object_ids, tolerance } => report(
                tr!("state-smooth-strings"),
                tr!("state-count-object-s-tolerance", count = object_ids.len().to_string(), tolerance = tolerance.to_string()),
            ),
            Self::ExecuteCreateTriangulation { name, object_ids, .. }
            | Self::ExecuteCreateTriangulationWithWeld { name, object_ids, .. }
            | Self::ExecuteCreateTriangulationUpperSurface { name, object_ids, .. } => report(
                tr!("tri-create-title"),
                tr!("state-name-count-object-s", name = name.to_string(), count = object_ids.len().to_string()),
            ),
            Self::ExecutePointCloudTin { .. } => report(tr!("state-create-point-cloud-tin"), String::new()),
            Self::ExecutePointCloudJoin { cloud_ids, name, .. } => report(
                tr!("common-join-point-clouds"),
                tr!("state-name-count-cloud-s", name = name.to_string(), count = cloud_ids.len().to_string()),
            ),
            Self::ExecutePointCloudClassify { cloud_ids, .. } => report(tr!("common-classify-point-clouds"), tr!("state-count-cloud-s", count = cloud_ids.len().to_string())),
            Self::ConfirmDeleteSelection => report(tr!("common-delete-selection"), tr!("state-selected-objects")),
            Self::ExecuteCutTriangulationByPolyline { name, .. } => report(tr!("state-cut-triangulation-polyline"), name.clone()),
            Self::ExecuteCutTriangulationByZ { name, z_min, z_max, .. } => report(
                tr!("state-cut-triangulation-z"),
                tr!("state-name-z-min-z-max", name = name.to_string(), z_min = z_min.to_string(), z_max = z_max.to_string()),
            ),
            Self::ExecuteCutTriangulationBySurface { name, .. } => report(tr!("state-trim-triangulation-surface"), name.clone()),
            Self::ExecuteSmoothSurface { name, .. } => report(tr!("state-smooth-surface"), name.clone()),
            Self::ExecuteCleanSurface { name, .. } => report(tr!("state-clean-surface"), name.clone()),
            Self::ExecuteDifferenceSurfaces { name, .. } => report(tr!("state-difference-surfaces"), name.clone()),
            Self::ExecuteMergeSurfaces { name, .. } => report(tr!("state-merge-surfaces"), name.clone()),
            Self::ExecuteBuildSolidFromSurfaces { name, .. } => report(tr!("tri-build-solid-surfaces"), name.clone()),
            Self::ExecuteBuildPrismoidGrid { name, .. } => report(tr!("tri-build-prismoid-grid"), name.clone()),
            Self::ExecuteBuildStrata { name, .. } => report(tr!("tri-build-strata"), name.clone()),
            Self::CreateBlockModelFromPrismoidGrids(_) => report(tr!("common-create-block-model-from-prismoid-grid"), tr!("state-selected-prismoid-grids")),
            Self::ExecuteAddPrismoidQualities { .. } => report(tr!("state-add-prismoid-qualities"), tr!("state-selected-prismoid-grid")),
            Self::ExecutePrismoidGridToSurface { name, .. } => report(tr!("state-prismoid-grid-to-surface"), name.clone()),
            Self::ExecuteDifferencePrismoidGrids { name, .. } => report(tr!("state-difference-prismoid-grids"), name.clone()),
            Self::ExecuteHoleMisfit { seam, .. } => report(tr!("state-hole-misfit"), misfit_seam_label(seam.as_ref().map(|(_, target)| target))),
            Self::TogglePrismoidMask => report(tr!("common-mask-prismoids"), tr!("state-selected-prismoid-grid")),
            Self::UnmaskAllPrismoids => report(tr!("common-unmask-all-prismoids"), tr!("state-selected-prismoid-grids")),
            Self::ExecuteMaskPrismoidGridByPolyline { .. } => report(tr!("state-mask-prismoid-grid"), tr!("state-selected-prismoid-grid")),
            Self::ExecuteTrimPrismoidGrids { side, .. } => report(tr!("state-trim-prismoid-grids"), side.trim_label()),
            Self::ExecuteCreateRegularBlockModel { .. } => report(tr!("block-model-regular-title"), tr!("state-selected-prismoid-grids")),
            Self::SetPrismoidGridColorValue { value, .. } => report(tr!("state-colour-prismoid-grid"), value.clone().unwrap_or_else(|| tr!("thickness-points-column-vertical"))),
            Self::SetPrismoidGridColorPreset { preset, .. } => report(tr!("state-set-prismoid-grid-colour-preset"), preset.label()),
            Self::SetPrismoidGridShaded { shaded, .. } => report(tr!("state-set-prismoid-grid-shaded"), if *shaded { tr!("state-shown") } else { tr!("state-hidden") }),
            Self::ExecuteCutTopologyByPitShell { name, .. } => report(tr!("state-cut-topology-pit-shell"), name.clone()),
            Self::ExecuteIncludeSolidInTopology { name, .. } => report(tr!("common-merge-shell-into-topology"), name.clone()),
            Self::ExecuteJoinSurfaces { surface_ids, name, .. } => report(
                tr!("tri-join-surfaces"),
                tr!("state-name-count-surfaces", name = name.to_string(), count = surface_ids.len().to_string()),
            ),
            Self::RunWaterSimulation { settings, .. } => report(
                tr!("water-simulate"),
                tr!("water-run-summary", rain = settings.rain_mm.to_string(), hours = settings.rain_hours.to_string()),
            ),
            Self::SimplifyTriangulation { name, .. } => report(tr!("simplify-title"), name.clone()),
            Self::Undo => report(tr!("common-undo"), tr!("state-previous-edit")),
            Self::Redo => report(tr!("common-redo"), tr!("state-next-edit")),
            Self::ExecuteContourTriangulation {
                major_interval, minor_interval, ..
            } => report(
                tr!("state-generate-contours"),
                tr!("state-major-minor", major = major_interval.to_string(), minor = minor_interval.to_string()),
            ),
        }
    }
}

/// A pixel rect in physical (not logical/points) coordinates - typically the
/// portion of the window the 3D scene is actually visible through, once the
/// toolbars and status bar around it are accounted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ViewportRect {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl ViewportRect {
    pub(crate) fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width: width.max(1),
            height: height.max(1),
        }
    }
}

/// Output produced by a single UI frame.
pub(crate) struct UiFrameOutput {
    /// Delay requested by egui for its next frame. `None` means egui has no
    /// pending timed repaint; zero requests another frame immediately.
    pub(crate) repaint_after: Option<std::time::Duration>,
    pub(crate) geometry_dirty: bool,
    pub(crate) commands: Vec<UiCommand>,
    /// The scene canvas rect from this frame's layout, in physical pixels -
    /// one frame stale by the time the renderer consumes it, since the scene
    /// pass runs before this frame's egui layout. See
    /// `Graphics::apply_canvas_rect`.
    pub(crate) canvas_rect: ViewportRect,
    /// Whether the pointer is still driving a widget as this frame ends - a
    /// colour wheel or slider mid-drag. Edits reported while it is set belong
    /// to a gesture the user has not finished, so they extend one undo entry
    /// and report to the console once, instead of once per frame.
    pub(crate) pointer_gesture_active: bool,
}

/// One project layer shown in the explorer tree.
#[derive(Clone, Debug)]
pub(crate) struct UiLayerEntry {
    pub(crate) id: LayerId,
    pub(crate) name: String,
    /// Whether the layer is loaded and drawn in the viewport.
    pub(crate) is_loaded: bool,
    /// Loaded but kept out of the viewport by the explorer's eye.
    pub(crate) is_hidden: bool,
    pub(crate) dirty: bool,
    /// Folder the layer sits in, or `None` for the section root.
    pub(crate) folder: Option<FolderId>,
    /// Explorer section this item is shown under.
    pub(crate) section: SectionKind,
    /// The data reference it is shown from, or `None` for the project's own.
    pub(crate) reference: Option<crate::model::project::ReferenceId>,
}

/// The one open project shown in the explorer tree.
#[derive(Clone, Debug)]
pub(crate) struct UiProjectEntry {
    pub(crate) runtime_id: u32,
    pub(crate) name: String,
    pub(crate) dirty: bool,
    pub(crate) designs_dirty: bool,
    pub(crate) lossy_save_warnings: Vec<String>,
    /// Why it cannot be saved to its own file, if it cannot.
    pub(crate) read_only: Option<crate::model::project::ReadOnlyReason>,
    pub(crate) is_active: bool,
    /// Persisted in browser IndexedDB despite having no host filesystem path.
    #[cfg(target_arch = "wasm32")]
    pub(crate) stored_in_browser: bool,
    pub(crate) layers: Vec<UiLayerEntry>,
    /// `None` only for a never-saved active project.
    pub(crate) path: Option<PathBuf>,
}

/// A project Incline Design remembers, listed under Recent on the welcome splash.
/// Only the active entry has a decoded [`UiProjectEntry`].
#[derive(Clone, Debug)]
pub(crate) struct UiTrackedProjectEntry {
    pub(crate) name: String,
    pub(crate) is_active: bool,
    pub(crate) dirty: bool,
    /// Its file was not found at the last look: moved or deleted since it was
    /// opened. Shown struck through and greyed out rather than dropped, so the
    /// list still says where it was.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) missing: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) path: PathBuf,
    #[cfg(target_arch = "wasm32")]
    pub(crate) id: crate::model::project::ProjectId,
}

impl UiTrackedProjectEntry {
    /// Whether the project can be opened from a Recent list. Browser projects
    /// live in storage the application owns, so they are never missing.
    pub(crate) fn is_missing(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.missing
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

impl UiProjectEntry {
    /// Whether Save would write anything for this project.
    ///
    /// Unsaved edits, or nowhere to have written them yet: a project opened
    /// from a file is backed by one that stays put either way, but the project
    /// the application starts on has no path, and in the browser an unedited
    /// project is still unsaved work until storage holds a copy. Save stays
    /// available in both of those so the first one can ask where to go.
    pub(crate) fn needs_save(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.dirty || !self.stored_in_browser
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.dirty || self.path.is_none()
        }
    }
}

/// One collapsible group of the explorer tree, as targeted by the bulk
/// show/hide/lock actions on its heading's right-click menu, and by
/// [`Workspace::opens_section`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExplorerSection {
    Designs,
    Triangulations,
    Rasters,
    PointClouds,
    BlockModels,
    PrismoidGrids,
    DrillHoles,
}

impl ExplorerSection {
    /// Heading text, used to name the section in console reports.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Designs => tr!("common-designs"),
            Self::Triangulations => tr!("common-triangulations"),
            Self::Rasters => tr!("common-rasters"),
            Self::PointClouds => tr!("common-point-clouds"),
            Self::BlockModels => tr!("common-block-models"),
            Self::PrismoidGrids => tr!("common-prismoid-grids"),
            Self::DrillHoles => tr!("ws-menubar-drillholes"),
        }
    }

    /// The model-layer section this heading corresponds to, for commands
    /// that address a section by [`SectionKind`] rather than by UI label.
    pub(crate) fn kind(self) -> SectionKind {
        match self {
            Self::Designs => SectionKind::Designs,
            Self::Triangulations => SectionKind::Triangulations,
            Self::Rasters => SectionKind::Rasters,
            Self::PointClouds => SectionKind::PointClouds,
            Self::BlockModels => SectionKind::BlockModels,
            Self::PrismoidGrids => SectionKind::PrismoidGrids,
            Self::DrillHoles => SectionKind::DrillHoles,
        }
    }

    /// Inverse of [`Self::kind`], for commands that carry a [`SectionKind`]
    /// but need the heading's translated label.
    pub(crate) fn from_kind(kind: SectionKind) -> Self {
        match kind {
            SectionKind::Designs => Self::Designs,
            SectionKind::Triangulations => Self::Triangulations,
            SectionKind::Rasters => Self::Rasters,
            SectionKind::PointClouds => Self::PointClouds,
            SectionKind::BlockModels => Self::BlockModels,
            SectionKind::PrismoidGrids => Self::PrismoidGrids,
            SectionKind::DrillHoles => Self::DrillHoles,
        }
    }
}

/// One project-owned point cloud shown in the explorer tree.
#[derive(Clone, Debug)]
pub(crate) struct UiPointCloudEntry {
    pub(crate) id: PointCloudId,
    pub(crate) name: String,
    pub(crate) source_name: Option<String>,
    pub(crate) is_loaded: bool,
    /// Loaded but kept out of the viewport by the explorer's eye.
    pub(crate) is_hidden: bool,
    pub(crate) dirty: bool,
    pub(crate) point_count: usize,
    /// Folder the point cloud sits in, or `None` for the section root.
    pub(crate) folder: Option<FolderId>,
    pub(crate) section: SectionKind,
    /// Whether the cloud carries ASPRS classification codes, which is what
    /// offers the bare-earth filter and the classification view.
    pub(crate) is_classified: bool,
    /// The data reference it is shown from, or `None` for the project's own.
    pub(crate) reference: Option<crate::model::project::ReferenceId>,
}

#[derive(Clone, Debug)]
pub(crate) struct UiRasterTextureEntry {
    pub(crate) id: RasterTextureId,
    pub(crate) name: String,
    pub(crate) source_name: Option<String>,
    pub(crate) is_loaded: bool,
    /// Loaded but kept out of the viewport by the explorer's eye.
    pub(crate) is_hidden: bool,
    pub(crate) dirty: bool,
    /// Currently draped over at least one triangulation.
    pub(crate) is_draped: bool,
    pub(crate) source_size: [u32; 2],
    pub(crate) driver_name: String,
    pub(crate) projection: String,
    /// Folder the raster sits in, or `None` for the section root.
    pub(crate) folder: Option<FolderId>,
    pub(crate) section: SectionKind,
    /// The data reference it is shown from, or `None` for the project's own.
    pub(crate) reference: Option<crate::model::project::ReferenceId>,
}

#[derive(Clone, Debug)]
pub(crate) struct UiTriangulationEntry {
    pub(crate) id: TriangulationId,
    pub(crate) name: String,
    pub(crate) source_name: Option<String>,
    pub(crate) is_loaded: bool,
    /// Loaded but kept out of the viewport by the explorer's eye.
    pub(crate) is_hidden: bool,
    pub(crate) dirty: bool,
    /// Face colour edited in the context menu.
    pub(crate) color: [f32; 4],
    /// Folder the triangulation sits in, or `None` for the section root.
    pub(crate) folder: Option<FolderId>,
    pub(crate) section: SectionKind,
    /// Set when the surface's height is a quality, not an RL.
    pub(crate) quality: Option<crate::model::triangulation::QualityMark>,
    /// The data reference it is shown from, or `None` for the project's own.
    pub(crate) reference: Option<crate::model::project::ReferenceId>,
}

#[derive(Clone, Debug)]
pub(crate) struct UiBlockModelEntry {
    pub(crate) id: BlockModelId,
    pub(crate) name: String,
    pub(crate) source_name: Option<String>,
    pub(crate) is_loaded: bool,
    /// Loaded but kept out of the viewport by the explorer's eye.
    pub(crate) is_hidden: bool,
    pub(crate) dirty: bool,
    pub(crate) block_count: usize,
    pub(crate) variable_count: usize,
    pub(crate) lower: glam::DVec3,
    pub(crate) upper: glam::DVec3,
    /// Folder the block model sits in, or `None` for the section root.
    pub(crate) folder: Option<FolderId>,
    pub(crate) section: SectionKind,
    /// The data reference it is shown from, or `None` for the project's own.
    pub(crate) reference: Option<crate::model::project::ReferenceId>,
}

/// One project-owned prismoid grid shown in the explorer tree.
#[derive(Clone, Debug)]
pub(crate) struct UiPrismoidGridEntry {
    pub(crate) id: PrismoidGridId,
    pub(crate) name: String,
    pub(crate) source_name: Option<String>,
    pub(crate) is_loaded: bool,
    /// Loaded but kept out of the viewport by the explorer's eye.
    pub(crate) is_hidden: bool,
    pub(crate) dirty: bool,
    pub(crate) summary: PrismoidGridSummary,
    /// The name of each set of cell values and what it is for.
    pub(crate) values: Vec<(String, crate::model::prismoid_grid::CellValueRole)>,
    /// Whether the lattice has one column size and one row size, so its
    /// thickness can be drawn as colour.
    pub(crate) regular: bool,
    /// The body's flat colour, which shows through cells without a value.
    pub(crate) color: [f32; 4],
    pub(crate) color_by: PrismoidColorBy,
    pub(crate) stratum: Option<crate::model::prismoid_grid::Stratum>,
    /// Folder the grid sits in, or `None` for the section root.
    pub(crate) folder: Option<FolderId>,
    pub(crate) section: SectionKind,
    /// The data reference it is shown from, or `None` for the project's own.
    pub(crate) reference: Option<crate::model::project::ReferenceId>,
    /// Worked out with the view, so only when the project moves, as are
    /// the two below.
    pub(crate) staleness: crate::model::prismoid_grid::Staleness,
    /// The hover's lines on the build record.
    pub(crate) record_lines: Vec<String>,
    /// The inspector's rows on the build record.
    pub(crate) record_rows: Vec<InspectorRow>,
    pub(crate) shaded: bool,
}

/// One grid as Create Regular Block Model from Prismoid Grids takes it: its
/// name, the category its ground carries, its first cell's sides along x
/// and y, and those as the refusals print them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RegularBlockGrid {
    pub(crate) id: PrismoidGridId,
    pub(crate) name: String,
    pub(crate) category: String,
    pub(crate) cell: [f64; 2],
    pub(crate) cell_label: String,
}

/// One horizon of Build Strata's list.
#[derive(Clone, Debug, Default)]
pub(crate) struct StrataRowDraft {
    pub(crate) surface: Option<TriangulationId>,
    pub(crate) horizon: String,
    /// Typed over, so it no longer follows the surface's name.
    pub(crate) horizon_typed: bool,
}

/// The interval below one horizon of Build Strata's list.
#[derive(Clone, Debug, Default)]
pub(crate) struct IntervalDraft {
    pub(crate) name: String,
    /// Typed over, so it no longer follows the horizons either side.
    pub(crate) typed: bool,
}

/// Bring Build Strata's drafts up to date: one interval for each pair of
/// neighbouring rows, and each name not typed over following its surface
/// or, for an interval, the horizons either side.
pub(crate) fn refresh_strata_drafts(rows: &mut [StrataRowDraft], intervals: &mut Vec<IntervalDraft>, surface_name: impl Fn(TriangulationId) -> Option<String>) {
    for row in rows.iter_mut().filter(|row| !row.horizon_typed) {
        row.horizon = row.surface.and_then(&surface_name).unwrap_or_default();
    }
    intervals.resize_with(rows.len().saturating_sub(1), IntervalDraft::default);
    for (interval, pair) in intervals.iter_mut().zip(rows.windows(2)).filter(|(interval, _)| !interval.typed) {
        let (upper, lower) = (pair[0].horizon.trim(), pair[1].horizon.trim());
        interval.name = if upper.is_empty() || lower.is_empty() {
            String::new()
        } else {
            tr!("tri-strata-interval-default", upper = upper.to_string(), lower = lower.to_string())
        };
    }
}

/// Apply the list's actions to Build Strata's rows, keeping each interval
/// on its pair of horizons: a new row splits a pair, whose upper part keeps
/// the interval, and a deleted row joins two pairs under the upper one's.
/// A move leaves the intervals where they are.
pub(crate) fn apply_strata_actions(rows: &mut Vec<StrataRowDraft>, intervals: &mut Vec<IntervalDraft>, selected: &mut Option<usize>, actions: Vec<GridAction>) {
    for action in actions {
        let count = rows.len();
        let added = matches!(action, GridAction::Add);
        let deleted = if let GridAction::Delete(row) = action { Some(row) } else { None };
        apply_flat(rows, selected, &mut vec![action], StrataRowDraft::default);
        if added && count > 0 {
            let at = selected.unwrap_or(count);
            intervals.insert(at.min(intervals.len()), IntervalDraft::default());
        }
        if let Some(row) = deleted.filter(|row| *row < count && !intervals.is_empty()) {
            intervals.remove(row.min(intervals.len() - 1));
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct UiDrillHoleEntry {
    pub(crate) id: crate::model::drill_hole::DrillHoleId,
    pub(crate) name: String,
    pub(crate) source_name: Option<String>,
    pub(crate) is_loaded: bool,
    /// Loaded but kept out of the viewport by the explorer's eye.
    pub(crate) is_hidden: bool,
    pub(crate) dirty: bool,
    pub(crate) hole_count: usize,
    pub(crate) field_count: usize,
    /// Folder the drill hole dataset sits in, or `None` for the section root.
    pub(crate) folder: Option<FolderId>,
    pub(crate) section: SectionKind,
    /// The data reference it is shown from, or `None` for the project's own.
    pub(crate) reference: Option<crate::model::project::ReferenceId>,
}

/// Active triangulation id and face colour, as surfaced to the canvas context menu.
pub(crate) type TriangulationMenuStyle = (TriangulationId, [f32; 4]);

/// Flattened snapshot of the project tree, built each frame by the app layer.
#[derive(Clone, Debug, Default)]
pub(crate) struct UiProjectView {
    pub(crate) tracked_projects: Vec<UiTrackedProjectEntry>,
    pub(crate) projects: Vec<UiProjectEntry>,
    pub(crate) triangulations: Vec<UiTriangulationEntry>,
    pub(crate) block_models: Vec<UiBlockModelEntry>,
    pub(crate) drill_holes: Vec<UiDrillHoleEntry>,
    pub(crate) point_clouds: Vec<UiPointCloudEntry>,
    pub(crate) raster_textures: Vec<UiRasterTextureEntry>,
    pub(crate) prismoid_grids: Vec<UiPrismoidGridEntry>,
    pub(crate) triangulations_membership_dirty: bool,
    pub(crate) block_models_membership_dirty: bool,
    pub(crate) drill_holes_membership_dirty: bool,
    pub(crate) point_clouds_membership_dirty: bool,
    pub(crate) rasters_membership_dirty: bool,
    pub(crate) prismoid_grids_membership_dirty: bool,
    pub(crate) has_active_project: bool,
    pub(crate) needs_startup_dialog: bool,
    /// Full filesystem path of the currently active project, if any.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) active_path: Option<PathBuf>,
    /// The active project's modelling settings; the defaults without one.
    pub(crate) modelling: crate::model::project::ModellingSettings,
    /// Active triangulation id and face colour, used by the context menu.
    pub(crate) active_triangulation_for_menu: Option<TriangulationMenuStyle>,
    /// The *active* project's schedule. Read from the active project rather
    /// than the render-scene composite, which copies planning data from every
    /// open project in turn and so holds whichever was copied last: opening a
    /// second project must not change or show the first one's fleet.
    pub(crate) schedule: crate::model::schedule::SchedulePlan,
    pub(crate) haulage: crate::model::haulage::HaulNetwork,
    pub(crate) haul_points: std::collections::BTreeMap<crate::model::schedule::DestinationId, DVec3>,
    pub(crate) haul_destinations: Vec<crate::model::schedule::destinations::DestinationView>,
    /// Runtime id of the active project, the session token fleet edits are
    /// addressed to. Zero when no project is open - never a live id, so a
    /// command that somehow escaped an empty workspace is refused rather than
    /// applied to whatever opens next.
    pub(crate) active_session: u32,
    /// Every explorer folder, across every section.
    pub(crate) folders: FolderRegistry,
    /// Thickness points layers (project runtime id and layer) whose table is
    /// still held, so the explorer can offer to show it.
    pub(crate) thickness_table_layers: std::collections::HashSet<(u32, crate::model::LayerId)>,
    /// Surfaces made by Thickness Surfaces whose grid's table is still held.
    pub(crate) seam_table_surfaces: std::collections::HashSet<TriangulationId>,
    /// Misfit layers whose run's table is still held.
    pub(crate) misfit_table_layers: std::collections::HashSet<(u32, crate::model::LayerId)>,
    /// The data references named in Preferences > Data, in the order they
    /// were added.
    pub(crate) data_references: Vec<UiDataReference>,
}

/// One data reference, as the explorer and Preferences show it.
#[derive(Clone, Debug)]
pub(crate) struct UiDataReference {
    pub(crate) id: crate::model::project::ReferenceId,
    /// The file's name, without its extension.
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) status: crate::model::project::ReferenceStatus,
    /// The sections it has something in, in explorer order, each with its
    /// heading's name.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) sections: Vec<(crate::model::MemberKind, String)>,
}

/// How many remembered projects a Recent list offers before the file chooser
/// is the better tool for finding one.
pub(crate) const RECENT_PROJECT_LIMIT: usize = 10;

/// How many functions a workspace's recent list keeps, whatever it is set to
/// show, so showing fewer and then more again loses nothing.
pub(crate) const RECENT_FUNCTION_LIMIT: usize = 20;

/// Remember `row` as the newest use in `list` (kept newest last, as the
/// recent projects are): a repeat moves to the end, and the oldest of the
/// row's workspace past [`RECENT_FUNCTION_LIMIT`] drop off, the other
/// workspaces' rows staying as they are. Returns whether the list changed.
pub(crate) fn note_recent(list: &mut Vec<String>, row: MenuRow) -> bool {
    let key = row.key();
    if list.last().is_some_and(|last| last == key) {
        return false;
    }
    list.retain(|kept| kept != key);
    list.push(key.to_owned());
    let workspace = row.workspace();
    let shares_list = |kept: &String| MenuRow::from_key(kept).is_some_and(|kept| kept.workspace() == workspace);
    let mut excess = list.iter().filter(|kept| shares_list(kept)).count().saturating_sub(RECENT_FUNCTION_LIMIT);
    list.retain(|kept| {
        let dropped = excess > 0 && shares_list(kept);
        excess -= usize::from(dropped);
        !dropped
    });
    true
}

impl EditorState {
    /// Put down a triangulation tool's viewport pick without taking
    /// anything, leaving the tool's dialog as it was.
    pub(crate) fn cancel_triangulation_pick(&mut self) {
        // The hover highlight gives way to the boundary already chosen.
        match self.triangulation_pick_target.take() {
            Some(TriangulationPickTarget::PrismoidMaskBoundary) => self.tool_highlight_id = self.tri_prismoid_mask_object_id,
            Some(target) if target.picks_boundary() => self.tool_highlight_id = self.tri_cut_poly_object_id,
            _ => {}
        }
        self.viewport_pick_hover_label = None;
        self.tri_hover_handles.clear();
    }

    /// The surfaces Clip to Surface's Keep below and Keep above rows hold
    /// as limits; a row set to an RL holds none.
    pub(crate) fn clip_to_limit_surfaces(&self) -> [Option<TriangulationId>; 2] {
        let surface = |source: TriCutSource, id: Option<TriangulationId>| id.filter(|_| source != TriCutSource::Level);
        [
            surface(self.tri_cut_to_upper_source, self.tri_cut_to_upper_id),
            surface(self.tri_cut_to_lower_source, self.tri_cut_to_lower_id),
        ]
    }
}

impl EditorState {
    /// Whether a water run's tab is the open one: the viewport then shows
    /// the run, not the project.
    pub(crate) fn is_water_run(&self) -> bool {
        self.water
            .open
            .is_some_and(|id| self.water.tabs.iter().any(|tab| tab.id == id && tab.workspace == self.active_workspace))
    }

    /// Whether the open workspace has water runs, and so their tab row.
    pub(crate) fn has_water_tabs(&self) -> bool {
        self.active_workspace != Workspace::Planning && self.water.tabs.iter().any(|tab| tab.workspace == self.active_workspace)
    }

    /// A workspace with menus keeps a recent functions list of their rows.
    pub(crate) fn keeps_recent_functions(&self) -> bool {
        !workspace_menus(self.active_workspace).is_empty()
    }

    /// The active workspace's recent functions, newest first and as many as
    /// the preference shows.
    pub(crate) fn recent_function_rows(&self) -> Vec<MenuRow> {
        let rows = self.recent_functions.iter().rev().filter_map(|key| MenuRow::from_key(key));
        rows.filter(|row| row.workspace() == Some(self.active_workspace))
            .take(self.recent_functions_shown as usize)
            .collect()
    }
}

impl UiProjectView {
    /// The remembered projects a Recent list offers, most recently opened
    /// first.
    ///
    /// The open project is left out: it is not somewhere to go back to, and
    /// both lists that read this - the welcome splash and File > Open Recent -
    /// are ways of leaving it.
    pub(crate) fn recent_projects(&self) -> impl Iterator<Item = &UiTrackedProjectEntry> {
        self.tracked_projects.iter().filter(|entry| !entry.is_active).take(RECENT_PROJECT_LIMIT)
    }

    /// The project the window is titled after: the active one, or the first
    /// open if none is.
    /// The project's name as the title bar and the window show it: marked
    /// read-only when it cannot be saved to its own file, and dirty with a
    /// star.
    pub(crate) fn project_title(&self) -> Option<String> {
        self.titled_project().map(|entry| {
            let name = entry.name.trim_end_matches(".omf");
            let name = if entry.read_only.is_some() {
                crate::i18n::tr!("title-read-only", name = name.to_owned())
            } else {
                name.to_owned()
            };
            if entry.dirty { format!("{name} *") } else { name }
        })
    }

    pub(crate) fn titled_project(&self) -> Option<&UiProjectEntry> {
        self.projects.iter().find(|entry| entry.is_active).or_else(|| self.projects.first())
    }
}

/// Which row each of the scenario editor's grids has selected.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ScenarioGridSelections {
    pub(crate) rocktype_costs: Option<usize>,
    pub(crate) methods: Option<usize>,
    pub(crate) elements: Option<usize>,
    pub(crate) revenues: Option<usize>,
    pub(crate) rosette: Option<usize>,
}

/// The scenario editor's tabs, in display order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScenarioTab {
    #[default]
    Inputs,
    MiningCosts,
    ProcessingCosts,
    Revenues,
    Constraints,
    Outputs,
}

impl ScenarioTab {
    pub(crate) const ALL: [Self; 6] = [Self::Inputs, Self::MiningCosts, Self::ProcessingCosts, Self::Revenues, Self::Constraints, Self::Outputs];

    pub(crate) fn label(self) -> String {
        match self {
            Self::Inputs => tr!("opt-section-inputs"),
            Self::MiningCosts => tr!("opt-section-mining-costs"),
            Self::ProcessingCosts => tr!("opt-section-processing-costs"),
            Self::Revenues => tr!("opt-section-revenues"),
            Self::Constraints => tr!("opt-section-constraints"),
            Self::Outputs => tr!("opt-section-outputs"),
        }
    }
}

/// The scenario the editor window is working on, apart from the saved copy:
/// Save keeps it as the new saved copy and the window stays open; closing
/// without saving leaves the saved one as it was.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScenarioDraft {
    pub(crate) scenario: OptimizationScenario,
    /// The scenario as last saved (or as it was when the editor opened).
    pub(crate) saved: OptimizationScenario,
    /// Not in the scenarios list yet: the first save adds it.
    pub(crate) is_new: bool,
    /// Asking whether to keep unsaved changes before closing.
    pub(crate) confirm_close: bool,
    pub(crate) selections: ScenarioGridSelections,
    pub(crate) tab: ScenarioTab,
}

impl ScenarioDraft {
    pub(crate) fn new(scenario: OptimizationScenario, is_new: bool) -> Self {
        Self {
            saved: scenario.clone(),
            scenario,
            is_new,
            confirm_close: false,
            selections: ScenarioGridSelections::default(),
            tab: ScenarioTab::default(),
        }
    }

    /// Whether the editor holds changes that are not saved.
    pub(crate) fn dirty(&self) -> bool {
        self.scenario != self.saved
    }
}

/// The global constants window's working copy, apart from the saved one (the
/// project's, in [`OptimizationState::constants`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConstantsDraft {
    pub(crate) rows: Vec<ConstantsRow>,
    pub(crate) saved: Vec<ConstantsRow>,
    /// Asking whether to keep unsaved changes before closing.
    pub(crate) confirm_close: bool,
    /// The grid's selected row.
    pub(crate) selection: Option<usize>,
}

impl ConstantsDraft {
    pub(crate) fn new(rows: Vec<ConstantsRow>) -> Self {
        Self {
            saved: rows.clone(),
            rows,
            confirm_close: false,
            selection: None,
        }
    }

    pub(crate) fn dirty(&self) -> bool {
        self.rows != self.saved
    }
}

/// The schedule editor's sections, in display order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NpvScheduleTab {
    #[default]
    Pushbacks,
    Periods,
    Capacities,
    Stockpiles,
    CostsEvents,
    Outputs,
}

impl NpvScheduleTab {
    pub(crate) const ALL: [Self; 6] = [Self::Pushbacks, Self::Periods, Self::Capacities, Self::Stockpiles, Self::CostsEvents, Self::Outputs];

    pub(crate) fn label(self) -> String {
        match self {
            Self::Pushbacks => tr!("sched-section-pushbacks"),
            Self::Periods => tr!("sched-section-periods"),
            Self::Capacities => tr!("sched-section-capacities"),
            Self::Stockpiles => tr!("sched-section-stockpiles"),
            Self::CostsEvents => tr!("sched-section-costs"),
            Self::Outputs => tr!("sched-section-outputs"),
        }
    }
}

/// The selected row of each of the schedule editor's grids.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NpvScheduleGridSelections {
    pub(crate) process: Option<usize>,
    pub(crate) selling: Option<usize>,
    pub(crate) stockpile: Option<usize>,
    pub(crate) grade: Option<usize>,
    pub(crate) event: Option<usize>,
}

/// The schedule the schedule editor is working on, apart from the saved copy
/// (as [`ScenarioDraft`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NpvScheduleDraft {
    /// The scenario the schedule belongs to.
    pub(crate) parent: u64,
    pub(crate) schedule: crate::model::npv_schedule::NpvSchedule,
    pub(crate) saved: crate::model::npv_schedule::NpvSchedule,
    pub(crate) is_new: bool,
    pub(crate) confirm_close: bool,
    pub(crate) selections: NpvScheduleGridSelections,
    pub(crate) tab: NpvScheduleTab,
}

impl NpvScheduleDraft {
    pub(crate) fn new(parent: u64, schedule: crate::model::npv_schedule::NpvSchedule, is_new: bool) -> Self {
        Self {
            parent,
            saved: schedule.clone(),
            schedule,
            is_new,
            confirm_close: false,
            selections: NpvScheduleGridSelections::default(),
            tab: NpvScheduleTab::default(),
        }
    }

    pub(crate) fn dirty(&self) -> bool {
        self.schedule != self.saved
    }
}

/// What the scenarios list shows beside a schedule.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NpvScheduleStatus {
    /// Its scenario has no up-to-date run in this session to schedule.
    Blocked,
    NeverRun,
    UpToDate,
    Stale,
    Queued,
    Running(f32),
}

/// A schedule run's NPVs at the shell where the fixed-lead NPV peaks, for the
/// list's NPV column. Filled by the scheduling engine (stage 2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NpvScheduleSummary {
    /// Periods the schedule (every pushback, fixed lead) takes.
    pub(crate) periods: usize,
    /// The pushback (1-based) where the fixed-lead NPV peaks, when it peaks
    /// before the last one.
    pub(crate) peak_before_last: Option<usize>,
    pub(crate) npv_best: f64,
    pub(crate) npv_worst: f64,
    pub(crate) npv_lead: f64,
}

/// A schedule dropped on another scenario, waiting for Move or Duplicate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NpvScheduleDrop {
    pub(crate) id: u64,
    pub(crate) from: u64,
    pub(crate) to: u64,
    /// Where the pointer was released; the menu opens there.
    pub(crate) pos: egui::Pos2,
}

/// Where a scenario's run stands. A finished run keeps the fingerprint of the
/// settings it ran with, so a later edit shows as stale.
#[derive(Clone, Debug)]
pub(crate) enum RunState {
    /// Waiting for a running scenario to finish.
    Queued,
    Running {
        progress: crate::model::progress::Progress,
    },
    Finished {
        fingerprint: u64,
    },
}

/// What the scenarios list shows beside a scenario.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ScenarioStatus {
    NeverRun,
    /// Run, and unchanged since.
    UpToDate,
    /// Run, but changed since: it has to be run again.
    Stale,
    Queued,
    /// Running, with the fraction done.
    Running(f32),
}

/// How many scenarios run at once; the rest queue. Memory, not cores, is the
/// limit: each run holds several values per grid cell and the solver's graph.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const MAX_CONCURRENT_RUNS: usize = 2;
#[cfg(target_arch = "wasm32")]
pub(crate) const MAX_CONCURRENT_RUNS: usize = 1;

/// What pit optimization holds while the app runs.
///
/// A working copy of the active project's scenarios, read from it the first
/// time the list is opened and handed back on every change; reset when another
/// project opens. Runs are not saved: what a run produced is gone with the
/// session.
#[derive(Clone, Debug, Default)]
pub(crate) struct OptimizationState {
    pub(crate) scenarios: Vec<OptimizationScenario>,
    /// The constants every scenario and schedule resolves against, saved in
    /// the project's scenario file; each scenario holds a copy (see
    /// [`Self::sync_constants`]).
    pub(crate) constants: Vec<ConstantsRow>,
    /// The global constants window. While it is open it takes the place of
    /// the dialog that opened it, which comes back when it closes.
    pub(crate) constants_draft: Option<ConstantsDraft>,
    /// The scenarios list window. Hidden while a scenario is being edited.
    pub(crate) list_open: bool,
    pub(crate) draft: Option<ScenarioDraft>,
    pub(crate) next_scenario_id: u64,
    pub(crate) runs: HashMap<u64, RunState>,
    /// Runs waiting for their block model or topography to be read back in
    /// before they start.
    pub(crate) awaiting_restore: HashSet<u64>,
    /// What each scenario's last run produced, for stage 3 to read back.
    pub(crate) results: HashMap<u64, std::sync::Arc<crate::model::optimization_run::RunResult>>,
    /// The project's scenarios have been read into `scenarios`. They are read
    /// the first time the list opens.
    pub(crate) loaded_from_file: bool,
    /// Set while the user is clicking the starting point of a directional
    /// shell in the viewport. The editor steps aside meanwhile.
    pub(crate) start_pick: Option<ShellStartPick>,
    /// A pick was up on the last frame drawn, so an Escape still pending on the
    /// first frame without it belongs to the pick, not to the editor.
    pub(crate) pick_was_active: bool,
    /// The Results window, when open.
    pub(crate) results_view: Option<ResultsView>,
    /// The Results table's columns per report (scenario name), saved with the
    /// scenarios; a report not in here shows the default columns.
    pub(crate) report_columns: std::collections::BTreeMap<String, Vec<String>>,
    /// The playback deck's speed last set in this project (steps a second),
    /// saved with the scenarios.
    pub(crate) animation_speed: Option<f64>,
    /// The schedule Results window, when open.
    pub(crate) schedule_results_view: Option<NpvScheduleResultsView>,
    /// The schedule Results tables' columns, by table (`periods`, `pits`),
    /// saved with the scenarios; a table not in here shows the default ones.
    pub(crate) schedule_columns: std::collections::BTreeMap<String, Vec<String>>,
    /// Asking whether to load the unloaded inputs a run or pick needs.
    pub(crate) load_prompt: Option<LoadPrompt>,
    /// The schedule editor. Never open with `draft`; the list hides behind either.
    pub(crate) schedule_draft: Option<NpvScheduleDraft>,
    /// Scenarios whose schedules are listed under them.
    pub(crate) expanded: HashSet<u64>,
    /// The row picked in the scenarios list: what its toolbar acts on.
    pub(crate) list_selection: Option<ListSelection>,
    /// A schedule dropped on another scenario, asking Move or Duplicate.
    pub(crate) drop_menu: Option<NpvScheduleDrop>,
    /// Schedule runs by schedule id; a finished one keeps the schedule's and
    /// its scenario run's fingerprints combined (see [`Self::schedule_status`]).
    pub(crate) schedule_runs: HashMap<u64, RunState>,
    /// What each schedule's last run found, by schedule id.
    pub(crate) schedule_summaries: HashMap<u64, NpvScheduleSummary>,
    /// What each scenario's last run read from its block model: when that
    /// changes, the run is stale (`App::reconcile_optimization_runs`).
    pub(crate) run_inputs: HashMap<u64, RunInputsKey>,
    /// Schedules started by Run all: they write no period field (they would
    /// all write the same one, last finisher winning); their mining order is
    /// kept, so the animation still plays.
    pub(crate) no_period_field: HashSet<u64>,
    /// Schedules waiting for their scenario's run, by scenario id: run
    /// asked for one whose scenario had no up-to-date run, so it runs first.
    pub(crate) schedules_after_run: HashMap<u64, Vec<u64>>,
    /// Each schedule's last run in full, for the session (stage 3 reads it).
    pub(crate) schedule_results: HashMap<u64, std::sync::Arc<crate::model::npv_schedule_run::NpvScheduleResult>>,
    /// Why each scenario's last run could not start, by scenario id, until it
    /// is asked to run again: the activity log says it to the user, and this
    /// lets whoever asked for the run be told the same.
    pub(crate) run_failures: HashMap<u64, Vec<String>>,
}

/// Inputs of an optimization that are unloaded, and what to do once they are
/// loaded (hidden, and kept loaded for later runs).
#[derive(Clone, Debug)]
pub(crate) struct LoadPrompt {
    /// The block model and topography, with their names.
    pub(crate) items: Vec<(crate::model::ItemRef, String)>,
    pub(crate) then: LoadThen,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LoadThen {
    /// Run these scenarios.
    Run(Vec<u64>),
    /// Pick the directional shells' starting point.
    Pick,
    /// Run these schedules: (scenario, schedule).
    Schedules(Vec<(u64, u64)>),
}

/// The Results window: a run's report, charted and tabled.
#[derive(Clone, Debug)]
pub(crate) struct ResultsView {
    pub(crate) source: ResultsSource,
    pub(crate) basis: crate::model::optimization_run::report::Basis,
    /// One destination, or every one together (`None`).
    pub(crate) destination: Option<usize>,
    /// The shell picked in the chart, 0-based.
    pub(crate) selected: Option<usize>,
    /// Showing only some shells, or choosing them.
    pub(crate) filter: ShellFilter,
}

/// What a scenario's run read from its block model: the model, each input
/// column's values (where they were in memory when last checked, and a hash
/// of all of them).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RunInputsKey {
    pub(crate) model: crate::model::block_model::BlockModelId,
    pub(crate) columns: Vec<(String, usize)>,
    pub(crate) hash: u64,
}

/// A row of the scenarios list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListSelection {
    Scenario(u64),
    Schedule { parent: u64, id: u64 },
}

impl ListSelection {
    /// The scenario the row is, or is under.
    pub(crate) fn scenario(self) -> u64 {
        match self {
            Self::Scenario(id) | Self::Schedule { parent: id, .. } => id,
        }
    }
}

/// The schedule Results window.
#[derive(Clone, Debug)]
pub(crate) struct NpvScheduleResultsView {
    pub(crate) source: NpvScheduleResultsSource,
    pub(crate) tab: NpvScheduleResultsTab,
    pub(crate) case: crate::model::npv_schedule::PeriodCase,
    pub(crate) content: PeriodContent,
    /// Pushbacks (0-based) being picked for a new schedule, or none.
    pub(crate) picking: Option<Vec<usize>>,
    /// The pit view shows the worst and best NPV too, not only fixed lead.
    pub(crate) all_cases: bool,
}

impl NpvScheduleResultsView {
    pub(crate) fn new(source: NpvScheduleResultsSource) -> Self {
        Self {
            source,
            tab: NpvScheduleResultsTab::Periods,
            case: crate::model::npv_schedule::PeriodCase::FixedLead,
            content: PeriodContent::Mining,
            picking: None,
            all_cases: false,
        }
    }
}

/// What the schedule Results window shows.
#[derive(Clone, Debug)]
pub(crate) enum NpvScheduleResultsSource {
    /// A schedule's last run this session.
    Run { parent: u64, id: u64 },
    /// A periods CSV read from a file.
    File {
        name: String,
        result: std::sync::Arc<crate::model::npv_schedule_run::NpvScheduleResult>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NpvScheduleResultsTab {
    /// The schedule, period by period.
    Periods,
    /// NPV per pushback taken as the final pit.
    Pits,
}

/// What the period chart's bars are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeriodContent {
    /// Rock mined: waste, ore to its method, ore to stockpiles.
    Mining,
    /// Ore processed per method.
    Processing,
}

/// The Results window's shell filter: off, being chosen in the chart, or applied.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum ShellFilter {
    #[default]
    Off,
    /// Clicking a column of the chart adds its shell; clicking it again takes
    /// it out. 0-based shells, in the order clicked.
    Choosing(Vec<usize>),
    /// The chart and table show these shells only (0-based, ascending), and an
    /// increment is measured from the chosen shell before.
    Applied(Vec<usize>),
}

impl ResultsView {
    pub(crate) fn new(source: ResultsSource) -> Self {
        Self {
            source,
            basis: Default::default(),
            destination: None,
            selected: None,
            filter: ShellFilter::Off,
        }
    }
}

/// Where the Results window's report comes from.
#[derive(Clone, Debug)]
pub(crate) enum ResultsSource {
    /// The last run of a scenario this session.
    Run(u64),
    /// A report CSV read from a file.
    File {
        name: String,
        report: std::sync::Arc<crate::model::optimization_run::report::OptimizationReport>,
    },
}

impl OptimizationState {
    /// The report the Results window shows, and its title.
    pub(crate) fn results_report(&self) -> Option<(String, std::sync::Arc<crate::model::optimization_run::report::OptimizationReport>)> {
        match &self.results_view.as_ref()?.source {
            ResultsSource::Run(id) => {
                let report = std::sync::Arc::clone(&self.results.get(id)?.report);
                let name = self
                    .scenarios
                    .iter()
                    .find(|scenario| scenario.id == *id)
                    .map_or_else(|| report.scenario.clone(), |scenario| scenario.name.clone());
                Some((name, report))
            }
            ResultsSource::File { name, report } => Some((name.clone(), std::sync::Arc::clone(report))),
        }
    }
}

/// A block model played through in the order of a field: one step at a
/// time its blocks of that step vanish (a schedule's mining, bench by bench).
///
/// Built for schedules first; meant to become a general command animating
/// any field by the order of its values.
#[derive(Clone, Debug)]
pub(crate) struct FieldAnimation {
    pub(crate) block_model: crate::model::block_model::BlockModelId,
    /// What is played, for the deck's title.
    pub(crate) title: String,
    pub(crate) steps: Vec<AnimationStep>,
    /// Steps done; fractional while playing.
    pub(crate) playhead: f64,
    pub(crate) playing: bool,
    /// Steps per second.
    pub(crate) speed: f64,
    /// Show the blocks around the played ones (the ground) until the end.
    pub(crate) keep_outer: bool,
    /// The steps done and `keep_outer` last shown on the model.
    pub(crate) applied: Option<(usize, bool)>,
    /// The view to put back on close.
    pub(crate) restore: AnimationRestore,
}

impl FieldAnimation {
    /// Steps shown as done.
    pub(crate) fn done(&self) -> usize {
        (self.playhead.floor().max(0.0) as usize).min(self.steps.len())
    }

    /// Whether the model shows something else than the deck asks.
    pub(crate) fn stale(&self) -> bool {
        self.applied != Some((self.done(), self.keep_outer))
    }
}

/// One step of a [`FieldAnimation`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AnimationStep {
    pub(crate) label: String,
    /// Steps of one group share a colour (a schedule's period).
    pub(crate) group: u32,
    /// The group's colour, on the model and on the deck's strip.
    pub(crate) color: [f32; 4],
}

/// What a [`FieldAnimation`] changed, to put back.
#[derive(Clone, Debug, Default)]
pub(crate) struct AnimationRestore {
    pub(crate) list_open: bool,
    pub(crate) active_variable: Option<String>,
    pub(crate) isolated_entity: Option<SceneEntityId>,
}

/// A directional-shell starting point being picked from the viewport.
#[derive(Clone, Debug)]
pub(crate) struct ShellStartPick {
    /// The block model the click must land on; shown alone for the pick
    /// (`EditorState::isolated_entity`), even when its eye is shut.
    pub(crate) block_model: crate::model::block_model::BlockModelId,
    /// Height the old point's marker is drawn at: the top of the model, so it
    /// stays inside the depth range the camera fits to the model. Never saved.
    pub(crate) marker_z: f64,
}

impl OptimizationState {
    pub(crate) fn dialog_open(&self) -> bool {
        self.list_open || self.draft.is_some()
    }

    /// Copy the global constants into every scenario, and into the editor's
    /// working and saved copies alike so it never reads as an unsaved edit.
    pub(crate) fn sync_constants(&mut self) {
        let constants = &self.constants;
        let drafts = self.draft.iter_mut().flat_map(|draft| [&mut draft.scenario, &mut draft.saved]);
        for scenario in self.scenarios.iter_mut().chain(drafts) {
            if scenario.constants != *constants {
                scenario.constants = constants.clone();
            }
        }
    }

    /// An id no scenario in the list carries.
    /// An id no scenario or schedule has: they share one counter, so a
    /// schedule id names one schedule whichever scenario it moves to.
    pub(crate) fn fresh_id(&mut self) -> u64 {
        let taken = self
            .scenarios
            .iter()
            .flat_map(|scenario| std::iter::once(scenario.id).chain(scenario.schedules.iter().map(|schedule| schedule.id)))
            .map(|id| id + 1)
            .max()
            .unwrap_or(0);
        let id = self.next_scenario_id.max(taken);
        self.next_scenario_id = id + 1;
        id
    }

    pub(crate) fn status(&self, scenario: &OptimizationScenario) -> ScenarioStatus {
        match self.runs.get(&scenario.id) {
            None => ScenarioStatus::NeverRun,
            Some(RunState::Queued) => ScenarioStatus::Queued,
            Some(RunState::Running { progress, .. }) => ScenarioStatus::Running(progress.snapshot().map_or(0.0, |snapshot| snapshot.fraction)),
            Some(RunState::Finished { fingerprint }) if *fingerprint == scenario.fingerprint() => ScenarioStatus::UpToDate,
            Some(RunState::Finished { .. }) => ScenarioStatus::Stale,
        }
    }

    /// Give a scenario that is about to join the list (a copy, an import) new
    /// schedule ids, so no two schedules share one.
    pub(crate) fn refresh_npv_schedule_ids(&mut self, scenario: &mut OptimizationScenario) {
        for schedule in &mut scenario.schedules {
            schedule.id = self.fresh_id();
        }
    }

    /// A schedule's run key: its settings and the run of its scenario it
    /// scheduled, so rerunning the scenario makes the schedule stale too.
    pub(crate) fn schedule_fingerprint(&self, parent: &OptimizationScenario, schedule: &crate::model::npv_schedule::NpvSchedule) -> u64 {
        let parent_run = match self.runs.get(&parent.id) {
            Some(RunState::Finished { fingerprint }) => *fingerprint,
            _ => 0,
        };
        // The constants the schedule's own fields name (the parent's run key
        // covers those of the scenario).
        let constants = crate::model::optimization::used_constants_hash(schedule, &parent.constants);
        schedule.fingerprint() ^ parent_run.rotate_left(17) ^ constants.rotate_left(29)
    }

    pub(crate) fn schedule_status(&self, parent: &OptimizationScenario, schedule: &crate::model::npv_schedule::NpvSchedule) -> NpvScheduleStatus {
        if self.schedules_after_run.get(&parent.id).is_some_and(|waiting| waiting.contains(&schedule.id)) {
            return NpvScheduleStatus::Queued;
        }
        if self.status(parent) != ScenarioStatus::UpToDate || !self.results.contains_key(&parent.id) {
            return NpvScheduleStatus::Blocked;
        }
        match self.schedule_runs.get(&schedule.id) {
            None => NpvScheduleStatus::NeverRun,
            Some(RunState::Queued) => NpvScheduleStatus::Queued,
            Some(RunState::Running { progress, .. }) => NpvScheduleStatus::Running(progress.snapshot().map_or(0.0, |snapshot| snapshot.fraction)),
            Some(RunState::Finished { fingerprint }) if *fingerprint == self.schedule_fingerprint(parent, schedule) => NpvScheduleStatus::UpToDate,
            Some(RunState::Finished { .. }) => NpvScheduleStatus::Stale,
        }
    }

    /// The NPV summary the list shows for a schedule: only for a run that is
    /// up to date.
    pub(crate) fn schedule_summary(&self, parent: &OptimizationScenario, schedule: &crate::model::npv_schedule::NpvSchedule) -> Option<NpvScheduleSummary> {
        (self.schedule_status(parent, schedule) == NpvScheduleStatus::UpToDate)
            .then(|| self.schedule_summaries.get(&schedule.id).copied())
            .flatten()
    }

    /// The result the schedule Results window shows.
    pub(crate) fn schedule_results_result(&self) -> Option<std::sync::Arc<crate::model::npv_schedule_run::NpvScheduleResult>> {
        match &self.schedule_results_view.as_ref()?.source {
            NpvScheduleResultsSource::Run { id, .. } => self.schedule_results.get(id).cloned(),
            NpvScheduleResultsSource::File { result, .. } => Some(std::sync::Arc::clone(result)),
        }
    }

    /// Whether a run is going or waiting, so the list keeps repainting.
    pub(crate) fn any_running(&self) -> bool {
        self.runs
            .values()
            .chain(self.schedule_runs.values())
            .any(|run| matches!(run, RunState::Queued | RunState::Running { .. }))
    }

    pub(crate) fn running_count(&self) -> usize {
        self.runs.values().filter(|run| matches!(run, RunState::Running { .. })).count()
    }
}

/// A workspace: one of the discipline-shaped arrangements of the window the
/// menu bar's tabs switch between.
///
/// The tab decides what the viewport bar carries, the way Blender's workspace
/// tabs decide what its editors show. Production, Drill & Blast and Geology are
/// built out; Survey transforms project data into local mine grids. Planning
/// carries the shared controls and is where scheduling tools will go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum Workspace {
    Production,
    DrillAndBlast,
    Geology,
    Survey,
    Planning,
}

impl Workspace {
    /// Every workspace, in the default tab order.
    pub(crate) const ALL: [Self; 5] = [Self::Production, Self::DrillAndBlast, Self::Geology, Self::Survey, Self::Planning];

    pub(crate) fn label(self) -> String {
        match self {
            Self::Production => tr!("ws-production"),
            Self::DrillAndBlast => tr!("ws-drill-and-blast"),
            Self::Geology => tr!("ws-geology"),
            Self::Planning => tr!("ws-planning"),
            Self::Survey => tr!("ws-survey"),
        }
    }

    /// Whether the tab can be selected at all yet.
    pub(crate) fn implemented(self) -> bool {
        matches!(self, Self::Production | Self::DrillAndBlast | Self::Geology | Self::Planning | Self::Survey)
    }

    /// Whether this workspace carries the mine production tools.
    ///
    /// The design menus and the tools that design a pit belong to production
    /// alone; [`Self::has_drawing_tools`] says who shares the drawing
    /// tools. A workspace without them keeps what is true everywhere: the
    /// project actions, the camera controls, the switches over how the scene is
    /// drawn, and the editors of its own discipline.
    pub(crate) fn has_production_tools(self) -> bool {
        matches!(self, Self::Production)
    }

    /// Whether this workspace carries the drawing toolbar and its settings.
    pub(crate) fn has_drawing_tools(self) -> bool {
        matches!(self, Self::Production | Self::Geology)
    }

    /// Whether this workspace edits strings on a section.
    pub(crate) fn edits_in_slice_view(self) -> bool {
        matches!(self, Self::Geology)
    }

    /// Whether this workspace's drawing tools take the next vertex typed, by
    /// point or by bearing and distance.
    pub(crate) fn has_drawing_aids(self) -> bool {
        matches!(self, Self::Geology)
    }
}

/// Simplify's dialog: the surface to thin and how far.
#[derive(Clone, Debug)]
pub(crate) struct SimplifyDialog {
    pub(crate) open: bool,
    pub(crate) surface: Option<TriangulationId>,
    /// The chosen surface's triangles, for the dialog's note.
    pub(crate) faces: usize,
    pub(crate) keep_percent: f64,
    /// Whether the surface may only be moved so far, and how far.
    pub(crate) limit_deviation: bool,
    pub(crate) max_deviation: f64,
    pub(crate) name: String,
    pub(crate) unload_source: bool,
}

impl Default for SimplifyDialog {
    fn default() -> Self {
        Self {
            open: false,
            surface: None,
            faces: 0,
            keep_percent: 10.0,
            limit_deviation: true,
            max_deviation: 0.25,
            name: String::new(),
            unload_source: true,
        }
    }
}

/// Rain Simulation's dialog: the surface and the storm to run over it.
#[derive(Clone, Debug)]
pub(crate) struct WaterDialog {
    pub(crate) open: bool,
    pub(crate) surface: Option<TriangulationId>,
    pub(crate) settings: crate::model::water::WaterSettings,
    /// Whether long triangle sides are split, and the length they are split
    /// down to.
    pub(crate) subdivide: bool,
    pub(crate) subdivide_m: f64,
}

impl Default for WaterDialog {
    fn default() -> Self {
        Self {
            open: false,
            surface: None,
            settings: Default::default(),
            subdivide: false,
            subdivide_m: 10.0,
        }
    }
}

/// One open water run's tab, in the row under the viewport bar of the
/// workspace the run was started from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WaterTab {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) workspace: Workspace,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WaterRunStatus {
    /// Still running, with how far it has got once it knows.
    Running(Option<f32>),
    Failed(String),
    Ready,
}

/// The open water run, as its tab shows it. Mirrored from the app.
#[derive(Clone, Debug)]
pub(crate) struct WaterShown {
    pub(crate) settings: crate::model::water::WaterSettings,
    pub(crate) status: WaterRunStatus,
    /// The instant of the run the viewport is showing, seconds in.
    pub(crate) instant_s: Option<f64>,
    /// How far into the run has been worked out so far, seconds: as far as
    /// the timeline can be taken while the rest is still running.
    pub(crate) loaded_s: f64,
}

/// The water runs' tabs and what the open one shows. Session-only: a run is
/// gone once its tab is closed.
#[derive(Default)]
pub(crate) struct WaterView {
    /// Mirrored from the app, in the order the runs were started.
    pub(crate) tabs: Vec<WaterTab>,
    /// The run whose tab is open in its workspace's row, or `None` while the
    /// workspace's own tab is. Kept while another workspace is up, so coming
    /// back finds the run still open.
    pub(crate) open: Option<u64>,
    /// The instant shown, seconds into the run.
    pub(crate) time_s: f64,
    pub(crate) playing: bool,
    /// The UI clock at the last frame playback moved the cursor.
    pub(crate) play_clock: Option<f64>,
    pub(crate) shown: Option<WaterShown>,
    /// The water the viewport draws: the open run's between the two kept
    /// instants either side of the cursor. Built by the app when those
    /// change.
    pub(crate) mesh: Option<std::sync::Arc<crate::rendering::water::WaterMesh>>,
    /// How far the cursor is from the earlier of the two to the later.
    pub(crate) blend: f32,
    /// Whether rain is falling at the cursor.
    pub(crate) raining: bool,
}

/// The groups of Setup's one step list, in the order they run: each is a
/// pipeline of its own, and each one after the first reads what the one
/// before it produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SetupGroup {
    Solids,
    Haulage,
    Schedule,
}

impl SetupGroup {
    pub(crate) const ALL: [Self; 3] = [Self::Solids, Self::Haulage, Self::Schedule];

    pub(crate) fn label(self) -> String {
        match self {
            Self::Solids => tr!("planning-page-solids"),
            Self::Haulage => tr!("planning-page-haulage"),
            Self::Schedule => tr!("planning-page-schedule"),
        }
    }
}

/// The Haulage Setup page's steps: how roads join and are driven, then the
/// trucks that drive them. The same enum indexes the pipeline in
/// [`crate::app::haulage_pipeline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HaulageStep {
    Network,
    TruckClasses,
}

impl HaulageStep {
    pub(crate) const ALL: [Self; 2] = [Self::Network, Self::TruckClasses];

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|step| *step == self).expect("every step is in ALL")
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Network => tr!("haul-step-network"),
            Self::TruckClasses => tr!("truck-classes"),
        }
    }
}

/// What Animate's video export records: stretches of the schedule played
/// back to back, how fast, and at how many frames a second.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VideoExportRequest {
    /// (start, end) in hours from Day 1, 00:00, in order and apart.
    pub(crate) segments: Vec<(f64, f64)>,
    /// Hours of schedule per second of video.
    pub(crate) hours_per_second: f64,
    pub(crate) fps: f64,
    /// The video's size in pixels.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Whether the destinations' and the machines' names are drawn.
    pub(crate) destination_labels: bool,
    pub(crate) machine_labels: bool,
}

impl VideoExportRequest {
    /// The schedule instant of each frame: the selected spans played back
    /// to back at the requested speed, each from its start, the last to its
    /// end.
    pub(crate) fn frame_times(&self) -> Vec<f64> {
        let step = self.hours_per_second / self.fps;
        let mut times = Vec::new();
        if !(step.is_finite() && step > 0.0) {
            return times;
        }
        for (index, &(start, end)) in self.segments.iter().enumerate() {
            let frames = ((end - start) / step).ceil().max(1.0) as usize;
            times.extend((0..frames).map(|frame| start + frame as f64 * step).filter(|time| *time < end));
            if index + 1 == self.segments.len() {
                times.push(end);
            }
        }
        times
    }
}

/// How much of the schedule Animate's playback covers in its set number of
/// seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlaybackSpan {
    Minute,
    Hour,
    Day,
    Week,
}

impl PlaybackSpan {
    pub(crate) const ALL: [Self; 4] = [Self::Minute, Self::Hour, Self::Day, Self::Week];

    pub(crate) fn hours(self) -> f64 {
        match self {
            Self::Minute => 1.0 / 60.0,
            Self::Hour => 1.0,
            Self::Day => 24.0,
            Self::Week => 168.0,
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Minute => tr!("animate-span-minute"),
            Self::Hour => tr!("animate-span-hour"),
            Self::Day => tr!("animate-span-day"),
            Self::Week => tr!("animate-span-week"),
        }
    }
}

/// The Planning workspace's tabs: Setup, where every input is, then the
/// views of what it produces. One row, so a tab always opens the same page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PlanningView {
    /// Every step of the Solids, Haulage and Schedule pipelines, in one list.
    Setup,
    /// Everything the Solids steps have generated, to look through rather
    /// than to configure.
    Reserves,
    Calendar,
    /// One timeline row per loader agent, along elapsed project time.
    Gantt,
    /// A chart per destination along the Gantt's own timeline.
    Charts,
    Animate,
}

impl PlanningView {
    pub(crate) const ALL: [Self; 6] = [Self::Setup, Self::Reserves, Self::Calendar, Self::Gantt, Self::Charts, Self::Animate];

    pub(crate) fn label(self) -> String {
        match self {
            Self::Setup => tr!("planning-page-setup"),
            Self::Reserves => tr!("planning-view-reserves"),
            Self::Calendar => tr!("planning-subpage-calendar"),
            Self::Gantt => tr!("planning-subpage-gantt"),
            Self::Charts => tr!("planning-subpage-charts"),
            Self::Animate => tr!("planning-subpage-animate"),
        }
    }
}

/// The Schedule Setup's steps, in the order the step tree lists them.
///
/// Configuration is the schedule's own name and the field read as tonnes; the
/// two fleet steps are the machines the Gantt draws its rows from; Scheduling
/// Readiness is the gate over everything before it, and over the Solids run
/// this schedule would be calculated from.
///
/// The same enum indexes the pipeline in [`crate::app::schedule_pipeline`] and
/// selects which panel the Setup page draws, so a step cannot be marked in the
/// tree without having somewhere to say why.
/// The text of whatever the Delays page has open, as it is being typed.
///
/// Text, not numbers: `Day 3 06:` is not yet an instant, and the stored delay
/// must not move until the field is left with something readable in it.
/// `source` is what the draft was opened from; a change from elsewhere
/// (an undo, a paste) reopens it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DelayDraft {
    pub(crate) selection: Option<DelaySelection>,
    pub(crate) source: String,
    /// A list's title or a roster's name.
    pub(crate) title: String,
    /// One `[start, end]` per list row.
    pub(crate) cells: Vec<[String; 2]>,
    /// A roster's first start, duration, repeat and end.
    pub(crate) roster: [String; 4],
    /// Each delay type's name, in order.
    pub(crate) type_names: Vec<String>,
    /// The paste box, while it is open.
    pub(crate) paste: Option<String>,
}

/// The Update Topography dialog: which surface, and which solids take it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TopographyUpdate {
    pub(crate) topography: Option<crate::model::triangulation::TriangulationId>,
    pub(crate) solids: Vec<crate::model::SolidId>,
}

/// What a chip in the Gantt's palette makes when it is dropped on a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GanttPaletteItem {
    Dig,
    Reclaim,
    Delay,
    /// A dozer, drill or MPU bar listing blasts.
    Blast,
    /// A drill and blast bar working another machine's blasts.
    Follow,
}

/// Where a delay or follow bar was dropped, held while its type or the
/// machine it follows is chosen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DelayDrop {
    pub(crate) session: u32,
    pub(crate) agent: Option<crate::model::schedule::LoaderAgentId>,
    pub(crate) priority: u32,
    pub(crate) insert: bool,
    pub(crate) start_h: f64,
    /// Where the type menu opens, in screen points.
    pub(crate) pos: egui::Pos2,
}

/// What the Delays page has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DelaySelection {
    Types,
    List(crate::model::schedule::DelayListId),
    Roster(crate::model::schedule::RosterId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ScheduleStep {
    Configuration,
    /// The dates the schedule runs between, and the colour each day is
    /// marked with.
    Periods,
    LoaderClasses,
    LoaderAgents,
    /// Delay types, delay lists and rosters.
    Delays,
    /// Drill and blast settings and each blast's starting stage.
    DrillBlast,
    Stockpiles,
    Dumps,
    Crushers,
    Destinations,
    TruckingRules,
    Cashflow,
    /// The Solids pipeline, run here when it is not current, and the
    /// tonnage each of its dig blocks reads on the chosen field.
    Solids,
    /// The Haulage pipeline, run here when it is not current, and whether
    /// each destination and pit reaches the roads.
    Haulage,
    Readiness,
}

impl ScheduleStep {
    /// Every step, in the order the step tree lists them.
    ///
    /// Destinations comes after the three places a destination can be defined
    /// and before Readiness: a rule names a destination, so the lists it
    /// chooses from have to be checked first, and the ground its source scopes
    /// name is only known once Readiness has the Solids run.
    /// Trucking Rules comes after Destinations because a trucking rule names
    /// them. Solids sits late because the Solids run moves on far more often
    /// than the setup does, and a step's change retires every step after it.
    /// Haulage follows it: it checks that each destination and each pit's dig
    /// blocks reach the roads, so it needs both.
    pub(crate) const ALL: [Self; 15] = [
        Self::Configuration,
        Self::Periods,
        Self::LoaderClasses,
        Self::LoaderAgents,
        Self::Delays,
        Self::DrillBlast,
        Self::Stockpiles,
        Self::Dumps,
        Self::Crushers,
        Self::Destinations,
        Self::TruckingRules,
        Self::Cashflow,
        Self::Solids,
        Self::Haulage,
        Self::Readiness,
    ];

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|step| *step == self).expect("every step is in ALL")
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Configuration => tr!("planning-configuration"),
            Self::Periods => tr!("periods-step"),
            Self::LoaderClasses => tr!("schedule-loader-classes"),
            Self::LoaderAgents => tr!("schedule-loader-agents"),
            Self::Delays => tr!("delay-step"),
            Self::DrillBlast => tr!("drill-blast-step"),
            Self::Haulage => tr!("schedule-step-road-access"),
            Self::Stockpiles => tr!("planning-stockpiles"),
            Self::Dumps => tr!("planning-dumps"),
            Self::Crushers => tr!("destination-crushers"),
            Self::Destinations => tr!("destination-destinations"),
            Self::TruckingRules => tr!("truck-rules"),
            Self::Cashflow => tr!("cashflow"),
            Self::Solids => tr!("schedule-step-block-tonnes"),
            Self::Readiness => tr!("schedule-readiness-step"),
        }
    }

    pub(crate) fn tree_id(self) -> &'static str {
        match self {
            Self::Configuration => "schedule_configuration",
            Self::Periods => "schedule_periods",
            Self::LoaderClasses => "schedule_loader_classes",
            Self::LoaderAgents => "schedule_loader_agents",
            Self::Delays => "schedule_delays",
            Self::DrillBlast => "schedule_drill_blast",
            Self::Haulage => "schedule_haulage",
            Self::Stockpiles => "schedule_stockpiles",
            Self::Dumps => "schedule_dumps",
            Self::Crushers => "schedule_crushers",
            Self::Destinations => "schedule_destinations",
            Self::TruckingRules => "schedule_trucking_rules",
            Self::Cashflow => "schedule_cashflow",
            Self::Solids => "schedule_solids",
            Self::Readiness => "schedule_readiness",
        }
    }
}

/// The setup location that can repair the prerequisite currently blocking a
/// Gantt run. Carrying the step prevents a generic navigation action from
/// depositing the user at an unrelated setup screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScheduleRepairTarget {
    Schedule(ScheduleStep),
    Solids(SolidsStep),
}

/// One Setup pipeline step's status as the step tree reads it.
///
/// Typed by the pipeline's own steps because the step it can be blocked by is
/// one of them - a stage view that could name either pipeline's steps would
/// let the trees be crossed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SetupStageView<S> {
    pub(crate) state: crate::app::planning_pipeline::StageState,
    pub(crate) message: Option<String>,
    pub(crate) diagnostics: Vec<crate::app::planning_pipeline::StageDiagnostic>,
    pub(crate) last_success: Option<crate::app::planning_pipeline::StageSummary>,
    /// How many entities its latest settled run saw, failed or not.
    pub(crate) last_seen: Option<usize>,
    /// The earlier step that has to run first, when this one cannot.
    pub(crate) blocked_by: Option<S>,
}

impl<S> Default for SetupStageView<S> {
    fn default() -> Self {
        Self {
            state: Default::default(),
            message: None,
            diagnostics: Vec::new(),
            last_success: None,
            last_seen: None,
            blocked_by: None,
        }
    }
}

pub(crate) type ScheduleStageView = SetupStageView<ScheduleStep>;
pub(crate) type HaulageStageView = SetupStageView<HaulageStep>;

/// One piece of ground a routing rule may name, as the run describes it.
///
/// Derived from the completed Solids run each time the run changes, never
/// stored: which benches and flitches exist is the run's answer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SourceScopeView {
    pub(crate) scope: crate::model::schedule::SourceScope,
    pub(crate) label: String,
    /// 0 for a whole pit, 1 for a bench of it, 2 for a flitch of that bench.
    pub(crate) depth: usize,
}

/// One destination's capacity as it is being typed.
///
/// Text, not a number: "" is unlimited and "0" is a destination that can
/// receive nothing, and a numeric draft could not hold the difference while
/// the field is being edited.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleDestinationDraft {
    pub(crate) id: crate::model::schedule::DestinationId,
    /// What the project held when this draft was seeded, so an edit made
    /// elsewhere replaces the draft rather than being overwritten by it.
    pub(crate) source: (String, Option<f64>, Option<f64>, u64, Option<u64>, Option<u64>),
    pub(crate) name: String,
    /// A stockpile's rest before reclaim, in hours.
    pub(crate) rest: String,
    /// A chunked stockpile's chunk size, blank for none.
    pub(crate) chunk: String,
    pub(crate) capacity: String,
    /// A crusher's default daily budget, blank for unlimited.
    pub(crate) crusher_default: String,
    pub(crate) dump_time: String,
}

/// One truck class's cells as they are being typed.
///
/// Text, not numbers: a half-typed payload is not a payload, and a numeric
/// draft would have to hold some number while it was being written.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleTruckClassDraft {
    pub(crate) id: crate::model::schedule::TruckClassId,
    /// What the project held when this draft was seeded, so an edit made
    /// elsewhere replaces the draft rather than being overwritten by it.
    pub(crate) source: (String, u64, u64, u64),
    pub(crate) name: String,
    pub(crate) payload: String,
    pub(crate) haul_source: String,
    pub(crate) maximum_speed: String,
    pub(crate) maximum_grade: String,
    pub(crate) dump_time: String,
    /// The class's default fleet size, as typed.
    pub(crate) units: String,
}

/// Which rule a condition being written belongs to.
///
/// One dialog serves both rule kinds: they ask exactly the same question of the
/// same field variables, and a second copy of it would be a second place for
/// `60 < Fe < 70` to be parsed slightly differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConditionOwner {
    Routing(crate::model::schedule::RuleId),
    Cashflow(crate::model::schedule::CashflowRuleId),
}

/// One cashflow rule's name and value as they are being typed.
///
/// Text, so a half-typed value - "-" on the way to "-35" - is not a value, and
/// so full stored precision survives an edit that does not change it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleCashflowDraft {
    pub(crate) id: crate::model::schedule::CashflowRuleId,
    pub(crate) source: (String, u64),
    pub(crate) name: String,
    pub(crate) value: String,
}

/// One trucking rule's name as it is being typed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleRuleNameDraft {
    pub(crate) id: crate::model::schedule::TruckingRuleId,
    pub(crate) source: String,
    pub(crate) name: String,
}

/// One routing rule's cells as they are being typed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleRuleDraft {
    pub(crate) id: crate::model::schedule::RuleId,
    pub(crate) source: String,
    pub(crate) name: String,
}

/// One field condition as it is being written.
///
/// Both ends of a range are kept as text and both inclusivity flags are
/// explicit: `60 < Fe < 70` is what the user typed and is stored as exactly
/// that, so nothing here may quietly close an endpoint.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleConditionDraft {
    pub(crate) rule: ConditionOwner,
    /// The condition being replaced, or `None` while a new one is being added.
    pub(crate) replacing: Option<crate::model::ReserveFieldId>,
    pub(crate) field: Option<crate::model::ReserveFieldId>,
    /// Selected category values, for a categorical field.
    pub(crate) values: Vec<String>,
    pub(crate) lower: String,
    pub(crate) lower_inclusive: bool,
    pub(crate) upper: String,
    pub(crate) upper_inclusive: bool,
}

/// The cells of one loader class as they are being typed.
///
/// The rate is kept as text, not a number: "3000." and "" are states a user
/// passes through, and snapping them to a number every frame would make the
/// field impossible to edit. It becomes a rate only when the edit is
/// committed, and a rate that will not parse is reported in place.
///
/// `source` is what the plan held when the draft was built. While the plan
/// still holds that, the typed text stands - which is what leaves an invalid
/// entry on screen with its error instead of snapping back. The moment the
/// plan moves on its own, through an undo, a redo or the edit landing, the
/// draft is rebuilt from it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleClassDraft {
    pub(crate) id: crate::model::schedule::LoaderClassId,
    pub(crate) source: (String, f64, f64, f64),
    pub(crate) name: String,
    pub(crate) rate: String,
    /// The rate this type reclaims at, typed on its own: the two rates are
    /// separate answers, so committing one must not carry the other with it.
    pub(crate) reclaim_rate: String,
    pub(crate) spot_time: String,
}

/// The editable cell of one loader agent, on the same rule as
/// [`ScheduleClassDraft`]. Its class is a combo, committed the moment it is
/// picked, so only the name needs a draft.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleAgentDraft {
    pub(crate) id: crate::model::schedule::LoaderAgentId,
    pub(crate) source: String,
    pub(crate) name: String,
}

/// Typed Optimisation settings, held against the values they were read from
/// so an edit elsewhere refreshes the fields.
#[derive(Clone, Debug)]
pub(crate) struct ScheduleExperimentDraft {
    pub(crate) source: (u32, u64, u64, u64, Option<usize>),
    pub(crate) end_day: String,
    pub(crate) interval_h: String,
    pub(crate) solve_seconds: String,
    pub(crate) relative_gap: String,
}

/// What one [`UiCommand::Schedule`] does to the fleet.
///
/// Split out from the command so every fleet edit carries the project it was
/// drawn from in one place, and so adding an edit cannot quietly skip that.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ScheduleEdit {
    /// Rename the project's schedule.
    SetName(String),
    /// Add a machine class - what it does, and the rate it works at in that
    /// kind's unit.
    AddClass {
        name: String,
        rate_tph: f64,
        kind: crate::model::schedule::MachineKind,
    },
    RenameClass {
        class: crate::model::schedule::LoaderClassId,
        name: String,
    },
    SetClassRate {
        class: crate::model::schedule::LoaderClassId,
        rate_tph: f64,
    },
    /// Delete a loader class. Refused, with the machines named, while any
    /// agent is still of that class.
    DeleteClass(crate::model::schedule::LoaderClassId),
    /// Add one machine of an existing class.
    AddAgent {
        name: String,
        class: crate::model::schedule::LoaderClassId,
    },
    RenameAgent {
        agent: crate::model::schedule::LoaderAgentId,
        name: String,
    },
    /// Move one machine to a different class, and so to that class's rate.
    SetAgentClass {
        agent: crate::model::schedule::LoaderAgentId,
        class: crate::model::schedule::LoaderClassId,
    },
    DeleteAgent(crate::model::schedule::LoaderAgentId),
    /// Save a Calendar view under its name, and show it.
    AddCalendarView(crate::model::schedule::calendar_views::CalendarView),
    /// Replace a saved Calendar view.
    SetCalendarView(crate::model::schedule::calendar_views::CalendarView),
    DeleteCalendarView(crate::model::schedule::calendar_views::CalendarViewId),
    /// Move a group of machines to just before another group, or to the end.
    MoveMachineGroup {
        kind: crate::model::schedule::MachineKind,
        before: Option<crate::model::schedule::MachineKind>,
    },
    /// Move a machine to just before another of its group, or to its end.
    MoveMachine {
        agent: crate::model::schedule::LoaderAgentId,
        before: Option<crate::model::schedule::LoaderAgentId>,
    },
    /// Apply one atomic calendar edit or rectangular paste/clear batch.
    SetCalendarCells {
        edits: Vec<crate::model::schedule::CalendarCellEdit>,
    },
    /// Nominate the reserve field whose summed value is read as tonnes, or
    /// clear the choice. Never inferred from a field's name.
    SetTonnageField(Option<crate::model::ReserveFieldId>),
    /// Read blocks with no tonnage on the chosen field as 0 t.
    SetUnmeasuredAsZero(bool),
    /// Set the logical-point height of dig-sequence bars on the Gantt.
    SetBarHeight(f32),
    /// Turn the Auto switches on or off; kept with the project.
    SetAutoRun(crate::model::schedule::AutoRun),
    /// Add an empty Gantt bar to one machine's lane - the row it was asked
    /// for - at the instant it was asked for. Its ground is chosen afterwards.
    AddBar {
        name: String,
        agent: Option<crate::model::schedule::LoaderAgentId>,
        priority: u32,
        /// The period the bar was created over, in hours from the schedule
        /// origin. A bar added while a later week is on screen belongs where
        /// it was asked for, not back at hour zero where it cannot be seen.
        window: crate::model::schedule::WorkWindow,
        /// Whether `priority` names a lane to open rather than one to join,
        /// as for [`ScheduleEdit::SetBarPlacement`].
        insert_lane: bool,
    },
    RenameBar {
        bar: crate::model::schedule::BarId,
        name: String,
    },
    /// Delete bars, all in one edit.
    DeleteBars(Vec<crate::model::schedule::BarId>),
    /// Copy a bar into an independent one: a fresh identity and its own
    /// membership list, so editing either never reaches the other.
    CopyBar(crate::model::schedule::BarId),
    /// Assign a bar to a machine, or take it off the fleet.
    SetBarAgent {
        bar: crate::model::schedule::BarId,
        agent: Option<crate::model::schedule::LoaderAgentId>,
    },
    /// Put a bar in a priority lane. Lower is higher priority.
    SetBarPriority {
        bar: crate::model::schedule::BarId,
        priority: u32,
    },
    /// Set the period a bar may be worked in - which is what dragging it
    /// along the Gantt does, and what dragging either of its edges resizes.
    /// The same edit carries a window typed into the numeric dialog, so both
    /// routes are subject to exactly the same validation.
    SetBarWindow {
        bar: crate::model::schedule::BarId,
        window: crate::model::schedule::WorkWindow,
    },
    /// Commit a Gantt drag's time, loader and lane as one undoable move.
    SetBarPlacement {
        bar: crate::model::schedule::BarId,
        agent: Option<crate::model::schedule::LoaderAgentId>,
        priority: u32,
        window: crate::model::schedule::WorkWindow,
        /// Whether `priority` names a lane to open rather than one to join.
        /// A bar let go between two lanes is asking for a lane of its own
        /// there, so that loader's bars from `priority` down move one lane
        /// further out to make the room. Part of the same edit, because a
        /// half-applied lane insert is a schedule with two bars in a lane
        /// that was meant to hold one.
        insert_lane: bool,
    },
    /// Put one dug block into a sequence's dig order, at `position` or - when
    /// that is past the end - after everything already in it. The pick names
    /// a block of the run the picker saw; the handler validates it against
    /// the current snapshot and constructs the stored reference itself, so a
    /// late pick cannot masquerade as current ground.
    #[allow(dead_code, reason = "constructed by the checkpoint 3 floating 3D block picker; the Gantt edits what is already in the order")]
    AddMember {
        bar: crate::model::schedule::BarId,
        position: usize,
        pick: crate::model::schedule::DigBlockPick,
    },
    /// Take one block out of the dig order. The block itself is untouched;
    /// only this bar's claim on it goes.
    #[allow(dead_code, reason = "emitted by the checkpoint 3 sequence editor's ordered list")]
    RemoveMember {
        bar: crate::model::schedule::BarId,
        position: usize,
    },
    /// Move one block to a different place in the dig order.
    #[allow(dead_code, reason = "emitted by the checkpoint 3 sequence editor's ordered list")]
    MoveMember {
        bar: crate::model::schedule::BarId,
        from: usize,
        to: usize,
    },
    /// Replace a bar's whole dig order with what the sequence editor drafted,
    /// as one undo step.
    ///
    /// `expected` is the order the draft was opened from. The handler refuses
    /// the edit when the bar no longer holds it - an undo, or an edit from
    /// somewhere else, while the window was open - rather than overwriting a
    /// newer order with an older list. Every member picked in the editing
    /// session is revalidated against the current snapshot on the way
    /// through, exactly as [`ScheduleEdit::AddMember`] does, so a pick that
    /// outlived its run is refused rather than having its provenance quietly
    /// refreshed to fit.
    SetBarMembers {
        bar: crate::model::schedule::BarId,
        expected: Vec<crate::model::schedule::DigBlockRef>,
        members: Vec<DraftMember>,
    },
    /// Switch destination routing on or off for this project. Off means the
    /// dig-only behaviour every project had before routing existed; nothing
    /// else on these pages turns it on.
    /// Add a destination with no geometry behind it - a crusher, or a
    /// stockpile or dump nobody has drawn.
    AddDestination {
        name: String,
        kind: crate::model::schedule::DestinationKind,
    },
    RenameDestination {
        destination: crate::model::schedule::StandaloneDestinationId,
        name: String,
    },
    /// Delete a standalone destination. Refused, with the rules named, while
    /// any rule still delivers to it.
    DeleteDestination(crate::model::schedule::StandaloneDestinationId),
    /// Set crusher grade-target cells in the Calendar, validated as one batch.
    SetGradeTargetCells {
        edits: Vec<crate::model::schedule::grade_targets::GradeTargetCellEdit>,
    },
    /// Set a stockpile's or dump's maximum tonnes, or clear it for unlimited.
    /// Addressed by destination id, so it reaches a solid-backed destination
    /// and a standalone one the same way.
    SetDestinationCapacity {
        destination: crate::model::schedule::DestinationId,
        capacity_t: Option<f64>,
    },
    /// Apply one atomic crusher-budget edit, or one rectangular paste or clear.
    SetCrusherCells {
        edits: Vec<crate::model::schedule::CrusherCellEdit>,
    },
    /// Set stockpile Mode cells in the Calendar, as one undo step.
    SetPileModeCells {
        edits: Vec<crate::model::schedule::stockpile_operation::PileModeCellEdit>,
    },
    /// Set whether a stockpile may build and reclaim at once, and how long
    /// new material rests before reclaim.
    SetStockpileOperating {
        destination: crate::model::schedule::DestinationId,
        simultaneous: bool,
        rest_h: f64,
    },
    /// Add a routing rule at the end of the priority order.
    AddRule {
        name: String,
        destinations: Vec<crate::model::schedule::DestinationId>,
    },
    /// Copy a rule into an independent one directly below it.
    DuplicateRule(crate::model::schedule::RuleId),
    DeleteRule(crate::model::schedule::RuleId),
    RenameRule {
        rule: crate::model::schedule::RuleId,
        name: String,
    },
    SetRuleEnabled {
        rule: crate::model::schedule::RuleId,
        enabled: bool,
    },
    /// Replace the destinations one rule may deliver to, in the order it
    /// should try them.
    SetRuleDestinations {
        rule: crate::model::schedule::RuleId,
        destinations: Vec<crate::model::schedule::DestinationId>,
    },
    SetRuleLoaders {
        rule: crate::model::schedule::RuleId,
        loaders: crate::model::schedule::LoaderSelection,
    },
    SetRuleSources {
        rule: crate::model::schedule::RuleId,
        sources: crate::model::schedule::MovementSourceSelection,
    },
    /// Replace one rule's whole condition list, validated as a set. `sources`
    /// goes with it when a category narrows what the rule can read, one undo.
    SetRuleConditions {
        rule: crate::model::schedule::RuleId,
        conditions: Vec<crate::model::schedule::FieldCondition>,
        sources: Option<crate::model::schedule::MovementSourceSelection>,
    },
    /// Move a rule one place along the priority order. `later` is down.
    MoveRule {
        rule: crate::model::schedule::RuleId,
        later: bool,
    },
    /// Add a truck class - a shared pool of one type of truck, starting with
    /// no trucks in it.
    AddTruckClass {
        name: String,
    },
    /// Copy a class, calendar overrides included, under a new id.
    DuplicateTruckClass(crate::model::schedule::TruckClassId),
    /// Delete a class. Refused, with the rules named, while one permits it.
    DeleteTruckClass(crate::model::schedule::TruckClassId),
    RenameTruckClass {
        class: crate::model::schedule::TruckClassId,
        name: String,
    },
    SetTruckClassPayload {
        class: crate::model::schedule::TruckClassId,
        payload_t: f64,
    },
    /// Both speeds at once: they are two halves of one travel cycle, and an
    /// editor that committed them separately would put two undo steps on the
    /// stack for one thought.
    SetTruckClassHaulage {
        class: crate::model::schedule::TruckClassId,
        speeds: Vec<crate::model::schedule::trucking::GradeSpeed>,
        maximum_speed_kph: f64,
        maximum_grade: f64,
        dump_time_s: f64,
    },
    SetDestinationDumpTime {
        destination: crate::model::schedule::StandaloneDestinationId,
        seconds: Option<f64>,
    },
    SetClassSpotTime {
        class: crate::model::schedule::LoaderClassId,
        seconds: f64,
    },

    /// Apply one atomic truck-calendar edit, or one rectangular paste or clear.
    SetTruckCells {
        edits: Vec<crate::model::schedule::TruckCellEdit>,
    },
    AddTruckingRule {
        name: String,
        classes: Vec<crate::model::schedule::TruckClassId>,
    },
    DuplicateTruckingRule(crate::model::schedule::TruckingRuleId),
    DeleteTruckingRule(crate::model::schedule::TruckingRuleId),
    RenameTruckingRule {
        rule: crate::model::schedule::TruckingRuleId,
        name: String,
    },
    SetTruckingRuleEnabled {
        rule: crate::model::schedule::TruckingRuleId,
        enabled: bool,
    },
    SetTruckingRuleLoaders {
        rule: crate::model::schedule::TruckingRuleId,
        loaders: crate::model::schedule::LoaderSelection,
    },
    SetTruckingRuleSources {
        rule: crate::model::schedule::TruckingRuleId,
        sources: crate::model::schedule::MovementSourceSelection,
    },
    SetTruckingRuleDestinations {
        rule: crate::model::schedule::TruckingRuleId,
        destinations: crate::model::schedule::DestinationSelection,
    },
    SetTruckingRuleClasses {
        rule: crate::model::schedule::TruckingRuleId,
        classes: Vec<crate::model::schedule::TruckClassId>,
    },
    /// Add a cashflow rule worth nothing.
    AddCashflowRule {
        name: String,
    },
    /// Copy a rule. Two identical rules contribute twice, deliberately.
    DuplicateCashflowRule(crate::model::schedule::CashflowRuleId),
    DeleteCashflowRule(crate::model::schedule::CashflowRuleId),
    RenameCashflowRule {
        rule: crate::model::schedule::CashflowRuleId,
        name: String,
    },
    SetCashflowRuleEnabled {
        rule: crate::model::schedule::CashflowRuleId,
        enabled: bool,
    },
    SetCashflowRuleActivity {
        rule: crate::model::schedule::CashflowRuleId,
        activity: crate::model::schedule::ActivitySelection,
    },
    SetCashflowRuleLoaders {
        rule: crate::model::schedule::CashflowRuleId,
        loaders: crate::model::schedule::LoaderSelection,
    },
    SetCashflowRuleSources {
        rule: crate::model::schedule::CashflowRuleId,
        sources: crate::model::schedule::MovementSourceSelection,
    },
    SetCashflowRuleDestinations {
        rule: crate::model::schedule::CashflowRuleId,
        destinations: crate::model::schedule::DestinationSelection,
    },
    SetCashflowRuleConditions {
        rule: crate::model::schedule::CashflowRuleId,
        conditions: Vec<crate::model::schedule::FieldCondition>,
        sources: Option<crate::model::schedule::MovementSourceSelection>,
    },
    /// Signed, and never clamped: a cost is a negative value.
    SetCashflowRuleValue {
        rule: crate::model::schedule::CashflowRuleId,
        value_per_tonne: f64,
    },
    /// The rate one machine type reclaims at. Separate from its dig rate:
    /// loading a pile back out is a different job, and editing one must not
    /// move the other.
    SetClassReclaimRate {
        class: crate::model::schedule::LoaderClassId,
        rate_tph: f64,
    },
    /// Which end of a stockpile's lots reclaim takes from.
    SetReclaimOrder {
        destination: crate::model::schedule::DestinationId,
        order: crate::model::schedule::ReclaimOrder,
    },
    /// Add a lot of opening stock at the newest end of a stockpile.
    AddOpeningLot {
        destination: crate::model::schedule::DestinationId,
        name: String,
        tonnes_t: f64,
    },
    /// Copy a lot, portions included, under fresh ids.
    DuplicateOpeningLot {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
    },
    DeleteOpeningLot {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
    },
    RenameOpeningLot {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
        name: String,
    },
    /// Move a lot one place along the oldest-to-newest order. `newer` is down.
    MoveOpeningLot {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
        newer: bool,
    },
    AddOpeningPortion {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
        tonnes_t: f64,
    },
    DeleteOpeningPortion {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
        portion: crate::model::schedule::OpeningPortionId,
    },
    SetOpeningPortionTonnes {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
        portion: crate::model::schedule::OpeningPortionId,
        tonnes_t: f64,
    },
    /// Set or clear one field's value on one portion. `None` returns it to
    /// missing, which no condition matches and which is not zero.
    SetOpeningPortionValue {
        destination: crate::model::schedule::DestinationId,
        lot: crate::model::schedule::OpeningLotId,
        portion: crate::model::schedule::OpeningPortionId,
        field: crate::model::ReserveFieldId,
        value: Option<crate::model::schedule::OpeningValue>,
    },
    /// Add a Gantt bar that reclaims from an explicitly permitted set of
    /// stockpiles. No viewport picking: a reclaim bar names piles, not ground.
    AddReclaimBar {
        name: String,
        agent: Option<crate::model::schedule::LoaderAgentId>,
        priority: u32,
        window: crate::model::schedule::WorkWindow,
        sources: Vec<crate::model::schedule::DestinationId>,
        maximum_t: Option<f64>,
        /// Open a lane of its own at `priority` first, as a drop on a lane edge asks.
        insert_lane: bool,
    },
    /// Replace the set of stockpiles a reclaim bar may draw on and the most
    /// it may take over the whole calculation (`None` for no cap of its own),
    /// as one edit. The set is never empty, and never a silent repair of an
    /// entry that no longer resolves.
    SetReclaim {
        bar: crate::model::schedule::BarId,
        sources: Vec<crate::model::schedule::DestinationId>,
        maximum_t: Option<f64>,
    },
    /// Set what a machine class does: load, doze, drill or charge.
    SetClassKind {
        class: crate::model::schedule::LoaderClassId,
        kind: crate::model::schedule::MachineKind,
    },
    /// Set what a loader class's machines are drawn as in Animate.
    SetClassLoaderType {
        class: crate::model::schedule::LoaderClassId,
        loader_type: crate::model::schedule::LoaderType,
    },
    /// Replace the drill and blast settings, as one edit.
    SetDrillBlast(crate::model::schedule::DrillBlastSettings),
    SetBlastWindows(Vec<crate::model::schedule::drill_blast::BlastWindow>),
    /// Set the stage blasts start the schedule at.
    SetBlastStatus {
        blasts: Vec<crate::model::schedule::BlastRef>,
        stage: crate::model::schedule::BlastStage,
    },
    /// Give a blast its own pattern, or `None` to use the default.
    SetBlastPattern {
        blast: crate::model::schedule::BlastRef,
        pattern: Option<crate::model::schedule::DrillPattern>,
    },
    /// Add a dozer, drill or MPU bar listing blasts in order.
    AddBlastBar {
        agent: Option<crate::model::schedule::LoaderAgentId>,
        priority: u32,
        window: crate::model::schedule::WorkWindow,
        insert_lane: bool,
        members: Vec<crate::model::schedule::BlastRef>,
    },
    /// Replace a blast bar's blasts, as one edit.
    SetBlastMembers {
        bar: crate::model::schedule::BarId,
        members: Vec<crate::model::schedule::BlastRef>,
    },
    /// Optimisation settings. Persisted and undoable like every other plan
    /// setting, and edited in every build.
    SetExperimentHorizon {
        end_day: u32,
        interval_h: f64,
    },
    /// The date of Day 1, or none. Display only; see
    /// [`crate::model::schedule::periods`].
    SetStartDate(Option<chrono::NaiveDate>),
    /// Mark periods (Day 1 is 0) with a colour, or clear their marks.
    SetPeriodColors {
        periods: Vec<u32>,
        color: Option<[u8; 3]>,
    },
    SetExperimentSolveLimits {
        seconds: f64,
        relative_gap: f64,
    },
    SetExperimentGradeUnit {
        field: crate::model::ReserveFieldId,
        unit: Option<crate::model::schedule::experiment::GradeUnit>,
    },
    SetStockpileRepresentation {
        destination: crate::model::schedule::DestinationId,
        representation: crate::model::schedule::experiment::StockpileRepresentation,
    },
    /// Replace a stockpile's opening stock with one blend, held as one chunk
    /// or split by the pile's chunk size.
    SetOpeningBlend {
        destination: crate::model::schedule::DestinationId,
        blend: crate::model::schedule::inventory::OpeningBlend,
    },
    /// A chunked pile's receiving chunk size; `None` clears it.
    SetStockpileChunkSize {
        destination: crate::model::schedule::DestinationId,
        chunk_t: Option<f64>,
    },
    /// Add a delay bar to one machine's lane: while it has priority the
    /// machine stands.
    AddDelayBar {
        agent: Option<crate::model::schedule::LoaderAgentId>,
        priority: u32,
        window: crate::model::schedule::WorkWindow,
        kind: Option<crate::model::schedule::DelayTypeId>,
        insert_lane: bool,
    },
    /// Add a follow bar: while it has priority the machine works `leader`'s
    /// blasts.
    AddFollowBar {
        agent: Option<crate::model::schedule::LoaderAgentId>,
        priority: u32,
        window: crate::model::schedule::WorkWindow,
        leader: crate::model::schedule::LoaderAgentId,
        insert_lane: bool,
    },
    /// Change which machine a follow bar follows.
    SetFollowLeader {
        bar: crate::model::schedule::BarId,
        leader: crate::model::schedule::LoaderAgentId,
    },
    /// Change what kind of delay a delay bar is.
    SetDelayBarType {
        bar: crate::model::schedule::BarId,
        kind: Option<crate::model::schedule::DelayTypeId>,
    },
    AddDelayType {
        name: String,
        color: [u8; 3],
    },
    RenameDelayType {
        kind: crate::model::schedule::DelayTypeId,
        name: String,
    },
    SetDelayTypeColor {
        kind: crate::model::schedule::DelayTypeId,
        color: [u8; 3],
    },
    /// Refused, with the users named, while any bar, list or roster is of it.
    DeleteDelayType(crate::model::schedule::DelayTypeId),
    AddDelayList {
        title: String,
    },
    RenameDelayList {
        list: crate::model::schedule::DelayListId,
        title: String,
    },
    SetDelayListType {
        list: crate::model::schedule::DelayListId,
        kind: Option<crate::model::schedule::DelayTypeId>,
    },
    /// Replace one list's whole table: a cell edit, an added or deleted row
    /// and a paste are each one undo step.
    SetDelayListEntries {
        list: crate::model::schedule::DelayListId,
        entries: Vec<crate::model::schedule::DelayEntry>,
    },
    DeleteDelayList(crate::model::schedule::DelayListId),
    AddRoster {
        name: String,
    },
    /// Replace one roster's settings, its identity kept.
    SetRoster(crate::model::schedule::Roster),
    DeleteRoster(crate::model::schedule::RosterId),
}

/// One opening lot's name and its portions' tonnages as they are being typed.
///
/// Text, not numbers: a half-typed figure is not a tonnage, and the stored
/// value must not move until the field is left with something valid in it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleLotDraft {
    pub(crate) destination: crate::model::schedule::DestinationId,
    pub(crate) lot: crate::model::schedule::OpeningLotId,
    /// What the lot held when this draft was opened, so an edit from elsewhere
    /// replaces the draft rather than being overwritten by it.
    pub(crate) source: String,
    pub(crate) name: String,
    /// One entry per portion, in the lot's order: its id and its tonnage.
    pub(crate) portions: Vec<(crate::model::schedule::OpeningPortionId, String)>,
    /// One entry per numerical value being typed. A field with no entry is
    /// missing, which is what an empty field commits back to.
    pub(crate) values: Vec<(crate::model::schedule::OpeningPortionId, crate::model::ReserveFieldId, String)>,
}

/// The New Bar / Rename Bar dialog's draft.
///
/// Nothing reaches the project until the name is valid and the user confirms
/// it, so cancelling leaves the schedule - and the project's dirty marker -
/// exactly as it found them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarNameDialog {
    pub(crate) target: crate::model::schedule::BarId,
    /// The name being typed. Empty is a real answer rather than a missing
    /// one: it clears the override and returns the bar to the name its
    /// ground derives.
    pub(crate) name: String,
}

#[derive(Clone, Debug)]
pub(crate) struct BlastWindowDialog {
    pub(crate) session: u32,
    pub(crate) opened: Vec<crate::model::schedule::drill_blast::BlastWindow>,
    pub(crate) id: Option<u64>,
    pub(crate) start: String,
    pub(crate) end: String,
    pub(crate) daily: bool,
}

/// An interactive blast sequence draft, applied as one schedule edit.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlastBarDialog {
    pub(crate) session: u32,
    pub(crate) edition: u64,
    pub(crate) generation: Option<u64>,
    pub(crate) opened_from: Vec<crate::model::schedule::BlastRef>,
    pub(crate) view: SolidPreviewView,
    pub(crate) target: Option<crate::model::schedule::BarId>,
    pub(crate) members: Vec<crate::model::schedule::BlastRef>,
    pub(crate) agent: Option<crate::model::schedule::LoaderAgentId>,
    pub(crate) priority: u32,
    pub(crate) insert_lane: bool,
    pub(crate) start_h: f64,
    pub(crate) end_h: f64,
    /// The order-preview slider, `0..=members.len()`: at *k* the first *k*
    /// blasts draw as fired and are taken off the pane, which uncovers the
    /// ground under them for the next pick - as the dig sequence editor's
    /// slider does for dug blocks. Not a time axis.
    pub(crate) preview: usize,
}

/// One blast of the Solids run, as the Drill & Blast page lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlastListEntry {
    pub(crate) reference: crate::model::schedule::BlastRef,
    pub(crate) name: String,
    pub(crate) solid_name: String,
    pub(crate) bench_base: f64,
    pub(crate) bench_top: f64,
    pub(crate) area: f64,
    /// The faces, to tell whether a stored reference is this blast.
    pub(crate) face: std::sync::Arc<crate::model::arrangement::Face>,
}

impl BlastListEntry {
    pub(crate) fn holds(&self, blast: &crate::model::schedule::BlastRef) -> bool {
        blast.solid == self.reference.solid && (blast.bench - self.bench_base).abs() < 1e-6 && crate::model::arrangement::point_in_face(&self.face, glam::DVec2::from(blast.anchor))
    }

    /// The blast's ground path, the way lists show a blast.
    pub(crate) fn label(&self) -> String {
        crate::ui::elements::solids_view::blast_path(&self.solid_name, self.bench_base, &self.name)
    }
}

/// The Drill & Blast settings as typed: each number a string until it parses.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DrillBlastDraft {
    pub(crate) source: crate::model::schedule::DrillBlastSettings,
    /// Burden, spacing, subdrill, hole diameter, stemming, density, buffer,
    /// window start, window end.
    pub(crate) fields: [String; 9],
}

/// One blast's own pattern as typed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlastPatternDraft {
    pub(crate) blast: crate::model::schedule::BlastRef,
    pub(crate) source: crate::model::schedule::DrillPattern,
    /// Burden, spacing, subdrill.
    pub(crate) fields: [String; 3],
}

pub(crate) struct ReclaimBarDialog {
    pub(crate) target: Option<crate::model::schedule::BarId>,
    /// The permitted stockpiles, as the draft holds them. Entries that no
    /// longer resolve stay in the list and stay removable.
    pub(crate) sources: Vec<crate::model::schedule::DestinationId>,
    pub(crate) agent: Option<crate::model::schedule::LoaderAgentId>,
    pub(crate) priority: u32,
    /// Whether `priority` is a lane to open rather than one to join.
    pub(crate) insert_lane: bool,
    pub(crate) start: String,
    pub(crate) end: String,
    pub(crate) maximum: String,
}

/// What a drag on a bar is doing to its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GanttDragMode {
    /// The whole window, keeping its length.
    Move,
    ResizeStart,
    ResizeEnd,
}

/// A bar being dragged or resized along the Gantt.
///
/// A drag moves or resizes the bar's work window and nothing else. Not its
/// tonnes, because what a bar holds is its dig order and a drag that changed
/// tonnes would be a drag that changed the plan; not its machine or its lane,
/// because both are decisions, and reading one off a pointer position would
/// make it an accident. Those are chosen from the bar's own menu, where what
/// is being chosen is named.
///
/// The drag previews in this state and commits once, on release, so one drag
/// is one undo step rather than one per frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GanttDrag {
    /// The project the drag took hold in. A drag is pointer state, and the
    /// pointer outlives a project switch; without this, a drag begun in one
    /// project could release onto the same-numbered bar of its successor.
    pub(crate) session: u32,
    pub(crate) bar: crate::model::schedule::BarId,
    pub(crate) mode: GanttDragMode,
    /// The window the bar held when the drag began, in seconds. What the
    /// commit compares against, so a drag that ends where it started commits
    /// nothing.
    pub(crate) from_start_seconds: f64,
    pub(crate) from_end_seconds: Option<f64>,
    /// Where along the bar the pointer took hold, in seconds, so the bar does
    /// not jump its own width on the first movement.
    pub(crate) grab_offset_seconds: f64,
    /// Where the drag has the window now, in seconds. Drawn, not stored on the
    /// project, until the drag is released.
    pub(crate) preview_start_seconds: f64,
    pub(crate) preview_end_seconds: Option<f64>,
    pub(crate) from_agent: Option<crate::model::schedule::LoaderAgentId>,
    pub(crate) from_priority: u32,
    pub(crate) preview_agent: Option<crate::model::schedule::LoaderAgentId>,
    pub(crate) preview_priority: u32,
    /// Whether the drag is over the seam between two lanes rather than over a
    /// lane: released there it opens a lane of its own at `preview_priority`,
    /// pushing that loader's bars from there down one lane further out.
    pub(crate) preview_insert: bool,
    /// Whether the pointer has actually moved. A click that never moves is a
    /// selection, and must not commit an edit or dirty the project.
    pub(crate) moved: bool,
}

impl GanttDrag {
    pub(crate) fn preview_window(self) -> crate::model::schedule::WorkWindow {
        crate::model::schedule::WorkWindow {
            start_h: self.preview_start_seconds / GanttView::HOUR,
            end_h: self.preview_end_seconds.map(|end| end / GanttView::HOUR),
        }
    }
}

/// The numeric work-window dialog's draft.
///
/// Kept as text rather than parsed numbers so a half-typed entry stays on
/// screen with its error instead of snapping back to the last valid value,
/// and so an empty end reads as open-ended rather than as zero.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarWindowDialog {
    pub(crate) bar: crate::model::schedule::BarId,
    pub(crate) start: String,
    pub(crate) end: String,
}

impl BarWindowDialog {
    pub(crate) fn of(bar: crate::model::schedule::BarId, window: crate::model::schedule::WorkWindow) -> Self {
        Self {
            bar,
            start: crate::ui::elements::schedule_delays::instant_text(window.start_h),
            end: window.end_h.map(crate::ui::elements::schedule_delays::instant_text).unwrap_or_default(),
        }
    }

    /// The window this draft describes, or `None` while it does not describe
    /// one. An empty end is open-ended and is not an error; anything else that
    /// does not parse is.
    pub(crate) fn window(&self) -> Option<crate::model::schedule::WorkWindow> {
        let start_h = crate::ui::elements::schedule_delays::read_time(&self.start)?;
        let end_h = match self.end.trim() {
            "" => None,
            text => Some(crate::ui::elements::schedule_delays::read_time(text)?),
        };
        let window = crate::model::schedule::WorkWindow { start_h, end_h };
        window.is_valid().then_some(window)
    }
}

/// One member of a sequence as the panels show it: what the current run says
/// about the ground at that place in the dig order. The dig order itself is
/// persistent plan data; only the answers here are per-run.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleMemberView {
    /// Its place in the dig order, from 1.
    pub(crate) position: usize,
    /// The block's name and solid in the Solids panels, when the reference
    /// resolved.
    pub(crate) name: Option<String>,
    /// The dig area it belongs to, which is what a bar is named after.
    pub(crate) area: Option<String>,
    pub(crate) solid_name: Option<String>,
    pub(crate) solid_type: Option<String>,
    pub(crate) bench: Option<String>,
    pub(crate) blast: Option<String>,
    pub(crate) flitch: Option<String>,
    /// Why the reference did not resolve, when it did not.
    pub(crate) unresolved: Option<String>,
    /// Its complete measured tonnage, when everything needed to state one was
    /// there. Never a quiet zero.
    pub(crate) tonnes: Option<f64>,
}

impl ScheduleMemberView {
    /// The block's full ground path, `Pit A/336/1/344/3`, when it resolved.
    pub(crate) fn path(&self) -> Option<String> {
        let parts = [&self.solid_name, &self.bench, &self.blast, &self.flitch, &self.name];
        let parts: Option<Vec<&str>> = parts.into_iter().map(|part| part.as_deref()).collect();
        parts.map(|parts| crate::ui::elements::solids_view::ground_path(&parts))
    }
}

/// One bar's readiness as the Gantt draws it, mirrored from the readiness
/// report every frame the Gantt is on screen.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleBarView {
    pub(crate) bar: crate::model::schedule::BarId,
    /// Ground-derived name used while the bar has no authored override.
    pub(crate) default_name: String,
    pub(crate) ready: bool,
    pub(crate) tonnes: Option<f64>,
    pub(crate) members: Vec<ScheduleMemberView>,
    /// A reclaim bar's permitted stockpiles as they are currently named, in
    /// the bar's authored order, with an unresolved entry named as such.
    /// Empty for a dig bar.
    pub(crate) reclaim_sources: Vec<String>,
    pub(crate) problems: Vec<String>,
}

/// One member of a sequence editor's draft.
///
/// Ground the bar already held is carried through exactly as it was stored:
/// applying an edit must never refresh a provenance stamp that could not be
/// re-derived, because that stamp is the whole point of the identity layer. A
/// block picked in this editing session is carried as the *pick* it was,
/// naming the run it was picked from, and becomes a stored reference only at
/// the command boundary - where the generation is checked against whatever
/// snapshot is current by then, which may be a later one than the pick saw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DraftMember {
    Held(crate::model::schedule::DigBlockRef),
    Picked(crate::model::schedule::DigBlockPick),
}

/// A press being held in the sequence editor's dig order.
///
/// Which gesture it is was settled at the press rather than inferred from the
/// movement, because both gestures are the same movement - a drag down a list.
/// A press on a row outside the selection sweeps a new one out of the rows it
/// crosses; a press on a row inside it carries the whole selection to wherever
/// it is let go. That is the rule a file list uses, and it is the only reading
/// under which selecting several rows and then moving them are both possible
/// with one pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SequenceListDrag {
    pub(crate) mode: SequenceListDragMode,
    /// The row the press landed on. A sweep runs from here to the row under
    /// the pointer.
    pub(crate) from: usize,
    /// Where a carry would drop the rows it holds: a gap in the order,
    /// `0..=members.len()`, counted before anything is taken out.
    pub(crate) to: usize,
}

/// One left-drag across the sequence editor's 3D pane, picking every dig
/// block it crosses.
///
/// `flitch` is the base RL of the first block the stroke took, and it is the
/// stroke's whole extent: a later block on any other flitch is not painted.
/// A stroke reads as one pass over one working level, and the pane is a
/// picture - ground a flitch below is *behind* what the pointer is crossing,
/// not beside it, so a stroke that slid onto it would add blocks the user
/// never saw themselves touch. It is held here rather than in the draft
/// because a stroke is a gesture, not an edit: cancelling the editor leaves
/// nothing of it behind.
///
/// It outlives the button: a stroke's last picks are answered frames after
/// the release, and by then the block they took has been lifted off the
/// image to uncover the flitch below. Each pick says it came from a stroke,
/// so it is still held to this flitch; the next stroke replaces it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SequencePaint {
    pub(crate) flitch: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SequenceListDragMode {
    /// Select the rows the pointer crosses.
    Sweep,
    /// Move the selected rows to where the pointer is let go.
    Carry,
}

/// The floating 3D sequence editor's draft.
///
/// A member list alone is not enough to apply safely, because the window
/// stays open across frames in which anything can happen: the project can be
/// closed, the bar deleted, the order undone, or Dig Strips rerun. So the
/// draft carries what it needs to *refuse* rather than to guess - the session
/// it was opened under, the bar it edits, the member list it was opened from,
/// and, inside each new member, the run generation it was picked against.
///
/// Nothing here is durable. Cancelling discards it and touches no project
/// state at all, and the draft is dropped outright when the project changes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SequenceDraft {
    /// The project session the editor was opened under. A fresh project
    /// numbers its first bar `0` too, so an id alone could land on unrelated
    /// work rather than failing to resolve.
    pub(crate) session: u32,
    pub(crate) bar: crate::model::schedule::BarId,
    /// Which instance of this editor the draft is. Every opened draft - a
    /// fresh open, a close and reopen of the *same* bar, a Reload - takes the
    /// next number, so a click made in one editing session can never be
    /// answered into another, however similar the two look.
    pub(crate) edition: u64,
    /// The bar's dig order exactly as it stood when the editor opened. Apply
    /// refuses when the bar no longer holds this, rather than overwriting a
    /// newer edit with an older list.
    pub(crate) opened_from: Vec<crate::model::schedule::DigBlockRef>,
    pub(crate) members: Vec<DraftMember>,
    /// The selected rows of the ordered list, as positions - the order is
    /// what is being edited, and two positions can hold ground that resolves
    /// to nothing at all. A set rather than one row because a run of rows is
    /// moved through the order together, which is how a dig order is actually
    /// rearranged.
    pub(crate) selected: std::collections::BTreeSet<usize>,
    /// The order-preview slider, `0..=members.len()`: at *k* the first *k*
    /// blocks draw as dug. This previews the authored order and nothing else.
    /// It is not a time axis, consults no loader rate, and is not the
    /// whole-schedule playback the dispatch stage will drive.
    pub(crate) preview: usize,
    /// This editor's own camera, so opening it moves nothing in the main
    /// viewport or on the Solids pages.
    pub(crate) view: SolidPreviewView,
    /// Set once Cancel or the window's close button is pressed with unapplied
    /// changes, so discarding them is asked about rather than done.
    pub(crate) confirming_close: bool,
}

impl SequenceDraft {
    /// Source of the instance numbers above. Global rather than per-editor
    /// state so every construction site - including a Reload inside the window
    /// - shares one sequence, with nothing to reset or keep in step.
    pub(crate) fn next_edition() -> u64 {
        static EDITION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        EDITION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn open(session: u32, bar: crate::model::schedule::BarId, members: &[crate::model::schedule::DigBlockRef]) -> Self {
        Self {
            session,
            bar,
            edition: Self::next_edition(),
            opened_from: members.to_vec(),
            members: members.iter().copied().map(DraftMember::Held).collect(),
            selected: std::collections::BTreeSet::new(),
            // Nothing dug: the editor opens on the whole authored order, and
            // the slider walks forward through it from there.
            preview: 0,
            view: SolidPreviewView::default(),
            confirming_close: false,
        }
    }

    /// Whether the draft holds anything the bar does not. A draft that only
    /// ever looked at the order has nothing to discard, so closing it asks
    /// nothing.
    pub(crate) fn is_dirty(&self) -> bool {
        self.members.len() != self.opened_from.len()
            || self
                .members
                .iter()
                .zip(&self.opened_from)
                .any(|(member, held)| !matches!(member, DraftMember::Held(reference) if reference == held))
    }
}

/// One draft member as the sequence editor shows it, measured against the run
/// the project currently holds. Mirrored out of
/// [`crate::app::commands::schedule_readiness`] while the editor is open, and
/// cleared when it is not, so the editor can never describe a member against
/// a run it was not measured from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SequenceMemberView {
    /// The block's name and solid in the Solids panels, when it resolved.
    pub(crate) name: Option<String>,
    pub(crate) solid_name: Option<String>,
    pub(crate) solid_type: Option<String>,
    pub(crate) bench: Option<String>,
    pub(crate) blast: Option<String>,
    pub(crate) flitch: Option<String>,
    /// Why it did not resolve, when it did not. An unresolved member stays in
    /// the list, stays numbered and stays removable.
    pub(crate) unresolved: Option<String>,
    pub(crate) tonnes: Option<f64>,
    /// True when this member was picked against a run that has since been
    /// replaced. Apply will refuse it; saying so here is what stops that
    /// being a surprise.
    pub(crate) stale_pick: bool,
    /// The block of the current run this member landed on, so the display
    /// list can pick it out without resolving every reference a second time.
    /// Session-scoped and display-only: nothing durable is ever keyed by it.
    pub(crate) block: Option<crate::model::DigBlockId>,
}

/// The schedule's own name as it is being typed, and what the plan held when
/// the typing started. See [`ScheduleClassDraft`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleNameDraft {
    pub(crate) source: String,
    pub(crate) text: String,
}

/// Which row of one loader's calendar group a cell sits in.
///
/// Input rows carry the authored [`crate::model::schedule::CalendarField`] they
/// edit. The scheduled-tonnes row is read back off a calculated result and is
/// never authored, so it has no field to name and can produce no edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CalendarRow {
    Input(crate::model::schedule::CalendarField),
    /// What the crushers' grade bands cost that day, which the schedule's value
    /// on Improve and the report is net of and the movement value is not.
    GradePenalty,
    /// Tonnes a loader dug out of the ground in the period.
    DigTonnes,
    /// Tonnes a loader reclaimed from stockpiles in the period. Kept apart
    /// from [`Self::DigTonnes`]: the two are not one "mined" figure.
    ReclaimTonnes,
    /// How much of the loader's productive time the schedule used: hours
    /// digging and reclaiming at its rates, over the hours its availability
    /// and utilisation leave it.
    ScheduledUtilisation,
    /// A crusher's maximum tonnes for the period, the one destination input the
    /// Calendar carries. Stockpile and dump capacities stay in Setup: they are a
    /// figure for the whole calculation, not for a day of it.
    CrusherLimit,
    /// A stockpile's daily mode: building, reclaiming, both or neither.
    PileMode,
    /// One truck class's fleet size or time percentages for the period. Sized
    /// here rather than in Setup because a fleet changes day to day, unlike the
    /// truck itself.
    Truck(crate::model::schedule::TruckField),
    /// Truck-hours one class spent hauling in the period.
    TruckHours,
    TruckCycle,
    TruckTonneKm,
    /// What a destination received in the period. For a crusher this is what
    /// it processed, direct mining and reclaim together.
    Received,
    /// What was reclaimed out of a stockpile in the period.
    Reclaimed,
    /// A balance at the end of the period: a stockpile's closing inventory,
    /// opening stock included, or a dump's cumulative deposit.
    Cumulative,
    /// One editable input of a crusher's daily grade target.
    GradeInput(crate::model::ReserveFieldId, crate::model::schedule::grade_targets::GradeTargetInput),
    /// The tonnes-weighted grade a crusher received that day.
    GradeActual(crate::model::ReserveFieldId),
    /// The schedule's movement value for the period, in the plan's currency.
    Value,
    /// What a dozer, drill or MPU did in the period, in its own unit.
    BlastWork,
}

impl CalendarRow {
    pub(crate) fn field(self) -> Option<crate::model::schedule::CalendarField> {
        match self {
            Self::Input(field) => Some(field),
            _ => None,
        }
    }

    /// Whether this row is read back off a calculated result rather than
    /// authored. A calculated row is selectable, so it can be copied, and
    /// nothing more.
    pub(crate) fn is_calculated(self) -> bool {
        matches!(
            self,
            Self::DigTonnes
                | Self::BlastWork
                | Self::ReclaimTonnes
                | Self::ScheduledUtilisation
                | Self::TruckHours
                | Self::TruckCycle
                | Self::TruckTonneKm
                | Self::Received
                | Self::Reclaimed
                | Self::Cumulative
                | Self::GradeActual(_)
                | Self::Value
                | Self::GradePenalty
        )
    }

    /// The truck-calendar field this row edits, when it is one.
    pub(crate) fn truck_field(self) -> Option<crate::model::schedule::TruckField> {
        match self {
            Self::Truck(field) => Some(field),
            _ => None,
        }
    }
}

/// Whose calendar group a row belongs to.
///
/// One address type for both halves of the grid: the selection, the clipboard
/// rectangle and the keyboard all measure rows the same way whether they are a
/// loader's settings or a destination's receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CalendarOwner {
    /// The schedule as a whole, which owns only calculated rows.
    Schedule,
    Loader(crate::model::schedule::LoaderAgentId),
    Truck(crate::model::schedule::TruckClassId),
    Destination(crate::model::schedule::DestinationId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CalendarCellAddress {
    pub(crate) owner: CalendarOwner,
    pub(crate) row: CalendarRow,
    pub(crate) cell: crate::model::schedule::CalendarCell,
}

impl CalendarCellAddress {
    pub(crate) fn agent(self) -> Option<crate::model::schedule::LoaderAgentId> {
        match self.owner {
            CalendarOwner::Loader(agent) => Some(agent),
            CalendarOwner::Schedule | CalendarOwner::Truck(_) | CalendarOwner::Destination(_) => None,
        }
    }

    pub(crate) fn truck(self) -> Option<crate::model::schedule::TruckClassId> {
        match self.owner {
            CalendarOwner::Truck(class) => Some(class),
            CalendarOwner::Schedule | CalendarOwner::Loader(_) | CalendarOwner::Destination(_) => None,
        }
    }

    pub(crate) fn destination(self) -> Option<crate::model::schedule::DestinationId> {
        match self.owner {
            CalendarOwner::Destination(destination) => Some(destination),
            CalendarOwner::Schedule | CalendarOwner::Loader(_) | CalendarOwner::Truck(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CalendarSelection {
    pub(crate) anchor: CalendarCellAddress,
    pub(crate) focus: CalendarCellAddress,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CalendarCellDraft {
    pub(crate) address: CalendarCellAddress,
    pub(crate) text: String,
    pub(crate) error: Option<String>,
    pub(crate) request_focus: bool,
}

/// Transient spreadsheet state, reset when the active project runtime moves.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleCalendarView {
    pub(crate) runtime: u32,
    pub(crate) visible_days: u32,
    pub(crate) scroll_x: f32,
    pub(crate) scroll_y: f32,
    pub(crate) collapsed: std::collections::HashSet<CalendarOwner>,
    /// Crusher grades whose target inputs are shown; folded away by default.
    pub(crate) grade_expanded: std::collections::HashSet<(crate::model::schedule::DestinationId, crate::model::ReserveFieldId)>,
    pub(crate) selection: Option<CalendarSelection>,
    pub(crate) draft: Option<CalendarCellDraft>,
    /// The Mode cell whose choice list is open.
    pub(crate) mode_menu: Option<CalendarCellAddress>,
    pub(crate) error: Option<String>,
    /// A cell to scroll into view on the next frame, once its row is laid
    /// out.
    pub(crate) reveal: Option<CalendarCellAddress>,
    /// The saved view the grid shows, or the Calendar's own (everything).
    pub(crate) view: Option<crate::model::schedule::calendar_views::CalendarViewId>,
    /// Changes made to the Calendar's own view, not yet saved as a view of
    /// their own. Saved views are edited in place.
    pub(crate) unsaved_view: Option<crate::model::schedule::calendar_views::CalendarView>,
    /// Whether the Rows panel is open rather than folded to its strip.
    pub(crate) show_rows: bool,
}

impl Default for ScheduleCalendarView {
    fn default() -> Self {
        Self {
            runtime: 0,
            visible_days: 14,
            scroll_x: 0.0,
            scroll_y: 0.0,
            collapsed: Default::default(),
            grade_expanded: Default::default(),
            selection: None,
            draft: None,
            mode_menu: None,
            error: None,
            reveal: None,
            view: None,
            unsaved_view: None,
            show_rows: true,
        }
    }
}

/// Where the Gantt is looking: the window of project time across its
/// timeline, and how far its rows are scrolled.
///
/// Time here is *elapsed project time* in seconds - zero is `Day 1, 00:00`,
/// not a calendar date and not the computer clock. Everything is kept in
/// `f64` seconds; pixels are worked out per frame from the rect the timeline
/// happens to get, so a resize or a DPI change cannot drift the two apart.
///
/// This is view state: it is not saved with the project, and it resets when
/// the active project changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GanttView {
    /// Elapsed seconds at the left edge of the timeline.
    pub(crate) start_seconds: f64,
    /// Elapsed seconds the timeline spans, left edge to right.
    pub(crate) span_seconds: f64,
    /// Downward row scroll, in points.
    pub(crate) row_scroll: f32,
    /// Whether the planner has zoomed or panned since the project opened.
    /// Until then the timeline keeps itself framed on the whole schedule.
    pub(crate) moved: bool,
}

impl Default for GanttView {
    fn default() -> Self {
        Self {
            start_seconds: 0.0,
            span_seconds: Self::DEFAULT_SPAN_SECONDS,
            row_scroll: 0.0,
            moved: false,
        }
    }
}

impl GanttView {
    pub(crate) const HOUR: f64 = 3600.0;
    pub(crate) const DAY: f64 = 24.0 * Self::HOUR;
    /// The span shown while there is no work to frame.
    pub(crate) const DEFAULT_SPAN_SECONDS: f64 = 7.0 * Self::DAY;
    /// Closest it zooms in, and furthest out. An hour is the finest window a
    /// tonnes-per-hour schedule says anything useful over; a year is past the
    /// point where a bar is a pixel.
    pub(crate) const MIN_SPAN_SECONDS: f64 = Self::HOUR;
    pub(crate) const MAX_SPAN_SECONDS: f64 = 365.0 * Self::DAY;

    /// The minor tick intervals the ruler steps through as it is zoomed,
    /// coarsest last. Hours, then days, then weeks - the scales a mine plan
    /// is actually read at.
    ///
    /// Whole weeks beyond a fortnight, counted from Day 1 like every tick, so
    /// a timeline zoomed out over a year keeps its columns rather than
    /// dropping to a single tick.
    pub(crate) const TICK_LADDER: [f64; 12] = [
        Self::HOUR,
        3.0 * Self::HOUR,
        6.0 * Self::HOUR,
        12.0 * Self::HOUR,
        Self::DAY,
        2.0 * Self::DAY,
        7.0 * Self::DAY,
        14.0 * Self::DAY,
        28.0 * Self::DAY,
        56.0 * Self::DAY,
        91.0 * Self::DAY,
        182.0 * Self::DAY,
    ];

    /// Frame the timeline on the work it holds: from the start of the project
    /// through `extent_seconds`, rounded up to a whole day so the ruler lands
    /// on one. With nothing scheduled there is nothing to frame, so it falls
    /// back to the default week.
    pub(crate) fn reset_to(&mut self, extent_seconds: Option<f64>) {
        let span = match extent_seconds.filter(|end| end.is_finite() && *end > 0.0) {
            Some(end) => (end / Self::DAY).ceil() * Self::DAY,
            None => Self::DEFAULT_SPAN_SECONDS,
        };
        *self = Self {
            start_seconds: 0.0,
            span_seconds: span,
            row_scroll: self.row_scroll,
            moved: self.moved,
        };
        self.clamp();
    }

    /// Frame the whole schedule until the planner moves the view, so it
    /// opens on everything rather than the first week, and a run that
    /// reaches further is still all in view.
    pub(crate) fn follow_extent(&mut self, extent_seconds: Option<f64>) {
        if !self.moved {
            self.reset_to(extent_seconds);
        }
    }

    /// Hold the window inside its limits: a span between an hour and a year,
    /// and a left edge no earlier than the start of the project.
    fn clamp(&mut self) {
        if !self.span_seconds.is_finite() || self.span_seconds <= 0.0 {
            self.span_seconds = Self::DEFAULT_SPAN_SECONDS;
        }
        self.span_seconds = self.span_seconds.clamp(Self::MIN_SPAN_SECONDS, Self::MAX_SPAN_SECONDS);
        if !self.start_seconds.is_finite() {
            self.start_seconds = 0.0;
        }
        self.start_seconds = self.start_seconds.max(0.0);
    }

    pub(crate) fn end_seconds(&self) -> f64 {
        self.start_seconds + self.span_seconds
    }

    /// Where `seconds` falls across a timeline `width` points wide starting at
    /// `left`. Presentation only: nothing is stored in pixels.
    pub(crate) fn x_of(&self, seconds: f64, left: f32, width: f32) -> f32 {
        left + (((seconds - self.start_seconds) / self.span_seconds) * f64::from(width)) as f32
    }

    /// What instant sits at `x`, the inverse of [`Self::x_of`]. Used where a
    /// pointer position has to become a time - dragging a bar - so the two
    /// conversions cannot drift apart.
    pub(crate) fn seconds_at(&self, x: f32, left: f32, width: f32) -> f64 {
        if width <= 0.0 {
            return self.start_seconds;
        }
        self.start_seconds + f64::from(x - left) / f64::from(width) * self.span_seconds
    }

    /// Zoom by `factor` (above one zooms in), holding the time under
    /// `anchor` - a fraction across the timeline - in place.
    ///
    /// The anchor is only held where the limits allow it: at the left end the
    /// window stops at zero rather than panning into negative time, so a zoom
    /// out near the origin widens to the right instead.
    pub(crate) fn zoom_at(&mut self, factor: f64, anchor: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let anchor = anchor.clamp(0.0, 1.0);
        let pinned = self.start_seconds + anchor * self.span_seconds;
        let span = (self.span_seconds / factor).clamp(Self::MIN_SPAN_SECONDS, Self::MAX_SPAN_SECONDS);
        self.moved = true;
        self.span_seconds = span;
        self.start_seconds = pinned - anchor * span;
        self.clamp();
    }

    /// Slide the window along time by `delta` seconds.
    pub(crate) fn pan(&mut self, delta: f64) {
        if !delta.is_finite() {
            return;
        }
        self.start_seconds += delta;
        self.moved = true;
        self.clamp();
    }

    /// The finest interval from [`Self::TICK_LADDER`] whose ticks are at least
    /// `min_spacing` points apart on a timeline `width` points wide.
    ///
    /// Choosing the interval from the spacing - rather than from the span - is
    /// what keeps labels from overlapping at any width or DPI: a narrow pane
    /// simply steps up to a coarser interval.
    pub(crate) fn minor_interval(&self, width: f32, min_spacing: f32) -> f64 {
        let points_per_second = f64::from(width.max(1.0)) / self.span_seconds;
        let needed = f64::from(min_spacing.max(1.0)) / points_per_second;
        Self::TICK_LADDER.into_iter().find(|interval| *interval >= needed).unwrap_or(Self::MAX_SPAN_SECONDS)
    }

    /// Every tick of `interval` inside the visible window, as elapsed seconds.
    ///
    /// Starts from the first tick at or after the left edge rather than from
    /// zero, so scrolling to day 300 costs the same as scrolling to day 1.
    pub(crate) fn visible_ticks(&self, interval: f64) -> impl Iterator<Item = f64> {
        let first = (self.start_seconds / interval).ceil();
        let end = self.end_seconds();
        (0..).map(move |step| (first + f64::from(step)) * interval).take_while(move |tick| *tick <= end)
    }
}

/// Identity of one product in the Drill & Blast palette.
///
/// Handed out by [`EditorState::next_delay_product_id`], so a product keeps
/// its identity as others around it are added and deleted and the palette's
/// right-click menu can name the one it acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DelayProductId(pub(crate) u64);

/// One product the Drill & Blast workspace keeps.
///
/// Interhole delays are the only kind so far: a firing time in milliseconds,
/// the name it is ordered by, and the colour a tie-in is drawn in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DelayProduct {
    pub(crate) id: DelayProductId,
    /// Milliseconds between one hole firing and the next.
    pub(crate) delay_ms: u32,
    pub(crate) name: String,
    pub(crate) color: egui::Color32,
}

impl DelayProduct {
    /// The product as the config file holds it: everything but the id, which
    /// is handed out afresh each run.
    pub(crate) fn to_stored(&self) -> crate::app::io::StoredDelayProduct {
        crate::app::io::StoredDelayProduct {
            delay_ms: self.delay_ms,
            name: self.name.clone(),
            color: self.color.to_srgba_unmultiplied(),
        }
    }
}

/// What the active dataset's tie-in adds up to, as the product sections read
/// it back.
///
/// Derived from the dataset rather than stored: it is recomputed by
/// `App::refresh_blast_round` whenever the pattern's content changes, which is
/// what keeps a delay the user typed into a connector visible as the time the
/// round takes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BlastRoundSummary {
    /// Names and delays of every collar feeding the round.
    pub(crate) initiations: Vec<(String, u32)>,
    pub(crate) connectors: usize,
    /// When the last hole to fire goes, which is how long the round runs for.
    pub(crate) duration_ms: Option<u32>,
    /// Holes no signal reaches: tied to nothing, or tied only into a run that
    /// never reaches the initiation point.
    pub(crate) unreached: usize,
}

/// One tie-in connector as selection state addresses it, with its holes in
/// canonical order so the same connector is always the same ref.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TieInRef {
    pub(crate) dataset: DrillHoleId,
    pub(crate) a: usize,
    pub(crate) b: usize,
}

impl TieInRef {
    pub(crate) fn new(dataset: DrillHoleId, from: usize, to: usize) -> Self {
        let (a, b) = if from <= to { (from, to) } else { (to, from) };
        Self { dataset, a, b }
    }
}

/// Draft held while the user edits one initiation point.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InitiationDialog {
    pub(crate) target: DrillHoleRef,
    pub(crate) hole_name: String,
    pub(crate) delay_ms: u32,
    pub(crate) existing: bool,
}

/// Screen-space red delay card projected above an initiated collar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InitiationCard {
    pub(crate) target: DrillHoleRef,
    pub(crate) delay_ms: u32,
    pub(crate) screen_px: (f32, f32),
    /// Physical window pixels one world unit spans at this collar, so the card
    /// can be drawn at a world size instead of a fixed screen size. Measured
    /// per card because under perspective the scale falls off with depth.
    pub(crate) px_per_world: f32,
}

/// Draft held while a charge product is added or edited.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChargeProductDialog {
    /// The product being edited, by its name before the edit; `None` adds one.
    pub(crate) original: Option<String>,
    pub(crate) product: crate::model::blast::ChargeProduct,
}

/// Draft held while a loading rule is added or edited.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChargeRuleDialog {
    pub(crate) original: Option<String>,
    pub(crate) rule: crate::model::blast::ChargeRule,
    /// The hole the rule is previewed on, depth and diameter in metres.
    /// Taken from the active pattern when the dialog first draws, then the
    /// user's to change.
    pub(crate) preview: Option<(f64, f64)>,
}

impl ChargeRuleDialog {
    pub(crate) fn new(original: Option<String>, rule: crate::model::blast::ChargeRule) -> Self {
        Self { original, rule, preview: None }
    }
}

/// One entry of the charge library, by name.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BlastLibraryItem {
    Product(String),
    Rule(String),
}

impl BlastLibraryItem {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Product(name) | Self::Rule(name) => name,
        }
    }
}

/// Drill & Blast's reviews of the fired pattern: the three view toggles the
/// viewport bar carries, and the timeline's transport.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlastReview {
    pub(crate) relief: bool,
    pub(crate) contours: bool,
    pub(crate) timeline: bool,
    pub(crate) limits: crate::model::blast::ReliefLimits,
    /// Where the timeline stands, in milliseconds from the shot.
    pub(crate) playhead_ms: f64,
    pub(crate) playing: bool,
    /// Firing milliseconds played per real millisecond. A round is over in
    /// a second or two, so playback starts well below real time.
    pub(crate) speed: f64,
    /// The site's maximum instantaneous charge, kilograms per 8 ms, when one
    /// is being held to: windows over it are flagged on the timeline.
    pub(crate) mic_limit_kg: Option<f64>,
}

impl Default for BlastReview {
    fn default() -> Self {
        Self {
            relief: false,
            contours: false,
            timeline: false,
            limits: Default::default(),
            playhead_ms: 0.0,
            playing: false,
            speed: 0.1,
            mic_limit_kg: None,
        }
    }
}

/// One line of equal time in window pixels; `None` marks a clipped point.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProjectedContour {
    pub(crate) time_ms: f64,
    pub(crate) major: bool,
    pub(crate) points: Vec<Option<(f32, f32)>>,
    pub(crate) closed: bool,
    /// A major line's label spots, fixed to the ground: where each stands and
    /// a point a little further along the line, in window pixels.
    pub(crate) labels: Vec<((f32, f32), (f32, f32))>,
}

/// The hole under the pointer and where its collar stands on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BlastHover {
    pub(crate) hole: DrillHoleRef,
    pub(crate) screen_px: (f32, f32),
}

/// One leg of the tie-in a click would confirm: the two holes it joins, where
/// they stand, and whether laying it would replace a connector already there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TiePreviewLeg {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) start: DVec3,
    pub(crate) end: DVec3,
    /// The pair is already tied, and confirming would overwrite it. Drawn
    /// broken rather than solid, so nothing is replaced unannounced.
    pub(crate) overwrite: bool,
}

/// Colour a product being entered starts on, until the user picks another.
const NEW_DELAY_PRODUCT_COLOR: egui::Color32 = egui::Color32::from_rgb(0x6E, 0xC1, 0xF0);

/// Stored products as the palette holds them: ids handed out in order, and
/// the whole palette sorted by delay - which is the order it is read in, and
/// the order a hand-edited config file need not have been written in.
pub(crate) fn delay_products_from_stored(stored: &[crate::app::io::StoredDelayProduct]) -> Vec<DelayProduct> {
    let mut products: Vec<_> = stored
        .iter()
        .enumerate()
        .map(|(index, product)| DelayProduct {
            id: DelayProductId(index as u64),
            delay_ms: product.delay_ms,
            name: product.name.clone(),
            color: egui::Color32::from_rgba_unmultiplied(product.color[0], product.color[1], product.color[2], product.color[3]),
        })
        .collect();
    // Stable, so two products on the same delay keep the order they were
    // added in.
    products.sort_by_key(|product| product.delay_ms);
    products
}

/// The palette a fresh installation starts with.
pub(crate) fn builtin_delay_products() -> Vec<DelayProduct> {
    delay_products_from_stored(&crate::app::io::default_delay_products())
}

/// A section of the Preferences window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PropertyTab {
    Interface,
    Camera,
    Performance,
    /// The data references every project shows (`app::data_references`).
    Data,
    /// The MCP server that lets AI tools work with Incline (`mcp`).
    Mcp,
    Developer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DataMenu {
    None,
    Omf,
    Dxf,
    Obj,
    Stl,
    Ply,
    Las,
    Xyz,
    Pcd,
    CsvBlockModel,
    CsvDrillHole,
    /// Composited quality values as design points: import only, Geology.
    QualityPoints,
    /// The corrections worksheet: export only.
    CorrectionsWorksheet,
    Geotiff,
}

/// What the build surface dialog was opened on: the selected points, the
/// open strings the surface passes through, the one closed string clipping
/// them, and the text it reports each as.
///
/// Read from the selection when the command opens and again when its Pick
/// is done: the viewport and the tree stop taking selection otherwise, so
/// what the dialog reports is what the build runs on. `None` extent means
/// the whole triangulation.
#[derive(Clone, Debug)]
pub(crate) struct ReferenceSurfaceDraft {
    /// The output name, offered from the points' seam or layer at open time.
    pub(crate) name: String,
    pub(crate) points: Vec<ObjectId>,
    pub(crate) controls: Vec<ObjectId>,
    pub(crate) extent: Option<ObjectId>,
    /// Rendered when the selection is read rather than each frame.
    pub(crate) points_label: String,
    pub(crate) controls_label: String,
    pub(crate) extent_label: String,
    /// Why this selection cannot be built from, if it cannot.
    pub(crate) problem: Option<String>,
    /// The quality the points are marked with, when they agree on one.
    pub(crate) quality: Option<crate::model::triangulation::QualityMark>,
}

/// What the thickness points dialog works on: the surface, the holes, the
/// seam, and the measured pairs file.
#[derive(Clone, Debug)]
pub(crate) struct ThicknessPointsDraft {
    /// `None` until one is chosen.
    pub(crate) surface: Option<TriangulationId>,
    /// The holes picked; none means every loaded hole holding the section.
    pub(crate) holes: Vec<DrillHoleRef>,
    pub(crate) seam: SeamChoice,
    /// The codes the holes log in a field, read again only when the field
    /// or what [`CodesRead`] keeps of their datasets changes.
    pub(crate) codes: Option<(CodesRead, Vec<String>)>,
    pub(crate) pairs: Option<PairsFile>,
    /// Make the seam's other surface as soon as the points are made.
    pub(crate) then_surface: bool,
    pub(crate) grid: GridCheck,
}

/// Whether a selected surface can be measured against: still being read,
/// one regular grid, or not, with the reason.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum GridCheck {
    Checking,
    Grid,
    Refused(String),
}

/// What the thickness surfaces dialog works on: the surface, the thickness
/// run it will grid, and the surface it makes.
#[derive(Clone, Debug)]
pub(crate) struct SeamSurfaceDraft {
    /// `None` until one is chosen.
    pub(crate) surface: Option<TriangulationId>,
    pub(crate) run_label: String,
    pub(crate) output_label: String,
    pub(crate) grid: GridCheck,
    /// Why the chosen surface cannot make one, if it cannot.
    pub(crate) problem: Option<String>,
}

/// One thickness grid as its node table shows it.
#[derive(Debug)]
pub(crate) struct SeamTable {
    pub(crate) name: String,
    pub(crate) surface: String,
    pub(crate) nodes: Vec<crate::app::commands::triangulation::reference_surface::seam::SeamNode>,
}

/// A measured pairs file: read by path on the desktop, whole in the browser.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PairsFile {
    pub(crate) name: String,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) path: std::path::PathBuf,
    #[cfg(target_arch = "wasm32")]
    pub(crate) bytes: std::sync::Arc<[u8]>,
}

/// One thickness point set as its table shows it.
#[derive(Debug)]
pub(crate) struct ThicknessTable {
    pub(crate) name: String,
    pub(crate) surface: String,
    /// The side of the seam the surface was built on, whose pick each
    /// point stands at.
    pub(crate) side: crate::model::drill_hole::ReferenceSide,
    pub(crate) points: Vec<crate::model::thickness_points::ThicknessPoint>,
}

/// What Misfit at Holes works on: the grid, the holes and quality points,
/// and the seam the user says the grid models.
#[derive(Clone, Debug)]
pub(crate) struct HoleMisfitDraft {
    /// `None` until one is chosen.
    pub(crate) grid: Option<PrismoidGridId>,
    /// None means every loaded hole.
    pub(crate) holes: Vec<DrillHoleRef>,
    pub(crate) quality_points: Vec<ObjectId>,
    pub(crate) qualities_label: String,
    /// The side is unused.
    pub(crate) seam: SeamChoice,
    /// As [`ThicknessPointsDraft::codes`].
    pub(crate) codes: Option<(CodesRead, Vec<String>)>,
}

/// One misfit run as its table shows it.
#[derive(Debug)]
pub(crate) struct HoleMisfitTable {
    pub(crate) grid: String,
    pub(crate) seam: String,
    pub(crate) rows: Vec<crate::model::thickness_points::MisfitRow>,
    pub(crate) totals: Vec<crate::model::thickness_points::MisfitTotals>,
    /// By measure slot.
    pub(crate) units: Vec<HoleMisfitUnit>,
    /// The holes and quality points asked for and gone: their counts.
    pub(crate) not_read: Option<(usize, usize)>,
    /// Moves with what the rows show, so their widths are measured again.
    pub(crate) fingerprint: u64,
}

/// The seam a misfit run names: the seam's label, or that it took the
/// quality points alone.
pub(crate) fn misfit_seam_label(target: Option<&crate::model::drill_hole::ReferenceTarget>) -> String {
    target.map_or_else(|| tr!("hole-misfit-qualities-only"), crate::model::drill_hole::ReferenceTarget::label)
}

/// How a misfit measure is named and in what unit.
#[derive(Clone, Debug)]
pub(crate) struct HoleMisfitUnit {
    /// In the Measure column: "Roof RL", or the quality's name.
    pub(crate) name: String,
    /// In the totals: the same, or the quality layer's name.
    pub(crate) total_name: String,
    pub(crate) unit: String,
    /// Said beside each compared row: a points unit that differs from the
    /// grid's.
    pub(crate) note: Option<String>,
}

/// What the rename seam dialog holds while open: the seam, where it was
/// picked, how widely it is renamed, and what has been typed. The counts are
/// taken when it opens; the rename recounts when it runs.
#[derive(Clone, Debug)]
pub(crate) struct SeamRenameDraft {
    pub(crate) dataset: DrillHoleId,
    /// The dataset's revision when the dialog opened; any edit to it since
    /// closes a rename in one horizon, as the interval it holds may have moved.
    pub(crate) revision: u64,
    pub(crate) scope: crate::model::drill_hole::RenameScope,
    pub(crate) field: String,
    pub(crate) from: String,
    /// The hole named in the dialog: the one picked, or the set's name.
    pub(crate) place: String,
    pub(crate) intervals: usize,
    pub(crate) holes: usize,
    pub(crate) to: String,
    pub(crate) reason: String,
    /// While the out of sequence warning is up, how many holes the rename
    /// puts out of the strat column's order.
    pub(crate) out_of_sequence: Option<usize>,
}

/// What the shift names dialog holds while open: the hole, the field and
/// which way, what the shift would do, and the reason typed. The counts are
/// taken when it opens; the shift recounts when it runs.
#[derive(Clone, Debug)]
pub(crate) struct NameShiftDraft {
    pub(crate) dataset: DrillHoleId,
    /// The dataset's revision when the dialog opened; any edit to it since
    /// closes the dialog, as the indices it holds may no longer fit.
    pub(crate) revision: u64,
    pub(crate) hole: usize,
    /// The hole's name, for the dialog to show.
    pub(crate) dhid: String,
    pub(crate) field: String,
    pub(crate) direction: crate::model::drill_hole::ShiftDirection,
    /// The interval clicked, when only its run and those on one side move.
    pub(crate) from: Option<usize>,
    pub(crate) moved: usize,
    /// Intervals the shift would name UNK.
    pub(crate) unknown: usize,
    pub(crate) untouched: usize,
    pub(crate) reason: String,
}

/// What the move boundary dialog holds while open: the boundary, the two
/// intervals it parts as they stood when it opened, and what has been
/// typed. The move is judged again when it runs.
#[derive(Clone, Debug)]
pub(crate) struct BoundaryMoveDraft {
    pub(crate) dataset: DrillHoleId,
    /// The dataset's revision when the dialog opened; any edit to it since
    /// closes the dialog, as the indices it holds may no longer fit.
    pub(crate) revision: u64,
    /// The move asked for; its `to` is the depth typed.
    pub(crate) edit: crate::model::drill_hole::BoundaryMove,
    /// The intervals above and below the boundary, as the dialog shows
    /// them; `None` on a side nothing touches.
    pub(crate) above: Option<String>,
    pub(crate) below: Option<String>,
    /// The hole's end, the deepest a boundary can go.
    pub(crate) end: f64,
    pub(crate) reason: String,
    /// The hole as it would read at the depth typed, while that depth is
    /// one the move takes, for the log to draw; built again only when the
    /// depth changes, the depth it was built for beside it.
    pub(crate) preview: Option<std::sync::Arc<crate::model::drill_hole::DrillHole>>,
    pub(crate) previewed: Option<f64>,
}

/// What the delete interval dialog holds while open: the interval picked in
/// the log, as the dialog shows it, and the reason typed. The deletion is
/// judged again when it runs.
#[derive(Clone, Debug)]
pub(crate) struct IntervalDeleteDraft {
    pub(crate) dataset: DrillHoleId,
    /// The dataset's revision when the dialog opened; any edit to it since
    /// closes the dialog, as the index it holds may no longer fit.
    pub(crate) revision: u64,
    pub(crate) hole: usize,
    pub(crate) dhid: String,
    pub(crate) interval: usize,
    /// The field the interval was picked in, which its record names.
    pub(crate) field: String,
    /// The interval as the dialog lists it.
    pub(crate) description: String,
    /// The row as it was picked: a delete goes ahead only while the row at
    /// `interval` is still this one.
    pub(crate) row: crate::model::drill_hole::DrillInterval,
    pub(crate) reason: String,
}

/// What the insert interval dialog holds while open: the hole, the depths,
/// the field picked and the other code fields of its table, and what has
/// been typed. The insertion is judged again when it runs.
#[derive(Clone, Debug)]
pub(crate) struct IntervalInsertDraft {
    pub(crate) dataset: DrillHoleId,
    /// The dataset's revision when the dialog opened; any edit to it since
    /// closes the dialog, as the indices it holds may no longer fit.
    pub(crate) revision: u64,
    pub(crate) hole: usize,
    pub(crate) dhid: String,
    /// The depths: empty from a seam, the stretch's own from a gap.
    pub(crate) from: DepthField,
    pub(crate) to: DepthField,
    /// The field picked, whose code is required.
    pub(crate) picked: InsertCodeField,
    /// The table's other code fields, each blank or filled from the interval
    /// the insertion splits until typed in.
    pub(crate) siblings: Vec<InsertSiblingField>,
    pub(crate) reason: String,
    /// While the out of sequence warning is up, the codes it names.
    pub(crate) out_of_sequence: Option<String>,
}

impl IntervalInsertDraft {
    /// Both depths, once each holds a depth, in a hole ending at `end`;
    /// `None` while either is empty or not a depth, when the dialog judges
    /// nothing about depths yet.
    pub(crate) fn depths(&self, end: f64) -> Option<(f64, f64)> {
        match (self.from.depth(None), self.to.depth(Some(end))) {
            (TypedDepth::Depth(from), TypedDepth::Depth(to)) => Some((from, to)),
            _ => None,
        }
    }

    /// The insertion as typed in a hole ending at `end`, codes trimmed;
    /// depths not yet given read as NaN, which the judgement refuses.
    pub(crate) fn edit(&self, end: f64) -> crate::model::drill_hole::IntervalInsert {
        let depths = self.depths(end);
        crate::model::drill_hole::IntervalInsert {
            hole: self.hole,
            dhid: self.dhid.clone(),
            field: self.picked.key.clone(),
            from: depths.map_or(f64::NAN, |(from, _)| from),
            to: depths.map_or(f64::NAN, |(_, to)| to),
            code: self.picked.value.trim().to_owned(),
            siblings: self
                .siblings
                .iter()
                .map(|sibling| (sibling.field.key.clone(), sibling.field.value.trim().to_owned()))
                .collect(),
        }
    }
}

/// One depth field of the insert dialog: the text in it, and the exact depth
/// it was filled in with, beside the text it was shown as. A shown depth is
/// rounded; while its text is unchanged it stands for the exact depth, so a
/// prefill taken as it is leaves no sliver.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DepthField {
    pub(crate) text: String,
    pub(crate) prefilled: Option<(f64, String)>,
}

impl DepthField {
    /// A field filled in with `depth`, shown at most to the millimetre.
    pub(crate) fn prefilled(depth: f64) -> Self {
        let shown = crate::model::drill_hole::shown_depth(depth);
        Self {
            text: shown.clone(),
            prefilled: Some((depth, shown)),
        }
    }

    /// The depth the field holds: the exact prefill while what is typed is
    /// the same number as it was shown as; for the To field, given the hole's
    /// `end`, the end exactly while what is typed is the same number as the
    /// hint shows; else the depth typed.
    pub(crate) fn depth(&self, end: Option<f64>) -> TypedDepth {
        let typed = typed_depth(&self.text);
        let TypedDepth::Depth(number) = typed else {
            return typed;
        };
        let same = |shown: &str| typed_depth(shown) == TypedDepth::Depth(number);
        match (&self.prefilled, end) {
            (Some((exact, shown)), _) if same(shown) => TypedDepth::Depth(*exact),
            (_, Some(end)) if end.is_finite() && same(&crate::model::drill_hole::shown_depth(end)) => TypedDepth::Depth(end),
            _ => typed,
        }
    }
}

/// A depth as typed in the insert dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TypedDepth {
    Empty,
    Depth(f64),
    /// Something typed that is not a depth, a comma decimal included, which
    /// could as well be a thousands mark.
    NotADepth,
}

/// What `text` says as a depth in metres: a number, a point its decimal mark,
/// with or without a trailing "m".
pub(crate) fn typed_depth(text: &str) -> TypedDepth {
    let text = text.trim();
    if text.is_empty() {
        return TypedDepth::Empty;
    }
    let number = text.strip_suffix('m').map_or(text, str::trim_end);
    match number.parse::<f64>() {
        // Adding zero turns "-0" into a plain zero.
        Ok(depth) if depth.is_finite() => TypedDepth::Depth(depth + 0.0),
        _ => TypedDepth::NotADepth,
    }
}

/// One code field of the insert interval dialog: the field, its label, the
/// codes it offers ([`crate::model::drill_hole::offered_codes`]) when the
/// dialog opened, and the code typed.
#[derive(Clone, Debug)]
pub(crate) struct InsertCodeField {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) codes: Vec<String>,
    pub(crate) value: String,
}

/// A code field other than the one picked, and whether it still takes the
/// value of the interval the insertion splits, which it does until typed in.
#[derive(Clone, Debug)]
pub(crate) struct InsertSiblingField {
    pub(crate) field: InsertCodeField,
    pub(crate) follows_split: bool,
}

/// One strat column check: the order most holes agree on, the column as it
/// stood, and the holes that disagree with each. `checked` is the dataset the
/// check read, so a result for holes since edited shows as stale.
#[derive(Clone, Debug)]
pub(crate) struct StratCheckReport {
    pub(crate) dataset: DrillHoleId,
    pub(crate) field: String,
    pub(crate) checked: std::sync::Weak<crate::model::drill_hole::DrillHoleDataset>,
    /// `None` when the field holds too many codes to order.
    pub(crate) order: Option<Vec<String>>,
    pub(crate) order_flags: Vec<crate::model::strat_order::HoleFlag>,
    pub(crate) column: Vec<String>,
    pub(crate) column_flags: Vec<crate::model::strat_order::HoleFlag>,
    pub(crate) overruled: usize,
    pub(crate) holes: usize,
    /// The differences are on show, waiting on yes or no.
    pub(crate) comparing: bool,
}

impl StratCheckReport {
    /// The holes that disagree with `column`, when this check read them;
    /// `None` when the column has changed since or the check was refused.
    pub(crate) fn flags_for(&self, column: &[String]) -> Option<&[crate::model::strat_order::HoleFlag]> {
        if self.order.as_deref() == Some(column) {
            Some(&self.order_flags)
        } else if self.order.is_some() && self.column == column {
            Some(&self.column_flags)
        } else {
            None
        }
    }
}

impl EditorState {
    /// The last check of `field` in set `id`.
    pub(crate) fn strat_check(&self, id: DrillHoleId, field: &str) -> Option<&StratCheckReport> {
        self.strat_checks.iter().find(|report| report.dataset == id && report.field == field)
    }

    /// Keep `report`, in place of any earlier check of its set and field.
    pub(crate) fn keep_strat_check(&mut self, report: StratCheckReport) {
        self.strat_checks.retain(|held| !(held.dataset == report.dataset && held.field == report.field));
        self.strat_checks.push(report);
    }
}

/// What the reference points dialog holds while open: the holes it was
/// opened on, the categorical field standing in for the working section, its
/// value, and the side. Transient, like every dialog draft.
///
/// The holes are read from the selection when the command opens and again
/// when its Pick is done: the viewport and the tree stop taking selection
/// otherwise, so what the dialog reports is what the build runs on.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReferencePointsDraft {
    pub(crate) holes: Vec<DrillHoleRef>,
    pub(crate) seam: SeamChoice,
    /// The codes the holes log in a field, read again only when the field
    /// or what [`CodesRead`] keeps of their datasets changes.
    pub(crate) codes: Option<(CodesRead, Vec<String>)>,
    /// Points at the holes' collars instead of at a logged pick.
    pub(crate) collars: bool,
}

/// What a dialog's codes were read from: the field, and each dataset read by
/// its id and revision, so a correction, its undo, or a set unloaded or
/// loaded reads them again.
pub(crate) type CodesRead = (String, Vec<(crate::model::drill_hole::DrillHoleId, u64)>);

/// The seam a tool works on, as its dialog chooses it: the categorical
/// field carrying the working section, the section or code, and the side.
#[derive(Clone, Debug, Default)]
pub(crate) struct SeamChoice {
    pub(crate) field: Option<String>,
    pub(crate) value: Option<crate::model::drill_hole::ReferenceTarget>,
    pub(crate) side: crate::model::drill_hole::ReferenceSide,
}

impl EditorState {
    /// Whether the view draws `entity` as selected: a selected item, except
    /// the grid whose prismoids are picked, which the rim round them marks.
    pub(crate) fn drawn_selected(&self, entity: &SceneEntityId) -> bool {
        self.selected_handles.contains(entity) && self.cell_selection.as_ref().is_none_or(|cells| cells.entity != *entity)
    }
}
