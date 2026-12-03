//! Whole-project Open Mining Format import/export commands.

use std::path::PathBuf;

use anyhow::Result;

use crate::{
    app::App,
    i18n::tr,
    model::{
        FolderId, FolderRegistry, LayerId, MemberKind, SectionKind,
        formats::omf::{self, ImportBundle, PayloadSource, ProjectSnapshot},
        prismoid_grid::{LoadedPrismoidGrid, OpenPrismoidGrid, PrismoidGridId},
        project,
        triangulation::{LoadedTriangulation, OpenTriangulation, TriangulationId},
    },
    ui::state::{OmfExportSection, OmfExportSelection},
    userspace_log, userspace_warn,
};

/// Whether installing a decoded OMF re-frames the camera.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewOnOpen {
    /// Opening or switching projects: reset to a plan view fitted to the new
    /// project's content.
    Fit,
    /// Reloading the project already on screen (a revert): keep the camera.
    /// Reverting is native-only, so the browser build never constructs this.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Keep,
}

/// Reconcile colour state restored from an OMF style blob with the dataset it
/// now belongs to: every saved colour is kept, every unnamed code gets a
/// generated one, nothing is marked dirty, and the gap is reported.
pub(super) fn reconcile_restored_drill_color(open: &mut crate::model::drill_hole::OpenDrillHoleDataset) {
    let (kept, dropped) = crate::model::drill_hole::tidy_working_sections(std::mem::take(&mut open.color.working_sections), &open.dataset.fields);
    open.color.working_sections = kept;
    if !dropped.is_empty() {
        let details = dropped
            .iter()
            .map(|section| {
                tr!(
                    "cmd-drill-hole-name-reason",
                    name = section.name.clone().to_string(),
                    reason = section.problem.message().to_string()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        userspace_warn!(
            "{}",
            tr!(
                "cmd-omf-dataset-name-count-working-section",
                name = open.name.clone().to_string(),
                count = dropped.len().to_string(),
                details = details.to_string()
            )
        );
    }
    if open.color.by_working_section
        && let Some(field) = open.color.active_field.as_deref()
        && !open.color.working_sections.iter().any(|section| section.field == field)
    {
        open.color.by_working_section = false;
    }

    let Some(key) = open.color.active_field.clone() else { return };
    let dataset = std::sync::Arc::clone(&open.dataset);
    let Some(field) = dataset.field(&key) else { return };
    let crate::model::drill_hole::DrillFieldKind::Categorical { categories } = &field.kind else {
        return;
    };
    let total = categories.len();
    let saved = categories.iter().filter(|code| open.color.category_color(code).is_some()).count();
    let filled = open.color.reconcile_categories(field);
    if filled > 0 {
        userspace_log!(
            "{}",
            tr!(
                "cmd-omf-field-codes-partly-coloured",
                name = open.name.clone().to_string(),
                field = field.label.clone().to_string(),
                saved = saved.to_string(),
                total = total.to_string()
            )
        );
    }
}

/// How much of the project's folder registry a snapshot carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderScope {
    /// Every folder, including ones nothing is in. The project file *is* the
    /// project: an empty folder is unsaved work and has to survive a save.
    Whole,
    /// Only the folders this snapshot's own layers and items sit in. An
    /// export is a copy, not the project - carrying the whole registry
    /// would write folder lists for sections with nothing in them.
    Referenced,
}

/// Every folder id a snapshot's own content sits in, across every section.
fn referenced_folders(snapshot: &ProjectSnapshot) -> std::collections::HashSet<FolderId> {
    let mut referenced = std::collections::HashSet::new();
    if let Some(design) = &snapshot.designs {
        referenced.extend(design.document.layers().iter().filter_map(|layer| layer.folder));
    }
    referenced.extend(snapshot.triangulations.iter().filter_map(|item| item.state.folder));
    referenced.extend(snapshot.rasters.iter().filter_map(|item| item.state.folder));
    referenced.extend(snapshot.prismoid_grids.iter().filter_map(|item| item.state.folder));
    referenced.extend(snapshot.point_clouds.iter().filter_map(|item| item.state.folder));
    referenced.extend(snapshot.block_models.iter().filter_map(|item| item.state.folder));
    referenced.extend(snapshot.drill_holes.iter().filter_map(|item| item.state.folder));
    referenced
}

/// `folders` less everything `keep` does not name.
/// Ids and order are preserved, so the membership already recorded on the
/// snapshot's layers and items still resolves against the result.
fn retain_folders(folders: &FolderRegistry, keep: &std::collections::HashSet<FolderId>) -> FolderRegistry {
    let mut kept = FolderRegistry::default();
    for section in SectionKind::ALL {
        for folder in folders.folders(section) {
            if keep.contains(&folder.id) {
                let index = kept.folders(section).len();
                kept.insert(section, index, folder.clone());
            }
        }
    }
    kept
}

/// The design half of an export snapshot: the whole project when every layer
/// is ticked, otherwise a copy with the unticked layers dropped - and nothing
/// at all when that leaves no layers to write.
fn selected_designs(project: &project::ProjectFile, selection: &OmfExportSection<LayerId>) -> Option<project::ProjectFile> {
    let mut design = project.clone();
    // Referenced layers are shown beside the project's own but are never
    // written with it: their file is the one that holds them.
    let referenced = design
        .document
        .layers()
        .iter()
        .filter(|layer| layer.reference.is_some())
        .map(|layer| layer.id)
        .collect::<Vec<_>>();
    for layer in referenced {
        design.document.delete_layer(layer);
    }
    if selection.all {
        return Some(design);
    }
    // The encoder walks the document layer by layer and only ever looks at
    // objects whose layer it is writing, so dropping an unticked layer leaves
    // its objects unreachable rather than orphaned in the file.
    let dropped = design
        .document
        .layers()
        .iter()
        .map(|layer| layer.id)
        .filter(|id| !selection.includes(*id))
        .collect::<Vec<_>>();
    for layer in dropped {
        design.document.delete_layer(layer);
    }
    (!design.document.layers().is_empty()).then_some(design)
}

impl<'a> App<'a> {
    /// Everything open, for the saves that write the project file itself.
    pub(crate) fn omf_save_snapshot(&mut self) -> Result<ProjectSnapshot> {
        self.project_snapshot(&OmfExportSelection::default(), FolderScope::Whole)
    }

    pub(crate) fn omf_export_snapshot(&mut self, selection: &OmfExportSelection) -> Result<ProjectSnapshot> {
        self.project_snapshot(selection, FolderScope::Referenced)
    }

    fn project_snapshot(&mut self, selection: &OmfExportSelection, scope: FolderScope) -> Result<ProjectSnapshot> {
        if self.has_pending_move_delta() {
            self.commit_pending_move();
        }
        for project_index in 0..self.workspace.projects.len() {
            self.ensure_project_has_no_pending_text_edit(project_index)?;
        }
        let name = self
            .workspace
            .active_project()
            .map(|project| project.project.metadata.name.trim_end_matches(".omf").to_owned())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| tr!("common-incline-design-project"));
        let designs = self.workspace.active_project().and_then(|project| selected_designs(&project.project, &selection.designs));
        let mut snapshot = ProjectSnapshot {
            name,
            folders: self.workspace.active_project().map(|project| project.project.folders.clone()).unwrap_or_default(),
            designs,
            triangulations: self
                .triangulations
                .iter()
                .filter(|item| item.state.is_working() && selection.triangulations.includes(item.id))
                .cloned()
                .collect(),
            block_models: self
                .block_models
                .iter()
                .filter(|item| item.state.is_working() && selection.block_models.includes(item.id))
                .cloned()
                .collect(),
            drill_holes: self
                .drill_holes
                .iter()
                .filter(|item| item.state.is_working() && selection.drill_holes.includes(item.id))
                .cloned()
                .collect(),
            point_clouds: self
                .point_clouds
                .iter()
                .filter(|item| item.state.is_working() && selection.point_clouds.includes(item.id))
                .cloned()
                .collect(),
            rasters: self
                .raster_textures
                .iter()
                .filter(|item| item.state.is_working() && selection.rasters.includes(item.id))
                .cloned()
                .collect(),
            prismoid_grids: self
                .prismoid_grids
                .iter()
                .filter(|item| item.state.is_working() && selection.prismoid_grids.includes(item.id))
                .cloned()
                .collect(),
            optimization: None,
            reference_links: Vec::new(),
        };
        // Links to referenced items are saved by name, not by this session's
        // ids: see `ReferenceLink`.
        self.capture_reference_links();
        self.detach_reference_links(&mut snapshot);
        if scope == FolderScope::Whole
            && let Some(project) = self.workspace.active_project()
        {
            snapshot.reference_links = project.project.reference_links.clone();
        }
        if scope == FolderScope::Whole
            && let Some(project) = self.workspace.active_project()
            && !project.project.optimization.scenarios.is_empty()
        {
            snapshot.optimization = Some(project.project.optimization.clone());
        }
        if scope == FolderScope::Referenced {
            let referenced = referenced_folders(&snapshot);
            snapshot.folders = retain_folders(&snapshot.folders, &referenced);
        }
        // By item count, not `is_empty`: a save's snapshot always carries the
        // project's folder list, so an export with nothing ticked would
        // otherwise slip past this guard.
        if snapshot.item_count() == 0 {
            anyhow::bail!(tr!("cmd-omf-there-no-open-incline-design"));
        }
        Ok(snapshot)
    }

    /// Install a decoded OMF as the single native project. Unlike OMF merge,
    /// this establishes the file as the clean persistence baseline and
    /// replaces every item owned by the previous project.
    pub(crate) fn apply_opened_omf_bundle(&mut self, path: Option<PathBuf>, source_name: String, bundle: ImportBundle, view: ViewOnOpen) {
        // A view left pointing into the outgoing project frames nothing in the
        // incoming one, which shares no coordinates with it. Reverting is the
        // exception: it reloads the project already on screen, so the camera
        // stays where the user put it - unless there was nothing to look at.
        let should_fit = view == ViewOnOpen::Fit || !self.scene_has_renderables();
        let lossy_save_warnings = bundle.warnings.clone();
        for warning in &lossy_save_warnings {
            userspace_warn!(
                "{}",
                tr!(
                    "cmd-omf-source-name-warning",
                    source_name = source_name.clone().to_string(),
                    warning = warning.clone().to_string()
                )
            );
        }
        let ImportBundle {
            project_name,
            coordinate_reference_system,
            units,
            origin: _,
            designs,
            triangulations,
            block_models,
            drill_holes,
            point_clouds,
            rasters,
            prismoid_grids,
            warnings: _,
            folders,
            modelling,
            optimization,
            reference_links,
            omf1_version,
        } = bundle;

        let mut design = project::new_empty(path.clone());
        design.optimization = optimization.unwrap_or_default();
        design.reference_links = reference_links;
        if !project_name.trim().is_empty() {
            design.metadata.name = project_name.clone();
        }
        design.metadata.coordinate_reference_system = coordinate_reference_system;
        design.metadata.units = units;
        design.metadata.modelling = modelling;
        // Merged once, for every section, before anything is installed:
        // every item below looks its own membership up in this same map.
        let folder_map = project::merge_folders(&mut design.folders, &folders, project::FolderMergeMode::Reuse);
        for imported in &designs {
            design.document.merge_reserve_fields_from(&imported.document);
            design.document.merge_solids_from(&imported.document);
            design.document.merge_schedule_from(&imported.document);
            design.document.merge_haulage_from(&imported.document);
        }
        for imported in designs {
            project::merge_document_preserve_ids(&mut design.document, &imported.document, &folder_map);
        }
        let opened = match path.clone() {
            Some(path) => project::open_project(Some(path), design),
            #[cfg(target_arch = "wasm32")]
            None => project::open_imported_project(source_name.clone(), design),
            #[cfg(not(target_arch = "wasm32"))]
            None => project::open_project(None, design),
        };
        let opened = match opened {
            Ok(opened) => opened,
            Err(error) => {
                userspace_warn!(
                    "{}",
                    tr!(
                        "cmd-omf-could-not-open-project-source",
                        source_name = source_name.clone().to_string(),
                        error = format!("{error:#}")
                    )
                );
                return;
            }
        };
        self.set_active_project(opened);
        if let Some(project) = self.workspace.active_project_mut() {
            project.lossy_save_warnings = lossy_save_warnings;
            project.lossy_save_confirmed = false;
        }
        if let Some(version) = &omf1_version {
            // Incline never writes OMF 1: the project is the file's contents,
            // to be saved to an OMF 2 file of the user's choosing.
            if let Some(project) = self.workspace.active_project_mut() {
                project.read_only = Some(project::ReadOnlyReason::Omf1);
            }
            userspace_log!("{}", tr!("cmd-omf-opened-omf1", source_name = source_name.clone(), version = version.clone()));
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(path) = &path {
                self.lock_opened_project(path);
            }
        }

        self.install_bundle_items(
            BundleIds::Preserve,
            &folder_map,
            rasters,
            triangulations,
            block_models,
            drill_holes,
            point_clouds,
            prismoid_grids,
        );

        // Every membership above came from `folder_map`, so it already
        // resolves in the project's (just-installed) folder registry; no
        // separate heal pass is needed on top of the one `open_project`
        // already ran on the document above. Marking saved last, after every
        // item and its folder are in place, is what keeps a freshly opened
        // project with folders from reading as unsaved work.
        self.mark_all_project_content_saved();

        userspace_log!(
            "{}",
            tr!("cmd-omf-opened-project", project_name = project_name.to_string(), source_name = source_name.to_string())
        );
        self.invalidate_geometry();
        if should_fit {
            self.fit_view_to_extents();
        }
        self.persist_session();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn import_omf_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.spawn_job_reporting_progress(
            tr!("cmd-omf-importing-project"),
            vec![crate::app::jobs::JobKey::Anonymous],
            move |cancel, progress| {
                let total = paths.len().max(1) as f32;
                let mut decoded = Vec::with_capacity(paths.len());
                for (index, path) in paths.into_iter().enumerate() {
                    if cancel.is_cancelled() {
                        anyhow::bail!(crate::app::jobs::Cancelled);
                    }
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("{}.omf", tr!("common-untitled")));
                    let phase = progress.phase(index as f32 / total, (index + 1) as f32 / total);
                    decoded.push((name.clone(), omf::from_path(&name, &path, &phase)?));
                }
                Ok(decoded)
            },
            |app, result| match result {
                Ok(decoded) => app.apply_omf_bundles(decoded),
                Err(error) => userspace_warn!("{}", tr!("cmd-omf-import-failed", error = format!("{error:#}"))),
            },
        );
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn import_web_omf_sources(&mut self) -> Result<()> {
        let files = self.take_web_import_files(crate::ui::state::DataMenu::Omf)?;
        self.spawn_job_reporting_progress(
            tr!("cmd-omf-importing-project"),
            vec![crate::app::jobs::JobKey::Anonymous],
            move |cancel, progress| {
                let total = files.len().max(1) as f32;
                let mut decoded = Vec::with_capacity(files.len());
                for (index, file) in files.into_iter().enumerate() {
                    if cancel.is_cancelled() {
                        anyhow::bail!(crate::app::jobs::Cancelled);
                    }
                    let phase = progress.phase(index as f32 / total, (index + 1) as f32 / total);
                    let name = file.source.name;
                    decoded.push((name.clone(), omf::from_bytes(&name, file.bytes, &phase)?));
                }
                Ok(decoded)
            },
            |app, result| match result {
                Ok(decoded) => app.apply_omf_bundles(decoded),
                Err(error) => userspace_warn!("{}", tr!("cmd-omf-import-failed", error = format!("{error:#}"))),
            },
        );
        Ok(())
    }

    fn apply_omf_bundles(&mut self, bundles: Vec<(String, ImportBundle)>) {
        if self.workspace.active_project().is_none() {
            userspace_warn!("{}", tr!("cmd-omf-create-open-project-before-merging"));
            return;
        }
        let should_fit = !self.scene_has_renderables();
        // Everything every file brings - its collections, layers and items -
        // goes in as one undo step at the end.
        let before = self.project_members();
        let mut imported_items = 0usize;
        for (source_name, bundle) in bundles {
            let count = bundle.item_count();
            if count == 0 {
                userspace_warn!("{}", tr!("cmd-omf-project-source-name-contains-no", source_name = source_name.clone().to_string()));
            }
            for warning in &bundle.warnings {
                userspace_warn!(
                    "{}",
                    tr!(
                        "cmd-omf-source-name-warning",
                        source_name = source_name.clone().to_string(),
                        warning = warning.clone().to_string()
                    )
                );
            }
            let ImportBundle {
                project_name,
                coordinate_reference_system,
                units,
                origin,
                designs,
                triangulations,
                block_models,
                drill_holes,
                point_clouds,
                rasters,
                prismoid_grids,
                warnings: _,
                folders,
                // A merge brings data in, not the other project's way of
                // modelling it: the target keeps its own settings.
                modelling: _,
                // A merge brings items, not the source project's scenarios.
                optimization: _,
                reference_links: _,
                omf1_version: _,
            } = bundle;

            // A merge brings content, never the project's settings: the file's
            // coordinate system and units are reported, not adopted.
            if let Some(project) = self.workspace.active_project() {
                let target_crs = project.project.metadata.coordinate_reference_system.trim();
                let source_crs = coordinate_reference_system.trim();
                if target_crs.is_empty() && !source_crs.is_empty() {
                    userspace_log!(
                        "{}",
                        tr!("cmd-omf-crs-not-set", source_name = source_name.clone().to_string(), source_crs = source_crs.to_string())
                    );
                } else if !target_crs.is_empty()
                    && !source_crs.is_empty()
                    && crate::model::crs::CoordinateSystem::parse_stored(target_crs) != crate::model::crs::CoordinateSystem::parse_stored(source_crs)
                {
                    userspace_warn!(
                        "{}",
                        tr!(
                            "cmd-omf-crs-differs",
                            source_name = source_name.clone().to_string(),
                            source_crs = source_crs.to_string(),
                            target_crs = target_crs.to_string()
                        )
                    );
                }
                let target_units = project.project.metadata.units.trim();
                let source_units = units.trim();
                if target_units.is_empty() && !source_units.is_empty() {
                    userspace_log!(
                        "{}",
                        tr!(
                            "cmd-omf-units-not-set",
                            source_name = source_name.clone().to_string(),
                            source_units = source_units.to_string()
                        )
                    );
                } else if !target_units.is_empty() && !source_units.is_empty() && !target_units.eq_ignore_ascii_case(source_units) {
                    userspace_warn!(
                        "{}",
                        tr!(
                            "cmd-omf-source-name-units-source-units",
                            source_name = source_name.clone().to_string(),
                            source_units = source_units.to_string(),
                            target_units = target_units.to_string()
                        )
                    );
                }
            }
            if origin.iter().any(|value| *value != 0.0) {
                userspace_log!(
                    "{}",
                    tr!(
                        "cmd-omf-source-name-applied-project-origin",
                        source_name = source_name.clone().to_string(),
                        origin = format!("{origin:?}")
                    )
                );
            }

            // Merged once, for every section, before any design, layer or
            // item below looks its own membership up in the same map. Unlike
            // opening a whole project, the target registry already has
            // content of its own, so an incoming name is never assumed to be
            // the same folder - each one lands as a new, distinctly-named
            // folder, the same treatment every merge gives a layer or item
            // name collision.
            let folder_map = self
                .workspace
                .active_project_mut()
                .map(|project| project::merge_folders(&mut project.project.folders, &folders, project::FolderMergeMode::Distinct))
                .unwrap_or_default();

            for design in designs {
                if let Some(project) = self.workspace.active_project_mut() {
                    project::merge_document_unique_layers(&mut project.project.document, &design.document, &folder_map);
                }
            }

            self.install_bundle_items(
                BundleIds::Fresh,
                &folder_map,
                rasters,
                triangulations,
                block_models,
                drill_holes,
                point_clouds,
                prismoid_grids,
            );
            imported_items += count;
            userspace_log!(
                "{}",
                tr!(
                    "cmd-omf-imported-project",
                    project_name = project_name.to_string(),
                    source_name = source_name.to_string(),
                    count = count.to_string()
                )
            );
        }

        self.record_additions(&before, Vec::new());
        if imported_items > 0 {
            self.invalidate_geometry();
            if should_fit {
                self.fit_view_to_extents();
            }
            self.persist_session();
        }
    }

    /// Install a bundle's items into the active project, their folders
    /// resolved through `folder_map`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn install_bundle_items(
        &mut self,
        ids: BundleIds,
        folder_map: &std::collections::HashMap<FolderId, FolderId>,
        rasters: Vec<omf::ImportedRaster>,
        triangulations: Vec<omf::ImportedTriangulation>,
        block_models: Vec<omf::ImportedBlockModel>,
        drill_holes: Vec<omf::ImportedDrillHoles>,
        point_clouds: Vec<omf::ImportedPointCloud>,
        prismoid_grids: Vec<omf::ImportedPrismoidGrid>,
    ) {
        let fresh = ids == BundleIds::Fresh;
        let preferred = |id: Option<u64>| if fresh { None } else { id };

        // Rasters first, so triangulation drapes can be remapped from the
        // file's raster ids to the ones installed here.
        let mut raster_id_map = std::collections::HashMap::new();
        for mut imported in rasters {
            let kept_id = (!fresh).then(|| allocate_item_id(imported.preferred_id, &mut self.next_raster_texture_id, self.raster_textures.iter().map(|item| item.id.0)));
            if fresh {
                imported.loaded.name = project::unique_item_name(
                    imported.loaded.name,
                    self.raster_textures.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()),
                );
            }
            let folder = project::merged_folder(folder_map, imported.folder);
            self.add_loaded_raster(imported.loaded);
            if let Some(open) = self.raster_textures.last_mut() {
                if let Some(id) = kept_id {
                    open.id = crate::model::raster::RasterTextureId(id);
                }
                open.state.set_provenance(imported.source_name, imported.source_format);
                open.state = open
                    .state
                    .clone()
                    .with_loaded(imported.is_loaded)
                    .with_deferred(imported.deferred)
                    .with_section(imported.section)
                    .with_folder(folder);
                open.state.payload_source = PayloadSource::for_raster(imported.payload_source, open);
                if let Some(preferred_id) = imported.preferred_id {
                    raster_id_map.insert(preferred_id, open.id);
                }
            }
        }

        for imported in triangulations {
            let raster_texture = imported.raster_texture_id.and_then(|id| raster_id_map.get(&id).copied());
            let folder = project::merged_folder(folder_map, imported.folder);
            let LoadedTriangulation {
                mut name,
                path: _,
                mesh,
                spatial,
                edges,
                surface_face_order,
            } = imported.loaded;
            name = project::unique_item_name(name, self.triangulations.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()));
            let id = TriangulationId(allocate_item_id(
                preferred(imported.preferred_id),
                &mut self.next_triangulation_id,
                self.triangulations.iter().map(|item| item.id.0),
            ));
            self.triangulations.push(OpenTriangulation {
                id,
                state: crate::model::project::ProjectItemState::dirty_with_format(MemberKind::Triangulation, imported.source_name, imported.source_format)
                    .with_loaded(imported.is_loaded)
                    .with_deferred(imported.deferred)
                    .with_section(imported.section)
                    .with_folder(folder),
                name,
                geometry: imported.geometry,
                mesh,
                spatial,
                edges: edges.into(),
                surface_face_order,
                color: imported.color,
                line_color: imported.line_color,
                line_weight: imported.line_weight,
                raster_texture,
                raster_opacity: imported.raster_opacity,
                flitch_style: None,
                cull_back_faces: false,
                always_show_edges: false,
                depth_shade: None,
                pattern_from: None,
                prismoid_grid: None,
                quality: imported.quality,
            });
            if let Some(open) = self.triangulations.last_mut() {
                open.state.payload_source = PayloadSource::for_triangulation(imported.payload_source, open);
            }
            self.touch_active_project_content();
            // Only a surface that is on show can be the one tools act on.
            if imported.is_loaded {
                self.active_triangulation.get_or_insert(id);
            }
        }

        for mut imported in block_models {
            let kept_id = (!fresh).then(|| allocate_item_id(imported.preferred_id, &mut self.next_block_model_id, self.block_models.iter().map(|item| item.id.0)));
            if fresh {
                imported.loaded.name = project::unique_item_name(
                    imported.loaded.name,
                    self.block_models.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()),
                );
            }
            let folder = project::merged_folder(folder_map, imported.folder);
            self.add_loaded_block_model(imported.loaded);
            if let Some(open) = self.block_models.last_mut() {
                if let Some(id) = kept_id {
                    open.id = crate::model::block_model::BlockModelId(id);
                }
                open.state.set_provenance(imported.source_name, imported.source_format);
                open.state = open
                    .state
                    .clone()
                    .with_loaded(imported.is_loaded)
                    .with_deferred(imported.deferred)
                    .with_section(imported.section)
                    .with_folder(folder);
                open.color = imported.color;
                open.slice = imported.slice;
                if !open.state.loaded {
                    open.color_transfers.clear();
                }
                open.color_transfers.extend(imported.color_transfers);
                open.hide_empty_color_values = imported.hide_empty_color_values;
                // The mapping names the file's reserve fields, which only a
                // whole-project open brings along.
                if !fresh {
                    open.reserve_mapping = imported.reserve_mapping;
                    open.included_in_reserves = imported.reserve_included;
                }
            }
        }

        for mut imported in drill_holes {
            let kept_id = (!fresh).then(|| allocate_item_id(imported.preferred_id, &mut self.next_drill_hole_id, self.drill_holes.iter().map(|item| item.id.0)));
            if fresh {
                imported.loaded.name = project::unique_item_name(
                    imported.loaded.name,
                    self.drill_holes.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()),
                );
            }
            let folder = project::merged_folder(folder_map, imported.folder);
            self.add_loaded_drill_holes(imported.loaded);
            if let Some(open) = self.drill_holes.last_mut() {
                if let Some(id) = kept_id {
                    open.id = crate::model::drill_hole::DrillHoleId(id);
                }
                open.state.set_provenance(imported.source_name, imported.source_format);
                open.state = open
                    .state
                    .clone()
                    .with_loaded(imported.is_loaded)
                    .with_deferred(imported.deferred)
                    .with_section(imported.section)
                    .with_folder(folder);
                open.color = imported.color;
                reconcile_restored_drill_color(open);
                open.state.payload_source = PayloadSource::for_drill_holes(imported.payload_source, open);
            }
        }

        for mut imported in point_clouds {
            let kept_id = (!fresh).then(|| allocate_item_id(imported.preferred_id, &mut self.next_point_cloud_id, self.point_clouds.iter().map(|item| item.id.0)));
            if fresh {
                imported.loaded.name = project::unique_item_name(
                    imported.loaded.name,
                    self.point_clouds.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()),
                );
            }
            let folder = project::merged_folder(folder_map, imported.folder);
            self.add_loaded_point_cloud(imported.loaded, imported.is_loaded, imported.color, imported.point_size);
            if let Some(open) = self.point_clouds.last_mut() {
                if let Some(id) = kept_id {
                    open.id = crate::model::point_cloud::PointCloudId(id);
                }
                open.state = open.state.clone().with_deferred(imported.deferred).with_section(imported.section).with_folder(folder);
                open.state.set_provenance(imported.source_name, imported.source_format);
                open.state.payload_source = PayloadSource::for_point_cloud(imported.payload_source, open);
            }
        }

        for imported in prismoid_grids {
            let id = allocate_item_id(
                preferred(imported.preferred_id),
                &mut self.next_prismoid_grid_id,
                self.prismoid_grids.iter().map(|item| item.id.0),
            );
            let folder = project::merged_folder(folder_map, imported.folder);
            let LoadedPrismoidGrid {
                name,
                color,
                grid,
                summary,
                color_by,
                stratum,
                built_from,
                shaded,
            } = imported.loaded;
            let name = project::unique_item_name(name, self.prismoid_grids.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()));
            self.prismoid_grids.push(OpenPrismoidGrid {
                id: PrismoidGridId(id),
                state: crate::model::project::ProjectItemState::dirty_with_format(MemberKind::PrismoidGrid, imported.source_name, imported.source_format)
                    .with_loaded(imported.is_loaded)
                    .with_section(imported.section)
                    .with_folder(folder),
                name,
                color,
                grid,
                summary,
                color_by,
                stratum,
                built_from,
                shaded,
            });
        }
    }

    pub(crate) fn choose_export_omf(&mut self, selection: &OmfExportSelection) -> Result<()> {
        let snapshot = self.omf_export_snapshot(selection)?;
        let default_name = format!("{}.omf", safe_stem(&snapshot.name));
        #[cfg(target_arch = "wasm32")]
        {
            self.spawn_job_reporting_progress(
                tr!("cmd-omf-encoding-project"),
                vec![crate::app::jobs::JobKey::Anonymous],
                move |cancel, progress| {
                    if cancel.is_cancelled() {
                        anyhow::bail!(crate::app::jobs::Cancelled);
                    }
                    omf::to_bytes(snapshot, omf::Compression::Archive, &progress.phase(0.0, 1.0))
                },
                move |_app, result| match result {
                    Ok(bytes) => Self::trigger_browser_download(default_name, bytes, "application/octet-stream", crate::i18n::tr!("err-file-desc-project")),
                    Err(error) => userspace_warn!("{}", tr!("cmd-omf-export-failed", error = format!("{error:#}"))),
                },
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_file_dialog(async move {
            let path = rfd::AsyncFileDialog::new()
                .add_filter("Open Mining Format", &["omf"])
                .set_file_name(default_name)
                .save_file()
                .await?
                .path()
                .to_owned();
            Some(super::file::FileDialogAction::ExportOmf {
                snapshot: Box::new(snapshot),
                path,
            })
        });
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn export_omf_snapshot(&mut self, snapshot: ProjectSnapshot, mut path: PathBuf) {
        if path.extension().is_none() {
            path.set_extension("omf");
        }
        let display_path = path.clone();
        self.spawn_job_reporting_progress(
            tr!(
                "cmd-file-exporting-name",
                name = (display_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("{}.omf", tr!("common-untitled"))))
                .to_string()
            ),
            vec![crate::app::jobs::JobKey::Anonymous],
            move |cancel, progress| {
                if cancel.is_cancelled() {
                    anyhow::bail!(crate::app::jobs::Cancelled);
                }
                omf::write_path(snapshot, &path, &progress.phase(0.0, 1.0))
            },
            move |_app, result| match result {
                Ok(()) => userspace_log!("{}", tr!("cmd-omf-exported-project-path", path = display_path.display().to_string())),
                Err(error) => userspace_warn!("{}", tr!("cmd-omf-export-failed", error = format!("{error:#}"))),
            },
        );
    }
}

/// How items installed from an OMF bundle are identified.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BundleIds {
    /// Opening a project: items keep the ids the file gave them wherever
    /// those are free, so saved references between them still resolve.
    Preserve,
    /// Merging into a project: every item gets a fresh id and a name distinct
    /// from what is already open.
    Fresh,
}

fn allocate_item_id(preferred: Option<u64>, next: &mut u64, used: impl Iterator<Item = u64>) -> u64 {
    let used = used.collect::<std::collections::HashSet<_>>();
    if let Some(preferred) = preferred.filter(|id| !used.contains(id)) {
        *next = (*next).max(preferred.saturating_add(1));
        return preferred;
    }
    while used.contains(next) {
        *next = next.saturating_add(1);
    }
    let id = *next;
    *next = next.saturating_add(1);
    id
}

fn safe_stem(name: &str) -> String {
    let value = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let value = value.trim_matches('_');
    if value.is_empty() { "incline_design_project".to_owned() } else { value.to_owned() }
}
