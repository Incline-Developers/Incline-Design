use anyhow::{Context, Result};

use crate::{
    app::App,
    i18n::tr,
    model::{Command, Document, Layer, LayerId, MemberTarget, Object, SceneEntityId, SectionKind},
    userspace_log,
};

pub(crate) fn objects_on_layer(document: &Document, layer_id: LayerId) -> Vec<Object> {
    document.objects().iter().filter(|object| object.layer() == layer_id).cloned().collect()
}

fn positioned_objects_on_layer(document: &Document, layer_id: LayerId) -> Vec<(usize, Object)> {
    document
        .objects()
        .iter()
        .enumerate()
        .filter(|(_, object)| object.layer() == layer_id)
        .map(|(index, object)| (index, object.clone()))
        .collect()
}

impl<'a> App<'a> {
    pub(crate) fn create_layer(&mut self, name: String) -> Result<()> {
        self.create_named_layer(name);
        Ok(())
    }

    /// Add a layer and make it the drawing target, handing back its id.
    ///
    /// The same thing [`Self::create_layer`] does, for the callers that then
    /// have to record which layer they got - the Blasting step's per-bench cut
    /// layer is one.
    pub(crate) fn create_named_layer(&mut self, name: String) -> Option<LayerId> {
        let project = self.workspace.active_project_mut()?;
        let layer_id = project.project.document.allocate_layer_id();
        let layer = Layer {
            id: layer_id,
            name: name.clone(),
            color_index: None,
            color: [1.0, 1.0, 1.0, 1.0],
            loaded: true,
            hidden: false,
            elevation: 0.0,
            folder: None,
            section: SectionKind::natural_layer(),
            reference: None,
            shown_with_folder: false,
        };
        self.execute_edit(Command::AddLayerSnapshot { layer, objects: Vec::new() });

        self.editor.selected_handles.clear();
        self.editor.active_layer = Some(layer_id);
        userspace_log!("{}", tr!("cmd-layer-created-layer-name", name = name.to_string()));
        self.invalidate_geometry();
        Some(layer_id)
    }

    pub(crate) fn delete_layer(&mut self, layer_id: LayerId) -> Result<()> {
        if self.restore_layers_for(vec![layer_id], move |app| {
            if let Err(error) = app.delete_layer(layer_id) {
                crate::userspace_error!("{error:#}");
            }
        }) {
            return Ok(());
        }
        self.editor.pending_delete_layer = None;
        let Some(project) = self.workspace.active_project_mut() else {
            return Ok(());
        };
        let Some(layer) = project.project.document.layer(layer_id).cloned() else {
            return Ok(());
        };
        let layer_index = project
            .project
            .document
            .layers()
            .iter()
            .position(|candidate| candidate.id == layer_id)
            .with_context(|| tr!("err-store-layer-position-missing"))?;
        let on_layer = positioned_objects_on_layer(&project.project.document, layer_id);
        let name = layer.name.clone();
        self.execute_edit(Command::DeleteLayerSnapshot {
            layer,
            layer_index,
            objects: on_layer,
        });

        if self.editor.active_layer == Some(layer_id) {
            self.editor.active_layer = None;
        }
        self.editor.selected_handles.clear();
        userspace_log!("{}", tr!("cmd-layer-deleted-with-objects", name = name));
        self.invalidate_geometry();
        Ok(())
    }

    pub(crate) fn duplicate_layer(&mut self, layer_id: LayerId) {
        if self.restore_layers_for(vec![layer_id], move |app| app.duplicate_layer(layer_id)) {
            return;
        }
        let Some(project) = self.workspace.active_project_mut() else {
            return;
        };
        let Some(source_layer) = project.project.document.layer(layer_id).cloned() else {
            return;
        };
        let source_objects = objects_on_layer(&project.project.document, layer_id);
        let duplicate_name = crate::model::project::unique_item_name(
            tr!("cmd-layer-name-copy", name = source_layer.name.to_string()),
            project
                .project
                .document
                .layers()
                .iter()
                .filter(|layer| layer.reference.is_none())
                .map(|layer| layer.name.as_str()),
        );

        let doc = &mut project.project.document;
        let new_layer_id = doc.allocate_layer_id();
        let duplicate_layer = Layer {
            id: new_layer_id,
            name: duplicate_name.clone(),
            color_index: source_layer.color_index,
            color: source_layer.color,
            loaded: source_layer.loaded,
            hidden: source_layer.hidden,
            elevation: source_layer.elevation,
            folder: source_layer.folder,
            section: source_layer.section,
            reference: None,
            shown_with_folder: false,
        };
        let duplicate_objects: Vec<Object> = source_objects
            .into_iter()
            .map(|object| {
                let object_id = doc.allocate_object_id();
                object.with_id_and_layer(object_id, new_layer_id)
            })
            .collect();

        self.execute_edit(Command::AddLayerSnapshot {
            layer: duplicate_layer,
            objects: duplicate_objects,
        });

        self.editor.selected_handles.clear();
        userspace_log!("{}", tr!("cmd-layer-duplicated-layer-duplicate-name", duplicate_name = duplicate_name.to_string()));
        self.invalidate_geometry();
    }

    pub(crate) fn load_layer(&mut self, layer_id: LayerId) {
        self.set_layer_loaded(layer_id, true);
    }

    fn set_layer_loaded(&mut self, layer_id: LayerId, loaded: bool) {
        self.set_layer_loaded_as(layer_id, loaded, loaded);
    }

    /// [`Self::set_layer_loaded`], saying whether this is a show that drops the
    /// layer's collection's remembered set: a failed unload putting the layer
    /// back is not.
    pub(crate) fn set_layer_loaded_as(&mut self, layer_id: LayerId, loaded: bool, shown: bool) {
        self.activate_project_for_layer(layer_id);
        if !loaded {
            self.cancel_jobs(|key| matches!(key, crate::app::jobs::JobKey::LayerResidency { layer: pending, restoring: true, .. } if *pending == layer_id));
        } else if self.layer_load_pending(layer_id) {
            return;
        }
        let Some(layer) = self.workspace.active_document().and_then(|document| document.layer(layer_id)) else {
            return;
        };
        if layer.loaded == loaded {
            return;
        }
        let mut commands = vec![Command::SetLayerLoaded {
            id: layer_id,
            before: layer.loaded,
            after: loaded,
        }];
        // Loading always brings a layer in visible, whatever its eye said
        // before it was unloaded.
        if loaded && layer.hidden {
            commands.push(Command::SetLayerHidden {
                id: layer_id,
                before: true,
                after: false,
            });
        }
        // Shown, it drops its collection's remembered set in the same step.
        if shown {
            commands.extend(self.forget_folder_commands(MemberTarget::Layer(layer_id)));
        }
        if let Some(command) = Command::step(commands) {
            self.execute_edit(command);
        }
    }

    /// The explorer's eye on a layer: hiding leaves it loaded, and showing
    /// one that is unloaded loads it.
    pub(crate) fn set_layer_visible(&mut self, layer_id: LayerId, visible: bool) {
        self.activate_project_for_layer(layer_id);
        let Some(layer) = self.workspace.active_document().and_then(|document| document.layer(layer_id)) else {
            return;
        };
        if visible && !layer.loaded {
            self.set_layer_loaded(layer_id, true);
            return;
        }
        if !layer.loaded || layer.hidden == !visible {
            return;
        }
        let before = layer.hidden;
        let mut commands = vec![Command::SetLayerHidden {
            id: layer_id,
            before,
            after: !visible,
        }];
        // Shown, it drops its collection's remembered set in the same step.
        if visible {
            commands.extend(self.forget_folder_commands(MemberTarget::Layer(layer_id)));
        }
        if let Some(command) = Command::step(commands) {
            self.execute_edit(command);
        }
        self.invalidate_geometry();
    }

    pub(crate) fn select_all_objects_in_layer(&mut self, layer_id: LayerId) {
        let Some(project) = self.workspace.active_project() else {
            return;
        };
        // A locked layer's objects stay out of the selection: see `handles_for_rows`.
        let Some(layer) = project
            .project
            .document
            .layer(layer_id)
            .filter(|layer| layer.is_visible() && !self.editor.locked_layers.contains(&layer_id))
        else {
            return;
        };
        let name = layer.name.clone();
        let handles: Vec<SceneEntityId> = project
            .project
            .document
            .objects()
            .iter()
            .filter(|object| object.layer() == layer_id)
            .map(|object| SceneEntityId::Object(object.id()))
            .collect();

        self.editor.selected_handles = handles.into_iter().collect();
        self.editor.tri_selected_object_ids.clear();
        self.editor.tri_selected_layer_ids.clear();
        self.editor.canvas_context_menu_open = false;
        let count = self.editor.selected_handles.len();
        userspace_log!("{}", tr!("cmd-layer-selected-count-object-s-layer", count = count.to_string(), name = name));
        self.invalidate_geometry();
        self.invalidate_overlay();
    }

    /// Unload a layer from the scene while retaining its project membership.
    pub(crate) fn unload_layer(&mut self, layer_id: LayerId) {
        self.set_layer_loaded(layer_id, false);
    }

    /// Lock or unlock every object on a layer against selection and editing.
    ///
    /// The lock is held per layer; `invalidate_geometry` expands it onto the
    /// individual object handles that picking and snapping test.
    pub(crate) fn toggle_layer_locked(&mut self, layer_id: LayerId) {
        self.activate_project_for_layer(layer_id);
        let name = self
            .workspace
            .active_project()
            .and_then(|project| project.project.document.layer(layer_id))
            .map(|layer| layer.name.clone());
        let Some(name) = name else {
            return;
        };
        let locked = !self.editor.locked_layers.remove(&layer_id);
        if locked {
            self.editor.locked_layers.insert(layer_id);
            // A locked layer cannot be the drawing target, and nothing on it
            // may stay selected.
            if self.editor.active_layer == Some(layer_id) {
                self.editor.active_layer = None;
            }
        }
        let state = if locked { tr!("cmd-layer-locked") } else { tr!("cmd-layer-unlocked") };
        userspace_log!("{}", tr!("cmd-layer-state-layer-name", state = state.to_string(), name = name.to_string()));
        self.invalidate_geometry();
    }
}
