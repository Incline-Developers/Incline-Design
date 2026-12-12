//! Left-side explorer panel for the active project's retained content.

use crate::{
    app::{commands::prismoid_grid::totals_lines, data_references::ReferencedRef},
    i18n::tr,
    model::{Folder, FolderId, FolderMember, ItemRef, LayerId, MemberKind, SceneEntityId, SectionKind, project::ReferenceId},
    ui::{
        EditorState, UiCommand, UiProjectView,
        fonts::bold,
        state::{
            ExplorerPreview, ExplorerRow, ExplorerSection, PreviewStatus, PreviewSubject, RenameTarget, UiBlockModelEntry, UiDataReference, UiDrillHoleEntry, UiLayerEntry,
            UiPointCloudEntry, UiPrismoidGridEntry, UiProjectEntry, UiRasterTextureEntry, Workspace,
        },
        unthemed_icon,
        widgets::{
            context_menu::{ContextMenuAction, context_menu_popup, context_menu_separator, context_submenu},
            explorer::{EntryToggles, ExplorerEntry, ExplorerHeader, explorer_note, paint_fixed_stripes, reserve_fixed_stripes},
            hint::Hint,
            island::{Island, Side},
        },
    },
};

/// Where the tree hands its rows' hover cards the preview for one frame, and
/// where a card says what it is open on.
fn preview_ids() -> (egui::Id, egui::Id) {
    (egui::Id::unique("explorer_preview"), egui::Id::unique("explorer_preview_hovered"))
}

/// `response`'s hint, with a picture of `subject` turning above `text`.
fn preview_hint(response: egui::Response, subject: PreviewSubject, text: Option<egui::WidgetText>) -> egui::Response {
    response.hint_ui(|ui| {
        let (preview_id, hovered_id) = preview_ids();
        ui.ctx().data_mut(|data| data.insert_temp(hovered_id, subject));
        let preview = ui.ctx().data(|data| data.get_temp::<std::sync::Arc<ExplorerPreview>>(preview_id));
        // The words wrap under the picture rather than widen the card past it.
        ui.set_max_width(ExplorerPreview::SIZE.x);
        draw_preview_picture(ui, subject, preview.as_deref().filter(|preview| preview.subject == Some(subject)));
        if let Some(text) = text {
            crate::ui::widgets::hint::hint_text(ui, text);
        }
    })
}

/// The card's picture, or a word on why there is none. `None` the frame the
/// card opens, before the app has seen it.
fn draw_preview_picture(ui: &mut egui::Ui, subject: PreviewSubject, preview: Option<&ExplorerPreview>) {
    // It turns, so it redraws while it is open.
    ui.ctx().request_repaint();
    let (rect, _) = ui.allocate_exact_size(ExplorerPreview::SIZE, egui::Sense::hover());
    let corner = egui::CornerRadius::same(3);
    let background = preview.map_or(ui.visuals().extreme_bg_color, |preview| preview.background);
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, corner, background);
    let Some(preview) = preview else {
        return;
    };
    let note = |text: String| {
        let dark = background.r() as u32 + background.g() as u32 + background.b() as u32 <= 3 * 128;
        let color = if dark { egui::Color32::from_gray(170) } else { egui::Color32::from_gray(80) };
        painter.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(12.0), color);
    };
    match (&preview.status, subject) {
        (PreviewStatus::Ready, PreviewSubject::Layer(_)) => paint_preview_lines(&painter, rect, preview),
        (PreviewStatus::Ready, PreviewSubject::Item(_)) if preview.image.is_some() => {
            if let Some(image) = &preview.image {
                paint_preview_image(ui, rect, subject, image);
            }
        }
        (PreviewStatus::Ready, PreviewSubject::Item(_)) => {
            if let Some(texture) = preview.texture {
                egui::Image::new((texture, rect.size())).corner_radius(corner).paint_at(ui, rect);
            }
        }
        (PreviewStatus::Loading, _) => note(tr!("explorer-preview-loading")),
        (PreviewStatus::NotLoaded, _) => note(tr!("explorer-preview-not-loaded")),
        (PreviewStatus::Empty, _) => note(tr!("explorer-preview-empty")),
        (PreviewStatus::Failed(_), _) => note(tr!("explorer-preview-failed")),
        (PreviewStatus::Idle, _) => {}
    }
}

/// A raster's image, as large as fits in the picture with its shape kept.
/// Uploaded once for as long as the card shows the same image.
fn paint_preview_image(ui: &egui::Ui, rect: egui::Rect, subject: PreviewSubject, image: &std::sync::Arc<egui::ColorImage>) {
    let id = egui::Id::unique(("explorer_preview_image", subject, std::sync::Arc::as_ptr(image) as usize));
    let texture = ui.ctx().data(|data| data.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let texture = ui.ctx().load_texture("explorer-preview-image", (**image).clone(), egui::TextureOptions::LINEAR);
        ui.ctx().data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    let [width, height] = image.size.map(|side| side.max(1) as f32);
    let scale = (rect.width() / width).min(rect.height() / height);
    let shown = egui::Rect::from_center_size(rect.center(), egui::vec2(width * scale, height * scale));
    egui::Image::new((texture.id(), shown.size())).paint_at(ui, shown);
}

/// A design layer's strings, seen down the orbit's line of sight and fitted
/// to the picture as the renderer fits an item.
fn paint_preview_lines(painter: &egui::Painter, rect: egui::Rect, preview: &ExplorerPreview) {
    let Some((lower, upper)) = preview.bounds else {
        return;
    };
    let (center, half_height) = ExplorerPreview::framing((lower, upper));
    let forward = preview.forward();
    let right = forward.cross(glam::DVec3::Z).normalize_or(glam::DVec3::X);
    let up = right.cross(forward);
    let scale = f64::from(rect.height() * 0.5) / half_height;
    let to_screen = |point: &glam::DVec3| {
        let offset = *point - center;
        rect.center() + egui::vec2((offset.dot(right) * scale) as f32, -(offset.dot(up) * scale) as f32)
    };
    for line in preview.lines.iter() {
        if let [point] = line.points.as_slice() {
            painter.circle_filled(to_screen(point), 1.5, line.color);
        } else {
            painter.add(egui::Shape::line(line.points.iter().map(to_screen).collect(), egui::Stroke::new(1.0, line.color)));
        }
    }
}

/// An entry's name: bold while loaded, plain while not. The row greys an
/// unloaded name itself - see `ExplorerEntry::dimmed`.
fn entry_label(name: &str, loaded: bool) -> egui::RichText {
    if loaded { bold(name) } else { egui::RichText::new(name) }
}

/// A surface row's text: its name, the quality its height is when it is
/// one, and the unsaved marker.
fn triangulation_row_text(tri: &crate::ui::UiTriangulationEntry) -> String {
    let dirty_marker = if tri.dirty { " *" } else { "" };
    match &tri.quality {
        Some(quality) => {
            let tag = tr!("explorer-quality-tag", quality = quality.name.clone(), unit = quality.unit.clone());
            format!("{} ({}){}", tri.name, tag.trim_end(), dirty_marker)
        }
        None => format!("{}{}", tri.name, dirty_marker),
    }
}

/// Section heading tints, keyed to the icons each section's entries use.
///
/// One colour serves both themes: each holds at least a 3:1 contrast ratio
/// against the light panel (white) and the dark one alike.
const HEADER_DESIGNS: egui::Color32 = egui::Color32::from_rgb(0x44, 0x62, 0xBF);
const HEADER_TRIANGULATIONS: egui::Color32 = egui::Color32::from_rgb(0xAE, 0x58, 0xDB);
const HEADER_RASTERS: egui::Color32 = egui::Color32::from_rgb(0x2F, 0x91, 0x99);
const HEADER_POINT_CLOUDS: egui::Color32 = egui::Color32::from_rgb(0xC9, 0x3B, 0x2C);
const HEADER_BLOCK_MODELS: egui::Color32 = egui::Color32::from_rgb(0x69, 0x8F, 0x3F);
const HEADER_DRILL_HOLES: egui::Color32 = egui::Color32::from_rgb(0xDB, 0x5F, 0x58);
const HEADER_PRISMOID_GRIDS: egui::Color32 = egui::Color32::from_rgb(0xB0, 0x8A, 0x3E);

/// The slot a prismoid grid's row holds for its mark that a source moved.
const SOURCE_MOVED_MARK_WIDTH: f32 = 18.0;

/// What every dragged explorer row has in common: the folder member it
/// stands for, tag and all.
trait DragPayload: Send + Sync + Clone + 'static {
    fn member(&self) -> FolderMember;
}

/// What a dragged row carries.
///
/// Typed per kind, not per section: a zone is only ever offered a drag of a
/// kind its own section admits (see [`DropZone`]), so the payload type alone
/// is what keeps e.g. a triangulation from ever being dropped onto Designs.
macro_rules! drag_payload {
    ($($name:ident),* $(,)?) => {
        $(
            #[derive(Clone, Copy)]
            struct $name(FolderMember);
            impl DragPayload for $name {
                fn member(&self) -> FolderMember {
                    self.0
                }
            }
        )*
    };
}
drag_payload!(LayerDrag, TriangulationDrag, RasterDrag, PointCloudDrag, BlockModelDrag, PrismoidGridDrag, DrillHoleDrag);

/// Whether a zone of `section` would take `member`.
///
/// A zone takes what its section can show, whatever section the row
/// currently sits under - a drop on another section's zone is a move between
/// sections, not a refusal, as long as the target admits the member's kind.
fn accepts(section: SectionKind, member: FolderMember) -> bool {
    section.admits(member.kind())
}

/// The member a drop of payload type `P` onto a zone of `section` delivers.
///
/// `None` unless the row was released with a payload of that type and this
/// zone [`accepts`] it: the payload type gates which drags can even be
/// offered here, and `accepts` gates the rest.
///
/// The type is checked before the payload is asked for, never by asking:
/// `egui::DragAndDrop::take_payload` takes the payload out and only then
/// downcasts it, so asking for the wrong type throws the drag away. A zone
/// listening for two kinds would otherwise destroy the first kind's payload
/// while looking for the second.
fn dropped_here<P: DragPayload>(row: &egui::Response, section: SectionKind) -> Option<FolderMember> {
    if !egui::DragAndDrop::has_payload_of_type::<P>(&row.ctx) {
        return None;
    }
    let member = row.dnd_release_payload::<P>()?.member();
    accepts(section, member).then_some(member)
}

/// Outline a row currently held over by a drag this zone would accept.
///
/// Nothing is drawn for a payload of another type. `accepts` here is a
/// last-line check, not the main gate: a zone is only ever offered a payload
/// type for a kind its own section admits (see [`DropZone`]), so correctness
/// rests on that pairing being right, not on `accepts` refusing anything at
/// this point.
fn paint_drop_target<P: DragPayload>(ui: &egui::Ui, row: &egui::Response, section: SectionKind) {
    let Some(payload) = egui::DragAndDrop::payload::<P>(ui.ctx()) else {
        return;
    };
    if !accepts(section, payload.member()) || !row.contains_pointer() {
        return;
    }
    // Inset from the row's edges: a section heading's run to the panel's,
    // where the panel's own border is drawn over them.
    ui.painter().rect_stroke(
        row.rect.shrink(2.0),
        crate::ui::widgets::toolbar::GROUP_CORNER_RADIUS,
        ui.visuals().selection.stroke,
        egui::StrokeKind::Inside,
    );
}

/// The payload types one section's drop zones listen for: one per kind the
/// section admits, so a zone is only ever offered a drag it could take.
/// A row a data reference shows, dragged out to bring it into the project
/// where it is dropped. `member` is it in its own section, for whether a
/// drop zone takes its kind.
#[derive(Clone, Copy)]
struct ReferencedDrag {
    target: ReferencedRef,
    member: FolderMember,
}

impl DragPayload for ReferencedDrag {
    fn member(&self) -> FolderMember {
        self.member
    }
}

/// A referenced row dropped on a section's root (`folder` `None`) or one of
/// its collections: brought into the project there.
fn bring_in_if_dropped(ui: &egui::Ui, row: &egui::Response, section: SectionKind, folder: Option<FolderId>, commands: &mut Vec<UiCommand>) {
    if egui::DragAndDrop::has_payload_of_type::<ReferencedDrag>(&row.ctx)
        && let Some(dragged) = row.dnd_release_payload::<ReferencedDrag>()
        && accepts(section, dragged.member)
    {
        commands.push(UiCommand::BringIntoProjectAt {
            target: dragged.target,
            section,
            folder,
        });
    }
    paint_drop_target::<ReferencedDrag>(ui, row, section);
}

trait DropZone {
    fn dropped(row: &egui::Response, section: SectionKind) -> Option<FolderMember>;
    fn paint_target(ui: &egui::Ui, row: &egui::Response, section: SectionKind);
}

impl<P: DragPayload> DropZone for (P,) {
    fn dropped(row: &egui::Response, section: SectionKind) -> Option<FolderMember> {
        dropped_here::<P>(row, section)
    }
    fn paint_target(ui: &egui::Ui, row: &egui::Response, section: SectionKind) {
        paint_drop_target::<P>(ui, row, section);
    }
}

impl<P: DragPayload, Q: DragPayload> DropZone for (P, Q) {
    // Each ask is type-guarded inside `dropped_here`, so the first one cannot
    // throw away a payload meant for the second.
    fn dropped(row: &egui::Response, section: SectionKind) -> Option<FolderMember> {
        dropped_here::<P>(row, section).or_else(|| dropped_here::<Q>(row, section))
    }
    fn paint_target(ui: &egui::Ui, row: &egui::Response, section: SectionKind) {
        paint_drop_target::<P>(ui, row, section);
        paint_drop_target::<Q>(ui, row, section);
    }
}

/// The badge a row carries ahead of its name under `section`: the icon and
/// tint that kind's own section heading uses.
///
/// Only a section holding more than one kind shows one. Where a section holds
/// a single kind the heading above already says what its rows are, and a
/// badge on every row would be noise; where it holds two, two rows with the
/// same name are otherwise indistinguishable.
fn kind_badge(section: SectionKind, kind: MemberKind) -> Option<(egui::ImageSource<'static>, egui::Color32)> {
    if section.admitted().len() < 2 {
        return None;
    }
    Some(match kind {
        MemberKind::Layer => (unthemed_icon!("layer.svg"), HEADER_DESIGNS),
        MemberKind::Triangulation => (unthemed_icon!("triangulation.svg"), HEADER_TRIANGULATIONS),
        MemberKind::Raster => (unthemed_icon!("raster.svg"), HEADER_RASTERS),
        MemberKind::PointCloud => (unthemed_icon!("section_point_clouds.svg"), HEADER_POINT_CLOUDS),
        MemberKind::BlockModel => (unthemed_icon!("section_block_models.svg"), HEADER_BLOCK_MODELS),
        MemberKind::PrismoidGrid => (unthemed_icon!("section_grid.svg"), HEADER_PRISMOID_GRIDS),
        MemberKind::DrillHole => (unthemed_icon!("drill_hole.svg"), HEADER_DRILL_HOLES),
    })
}

/// Put that badge on `entry`, or leave it alone where the section needs none.
///
/// The gutter it draws in is reserved whether or not a row fills it, so the
/// names of rows with and without a badge still line up, and the icon senses
/// hover only - every click on the row still reaches the row.
fn with_kind_badge(entry: ExplorerEntry, section: SectionKind, kind: MemberKind) -> ExplorerEntry {
    match kind_badge(section, kind) {
        Some((icon, color)) => entry.leading_icon(icon, color),
        None => entry,
    }
}

/// What the explorer needs of any row it can draw under a section heading.
trait SectionEntry {
    fn section(&self) -> SectionKind;
    fn folder(&self) -> Option<FolderId>;
    /// The data reference the row is shown from, or `None` for the
    /// project's own.
    fn reference(&self) -> Option<ReferenceId>;
    /// The row as a data reference's group draws it.
    fn referenced_row(&self) -> ReferencedRow<'_>;
}

/// What a row shown from a data reference needs, whatever its kind: they
/// are all drawn alike, read-only, by [`referenced_row`].
struct ReferencedRow<'a> {
    name: &'a str,
    section: SectionKind,
    kind: MemberKind,
    target: RowTarget,
    row: ExplorerRow,
    loaded: bool,
    hidden: bool,
}

macro_rules! section_entry {
    ($($ty:ty => $kind:ident, $item:ident, $entity:ident);* $(;)?) => {
        $(
            impl SectionEntry for $ty {
                fn section(&self) -> SectionKind {
                    self.section
                }
                fn folder(&self) -> Option<FolderId> {
                    self.folder
                }
                fn reference(&self) -> Option<ReferenceId> {
                    self.reference
                }
                fn referenced_row(&self) -> ReferencedRow<'_> {
                    ReferencedRow {
                        name: &self.name,
                        section: self.section,
                        kind: MemberKind::$kind,
                        target: RowTarget::Item(ItemRef::$item(self.id)),
                        row: ExplorerRow::Entity(SceneEntityId::$entity(self.id)),
                        loaded: self.is_loaded,
                        hidden: self.is_hidden,
                    }
                }
            }
        )*
    };
}
section_entry!(
    crate::ui::UiTriangulationEntry => Triangulation, Triangulation, Triangulation;
    UiRasterTextureEntry => Raster, Raster, Raster;
    UiPointCloudEntry => PointCloud, PointCloud, PointCloud;
    UiBlockModelEntry => BlockModel, BlockModel, BlockModel;
    UiPrismoidGridEntry => PrismoidGrid, PrismoidGrid, PrismoidGrid;
    UiDrillHoleEntry => DrillHole, DrillHole, DrillHole;
);

impl SectionEntry for UiLayerEntry {
    fn section(&self) -> SectionKind {
        self.section
    }
    fn folder(&self) -> Option<FolderId> {
        self.folder
    }
    fn reference(&self) -> Option<ReferenceId> {
        self.reference
    }
    fn referenced_row(&self) -> ReferencedRow<'_> {
        ReferencedRow {
            name: &self.name,
            section: self.section,
            kind: MemberKind::Layer,
            target: RowTarget::Layer(self.id),
            row: ExplorerRow::Layer(self.id),
            loaded: self.is_loaded,
            hidden: self.is_hidden,
        }
    }
}

/// What every data reference's group in the tree reads.
struct ReferenceContext<'a> {
    references: &'a [UiDataReference],
    selected_handles: &'a std::collections::HashSet<SceneEntityId>,
    selected_layers: &'a std::collections::HashSet<LayerId>,
}

/// The icon a kind's rows carry where they carry one: its section heading's.
pub(crate) fn kind_icon(kind: MemberKind) -> egui::ImageSource<'static> {
    match kind {
        MemberKind::Layer => unthemed_icon!("layer.svg"),
        MemberKind::Triangulation => unthemed_icon!("triangulation.svg"),
        MemberKind::Raster => unthemed_icon!("raster.svg"),
        MemberKind::PointCloud => unthemed_icon!("section_point_clouds.svg"),
        MemberKind::BlockModel => unthemed_icon!("section_block_models.svg"),
        MemberKind::PrismoidGrid => unthemed_icon!("section_grid.svg"),
        MemberKind::DrillHole => unthemed_icon!("drill_hole.svg"),
    }
}

/// Draw one row shown from a data reference: its kind's icon with a chain in
/// the corner, its name, and its eye. It can be shown, hidden, loaded and
/// selected; everything that would change it waits until it is brought into
/// the project.
fn referenced_row(ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, entry: ReferencedRow<'_>, reference: &UiDataReference, cx: &ReferenceContext<'_>) {
    rows.push(entry.row);
    let selected = match entry.row {
        ExplorerRow::Layer(id) => cx.selected_layers.contains(&id),
        ExplorerRow::Entity(handle) => cx.selected_handles.contains(&handle),
    };
    let visible = entry.loaded && !entry.hidden;
    let id = egui::Id::unique(("explorer_referenced", reference.id, entry.row));
    // Dragged out onto the project's own rows, it is brought into the
    // project there. A pointer drag only, as the project's own rows are.
    let draggable = !ui.ctx().input(|input| input.any_touches());
    let row = ExplorerEntry::new(id, entry_label(entry.name, entry.loaded))
        .dimmed(!entry.loaded)
        .selected(selected)
        .draggable(draggable)
        .leading_icon(kind_icon(entry.kind), egui::Color32::WHITE)
        .visibility_toggle(visible)
        .show(ui);
    if let Some(icon) = row.icon_rect
        && ui.is_rect_visible(icon)
    {
        paint_chain_badge(ui, icon);
    }
    if row.visibility_clicked {
        commands.push(entry.target.visible_command(!visible));
    }
    if row.response.double_clicked() {
        commands.push(entry.target.load_command(!entry.loaded));
    }
    let from = tr!("explorer-referenced-from");
    let response = match entry.target {
        RowTarget::Layer(id) => preview_hint(row.response, PreviewSubject::Layer(id), Some(from.into())),
        RowTarget::Item(item) => preview_hint(row.response, PreviewSubject::Item(item), Some(from.into())),
    };
    let (target, member) = match entry.target {
        RowTarget::Layer(id) => (ReferencedRef::Layer(id), FolderMember::layer(entry.section, id)),
        RowTarget::Item(item) => (ReferencedRef::Item(item), FolderMember::item(entry.section, item)),
    };
    response.dnd_set_drag_payload(ReferencedDrag { target, member });
    if response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    if response.clicked() {
        commands.push(UiCommand::SelectExplorerRow(entry.row));
    }
    let target = entry.target;
    context_menu_popup(&response, entry.name, |ui| {
        let state = RowState {
            target,
            loaded: entry.loaded,
            hidden: entry.hidden,
            locked: true,
        };
        if ContextMenuAction::new(if state.visible() { tr!("explorer-hide") } else { tr!("explorer-show") })
            .show(ui)
            .clicked()
        {
            commands.push(target.visible_command(!state.visible()));
            ui.close();
        }
        if ContextMenuAction::new(if entry.loaded { tr!("explorer-unload") } else { tr!("explorer-load") })
            .show(ui)
            .clicked()
        {
            commands.push(target.load_command(!entry.loaded));
            ui.close();
        }
        context_menu_separator(ui);
        if ContextMenuAction::new(tr!("explorer-bring-into-project")).show(ui).clicked() {
            commands.push(UiCommand::BringIntoProject(match target {
                RowTarget::Layer(id) => ReferencedRef::Layer(id),
                RowTarget::Item(item) => ReferencedRef::Item(item),
            }));
            ui.close();
        }
    });
}

/// The chain in the bottom-right corner of a referenced row's icon.
fn paint_chain_badge(ui: &egui::Ui, icon: egui::Rect) {
    crate::ui::widgets::explorer::paint_icon_badge(ui, icon, unthemed_icon!("reference_chain.svg"));
}

/// The entries of `items` shown under `section` in `folder`, or at its root
/// when `folder` is `None`.
///
/// An entry whose folder no longer exists draws at the root, not nowhere.
fn shown_in<'a, T: SectionEntry>(items: &'a [T], section: SectionKind, folder: Option<FolderId>, known: &'a [Folder]) -> impl Iterator<Item = &'a T> + 'a {
    items.iter().filter(move |item| {
        item.section() == section
            && item.reference().is_none()
            && match folder {
                Some(id) => item.folder() == Some(id),
                None => item.folder().is_none_or(|folder| !known.iter().any(|existing| existing.id == folder)),
            }
    })
}

/// How many of `items` are tagged with `section`, for a heading's item count
/// and its empty-section notes - never the whole collection, which may also
/// hold items tagged elsewhere.
fn tagged_count<T: SectionEntry>(items: &[T], section: SectionKind) -> usize {
    items.iter().filter(|item| item.section() == section).count()
}

/// Draw one explorer folder: a collapsible group holding its members, whose
/// heading row is both its right-click menu and the target a row of a kind
/// `Z` listens for is dropped onto to move it in here.
fn folder_group<Z: DropZone>(ui: &mut egui::Ui, section: SectionKind, folder: &Folder, commands: &mut Vec<UiCommand>, body: impl FnOnce(&mut egui::Ui, &mut Vec<UiCommand>)) {
    // Keyed by section and id, not by name, so renaming a folder leaves it as
    // open or as shut as the user left it.
    let (toggle, heading, _) = ExplorerHeader::new(egui::Id::unique((section.key(), folder.id)), folder.name.as_str())
        .icon(unthemed_icon!("folder.svg"))
        .show(ui, |ui| body(ui, commands));
    let row = toggle.union(heading.inner);
    if let Some(member) = Z::dropped(&row, section) {
        // `section` is this zone's own section, not necessarily where
        // `member` is tagged today - that mismatch is exactly a cross-section
        // move.
        commands.push(UiCommand::MoveToFolder {
            member,
            section,
            folder: Some(folder.id),
        });
    }
    Z::paint_target(ui, &row, section);
    bring_in_if_dropped(ui, &row, section, Some(folder.id), commands);
    context_menu_popup(&row, folder.name.as_str(), |ui| {
        if ContextMenuAction::new(tr!("dialog-rename-submit")).show(ui).clicked() {
            commands.push(UiCommand::BeginRenameItem(RenameTarget::Folder(section, folder.id)));
            ui.close();
        }
        context_menu_separator(ui);
        // As a section heading's menu does, for what is filed in here.
        if ContextMenuAction::new(tr!("common-reveal-all")).show(ui).clicked() {
            commands.push(UiCommand::SetFolderVisible {
                section,
                folder: folder.id,
                visible: true,
            });
            ui.close();
        }
        if ContextMenuAction::new(tr!("common-hide-all")).show(ui).clicked() {
            commands.push(UiCommand::SetFolderVisible {
                section,
                folder: folder.id,
                visible: false,
            });
            ui.close();
        }
        context_menu_separator(ui);
        // Removing a folder is not deleting what is in it: its members return
        // to the section root.
        if ContextMenuAction::new(tr!("explorer-remove-collection")).show(ui).clicked() {
            commands.push(UiCommand::DeleteFolder { section, folder: folder.id });
            ui.close();
        }
        // Deleting one takes its members with it, so it asks first.
        if ContextMenuAction::new(tr!("common-delete-collection")).show(ui).clicked() {
            commands.push(UiCommand::RequestDeleteItem(RenameTarget::Folder(section, folder.id)));
            ui.close();
        }
    });
}

/// What an explorer row stands for, so the actions a right-click on a
/// multi-row selection offers can reach every row in it, whatever its kind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowTarget {
    Layer(LayerId),
    Item(ItemRef),
}

impl RowTarget {
    fn load_command(self, load: bool) -> UiCommand {
        match (self, load) {
            (Self::Layer(id), true) => UiCommand::LoadLayer(id),
            (Self::Layer(id), false) => UiCommand::UnloadLayer(id),
            (Self::Item(ItemRef::Triangulation(id)), true) => UiCommand::LoadTriangulation(id),
            (Self::Item(ItemRef::Triangulation(id)), false) => UiCommand::CloseTriangulation(id),
            (Self::Item(ItemRef::Raster(id)), true) => UiCommand::LoadRaster(id),
            (Self::Item(ItemRef::Raster(id)), false) => UiCommand::UnloadRaster(id),
            (Self::Item(ItemRef::PointCloud(id)), true) => UiCommand::LoadPointCloud(id),
            (Self::Item(ItemRef::PointCloud(id)), false) => UiCommand::ClosePointCloud(id),
            (Self::Item(ItemRef::BlockModel(id)), true) => UiCommand::LoadBlockModel(id),
            (Self::Item(ItemRef::BlockModel(id)), false) => UiCommand::CloseBlockModel(id),
            (Self::Item(ItemRef::PrismoidGrid(id)), true) => UiCommand::LoadPrismoidGrid(id),
            (Self::Item(ItemRef::PrismoidGrid(id)), false) => UiCommand::ClosePrismoidGrid(id),
            (Self::Item(ItemRef::DrillHole(id)), true) => UiCommand::LoadDrillHole(id),
            (Self::Item(ItemRef::DrillHole(id)), false) => UiCommand::CloseDrillHole(id),
        }
    }

    fn visible_command(self, visible: bool) -> UiCommand {
        match self {
            Self::Layer(id) => UiCommand::SetLayerVisible(id, visible),
            Self::Item(item) => UiCommand::SetItemVisible(item, visible),
        }
    }

    fn toggle_lock_command(self) -> UiCommand {
        match self {
            Self::Layer(id) => UiCommand::ToggleLayerLocked(id),
            Self::Item(ItemRef::Raster(id)) => UiCommand::ToggleRasterLocked(id),
            Self::Item(ItemRef::Triangulation(id)) => UiCommand::ToggleEntityLocked(SceneEntityId::Triangulation(id)),
            Self::Item(ItemRef::PointCloud(id)) => UiCommand::ToggleEntityLocked(SceneEntityId::PointCloud(id)),
            Self::Item(ItemRef::BlockModel(id)) => UiCommand::ToggleEntityLocked(SceneEntityId::BlockModel(id)),
            Self::Item(ItemRef::PrismoidGrid(id)) => UiCommand::ToggleEntityLocked(SceneEntityId::PrismoidGrid(id)),
            Self::Item(ItemRef::DrillHole(id)) => UiCommand::ToggleEntityLocked(SceneEntityId::DrillHole(id)),
        }
    }

    /// The command that deletes this row outright, once confirmed.
    fn delete_command(self) -> UiCommand {
        match self {
            Self::Layer(id) => UiCommand::DeleteLayer(id),
            Self::Item(ItemRef::Triangulation(id)) => RenameTarget::Triangulation(id).remove_command(),
            Self::Item(ItemRef::Raster(id)) => RenameTarget::Raster(id).remove_command(),
            Self::Item(ItemRef::PointCloud(id)) => RenameTarget::PointCloud(id).remove_command(),
            Self::Item(ItemRef::BlockModel(id)) => RenameTarget::BlockModel(id).remove_command(),
            Self::Item(ItemRef::PrismoidGrid(id)) => RenameTarget::PrismoidGrid(id).remove_command(),
            Self::Item(ItemRef::DrillHole(id)) => RenameTarget::DrillHole(id).remove_command(),
        }
    }
}

/// One row's state, as its right-click menu reads it.
#[derive(Clone, Copy)]
struct RowState {
    target: RowTarget,
    loaded: bool,
    hidden: bool,
    locked: bool,
}

impl RowState {
    fn visible(&self) -> bool {
        self.loaded && !self.hidden
    }
}

/// Every explorer row the selection holds, in no particular order.
///
/// Items are in it when their scene entity is selected; layers, which are
/// containers rather than entities, through `EditorState::selected_layers`.
fn explorer_selection(editor: &EditorState, project: &UiProjectView) -> Vec<RowState> {
    let selected = |entity: SceneEntityId| editor.selected_handles.contains(&entity);
    let frozen = |entity: SceneEntityId| editor.shows_locked(entity);
    let mut rows = Vec::new();
    if let Some(entry) = project.projects.first() {
        rows.extend(entry.layers.iter().filter(|layer| editor.selected_layers.contains(&layer.id)).map(|layer| RowState {
            target: RowTarget::Layer(layer.id),
            loaded: layer.is_loaded,
            hidden: layer.is_hidden,
            locked: editor.locked_layers.contains(&layer.id),
        }));
    }
    for item in &project.triangulations {
        let entity = SceneEntityId::Triangulation(item.id);
        if selected(entity) {
            rows.push(RowState {
                target: RowTarget::Item(ItemRef::Triangulation(item.id)),
                loaded: item.is_loaded,
                hidden: item.is_hidden,
                locked: frozen(entity),
            });
        }
    }
    for item in &project.raster_textures {
        if selected(SceneEntityId::Raster(item.id)) {
            rows.push(RowState {
                target: RowTarget::Item(ItemRef::Raster(item.id)),
                loaded: item.is_loaded,
                hidden: item.is_hidden,
                locked: editor.locked_rasters.contains(&item.id),
            });
        }
    }
    for item in &project.point_clouds {
        let entity = SceneEntityId::PointCloud(item.id);
        if selected(entity) {
            rows.push(RowState {
                target: RowTarget::Item(ItemRef::PointCloud(item.id)),
                loaded: item.is_loaded,
                hidden: item.is_hidden,
                locked: frozen(entity),
            });
        }
    }
    for item in &project.block_models {
        let entity = SceneEntityId::BlockModel(item.id);
        if selected(entity) {
            rows.push(RowState {
                target: RowTarget::Item(ItemRef::BlockModel(item.id)),
                loaded: item.is_loaded,
                hidden: item.is_hidden,
                locked: frozen(entity),
            });
        }
    }
    for item in &project.prismoid_grids {
        let entity = SceneEntityId::PrismoidGrid(item.id);
        if selected(entity) {
            rows.push(RowState {
                target: RowTarget::Item(ItemRef::PrismoidGrid(item.id)),
                loaded: item.is_loaded,
                hidden: item.is_hidden,
                locked: frozen(entity),
            });
        }
    }
    for item in &project.drill_holes {
        let entity = SceneEntityId::DrillHole(item.id);
        if selected(entity) {
            rows.push(RowState {
                target: RowTarget::Item(ItemRef::DrillHole(item.id)),
                loaded: item.is_loaded,
                hidden: item.is_hidden,
                locked: frozen(entity),
            });
        }
    }
    rows
}

/// The rows a right-click on `row` acts on: the whole selection when `row`
/// is one of several selected, otherwise `row` alone.
fn menu_rows(row: RowState, selection: &[RowState]) -> Option<&[RowState]> {
    (selection.len() > 1 && selection.iter().any(|selected| selected.target == row.target)).then_some(selection)
}

/// A row menu's title: the row's name, or how many rows it acts on.
fn row_menu_title(name: &str, row: RowState, selection: &[RowState]) -> String {
    match menu_rows(row, selection) {
        Some(rows) => tr!("explorer-selected-count", count = rows.len().to_string()),
        None => name.to_owned(),
    }
}

/// The actions every data row's menu opens with - show and hide, load and
/// unload, lock and unlock - applied to every selected row when `row` is one
/// of several selected. A separator follows, before the row's own actions.
fn row_menu_head(ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, row: RowState, selection: &[RowState]) {
    let rows = menu_rows(row, selection).unwrap_or(std::slice::from_ref(&row));
    let bulk = rows.len() > 1;
    // A single row offers whichever way its state can go; a selection offers
    // both ways, each enabled while some row can still go that way.
    let mut action = |ui: &mut egui::Ui, label: String, offered: bool, applies: &dyn Fn(&RowState) -> bool, command: &dyn Fn(RowTarget) -> UiCommand| {
        let any = rows.iter().any(applies);
        if !(offered && (bulk || any)) {
            return;
        }
        if ContextMenuAction::new(label).enabled(any).show(ui).clicked() {
            commands.extend(rows.iter().filter(|row| applies(row)).map(|row| command(row.target)));
            ui.close();
        }
    };
    action(ui, tr!("explorer-show"), true, &|row| !row.visible(), &|target| target.visible_command(true));
    action(ui, tr!("explorer-hide"), true, &|row| row.visible(), &|target| target.visible_command(false));
    action(ui, tr!("explorer-load"), true, &|row| !row.loaded, &|target| target.load_command(true));
    action(ui, tr!("explorer-unload"), true, &|row| row.loaded, &|target| target.load_command(false));
    action(ui, tr!("explorer-lock"), true, &|row| !row.locked, &|target| target.toggle_lock_command());
    action(ui, tr!("explorer-unlock"), true, &|row| row.locked, &|target| target.toggle_lock_command());
    context_menu_separator(ui);
}

/// The destructive end of a data row's menu: Delete, for the row alone
/// through `single` (which asks first), or for every selected row.
fn row_menu_delete(ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, row: RowState, selection: &[RowState], single: UiCommand) {
    context_menu_separator(ui);
    match menu_rows(row, selection) {
        Some(rows) => {
            // Locked rows are left out, as they are of every edit.
            let deletable: Vec<_> = rows.iter().filter(|row| !row.locked).map(|row| row.target.delete_command()).collect();
            let label = tr!("explorer-delete-selected", count = deletable.len().to_string());
            if ContextMenuAction::new(label).enabled(!deletable.is_empty()).show(ui).clicked() {
                commands.push(UiCommand::RequestDeleteRows(deletable));
                ui.close();
            }
        }
        None => {
            if ContextMenuAction::new(tr!("explorer-delete-from-project")).enabled(!row.locked).show(ui).clicked() {
                commands.push(single);
                ui.close();
            }
        }
    }
}

/// Everything a layer row reads besides the layer itself, bundled so the
/// row builder takes it as one argument.
struct LayerRowContext<'a> {
    /// The project the layer belongs to; the discard row reads its path.
    entry: &'a UiProjectEntry,
    locked_layers: &'a std::collections::HashSet<crate::model::LayerId>,
    /// A row drag and a list drag are one gesture under a finger, so rows
    /// offer a drag to a pointer only.
    draggable: bool,
    /// The whole folder registry, not just the drawing section's own list:
    /// the Move to Collection submenu offers every section that admits this
    /// layer's kind, not only the one it is drawn under.
    folders: &'a crate::model::FolderRegistry,
    /// Thickness points layers whose table is still in memory.
    thickness_tables: &'a std::collections::HashSet<(u32, crate::model::LayerId)>,
    /// Misfit layers whose run's table is still in memory.
    misfit_tables: &'a std::collections::HashSet<(u32, crate::model::LayerId)>,
    /// Every selected row, for the menu's actions on all of them.
    selection: &'a [RowState],
    /// Layers taken into the selection from the tree.
    selected_layers: &'a std::collections::HashSet<LayerId>,
}

/// One layer row: eye, padlock, drag payload and right-click menu. Which
/// section it belongs to is read off the layer, and the drag payload is
/// always [`LayerDrag`].
fn layer_row(ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, layer: &UiLayerEntry, rows: &mut Vec<ExplorerRow>, cx: &LayerRowContext<'_>) {
    // Only the discard row reads the project entry, and it is native-only.
    #[cfg(target_arch = "wasm32")]
    let _ = cx.entry;
    let layer_id = layer.id;
    rows.push(ExplorerRow::Layer(layer_id));
    let layer_locked = cx.locked_layers.contains(&layer_id);
    let layer_name = if layer.dirty { format!("{} *", layer.name) } else { layer.name.clone() };
    let layer_label = entry_label(&layer_name, layer.is_loaded);
    // Named `row` rather than `entry`: `entry` is the enclosing project this
    // layer belongs to.
    let row = ExplorerEntry::new(egui::Id::unique(("explorer_layer", layer_id)), layer_label)
        .dimmed(!layer.is_loaded)
        .selected(cx.selected_layers.contains(&layer_id))
        .draggable(cx.draggable)
        .toggles(EntryToggles {
            visible: layer.is_loaded && !layer.is_hidden,
            locked: layer_locked,
        });
    // The row's own tag is the section drawing it: `shown_in` only gives a
    // section the rows tagged for it.
    let row = with_kind_badge(row, layer.section, MemberKind::Layer).show(ui);
    if row.visibility_clicked {
        commands.push(UiCommand::SetLayerVisible(layer_id, !(layer.is_loaded && !layer.is_hidden)));
    }
    // Double-clicking loads and unloads; the eye only hides and shows.
    if row.response.double_clicked() {
        commands.push(if layer.is_loaded {
            UiCommand::UnloadLayer(layer_id)
        } else {
            UiCommand::LoadLayer(layer_id)
        });
    }
    if row.lock_clicked {
        commands.push(UiCommand::ToggleLayerLocked(layer_id));
    }
    let layer_resp = preview_hint(row.response, PreviewSubject::Layer(layer_id), None);
    layer_resp.dnd_set_drag_payload(LayerDrag(FolderMember::layer(layer.section, layer_id)));
    if layer_resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    // A layer stands for what is on it: clicking the row takes every object
    // standing on it, and the modifiers run across the rest of the tree from
    // here as they do anywhere else.
    if layer_resp.clicked() {
        commands.push(UiCommand::SelectExplorerRow(ExplorerRow::Layer(layer_id)));
    }

    let row_state = RowState {
        target: RowTarget::Layer(layer_id),
        loaded: layer.is_loaded,
        hidden: layer.is_hidden,
        locked: layer_locked,
    };
    context_menu_popup(&layer_resp, row_menu_title(layer.name.as_str(), row_state, cx.selection), |ui| {
        row_menu_head(ui, commands, row_state, cx.selection);
        // Hidden objects cannot be selected, so neither can a hidden layer's.
        if row_state.visible() && ContextMenuAction::new(tr!("explorer-select-all-objects")).show(ui).clicked() {
            commands.push(UiCommand::SelectAllObjectsInLayer(layer_id));
            ui.close();
        }
        let runtime_id = cx.entry.runtime_id;
        if layer.is_loaded && cx.thickness_tables.contains(&(runtime_id, layer_id)) && ContextMenuAction::new(tr!("explorer-show-thickness-table")).show(ui).clicked() {
            commands.push(UiCommand::ShowThicknessTable { runtime_id, layer: layer_id });
            ui.close();
        }
        if layer.is_loaded && cx.misfit_tables.contains(&(runtime_id, layer_id)) && ContextMenuAction::new(tr!("explorer-show-misfit-table")).show(ui).clicked() {
            commands.push(UiCommand::ShowHoleMisfitTable { runtime_id, layer: layer_id });
            ui.close();
        }
        if ContextMenuAction::new(tr!("dialog-rename-submit")).enabled(!layer_locked).show(ui).clicked() {
            commands.push(UiCommand::BeginRenameItem(RenameTarget::Layer(layer_id)));
            ui.close();
        }
        if ContextMenuAction::new(tr!("explorer-duplicate")).show(ui).clicked() {
            commands.push(UiCommand::DuplicateLayer(layer_id));
            ui.close();
        }
        move_to_folder_submenu(ui, cx.folders, layer.folder, FolderMember::layer(layer.section, layer_id), commands);
        #[cfg(not(target_arch = "wasm32"))]
        if layer.dirty && cx.entry.path.is_some() && ContextMenuAction::new(tr!("explorer-discard-changes")).enabled(!layer_locked).show(ui).clicked() {
            commands.push(UiCommand::RequestDiscardLayerChanges(layer_id));
            ui.close();
        }
        row_menu_delete(ui, commands, row_state, cx.selection, UiCommand::RequestDeleteLayer(layer_id));
    });
}

/// One list of rows a section draws: the entries, and how to draw one.
///
/// A section hands `draw_section_body` one of these per kind it admits, so a
/// collection holding two kinds draws both under the one heading.
trait RowSource {
    /// Draw the entries shown at `folder`, and report whether there were any.
    fn draw(&mut self, ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, section: SectionKind, folder: Option<FolderId>, folders: &[Folder]) -> bool;
    /// Whether any entry under `section` is shown from `reference`.
    fn has_referenced(&self, section: SectionKind, reference: ReferenceId) -> bool;
    /// Draw the entries under `section` shown from `reference`.
    fn draw_referenced(
        &mut self,
        ui: &mut egui::Ui,
        commands: &mut Vec<UiCommand>,
        rows: &mut Vec<ExplorerRow>,
        section: SectionKind,
        reference: &UiDataReference,
        cx: &ReferenceContext<'_>,
    );
}

/// One [`RowSource`]: a slice of entries of one kind, and the closure that
/// draws a single one.
struct Rows<'a, T, F> {
    items: &'a [T],
    draw: F,
}

impl<T: SectionEntry, F: FnMut(&mut egui::Ui, &mut Vec<UiCommand>, &mut Vec<ExplorerRow>, &T)> RowSource for Rows<'_, T, F> {
    fn draw(&mut self, ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, section: SectionKind, folder: Option<FolderId>, folders: &[Folder]) -> bool {
        let mut any = false;
        for item in shown_in(self.items, section, folder, folders) {
            any = true;
            (self.draw)(ui, commands, rows, item);
        }
        any
    }

    fn has_referenced(&self, section: SectionKind, reference: ReferenceId) -> bool {
        self.items.iter().any(|item| item.section() == section && item.reference() == Some(reference))
    }

    fn draw_referenced(
        &mut self,
        ui: &mut egui::Ui,
        commands: &mut Vec<UiCommand>,
        rows: &mut Vec<ExplorerRow>,
        section: SectionKind,
        reference: &UiDataReference,
        cx: &ReferenceContext<'_>,
    ) {
        for item in self.items.iter().filter(|item| item.section() == section && item.reference() == Some(reference.id)) {
            referenced_row(ui, commands, rows, item.referenced_row(), reference, cx);
        }
    }
}

/// Draw one section's rows: a group per folder, then whatever sits at the
/// section root. `sources` is one [`RowSource`] per kind the section admits,
/// so a section holding several kinds draws them all under the one
/// heading and the one collection, in one pass.
fn draw_section_body<Z: DropZone>(
    ui: &mut egui::Ui,
    section: SectionKind,
    folders: &[Folder],
    commands: &mut Vec<UiCommand>,
    rows: &mut Vec<ExplorerRow>,
    references: &ReferenceContext<'_>,
    sources: &mut [&mut dyn RowSource],
) {
    for folder in folders {
        folder_group::<Z>(ui, section, folder, commands, |ui, commands| {
            let mut any = false;
            for source in sources.iter_mut() {
                any |= source.draw(ui, commands, rows, section, Some(folder.id), folders);
            }
            if !any {
                explorer_note(ui, tr!("explorer-empty-collection"));
            }
        });
    }
    for source in sources.iter_mut() {
        source.draw(ui, commands, rows, section, None, folders);
    }
    // Below everything the project holds itself: a group per data reference
    // with anything in this section, its rows read-only.
    for reference in references.references {
        if !sources.iter().any(|source| source.has_referenced(section, reference.id)) {
            continue;
        }
        let (toggle, heading, _) = ExplorerHeader::new(egui::Id::unique((section.key(), "data_reference", reference.id)), reference.name.as_str())
            .icon(unthemed_icon!("folder.svg"))
            // The chain tells it from a collection, which has the same folder.
            .icon_badge(unthemed_icon!("reference_chain.svg"))
            // Shut until opened: a reference can hold a great deal, and the
            // project's own rows above it are what is being worked on.
            .default_open(false)
            .show(ui, |ui| {
                for source in sources.iter_mut() {
                    source.draw_referenced(ui, commands, rows, section, reference, references);
                }
            });
        let row = toggle.union(heading.inner).hint(reference.path.display().to_string());
        context_menu_popup(&row, reference.name.as_str(), |ui| {
            if ContextMenuAction::new(tr!("data-references-reload")).show(ui).clicked() {
                commands.push(UiCommand::ReloadDataReference(reference.id));
                ui.close();
            }
            if ContextMenuAction::new(tr!("data-references-remove")).show(ui).clicked() {
                commands.push(UiCommand::RemoveDataReference(reference.id));
                ui.close();
            }
        });
    }
}

/// Attach a section heading's root drop zone: releasing a row of a kind `Z`
/// listens for here returns it to the section root.
fn attach_header_drop<Z: DropZone>(ui: &egui::Ui, row: &egui::Response, section: SectionKind, commands: &mut Vec<UiCommand>) {
    if let Some(member) = Z::dropped(row, section) {
        commands.push(UiCommand::MoveToFolder { member, section, folder: None });
    }
    Z::paint_target(ui, row, section);
    bring_in_if_dropped(ui, row, section, None, commands);
}

/// The "Move to Collection" submenu shared by every section's row context
/// menu.
///
/// For an item whose kind only one section admits: "No Collection" plus one
/// entry per folder of that section, ticked on whichever the row is in. For
/// an item whose kind more than one section admits (a layer, a
/// triangulation), every other admitting section follows as its own nested
/// submenu, with its own root entry and collections - nothing is ticked
/// there, since the member is not tagged for that section.
fn move_to_folder_submenu(ui: &mut egui::Ui, folders: &crate::model::FolderRegistry, current: Option<FolderId>, member: FolderMember, commands: &mut Vec<UiCommand>) {
    let home = member.section();
    let home_folders = folders.folders(home);
    let other_sections: Vec<SectionKind> = SectionKind::ALL.into_iter().filter(|&section| section != home && section.admits(member.kind())).collect();
    let enabled = !home_folders.is_empty() || !other_sections.is_empty();
    context_submenu(ui, &tr!("common-move-collection"), enabled, |ui| {
        if ContextMenuAction::new(tr!("explorer-no-collection")).checked(current.is_none()).show(ui).clicked() {
            commands.push(UiCommand::MoveToFolder {
                member,
                section: home,
                folder: None,
            });
            ui.close();
        }
        context_menu_separator(ui);
        for folder in home_folders {
            if ContextMenuAction::new(folder.name.as_str()).checked(current == Some(folder.id)).show(ui).clicked() {
                commands.push(UiCommand::MoveToFolder {
                    member,
                    section: home,
                    folder: Some(folder.id),
                });
                ui.close();
            }
        }
        for section in other_sections {
            context_menu_separator(ui);
            let label = ExplorerSection::from_kind(section).label();
            let section_folders = folders.folders(section);
            context_submenu(ui, &label, true, |ui| {
                if ContextMenuAction::new(tr!("explorer-no-collection")).checked(false).show(ui).clicked() {
                    commands.push(UiCommand::MoveToFolder { member, section, folder: None });
                    ui.close();
                }
                context_menu_separator(ui);
                for folder in section_folders {
                    if ContextMenuAction::new(folder.name.as_str()).checked(false).show(ui).clicked() {
                        commands.push(UiCommand::MoveToFolder {
                            member,
                            section,
                            folder: Some(folder.id),
                        });
                        ui.close();
                    }
                }
            });
        }
    });
}

/// Attach a data section heading's right-click menu.
///
/// The four actions do to the whole section exactly what its rows' own eye
/// and padlock do one at a time. Both controls work on unloaded entries; the
/// menu greys out when the section is empty.
fn section_heading_menu(response: &egui::Response, section: ExplorerSection, item_count: usize, commands: &mut Vec<UiCommand>) {
    context_menu_popup(response, section.label(), |ui| {
        let enabled = item_count > 0;
        if ContextMenuAction::new(tr!("explorer-new-collection")).show(ui).clicked() {
            commands.push(UiCommand::CreateFolder(section.kind()));
            ui.close();
        }
        context_menu_separator(ui);
        if ContextMenuAction::new(tr!("common-reveal-all")).enabled(enabled).show(ui).clicked() {
            commands.push(UiCommand::SetSectionVisible(section, true));
            ui.close();
        }
        if ContextMenuAction::new(tr!("common-hide-all")).enabled(enabled).show(ui).clicked() {
            commands.push(UiCommand::SetSectionVisible(section, false));
            ui.close();
        }
        context_menu_separator(ui);
        if ContextMenuAction::new(tr!("common-lock-all")).enabled(enabled).show(ui).clicked() {
            commands.push(UiCommand::SetSectionLocked(section, true));
            ui.close();
        }
        if ContextMenuAction::new(tr!("common-unlock-all")).enabled(enabled).show(ui).clicked() {
            commands.push(UiCommand::SetSectionLocked(section, false));
            ui.close();
        }
    });
}

/// Id of the explorer's column panel. It keys the column's persisted width,
/// whether it is open, and the grip [`ExplorerLayout`] hands back.
const PANEL_ID: &str = "explorer_panel";

/// Id of the step-list pane the cut steps put above the bench tree.
const CUT_STEPS_PANEL_ID: &str = "planning_cut_steps";

/// Id of the pane a Solids Setup step's own list takes under the step list.
const STEP_LIST_PANEL_ID: &str = "planning_step_list";

/// Least height a pane in the column may be dragged to. Two rows and a title
/// strip: below that a list says nothing.
const MIN_COLUMN_PANE: f32 = 96.0;

/// What the column stacks under its tree, when it stacks anything.
#[derive(Clone, Copy)]
enum LowerPane {
    StepList(super::planning_setup::StepList),
    Objects,
    /// The picked prismoids' read-out, in Geology while the project holds a
    /// prismoid grid.
    Prismoids,
}

impl LowerPane {
    fn of(editor: &EditorState) -> Option<Self> {
        if editor.is_solids_view() || super::planning_setup::shows_object_tree(editor) {
            return Some(Self::Objects);
        }
        super::planning_setup::step_list(editor).map(Self::StepList)
    }

    /// Decided by the project alone, never by the pick or the tree's
    /// selection, so picking does not move the column.
    fn prismoids(editor: &EditorState, project: &UiProjectView) -> Option<Self> {
        (editor.active_workspace == Workspace::Geology && !project.prismoid_grids.is_empty()).then_some(Self::Prismoids)
    }
}

/// What the explorer column claimed.
pub(crate) struct ExplorerLayout {
    /// The regions to round off: the step list and the tree.
    pub(crate) regions: Vec<egui::Rect>,
    /// The seam down the column's side, which drags it narrower, and the seam
    /// above each pane inside it that can be resized.
    pub(crate) grips: Vec<crate::ui::chrome::Grip>,
}

impl ExplorerLayout {
    pub(crate) fn empty() -> Self {
        Self {
            regions: Vec::new(),
            grips: Vec::new(),
        }
    }
}

/// Draw the full-height project explorer.
pub(crate) fn draw_explorer(
    ui: &mut egui::Ui,
    editor: &mut EditorState,
    project: &UiProjectView,
    document: &crate::model::Document,
    commands: &mut Vec<UiCommand>,
) -> ExplorerLayout {
    let (surface, _) = crate::ui::widgets::tree_row_colors(ui);
    // The column arranges panes rather than being one, so it takes no frame of
    // its own; the panes below are its regions. Dragging its seam past the
    // minimum closes the lot, the way every other island closes.
    let column = Island::new(PANEL_ID, Side::Left)
        .fill(surface)
        .default_width(280.0)
        .min_width(220.0)
        .bare()
        .show(ui, |ui, _| {
            // Which page this is, read once. A pane drawn early in the frame
            // can change the step (a click in the cut steps' tree opens a
            // Setup step), and a later pane that asked again would lay the
            // new page out under the old one for that frame, drawing the step
            // tree twice.
            let solids_view = editor.is_solids_view();
            let cut_step = editor.is_planning_cut_step();
            let dig_strips = editor.is_dig_strips_step();
            // Every Setup step, the ones over the viewport included.
            let setup = editor.is_planning_view(crate::ui::state::PlanningView::Setup);
            let viewport_step = editor.is_viewport_step();
            let setup_steps = setup && !viewport_step;
            let lower = LowerPane::of(editor).or_else(|| LowerPane::prismoids(editor, project));

            // Blasting, Dig Strips and the Road Network frame the viewport, so
            // the step tree shares the column with what they work on: the
            // benches a cut divides, or the ground roads are drawn over. Each
            // is a pane of its own, halving the column between them.
            let steps = if viewport_step {
                egui::Panel::top(CUT_STEPS_PANEL_ID)
                    .resizable(true)
                    .default_size(ui.available_height() * 0.5)
                    .min_size(MIN_COLUMN_PANE)
                    .show_separator_line(false)
                    .frame(crate::ui::chrome::region_frame(ui).fill(surface).inner_margin(egui::Margin::ZERO))
                    .show(ui, |ui| super::planning_setup::draw_steps(ui, editor, commands))
                    .response
                    .rect
            } else {
                egui::Rect::NOTHING
            };

            // Animate keeps a Solids Navigation of its own here: hiding ground
            // to see a block, or to click the right one, belongs to that page
            // alone. The Road Network's is at the foot of its own column.
            let navigation = editor.is_schedule_animation().then_some(super::solids_view::SolidsTree::Animation);
            let animation_solids = if let Some(tree) = navigation {
                egui::Panel::top("schedule_animation_solids_navigation")
                    .resizable(true)
                    .default_size((ui.available_height() * 0.5).max(120.0))
                    .min_size(90.0)
                    .show_separator_line(false)
                    .frame(crate::ui::chrome::region_frame(ui).fill(surface).inner_margin(egui::Margin::ZERO))
                    .show(ui, |ui| {
                        super::solids_view::draw_tree(ui, editor, document, tree, commands);
                    })
                    .response
                    .rect
            } else {
                egui::Rect::NOTHING
            };

            // A pane under the tree above it: the list the selected step
            // reads, or - on the Reserves view, which has no step list - the
            // project's own objects, so the surfaces the inspector draws can
            // be loaded and hidden without leaving the page.
            //
            // These live in the column rather than taking one of their own:
            // they are navigation, the same as the tree above them, and a
            // column each left the workspace they drive with a third of the
            // window.
            let list = match lower {
                Some(lower) => {
                    egui::Panel::bottom(STEP_LIST_PANEL_ID)
                        .resizable(true)
                        .default_size((ui.available_height() * 0.55).max(MIN_COLUMN_PANE))
                        .min_size(MIN_COLUMN_PANE)
                        .max_size((ui.available_height() - MIN_COLUMN_PANE).max(MIN_COLUMN_PANE))
                        .show_separator_line(false)
                        .frame(crate::ui::chrome::region_frame(ui).fill(surface).inner_margin(egui::Margin::ZERO))
                        .show(ui, |ui| {
                            let rect = ui.available_rect_before_wrap();
                            ui.set_clip_rect(ui.clip_rect().intersect(rect));
                            match lower {
                                LowerPane::StepList(list) => super::planning_setup::draw_step_list(ui, rect, list, editor, project),
                                LowerPane::Objects => draw_object_tree(ui, editor, project, commands),
                                LowerPane::Prismoids => {
                                    super::prismoid_inspector::draw_prismoid_inspector(ui, rect, editor.cell_selection.as_ref().map(|selection| &selection.rows))
                                }
                            }
                        })
                        .response
                        .rect
                }
                None => {
                    // `Panel::show` creates one direct child, so the column's
                    // auto-id sequence has to be the same with and without it.
                    ui.skip_ahead_auto_ids(1);
                    egui::Rect::NOTHING
                }
            };

            let tree = crate::ui::chrome::region_frame(ui)
                .fill(surface)
                .inner_margin(egui::Margin::ZERO)
                .show(ui, |ui| {
                    // The Reserves view lists what the setup produced; every
                    // other full-window planning page lists its own steps.
                    if solids_view {
                        super::solids_view::draw_tree(ui, editor, document, super::solids_view::SolidsTree::Reserves, commands);
                        return;
                    }
                    // The Gantt is not a setup step, so the column stays the
                    // project tree there: its own rows already name the fleet.
                    if setup_steps {
                        super::planning_setup::draw_steps(ui, editor, commands);
                        return;
                    }
                    if cut_step {
                        ui.push_id("copy_cuts", |ui| super::blasting::draw_copy_cuts(ui, editor, document, commands));
                        if dig_strips {
                            super::solids_view::draw_flitch_tree(ui, editor, document);
                        } else {
                            super::solids_view::draw_tree(ui, editor, document, super::solids_view::SolidsTree::Benches, commands);
                        }
                        return;
                    }

                    draw_object_tree(ui, editor, project, commands);
                })
                .response
                .rect;
            // The panes are panels of this column, so their ids derive from its scope.
            (vec![steps, animation_solids, list, tree], [steps, animation_solids, list], ui.scope_id())
        });

    // The panes are the regions; the column itself carries no frame. Every
    // pane that can be dragged taller says so with a seam of its own, so no
    // resizable edge in the column is left unmarked.
    let (panes, seams, scope) = column.inner;
    let grips = std::iter::once(column.grip)
        .chain(
            [
                (seams[0], CUT_STEPS_PANEL_ID, crate::ui::chrome::Edge::Bottom),
                (seams[1], "schedule_animation_solids_navigation", crate::ui::chrome::Edge::Bottom),
                (seams[2], STEP_LIST_PANEL_ID, crate::ui::chrome::Edge::Top),
            ]
            .into_iter()
            .filter(|(rect, _, _)| rect.is_positive())
            .map(|(rect, id, edge)| crate::ui::chrome::Grip::new(rect, edge, scope.with(id))),
        )
        .collect();
    ExplorerLayout {
        regions: panes.into_iter().chain(column.regions).collect(),
        grips,
    }
}

/// Draw the project data tree - the explorer column's own contents.
///
/// Extracted so the Solids Setup page can offer the same tree beside its
/// preview: that page replaces the explorer column with its step tree, which
/// otherwise leaves no way to see or load the surfaces and design strings the
/// preview draws.
pub(crate) fn draw_object_tree(ui: &mut egui::Ui, editor: &mut EditorState, project: &UiProjectView, commands: &mut Vec<UiCommand>) {
    let (_, stripe) = crate::ui::widgets::tree_row_colors(ui);
    // Every row records itself here as it is drawn, so a Shift-click can be
    // resolved against the rows the user is looking at: see
    // `EditorState::explorer_rows`.
    let mut rows: Vec<ExplorerRow> = Vec::new();
    // What a right-click on any selected row acts on, gathered once rather
    // than per row.
    let selection = explorer_selection(editor, project);
    // The rows' hover cards read the preview from here, and say what they
    // are open on back: see `preview_hint`.
    let (preview_id, hovered_id) = preview_ids();
    ui.ctx().data_mut(|data| {
        data.insert_temp(preview_id, std::sync::Arc::new(editor.explorer_preview.clone()));
        data.remove::<PreviewSubject>(hovered_id);
    });
    // Keep the scroll area's contents as wide as the side panel even
    // when every section is collapsed. `ScrollArea` otherwise shrinks
    // horizontally to the headers' intrinsic width; a visible
    // `ExplorerEntry` masks that by requesting all available width,
    // which made panel resizing depend on whether an entry existed.
    //
    // Vertical shrinking is off so the banding below the last row has
    // the full panel height to run into: see `paint_fixed_stripes`.
    egui::ScrollArea::vertical().auto_shrink([false; 2]).min_scrolled_height(0.0).show(ui, |ui| {
        // The project's sections only read editor state. Destructuring here
        // keeps the row closures below from capturing `editor` mutably, which
        // the borrow checker would otherwise reject against these shared
        // reads; the borrows end before the products, which edit it.
        let EditorState {
            selected_handles,
            locked_layers,
            locked_rasters,
            pick_frozen: frozen_handles,
            selected_layers,
            active_workspace,
            ..
        } = &*editor;
        let (thickness_tables, seam_tables) = (&project.thickness_table_layers, &project.seam_table_surfaces);
        let reference_cx = ReferenceContext {
            references: &project.data_references,
            selected_handles,
            selected_layers,
        };
        // Empty-state messages should behave like explorer entries at
        // narrow widths: stay on one line and end with an ellipsis.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        // Rows carry their own height and butt up against each other,
        // so the stripes tile the list without gaps.
        ui.spacing_mut().item_spacing.y = 0.0;

        // Reserved before any row is laid out, and filled once the
        // tree's final height is known below: see `paint_fixed_stripes`.
        let (stripes_slot, stripes_top) = reserve_fixed_stripes(ui);

        // A row drag and a list drag are one gesture under a
        // finger, so rows offer a drag to a pointer only;
        // touch moves an item with Move to Folder.
        let rows_draggable = !ui.ctx().input(|input| input.any_touches());

        let designs_dirty = project.projects.first().is_some_and(|entry| entry.designs_dirty);
        let (designs_header_toggle, designs_header, _) = ExplorerHeader::new(egui::Id::unique("designs_collapse"), tr!("common-designs"))
            .icon(unthemed_icon!("layer.svg"))
            .color(HEADER_DESIGNS)
            .dirty(designs_dirty)
            .show(ui, |ui| {
                let Some(entry) = project.projects.first() else {
                    explorer_note(ui, tr!("common-no-open-project"));
                    return;
                };
                let design_folders = project.folders.folders(SectionKind::Designs);
                if tagged_count(&entry.layers, SectionKind::Designs) == 0 && design_folders.is_empty() {
                    explorer_note(ui, tr!("common-no-design-layers"));
                }
                let design_row_context = LayerRowContext {
                    entry,
                    locked_layers,
                    draggable: rows_draggable,
                    folders: &project.folders,
                    thickness_tables,
                    misfit_tables: &project.misfit_table_layers,
                    selection: &selection,
                    selected_layers,
                };
                let mut design_layers = Rows {
                    items: &entry.layers,
                    // Typed, so the closure stays generic
                    // over the lifetime `RowSource` picks
                    // per call; inferred, it would pin one.
                    draw: |ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, layer: &UiLayerEntry| {
                        layer_row(ui, commands, layer, rows, &design_row_context)
                    },
                };
                draw_section_body::<(LayerDrag,)>(ui, SectionKind::Designs, design_folders, commands, &mut rows, &reference_cx, &mut [&mut design_layers]);
            });
        let designs_row = designs_header_toggle.union(designs_header.inner);
        attach_header_drop::<(LayerDrag,)>(ui, &designs_row, SectionKind::Designs, commands);
        section_heading_menu(
            &designs_row,
            ExplorerSection::Designs,
            project.projects.first().map_or(0, |entry| tagged_count(&entry.layers, SectionKind::Designs)),
            commands,
        );

        // Hoisted above Triangulations, which draws it. `mut` so the
        // `.show()` call below can borrow it as `&mut`.
        let mut render_tri_entry = |ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, tri: &crate::ui::UiTriangulationEntry| {
            rows.push(ExplorerRow::Entity(SceneEntityId::Triangulation(tri.id)));
            let source_suffix = tri
                .source_name
                .as_deref()
                .map(|name| format!("\n{}", tr!("explorer-source-name", name = name.to_string())))
                .unwrap_or_default();
            let mut tri_path = tr!("explorer-id-triangulation-id-source", id = tri.id.0.to_string(), source = source_suffix.to_string());
            if let Some(quality) = &tri.quality {
                tri_path.push('\n');
                tri_path.push_str(&tr!("explorer-quality-surface", quality = quality.name.clone(), unit = quality.unit_label()));
            }
            let tri_id = tri.id;

            let label = entry_label(&triangulation_row_text(tri), tri.is_loaded);

            let tri_handle = SceneEntityId::Triangulation(tri_id);
            let tri_locked = frozen_handles.contains(&tri_handle);
            let row = ExplorerEntry::new(egui::Id::unique(("explorer_triangulation", tri.id)), label)
                .dimmed(!tri.is_loaded)
                .selected(selected_handles.contains(&SceneEntityId::Triangulation(tri_id)))
                .draggable(rows_draggable)
                .toggles(EntryToggles {
                    visible: tri.is_loaded && !tri.is_hidden,
                    locked: tri_locked,
                });
            let row = with_kind_badge(row, tri.section, MemberKind::Triangulation).show(ui);
            if row.visibility_clicked {
                commands.push(UiCommand::SetItemVisible(ItemRef::Triangulation(tri_id), !(tri.is_loaded && !tri.is_hidden)));
            }
            // Double-clicking loads and unloads; the eye only hides and shows.
            if row.response.double_clicked() {
                commands.push(if tri.is_loaded {
                    UiCommand::CloseTriangulation(tri_id)
                } else {
                    UiCommand::LoadTriangulation(tri_id)
                });
            }
            if row.lock_clicked {
                commands.push(UiCommand::ToggleEntityLocked(SceneEntityId::Triangulation(tri_id)));
            }
            let response = preview_hint(row.response, PreviewSubject::Item(ItemRef::Triangulation(tri_id)), Some(tri_path.into()));
            response.dnd_set_drag_payload(TriangulationDrag(FolderMember::item(tri.section, ItemRef::Triangulation(tri_id))));
            if response.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }

            if response.clicked() {
                commands.push(UiCommand::SelectExplorerRow(ExplorerRow::Entity(tri_handle)));
            }

            let tri_loaded = tri.is_loaded;
            let row_state = RowState {
                target: RowTarget::Item(ItemRef::Triangulation(tri_id)),
                loaded: tri.is_loaded,
                hidden: tri.is_hidden,
                locked: tri_locked,
            };
            context_menu_popup(&response, row_menu_title(tri.name.as_str(), row_state, &selection), |ui| {
                row_menu_head(ui, commands, row_state, &selection);
                if tri_loaded {
                    let mut color = crate::rendering::color::rgba_to_color32(tri.color);
                    if crate::ui::widgets::menu::MenuFieldColor32::new(tr!("explorer-face-colour"), &mut color).show(ui).changed() {
                        let targets: Vec<_> = if selected_handles.contains(&SceneEntityId::Triangulation(tri_id)) {
                            project
                                .triangulations
                                .iter()
                                .filter(|item| item.is_loaded && selected_handles.contains(&SceneEntityId::Triangulation(item.id)))
                                .map(|item| item.id)
                                .collect()
                        } else {
                            vec![tri_id]
                        };
                        for id in targets {
                            commands.push(UiCommand::SetTriangulationColor(id, crate::rendering::color::color32_to_rgba(color)));
                        }
                    }
                    context_menu_separator(ui);
                }
                if tri_loaded && seam_tables.contains(&tri_id) && ContextMenuAction::new(tr!("explorer-show-thickness-table")).show(ui).clicked() {
                    commands.push(UiCommand::ShowSeamTable(tri_id));
                    ui.close();
                }
                #[cfg(target_arch = "wasm32")]
                if ContextMenuAction::new(tr!("explorer-download")).show(ui).clicked() {
                    commands.push(UiCommand::ExportTriangulationAs(tri_id, crate::model::formats::MeshFormat::Obj));
                    ui.close();
                }
                if ContextMenuAction::new(tr!("dialog-rename-submit")).enabled(!tri_locked).show(ui).clicked() {
                    commands.push(UiCommand::BeginRenameItem(RenameTarget::Triangulation(tri_id)));
                    ui.close();
                }
                move_to_folder_submenu(ui, &project.folders, tri.folder, FolderMember::item(tri.section, ItemRef::Triangulation(tri_id)), commands);
                row_menu_delete(ui, commands, row_state, &selection, UiCommand::RequestDeleteItem(RenameTarget::Triangulation(tri_id)));
            });
        };

        let triangulations_dirty = project.triangulations_membership_dirty || project.triangulations.iter().any(|item| item.section == SectionKind::Triangulations && item.dirty);
        let (triangulations_header_toggle, triangulations_header, _) = ExplorerHeader::new(egui::Id::unique("triangulations_collapse"), tr!("common-triangulations"))
            .icon(unthemed_icon!("triangulation.svg"))
            .color(HEADER_TRIANGULATIONS)
            .dirty(triangulations_dirty)
            .show(ui, |ui| {
                let triangulation_folders = project.folders.folders(SectionKind::Triangulations);
                if tagged_count(&project.triangulations, SectionKind::Triangulations) == 0 && triangulation_folders.is_empty() {
                    explorer_note(ui, tr!("common-no-triangulations"));
                }
                let mut triangulations_source = Rows {
                    items: &project.triangulations,
                    draw: &mut render_tri_entry,
                };
                draw_section_body::<(TriangulationDrag,)>(
                    ui,
                    SectionKind::Triangulations,
                    triangulation_folders,
                    commands,
                    &mut rows,
                    &reference_cx,
                    &mut [&mut triangulations_source],
                );
            });
        let triangulations_row = triangulations_header_toggle.union(triangulations_header.inner);
        attach_header_drop::<(TriangulationDrag,)>(ui, &triangulations_row, SectionKind::Triangulations, commands);
        section_heading_menu(
            &triangulations_row,
            ExplorerSection::Triangulations,
            tagged_count(&project.triangulations, SectionKind::Triangulations),
            commands,
        );

        let rasters_dirty = project.rasters_membership_dirty || project.raster_textures.iter().any(|item| item.dirty);
        let (rasters_header_toggle, rasters_header, _) = ExplorerHeader::new(egui::Id::unique("rasters_collapse"), tr!("common-rasters"))
            .icon(unthemed_icon!("raster.svg"))
            .color(HEADER_RASTERS)
            .dirty(rasters_dirty)
            .show(ui, |ui| {
                let raster_folders = project.folders.folders(SectionKind::Rasters);
                if tagged_count(&project.raster_textures, SectionKind::Rasters) == 0 && raster_folders.is_empty() {
                    explorer_note(ui, tr!("explorer-no-rasters"));
                }
                let render_raster_entry = |ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, raster: &UiRasterTextureEntry| {
                    let raster_label = if raster.dirty { format!("{} *", raster.name) } else { raster.name.clone() };
                    let label = entry_label(&raster_label, raster.is_loaded);
                    let source_suffix = raster
                        .source_name
                        .as_deref()
                        .map(|name| format!("\n{}", tr!("explorer-source-name", name = name.to_string())))
                        .unwrap_or_default();
                    let details = tr!(
                        "explorer-raster-id",
                        id = raster.id.0.to_string(),
                        source = source_suffix.to_string(),
                        driver = raster.driver_name.to_string(),
                        width = raster.source_size[0].to_string(),
                        height = raster.source_size[1].to_string(),
                        projection = raster.projection.to_string()
                    );
                    let details = if raster.is_draped {
                        format!("{details}\n{}", tr!("explorer-draped-over-surface"))
                    } else {
                        details
                    };
                    let raster_handle = SceneEntityId::Raster(raster.id);
                    rows.push(ExplorerRow::Entity(raster_handle));
                    let raster_locked = locked_rasters.contains(&raster.id);
                    let row = ExplorerEntry::new(egui::Id::unique(("explorer_raster", raster.id)), label)
                        .dimmed(!raster.is_loaded)
                        .selected(selected_handles.contains(&raster_handle))
                        .draggable(rows_draggable)
                        .toggles(EntryToggles {
                            visible: raster.is_loaded && !raster.is_hidden,
                            locked: raster_locked,
                        });
                    let row = with_kind_badge(row, raster.section, MemberKind::Raster).show(ui);
                    if row.visibility_clicked {
                        commands.push(UiCommand::SetItemVisible(ItemRef::Raster(raster.id), !(raster.is_loaded && !raster.is_hidden)));
                    }
                    // Double-clicking loads and unloads; the eye only hides and shows.
                    if row.response.double_clicked() {
                        commands.push(if raster.is_loaded {
                            UiCommand::UnloadRaster(raster.id)
                        } else {
                            UiCommand::LoadRaster(raster.id)
                        });
                    }
                    if row.lock_clicked {
                        commands.push(UiCommand::ToggleRasterLocked(raster.id));
                    }
                    let response = preview_hint(row.response, PreviewSubject::Item(ItemRef::Raster(raster.id)), Some(details.into()));
                    response.dnd_set_drag_payload(RasterDrag(FolderMember::item(raster.section, ItemRef::Raster(raster.id))));
                    if response.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                    if response.clicked() {
                        commands.push(UiCommand::SelectExplorerRow(ExplorerRow::Entity(raster_handle)));
                    }

                    let row_state = RowState {
                        target: RowTarget::Item(ItemRef::Raster(raster.id)),
                        loaded: raster.is_loaded,
                        hidden: raster.is_hidden,
                        locked: raster_locked,
                    };
                    context_menu_popup(&response, row_menu_title(raster.name.as_str(), row_state, &selection), |ui| {
                        row_menu_head(ui, commands, row_state, &selection);
                        if raster.is_loaded && ContextMenuAction::new(tr!("explorer-drape-over-surface")).enabled(!raster_locked).show(ui).clicked() {
                            commands.push(UiCommand::DrapeRaster(raster.id));
                            ui.close();
                        }
                        // Unloading a raster keeps its drape, so offer the undrape in both states.
                        if raster.is_draped && ContextMenuAction::new(tr!("common-undrape-all")).enabled(!raster_locked).show(ui).clicked() {
                            commands.push(UiCommand::UndrapeRaster(raster.id));
                            ui.close();
                        }
                        if project.active_triangulation_for_menu.is_some() && ContextMenuAction::new(tr!("explorer-clear-active-triangulation-texture")).show(ui).clicked() {
                            commands.push(UiCommand::ClearActiveTriangulationRaster);
                            ui.close();
                        }
                        if ContextMenuAction::new(tr!("dialog-rename-submit")).enabled(!raster_locked).show(ui).clicked() {
                            commands.push(UiCommand::BeginRenameItem(RenameTarget::Raster(raster.id)));
                            ui.close();
                        }
                        move_to_folder_submenu(
                            ui,
                            &project.folders,
                            raster.folder,
                            FolderMember::item(raster.section, ItemRef::Raster(raster.id)),
                            commands,
                        );
                        row_menu_delete(ui, commands, row_state, &selection, UiCommand::RequestDeleteItem(RenameTarget::Raster(raster.id)));
                    });
                };
                let mut rasters_source = Rows {
                    items: &project.raster_textures,
                    draw: render_raster_entry,
                };
                draw_section_body::<(RasterDrag,)>(ui, SectionKind::Rasters, raster_folders, commands, &mut rows, &reference_cx, &mut [&mut rasters_source]);
            });
        let rasters_row = rasters_header_toggle.union(rasters_header.inner);
        attach_header_drop::<(RasterDrag,)>(ui, &rasters_row, SectionKind::Rasters, commands);
        section_heading_menu(
            &rasters_row,
            ExplorerSection::Rasters,
            tagged_count(&project.raster_textures, SectionKind::Rasters),
            commands,
        );

        let point_clouds_dirty = project.point_clouds_membership_dirty || project.point_clouds.iter().any(|item| item.dirty);
        let (point_clouds_header_toggle, point_clouds_header, _) = ExplorerHeader::new(egui::Id::unique("point_clouds_collapse"), tr!("common-point-clouds"))
            .icon(unthemed_icon!("section_point_clouds.svg"))
            .color(HEADER_POINT_CLOUDS)
            .dirty(point_clouds_dirty)
            .show(ui, |ui| {
                let point_cloud_folders = project.folders.folders(SectionKind::PointClouds);
                if tagged_count(&project.point_clouds, SectionKind::PointClouds) == 0 && point_cloud_folders.is_empty() {
                    explorer_note(ui, tr!("common-no-point-clouds"));
                }
                let render_point_cloud_entry = |ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, point_cloud: &UiPointCloudEntry| {
                    let dirty_marker = if point_cloud.dirty { " *" } else { "" };
                    let label_text = format!("{}{dirty_marker}", point_cloud.name);
                    let label = entry_label(&label_text, point_cloud.is_loaded);
                    let source_suffix = point_cloud
                        .source_name
                        .as_deref()
                        .map(|name| format!("\n{}", tr!("explorer-source-name", name = name.to_string())))
                        .unwrap_or_default();
                    let tooltip = tr!(
                        "explorer-id-point-cloud-id-source",
                        id = point_cloud.id.0.to_string(),
                        source = source_suffix.to_string(),
                        count = point_cloud.point_count.to_string()
                    );
                    let cloud_locked = frozen_handles.contains(&SceneEntityId::PointCloud(point_cloud.id));
                    let cloud_handle = SceneEntityId::PointCloud(point_cloud.id);
                    rows.push(ExplorerRow::Entity(cloud_handle));
                    let row = ExplorerEntry::new(egui::Id::unique(("explorer_point_cloud", point_cloud.id)), label)
                        .draggable(rows_draggable)
                        .dimmed(!point_cloud.is_loaded)
                        .selected(selected_handles.contains(&cloud_handle))
                        .toggles(EntryToggles {
                            visible: point_cloud.is_loaded && !point_cloud.is_hidden,
                            locked: cloud_locked,
                        });
                    let row = with_kind_badge(row, point_cloud.section, MemberKind::PointCloud).show(ui);
                    if row.visibility_clicked {
                        commands.push(UiCommand::SetItemVisible(
                            ItemRef::PointCloud(point_cloud.id),
                            !(point_cloud.is_loaded && !point_cloud.is_hidden),
                        ));
                    }
                    // Double-clicking loads and unloads; the eye only hides and shows.
                    if row.response.double_clicked() {
                        commands.push(if point_cloud.is_loaded {
                            UiCommand::ClosePointCloud(point_cloud.id)
                        } else {
                            UiCommand::LoadPointCloud(point_cloud.id)
                        });
                    }
                    if row.lock_clicked {
                        commands.push(UiCommand::ToggleEntityLocked(SceneEntityId::PointCloud(point_cloud.id)));
                    }
                    let response = preview_hint(row.response, PreviewSubject::Item(ItemRef::PointCloud(point_cloud.id)), Some(tooltip.into()));
                    response.dnd_set_drag_payload(PointCloudDrag(FolderMember::item(point_cloud.section, ItemRef::PointCloud(point_cloud.id))));
                    if response.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                    // A cloud has no handles to click in the
                    // viewport at this zoom, so the tree is the
                    // practical way to select one for the tools
                    // that run on a selected cloud.
                    if response.clicked() {
                        commands.push(UiCommand::SelectExplorerRow(ExplorerRow::Entity(cloud_handle)));
                    }

                    let row_state = RowState {
                        target: RowTarget::Item(ItemRef::PointCloud(point_cloud.id)),
                        loaded: point_cloud.is_loaded,
                        hidden: point_cloud.is_hidden,
                        locked: cloud_locked,
                    };
                    context_menu_popup(&response, row_menu_title(point_cloud.name.as_str(), row_state, &selection), |ui| {
                        row_menu_head(ui, commands, row_state, &selection);
                        if ContextMenuAction::new(tr!("dialog-rename-submit")).enabled(!cloud_locked).show(ui).clicked() {
                            commands.push(UiCommand::BeginRenameItem(RenameTarget::PointCloud(point_cloud.id)));
                            ui.close();
                        }
                        move_to_folder_submenu(
                            ui,
                            &project.folders,
                            point_cloud.folder,
                            FolderMember::item(point_cloud.section, ItemRef::PointCloud(point_cloud.id)),
                            commands,
                        );
                        row_menu_delete(ui, commands, row_state, &selection, UiCommand::RequestDeleteItem(RenameTarget::PointCloud(point_cloud.id)));
                    });
                };
                let mut point_clouds_source = Rows {
                    items: &project.point_clouds,
                    draw: render_point_cloud_entry,
                };
                draw_section_body::<(PointCloudDrag,)>(
                    ui,
                    SectionKind::PointClouds,
                    point_cloud_folders,
                    commands,
                    &mut rows,
                    &reference_cx,
                    &mut [&mut point_clouds_source],
                );
            });
        let point_clouds_row = point_clouds_header_toggle.union(point_clouds_header.inner);
        attach_header_drop::<(PointCloudDrag,)>(ui, &point_clouds_row, SectionKind::PointClouds, commands);
        section_heading_menu(
            &point_clouds_row,
            ExplorerSection::PointClouds,
            tagged_count(&project.point_clouds, SectionKind::PointClouds),
            commands,
        );

        let block_models_dirty = project.block_models_membership_dirty || project.block_models.iter().any(|item| item.dirty);
        let (block_models_header_toggle, block_models_header, _) = ExplorerHeader::new(egui::Id::unique("block_models_collapse"), tr!("common-block-models"))
            .icon(unthemed_icon!("section_block_models.svg"))
            .color(HEADER_BLOCK_MODELS)
            .dirty(block_models_dirty)
            .show(ui, |ui| {
                let block_model_folders = project.folders.folders(SectionKind::BlockModels);
                if tagged_count(&project.block_models, SectionKind::BlockModels) == 0 && block_model_folders.is_empty() {
                    explorer_note(ui, tr!("common-no-block-models"));
                }
                let render_block_model_entry = |ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, block_model: &UiBlockModelEntry| {
                    let block_model_handle = SceneEntityId::BlockModel(block_model.id);
                    rows.push(ExplorerRow::Entity(block_model_handle));
                    let is_selected = selected_handles.contains(&block_model_handle);
                    let dirty_marker = if block_model.dirty { " *" } else { "" };
                    let label_text = format!("{}{dirty_marker}", block_model.name);
                    let label = entry_label(&label_text, block_model.is_loaded);
                    let model_locked = frozen_handles.contains(&SceneEntityId::BlockModel(block_model.id));
                    let row = ExplorerEntry::new(egui::Id::unique(("explorer_block_model", block_model.id)), label)
                        .dimmed(!block_model.is_loaded)
                        .selected(is_selected)
                        .draggable(rows_draggable)
                        .toggles(EntryToggles {
                            visible: block_model.is_loaded && !block_model.is_hidden,
                            locked: model_locked,
                        });
                    let row = with_kind_badge(row, block_model.section, MemberKind::BlockModel).show(ui);
                    if row.visibility_clicked {
                        commands.push(UiCommand::SetItemVisible(
                            ItemRef::BlockModel(block_model.id),
                            !(block_model.is_loaded && !block_model.is_hidden),
                        ));
                    }
                    // Double-clicking loads and unloads; the eye only hides and shows.
                    if row.response.double_clicked() {
                        commands.push(if block_model.is_loaded {
                            UiCommand::CloseBlockModel(block_model.id)
                        } else {
                            UiCommand::LoadBlockModel(block_model.id)
                        });
                    }
                    if row.lock_clicked {
                        commands.push(UiCommand::ToggleEntityLocked(SceneEntityId::BlockModel(block_model.id)));
                    }
                    let block_model_source_suffix = block_model
                        .source_name
                        .as_deref()
                        .map(|name| format!("\n{}", tr!("explorer-source-name", name = name.to_string())))
                        .unwrap_or_default();
                    let response = preview_hint(
                        row.response,
                        PreviewSubject::Item(ItemRef::BlockModel(block_model.id)),
                        Some(
                            tr!(
                                "explorer-id-block-model-id-source",
                                id = block_model.id.0.to_string(),
                                source = block_model_source_suffix.to_string(),
                                count = block_model.variable_count.to_string()
                            )
                            .into(),
                        ),
                    );
                    response.dnd_set_drag_payload(BlockModelDrag(FolderMember::item(block_model.section, ItemRef::BlockModel(block_model.id))));
                    if response.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                    if response.clicked() {
                        // Selecting here is what reveals the model's
                        // viewport controls, the same as picking it in
                        // the viewport does.
                        commands.push(UiCommand::SelectExplorerRow(ExplorerRow::Entity(block_model_handle)));
                    }

                    let row_state = RowState {
                        target: RowTarget::Item(ItemRef::BlockModel(block_model.id)),
                        loaded: block_model.is_loaded,
                        hidden: block_model.is_hidden,
                        locked: model_locked,
                    };
                    context_menu_popup(&response, row_menu_title(block_model.name.as_str(), row_state, &selection), |ui| {
                        row_menu_head(ui, commands, row_state, &selection);
                        if ContextMenuAction::new(tr!("dialog-rename-submit")).enabled(!model_locked).show(ui).clicked() {
                            commands.push(UiCommand::BeginRenameItem(RenameTarget::BlockModel(block_model.id)));
                            ui.close();
                        }
                        move_to_folder_submenu(
                            ui,
                            &project.folders,
                            block_model.folder,
                            FolderMember::item(block_model.section, ItemRef::BlockModel(block_model.id)),
                            commands,
                        );
                        row_menu_delete(ui, commands, row_state, &selection, UiCommand::RequestDeleteItem(RenameTarget::BlockModel(block_model.id)));
                    });
                };
                let mut block_models_source = Rows {
                    items: &project.block_models,
                    draw: render_block_model_entry,
                };
                draw_section_body::<(BlockModelDrag,)>(
                    ui,
                    SectionKind::BlockModels,
                    block_model_folders,
                    commands,
                    &mut rows,
                    &reference_cx,
                    &mut [&mut block_models_source],
                );
            });
        let block_models_row = block_models_header_toggle.union(block_models_header.inner);
        attach_header_drop::<(BlockModelDrag,)>(ui, &block_models_row, SectionKind::BlockModels, commands);
        section_heading_menu(
            &block_models_row,
            ExplorerSection::BlockModels,
            tagged_count(&project.block_models, SectionKind::BlockModels),
            commands,
        );

        if *active_workspace == Workspace::Geology {
            let prismoid_grids_dirty = project.prismoid_grids_membership_dirty || project.prismoid_grids.iter().any(|item| item.dirty);
            let (prismoid_grids_header_toggle, prismoid_grids_header, _) = ExplorerHeader::new(egui::Id::unique("prismoid_grids_collapse"), tr!("common-prismoid-grids"))
                .icon(unthemed_icon!("section_grid.svg"))
                .color(HEADER_PRISMOID_GRIDS)
                .dirty(prismoid_grids_dirty)
                .show(ui, |ui| {
                    let prismoid_grid_folders = project.folders.folders(SectionKind::PrismoidGrids);
                    if tagged_count(&project.prismoid_grids, SectionKind::PrismoidGrids) == 0 && prismoid_grid_folders.is_empty() {
                        explorer_note(ui, tr!("explorer-no-prismoid-grids"));
                    }
                    let render_prismoid_grid_entry = |ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, grid: &UiPrismoidGridEntry| {
                        let grid_label = if grid.dirty { format!("{} *", grid.name) } else { grid.name.clone() };
                        let label = entry_label(&grid_label, grid.is_loaded);
                        let source_suffix = grid
                            .source_name
                            .as_deref()
                            .map(|name| format!("\n{}", tr!("explorer-source-name", name = name.to_string())))
                            .unwrap_or_default();
                        let details = tr!(
                            "explorer-prismoid-grid-id",
                            id = grid.id.0.to_string(),
                            source = source_suffix.to_string(),
                            columns = grid.summary.columns.to_string(),
                            rows = grid.summary.rows.to_string(),
                            active = grid.summary.active_cells.to_string()
                        );
                        let details = match grid.summary.vertical_thickness {
                            Some((min, max)) => format!(
                                "{details}\n{}",
                                tr!("explorer-prismoid-grid-thickness", min = format!("{min:.2}"), max = format!("{max:.2}"))
                            ),
                            None => details,
                        };
                        let place = grid.stratum.as_ref().map(|stratum| {
                            tr!(
                                "explorer-prismoid-grid-stratum",
                                position = (stratum.index + 1).to_string(),
                                count = stratum.intervals.len().to_string(),
                                strata = stratum.strata.clone()
                            )
                        });
                        let mut details = std::iter::once(details).chain(place).chain(totals_lines(&grid.summary)).collect::<Vec<_>>().join("\n");
                        // Made with the project view, not per frame.
                        for line in &grid.record_lines {
                            details.push('\n');
                            details.push_str(line);
                        }
                        let grid_handle = SceneEntityId::PrismoidGrid(grid.id);
                        rows.push(ExplorerRow::Entity(grid_handle));
                        let grid_locked = frozen_handles.contains(&grid_handle);
                        let moved = !grid.staleness.moved.is_empty();
                        let row = ExplorerEntry::new(egui::Id::unique(("explorer_prismoid_grid", grid.id)), label)
                            .dimmed(!grid.is_loaded)
                            .selected(selected_handles.contains(&grid_handle))
                            .draggable(rows_draggable)
                            .toggles(EntryToggles {
                                visible: grid.is_loaded && !grid.is_hidden,
                                locked: grid_locked,
                            })
                            .trailing(if moved { SOURCE_MOVED_MARK_WIDTH } else { 0.0 });
                        let row = with_kind_badge(row, grid.section, MemberKind::PrismoidGrid).show(ui);
                        if let Some(slot) = row.trailing {
                            // The stale mark the optimisation scenarios show,
                            // saying on hover what the row says.
                            let side = slot.height().min(slot.width()) - 6.0;
                            egui::Image::new(unthemed_icon!("status_stale.svg")).paint_at(ui, egui::Rect::from_center_size(slot.center(), egui::Vec2::splat(side)));
                            ui.interact(slot, egui::Id::unique(("explorer_prismoid_grid_moved", grid.id)), egui::Sense::hover())
                                .hint(details.as_str());
                        }
                        if row.visibility_clicked {
                            commands.push(UiCommand::SetItemVisible(ItemRef::PrismoidGrid(grid.id), !(grid.is_loaded && !grid.is_hidden)));
                        }
                        // Double-clicking loads and unloads; the eye only hides and shows.
                        if row.response.double_clicked() {
                            commands.push(if grid.is_loaded {
                                UiCommand::ClosePrismoidGrid(grid.id)
                            } else {
                                UiCommand::LoadPrismoidGrid(grid.id)
                            });
                        }
                        if row.lock_clicked {
                            commands.push(UiCommand::ToggleEntityLocked(grid_handle));
                        }
                        let response = row.response.hint(&details);
                        response.dnd_set_drag_payload(PrismoidGridDrag(FolderMember::item(grid.section, ItemRef::PrismoidGrid(grid.id))));
                        if response.dragged() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        }
                        if response.clicked() {
                            commands.push(UiCommand::SelectExplorerRow(ExplorerRow::Entity(grid_handle)));
                        }

                        let row_state = RowState {
                            target: RowTarget::Item(ItemRef::PrismoidGrid(grid.id)),
                            loaded: grid.is_loaded,
                            hidden: grid.is_hidden,
                            locked: grid_locked,
                        };
                        context_menu_popup(&response, row_menu_title(grid.name.as_str(), row_state, &selection), |ui| {
                            row_menu_head(ui, commands, row_state, &selection);
                            if ContextMenuAction::new(tr!("dialog-rename-submit")).enabled(!grid_locked).show(ui).clicked() {
                                commands.push(UiCommand::BeginRenameItem(RenameTarget::PrismoidGrid(grid.id)));
                                ui.close();
                            }
                            move_to_folder_submenu(
                                ui,
                                &project.folders,
                                grid.folder,
                                FolderMember::item(grid.section, ItemRef::PrismoidGrid(grid.id)),
                                commands,
                            );
                            row_menu_delete(ui, commands, row_state, &selection, UiCommand::RequestDeleteItem(RenameTarget::PrismoidGrid(grid.id)));
                        });
                    };
                    let mut prismoid_grids_source = Rows {
                        items: &project.prismoid_grids,
                        draw: render_prismoid_grid_entry,
                    };
                    draw_section_body::<(PrismoidGridDrag,)>(
                        ui,
                        SectionKind::PrismoidGrids,
                        prismoid_grid_folders,
                        commands,
                        &mut rows,
                        &reference_cx,
                        &mut [&mut prismoid_grids_source],
                    );
                });
            let prismoid_grids_row = prismoid_grids_header_toggle.union(prismoid_grids_header.inner);
            attach_header_drop::<(PrismoidGridDrag,)>(ui, &prismoid_grids_row, SectionKind::PrismoidGrids, commands);
            section_heading_menu(
                &prismoid_grids_row,
                ExplorerSection::PrismoidGrids,
                tagged_count(&project.prismoid_grids, SectionKind::PrismoidGrids),
                commands,
            );
        }

        let drill_holes_dirty = project.drill_holes_membership_dirty || project.drill_holes.iter().any(|item| item.dirty);
        let (drill_holes_header_toggle, drill_holes_header, _) = ExplorerHeader::new(egui::Id::unique("drill_holes_collapse"), tr!("ws-menubar-drillholes"))
            .icon(unthemed_icon!("drill_hole.svg"))
            .color(HEADER_DRILL_HOLES)
            .dirty(drill_holes_dirty)
            .show(ui, |ui| {
                let drill_hole_folders = project.folders.folders(SectionKind::DrillHoles);
                if tagged_count(&project.drill_holes, SectionKind::DrillHoles) == 0 && drill_hole_folders.is_empty() {
                    explorer_note(ui, tr!("common-no-drill-holes"));
                }
                let render_drill_hole_entry = |ui: &mut egui::Ui, commands: &mut Vec<UiCommand>, rows: &mut Vec<ExplorerRow>, dataset: &UiDrillHoleEntry| {
                    let dataset_label = if dataset.dirty { format!("{} *", dataset.name) } else { dataset.name.clone() };
                    let label = entry_label(&dataset_label, dataset.is_loaded);
                    let source_suffix = dataset
                        .source_name
                        .as_deref()
                        .map(|name| format!("\n{}", tr!("explorer-source-name", name = name.to_string())))
                        .unwrap_or_default();
                    let tooltip = tr!(
                        "explorer-id-drill-holes-id-source",
                        id = dataset.id.0.to_string(),
                        source = source_suffix.to_string(),
                        holes = dataset.hole_count.to_string(),
                        fields = dataset.field_count.to_string()
                    );
                    let dataset_handle = SceneEntityId::DrillHole(dataset.id);
                    rows.push(ExplorerRow::Entity(dataset_handle));
                    let dataset_locked = frozen_handles.contains(&dataset_handle);
                    let row = ExplorerEntry::new(egui::Id::unique(("explorer_drill_hole", dataset.id)), label)
                        .draggable(rows_draggable)
                        .dimmed(!dataset.is_loaded)
                        .selected(selected_handles.contains(&dataset_handle))
                        .toggles(EntryToggles {
                            visible: dataset.is_loaded && !dataset.is_hidden,
                            locked: dataset_locked,
                        });
                    let row = with_kind_badge(row, dataset.section, MemberKind::DrillHole).show(ui);
                    if row.visibility_clicked {
                        commands.push(UiCommand::SetItemVisible(ItemRef::DrillHole(dataset.id), !(dataset.is_loaded && !dataset.is_hidden)));
                    }
                    // Double-clicking loads and unloads; the eye only hides and shows.
                    if row.response.double_clicked() {
                        commands.push(if dataset.is_loaded {
                            UiCommand::CloseDrillHole(dataset.id)
                        } else {
                            UiCommand::LoadDrillHole(dataset.id)
                        });
                    }
                    if row.lock_clicked {
                        commands.push(UiCommand::ToggleEntityLocked(SceneEntityId::DrillHole(dataset.id)));
                    }
                    let response = preview_hint(row.response, PreviewSubject::Item(ItemRef::DrillHole(dataset.id)), Some(tooltip.into()));
                    response.dnd_set_drag_payload(DrillHoleDrag(FolderMember::item(dataset.section, ItemRef::DrillHole(dataset.id))));
                    if response.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                    if response.clicked() {
                        commands.push(UiCommand::SelectExplorerRow(ExplorerRow::Entity(dataset_handle)));
                    }

                    let row_state = RowState {
                        target: RowTarget::Item(ItemRef::DrillHole(dataset.id)),
                        loaded: dataset.is_loaded,
                        hidden: dataset.is_hidden,
                        locked: dataset_locked,
                    };
                    context_menu_popup(&response, row_menu_title(dataset.name.as_str(), row_state, &selection), |ui| {
                        row_menu_head(ui, commands, row_state, &selection);
                        if dataset.is_loaded {
                            if ContextMenuAction::new(tr!("common-appearance")).show(ui).clicked() {
                                commands.push(UiCommand::OpenDrillHoleColorDialog(dataset.id));
                                ui.close();
                            }
                            if ContextMenuAction::new(tr!("common-link-geophysics")).show(ui).clicked() {
                                commands.push(UiCommand::LinkGeophysics(dataset.id));
                                ui.close();
                            }
                        }
                        if ContextMenuAction::new(tr!("dialog-rename-submit")).enabled(!dataset_locked).show(ui).clicked() {
                            commands.push(UiCommand::BeginRenameItem(RenameTarget::DrillHole(dataset.id)));
                            ui.close();
                        }
                        move_to_folder_submenu(
                            ui,
                            &project.folders,
                            dataset.folder,
                            FolderMember::item(dataset.section, ItemRef::DrillHole(dataset.id)),
                            commands,
                        );
                        row_menu_delete(ui, commands, row_state, &selection, UiCommand::RequestDeleteItem(RenameTarget::DrillHole(dataset.id)));
                    });
                };
                let mut drill_holes_source = Rows {
                    items: &project.drill_holes,
                    draw: render_drill_hole_entry,
                };
                draw_section_body::<(DrillHoleDrag,)>(
                    ui,
                    SectionKind::DrillHoles,
                    drill_hole_folders,
                    commands,
                    &mut rows,
                    &reference_cx,
                    &mut [&mut drill_holes_source],
                );
            });
        let drill_holes_row = drill_holes_header_toggle.union(drill_holes_header.inner);
        attach_header_drop::<(DrillHoleDrag,)>(ui, &drill_holes_row, SectionKind::DrillHoles, commands);
        section_heading_menu(
            &drill_holes_row,
            ExplorerSection::DrillHoles,
            tagged_count(&project.drill_holes, SectionKind::DrillHoles),
            commands,
        );

        // Drill & Blast's products, in its own workspace only.
        if editor.active_workspace == crate::ui::state::Workspace::DrillAndBlast {
            super::products::draw_product_sections(ui, editor, commands);
        }

        paint_fixed_stripes(ui, stripes_slot, stripes_top, stripe);
    });
    editor.explorer_rows = rows;
    editor.explorer_preview.hovered = ui.ctx().data(|data| data.get_temp::<PreviewSubject>(hovered_id));
}
