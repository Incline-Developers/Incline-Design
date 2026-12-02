//! Bulk show/hide/lock actions for one explorer section or folder, as
//! offered by the right-click menus on their headings.
//!
//! Eye and lock actions apply to every row. Hiding leaves rows loaded;
//! revealing loads any that are not.

use crate::{
    app::App,
    i18n::tr,
    model::{Command, FolderId, ItemRef, LayerId, MemberKind, MemberTarget, SceneEntityId, SectionKind},
    ui::state::ExplorerSection,
    userspace_log,
};

/// The tag a section's layer rows carry, for the sections that hold layers
/// rather than project items.
///
/// Asked of the section rather than listed here, so a section that starts
/// showing layers is covered by having said so in `admitted`.
fn section_layer_tag(section: ExplorerSection) -> Option<SectionKind> {
    let tag = section.kind();
    tag.admits(MemberKind::Layer).then_some(tag)
}

/// The scene entity an item draws as. A raster has none of its own: its
/// lock lives in `EditorState::locked_rasters` instead.
fn item_entity(item: ItemRef) -> Option<SceneEntityId> {
    match item {
        ItemRef::Triangulation(id) => Some(SceneEntityId::Triangulation(id)),
        ItemRef::PointCloud(id) => Some(SceneEntityId::PointCloud(id)),
        ItemRef::BlockModel(id) => Some(SceneEntityId::BlockModel(id)),
        ItemRef::DrillHole(id) => Some(SceneEntityId::DrillHole(id)),
        ItemRef::Raster(_) => None,
    }
}

impl<'a> App<'a> {
    /// Ids of the active project's layers tagged `tag`, in document order.
    fn section_layer_ids(&self, tag: SectionKind) -> Vec<LayerId> {
        let Some(project) = self.workspace.active_project() else {
            return Vec::new();
        };
        project
            .project
            .document
            .layers()
            .iter()
            .filter(|layer| layer.section == tag)
            .map(|layer| layer.id)
            .collect()
    }

    /// Scene entities in `section`, derived from [`Self::section_items`].
    ///
    /// Rasters map to nothing here even though they are project items: a
    /// raster has no scene entity of its own, and its lock lives in
    /// `EditorState::locked_rasters` instead.
    fn section_entities(&self, section: ExplorerSection) -> Vec<SceneEntityId> {
        self.section_items(section).into_iter().filter_map(item_entity).collect()
    }

    /// Project items tagged `section`, following each item's own
    /// [`SectionKind`] tag rather than its kind.
    /// Empty for the layer sections, since a layer is never an `ItemRef`.
    fn section_items(&self, section: ExplorerSection) -> Vec<ItemRef> {
        let tag = section.kind();
        let tagged = |state: &crate::model::project::ProjectItemState| state.section == tag;
        let triangulations = self.triangulations.iter().filter(|item| tagged(&item.state)).map(|item| ItemRef::Triangulation(item.id));
        let rasters = self.raster_textures.iter().filter(|item| tagged(&item.state)).map(|item| ItemRef::Raster(item.id));
        let point_clouds = self.point_clouds.iter().filter(|item| tagged(&item.state)).map(|item| ItemRef::PointCloud(item.id));
        let block_models = self.block_models.iter().filter(|item| tagged(&item.state)).map(|item| ItemRef::BlockModel(item.id));
        let drill_holes = self.drill_holes.iter().filter(|item| tagged(&item.state)).map(|item| ItemRef::DrillHole(item.id));
        triangulations.chain(rasters).chain(point_clouds).chain(block_models).chain(drill_holes).collect()
    }

    /// Show or hide every item in one explorer section, as a single undo
    /// step. Showing loads whatever is unloaded; hiding unloads nothing.
    pub(crate) fn set_section_visible(&mut self, section: ExplorerSection, visible: bool) {
        let layer_tag = section_layer_tag(section);
        let layers = layer_tag.map(|tag| self.section_layer_ids(tag)).unwrap_or_default();
        // Individual objects hidden from the canvas menu own no explorer
        // row, so revealing the Designs section is where they come back.
        let objects = visible && layer_tag == Some(SectionKind::Designs);
        let items = self.section_items(section);
        let Some(changed) = self.set_rows_visible(items, layers, visible, objects, move |app| app.set_section_visible(section, visible)) else {
            return;
        };
        userspace_log!(
            "{}",
            tr!(
                "cmd-section-verb-count-item-s-section",
                verb = (if visible { "Revealed" } else { "Hid" }).to_string(),
                count = changed.to_string(),
                section = section.label().to_string()
            )
        );
    }

    /// Show or hide everything filed in one explorer folder (a collection),
    /// as a single undo step, as its heading's right-click menu does.
    /// Showing loads whatever is unloaded; hiding unloads nothing. Without
    /// `load`, as the collection's eye does it, showing un-hides only what is
    /// loaded, bringing back what the last hide had showing.
    pub(crate) fn set_folder_visible(&mut self, section: SectionKind, folder: FolderId, visible: bool, load: bool) {
        if visible && !load {
            self.unhide_folder(section, folder);
            return;
        }
        let Some(project) = self.workspace.active_project() else {
            return;
        };
        let name = project
            .project
            .folders
            .folders(section)
            .iter()
            .find(|entry| entry.id == folder)
            .map(|entry| entry.name.clone())
            .unwrap_or_default();
        let layers: Vec<LayerId> = project
            .project
            .document
            .layers()
            .iter()
            .filter(|layer| layer.section == section && layer.folder == Some(folder))
            .map(|layer| layer.id)
            .collect();
        let items = self.folder_items(section, folder);
        let Some(changed) = self.set_rows_visible(items, layers, visible, false, move |app| app.set_folder_visible(section, folder, visible, load)) else {
            return;
        };
        userspace_log!(
            "{}",
            tr!(
                "cmd-section-verb-count-item-s-section",
                verb = (if visible { "Revealed" } else { "Hid" }).to_string(),
                count = changed.to_string(),
                section = name
            )
        );
    }

    /// Project items filed in `folder` of `section`.
    pub(crate) fn folder_items(&self, section: SectionKind, folder: FolderId) -> Vec<ItemRef> {
        let filed = |state: &crate::model::project::ProjectItemState| state.section == section && state.folder == Some(folder);
        let triangulations = self.triangulations.iter().filter(|item| filed(&item.state)).map(|item| ItemRef::Triangulation(item.id));
        let rasters = self.raster_textures.iter().filter(|item| filed(&item.state)).map(|item| ItemRef::Raster(item.id));
        let point_clouds = self.point_clouds.iter().filter(|item| filed(&item.state)).map(|item| ItemRef::PointCloud(item.id));
        let block_models = self.block_models.iter().filter(|item| filed(&item.state)).map(|item| ItemRef::BlockModel(item.id));
        let drill_holes = self.drill_holes.iter().filter(|item| filed(&item.state)).map(|item| ItemRef::DrillHole(item.id));
        triangulations.chain(rasters).chain(point_clouds).chain(block_models).chain(drill_holes).collect()
    }

    /// Show or hide `items` and `layers` together as one undo step, as the
    /// explorer's eye does to each: showing loads what is unloaded, hiding
    /// unloads nothing. `objects` also brings back design objects hidden one
    /// at a time from the canvas. Layers that are not read in yet are read
    /// first, and `again` runs once they are, in place of this call, which
    /// then answers `None`; otherwise it answers how many rows changed.
    pub(crate) fn set_rows_visible(&mut self, items: Vec<ItemRef>, layers: Vec<LayerId>, visible: bool, objects: bool, again: impl FnOnce(&mut App<'a>) + 'a) -> Option<usize> {
        if visible {
            let needed: Vec<LayerId> = self
                .workspace
                .active_document()
                .map(|document| layers.iter().copied().filter(|id| document.deferred_layers.contains_key(id)).collect())
                .unwrap_or_default();
            if self.restore_layers_for(needed, again) {
                return None;
            }
        }
        let commands = self.rows_visible_commands(&items, &layers, visible, objects);
        let changed = commands.len();
        if visible {
            // Clear any remaining transient overrides when revealing rows.
            for entity in items.iter().filter_map(|item| item_entity(*item)) {
                self.editor.hidden_handles.remove(&entity);
            }
        }
        if !commands.is_empty() {
            self.execute_edit(Command::Batch(commands));
        }
        self.invalidate_geometry();
        Some(changed)
    }

    /// The edits that show or hide `items` and `layers`, as
    /// [`Self::set_rows_visible`] makes them, for a caller that puts them in
    /// one undo step with others. Layers not read in yet are left out.
    pub(crate) fn rows_visible_commands(&self, items: &[ItemRef], layers: &[LayerId], visible: bool, objects: bool) -> Vec<Command> {
        let mut commands = Vec::new();
        if let Some(document) = self.workspace.active_document() {
            for layer in document.layers().iter().filter(|layer| layers.contains(&layer.id)) {
                // Revealing loads what is unloaded and shows what is hidden;
                // hiding leaves everything loaded.
                if visible && !layer.loaded {
                    commands.push(Command::SetLayerLoaded {
                        id: layer.id,
                        before: false,
                        after: true,
                    });
                }
                if layer.hidden == visible && (layer.loaded || visible) {
                    commands.push(Command::SetLayerHidden {
                        id: layer.id,
                        before: layer.hidden,
                        after: !visible,
                    });
                }
            }
            if objects {
                commands.extend(document.hidden_object_ids().map(|id| Command::SetObjectHidden { id, before: true, after: false }));
            }
        }
        commands.extend(items.iter().filter_map(|item| {
            self.item_style_command(*item, |style| {
                if visible {
                    style.with_loaded(true).with_hidden(false)
                } else if style.loaded() {
                    style.with_hidden(true)
                } else {
                    style
                }
            })
        }));
        // The collections' remembered sets go with it, in the same step.
        commands.extend(self.collection_set_commands(items, layers, visible));
        commands
    }

    /// The command that un-hides one loaded collection member.
    fn unhide_member_command(&self, target: MemberTarget) -> Option<Command> {
        match target {
            MemberTarget::Layer(id) => Some(Command::SetLayerHidden { id, before: true, after: false }),
            MemberTarget::Item(item) => self.item_style_command(item, |style| style.with_hidden(false)),
        }
    }

    /// The collection eye's show: un-hide the members its hide remembered, or
    /// every member when none is remembered, as one undo step, and forget the
    /// set. It never loads anything: an unloaded member stays so until it is
    /// loaded itself. With nothing loaded to bring back it changes nothing.
    fn unhide_folder(&mut self, section: SectionKind, folder: FolderId) {
        let members: Vec<_> = self
            .collection_members()
            .into_iter()
            .filter(|member| member.section == section && member.folder == folder)
            .collect();
        let any_flagged = members.iter().any(|member| member.flagged);
        let unhiding: Vec<_> = members
            .iter()
            .filter(|member| member.loaded && !member.visible && (!any_flagged || member.flagged))
            .map(|member| member.target)
            .collect();
        if unhiding.is_empty() {
            return;
        }
        let mut commands: Vec<Command> = members
            .iter()
            .filter(|member| member.flagged)
            .map(|member| Command::SetShownWithFolder {
                member: member.target,
                before: true,
                after: false,
            })
            .collect();
        commands.extend(unhiding.iter().filter_map(|target| self.unhide_member_command(*target)));
        for target in unhiding {
            if let MemberTarget::Item(item) = target
                && let Some(entity) = item_entity(item)
            {
                self.editor.hidden_handles.remove(&entity);
            }
        }
        if let Some(command) = Command::step(commands) {
            self.execute_edit(command);
        }
        self.invalidate_geometry();
    }

    /// Lock or unlock every item in one explorer section.
    pub(crate) fn set_section_locked(&mut self, section: ExplorerSection, locked: bool) {
        // On a page that locks items by default, the section's padlock is
        // that page's lock, and the production views keep theirs.
        if self.editor.page_locks_items() {
            for entity in self.section_entities(section) {
                self.editor.set_page_locked(entity, locked);
            }
            self.invalidate_geometry();
            return;
        }
        let mut changed = 0usize;
        if let Some(tag) = section_layer_tag(section) {
            for id in self.section_layer_ids(tag) {
                let already = self.editor.locked_layers.contains(&id);
                if already == locked {
                    continue;
                }
                changed += 1;
                if locked {
                    self.editor.locked_layers.insert(id);
                    if self.editor.active_layer == Some(id) {
                        self.editor.active_layer = None;
                    }
                } else {
                    self.editor.locked_layers.remove(&id);
                }
            }
            // Same for objects locked from the canvas menu: releasing the
            // layers has to release those too, or they stay stuck.
            if !locked && section == ExplorerSection::Designs {
                self.editor.explicitly_frozen.retain(|handle| !matches!(handle, SceneEntityId::Object(_)));
            }
        }
        // Filtered by tag rather than gated on `section == Rasters`: only that
        // section admits rasters, so the filter is naturally empty elsewhere.
        for raster in self.raster_textures.iter().filter(|raster| raster.state.section == section.kind()) {
            let already = self.editor.locked_rasters.contains(&raster.id);
            if already == locked {
                continue;
            }
            changed += 1;
            if locked {
                self.editor.locked_rasters.insert(raster.id);
            } else {
                self.editor.locked_rasters.remove(&raster.id);
            }
        }
        for entity in self.section_entities(section) {
            if self.editor.frozen_handles.contains(&entity) != locked {
                changed += 1;
            }
            self.editor.set_entity_locked(entity, locked);
        }
        userspace_log!(
            "{}",
            tr!(
                "cmd-section-verb-count-item-s-section",
                verb = (if locked { "Locked" } else { "Unlocked" }).to_string(),
                count = changed.to_string(),
                section = section.label().to_string()
            )
        );
        self.invalidate_geometry();
    }
}
