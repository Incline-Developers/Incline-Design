use anyhow::{Context, Result};

use crate::{
    app::App,
    i18n::tr,
    model::{
        Command, ItemRef, ItemStyle, MemberKind, OpenItem, SceneEntityId,
        drill_hole::{
            BoundaryMove, BoundarySide, CorrectionNote, DrillColorPreset, DrillColorState, DrillColorStop, DrillFieldKind, DrillHole, DrillHoleDataset, DrillHoleId, DrillHoleRef,
            DrillHoleSource, DrillHoleStyle, DrillValue, IntervalDelete, IntervalInsert, LoadedDrillHoleDataset, MAX_DRILL_COLOR_STOPS, MIN_DRILL_COLOR_STOPS,
            OpenDrillHoleDataset, OrientationSource, RenameScope, ShiftDirection, TraceStation, WIDE_CATEGORY_FIELD_HINT, clamp_disc_diameter, clamp_string_pixel_width,
            name_is_code_message,
        },
        formats::{csv_drill_hole, csv_geophysics::StreamControl},
    },
    userspace_log, userspace_warn,
};

#[cfg(target_arch = "wasm32")]
fn remap_browser_source_path(source: &mut DrillHoleSource, path: std::path::PathBuf) {
    match source {
        DrillHoleSource::LegacyDhd { path: source_path } => *source_path = path,
        DrillHoleSource::Csv { browser_path, .. } => *browser_path = Some(path),
        DrillHoleSource::Omf { path: source_path, .. } => *source_path = path,
    }
}

/// A parsed bundle on its way to the App: the dataset, with any geophysics
/// readings it carried, and its imported strat.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type LoadedBundle = (LoadedDrillHoleDataset, Option<super::strat_check::ImportedStrat>);

/// The key a bundle load runs under: one bundle for one project always gives
/// the same key, so a second import of it is refused while the first runs,
/// and a load that outlives its project is discarded.
pub(crate) fn drill_hole_load_key(source: &DrillHoleSource, runtime_id: u32) -> crate::app::jobs::JobKey {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    crate::app::jobs::JobKey::DrillHoleLoad {
        source: hasher.finish(),
        runtime_id,
    }
}

/// A load's result on the UI thread. The busy state lasts until the new
/// holes are uploaded to the GPU.
#[cfg(not(target_arch = "wasm32"))]
fn apply_loaded_bundle(app: &mut App, result: Result<LoadedBundle>) {
    match result {
        Ok(bundle) => {
            let should_fit = !app.scene_has_renderables();
            app.add_loaded_bundle(bundle);
            if should_fit {
                app.fit_view_to_extents();
            }
            app.job_needs_gpu_upload();
        }
        Err(error) => userspace_warn!("{}", tr!("cmd-drill-hole-failed-load-drillholes-error", error = format!("{error:#}"))),
    }
}

/// A pattern's planned holes as a new set: vertical from each collar to
/// `depth`, all at the design `diameter`, drawn at that true diameter.
fn planned_dataset(id: DrillHoleId, name: String, collars: Vec<glam::DVec3>, depth: f64, diameter: f64) -> OpenDrillHoleDataset {
    let width = collars.len().to_string().len().max(3);
    let holes = collars
        .into_iter()
        .enumerate()
        .map(|(index, collar)| DrillHole {
            dhid: format!("H{:0width$}", index + 1, width = width),
            collar,
            diameter: Some(diameter),
            trace: vec![
                TraceStation { depth: 0.0, position: collar },
                TraceStation {
                    depth,
                    position: collar - glam::DVec3::Z * depth,
                },
            ],
            render_ranges: Vec::new(),
            intervals: Vec::new(),
            orientation_source: OrientationSource::Assumed,
            total_depth: None,
        })
        .collect();
    OpenDrillHoleDataset {
        id,
        state: crate::model::project::ProjectItemState::dirty(MemberKind::DrillHole, None),
        name,
        dataset: std::sync::Arc::new(DrillHoleDataset::new(holes)),
        color: DrillColorState::for_planned_holes(),
    }
}

impl<'a> App<'a> {
    /// Turn the pattern menu's exact preview into a normal project-owned
    /// drillhole dataset. Generated patterns need no reload source: project
    /// saves already embed every collar and trace in OMF.
    pub(crate) fn create_drill_pattern(&mut self, name: String, collars: Vec<glam::DVec3>, depth: f64, diameter: f64) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("{}", tr!("cmd-drill-hole-enter-name-drill-pattern"));
        }
        if !depth.is_finite() || depth <= 0.0 {
            anyhow::bail!("{}", tr!("cmd-drill-hole-depth-must-be-positive"));
        }
        if !diameter.is_finite() || diameter <= 0.0 {
            anyhow::bail!("{}", tr!("cmd-drill-hole-diameter-must-be-positive"));
        }
        if collars.is_empty() {
            anyhow::bail!("{}", tr!("cmd-drill-hole-pattern-contains-no-holes"));
        }
        if collars.len() > crate::model::drill_hole::MAX_PATTERN_HOLES || collars.iter().any(|collar| !collar.is_finite()) {
            anyhow::bail!("{}", tr!("cmd-drill-hole-drill-pattern-too-large-contains"));
        }

        let id = DrillHoleId(self.next_drill_hole_id);
        self.next_drill_hole_id += 1;
        let name = crate::model::project::unique_item_name(
            name.to_owned(),
            self.drill_holes.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()),
        );
        let item = planned_dataset(id, name, collars, depth, diameter);
        self.execute_edit(Command::AddItem {
            item: ItemRef::DrillHole(id),
            index: self.drill_holes.len(),
            added: Some(OpenItem::DrillHole(Box::new(item))),
        });
        self.editor.active_drill_hole = Some(id);
        self.editor.close_drill_pattern();
        Ok(())
    }

    /// Reads a browser bundle's files whole on the page thread, geophysics
    /// files with the tables, then hands the bytes back through
    /// [`AppEvent::DrillHoleTablesRead`] to continue on the job queue in
    /// [`Self::continue_web_drill_hole_import`].
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn import_web_drill_hole_source(&mut self, mut source: DrillHoleSource) -> Result<()> {
        // An ignored file leaves the bundle here, and its picked file with it
        // below: the two lists pair by position.
        let ignored = match &mut source {
            DrillHoleSource::Csv { files, .. } => {
                let ignored = files.iter().map(|file| file.role == csv_drill_hole::CsvDrillFileRole::Ignore).collect::<Vec<_>>();
                files.retain(|file| file.role != csv_drill_hole::CsvDrillFileRole::Ignore);
                ignored
            }
            _ => Vec::new(),
        };
        let key = match self.drill_hole_load(&source) {
            Ok(Some(key)) => key,
            refused => {
                self.clear_browser_import_selection(crate::ui::state::DataMenu::CsvDrillHole);
                return refused.map(|_| ());
            }
        };
        let DrillHoleSource::Csv { files: mappings, .. } = &source else {
            self.clear_browser_import_selection(crate::ui::state::DataMenu::CsvDrillHole);
            anyhow::bail!("{}", tr!("cmd-drill-hole-only-mapped-csv-bundles-imported"));
        };
        let picked = self.take_web_import_picked_files();
        if picked.len() != ignored.len() {
            self.clear_browser_import_selection(crate::ui::state::DataMenu::CsvDrillHole);
            anyhow::bail!("{}", tr!("cmd-drill-hole-choose-drillhole-source-files-again"));
        }
        let picked = picked.into_iter().zip(ignored).filter_map(|(file, ignored)| (!ignored).then_some(file));
        let table_files = mappings.iter().cloned().zip(picked).collect::<Vec<_>>();
        self.clear_browser_import_selection(crate::ui::state::DataMenu::CsvDrillHole);
        let display_path = crate::app::browser_source_filename(&source.display_name());
        remap_browser_source_path(&mut source, display_path);
        let proxy = self.web_event_loop_proxy.clone().with_context(|| tr!("err-drill-browser-loop-unavailable"))?;
        let (ticket, _progress) = self.begin_reported_task(tr!("cmd-drill-hole-reading-name", name = source.display_name().to_string()));
        let workspace = self.workspace_generation;
        wasm_bindgen_futures::spawn_local(async move {
            // Tables first: one that cannot be read fails the import. A
            // geophysics file that cannot be read is left out, with the
            // bundle's other files going ahead.
            let (geophysics_files, table_files): (Vec<_>, Vec<_>) = table_files
                .into_iter()
                .partition(|(mapping, _)| mapping.role == csv_drill_hole::CsvDrillFileRole::Geophysics);
            let mut tables = Vec::with_capacity(table_files.len() + geophysics_files.len());
            let mut failed = None;
            for (mapping, file) in table_files {
                match crate::model::input::read_browser_file(file).await {
                    Ok(input) => tables.push((mapping, input)),
                    Err(error) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            let mut left_out = Vec::new();
            if failed.is_none() {
                for (mapping, file) in geophysics_files {
                    let name = file.name();
                    match crate::model::input::read_browser_file(file).await {
                        Ok(input) => tables.push((mapping, input)),
                        Err(error) => left_out.push((name, error)),
                    }
                }
            }
            // The bundle keeps only the files that were read, in step with
            // the bytes handed on.
            if let DrillHoleSource::Csv { files, .. } = &mut source {
                files.retain(|file| tables.iter().any(|(mapping, _)| mapping.path == file.path));
            }
            let result = if let Some(error) = failed { Err(error) } else { Ok(tables) };
            let _ = proxy.send_event(crate::app::AppEvent::DrillHoleTablesRead {
                key,
                source,
                ticket,
                workspace,
                result,
                left_out,
            });
        });
        Ok(())
    }

    /// Continues a browser bundle import once its table files are read:
    /// parses them on the job queue and adds the dataset, which carries any
    /// geophysics readings the bundle held.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn continue_web_drill_hole_import(
        &mut self,
        key: crate::app::jobs::JobKey,
        source: DrillHoleSource,
        result: std::result::Result<Vec<(csv_drill_hole::CsvDrillFileMapping, crate::model::input::InputFile)>, String>,
        left_out: Vec<(String, String)>,
    ) {
        for (file, error) in left_out {
            userspace_warn!("{}", tr!("common-file-was-left-out-downhole", file = file, error = error));
        }
        let tables = match result {
            Ok(tables) => tables,
            Err(error) => {
                userspace_warn!("{}", tr!("cmd-drill-hole-failed-load-drillholes-error", error = error.to_string()));
                return;
            }
        };
        // Only a CSV bundle gets this far: the import refuses any other.
        let DrillHoleSource::Csv { files: mappings, .. } = &source else { return };
        let mappings = mappings.clone();
        let label = tr!("cmd-block-model-loading-name", name = source.display_name().to_string());
        let compute = move |cancel: &crate::app::jobs::CancelFlag,
                            progress: &crate::model::progress::Progress|
              -> Result<(LoadedDrillHoleDataset, Option<super::strat_check::ImportedStrat>)> {
            let control = StreamControl {
                progress: &|fraction| progress.set_fraction(fraction),
                cancelled: &|| cancel.is_cancelled(),
            };
            let dataset = csv_drill_hole::parse_bundle_tables(&mappings, tables.iter().map(|(mapping, table)| (mapping, table.bytes.as_slice())), control)?;
            // The table bytes go before the apply step.
            drop(tables);
            // Worked out here, off the UI thread, and written on the set
            // only by this import: opening a project never fills a column.
            let strat = super::strat_check::imported_strat(&dataset);
            let loaded = LoadedDrillHoleDataset {
                name: source.display_name(),
                source,
                dataset: std::sync::Arc::new(dataset),
            };
            Ok((loaded, strat))
        };
        let apply = move |app: &mut App, result: Result<(LoadedDrillHoleDataset, Option<super::strat_check::ImportedStrat>)>| match result {
            Ok((loaded, strat)) => {
                let should_fit = !app.scene_has_renderables();
                let id = app.add_as_one_step(|app| app.add_loaded_drill_holes(loaded));
                if should_fit {
                    app.fit_view_to_extents();
                }
                app.fill_imported_strat(id, strat);
                app.job_needs_gpu_upload();
            }
            Err(error) => userspace_warn!("{}", tr!("cmd-drill-hole-failed-load-drillholes-error", error = format!("{error:#}"))),
        };
        self.spawn_job_reporting_progress(label, vec![key], compute, apply);
    }

    /// The key a load of `source` runs under, or `None` when the same bundle
    /// is already loading for this project.
    fn drill_hole_load(&self, source: &DrillHoleSource) -> Result<Option<crate::app::jobs::JobKey>> {
        let runtime_id = self
            .workspace
            .active_project()
            .map(|project| project.runtime_id)
            .with_context(|| tr!("err-drill-open-project-first"))?;
        let key = drill_hole_load_key(source, runtime_id);
        if self.job_pending(&key) {
            userspace_log!("{}", tr!("cmd-drill-hole-name-already-loading", name = source.display_name().to_string()));
            return Ok(None);
        }
        Ok(Some(key))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn import_drill_hole_source(&mut self, mut source: DrillHoleSource) -> Result<()> {
        // An ignored file is listed in the dialog, never kept in the bundle.
        if let DrillHoleSource::Csv { files, .. } = &mut source {
            files.retain(|file| file.role != csv_drill_hole::CsvDrillFileRole::Ignore);
        }
        match &source {
            DrillHoleSource::LegacyDhd { .. } => anyhow::bail!(tr!("err-drill-dhd-unsupported")),
            DrillHoleSource::Csv { files, .. } if files.iter().any(|file| !file.path.is_file()) => anyhow::bail!(tr!("err-drill-csv-sources-missing")),
            _ => {}
        }
        self.open_drill_hole_source(source)
    }

    /// Parsed on the job queue, which cancels it when the project closes.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_drill_hole_source(&mut self, source: DrillHoleSource) -> Result<()> {
        let Some(key) = self.drill_hole_load(&source)? else {
            return Ok(());
        };
        let name = source.display_name();
        let label = tr!("cmd-block-model-loading-name", name = name.clone().to_string());
        let compute = move |cancel: &crate::app::jobs::CancelFlag, progress: &crate::model::progress::Progress| -> Result<LoadedBundle> {
            let control = StreamControl {
                progress: &|fraction| progress.set_fraction(fraction),
                cancelled: &|| cancel.is_cancelled(),
            };
            let parsed = match &source {
                DrillHoleSource::LegacyDhd { .. } => anyhow::bail!(tr!("err-drill-dhd-unsupported")),
                DrillHoleSource::Csv { files, .. } => csv_drill_hole::parse_paths(files, control).with_context(|| tr!("err-drill-csv-bundle-parse-failed"))?,
                DrillHoleSource::Omf { .. } => anyhow::bail!(tr!("err-drill-omf-via-importer")),
            };
            // Worked out here, off the UI thread, and written on the set
            // only by this import: opening a project never fills a column.
            let strat = super::strat_check::imported_strat(&parsed);
            progress.set_fraction(1.0);
            let loaded = LoadedDrillHoleDataset {
                name,
                source,
                dataset: std::sync::Arc::new(parsed),
            };
            Ok((loaded, strat))
        };
        self.spawn_job_reporting_progress(label, vec![key], compute, apply_loaded_bundle);
        Ok(())
    }

    /// A CSV bundle's dataset, its geophysics readings already on it.
    #[cfg(not(target_arch = "wasm32"))]
    fn add_loaded_bundle(&mut self, (loaded, strat): LoadedBundle) {
        let id = self.add_as_one_step(|app| app.add_loaded_drill_holes(loaded));
        self.fill_imported_strat(id, strat);
    }

    /// Add a loaded dataset under a fresh id, which is returned.
    pub(super) fn add_loaded_drill_holes(&mut self, loaded: LoadedDrillHoleDataset) -> DrillHoleId {
        let id = DrillHoleId(self.next_drill_hole_id);
        self.next_drill_hole_id += 1;
        let name = crate::model::project::unique_item_name(loaded.name, self.drill_holes.iter().filter(|item| item.state.is_working()).map(|item| item.name.as_str()));
        userspace_log!(
            "{}",
            tr!(
                "cmd-drill-hole-loaded-drillhole-dataset-name-holes",
                name = name.clone().to_string(),
                holes = loaded.dataset.holes.len().to_string(),
                fields = loaded.dataset.fields.len().to_string()
            )
        );
        // More distinct strings than any dictionary holds is usually free text:
        // name the class and its extent, repair nothing.
        for field in &loaded.dataset.fields {
            if let DrillFieldKind::Categorical { categories } = &field.kind
                && categories.len() > WIDE_CATEGORY_FIELD_HINT
            {
                userspace_warn!(
                    "{}",
                    tr!(
                        "cmd-drill-hole-drillhole-field-label-has-count",
                        label = field.label.clone().to_string(),
                        count = categories.len().to_string()
                    )
                );
            }
        }
        self.drill_holes.push(OpenDrillHoleDataset {
            id,
            state: crate::model::project::ProjectItemState::dirty(MemberKind::DrillHole, Some(loaded.source.display_name())),
            name,
            dataset: loaded.dataset,
            color: DrillColorState::for_logged_holes(),
        });
        self.touch_active_project_content();
        self.persist_session();
        self.invalidate_topology_bounds_and_redraw();
        id
    }

    /// Record a change to one dataset's colour state as an undo step.
    fn set_drill_hole_color(&mut self, id: DrillHoleId, change: impl FnOnce(&OpenDrillHoleDataset, &mut DrillColorState)) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id) else {
            return;
        };
        let mut color = dataset.color.clone();
        change(dataset, &mut color);
        self.set_item_style(
            ItemRef::DrillHole(id),
            ItemStyle::DrillHole {
                loaded: dataset.state.loaded,
                hidden: dataset.state.hidden,
                color,
            },
        );
        self.request_topology_redraw();
    }

    pub(crate) fn set_drill_hole_width(&mut self, id: DrillHoleId, radius_scale: f64, min_pixel_diameter: f32) {
        // `clamp` passes NaN through, and a NaN radius renders nothing.
        let scale = if radius_scale.is_finite() {
            radius_scale.clamp(*crate::model::drill_hole::RADIUS_SCALE_RANGE.start(), *crate::model::drill_hole::RADIUS_SCALE_RANGE.end())
        } else {
            crate::model::drill_hole::default_radius_scale()
        };
        let floor = if min_pixel_diameter.is_finite() {
            min_pixel_diameter.clamp(
                *crate::model::drill_hole::MIN_PIXEL_DIAMETER_RANGE.start(),
                *crate::model::drill_hole::MIN_PIXEL_DIAMETER_RANGE.end(),
            )
        } else {
            crate::model::drill_hole::MIN_RENDER_PIXEL_DIAMETER
        };
        self.set_drill_hole_color(id, |_, color| {
            color.radius_scale = scale;
            color.min_pixel_diameter = floor;
        });
    }

    pub(crate) fn set_drill_hole_style(&mut self, id: DrillHoleId, style: DrillHoleStyle) {
        self.set_drill_hole_color(id, |_, color| {
            color.hole_style = style;
        });
    }

    pub(crate) fn set_drill_hole_discs(&mut self, id: DrillHoleId, disc_diameter: f64, string_pixel_width: f32) {
        let disc_diameter = clamp_disc_diameter(disc_diameter);
        let string_pixel_width = clamp_string_pixel_width(string_pixel_width);
        self.set_drill_hole_color(id, |_, color| {
            color.disc_diameter = disc_diameter;
            color.string_pixel_width = string_pixel_width;
        });
    }

    pub(crate) fn set_drill_hole_color_field(&mut self, id: DrillHoleId, field: Option<String>) {
        if self
            .drill_holes
            .iter()
            .find(|item| item.id == id)
            .is_none_or(|dataset| field.as_deref().is_some_and(|key| dataset.dataset.field(key).is_none()))
        {
            return;
        }
        self.set_drill_hole_color(id, |dataset, color| {
            color.active_field = field.clone();
            color.by_working_section = false;
            color.preset = DrillColorPreset::Rainbow;
            color.smooth = true;
            color.stops = DrillColorPreset::Rainbow.stops();
            // Switching field fills in what the new field adds and keeps every
            // colour already chosen; the dialog's reset asks for fresh ones.
            if let Some(field) = field.as_deref().and_then(|key| dataset.dataset.field(key)) {
                color.reconcile_categories(field);
            }
        });
    }

    pub(crate) fn set_drill_hole_color_preset(&mut self, id: DrillHoleId, preset: DrillColorPreset) {
        self.set_drill_hole_color(id, |_, color| {
            color.preset = preset;
            color.smooth = preset.smooth();
            color.stops = preset.stops();
        });
    }

    pub(crate) fn set_drill_hole_color_stops(&mut self, id: DrillHoleId, mut stops: Vec<DrillColorStop>) {
        stops.retain(|stop| stop.t.is_finite() && stop.color.iter().all(|value| value.is_finite()));
        stops.sort_by(|a, b| a.t.total_cmp(&b.t));
        for stop in &mut stops {
            stop.t = stop.t.clamp(0.0, 1.0);
        }
        if (MIN_DRILL_COLOR_STOPS..=MAX_DRILL_COLOR_STOPS).contains(&stops.len()) {
            self.set_drill_hole_color(id, |_, color| color.stops = stops);
        }
    }

    pub(crate) fn set_drill_hole_category_colors(&mut self, id: DrillHoleId, categories: Vec<crate::model::drill_hole::DrillCategoryColor>) {
        // No cap on categories. A non-finite component is dropped, as a ramp
        // stop's is, so no NaN reaches the shader.
        let categories = categories.into_iter().filter(|category| category.color.iter().all(|value| value.is_finite())).collect();
        self.set_drill_hole_color(id, |_, color| color.set_categories(categories));
    }

    /// Rename a seam in one hole or the whole set, proposing one value
    /// correction per interval renamed as a single undo step, with the seam's
    /// colour carried to its new name. The records carry no author yet: the
    /// project holds no current author to name.
    pub(crate) fn rename_seam(&mut self, id: DrillHoleId, field: String, from: String, to: String, scope: RenameScope, reason: String) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id && item.state.loaded) else {
            return;
        };
        if let Some(section) = crate::model::drill_hole::section_named_apart(&dataset.color.working_sections, &field, &to) {
            let message = name_is_code_message(section, &to);
            match scope {
                RenameScope::Horizon { hole, .. } => {
                    let Some(dhid) = dataset.dataset.holes.get(hole).map(|drilled| drilled.dhid.clone()) else {
                        userspace_warn!("{}", message);
                        return;
                    };
                    userspace_warn!("{}", tr!("cmd-drill-hole-name-reason", name = dhid, reason = message));
                }
                RenameScope::Set => userspace_warn!("{}", message),
            }
            return;
        }
        let note = CorrectionNote::now(reason);
        let (targets, records): (Vec<_>, Vec<_>) = dataset.dataset.rename_corrections(&field, &from, &to, scope, &note).into_iter().unzip();
        if records.is_empty() {
            userspace_warn!("{}", tr!("cmd-drill-hole-no-interval-holds-seam", name = from));
            return;
        }
        let count = records.len();
        // An interval left out of the rename, in another hole or missing a
        // depth, still holds the old name.
        let old = DrillValue::Category(from.clone());
        let held = dataset
            .dataset
            .holes
            .iter()
            .flat_map(|hole| &hole.intervals)
            .filter(|interval| interval.values.get(&field) == Some(&old))
            .count();
        let sections = crate::model::drill_hole::sections_after_rename(&dataset.color.working_sections, &field, &from, &to, held > count);
        let mut commands = vec![Command::CorrectIntervals { dataset: id, targets, records }];
        commands.extend(self.item_style_command(ItemRef::DrillHole(id), |style| match style {
            ItemStyle::DrillHole { loaded, hidden, mut color } => {
                color.carry_category_color(&field, &from, &to);
                color.working_sections = sections;
                ItemStyle::DrillHole { loaded, hidden, color }
            }
            other => other,
        }));
        self.execute_edit(Command::Batch(commands));
        userspace_log!("{}", tr!("cmd-drill-hole-seam-renamed", from = from, to = to, count = count.to_string()));
    }

    /// Move a roof or floor as `edit` asks, proposing one boundary correction
    /// as a single undo step; a touching interval on the other side follows.
    /// A move the depth rules refuse, or one whose hole or boundary is no
    /// longer where the dialog found it, is reported and changes nothing.
    pub(crate) fn move_boundary(&mut self, id: DrillHoleId, edit: BoundaryMove, reason: String) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id && item.state.loaded) else {
            return;
        };
        let at = dataset
            .dataset
            .holes
            .get(edit.hole)
            .filter(|hole| hole.dhid == edit.dhid)
            .and_then(|hole| hole.intervals.get(edit.interval))
            .map(|moved| match edit.side {
                BoundarySide::Roof => moved.from,
                BoundarySide::Floor => moved.to,
            });
        if at != Some(edit.at) {
            userspace_warn!("{}", tr!("cmd-drill-hole-boundary-changed", hole = edit.dhid));
            return;
        }
        let note = CorrectionNote::now(reason);
        let (targets, records): (Vec<_>, Vec<_>) = match dataset.dataset.boundary_corrections(edit.hole, edit.interval, edit.side, edit.to, &note) {
            Ok(corrections) => corrections.into_iter().unzip(),
            Err(problem) => {
                userspace_warn!("{}", tr!("cmd-drill-hole-boundary-refused", hole = edit.dhid, reason = problem.message()));
                return;
            }
        };
        self.execute_edit(Command::CorrectIntervals { dataset: id, targets, records });
        userspace_log!(
            "{}",
            tr!(
                "cmd-drill-hole-boundary-moved",
                hole = edit.dhid,
                from = format!("{:.2}", edit.at),
                to = format!("{:.2}", edit.to)
            )
        );
    }

    /// Insert the interval `edit` asks for, proposing its insertion and the
    /// trims and split it makes as a single undo step. One the depth rules
    /// refuse, whose hole is no longer where the dialog found it, or with a
    /// code named like a working section that does not hold it, as a rename
    /// is guarded, is reported and changes nothing.
    pub(crate) fn insert_interval(&mut self, id: DrillHoleId, edit: IntervalInsert, reason: String) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id && item.state.loaded) else {
            return;
        };
        if let Some((section, code)) = crate::model::drill_hole::insertion_named_apart(&dataset.color.working_sections, &edit) {
            userspace_warn!(
                "{}",
                tr!("cmd-drill-hole-name-reason", name = edit.dhid.clone(), reason = name_is_code_message(section, code))
            );
            return;
        }
        let note = CorrectionNote::now(reason);
        let (targets, records): (Vec<_>, Vec<_>) = match dataset.dataset.insertion_corrections(&edit, &note) {
            Ok(plan) => plan.corrections.into_iter().unzip(),
            Err(problem) => {
                userspace_warn!("{}", tr!("cmd-drill-hole-insertion-refused", hole = edit.dhid, reason = problem.message()));
                return;
            }
        };
        let count = records.len();
        self.execute_edit(Command::CorrectIntervals { dataset: id, targets, records });
        userspace_log!(
            "{}",
            tr!(
                "cmd-drill-hole-interval-inserted",
                code = edit.code.trim().to_owned(),
                from = format!("{:.2}", edit.from),
                to = format!("{:.2}", edit.to),
                hole = edit.dhid,
                count = count.to_string()
            )
        );
    }

    /// Take interval `interval` of hole `hole` out of the interpreted data,
    /// every field it holds with it, proposing one deletion correction as a
    /// single undo step. One whose hole or row is no longer what the dialog
    /// picked is reported and changes nothing: no record, no undo step.
    pub(crate) fn delete_interval(&mut self, id: DrillHoleId, edit: &IntervalDelete, reason: String) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id && item.state.loaded) else {
            return;
        };
        let note = CorrectionNote::now(reason);
        let Some((target, record)) = dataset.dataset.deletion_corrections(edit.hole, &edit.dhid, edit.interval, &edit.field, &edit.row, &note) else {
            userspace_warn!("{}", tr!("cmd-drill-hole-deletion-hole-changed", hole = edit.dhid.clone()));
            return;
        };
        let (from, to) = record.removed.as_ref().map_or((record.logged_from, record.logged_to), |row| (row.from, row.to));
        self.execute_edit(Command::CorrectIntervals {
            dataset: id,
            targets: vec![target],
            records: vec![record],
        });
        userspace_log!(
            "{}",
            tr!(
                "cmd-drill-hole-interval-deleted",
                from = format!("{from:.2}"),
                to = format!("{to:.2}"),
                hole = edit.dhid.clone()
            )
        );
    }

    /// Replace one field's strat column as one undo step, beside the working
    /// sections it serves. Blanks, UNK and duplicates are left out; an
    /// unchanged column is no step.
    pub(crate) fn set_strat_column(&mut self, id: DrillHoleId, field: String, codes: Vec<String>) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id) else {
            return;
        };
        let mut changed = dataset.color.clone();
        changed.set_strat_column(&field, codes);
        if changed.strat_columns == dataset.color.strat_columns {
            return;
        }
        self.set_drill_hole_color(id, |_, color| color.strat_columns = changed.strat_columns);
    }

    /// Slide the names of `field` in one hole one run along the hole, every
    /// run or, with `from`, the clicked interval's run and those on the side
    /// the names move to, as one undo step with one value correction per
    /// interval renamed. Names are worked out from the hole as it stands, so
    /// none moves twice; a run left with no name is named UNK and its
    /// interval kept. Codes the column does not hold are left alone and
    /// counted. Working sections follow each rename as they follow a seam
    /// rename.
    pub(crate) fn shift_strat_column(&mut self, id: DrillHoleId, hole: usize, field: String, direction: ShiftDirection, from: Option<usize>, reason: String) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id && item.state.loaded) else {
            return;
        };
        let Some(dhid) = dataset.dataset.holes.get(hole).map(|hole| hole.dhid.clone()) else {
            return;
        };
        let column = dataset.color.strat_column(&field);
        if column.is_empty() {
            userspace_warn!("{}", tr!("cmd-drill-hole-field-has-no-strat-column", field = field));
            return;
        }
        let note = CorrectionNote::now(reason);
        let shift = dataset.dataset.column_shift(hole, &field, column, direction, from, &note);
        let renames = shift.renames();
        if let Some((section, to)) = renames
            .iter()
            .find_map(|(_, to)| crate::model::drill_hole::section_named_apart(&dataset.color.working_sections, &field, to).map(|section| (section, to)))
        {
            userspace_warn!("{}", tr!("cmd-drill-hole-name-reason", name = dhid, reason = name_is_code_message(section, to)));
            return;
        }
        if shift.corrections.is_empty() {
            userspace_warn!(
                "{}",
                tr!("cmd-drill-hole-no-interval-names-column-code", hole = dhid, untouched = shift.untouched.to_string())
            );
            return;
        }
        // Whether an old name is still held anywhere once the shift is made:
        // in another hole, or in this one by a name shifted onto it.
        let mut held: std::collections::HashMap<&str, isize> = std::collections::HashMap::new();
        for interval in dataset.dataset.holes.iter().flat_map(|hole| &hole.intervals) {
            if let Some(DrillValue::Category(code)) = interval.values.get(&field) {
                *held.entry(code.as_str()).or_default() += 1;
            }
        }
        for (_, record) in &shift.corrections {
            if let Some(DrillValue::Category(code)) = &record.before {
                *held.entry(code.as_str()).or_default() -= 1;
            }
            if let Some(DrillValue::Category(code)) = &record.after {
                *held.entry(code.as_str()).or_default() += 1;
            }
        }
        let sections = crate::model::drill_hole::sections_after_shift(&dataset.color.working_sections, &field, &renames, |code| held.get(code).is_some_and(|count| *count > 0));
        let (moved, unknown, untouched) = (shift.corrections.len() - shift.unknown, shift.unknown, shift.untouched);
        let (targets, records): (Vec<_>, Vec<_>) = shift.corrections.into_iter().unzip();
        let mut commands = vec![Command::CorrectIntervals { dataset: id, targets, records }];
        commands.extend(self.item_style_command(ItemRef::DrillHole(id), |style| match style {
            ItemStyle::DrillHole { loaded, hidden, mut color } => {
                color.carry_category_colors(&field, &renames);
                color.working_sections = sections;
                ItemStyle::DrillHole { loaded, hidden, color }
            }
            other => other,
        }));
        self.execute_edit(Command::Batch(commands));
        let (moved, unknown, untouched) = (moved.to_string(), unknown.to_string(), untouched.to_string());
        userspace_log!(
            "{}",
            match direction {
                ShiftDirection::Up => tr!("cmd-drill-hole-names-shifted-up", hole = dhid, moved = moved, unknown = unknown, untouched = untouched),
                ShiftDirection::Down => tr!("cmd-drill-hole-names-shifted-down", hole = dhid, moved = moved, unknown = unknown, untouched = untouched),
            }
        );
    }

    pub(crate) fn set_drill_hole_working_sections(&mut self, id: DrillHoleId, sections: Vec<crate::model::drill_hole::WorkingSection>) {
        let Some(dataset) = self.drill_holes.iter().find(|item| item.id == id) else {
            return;
        };
        let (sections, dropped) = crate::model::drill_hole::tidy_working_sections(sections, &dataset.dataset.fields);
        if !dropped.is_empty() {
            let reasons = dropped
                .iter()
                .map(|section| {
                    tr!(
                        "cmd-drill-hole-name-reason",
                        name = section.name.clone().to_string(),
                        reason = section.problem.message().to_string()
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            userspace_warn!(
                "{}",
                tr!(
                    "cmd-drill-hole-working-sections-not-kept-dataset",
                    dataset = dataset.name.clone().to_string(),
                    reasons = reasons.to_string()
                )
            );
        }
        // Nothing left to change is no undo step.
        if sections == dataset.color.working_sections {
            return;
        }
        self.set_drill_hole_color(id, |dataset, color| {
            color.working_sections = sections;
            // A field left with no sections has nothing to colour by.
            if color.by_working_section
                && !color
                    .active_field
                    .as_deref()
                    .is_some_and(|field| color.working_sections.iter().any(|section| section.field == field))
            {
                color.by_working_section = false;
            }
            if let Some(field) = color.active_field.as_deref().and_then(|key| dataset.dataset.field(key)) {
                color.reconcile_categories(field);
            }
        });
    }

    pub(crate) fn set_drill_hole_color_by_working_section(&mut self, id: DrillHoleId, field: String) {
        let valid = self.drill_holes.iter().find(|item| item.id == id).is_some_and(|dataset| {
            matches!(dataset.dataset.field(&field).map(|field| &field.kind), Some(DrillFieldKind::Categorical { .. }))
                && dataset.color.working_sections.iter().any(|section| section.field == field)
        });
        if !valid {
            return;
        }
        self.set_drill_hole_color(id, |dataset, color| {
            if color.active_field.as_deref() != Some(field.as_str()) {
                color.active_field = Some(field.clone());
                color.preset = DrillColorPreset::Rainbow;
                color.smooth = true;
                color.stops = DrillColorPreset::Rainbow.stops();
            }
            color.by_working_section = true;
            if let Some(field) = dataset.dataset.field(&field) {
                color.reconcile_categories(field);
            }
        });
    }

    pub(crate) fn close_drill_hole(&mut self, id: DrillHoleId) {
        self.set_item_loaded(crate::model::ItemRef::DrillHole(id), false);
    }

    /// A closed dataset gives back the memory it held; its geophysics readings
    /// are part of the dataset and go with its payload.
    pub(crate) fn release_drillhole_runtime(&mut self, id: DrillHoleId) {
        self.keep_thickness_runs_through_unload(id);
        self.cancel_collar_move_touching(id);
        self.cancel_jobs(|key| *key == crate::app::jobs::JobKey::DrillHole(id));
        let entity = SceneEntityId::DrillHole(id);
        self.editor.selected_handles.remove(&entity);
        self.editor.hidden_handles.remove(&entity);
        self.editor.translucent_handles.remove(&entity);
        self.clear_drill_hole_editor_refs(id);
        self.invalidate_topology_bounds_and_redraw();
    }

    pub(crate) fn remove_drill_hole(&mut self, id: DrillHoleId) {
        self.cancel_collar_move_touching(id);
        self.cancel_jobs(|key| *key == crate::app::jobs::JobKey::DrillHole(id));
        let entity = SceneEntityId::DrillHole(id);
        self.editor.selected_handles.remove(&entity);
        self.editor.hidden_handles.remove(&entity);
        self.editor.explicitly_frozen.remove(&entity);
        self.editor.frozen_handles.remove(&entity);
        self.editor.translucent_handles.remove(&entity);
        self.clear_drill_hole_editor_refs(id);
        self.delete_project_item(ItemRef::DrillHole(id));
        self.request_topology_redraw();
    }

    /// Drop every editor reference into dataset `id`: its dialogs, the active
    /// and selected holes, and any tie-in chain anchored on it.
    fn clear_drill_hole_editor_refs(&mut self, id: DrillHoleId) {
        if self.editor.drill_hole_color_dialog == Some(id) {
            self.editor.drill_hole_color_dialog = None;
        }
        if self.editor.active_drill_hole == Some(id) {
            self.editor.active_drill_hole = None;
        }
        if self.editor.tie_anchor.is_some_and(|anchor| anchor.dataset == id) {
            self.editor.end_tie_chain();
        }
        self.editor.retain_drill_hole_datasets(|dataset| dataset != id);
        if self.editor.initiation_dialog.as_ref().is_some_and(|dialog| dialog.target.dataset == id) {
            self.editor.initiation_dialog = None;
        }
    }

    /// Sends one hole to the borehole inspector, opening the panel if it is
    /// hidden. Ignores the inspector lock: this is an explicit request.
    pub(crate) fn inspect_drill_hole(&mut self, hole: DrillHoleRef) -> Result<()> {
        self.editor.inspected_hole = Some(hole);
        self.redraw_requested = true;
        self.editor.show_borehole_inspector = true;
        Ok(())
    }
}

impl<'a> App<'a> {
    /// Every hole the reference tools run on, each once: a hole picked in
    /// the viewport names itself, a dataset selected whole names all of its.
    /// A visitor, because the menus count this each frame.
    pub(crate) fn for_each_reference_hole(&self, mut visit: impl FnMut(DrillHoleRef)) {
        for dataset in self.drill_holes.iter().filter(|dataset| dataset.state.loaded) {
            if self.editor.selected_handles.contains(&SceneEntityId::DrillHole(dataset.id)) {
                for hole in 0..dataset.dataset.holes.len() {
                    visit(DrillHoleRef { dataset: dataset.id, hole });
                }
                continue;
            }
            // Holes picked one at a time, skipped above so a dataset named
            // both ways does not place two points on the one hole.
            for hole in self.editor.selected_drill_holes.iter().filter(|hole| hole.dataset == dataset.id) {
                if hole.hole < dataset.dataset.holes.len() {
                    visit(*hole);
                }
            }
        }
    }

    /// One reference point per hole for `value` in `field`, on `side`, as a
    /// new layer of points: the first step of a reference surface. Points are
    /// derived from the holes and never edited; running again makes another
    /// layer, so a corrected pick shows up as a new set beside the old.
    ///
    /// Runs on the holes the dialog holds, which may span datasets. Whether
    /// it made the layer.
    pub(crate) fn build_reference_points(
        &mut self,
        holes: Vec<DrillHoleRef>,
        field: String,
        target: crate::model::drill_hole::ReferenceTarget,
        side: crate::model::drill_hole::ReferenceSide,
    ) -> Option<ReferencePicks> {
        let value = target.name().to_owned();
        let mut picks = Vec::new();
        let mut absent = 0usize;
        let mut off_trace = 0usize;
        let mut flagged: Vec<String> = Vec::new();
        let mut involved: Vec<&OpenDrillHoleDataset> = Vec::new();
        for reference in &holes {
            if !involved.iter().any(|dataset| dataset.id == reference.dataset)
                && let Some(dataset) = self.drill_holes.iter().find(|dataset| dataset.id == reference.dataset && dataset.state.loaded)
            {
                involved.push(dataset);
            }
        }
        let (codes_by_dataset, disagree) = reference_codes(&involved, &field, &target);
        if disagree {
            userspace_warn!("{}", tr!("cmd-drill-hole-working-section-name-not-same", name = value.clone().to_string()));
        }
        for reference in &holes {
            // Unloaded or removed under the open dialog: the hole is not
            // there to pick from, so it counts as one that gave nothing.
            let Some(dataset) = involved.iter().find(|dataset| dataset.id == reference.dataset) else {
                absent += 1;
                continue;
            };
            let Some(hole) = dataset.dataset.holes.get(reference.hole) else {
                absent += 1;
                continue;
            };
            let codes = codes_by_dataset.iter().find(|(id, _)| *id == dataset.id).map_or(&[][..], |(_, codes)| codes.as_slice());
            let pick = crate::model::drill_hole::reference_pick(hole, &field, codes, side);
            let Some(depth) = pick.depth else {
                absent += 1;
                continue;
            };
            match hole.position_on_trace(depth) {
                Some(position) => picks.push(position),
                // With no trace at all the hole has nowhere to place a pick.
                None if hole.trace.is_empty() => {
                    absent += 1;
                    continue;
                }
                None => {
                    off_trace += 1;
                    continue;
                }
            }
            if pick.runs > 1 {
                flagged.push(hole.dhid.clone());
            }
        }
        if off_trace > 0 {
            userspace_warn!(
                "{}",
                tr!(
                    "cmd-drill-hole-reference-points-off-trace",
                    count = off_trace.to_string(),
                    value = target.label().to_string()
                )
            );
        }
        // Holes logging it where their traces do not reach were named above.
        if picks.is_empty() && off_trace > 0 {
            return None;
        }
        if picks.is_empty() {
            userspace_warn!("{}", tr!("cmd-drill-hole-no-hole-holds-value-field", value = target.label().to_string()));
            return None;
        }
        let project = self.workspace.active_project_mut()?;
        let runtime_id = project.runtime_id;
        let document = &mut project.project.document;
        let layer_id = document.allocate_layer_id();
        let layer = crate::model::Layer {
            id: layer_id,
            name: crate::model::project::unique_item_name(
                crate::app::commands::thickness_points::seam_names::points_layer(target.name(), side),
                document.layers().iter().map(|layer| layer.name.as_str()),
            ),
            color_index: None,
            color: [1.0, 1.0, 1.0, 1.0],
            loaded: true,
            hidden: false,
            elevation: 0.0,
            folder: None,
            section: crate::model::SectionKind::Designs,
            quality: None,
            reference: None,
        };
        let objects: Vec<crate::model::Object> = picks
            .iter()
            .map(|&pos| crate::model::Object::Point {
                id: document.allocate_object_id(),
                layer: layer_id,
                pos,
                color: crate::model::ObjectColor::ByLayer,
            })
            .collect();
        let made: Vec<crate::model::ObjectId> = objects.iter().map(|object| object.id()).collect();
        let picks = ReferencePicks {
            #[cfg(not(target_arch = "wasm32"))]
            layer: layer_id,
            points: objects.len(),
            without: absent,
            flagged,
        };
        self.execute_edit(Command::AddLayerSnapshot { layer, objects });
        // The points become the selection, so Build Surface is ready for them.
        self.select_only(made.into_iter().map(SceneEntityId::Object));
        let label = target.label();
        self.remember_reference_source(runtime_id, layer_id, crate::app::commands::thickness_points::ReferenceSource { field, target, side });
        userspace_log!(
            "{}",
            tr!(
                "cmd-drill-hole-reference-points-used-holes-placed",
                used = picks.points.to_string(),
                absent = picks.without.to_string(),
                value = label.to_string(),
                flagged = picks.flagged.len().to_string()
            )
        );
        if !picks.flagged.is_empty() {
            userspace_warn!("{}", tr!("cmd-drill-hole-uppermost-run-used-flagged-holes", holes = picks.flagged.join(", ").to_string()));
        }
        self.invalidate_geometry();
        Some(picks)
    }

    /// One point per hole at its collar, as a new layer of points: what a
    /// ground surface is built from where the project has no topography.
    /// Like the reference points, derived from the holes and never edited.
    /// Whether it made the layer.
    pub(crate) fn build_collar_points(&mut self, holes: Vec<DrillHoleRef>) -> bool {
        let mut collars = Vec::new();
        let mut absent = 0usize;
        for reference in &holes {
            let hole = self
                .drill_holes
                .iter()
                .find(|dataset| dataset.id == reference.dataset && dataset.state.loaded)
                .and_then(|dataset| dataset.dataset.holes.get(reference.hole));
            match hole.map(crate::model::drill_hole::DrillHole::collar_position).filter(|collar| collar.is_finite()) {
                Some(collar) => collars.push(collar),
                None => absent += 1,
            }
        }
        if collars.is_empty() {
            userspace_warn!("{}", tr!("cmd-drill-hole-no-collars"));
            return false;
        }
        let Some(project) = self.workspace.active_project_mut() else {
            return false;
        };
        let document = &mut project.project.document;
        let layer_id = document.allocate_layer_id();
        let layer = crate::model::Layer {
            id: layer_id,
            name: crate::model::project::unique_item_name(tr!("cmd-drill-hole-collars-layer"), document.layers().iter().map(|layer| layer.name.as_str())),
            color_index: None,
            color: [1.0, 1.0, 1.0, 1.0],
            loaded: true,
            hidden: false,
            elevation: 0.0,
            folder: None,
            section: crate::model::SectionKind::Designs,
            quality: None,
            reference: None,
        };
        let objects: Vec<crate::model::Object> = collars
            .iter()
            .map(|&pos| crate::model::Object::Point {
                id: document.allocate_object_id(),
                layer: layer_id,
                pos,
                color: crate::model::ObjectColor::ByLayer,
            })
            .collect();
        let used = objects.len();
        let made: Vec<crate::model::ObjectId> = objects.iter().map(|object| object.id()).collect();
        self.execute_edit(Command::AddLayerSnapshot { layer, objects });
        // The points become the selection, so Build Surface is ready for them.
        self.select_only(made.into_iter().map(SceneEntityId::Object));
        userspace_log!("{}", tr!("cmd-drill-hole-collar-points", used = used.to_string(), absent = absent.to_string()));
        self.invalidate_geometry();
        true
    }
}

/// What a reference pick placed: one point on each hole that holds the
/// code, on a layer of their own.
pub(crate) struct ReferencePicks {
    /// The layer they are on, for the MCP server to name.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) layer: crate::model::LayerId,
    pub(crate) points: usize,
    /// Holes it gave nothing for: the code not logged in them, or gone.
    pub(crate) without: usize,
    /// Holes where the code runs more than once, picked at its uppermost run.
    pub(crate) flagged: Vec<String>,
}

/// The codes a reference pick on `target` looks for in each dataset, found
/// once per dataset rather than per hole, and whether the datasets define
/// the section differently. A code stands for itself. A working section
/// stands for its codes as each dataset defines it; a dataset without one of
/// that name on `field` borrows the first definition among the others. A
/// section none of them defines picks nothing: its name is never looked
/// for as a code.
pub(super) fn reference_codes(datasets: &[&OpenDrillHoleDataset], field: &str, target: &crate::model::drill_hole::ReferenceTarget) -> (Vec<(DrillHoleId, Vec<String>)>, bool) {
    let name = match target {
        crate::model::drill_hole::ReferenceTarget::Code(code) => return (datasets.iter().map(|dataset| (dataset.id, vec![code.clone()])).collect(), false),
        crate::model::drill_hole::ReferenceTarget::Section(name) => name,
    };
    let own = datasets
        .iter()
        .map(|dataset| dataset.color.working_section_named(field, name).map(|section| section.codes.as_slice()))
        .collect::<Vec<_>>();
    fn as_set(codes: &[String]) -> std::collections::BTreeSet<&str> {
        codes.iter().map(String::as_str).collect()
    }
    let first = own.iter().flatten().next().copied();
    let disagree = first.is_some_and(|first| own.iter().flatten().any(|codes| as_set(codes) != as_set(first)));
    let codes = datasets
        .iter()
        .zip(&own)
        .map(|(dataset, codes)| (dataset.id, codes.or(first).map(<[String]>::to_vec).unwrap_or_default()))
        .collect();
    (codes, disagree)
}
