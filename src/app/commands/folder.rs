//! Explorer folder commands, shared by every section.
//!
//! Design layers and the five project-item kinds each get their own folder
//! list under [`SectionKind`], but the create/delete/rename/move mechanics
//! are the same shape everywhere - this module is that shared
//! implementation, generalised from the Designs-only slice it replaced.

use anyhow::Result;

use crate::{
    app::App,
    i18n::tr,
    model::{Command, Folder, FolderId, FolderMember, ItemRef, LayerId, MemberTarget, Placement, SceneEntityId, SectionKind},
    ui::state::ExplorerSection,
    userspace_log, userspace_warn,
};

/// One member of a collection, as [`App::collection_members`] reports it.
pub(crate) struct CollectionMember {
    pub(crate) target: MemberTarget,
    pub(crate) section: SectionKind,
    pub(crate) folder: FolderId,
    pub(crate) loaded: bool,
    /// Loaded and not hidden.
    pub(crate) visible: bool,
    /// Hidden by its collection's eye while it was showing.
    pub(crate) flagged: bool,
}

impl<'a> App<'a> {
    pub(crate) fn create_folder(&mut self, section: SectionKind) -> Result<()> {
        let Some(project) = self.workspace.active_project_mut() else {
            return Ok(());
        };
        let registry = &mut project.project.folders;
        let name = crate::model::project::unique_item_name(tr!("common-collection"), registry.names(section).into_iter());
        let id = registry.allocate_id();
        let folder = Folder { id, name: name.clone() };
        self.execute_edit(Command::AddFolder { section, folder });
        userspace_log!("{}", tr!("cmd-folder-created-collection-name", name = name.to_string()));
        Ok(())
    }

    pub(crate) fn delete_folder(&mut self, section: SectionKind, folder: FolderId) -> Result<()> {
        let Some(project) = self.workspace.active_project() else {
            return Ok(());
        };
        let Some(index) = project.project.folders.index_of(section, folder) else {
            return Ok(());
        };
        let folder_data = project.project.folders.folders(section)[index].clone();
        // Deleting a folder returns its members to the section root, never
        // deletes them - ids are unique registry-wide across both halves.
        let layers = project.project.document.layers_in_folder(folder);
        let items = self.project_items_in_folder(folder);
        let name = folder_data.name.clone();
        // The members leave the collection, so its remembered set goes too.
        let mut commands = self.forget_collection_commands(section, folder);
        commands.push(Command::DeleteFolder {
            section,
            folder: folder_data,
            index,
            layers,
            items,
        });
        self.execute_edit(Command::Batch(commands));
        userspace_log!("{}", tr!("cmd-folder-deleted-collection-name", name = name.to_string()));
        Ok(())
    }

    /// Delete a folder together with everything in it - its layers with their
    /// objects, and its project items - as one undo step.
    pub(crate) fn delete_folder_and_contents(&mut self, section: SectionKind, folder: FolderId) -> Result<()> {
        let Some(project) = self.workspace.active_project() else {
            return Ok(());
        };
        let layers = project.project.document.layers_in_folder(folder);
        if self.restore_layers_for(layers.clone(), move |app| {
            if let Err(error) = app.delete_folder_and_contents(section, folder) {
                crate::userspace_error!("{error:#}");
            }
        }) {
            return Ok(());
        }
        let Some(project) = self.workspace.active_project() else {
            return Ok(());
        };
        let Some(index) = project.project.folders.index_of(section, folder) else {
            return Ok(());
        };
        let folder_data = project.project.folders.folders(section)[index].clone();
        let document = &project.project.document;
        let items = self.project_items_in_folder(folder);

        let mut commands = Vec::new();
        // A raster leaving takes its drapes with it, the way a lone delete
        // does, so undo puts the raster back before the drapes that need it.
        for item in &items {
            if let ItemRef::Raster(raster) = *item {
                let draped: Vec<_> = self.triangulations.iter().filter(|tri| tri.raster_texture == Some(raster)).map(|tri| tri.id).collect();
                commands.extend(
                    draped
                        .into_iter()
                        .filter_map(|tri| self.item_style_command(ItemRef::Triangulation(tri), |style| style.with_raster_texture(None))),
                );
            }
        }
        // Each item unlinks the solids that use it, as a lone delete does.
        for item in &items {
            commands.extend(self.delete_item_commands(*item));
        }

        // Layers go last-first in the stack, and each records its objects'
        // positions as they stand once the layers before it are gone, so undo
        // walking the batch backwards puts every object back where it was.
        let mut ordered: Vec<(usize, LayerId)> = layers
            .iter()
            .filter_map(|id| document.layers().iter().position(|layer| layer.id == *id).map(|position| (position, *id)))
            .collect();
        ordered.sort_unstable_by_key(|&(position, _)| std::cmp::Reverse(position));
        let mut removed = std::collections::HashSet::new();
        for (layer_index, layer_id) in ordered {
            let Some(layer) = document.layer(layer_id).cloned() else {
                continue;
            };
            let objects = document
                .objects()
                .iter()
                .filter(|object| !removed.contains(&object.layer()))
                .enumerate()
                .filter(|(_, object)| object.layer() == layer_id)
                .map(|(position, object)| (position, object.clone()))
                .collect();
            removed.insert(layer_id);
            commands.push(Command::DeleteLayerSnapshot { layer, layer_index, objects });
        }
        let name = folder_data.name.clone();
        commands.push(Command::DeleteFolder {
            section,
            folder: folder_data,
            index,
            layers: Vec::new(),
            items: Vec::new(),
        });

        for item in &items {
            let entity = match *item {
                ItemRef::Triangulation(id) => SceneEntityId::Triangulation(id),
                ItemRef::PointCloud(id) => SceneEntityId::PointCloud(id),
                ItemRef::BlockModel(id) => SceneEntityId::BlockModel(id),
                ItemRef::DrillHole(id) => SceneEntityId::DrillHole(id),
                ItemRef::Raster(id) => SceneEntityId::Raster(id),
            };
            self.editor.selected_handles.remove(&entity);
            self.editor.hidden_handles.remove(&entity);
            self.editor.explicitly_frozen.remove(&entity);
            self.editor.frozen_handles.remove(&entity);
            self.editor.translucent_handles.remove(&entity);
            if let ItemRef::Triangulation(id) = *item
                && self.active_triangulation == Some(id)
            {
                self.active_triangulation = None;
            }
        }
        if self.editor.active_layer.is_some_and(|active| layers.contains(&active)) {
            self.editor.active_layer = None;
        }
        for layer in &layers {
            self.editor.locked_layers.remove(layer);
        }
        self.cancel_jobs(|key| {
            use crate::app::jobs::JobKey;
            items.iter().any(|item| match (*item, key) {
                (ItemRef::Triangulation(id), JobKey::Triangulation(job)) => id == *job,
                (ItemRef::PointCloud(id), JobKey::PointCloud(job)) => id == *job,
                (ItemRef::BlockModel(id), JobKey::BlockModel(job)) => id == *job,
                (ItemRef::DrillHole(id), JobKey::DrillHole(job)) => id == *job,
                _ => false,
            })
        });

        self.execute_edit(Command::Batch(commands));
        userspace_log!("{}", tr!("cmd-folder-deleted-collection-contents", name = name.to_string()));
        self.invalidate_geometry();
        self.request_topology_redraw();
        Ok(())
    }

    /// Project items currently sitting in `folder`, whichever section shows
    /// them. Layers are the caller's other half, read straight off the
    /// document.
    fn project_items_in_folder(&self, folder: FolderId) -> Vec<ItemRef> {
        let in_folder = |state: &crate::model::project::ProjectItemState| state.folder == Some(folder);
        let triangulations = self.triangulations.iter().filter(|item| in_folder(&item.state)).map(|item| ItemRef::Triangulation(item.id));
        let rasters = self.raster_textures.iter().filter(|item| in_folder(&item.state)).map(|item| ItemRef::Raster(item.id));
        let point_clouds = self.point_clouds.iter().filter(|item| in_folder(&item.state)).map(|item| ItemRef::PointCloud(item.id));
        let block_models = self.block_models.iter().filter(|item| in_folder(&item.state)).map(|item| ItemRef::BlockModel(item.id));
        let drill_holes = self.drill_holes.iter().filter(|item| in_folder(&item.state)).map(|item| ItemRef::DrillHole(item.id));
        triangulations.chain(rasters).chain(point_clouds).chain(block_models).chain(drill_holes).collect()
    }

    /// Every member of a collection, as its eye reads them: layers and the
    /// project's own items sitting in a folder, never the rows shown from a
    /// data reference.
    pub(crate) fn collection_members(&self) -> Vec<CollectionMember> {
        let mut members = Vec::new();
        if let Some(document) = self.workspace.active_document() {
            for layer in document.layers().iter().filter(|layer| layer.reference.is_none()) {
                if let Some(folder) = layer.folder {
                    members.push(CollectionMember {
                        target: MemberTarget::Layer(layer.id),
                        section: layer.section,
                        folder,
                        loaded: layer.loaded,
                        visible: layer.loaded && !layer.hidden,
                        flagged: layer.shown_with_folder,
                    });
                }
            }
        }
        let triangulations = self.triangulations.iter().map(|item| (ItemRef::Triangulation(item.id), &item.state));
        let rasters = self.raster_textures.iter().map(|item| (ItemRef::Raster(item.id), &item.state));
        let point_clouds = self.point_clouds.iter().map(|item| (ItemRef::PointCloud(item.id), &item.state));
        let block_models = self.block_models.iter().map(|item| (ItemRef::BlockModel(item.id), &item.state));
        let drill_holes = self.drill_holes.iter().map(|item| (ItemRef::DrillHole(item.id), &item.state));
        for (item, state) in triangulations.chain(rasters).chain(point_clouds).chain(block_models).chain(drill_holes) {
            if let (Some(folder), None) = (state.folder, state.reference) {
                members.push(CollectionMember {
                    target: MemberTarget::Item(item),
                    section: state.section,
                    folder,
                    loaded: state.loaded,
                    visible: state.loaded && !state.hidden,
                    flagged: state.shown_with_folder,
                });
            }
        }
        members
    }

    /// Clearing commands for the flag on each of `members` that carries one.
    fn clear_flag_commands<'m>(members: impl Iterator<Item = &'m CollectionMember>) -> Vec<Command> {
        members
            .filter(|member| member.flagged)
            .map(|member| Command::SetShownWithFolder {
                member: member.target,
                before: true,
                after: false,
            })
            .collect()
    }

    /// Commands that drop the remembered set of the collection `member` sits
    /// in, for a member being shown some other way than the collection's eye.
    /// Empty when it has no collection or none of its members is flagged.
    pub(crate) fn forget_folder_commands(&self, member: MemberTarget) -> Vec<Command> {
        self.forget_folders_commands([member])
    }

    /// The same for several members shown at once, each collection's set
    /// cleared once however many of its members are among them.
    pub(crate) fn forget_folders_commands(&self, shown: impl IntoIterator<Item = MemberTarget>) -> Vec<Command> {
        let members = self.collection_members();
        let shown: std::collections::HashSet<_> = shown.into_iter().collect();
        let homes: std::collections::HashSet<_> = members
            .iter()
            .filter(|member| shown.contains(&member.target))
            .map(|member| (member.section, member.folder))
            .collect();
        Self::clear_flag_commands(members.iter().filter(|member| homes.contains(&(member.section, member.folder))))
    }

    /// The remembered-set edits that go with showing or hiding `items` and
    /// `layers` together. Showing drops the set of every collection a shown
    /// member sits in. Hiding every member of a collection, some of them
    /// showing, remembers which were; a hide with nothing showing keeps the
    /// set it has.
    pub(crate) fn collection_set_commands(&self, items: &[ItemRef], layers: &[LayerId], visible: bool) -> Vec<Command> {
        let rows: std::collections::HashSet<MemberTarget> = items
            .iter()
            .map(|item| MemberTarget::Item(*item))
            .chain(layers.iter().map(|layer| MemberTarget::Layer(*layer)))
            .collect();
        if visible {
            return self.forget_folders_commands(rows);
        }
        let members = self.collection_members();
        // Per collection: whether every member is being hidden, and whether
        // any of them shows now.
        let mut homes = std::collections::HashMap::<(SectionKind, FolderId), (bool, bool)>::new();
        for member in &members {
            let home = homes.entry((member.section, member.folder)).or_insert((true, false));
            home.0 &= rows.contains(&member.target);
            home.1 |= member.visible;
        }
        members
            .iter()
            .filter(|member| homes.get(&(member.section, member.folder)) == Some(&(true, true)) && member.flagged != member.visible)
            .map(|member| Command::SetShownWithFolder {
                member: member.target,
                before: member.flagged,
                after: member.visible,
            })
            .collect()
    }

    /// Commands that drop one collection's remembered set, for the collection
    /// being removed.
    fn forget_collection_commands(&self, section: SectionKind, folder: FolderId) -> Vec<Command> {
        Self::clear_flag_commands(self.collection_members().iter().filter(|member| member.section == section && member.folder == folder))
    }

    /// Commands that clear the flags of `leaving`, members leaving their
    /// collection.
    fn forget_member_flag_commands(&self, leaving: &[MemberTarget]) -> Vec<Command> {
        Self::clear_flag_commands(self.collection_members().iter().filter(|candidate| leaving.contains(&candidate.target)))
    }

    /// Rename an explorer folder through the undo history. Blank names and a
    /// collision with another folder in the same section are refused before
    /// the edit is recorded.
    pub(crate) fn rename_folder(&mut self, section: SectionKind, folder: FolderId, name: String) {
        let requested = name.trim().to_owned();
        if requested.is_empty() {
            return;
        }
        let Some(project) = self.workspace.active_project() else {
            return;
        };
        let registry = &project.project.folders;
        let Some(before) = registry.name(section, folder).map(ToOwned::to_owned) else {
            return;
        };
        if before == requested {
            return;
        }
        if registry.has_name(section, &requested) {
            userspace_warn!("{}", tr!("cmd-folder-collection-named-name-already-exists", name = requested.to_string()));
            return;
        }
        self.execute_edit(Command::RenameFolder {
            section,
            id: folder,
            before: before.clone(),
            after: requested.clone(),
        });
        userspace_log!(
            "{}",
            tr!("cmd-folder-renamed-collection-before-after", before = before.to_string(), after = requested.to_string())
        );
    }

    /// Move a layer or a project item into `folder` under `section`, or to
    /// that section's root with `None`. When `member` is one of several rows
    /// selected in the explorer, the whole selection goes with it, as one
    /// undo step: a row dragged or moved from its menu stands for every
    /// selected row, as the menu's other actions do. Rows of a kind the
    /// section cannot hold, and rows a data reference shows, stay where they
    /// are.
    ///
    /// Where each member sits now is read fresh from the layer or item
    /// itself, not from `member`'s carried tag, which a stale view may have
    /// outlived. Where it may go is decided by `section` and the member's
    /// kind: a kind never changes, and any section admitting it may hold it,
    /// so a target in another section is a move between sections rather than
    /// a refusal.
    pub(crate) fn move_to_folder(&mut self, member: FolderMember, section: SectionKind, folder: Option<FolderId>) {
        // A section with no row for this kind would show the member nowhere.
        if !section.admits(member.kind()) {
            userspace_warn!("{}", tr!("cmd-folder-section-cannot-hold-item"));
            return;
        }
        let Some(project) = self.workspace.active_project() else {
            return;
        };
        if let Some(id) = folder
            && !project.project.folders.contains(section, id)
        {
            userspace_warn!("{}", tr!("cmd-folder-collection-no-longer-exists"));
            return;
        }
        let after = Placement::new(section, folder);
        let mut commands = Vec::new();
        let mut leaving = Vec::new();
        for target in self.moved_with(member.target()) {
            if !section.admits(target.kind()) {
                continue;
            }
            let before = match target {
                MemberTarget::Layer(layer_id) => match project.project.document.layer(layer_id) {
                    Some(layer) => Placement::new(layer.section, layer.folder),
                    None => continue,
                },
                MemberTarget::Item(item) => match self.project_item_state(item) {
                    Some(state) => Placement::new(state.section, state.folder),
                    None => continue,
                },
            };
            if before == after {
                continue;
            }
            commands.push(match target {
                MemberTarget::Layer(id) => Command::SetLayerPlacement { id, before, after },
                MemberTarget::Item(item) => Command::SetItemPlacement { item, before, after },
            });
            leaving.push(target);
        }
        let folder_name = folder.and_then(|id| project.project.folders.name(section, id)).map(ToOwned::to_owned);
        let section_name = ExplorerSection::from_kind(section).label();
        let moved = commands.len();
        // Members that leave their collection take their flags with them, in
        // the same undo step as the move.
        commands.extend(self.forget_member_flag_commands(&leaving));
        match commands.len() {
            0 => return,
            1 => self.execute_edit(commands.remove(0)),
            _ => self.execute_edit(Command::Batch(commands)),
        }
        userspace_log!(
            "{}",
            match (&folder_name, moved) {
                (Some(name), 1) => tr!("cmd-folder-moved-item-into-collection-name", name = name.to_string()),
                (None, 1) => tr!("cmd-folder-moved-item-root-section", section = section_name.to_string()),
                (Some(name), count) => tr!("cmd-folder-moved-count-into-collection-name", count = count.to_string(), name = name.to_string()),
                (None, count) => tr!("cmd-folder-moved-count-root-section", count = count.to_string(), section = section_name.to_string()),
            }
        );
    }

    /// What a move of `target` takes along: every row selected in the
    /// explorer when `target` is one of several selected, `target` first,
    /// leaving out rows a data reference shows; otherwise `target` alone.
    fn moved_with(&self, target: MemberTarget) -> Vec<MemberTarget> {
        let item_of = |handle: &SceneEntityId| match *handle {
            SceneEntityId::Triangulation(id) => Some(ItemRef::Triangulation(id)),
            SceneEntityId::Raster(id) => Some(ItemRef::Raster(id)),
            SceneEntityId::PointCloud(id) => Some(ItemRef::PointCloud(id)),
            SceneEntityId::BlockModel(id) => Some(ItemRef::BlockModel(id)),
            SceneEntityId::DrillHole(id) => Some(ItemRef::DrillHole(id)),
            _ => None,
        };
        let mut selected: Vec<MemberTarget> = self.editor.selected_layers.iter().map(|id| MemberTarget::Layer(*id)).collect();
        selected.extend(self.editor.selected_handles.iter().filter_map(item_of).map(MemberTarget::Item));
        if selected.len() < 2 || !selected.contains(&target) {
            return vec![target];
        }
        let referenced = |row: &MemberTarget| match *row {
            MemberTarget::Layer(id) => self.layer_is_referenced(id).is_some(),
            MemberTarget::Item(item) => self.item_is_referenced(item).is_some(),
        };
        std::iter::once(target)
            .chain(selected.into_iter().filter(|row| *row != target && !referenced(row)))
            .collect()
    }
}

// `App` is not constructible in a unit test (it borrows a live wgpu/winit
// context), so its guards (the admission check in `move_to_folder`, the
// missing-folder-name refusal in `rename_folder`) are verified by reading.
