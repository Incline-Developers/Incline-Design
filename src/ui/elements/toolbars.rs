//! The toolbar panels: left (drawing tools), bottom (cursor mode,
//! measuring, task progress), and Geology's row of polyline tools under
//! the viewport bar.
//!
//! The bottom strip is three clusters like the viewport bar above it: the
//! measuring run at the left, task progress at the right, and the cursor modes
//! centred on the window between them.
//!
//! The project actions, the layer/Z/line/fill settings and the view controls
//! that used to be a strip over the explorer, a strip over the scene and a
//! floating tile at the scene's right edge are one row now - see
//! [`crate::ui::elements::viewport_bar`].

use crate::{
    i18n::tr,
    model::Axis,
    ui::{
        EditorState, UiProjectView,
        elements::main_menu::MenuRow,
        state::{ActiveTool, CursorMode, UiCommand, Workspace},
        themed_icon, unthemed_icon,
        widgets::{
            hint::Hint,
            toolbar::{TOOL_CELL_SIZE, ToolbarButton, ToolbarButtonPaint},
        },
    },
};

/// Height claimed by the bottom toolbar, including its chrome margins.
pub(crate) fn bottom_toolbar_height() -> f32 {
    TOOL_CELL_SIZE + 2.0 * crate::ui::chrome::margin()
}

/// Id of the drawing toolbar's column panel.
pub(crate) const LEFT_TOOLBAR_PANEL_ID: &str = "left_toolbar_panel";

/// Clear space the centred cursor run keeps from the clusters either side of it.
const CENTRE_CLEARANCE: f32 = 16.0;

/// Id of the polyline row's panel.
const POLYLINE_ROW_PANEL_ID: &str = "polyline_row";
/// Side of the polyline row's cells and icons, and the row's height: the
/// height of Planning's tab row, which takes the same place.
const POLYLINE_CELL_SIZE: f32 = 22.0;

/// What one of the drawing toolbar's buttons does when clicked.
enum LeftToolAction {
    /// Open or close the new layer dialog.
    NewLayer,
    /// Make this the active tool.
    Tool(ActiveTool),
    /// Open or close the Drill & Blast pattern builder.
    DrillPattern,
    /// Start a haul road, or finish the one being drawn.
    HaulDraw,
    /// Send this command; the button holds no state of its own.
    Command(Box<UiCommand>),
    /// Open or close Animate's Record Video dialog.
    RecordVideo,
}

/// One button in the drawing toolbar's run.
struct LeftTool {
    icon: egui::Image<'static>,
    tooltip: String,
    action: LeftToolAction,
    /// Whether the tool can be used at all this frame.
    enabled: bool,
    /// Said on hover in place of `tooltip` while the view, not the project, greys the cell.
    hint: Option<String>,
}

/// The drawing tools in the order they are drawn: the project action, the
/// creation tools, the transform tools, the polyline edits, and the
/// destructive one.
///
/// One flat list rather than clusters: the column is a single run of cells, so
/// what a tool belongs to is its neighbours' business, not a tile's.
fn left_tools(ui: &egui::Ui, editor: &EditorState, editing_enabled: bool, project_active: bool) -> Vec<LeftTool> {
    let tool = |icon: egui::ImageSource<'static>, tooltip: String, tool: ActiveTool| {
        // Pit Design opens what is selected as well as drawing anew.
        let opens_selection = tool == ActiveTool::PitDesign && editor.selection_counts.pit_designable > 0;
        let layer_ok = !tool.requires_active_layer() || editor.active_layer.is_some() || opens_selection;
        let blocked_by_section = editor.slice_mode_enabled && tool.section_refuses(editor.active_workspace);
        LeftTool {
            icon: egui::Image::new(icon),
            hint: if !editing_enabled {
                None
            } else if !layer_ok && tool == ActiveTool::PitDesign {
                Some(tr!("pit-design-tool-needs", tool = tooltip.as_str().to_string()))
            } else if !layer_ok {
                Some(tr!("toolbars-tool-needs-layer", tool = tooltip.as_str().to_string()))
            } else {
                blocked_by_section.then(|| tr!("toolbars-tool-not-available-section-view", tool = tooltip.as_str().to_string()))
            },
            tooltip,
            action: LeftToolAction::Tool(tool),
            enabled: editing_enabled && layer_ok && !blocked_by_section,
        }
    };
    vec![
        LeftTool {
            icon: egui::Image::new(unthemed_icon!("layer_tool.svg")),
            tooltip: tr!("toolbars-new-layer"),
            action: LeftToolAction::NewLayer,
            enabled: project_active,
            hint: None,
        },
        tool(themed_icon!(ui, "create_point.svg"), tr!("common-create-point"), ActiveTool::MakePoint),
        tool(themed_icon!(ui, "create_line.svg"), tr!("common-create-line"), ActiveTool::MakeLine),
        tool(themed_icon!(ui, "create_polyline.svg"), tr!("common-create-polyline"), ActiveTool::MakePoly),
        tool(themed_icon!(ui, "create_circle.svg"), tr!("common-create-circle"), ActiveTool::MakeCircle),
        tool(themed_icon!(ui, "pit_design.svg"), tr!("pit-design-title"), ActiveTool::PitDesign),
        tool(unthemed_icon!("create_text.svg"), tr!("toolbars-create-text"), ActiveTool::MakeText),
        tool(themed_icon!(ui, "move_element.svg"), tr!("common-move-design"), ActiveTool::Move),
        tool(themed_icon!(ui, "offset_element.svg"), tr!("common-offset"), ActiveTool::OffsetElement),
        tool(themed_icon!(ui, "drape_element.svg"), tr!("common-drape-topology"), ActiveTool::DrapeToTopology),
        tool(themed_icon!(ui, "relimit_line.svg"), tr!("common-relimit-line"), ActiveTool::RelimitLine),
        tool(themed_icon!(ui, "create_bezier.svg"), tr!("toolbars-bezier-polyline"), ActiveTool::Bezier),
        tool(themed_icon!(ui, "chamfer_corners.svg"), tr!("toolbars-chamfer-polyline-corners"), ActiveTool::Chamfer),
        tool(themed_icon!(ui, "fuse_lines.svg"), tr!("toolbars-fuse-polylines"), ActiveTool::FuseIntoPolyline),
        tool(themed_icon!(ui, "split_at_points.svg"), tr!("toolbars-split-polyline-points"), ActiveTool::SplitAtPoints),
        tool(unthemed_icon!("explode_polyline.svg"), tr!("toolbars-explode-polyline-lines"), ActiveTool::ExplodePolyline),
        tool(unthemed_icon!("delete_element.svg"), tr!("toolbars-delete-points"), ActiveTool::DeletePoints),
    ]
}

/// Production's drawing run less the tools that design a pit: Geology's
/// column, with its polyline tools in the row under the viewport bar.
fn drawing_tools(ui: &egui::Ui, editor: &EditorState, editing_enabled: bool, project_active: bool) -> Vec<LeftTool> {
    let mut tools = left_tools(ui, editor, editing_enabled, project_active);
    tools.retain(|tool| !matches!(tool.action, LeftToolAction::Tool(active) if active.designs_pit()));
    tools
}

/// The polyline tools a geologist reaches for on a section, left to right.
fn polyline_tools(ui: &egui::Ui, editing_enabled: bool) -> Vec<LeftTool> {
    let cell = |icon: egui::ImageSource<'static>, tooltip: String, action: LeftToolAction| LeftTool {
        icon: egui::Image::new(icon),
        tooltip,
        action,
        enabled: editing_enabled,
        hint: None,
    };
    vec![
        cell(
            themed_icon!(ui, "edit_vertex.svg"),
            tr!("toolbars-edit-vertex"),
            LeftToolAction::Tool(ActiveTool::EditVertex),
        ),
        cell(
            themed_icon!(ui, "set_z.svg"),
            tr!("common-set") + " Z...",
            LeftToolAction::Command(Box::new(UiCommand::OpenMoveToAxisDialog(Axis::Z))),
        ),
        // Opens straight into the pick when the selection has nothing to cross.
        cell(
            themed_icon!(ui, "insert_crossings.svg"),
            tr!("toolbars-insert-points-crossings"),
            LeftToolAction::Command(Box::new(UiCommand::InsertPointsAtIntersections)),
        ),
        // Opens straight into the pick when no polyline is selected.
        cell(
            themed_icon!(ui, "reverse_polyline.svg"),
            tr!("toolbars-reverse-strings"),
            LeftToolAction::Command(Box::new(UiCommand::ReverseSelectedStrings)),
        ),
        cell(
            themed_icon!(ui, "thin_polyline.svg"),
            tr!("toolbars-thin-strings"),
            LeftToolAction::Command(Box::new(UiCommand::OpenThinStringsDialog)),
        ),
    ]
}

/// Whether the left column holds Geology's drawing run, which the polyline
/// row under the viewport bar goes with.
pub(crate) fn polyline_row_shown(editor: &EditorState) -> bool {
    !editor.is_water_run()
        && !editor.is_planning_cut_step()
        && !editor.is_haulage_page()
        && !editor.is_schedule_animation()
        && !editor.active_workspace.has_production_tools()
        && editor.active_workspace.has_drawing_tools()
}

/// The polyline row as drawn this frame: the rect it claimed, and its cells'
/// painting, kept for once the regions around it have been rounded off.
pub(crate) struct PolylineRow {
    pub(crate) rect: egui::Rect,
    cells: Vec<ToolbarButtonPaint>,
}

impl PolylineRow {
    /// Paint the cells. Call after `chrome::paint_regions`.
    pub(crate) fn paint(&self) {
        self.cells.iter().for_each(ToolbarButtonPaint::paint);
    }
}

/// Draw the polyline tools in a row of small cells across the window under
/// the viewport bar. Not a region: the row is the window behind the regions,
/// as Planning's tab row is, so each cell rounds its own fill, and paints it
/// over the seam bands either side of the row (see [`PolylineRow::paint`]).
pub(crate) fn draw_polyline_row(ui: &mut egui::Ui, editor: &mut EditorState, editing_enabled: bool, commands: &mut Vec<UiCommand>) -> PolylineRow {
    let tools = polyline_tools(ui, editing_enabled);
    let response = egui::Panel::top(POLYLINE_ROW_PANEL_ID)
        .resizable(false)
        .show_separator_line(false)
        .exact_size(POLYLINE_CELL_SIZE)
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            // From the regions' own left edge, inset from the panel by the gap.
            let row = egui::Rect::from_min_max(
                egui::pos2(rect.left() + crate::ui::chrome::margin(), rect.top()),
                egui::pos2(rect.right() - crate::ui::chrome::margin(), rect.bottom()),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                tools
                    .iter()
                    .filter_map(|tool| draw_left_tool(ui, tool, editor, commands, Some(POLYLINE_CELL_SIZE)))
                    .collect()
            })
            .inner
        });
    PolylineRow {
        rect: response.response.rect,
        cells: response.inner,
    }
}

/// The Blasting step's tools, in the order they are drawn: the two that draw
/// a cut, then the ones that adjust one already drawn.
///
/// A subset of production's run rather than a run of its own - these are the
/// same tools drawing the same polylines, and what makes one of them a cut is
/// only the layer it lands on. What is left out is left out because it has no
/// meaning against a bench outline: points, text, circles, draping, and the
/// bench generators the Benching step already ran.
///
/// They need a bench to draw on. Selecting a whole solid, or several benches,
/// is a way of looking at the outlines rather than editing them - see
/// [`EditorState::planning_cut_target`] - so it leaves the run standing but greyed.
fn blasting_tools(ui: &egui::Ui, editor: &EditorState, editing_enabled: bool) -> Vec<LeftTool> {
    let enabled = editing_enabled && editor.planning_cut_target().is_some();
    let tool = |icon: egui::ImageSource<'static>, tooltip: String, tool: ActiveTool| LeftTool {
        icon: egui::Image::new(icon),
        tooltip,
        action: LeftToolAction::Tool(tool),
        enabled,
        hint: None,
    };
    vec![
        tool(themed_icon!(ui, "create_line.svg"), tr!("common-create-line"), ActiveTool::MakeLine),
        tool(themed_icon!(ui, "create_polyline.svg"), tr!("common-create-polyline"), ActiveTool::MakePoly),
        tool(themed_icon!(ui, "move_element.svg"), tr!("common-move-design"), ActiveTool::Move),
        tool(themed_icon!(ui, "offset_element.svg"), tr!("common-offset"), ActiveTool::OffsetElement),
        tool(themed_icon!(ui, "relimit_line.svg"), tr!("common-relimit-line"), ActiveTool::RelimitLine),
        tool(themed_icon!(ui, "split_at_points.svg"), tr!("toolbars-split-polyline-points"), ActiveTool::SplitAtPoints),
        tool(unthemed_icon!("explode_polyline.svg"), tr!("toolbars-explode-polyline-lines"), ActiveTool::ExplodePolyline),
        tool(unthemed_icon!("delete_element.svg"), tr!("toolbars-delete-points"), ActiveTool::DeletePoints),
    ]
}

/// The Road Network tools: draw a road, turn design strings into roads,
/// and bring roads in from or out to DXF.
fn haulage_tools(ui: &egui::Ui, project: &UiProjectView, editor: &EditorState, project_active: bool) -> Vec<LeftTool> {
    let objects = editor.selected_handles.iter().any(|h| matches!(h, crate::model::SceneEntityId::Object(_)));
    let tool = |icon: egui::ImageSource<'static>, tooltip: String, action: LeftToolAction, enabled: bool| LeftTool {
        icon: egui::Image::new(icon),
        tooltip,
        action,
        enabled: project_active && enabled,
        hint: None,
    };
    let draw = if editor.haul_draw { tr!("haul-finish") } else { tr!("haul-draw") };
    vec![
        tool(themed_icon!(ui, "draw_haul_road.svg"), draw, LeftToolAction::HaulDraw, true),
        LeftTool {
            hint: (project_active && !objects).then(|| tr!("haul-convert-help")),
            ..tool(
                themed_icon!(ui, "convert_to_road.svg"),
                tr!("haul-convert"),
                LeftToolAction::Command(Box::new(UiCommand::ConvertHaulSelection)),
                objects,
            )
        },
        tool(
            themed_icon!(ui, "import_data.svg"),
            tr!("haul-import"),
            LeftToolAction::Command(Box::new(UiCommand::OpenHaulImport)),
            true,
        ),
        tool(
            themed_icon!(ui, "export_data.svg"),
            tr!("haul-export"),
            LeftToolAction::Command(Box::new(UiCommand::ExportHaulRoads)),
            !project.haulage.roads.is_empty(),
        ),
    ]
}

/// The Drill & Blast tools, in the order they are drawn: lay a pattern out,
/// nudge its holes, re-aim them, tie them together, say where it starts,
/// then load it.
fn blast_tools(ui: &egui::Ui, project: &UiProjectView, editor: &EditorState, editing_enabled: bool, project_active: bool) -> Vec<LeftTool> {
    // Setting the initiation point acts on the pattern the viewport bar's
    // centre run names, and reads it the same way that run does: a dataset
    // that is no longer loaded shows as "None" there and is nothing to act on
    // here. Laying a new pattern out is what fills that combo, so it asks only
    // for somewhere to put one.
    let has_active_dataset = editor
        .active_drill_hole
        .is_some_and(|id| project.drill_holes.iter().any(|dataset| dataset.id == id && dataset.is_loaded));
    let editing_enabled = editing_enabled && !editor.slice_mode_enabled;
    vec![
        LeftTool {
            icon: egui::Image::new(themed_icon!(ui, "create_drill_pattern.svg")),
            tooltip: tr!("common-create-drill-pattern"),
            action: LeftToolAction::DrillPattern,
            enabled: project_active,
            hint: None,
        },
        LeftTool {
            // The same mark production's Move Design carries: one translate
            // gesture, drawn the same way whichever discipline is running it.
            icon: egui::Image::new(themed_icon!(ui, "move_element.svg")),
            tooltip: tr!("common-move-collar"),
            action: LeftToolAction::Tool(ActiveTool::MoveCollar),
            enabled: editing_enabled,
            hint: None,
        },
        LeftTool {
            // Move Collar's counterpart: the same holes, turned instead of
            // shifted, so it sits directly beside it in the run.
            icon: egui::Image::new(themed_icon!(ui, "rotate_element.svg")),
            tooltip: tr!("common-rotate-collar"),
            action: LeftToolAction::Tool(ActiveTool::RotateCollar),
            enabled: editing_enabled,
            hint: None,
        },
        LeftTool {
            icon: egui::Image::new(unthemed_icon!("tie_holes_tool.svg")),
            tooltip: tr!("common-tie-holes"),
            action: LeftToolAction::Tool(ActiveTool::TieHoles),
            enabled: editing_enabled && has_active_dataset,
            hint: None,
        },
        LeftTool {
            icon: egui::Image::new(unthemed_icon!("initiation_point.svg")),
            tooltip: tr!("common-set-initiation-point"),
            action: LeftToolAction::Tool(ActiveTool::SetInitiationPoint),
            enabled: editing_enabled && has_active_dataset,
            hint: None,
        },
        LeftTool {
            // Loading follows tying: the round is laid out, timed, then filled.
            icon: egui::Image::new(unthemed_icon!("charge_holes_tool.svg")),
            tooltip: tr!("common-charge-holes"),
            action: LeftToolAction::Tool(ActiveTool::ChargeHoles),
            enabled: editing_enabled && has_active_dataset,
            hint: None,
        },
    ]
}

/// Animate's run: recording the schedule as a video.
fn animate_tools(ui: &egui::Ui, editor: &EditorState) -> Vec<LeftTool> {
    let recording = editor.video_export_progress.is_some();
    vec![LeftTool {
        icon: egui::Image::new(themed_icon!(ui, "record_video.svg")),
        tooltip: tr!("video-export-tool"),
        action: LeftToolAction::RecordVideo,
        enabled: editor.schedule_animation_enabled && !recording,
        hint: Some(if recording {
            tr!("video-export-tool-recording")
        } else {
            tr!("video-export-tool-needs-schedule")
        }),
    }]
}

/// Draw one cell of the drawing toolbar's run.
///
/// A tool greys out on its own rather than the run being wrapped in a single
/// `add_enabled_ui`: the run is one block now, and whether a cell is usable is
/// a question about that tool rather than about the toolbar.
///
/// `small` is the side of a cell drawn smaller than the column's, in the gap
/// between regions: its icon scaled to it, its fill rounded on its own, and
/// its painting handed back for after the regions' chrome, whose seam bands
/// would cover it.
fn draw_left_tool(ui: &mut egui::Ui, tool: &LeftTool, editor: &mut EditorState, commands: &mut Vec<UiCommand>, small: Option<f32>) -> Option<ToolbarButtonPaint> {
    let selected = match tool.action {
        LeftToolAction::NewLayer => editor.new_layer_dialog_open,
        LeftToolAction::Tool(active) => editor.active_tool == active,
        LeftToolAction::DrillPattern => editor.drill_pattern_open,
        LeftToolAction::HaulDraw => editor.haul_draw,
        LeftToolAction::Command(_) => false,
        LeftToolAction::RecordVideo => editor.video_export_dialog.is_some(),
    };
    let button = ToolbarButton::new(tool.icon.clone(), tool.tooltip.as_str())
        .id_salt(("left_tool", tool.tooltip.as_str()))
        .selected(selected);
    let (mut response, paint) = match small {
        None => (ui.add_enabled_ui(tool.enabled, |ui| ui.add(button)).inner, None),
        Some(side) => {
            let (response, paint) = ui
                .add_enabled_ui(tool.enabled, |ui| button.button_side(side).icon_side(side).rounded().show_deferred(ui))
                .inner;
            (response, Some(paint))
        }
    };
    if let Some(hint) = tool.hint.as_deref() {
        response = response.disabled_hint(hint);
    }
    if response.clicked() {
        run_left_tool(tool, editor, commands);
    }
    paint
}

/// Do what a clicked cell of the drawing toolbar's run does.
fn run_left_tool(tool: &LeftTool, editor: &mut EditorState, commands: &mut Vec<UiCommand>) {
    match &tool.action {
        LeftToolAction::NewLayer => {
            editor.new_layer_dialog_open = !editor.new_layer_dialog_open;
            if editor.new_layer_dialog_open {
                editor.new_layer_name = tr!("ws-menubar-design");
                commands.push(UiCommand::SetActiveTool(ActiveTool::None));
            }
        }
        LeftToolAction::Tool(active) => commands.push(UiCommand::SetActiveTool(*active)),
        LeftToolAction::DrillPattern => commands.push(UiCommand::ToggleCreateDrillPattern),
        LeftToolAction::HaulDraw => commands.push(if editor.haul_draw { UiCommand::FinishHaulRoad } else { UiCommand::StartHaulRoad }),
        LeftToolAction::Command(command) => commands.push(command.as_ref().clone()),
        LeftToolAction::RecordVideo => {
            editor.video_export_dialog = match editor.video_export_dialog {
                Some(_) => None,
                None => Some(crate::ui::dialogs::video_export::VideoExportDialog::new(editor)),
            };
        }
    }
    if let LeftToolAction::Tool(_) | LeftToolAction::Command(_) = tool.action {
        note_row_use(editor.active_workspace, commands);
    }
}

/// A cell running a Design row's function, the last command pushed, is a use
/// of that row.
fn note_row_use(workspace: Workspace, commands: &mut Vec<UiCommand>) {
    if let Some(row) = commands.last().and_then(|command| MenuRow::running(workspace, command)) {
        commands.push(UiCommand::NoteRecentFunction(row));
    }
}

/// Draw the drawing tools down a docked column between the explorer and the
/// scene, and return what it claimed.
///
/// A panel rather than tiles floating over the viewport, so the tools sit
/// flush against the scene's edge and carry the same chrome as every other
/// panel: the column is one region, running the full height the panels around
/// it leave, with its run of cells at the top.
///
/// Each workspace fills the column with its own run - production's drawing
/// tools, Drill & Blast's pattern tools - and a workspace with none leaves it
/// standing and empty, one cell wide, rather than taking it off the window:
/// it is where that discipline's own tools will go, and the workspace tabs are
/// not a reason for the window to change shape under the pointer.
pub(crate) fn draw_left_toolbar(
    ui: &mut egui::Ui,
    editor: &mut EditorState,
    project: &UiProjectView,
    editing_enabled: bool,
    project_active: bool,
    commands: &mut Vec<UiCommand>,
) -> egui::Rect {
    let tools = match editor.active_workspace {
        // Planning's Blasting step draws design geometry and its Haulage
        // Layout draws roads, so their runs are asked for before the
        // workspace is: everywhere else in Planning the column stands empty.
        _ if editor.is_planning_cut_step() => blasting_tools(ui, editor, editing_enabled),
        _ if editor.is_haulage_page() => haulage_tools(ui, project, editor, project_active),
        _ if editor.is_schedule_animation() => animate_tools(ui, editor),
        workspace if workspace.has_production_tools() => left_tools(ui, editor, editing_enabled, project_active),
        workspace if workspace.has_drawing_tools() => drawing_tools(ui, editor, editing_enabled, project_active),
        Workspace::DrillAndBlast => blast_tools(ui, project, editor, editing_enabled, project_active),
        _ => Vec::new(),
    };
    // The run wraps into further columns rather than off the bottom of a short
    // window, and a panel claims its width before anything is drawn in it - so
    // the packing is arithmetic, every cell being one square.
    let margins = 2.0 * crate::ui::chrome::margin();
    // A column is filled before the next is started - ten tools in room for
    // six wrap 6-4, not 5-5 - so the toolbar only reaches as far across the
    // window as it has to. An empty run still claims the one column it would
    // have started, so the column has a width to be a column at.
    let cells = tools.len().max(1);
    let rows = (((ui.available_height() - margins) / TOOL_CELL_SIZE) as usize).clamp(1, cells);
    let columns = cells.div_ceil(rows);
    let width = columns as f32 * TOOL_CELL_SIZE + margins;

    egui::Panel::left(LEFT_TOOLBAR_PANEL_ID)
        .resizable(false)
        .show_separator_line(false)
        .exact_size(width)
        // No padding on the region: the square cell fills run edge to edge,
        // and the region chrome masks whichever ones reach its corners.
        .frame(crate::ui::chrome::region_frame(ui).inner_margin(egui::Margin::ZERO))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                // Nothing between the columns: a wrap carries on down the next
                // one rather than starting a block of its own.
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                for column in tools.chunks(rows) {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for tool in column {
                            draw_left_tool(ui, tool, editor, commands, None);
                        }
                    });
                }
            });
        })
        .response
        .rect
}

/// Draw the bottom toolbar (cursor mode, measuring).
///
/// Visibility and locking are per-item concerns now, so they live on the
/// explorer's rows rather than as whole-scene toolbar actions: see
/// `ExplorerEntry::toggles`.
///
/// Every workspace shows and edits the same shared cursor mode, and carries
/// the measuring and hiding run.
///
/// Returns the toolbar's rect and the screen x of the cursor-mode run's
/// middle, which the console's grip lines up with.
pub(crate) fn draw_bottom_toolbar(ui: &mut egui::Ui, editor: &mut EditorState, commands: &mut Vec<UiCommand>) -> (egui::Rect, f32) {
    let claimed = bottom_toolbar_height();
    let mut cursor_modes_centre = ui.ctx().content_rect().center().x;
    let rect = egui::Panel::bottom("bottom_tools_strip")
        .resizable(false)
        .show_separator_line(false)
        .exact_size(claimed)
        // The cells meet the region on every side; the chrome painted after
        // them is what rounds whichever fill reaches an outer corner.
        .frame(crate::ui::chrome::region_frame(ui).inner_margin(egui::Margin::ZERO))
        .show(ui, |ui| {
            // Where the middle of the *window* falls on this bar. The panel
            // starts where the explorer leaves off, so its own middle is not
            // the window's, and the cursor run is meant to sit under the middle
            // of the screen. Taken as an offset rather than an absolute, so the
            // run travels with the strip when the strip is scrolled.
            let centre_offset = ui.ctx().content_rect().center().x - ui.max_rect().left();
            // Stop narrowing and scroll under the wheel once the window is too
            // narrow for what is on the bar, rather than letting the clusters
            // run into each other - the same strip the two bars across the top
            // of the window use. See `elements::bar_strip`.
            crate::ui::elements::bar_strip(ui, "bottom_toolbar_strip", ui.available_height(), |ui, strip| {
                let side = strip.height();
                let contents_id = ui.make_persistent_id("bottom_toolbar_buttons");
                ui.scope_builder(egui::UiBuilder::new().scope_id(contents_id).max_rect(strip), |ui| {
                    // Three clusters placed against the same strip, the way the
                    // viewport bar lays its own out - see [`super::cluster`] - so the
                    // centred run is not pushed along by what is beside it.
                    let left = super::cluster(ui, strip, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        draw_measure_tools(ui, editor, commands, side);
                    });
                    // Held clear of the left cluster first and slid back from
                    // the right only where there is room, so the window centre
                    // landing behind a cluster crowds the run rather than
                    // hiding it - these are how the canvas is clicked at all.
                    // Opened to the right of where the run starts rather than
                    // sized to it, so that crowding never clips a button.
                    let width = cursor_modes_width(side);
                    let band_left = left.right() + CENTRE_CLEARANCE;
                    let band_right = strip.right() - CENTRE_CLEARANCE;
                    let x = (strip.left() + centre_offset - width / 2.0).clamp(band_left, (band_right - width).max(band_left));
                    let run = egui::Rect::from_min_max(egui::pos2(x, strip.top()), egui::pos2(strip.right(), strip.bottom()));
                    let modes = super::cluster(ui, run, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        draw_cursor_modes(ui, editor, commands, side);
                    });
                    cursor_modes_centre = modes.center().x;

                    // The width the strip has to keep: the two clusters, the
                    // centre one with its clearance either side.
                    left.width() + CENTRE_CLEARANCE + width + CENTRE_CLEARANCE
                })
                .inner
            });
        })
        .response
        .rect;
    (rect, cursor_modes_centre)
}

/// The measuring and hiding run, which every workspace carries.
fn draw_measure_tools(ui: &mut egui::Ui, editor: &mut EditorState, commands: &mut Vec<UiCommand>, side: f32) {
    ui.add_enabled_ui(!editor.fly_mode_enabled, |ui| {
        tool_button(
            ui,
            egui::Image::new(unthemed_icon!("measure_distance.svg")),
            tr!("toolbars-measure-distance").as_str(),
            editor,
            commands,
            ActiveTool::MeasureDistance,
            side,
        );

        tool_button(
            ui,
            egui::Image::new(unthemed_icon!("measure_batter_angle.svg")),
            tr!("toolbars-strike-dip").as_str(),
            editor,
            commands,
            ActiveTool::MeasureBatterAngle,
            side,
        );

        tool_button(
            ui,
            egui::Image::new(themed_icon!(ui, "hide_items.svg")),
            tr!("toolbars-hide").as_str(),
            editor,
            commands,
            ActiveTool::Hide,
            side,
        );

        if ui
            .add(
                ToolbarButton::new(egui::Image::new(themed_icon!(ui, "show_all_hidden.svg")), tr!("toolbars-show-all-hidden"))
                    .id_salt("show_all_hidden")
                    .button_side(side),
            )
            .clicked()
        {
            commands.push(UiCommand::ShowAllHidden);
        }
    });
}

/// The cursor modes in the order the centre run draws them.
const CURSOR_MODES: [CursorMode; 4] = [CursorMode::Select, CursorMode::SnapToSurface, CursorMode::SnapToLine, CursorMode::SnapToPoint];

/// Width of that run, which the strip needs before it has been laid out in
/// order to centre it. The buttons are square and sit flush against each other,
/// so it is theirs alone.
fn cursor_modes_width(side: f32) -> f32 {
    side * CURSOR_MODES.len() as f32
}

/// The centred run of cursor modes: what a click in the scene snaps to.
fn draw_cursor_modes(ui: &mut egui::Ui, editor: &mut EditorState, commands: &mut Vec<UiCommand>, side: f32) {
    for mode in CURSOR_MODES {
        let (icon, tooltip) = match mode {
            CursorMode::Select => (themed_icon!(ui, "cursor_select.svg"), tr!("toolbars-cursor-regular")),
            CursorMode::SnapToSurface => (themed_icon!(ui, "snap_to_surface.svg"), tr!("toolbars-cursor-snap-surface")),
            CursorMode::SnapToLine => (themed_icon!(ui, "snap_to_line.svg"), tr!("toolbars-cursor-snap-line")),
            CursorMode::SnapToPoint => (themed_icon!(ui, "snap_to_point.svg"), tr!("toolbars-cursor-snap-point")),
        };
        cursor_mode_button(ui, egui::Image::new(icon), tooltip.as_str(), editor, commands, mode, side);
    }
}

/// Draw a tool button in a horizontal toolbar; sets `editor.active_tool` on click.
pub(crate) fn tool_button(
    ui: &mut egui::Ui,
    icon: egui::Image<'static>,
    tooltip: &str,
    editor: &mut EditorState,
    commands: &mut Vec<UiCommand>,
    tool: ActiveTool,
    side: f32,
) -> egui::Response {
    let selected = editor.active_tool == tool;
    let response = ui.add(ToolbarButton::new(icon, tooltip).id_salt(("tool", tooltip)).button_side(side).selected(selected));

    if response.clicked() {
        commands.push(UiCommand::SetActiveTool(tool));
        note_row_use(editor.active_workspace, commands);
    }

    response
}

/// Draw a cursor mode button; sets the shared cursor on click. In Drill &
/// Blast, Regular also puts down the active tool so canvas input returns to
/// that workspace's individual-hole click and marquee selection path.
pub(crate) fn cursor_mode_button(
    ui: &mut egui::Ui,
    icon: egui::Image<'static>,
    tooltip: &str,
    editor: &mut EditorState,
    commands: &mut Vec<UiCommand>,
    mode: CursorMode,
    side: f32,
) -> egui::Response {
    let selected = editor.cursor_mode == mode;
    // Pit Design draws level: only the regular cursor while it is up.
    let held = editor.cursor_modes_held() && mode != CursorMode::Select;
    let response = ui.add_enabled(
        !held,
        ToolbarButton::new(icon, tooltip).id_salt(("cursor_mode", tooltip)).button_side(side).selected(selected),
    );
    let response = if held { response.disabled_hint(tr!("pit-design-cursor-held")) } else { response };

    if response.clicked() {
        editor.cursor_mode = mode;
        if editor.active_workspace == Workspace::DrillAndBlast && mode == CursorMode::Select {
            commands.push(UiCommand::SetActiveTool(ActiveTool::None));
        }
    }

    response
}
