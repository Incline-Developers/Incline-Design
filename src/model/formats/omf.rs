//! Whole-project Open Mining Format (OMF) interchange.
//!
//! OMF is a container for mining data, not a triangle-mesh encoding.  This
//! module therefore translates a snapshot of every project-owned data family
//! to one project and decodes all matching OMF element types on import.
//! Native OMF geometry and attributes keep the file useful in other programs;
//! `incline:*` metadata preserves application-specific semantics for lossless
//! round trips (bulged design strings, text, drill intervals, and styling).

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result, bail};
use glam::{DMat3, DVec2, DVec3};
use omf as omf_crate;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    i18n::tr,
    model::{
        Document, FillStyle, FolderId, FolderRegistry, Layer, MemberKind, Object, ObjectColor, PolyVertex, ReserveField, SectionKind, Solid,
        block_model::{
            BlockBounds, BlockBoundsSource, BlockGeometry, BlockGeometryBuilder, Boundary, ColorTransferFunction, LoadedBlockModel, OpenBlockModel, RenderableBlockIndices,
            StoredColorTransferFunction, compute_world_bounds, opaque_irregular_surface_block_count, opaque_surface_block_count,
        },
        drill_hole::{
            DrillHole, DrillHoleDataset, DrillHoleSource, DrillValue, LoadedDrillHoleDataset, OpenDrillHoleDataset, OrientationSource, saved_too_few_color_stops,
            skipped_working_sections,
        },
        formats::{
            block_column::{BlockColumn, BlockColumnBuilder},
            block_model_data::{BlockModelColumn, BlockModelData},
            mesh_data::{Triangulation, Vertex},
        },
        point_cloud::{LoadedPointCloud, OpenPointCloud, prepare_for_render},
        prismoid_grid::{
            BuildRecord, CellValueRole, CellValues, CutPoint, CutPrismoids, DEFAULT_PRISMOID_GRID_COLOR, Lattice, LoadedPrismoidGrid, OpenPrismoidGrid, PrismoidColorBy,
            PrismoidGrid, Stratum,
        },
        progress::Phase,
        project::{self, ModellingSettings, ProjectFile, ProjectMetadata},
        raster::{LoadedRasterTexture, OpenRasterTexture},
        triangulation::{GeometryVersion, LoadedTriangulation, OpenTriangulation, QualityMark, spatial_surface_face_order},
    },
    rendering::color::{linear_to_srgb_byte, rgb_bytes_to_linear_rgba},
};

const META_GEOMETRY: &str = "incline:geometry";
const META_KIND: &str = "incline:kind";
const META_NAME: &str = "incline:name";
/// A design layer's [`DesignRecord`]s.
const META_OBJECTS: &str = "incline:objects";
/// The per-row column naming the design object a segment or point belongs to.
const DESIGN_OBJECT_ATTRIBUTE: &str = "Object";
/// Per-segment DXF bulge of a design polyline; absent when every segment is straight.
const DESIGN_BULGE_ATTRIBUTE: &str = "Bulge";
/// Ring resolution for a circle's native OMF geometry, which has no arcs. Only
/// readers that ignore `incline:objects` metadata ever see this approximation.
const CIRCLE_EXPORT_SEGMENTS: u32 = 64;
const META_LAYER: &str = "incline:layer";
/// Every section's explorer folder names, keyed by [`SectionKind::key`].
/// Written on the OMF project record; omitted entirely when the project
/// has no folders, so a project without folders writes byte for byte as
/// before.
const META_FOLDERS: &str = "incline:folders";
/// The project's modelling settings, on the OMF project record; omitted
/// while they are the defaults.
const META_MODELLING: &str = "incline:modelling";
/// A layer's or item's folder membership: the name of the folder in its
/// own section, absent when the member is at the section root.
const META_FOLDER: &str = "incline:folder";
/// The explorer section an item's element is shown under, written only when
/// it differs from the section that kind of item naturally sits in - so a
/// file whose items are all where their kind puts them is byte for byte what
/// it was before.
const META_SECTION: &str = "incline:section";
/// A surface's or a design layer's [`QualityMark`], written only when set.
const META_QUALITY: &str = "incline:quality";
/// A prismoid grid's place in the strata it was built in, written only when
/// it has one.
const META_STRATUM: &str = "incline:stratum";
const META_SOURCE: &str = "incline:source";
const META_STYLE: &str = "incline:style";
const META_ID: &str = "incline:id";
/// Depth ranges each hole is drawn over, where not the whole trace, keyed by
/// the hole's position in its dataset.
const META_RENDER_RANGES: &str = "incline:render_ranges";
/// Where each hole's orientation came from, keyed like the render ranges and
/// written only for holes whose source is known.
const META_ORIENTATION_SOURCES: &str = "incline:orientation_sources";
/// As-logged values of corrected intervals, keyed like the render ranges: per
/// hole, pairs of interval index and what the site sent.
const META_LOGGED_INTERVALS: &str = "incline:logged_intervals";
/// The dataset's correction records, whatever their status.
const META_CORRECTIONS: &str = "incline:corrections";
/// The category on every drillhole row naming the hole it belongs to.
const DRILL_HOLE_ATTRIBUTE: &str = "Hole";
const META_RESERVE_FIELDS: &str = "incline:reserve_fields";
const META_SOLIDS: &str = "incline:solids";
/// The Schedule workspace's loader fleet, versioned independently of the
/// planning metadata beside it so a future shape change can be read back
/// deliberately rather than guessed at.
const META_HAULAGE: &str = "incline:haulage";
const META_SCHEDULE: &str = "incline:schedule";
/// The latest calculated schedule's decisions: see
/// [`crate::model::schedule::optimisation::blended::saved`].
const META_SCHEDULE_RESULT: &str = "incline:schedule_result";
/// Payload version written into [`META_SCHEDULE`], and the only one this
/// build reads.
///
/// Scheduling is in development and keeps **no** backwards compatibility: a
/// payload naming any other version is reported and left out rather than
/// half-read or migrated. Bumping this retires every file written before it,
/// deliberately, so that nothing in the app has to carry a shape it no longer
/// has. That ends when scheduling ships.
const SCHEDULE_METADATA_VERSION: u64 = 7;
/// A dataset's tie-in: its surface connectors and where the round starts,
/// both keyed by hole name. Carried on the dataset's own element, because
/// they are what joins its holes rather than anything one hole holds.
const META_TIE_INS: &str = "incline:tie_ins";
const META_CHARGES: &str = "incline:charges";
/// Interval columns an Incline tool wrote, by name, so a later run may write
/// them again while a column that came in with the data is left alone.
const META_DERIVED_COLUMNS: &str = "incline:derived_columns";
/// On a dataset's geophysics child: its curves, and how each hole's vertices
/// split into grids.
const META_GEOPHYSICS: &str = "incline:geophysics";
/// Project-level: the pit optimization scenarios, as their own versioned JSON.
const META_OPTIMIZATION: &str = "incline:optimization";
/// What a prismoid grid was built from, written only when it has a record.
const META_BUILT_FROM: &str = "incline:built_from";
/// Project-level: links to items data references show, by name.
const META_REFERENCE_LINKS: &str = "incline:reference_links";

/// Every `incline:` key the writer puts on an element.
///
/// A key absent from here is read back as somebody else's metadata, and the
/// save dialog offers to drop it - so a file Incline wrote would announce
/// itself as foreign, and go on doing so after every save and reopen, the
/// save having faithfully written the key again. Anything added to the
/// constants above belongs in this list.
const KNOWN_ELEMENT_METADATA: &[&str] = &[
    META_GEOMETRY,
    META_KIND,
    META_NAME,
    META_OBJECTS,
    META_LAYER,
    META_FOLDERS,
    META_FOLDER,
    META_SECTION,
    META_QUALITY,
    META_STRATUM,
    META_SOURCE,
    META_STYLE,
    META_ID,
    META_RENDER_RANGES,
    META_ORIENTATION_SOURCES,
    META_LOGGED_INTERVALS,
    META_CORRECTIONS,
    META_TIE_INS,
    META_CHARGES,
    META_DERIVED_COLUMNS,
    META_GEOPHYSICS,
    META_RESERVE_FIELDS,
    META_SOLIDS,
    META_SCHEDULE,
    META_SCHEDULE_RESULT,
    META_HAULAGE,
    META_BUILT_FROM,
];
/// On a prismoid grid's cell values, not an element: what they are for,
/// written only for a density.
const META_ROLE: &str = "incline:role";
#[cfg(not(target_arch = "wasm32"))]
const MAX_ARRAY_ITEMS: u64 = u32::MAX as u64;
#[cfg(target_arch = "wasm32")]
const MAX_ARRAY_ITEMS: u64 = 200_000_000;

/// Owned, cheaply-cloned state captured before OMF encoding moves to a worker.
#[derive(Clone, Default)]
pub(crate) struct ProjectSnapshot {
    pub(crate) name: String,
    pub(crate) designs: Option<ProjectFile>,
    pub(crate) triangulations: Vec<OpenTriangulation>,
    pub(crate) block_models: Vec<OpenBlockModel>,
    pub(crate) drill_holes: Vec<OpenDrillHoleDataset>,
    pub(crate) point_clouds: Vec<OpenPointCloud>,
    pub(crate) rasters: Vec<OpenRasterTexture>,
    pub(crate) prismoid_grids: Vec<OpenPrismoidGrid>,
    /// Every explorer folder in the project, for every section. The single
    /// source of truth for export: `designs`'s own `ProjectFile::folders` is
    /// not consulted, so there is exactly one registry to keep in sync.
    pub(crate) folders: FolderRegistry,
    /// The project's optimization scenarios. Only a save of the whole
    /// project carries them; an export of a selection does not.
    pub(crate) optimization: Option<crate::model::optimization::ScenarioFile>,
    /// The project's links to items data references show, saved by name:
    /// see [`crate::model::project::ReferenceLink`]. A save of the whole
    /// project carries them.
    pub(crate) reference_links: Vec<crate::model::project::ReferenceLink>,
}

impl std::fmt::Debug for ProjectSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProjectSnapshot")
            .field("name", &self.name)
            .field("designs", &usize::from(self.designs.is_some()))
            .field("triangulations", &self.triangulations.len())
            .field("block_models", &self.block_models.len())
            .field("drill_holes", &self.drill_holes.len())
            .field("point_clouds", &self.point_clouds.len())
            .field("rasters", &self.rasters.len())
            .field("prismoid_grids", &self.prismoid_grids.len())
            .field("folders", &self.folders)
            .field("optimization", &self.optimization.as_ref().map(|file| file.scenarios.len()))
            .finish()
    }
}

impl ProjectSnapshot {
    /// Whether there is nothing here worth writing at all.
    ///
    /// Folders count here, unlike in [`Self::item_count`]: a project whose
    /// only unsaved work is an empty folder still has to be able to save it.
    pub(crate) fn is_empty(&self) -> bool {
        self.designs.is_none()
            && self.triangulations.is_empty()
            && self.block_models.is_empty()
            && self.drill_holes.is_empty()
            && self.point_clouds.is_empty()
            && self.rasters.is_empty()
            && self.prismoid_grids.is_empty()
            && self.folders.is_empty()
            && self.optimization.is_none()
    }

    pub(crate) fn item_count(&self) -> usize {
        usize::from(self.designs.is_some())
            + self.triangulations.len()
            + self.block_models.len()
            + self.drill_holes.len()
            + self.point_clouds.len()
            + self.rasters.len()
            + self.prismoid_grids.len()
    }
}

pub(crate) struct ImportedTriangulation {
    pub(crate) preferred_id: Option<u64>,
    pub(crate) source_name: Option<String>,
    pub(crate) source_format: Option<String>,
    /// Which geometry version this surface's mesh is, read from the file or
    /// minted at load for an older file that never recorded one.
    pub(crate) geometry: GeometryVersion,
    pub(crate) loaded: LoadedTriangulation,
    pub(crate) is_loaded: bool,
    pub(crate) deferred: Option<(DeferredAsset, crate::model::asset_residency::AssetSummary)>,
    /// The archive element the payload was read from; see [`PayloadSource`].
    pub(crate) payload_source: Option<DeferredAsset>,
    pub(crate) color: [f32; 4],
    pub(crate) line_color: [f32; 4],
    pub(crate) line_weight: Option<f32>,
    pub(crate) raster_opacity: f32,
    pub(crate) raster_texture_id: Option<u64>,
    pub(crate) folder: Option<FolderId>,
    /// The section this item is shown under, as its element recorded it.
    pub(crate) section: SectionKind,
    pub(crate) quality: Option<QualityMark>,
}

pub(crate) struct ImportedBlockModel {
    pub(crate) preferred_id: Option<u64>,
    pub(crate) source_name: Option<String>,
    pub(crate) source_format: Option<String>,
    pub(crate) loaded: LoadedBlockModel,
    pub(crate) is_loaded: bool,
    pub(crate) deferred: Option<(DeferredAsset, crate::model::asset_residency::AssetSummary)>,
    pub(crate) color: [f32; 4],
    pub(crate) slice: Option<crate::model::block_model::BlockModelSlice>,
    /// Ramps keyed by variable name, resolved from Incline Design's own style
    /// metadata where the source carried it and otherwise from the OMF
    /// colormaps on the attributes themselves. A variable absent here has its
    /// ramp invented at load from the data.
    pub(crate) color_transfers: BTreeMap<String, ColorTransferFunction>,
    pub(crate) hide_empty_color_values: bool,
    pub(crate) reserve_mapping: Vec<crate::model::block_model::ReserveFieldMapping>,
    pub(crate) reserve_included: bool,
    pub(crate) folder: Option<FolderId>,
    /// The section this item is shown under, as its element recorded it.
    pub(crate) section: SectionKind,
}

pub(crate) struct ImportedPointCloud {
    pub(crate) preferred_id: Option<u64>,
    pub(crate) source_name: Option<String>,
    pub(crate) source_format: Option<String>,
    pub(crate) loaded: LoadedPointCloud,
    pub(crate) is_loaded: bool,
    pub(crate) deferred: Option<(DeferredAsset, crate::model::asset_residency::AssetSummary)>,
    /// The archive element the payload was read from; see [`PayloadSource`].
    pub(crate) payload_source: Option<DeferredAsset>,
    pub(crate) color: [f32; 4],
    pub(crate) point_size: f32,
    pub(crate) folder: Option<FolderId>,
    /// The section this item is shown under, as its element recorded it.
    pub(crate) section: SectionKind,
}

pub(crate) struct ImportedDrillHoles {
    pub(crate) preferred_id: Option<u64>,
    pub(crate) source_name: Option<String>,
    pub(crate) source_format: Option<String>,
    pub(crate) loaded: LoadedDrillHoleDataset,
    pub(crate) is_loaded: bool,
    pub(crate) deferred: Option<(DeferredAsset, crate::model::asset_residency::AssetSummary)>,
    /// The archive element the dataset was read from; see [`PayloadSource`].
    pub(crate) payload_source: Option<DeferredAsset>,
    pub(crate) color: crate::model::drill_hole::DrillColorState,
    pub(crate) folder: Option<FolderId>,
    /// The section this item is shown under, as its element recorded it.
    pub(crate) section: SectionKind,
}

pub(crate) struct ImportedRaster {
    pub(crate) preferred_id: Option<u64>,
    pub(crate) source_name: Option<String>,
    pub(crate) source_format: Option<String>,
    pub(crate) loaded: LoadedRasterTexture,
    pub(crate) is_loaded: bool,
    pub(crate) deferred: Option<(DeferredAsset, crate::model::asset_residency::AssetSummary)>,
    /// The archive element the image was read from; see [`PayloadSource`].
    pub(crate) payload_source: Option<DeferredAsset>,
    pub(crate) folder: Option<FolderId>,
    /// The section this item is shown under, as its element recorded it.
    pub(crate) section: SectionKind,
}

pub(crate) struct ImportedPrismoidGrid {
    pub(crate) preferred_id: Option<u64>,
    pub(crate) source_name: Option<String>,
    pub(crate) source_format: Option<String>,
    pub(crate) loaded: LoadedPrismoidGrid,
    pub(crate) is_loaded: bool,
    pub(crate) folder: Option<FolderId>,
    /// The section this item is shown under, as its element recorded it.
    pub(crate) section: SectionKind,
}

#[derive(Default)]
pub(crate) struct ImportBundle {
    pub(crate) project_name: String,
    pub(crate) coordinate_reference_system: String,
    pub(crate) units: String,
    pub(crate) origin: [f64; 3],
    pub(crate) designs: Vec<ProjectFile>,
    pub(crate) triangulations: Vec<ImportedTriangulation>,
    pub(crate) block_models: Vec<ImportedBlockModel>,
    pub(crate) drill_holes: Vec<ImportedDrillHoles>,
    pub(crate) point_clouds: Vec<ImportedPointCloud>,
    pub(crate) rasters: Vec<ImportedRaster>,
    pub(crate) prismoid_grids: Vec<ImportedPrismoidGrid>,
    /// Every explorer folder decoded so far, for every section. Populated
    /// from the OMF project record before any element is walked, so
    /// per-element membership below always resolves against it, and grown by
    /// `ensure` for a name the project record did not list.
    pub(crate) folders: FolderRegistry,
    /// The project record's modelling settings; the defaults when it has
    /// none, or none that can be read.
    pub(crate) modelling: ModellingSettings,
    /// The project record's optimization scenarios, when it carries any.
    pub(crate) optimization: Option<crate::model::optimization::ScenarioFile>,
    /// The project's links to items data references show, by name.
    pub(crate) reference_links: Vec<crate::model::project::ReferenceLink>,
    pub(crate) warnings: Vec<String>,
    /// The OMF 1 version the file was written in, when it was converted from
    /// OMF 1 to be read. Such a file opens read-only: Incline never writes
    /// OMF 1, so saving means choosing an OMF 2 file to save to.
    pub(crate) omf1_version: Option<String>,
}

impl ImportBundle {
    pub(crate) fn item_count(&self) -> usize {
        self.designs.len() + self.triangulations.len() + self.block_models.len() + self.drill_holes.len() + self.point_clouds.len() + self.rasters.len() + self.prismoid_grids.len()
    }
}

/// How hard to compress an OMF container. Deflate's cost per level is steep and
/// badly non-linear, so the level is worth choosing per destination instead of
/// taking the library default of 6. Measured on a 7.8M-point survey cloud:
///
/// | level | time | size |
/// |-------|-------|---------|
/// | 1     | 0.50s | 83.3 MB |
/// | 2     | 0.77s | 54.6 MB |
/// | 3     | 0.97s | 51.8 MB |
/// | 5     | 1.80s | 48.6 MB |
/// | 6     | 4.34s | 48.1 MB |
///
/// Level 6 is a cliff - 2.4x the time of level 5 to shave a further 1% - and
/// it was costing more CPU than every other part of a save put together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Compression {
    /// A file the user keeps, syncs, or hands to another program. Level 5 is
    /// the last point before the cliff: within about 1% of what level 6 would
    /// have produced, so saved projects are no larger in any way that matters.
    Archive,
    /// A scratch spill this process wrote and only this process reads back,
    /// deleted when the last handle to it drops. Level 2 gives up about a
    /// tenth of the size for well over five times the speed. Going lower
    /// (level 1 is another 1.5x faster) would inflate the spill by three
    /// quarters, which defeats the point of unloading the data at all.
    Scratch,
}

impl From<Compression> for omf_crate::file::Compression {
    fn from(value: Compression) -> Self {
        match value {
            Compression::Archive => Self::new(5),
            Compression::Scratch => Self::new(2),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_path(snapshot: ProjectSnapshot, path: &Path, progress: &Phase) -> Result<()> {
    crate::model::atomic_file::write_atomic(path, |file| {
        write_to(snapshot, file, Compression::Archive, progress)?;
        Ok(())
    })
}

/// Write `snapshot` straight into a new temporary backing file.
pub(crate) fn to_backing(snapshot: ProjectSnapshot, compression: Compression, progress: &Phase) -> Result<crate::model::asset_storage::Backing> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::model::asset_storage::Backing::write_with(|file| write_to(snapshot, file, compression, progress).map(drop))
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::model::asset_storage::Backing::write(&to_bytes(snapshot, compression, progress)?)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn to_bytes(snapshot: ProjectSnapshot, compression: Compression, progress: &Phase) -> Result<Vec<u8>> {
    let cursor = write_to(snapshot, std::io::Cursor::new(Vec::new()), compression, progress)?;
    Ok(cursor.into_inner())
}

fn write_to<W: Write + Seek + Send>(snapshot: ProjectSnapshot, output: W, compression: Compression, progress: &Phase) -> Result<W> {
    if snapshot.is_empty() {
        bail!(tr!("err-omf-nothing-to-export"));
    }
    let mut writer = omf_crate::file::Writer::new(output).with_context(|| tr!("err-omf-create-writer"))?;
    writer.set_compression(compression.into());
    let total = snapshot.item_count().max(1) as u64;
    let mut complete = 0u64;
    let mut elements = Vec::with_capacity(snapshot.item_count());
    let coordinate_reference_systems = snapshot
        .rasters
        .iter()
        .map(|raster| raster.projection.trim())
        .filter(|projection| !projection.is_empty())
        .collect::<BTreeSet<_>>();

    if let Some(design) = &snapshot.designs {
        elements.push(write_design(&mut writer, design, &snapshot.folders)?);
        complete += 1;
        progress.set_items(complete, total);
    }
    // Unchanged payloads are copied out of the archive they were read from,
    // still compressed. Compression is nearly all the cost of a save, and an
    // unloaded payload would otherwise be read back in just to encode it.
    let mut sources = SourceArchives::default();
    for triangulation in &snapshot.triangulations {
        let copied = match sources.unchanged(&triangulation.state, &PayloadIdentity::triangulation(triangulation)) {
            Some((reader, element)) => copy_surface(&mut writer, reader, element)?,
            None => None,
        };
        let mut element = match copied {
            Some(geometry) => triangulation_element(triangulation, geometry),
            None if triangulation.state.deferred.is_some() => {
                let restored = crate::model::OpenItem::Triangulation(Box::new(triangulation.clone())).materialize()?;
                let crate::model::OpenItem::Triangulation(item) = &restored else { unreachable!() };
                write_triangulation(&mut writer, item)?
            }
            None => write_triangulation(&mut writer, triangulation)?,
        };
        tag_folder(&mut element, &snapshot.folders, triangulation.state.section, triangulation.state.folder);
        tag_section(&mut element, MemberKind::Triangulation, triangulation.state.section);
        elements.push(element);
        complete += 1;
        progress.set_items(complete, total);
    }
    for block_model in &snapshot.block_models {
        let restored;
        let block_model = if block_model.state.deferred.is_some() {
            restored = crate::model::OpenItem::BlockModel(Box::new(block_model.clone())).materialize()?;
            let crate::model::OpenItem::BlockModel(item) = &restored else { unreachable!() };
            item.as_ref()
        } else {
            block_model
        };
        let mut element = write_block_model(&mut writer, block_model)?;
        tag_folder(&mut element, &snapshot.folders, block_model.state.section, block_model.state.folder);
        tag_section(&mut element, MemberKind::BlockModel, block_model.state.section);
        elements.push(element);
        complete += 1;
        progress.set_items(complete, total);
    }
    for drill_holes in &snapshot.drill_holes {
        let copied = match sources.unchanged(&drill_holes.state, &PayloadIdentity::drill_holes(drill_holes)) {
            Some((reader, element)) => copy_drill_holes(&mut writer, reader, element, drill_holes)?,
            None => None,
        };
        let element = match copied {
            Some(element) => Some(element),
            None => {
                let restored;
                let drill_holes = if drill_holes.state.deferred.is_some() {
                    restored = crate::model::OpenItem::DrillHole(Box::new(drill_holes.clone())).materialize()?;
                    let crate::model::OpenItem::DrillHole(item) = &restored else { unreachable!() };
                    item.as_ref()
                } else {
                    drill_holes
                };
                // The readings alone, when only the rest of the set changed.
                let readings = match sources.geophysics_unchanged(&drill_holes.state, &PayloadIdentity::drill_holes(drill_holes)) {
                    Some((reader, element)) => copy_drill_geophysics(&mut writer, reader, element, &drill_holes.dataset.holes)?,
                    None => None,
                };
                write_drill_holes(&mut writer, drill_holes, readings)?
            }
        };
        if let Some(mut element) = element {
            tag_folder(&mut element, &snapshot.folders, drill_holes.state.section, drill_holes.state.folder);
            tag_section(&mut element, MemberKind::DrillHole, drill_holes.state.section);
            elements.push(element);
        }
        complete += 1;
        progress.set_items(complete, total);
    }
    for point_cloud in &snapshot.point_clouds {
        let copied = match sources.unchanged(&point_cloud.state, &PayloadIdentity::point_cloud(point_cloud)) {
            Some((reader, element)) => copy_point_set(&mut writer, reader, element)?,
            None => None,
        };
        let mut element = match copied {
            Some((geometry, attributes)) => point_cloud_element(point_cloud, geometry, attributes),
            None if point_cloud.state.deferred.is_some() => {
                let restored = crate::model::OpenItem::PointCloud(Box::new(point_cloud.clone())).materialize()?;
                let crate::model::OpenItem::PointCloud(item) = &restored else { unreachable!() };
                write_point_cloud(&mut writer, item)?
            }
            None => write_point_cloud(&mut writer, point_cloud)?,
        };
        tag_folder(&mut element, &snapshot.folders, point_cloud.state.section, point_cloud.state.folder);
        tag_section(&mut element, MemberKind::PointCloud, point_cloud.state.section);
        elements.push(element);
        complete += 1;
        progress.set_items(complete, total);
    }
    for raster in &snapshot.rasters {
        let copied = match sources.unchanged(&raster.state, &PayloadIdentity::raster(raster)) {
            Some((reader, element)) => copy_raster_image(&mut writer, reader, element)?,
            None => None,
        };
        let mut element = match copied {
            Some(image) => write_raster(&mut writer, raster, image)?,
            None if raster.state.deferred.is_some() => {
                let restored = crate::model::OpenItem::Raster(Box::new(raster.clone())).materialize()?;
                let crate::model::OpenItem::Raster(item) = &restored else { unreachable!() };
                let image = writer.image_bytes(&encode_png(item.source_size, &item.full_rgba)?)?;
                write_raster(&mut writer, item, image)?
            }
            None => {
                let image = writer.image_bytes(&encode_png(raster.source_size, &raster.full_rgba)?)?;
                write_raster(&mut writer, raster, image)?
            }
        };
        tag_folder(&mut element, &snapshot.folders, raster.state.section, raster.state.folder);
        tag_section(&mut element, MemberKind::Raster, raster.state.section);
        elements.push(element);
        complete += 1;
        progress.set_items(complete, total);
    }
    for prismoid_grid in &snapshot.prismoid_grids {
        let mut element = write_prismoid_grid(&mut writer, prismoid_grid)?;
        tag_folder(&mut element, &snapshot.folders, prismoid_grid.state.section, prismoid_grid.state.folder);
        tag_section(&mut element, MemberKind::PrismoidGrid, prismoid_grid.state.section);
        elements.push(element);
        complete += 1;
        progress.set_items(complete, total);
    }

    make_element_names_unique(&mut elements);
    let fallback_name = tr!("common-incline-design-project");
    let mut project = omf_crate::Project::new(if snapshot.name.trim().is_empty() { fallback_name.as_str() } else { &snapshot.name });
    project.application = format!("Incline {}", env!("CARGO_PKG_VERSION"));
    project.description = tr!("omf-mining-data-exported-incline");
    if let Some(design) = snapshot.designs.as_ref()
        && !design.metadata.coordinate_reference_system.trim().is_empty()
    {
        project.coordinate_reference_system = design.metadata.coordinate_reference_system.clone();
    } else if coordinate_reference_systems.len() == 1 {
        project.coordinate_reference_system = coordinate_reference_systems.into_iter().next().unwrap_or_default().to_owned();
    }
    if let Some(design) = snapshot.designs.as_ref() {
        project.units = design.metadata.units.clone();
    }
    project.elements = elements;
    if !snapshot.folders.is_empty() {
        let mut sections = serde_json::Map::new();
        for section in SectionKind::ALL {
            let names = snapshot.folders.names(section);
            if !names.is_empty() {
                sections.insert(section.key().to_owned(), json!(names));
            }
        }
        project.metadata.insert(META_FOLDERS.to_owned(), Value::Object(sections));
    }
    // Beside the coordinate system, from the same place.
    if let Some(design) = snapshot.designs.as_ref()
        && design.metadata.modelling != ModellingSettings::default()
    {
        let settings = serde_json::to_value(design.metadata.modelling).with_context(|| tr!("err-omf-encode-modelling"))?;
        project.metadata.insert(META_MODELLING.to_owned(), settings);
    }
    if let Some(optimization) = &snapshot.optimization {
        project.metadata.insert(
            META_OPTIMIZATION.to_owned(),
            serde_json::to_value(optimization).with_context(|| tr!("err-omf-encode-optimisation"))?,
        );
    }
    if !snapshot.reference_links.is_empty() {
        project.metadata.insert(META_REFERENCE_LINKS.to_owned(), serde_json::to_value(&snapshot.reference_links)?);
    }
    let (output, _warnings) = writer.finish(project).with_context(|| tr!("err-omf-finish-project"))?;
    progress.finish();
    Ok(output)
}

fn put(element: &mut omf_crate::Element, key: &str, value: impl Into<Value>) {
    element.metadata.insert(key.to_owned(), value.into());
}

/// Tag `element` with the name its member resolves to in `section`, when it
/// resolves at all. Absent when `id` is `None` or does not resolve.
fn tag_folder(element: &mut omf_crate::Element, folders: &FolderRegistry, section: SectionKind, id: Option<FolderId>) {
    if let Some(name) = id.and_then(|id| folders.name(section, id)) {
        put(element, META_FOLDER, name);
    }
}

/// Tag `element` with `section` when it is not where `kind` naturally sits -
/// mirrors [`tag_folder`]'s absent-means-default convention, but for the
/// section rather than the folder within it.
fn tag_section(element: &mut omf_crate::Element, kind: MemberKind, section: SectionKind) {
    if section != SectionKind::natural_for(kind) {
        put(element, META_SECTION, section.key());
    }
}

fn put_quality(element: &mut omf_crate::Element, quality: Option<&QualityMark>) {
    if let Some(quality) = quality {
        put(element, META_QUALITY, json!({ "name": quality.name, "unit": quality.unit }));
    }
}

fn kind(element: &omf_crate::Element) -> Option<&str> {
    element.metadata.get(META_KIND).and_then(Value::as_str)
}

/// A drillhole dataset written before the shared collars, traces and
/// intervals: its parts cannot be read, so it is skipped rather than failing
/// the open.
fn old_drill_layout(element: &omf_crate::Element) -> bool {
    let omf_crate::Geometry::Composite(composite) = &element.geometry else {
        return false;
    };
    kind(element) == Some("drillhole_dataset")
        && !["drillhole_collars", "drillhole_traces", "drillhole_intervals"]
            .iter()
            .all(|part| composite.elements.iter().any(|child| kind(child) == Some(part)))
}

/// The names of the old-layout drillhole datasets among `elements`, nested
/// ones included.
fn old_drill_datasets(elements: &[omf_crate::Element]) -> Vec<String> {
    let mut names = Vec::new();
    for element in elements {
        if old_drill_layout(element) {
            names.push(element_name(element).to_owned());
        } else if let omf_crate::Geometry::Composite(composite) = &element.geometry {
            names.extend(old_drill_datasets(&composite.elements));
        }
    }
    names
}

fn element_name(element: &omf_crate::Element) -> &str {
    element.metadata.get(META_NAME).and_then(Value::as_str).unwrap_or(&element.name)
}

fn element_id(element: &omf_crate::Element) -> Option<u64> {
    element
        .metadata
        .get(META_ID)
        .and_then(|value| value.as_str().and_then(|value| value.parse().ok()).or_else(|| value.as_u64()))
}

/// The geometry version a surface element carries, as a UUID string. An
/// element written before versions existed has none, so it is minted one at
/// load: the mesh it holds is the first version this project has ever seen
/// of it. That mint cannot retroactively verify anything - sequence
/// references from those files carry no version to compare against, and stay
/// unverified - it only gives the item a baseline that future edits can be
/// measured from.
///
/// A value that is present but unparseable is treated the same way: the
/// safest thing a file can be told about its own token is that this build
/// cannot read it, and a fresh one cannot lie about the old geometry.
fn element_geometry(element: &omf_crate::Element) -> GeometryVersion {
    element
        .metadata
        .get(META_GEOMETRY)
        .and_then(|value| value.get("version"))
        .and_then(|value| value.as_str())
        .and_then(|value| value.parse::<uuid::Uuid>().ok())
        .map(GeometryVersion)
        .unwrap_or_else(GeometryVersion::mint)
}

fn element_source_name(element: &omf_crate::Element) -> Option<String> {
    element
        .metadata
        .get(META_SOURCE)
        .and_then(|value| value.get("filename"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

fn element_source_format(element: &omf_crate::Element) -> Option<String> {
    element
        .metadata
        .get(META_SOURCE)
        .and_then(|value| value.get("format"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

fn put_item_identity(element: &mut omf_crate::Element, id: u64, source_name: Option<&str>, source_format: Option<&str>, fallback_format: &str) {
    put(element, META_ID, id.to_string());
    if source_name.is_some() || source_format.is_some() {
        put(element, META_SOURCE, json!({ "filename": source_name, "format": source_format.unwrap_or(fallback_format) }));
    }
}

fn make_element_names_unique(elements: &mut [omf_crate::Element]) {
    let mut used = BTreeSet::new();
    for element in elements {
        let original = element.name.clone();
        let mut unique = original.clone();
        let mut suffix = 2usize;
        while !used.insert(unique.clone()) {
            unique = format!("{original} ({suffix})");
            suffix += 1;
        }
        if unique != original {
            put(element, META_NAME, original);
            element.name = unique;
        }
        if let omf_crate::Geometry::Composite(composite) = &mut element.geometry {
            make_element_names_unique(&mut composite.elements);
        }
    }
}

fn rgba8(color: [f32; 4]) -> [u8; 4] {
    [
        linear_to_srgb_byte(color[0]),
        linear_to_srgb_byte(color[1]),
        linear_to_srgb_byte(color[2]),
        (color[3].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn linear_rgba(color: [u8; 4]) -> [f32; 4] {
    let mut rgba = rgb_bytes_to_linear_rgba([color[0], color[1], color[2]]);
    rgba[3] = f32::from(color[3]) / 255.0;
    rgba
}

fn element_color(element: &omf_crate::Element, fallback: [f32; 4]) -> [f32; 4] {
    element.color.map(linear_rgba).unwrap_or(fallback)
}

fn write_design<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, design: &ProjectFile, folders: &FolderRegistry) -> Result<omf_crate::Element> {
    const LOCAL_MASK: u64 = u32::MAX as u64;
    let document = &design.document;
    let mut layers = Vec::with_capacity(document.layers().len());
    for layer in document.layers() {
        // Resolved before the swap below shadows `document`: the stand-in it
        // builds for an unloaded layer holds that layer alone, no folder list.
        let folder_name = layer.folder.and_then(|folder| folders.name(layer.section, folder));
        let restored;
        let document = if let Some(stored) = document.deferred_layers.get(&layer.id) {
            let mut resident = Document::new();
            resident.append_layer_snapshot(layer, std::iter::empty());
            resident.restore_layer_payload(layer.id, stored.read(layer.id)?);
            restored = resident;
            &restored
        } else {
            document
        };

        let (parts, records) = write_design_layer(writer, document, layer)?;
        let mut element = omf_crate::Element::new(layer.name.clone(), omf_crate::Composite::new(parts));
        element.color = Some(rgba8(layer.color));
        put(&mut element, META_KIND, "design_layer");
        put(&mut element, META_OBJECTS, serde_json::to_value(records)?);
        let mut portable_layer = layer.clone();
        portable_layer.id = crate::model::LayerId(layer.id.0 & LOCAL_MASK);
        // Folder and section travel in META_FOLDER/META_SECTION instead of
        // the blob, so a build that predates them still decodes it - the
        // blob denies unknown fields.
        portable_layer.folder = None;
        portable_layer.section = SectionKind::natural_layer();
        portable_layer.quality = None;
        // The file records visibility: a hidden layer opens unloaded.
        portable_layer.loaded = layer.is_visible();
        portable_layer.hidden = false;
        put(&mut element, META_LAYER, serde_json::to_value(portable_layer)?);
        if let Some(folder) = folder_name {
            put(&mut element, META_FOLDER, folder);
        }
        tag_section(&mut element, MemberKind::Layer, layer.section);
        put_quality(&mut element, layer.quality.as_ref());
        layers.push(element);
    }
    // The layers still sit inside this "Designs" composite element regardless
    // of section - that is the file's container, not the tag.
    let mut element = omf_crate::Element::new("Designs", omf_crate::Composite::new(layers));
    put(&mut element, META_KIND, "designs");
    put(&mut element, META_RESERVE_FIELDS, serde_json::to_value(document.reserve_fields())?);
    let mut solids = document.solids().to_vec();
    for bench in solids.iter_mut().flat_map(|solid| solid.blasting.benches.iter_mut().chain(&mut solid.blasting.dig_strips)) {
        bench.cut_layer = bench.cut_layer.map(|id| crate::model::LayerId(id.0 & LOCAL_MASK));
        if let Some(layer) = &mut bench.planning_layer {
            layer.id.0 &= LOCAL_MASK;
        }
        bench.cuts = bench
            .cuts
            .iter()
            .map(|object| object.with_id_and_layer(crate::model::ObjectId(object.id().0 & LOCAL_MASK), crate::model::LayerId(object.layer().0 & LOCAL_MASK)))
            .collect();
    }
    put(&mut element, META_SOLIDS, serde_json::to_value(solids)?);
    if !document.haulage().is_pristine() {
        put(&mut element, META_HAULAGE, serde_json::to_value(document.haulage().local_copy())?);
    }
    let schedule = document.schedule();
    if !schedule.is_pristine() {
        put(
            &mut element,
            META_SCHEDULE,
            serde_json::json!({ "version": SCHEDULE_METADATA_VERSION, "plan": serde_json::to_value(schedule)? }),
        );
        if let Some(saved) = document.saved_schedule() {
            put(&mut element, META_SCHEDULE_RESULT, saved.to_value()?);
        }
    }
    Ok(element)
}

/// Decode one [`META_SCHEDULE`] payload, or say why it could not be.
///
/// Every failure here is reported to the caller: the version, the shape and
/// the plan's own invariants (unique ids, unique names, positive rates,
/// resolvable class and agent references) are all things a silent default
/// would turn into wrong numbers further down the schedule.
fn read_schedule(value: serde_json::Value) -> std::result::Result<crate::model::schedule::SchedulePlan, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Payload {
        /// Read above, before the plan, so that a payload of another shape is
        /// refused with the version as the reason. Declared here only because
        /// `deny_unknown_fields` would otherwise reject the key it was read
        /// from.
        #[allow(dead_code, reason = "checked before deserializing; the field exists so deny_unknown_fields accepts the key")]
        version: u64,
        plan: crate::model::schedule::SchedulePlan,
    }

    // The version is read before the plan: another version is another shape,
    // and `deny_unknown_fields` would refuse it with a serde complaint about
    // some field rather than with the reason.
    let version = value.get("version").and_then(serde_json::Value::as_u64);
    if version != Some(SCHEDULE_METADATA_VERSION) {
        return Err(tr!(
            "err-omf-schedule-format-unsupported",
            found = version.map_or_else(|| tr!("err-omf-schedule-format-unstated"), |version| version.to_string()),
            supported = SCHEDULE_METADATA_VERSION.to_string()
        ));
    }
    let payload: Payload = serde_json::from_value(value).map_err(|error| error.to_string())?;
    let mut plan = payload.plan;
    plan.validate_loaded().map_err(|error| error.message())?;
    Ok(plan)
}

/// A design object's settings, in document order on its layer's element.
/// Geometry is not repeated here: it lives in the layer's `Lines` and `Points`
/// sets, whose [`DESIGN_OBJECT_ATTRIBUTE`] rows name the object they belong to.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DesignRecord {
    Point {
        id: u64,
        color: ObjectColor,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
    },
    /// Vertices, bulges and closure come from the object's run of segments.
    Polyline {
        id: u64,
        color: ObjectColor,
        fill: FillStyle,
        line_weight: f32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
    },
    /// The segments are only a tessellated ring for other readers; the exact
    /// centre and radius are here.
    Circle {
        id: u64,
        color: ObjectColor,
        fill: FillStyle,
        line_weight: f32,
        center: DVec3,
        radius: f64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
    },
    Text {
        id: u64,
        color: ObjectColor,
        content: String,
        height: f64,
        rotation: f64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
    },
    /// Its string comes from the object's run of segments, always closed;
    /// what it is designed with, and its benches as worked out, are here.
    PitDesign {
        id: u64,
        color: ObjectColor,
        line_weight: f32,
        pit: Box<crate::model::pit_design::object::PitObject>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
    },
}

/// One layer's objects as a composite of at most two elements: every polyline
/// and circle in one `Lines` set, every point and text in one `Points` set.
/// Polyline `i` owns vertices `b..b+n` and the segments `[b+k, b+k+1]`, plus
/// `[b+n-1, b]` when closed - so closure is read back from the segments. A
/// segment's `Bulge` (written only when some bulge is non-zero) is the DXF
/// bulge of the vertex it starts at.
fn write_design_layer<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, document: &Document, layer: &Layer) -> Result<(Vec<omf_crate::Element>, Vec<DesignRecord>)> {
    use omf_crate::{Attribute, Element, LineSet, Location, PointSet};
    const LOCAL_MASK: u64 = u32::MAX as u64;

    let mut records = Vec::new();
    let (mut line_vertices, mut segments, mut segment_objects, mut bulges) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut point_vertices, mut point_objects) = (Vec::new(), Vec::new());
    for object in document.objects().iter().filter(|object| object.layer() == layer.id) {
        let id = object.id().0 & LOCAL_MASK;
        let color = object.color();
        let hidden = document.is_object_hidden(object.id());
        match object {
            Object::Point { pos, .. } => {
                point_vertices.push(pos.to_array());
                point_objects.push(Some(id as i64));
                records.push(DesignRecord::Point { id, color, hidden });
            }
            Object::Text {
                pos, content, height, rotation, ..
            } => {
                point_vertices.push(pos.to_array());
                point_objects.push(Some(id as i64));
                records.push(DesignRecord::Text {
                    id,
                    color,
                    content: content.clone(),
                    height: *height,
                    rotation: *rotation,
                    hidden,
                });
            }
            Object::Polyline {
                verts, closed, fill, line_weight, ..
            } => {
                if verts.len() < 2 {
                    bail!(tr!("err-omf-polyline-too-few-vertices", id = id.to_string(), layer = layer.name.to_string()));
                }
                let first = line_vertices.len() as u32;
                let count = verts.len() as u32;
                line_vertices.extend(verts.iter().map(|vertex| vertex.pos.to_array()));
                segments.extend((0..count - 1).map(|index| [first + index, first + index + 1]));
                if *closed {
                    segments.push([first + count - 1, first]);
                }
                let segment_count = if *closed { verts.len() } else { verts.len() - 1 };
                bulges.extend(verts[..segment_count].iter().map(|vertex| Some(vertex.bulge)));
                segment_objects.extend(std::iter::repeat_n(Some(id as i64), segment_count));
                records.push(DesignRecord::Polyline {
                    id,
                    color,
                    fill: *fill,
                    line_weight: *line_weight,
                    hidden,
                });
            }
            Object::PitDesign { verts, line_weight, pit, .. } => {
                if verts.len() < 3 {
                    bail!(tr!("err-omf-polyline-too-few-vertices", id = id.to_string(), layer = layer.name.to_string()));
                }
                let first = line_vertices.len() as u32;
                let count = verts.len() as u32;
                line_vertices.extend(verts.iter().map(|vertex| vertex.pos.to_array()));
                segments.extend((0..count - 1).map(|index| [first + index, first + index + 1]));
                segments.push([first + count - 1, first]);
                bulges.extend(verts.iter().map(|vertex| Some(vertex.bulge)));
                segment_objects.extend(std::iter::repeat_n(Some(id as i64), verts.len()));
                records.push(DesignRecord::PitDesign {
                    id,
                    color,
                    line_weight: *line_weight,
                    pit: pit.clone(),
                    hidden,
                });
            }
            // OMF has no arc primitive, so other readers see a tessellated ring.
            Object::Circle {
                center,
                radius,
                fill,
                line_weight,
                ..
            } => {
                let first = line_vertices.len() as u32;
                line_vertices.extend((0..CIRCLE_EXPORT_SEGMENTS).map(|step| {
                    let angle = std::f64::consts::TAU * (f64::from(step) / f64::from(CIRCLE_EXPORT_SEGMENTS));
                    [center.x + radius * angle.cos(), center.y + radius * angle.sin(), center.z]
                }));
                segments.extend((0..CIRCLE_EXPORT_SEGMENTS).map(|step| [first + step, first + (step + 1) % CIRCLE_EXPORT_SEGMENTS]));
                bulges.extend(std::iter::repeat_n(None, CIRCLE_EXPORT_SEGMENTS as usize));
                segment_objects.extend(std::iter::repeat_n(Some(id as i64), CIRCLE_EXPORT_SEGMENTS as usize));
                records.push(DesignRecord::Circle {
                    id,
                    color,
                    fill: *fill,
                    line_weight: *line_weight,
                    center: *center,
                    radius: *radius,
                    hidden,
                });
            }
        }
    }

    let mut elements = Vec::new();
    if !segments.is_empty() {
        let mut lines = Element::new("Lines", LineSet::new(writer.array_vertices(line_vertices)?, writer.array_segments(segments)?));
        lines.color = Some(rgba8(layer.color));
        lines.attributes.push(Attribute::from_numbers(
            DESIGN_OBJECT_ATTRIBUTE,
            Location::Primitives,
            writer.array_numbers(segment_objects)?,
        ));
        if bulges.iter().flatten().any(|bulge| *bulge != 0.0) {
            lines
                .attributes
                .push(Attribute::from_numbers(DESIGN_BULGE_ATTRIBUTE, Location::Primitives, writer.array_numbers(bulges)?));
        }
        put(&mut lines, META_KIND, "design_lines");
        elements.push(lines);
    }
    if !point_vertices.is_empty() {
        let mut points = Element::new("Points", PointSet::new(writer.array_vertices(point_vertices)?));
        points.color = Some(rgba8(layer.color));
        points
            .attributes
            .push(Attribute::from_numbers(DESIGN_OBJECT_ATTRIBUTE, Location::Vertices, writer.array_numbers(point_objects)?));
        put(&mut points, META_KIND, "design_points");
        elements.push(points);
    }
    Ok((elements, records))
}

fn write_triangulation<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, triangulation: &OpenTriangulation) -> Result<omf_crate::Element> {
    let mesh = &triangulation.mesh;
    let vertices = mesh.vertices().iter().map(|vertex| vertex.as_array());
    let triangles = mesh.face_vertex_indices_iter().map(|face| face.map(|index| index as u32));
    let geometry = omf_crate::Surface::new(writer.array_vertices(vertices)?, writer.array_triangles(triangles)?);
    Ok(triangulation_element(triangulation, geometry.into()))
}

/// Everything about a triangulation's element except its arrays.
fn triangulation_element(triangulation: &OpenTriangulation, geometry: omf_crate::Geometry) -> omf_crate::Element {
    let mut element = omf_crate::Element::new(triangulation.name.clone(), geometry);
    element.color = Some(rgba8(triangulation.color));
    put(&mut element, META_KIND, "triangulation");
    put_item_identity(
        &mut element,
        triangulation.id.0,
        triangulation.state.source_name.as_deref(),
        triangulation.state.source_format.as_deref(),
        "surface",
    );
    // The geometry version travels with the element as a UUID string, so a
    // reopen - and an eviction, whose backing is these same bytes - hands
    // back the version that left.
    put(&mut element, META_GEOMETRY, json!({ "version": triangulation.geometry.0.to_string() }));
    put(
        &mut element,
        META_STYLE,
        json!({
            "loaded": triangulation.state.is_visible(),
            "color": triangulation.color,
            "line_color": triangulation.line_color,
            "line_weight": triangulation.line_weight,
            "raster_opacity": triangulation.raster_opacity,
            "raster_texture_id": triangulation.raster_texture.map(|id| id.0),
        }),
    );
    put_quality(&mut element, triangulation.quality.as_ref());
    element
}

fn write_point_cloud<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, cloud: &OpenPointCloud) -> Result<omf_crate::Element> {
    let geometry = omf_crate::PointSet::new(writer.array_vertices(cloud.points.iter().map(|point| point.to_array()))?);
    let mut attributes = Vec::new();
    if let Some(colors) = cloud.colors.as_ref().filter(|colors| colors.len() == cloud.points.len()) {
        attributes.push(omf_crate::Attribute::from_colors(
            "Color",
            omf_crate::Location::Vertices,
            writer.array_colors(colors.iter().map(|color| Some(color.to_le_bytes())))?,
        ));
    }
    if let Some(codes) = cloud.classifications.as_ref().filter(|codes| codes.len() == cloud.points.len()) {
        attributes.push(write_point_classification(writer, codes)?);
    }
    Ok(point_cloud_element(cloud, geometry.into(), attributes))
}

/// Everything about a point cloud's element except its arrays.
fn point_cloud_element(cloud: &OpenPointCloud, geometry: omf_crate::Geometry, attributes: Vec<omf_crate::Attribute>) -> omf_crate::Element {
    let mut element = omf_crate::Element::new(cloud.name.clone(), geometry);
    element.color = Some(rgba8(cloud.color));
    element.attributes = attributes;
    put(&mut element, META_KIND, "point_cloud");
    put_item_identity(
        &mut element,
        cloud.id.0,
        cloud.state.source_name.as_deref(),
        cloud.state.source_format.as_deref(),
        "point-set",
    );
    put(
        &mut element,
        META_STYLE,
        json!({ "loaded": cloud.state.is_visible(), "color": cloud.color, "point_size": cloud.point_size }),
    );
    element
}

/// Write ASPRS point classifications as an OMF category attribute.
///
/// Only the codes the cloud actually uses become categories, so the indices
/// stay narrow and the names list stays short. The ASPRS code itself travels in
/// the same `Incline category code` sidecar the block-model writer uses, which
/// is what lets a round-trip recover codes rather than category positions, and
/// the gradient carries the colours the classification view draws so other
/// applications show the same cloud.
fn write_point_classification<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, codes: &[u8]) -> Result<omf_crate::Attribute> {
    use crate::model::point_cloud::{classification_color, classification_name};

    let mut seen = [false; 256];
    for code in codes {
        seen[usize::from(*code)] = true;
    }
    let used: Vec<u8> = (0..=u8::MAX).filter(|code| seen[usize::from(*code)]).collect();
    let mut lookup = [0u32; 256];
    for (index, code) in used.iter().enumerate() {
        lookup[usize::from(*code)] = index as u32;
    }
    let names = used
        .iter()
        .map(|code| classification_name(*code).map_or_else(|| tr!("err-omf-class-name", code = code.to_string()), str::to_owned))
        .collect::<Vec<_>>();
    let original_codes = omf_crate::Attribute::from_numbers(
        "Incline category code",
        omf_crate::Location::Categories,
        writer.array_numbers(used.iter().map(|code| Some(i64::from(*code))))?,
    );
    let gradient = writer.array_gradient(used.iter().map(|code| classification_color(*code).to_le_bytes()))?;
    let indices = writer.array_indices(codes.iter().map(|code| Some(lookup[usize::from(*code)])))?;
    let names = writer.array_names(names)?;
    Ok(omf_crate::Attribute::from_categories(
        POINT_CLASSIFICATION_ATTRIBUTE,
        omf_crate::Location::Vertices,
        indices,
        names,
        Some(gradient),
        [original_codes],
    ))
}

/// Attribute name the classification column round-trips under.
const POINT_CLASSIFICATION_ATTRIBUTE: &str = "Classification";

/// Write a numeric attribute, carrying its colormap when it has one.
///
/// Both colormap kinds are stored in exactly OMF's shape, so this is a copy
/// rather than a conversion. Boundaries and the range are written as `f64` to
/// match the `f64` values alongside them, which the standard requires the types
/// to agree on - [`BlockModelData`] decodes every numeric column to `f64`, so
/// that is the only honest choice.
fn write_number_attribute<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    name: &str,
    location: omf_crate::Location,
    values: omf_crate::Array<omf_crate::array_type::Number>,
    transfer: Option<&ColorTransferFunction>,
) -> Result<omf_crate::Attribute> {
    match transfer {
        Some(ColorTransferFunction::Discrete { boundaries, gradient }) if !boundaries.is_empty() && gradient.len() == boundaries.len() + 1 => {
            let boundaries = writer.array_boundaries(boundaries.iter().map(|boundary| {
                if boundary.inclusive {
                    omf_crate::data::Boundary::LessEqual(boundary.value)
                } else {
                    omf_crate::data::Boundary::Less(boundary.value)
                }
            }))?;
            let gradient = writer.array_gradient(gradient.iter().map(|color| rgba8(*color)))?;
            Ok(omf_crate::Attribute::from_numbers_discrete_colormap(
                name.to_owned(),
                location,
                values,
                boundaries,
                gradient,
            ))
        }
        Some(ColorTransferFunction::Continuous { range, gradient }) if !gradient.is_empty() => {
            let gradient = writer.array_gradient(gradient.iter().map(|color| rgba8(*color)))?;
            Ok(omf_crate::Attribute::from_numbers_continuous_colormap(name.to_owned(), location, values, *range, gradient))
        }
        // A `Category` colormap on a numeric column, or a malformed one, has
        // nothing valid to say here.
        _ => Ok(omf_crate::Attribute::from_numbers(name.to_owned(), location, values)),
    }
}

/// One RGBA per category, in `codes` order, ready for `Category.gradient`.
fn category_gradient(variable: &crate::model::formats::block_model_data::BlockVariable, codes: &[u32], transfer: Option<&ColorTransferFunction>) -> Vec<[u8; 4]> {
    codes
        .iter()
        .map(|code| {
            let color = match transfer {
                Some(ColorTransferFunction::Category { gradient }) => gradient.get(code).copied(),
                _ => None,
            }
            .or_else(|| variable.category_colors.get(code).copied())
            .unwrap_or([0.72, 0.72, 0.75, 1.0]);
            rgba8(color)
        })
        .collect()
}

/// An OMF `NumberColormap` as an Incline Design colormap. A move, not a translation:
/// gradients are kept whole (the render side caps its own working copy) and
/// boundary inclusiveness is preserved.
fn read_number_colormap<R: omf_crate::file::ReadAt>(reader: &omf_crate::file::Reader<R>, colormap: &omf_crate::NumberColormap) -> Result<ColorTransferFunction> {
    match colormap {
        omf_crate::NumberColormap::Continuous { range, gradient } => {
            let gradient = collect_results(reader.array_gradient(gradient)?)?.into_iter().map(linear_rgba).collect::<Vec<_>>();
            if gradient.is_empty() {
                bail!(tr!("err-omf-continuous-colour-map-empty"));
            }
            Ok(ColorTransferFunction::Continuous {
                range: number_range_bounds(range),
                gradient,
            })
        }
        omf_crate::NumberColormap::Discrete { boundaries, gradient } => {
            let gradient = collect_results(reader.array_gradient(gradient)?)?.into_iter().map(linear_rgba).collect::<Vec<_>>();
            let boundaries = read_boundaries(reader, boundaries)?;
            if boundaries.is_empty() {
                bail!(tr!("err-omf-discrete-colour-map-no-boundaries"));
            }
            if gradient.len() != boundaries.len() + 1 {
                bail!(tr!(
                    "err-omf-discrete-colour-map-mismatch",
                    colours = gradient.len().to_string(),
                    boundaries = boundaries.len().to_string()
                ));
            }
            Ok(ColorTransferFunction::Discrete { boundaries, gradient })
        }
    }
}

/// A colormap's range as `f64`. Dates and date-times become their numeric epoch
/// offsets, matching how `array_numbers().try_into_f64()` decodes the values the
/// range describes.
fn number_range_bounds(range: &omf_crate::NumberRange) -> (f64, f64) {
    match range {
        omf_crate::NumberRange::Float { min, max } => (*min, *max),
        omf_crate::NumberRange::Integer { min, max } => (*min as f64, *max as f64),
        omf_crate::NumberRange::Date { min, max } => (omf_crate::date_time::date_to_f64(*min), omf_crate::date_time::date_to_f64(*max)),
        omf_crate::NumberRange::DateTime { min, max } => (min.timestamp() as f64, max.timestamp() as f64),
    }
}

fn read_boundaries<R: omf_crate::file::ReadAt>(reader: &omf_crate::file::Reader<R>, array: &omf_crate::Array<omf_crate::array_type::Boundary>) -> Result<Vec<Boundary>> {
    let boundaries = reader.array_boundaries(array)?;
    // Integer boundaries refuse the f64 cast, so fall back rather than losing
    // the colormap entirely.
    let decoded = match boundaries.try_into_f64() {
        Ok(iter) => collect_results(iter)?,
        Err(_) => collect_results(reader.array_boundaries(array)?.try_into_i64()?)?
            .into_iter()
            .map(|boundary| boundary.map(|value| value as f64))
            .collect(),
    };
    Ok(decoded
        .into_iter()
        .enumerate()
        .map(|(index, boundary)| Boundary {
            id: index as u64 + 1,
            value: boundary.value(),
            inclusive: boundary.is_inclusive(),
        })
        .collect())
}

/// A block model's arrays are written with dictionary encoding: categories,
/// grid indices, densities and the like repeat across neighbouring blocks, and
/// on a model of a hundred million blocks it took the file from 274 MB to 112
/// MB and opened it faster. The setting is put back for what follows.
fn write_block_model<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, open: &OpenBlockModel) -> Result<omf_crate::Element> {
    let previous = writer.dictionary_encoding();
    writer.set_dictionary_encoding(true);
    let element = write_block_model_arrays(writer, open);
    writer.set_dictionary_encoding(previous);
    element
}

/// A block model's blocks as freeform sub-blocks of one parent spanning it:
/// any blocks at all, as many as are shown.
fn freeform_geometry<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    open: &OpenBlockModel,
    orient: omf_crate::Orient3,
    selected: &RenderableBlockIndices,
    lower: DVec3,
    extent: DVec3,
) -> Result<omf_crate::BlockModel> {
    let blocks = open.blocks.as_ref();
    let subblocks = selected.iter().map(|index| {
        let block = blocks.get(index).expect("every selected block was checked above");
        // Normalizing by `extent` should land boundary blocks exactly on
        // 0.0/1.0, but float rounding can push a corner a hair outside
        // that range, which OMF's strict validation rejects.
        let min = ((block.lower - lower) / extent).clamp(DVec3::ZERO, DVec3::ONE);
        let max = ((block.upper - lower) / extent).clamp(DVec3::ZERO, DVec3::ONE);
        ([0, 0, 0], [min.x, min.y, min.z, max.x, max.y, max.z])
    });
    Ok(omf_crate::BlockModel::with_freeform_subblocks(
        orient,
        omf_crate::Grid3::from_size_and_count(extent.to_array(), [1, 1, 1]),
        writer.array_freeform_subblocks(subblocks)?,
    ))
}

fn write_block_model_arrays<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, open: &OpenBlockModel) -> Result<omf_crate::Element> {
    let model = &open.model;
    let lower = model.metadata.lower;
    let upper = model.metadata.upper;
    let extent = upper - lower;
    if !extent.is_finite() || extent.min_element() <= 0.0 {
        bail!(tr!("err-omf-block-model-invalid-bounds", name = open.name.to_string()));
    }
    let selected = open.renderable_block_indices.as_ref();
    if selected.len() == 0 {
        bail!(tr!("err-omf-block-model-no-blocks", name = open.name.to_string()));
    }
    if let Some(index) = selected.iter().find(|&index| index >= open.blocks.len()) {
        bail!(tr!("err-omf-block-model-missing-block", name = open.name.to_string(), index = index.to_string()));
    }
    let rotation = model.rotation();
    let orient = omf_crate::Orient3::new(
        model.local_to_world(lower).to_array(),
        rotation.x_axis.to_array(),
        rotation.y_axis.to_array(),
        rotation.z_axis.to_array(),
    );
    // A regular model whose every block is shown is written as the grid it
    // is, its values on the blocks themselves: read back, it is regular
    // still, and holds no bounds for each block.
    let regular = match (open.blocks.as_ref(), selected) {
        (BlockBoundsSource::Regular(grid), RenderableBlockIndices::All(count)) if !model.metadata.is_irregular && *count == model.metadata.n_blocks => grid.row_major(),
        _ => None,
    };
    let (geometry, location) = match regular {
        Some((dims, cell)) => (
            omf_crate::BlockModel::new(orient, omf_crate::Grid3::from_size_and_count(cell.to_array(), dims.map(|count| count as u32))),
            omf_crate::Location::Primitives,
        ),
        None => (freeform_geometry(writer, open, orient, selected, lower, extent)?, omf_crate::Location::Subblocks),
    };
    let mut element = omf_crate::Element::new(open.name.clone(), geometry);
    element.color = Some(rgba8(open.color));
    for variable in &model.metadata.variables {
        let Some(values) = model.shared_numeric_values(&variable.name) else {
            continue;
        };
        if variable.strings.is_empty() {
            let selected_values = selected.iter().map(|index| values.checked(index).filter(|value| value.is_finite()));
            let numbers = writer.array_numbers(selected_values)?;
            element
                .attributes
                .push(write_number_attribute(writer, &variable.name, location, numbers, open.color_transfers.get(&variable.name))?);
        } else {
            let codes = variable.strings.keys().copied().collect::<Vec<_>>();
            let code_to_index = codes.iter().enumerate().map(|(index, code)| (*code, index as u32)).collect::<BTreeMap<_, _>>();
            let indices = selected.iter().map(|index| {
                values
                    .checked(index)
                    .filter(|value| value.is_finite() && value.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(value))
                    .and_then(|value| code_to_index.get(&(value as u32)).copied())
            });
            let names = codes.iter().map(|code| variable.strings.get(code).cloned().unwrap_or_else(|| code.to_string()));
            let original_codes = omf_crate::Attribute::from_numbers(
                "Incline category code",
                omf_crate::Location::Categories,
                writer.array_numbers(codes.iter().map(|code| Some(i64::from(*code))))?,
            );
            // One colour per name, in the same order - OMF's `gradient` is
            // exactly Incline Design's per-category ramp, so other applications see
            // the colours the user chose rather than inventing their own.
            let gradient = category_gradient(variable, &codes, open.color_transfers.get(&variable.name));
            let indices = writer.array_indices(indices)?;
            let names = writer.array_names(names)?;
            element.attributes.push(omf_crate::Attribute::from_categories(
                variable.name.clone(),
                location,
                indices,
                names,
                Some(writer.array_gradient(gradient)?),
                [original_codes],
            ));
        }
    }
    put(&mut element, META_KIND, "block_model");
    put_item_identity(
        &mut element,
        open.id.0,
        open.state.source_name.as_deref(),
        open.state.source_format.as_deref(),
        "block-model",
    );
    put(
        &mut element,
        META_STYLE,
        json!({
            "loaded": open.state.is_visible(),
            "color": open.color,
            "slice": open.slice,
            "active_color_variable": open.active_color_variable,
            "hide_empty_color_values": open.hide_empty_color_values,
            "reserve_mapping": open.reserve_mapping,
            "reserve_included": open.included_in_reserves,
        }),
    );
    Ok(element)
}

/// Write a prismoid grid as standard OMF elements under one composite: the
/// roof and the floor as grid surfaces on the one lattice, each carrying the
/// active-cell mask, and the walls round the active cells as a surface. The
/// cells masked by hand, when any is, and the cell values ride on the roof,
/// each set of values with its unit.
fn write_prismoid_grid<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, open: &OpenPrismoidGrid) -> Result<omf_crate::Element> {
    open.grid.check().with_context(|| tr!("err-omf-prismoid-grid", name = open.name.clone()))?;
    prismoid_grid_element(writer, open)
}

/// The elements of a grid already checked, as [`write_prismoid_grid`] writes.
fn prismoid_grid_element<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, open: &OpenPrismoidGrid) -> Result<omf_crate::Element> {
    use omf_crate::{Attribute, Element, GridSurface, Location, Orient2, Surface};

    let grid = &open.grid;
    let lattice = &grid.lattice;
    let horizontal = |plan: DVec2| [plan.x, plan.y, 0.0];
    let orient = Orient2::new(horizontal(lattice.origin), horizontal(lattice.u), horizontal(lattice.v));
    let color = Some(rgba8(open.color));
    let cells = lattice_grid(writer, lattice)?;
    let part = |writer: &mut omf_crate::file::Writer<W>, role: &str, part_kind: &str, heights: &[f64]| -> Result<Element> {
        let surface = GridSurface::new(orient, cells.clone(), Some(writer.array_scalars(heights.iter().copied())?));
        let mut element = Element::new(format!("{} {role}", open.name), surface);
        element.color = color;
        let mask = writer.array_booleans(grid.active.iter().map(|active| Some(*active)))?;
        element.attributes.push(Attribute::from_booleans("active", Location::Primitives, mask));
        put(&mut element, META_KIND, part_kind);
        Ok(element)
    };
    let mut roof = part(writer, "roof", "prismoid_roof", &grid.roof)?;
    // Only when used: a grid without hand masks writes as before.
    if grid.masked.contains(&true) {
        let masked = writer.array_booleans(grid.masked.iter().map(|masked| Some(*masked)))?;
        roof.attributes.push(Attribute::from_booleans("masked", Location::Primitives, masked));
    }
    for cell_values in &grid.cell_values {
        let values = writer.array_numbers(cell_values.values.iter().map(|value| value.filter(|value| value.is_finite())))?;
        let mut attribute = Attribute::from_numbers(cell_values.name.clone(), Location::Primitives, values);
        attribute.units.clone_from(&cell_values.unit);
        if cell_values.role == CellValueRole::Density {
            attribute.metadata.insert(META_ROLE.to_owned(), "density".into());
        }
        roof.attributes.push(attribute);
    }
    let mut parts = vec![roof, part(writer, "floor", "prismoid_floor", &grid.floor)?];
    let (vertices, triangles) = grid.outline_walls();
    if !triangles.is_empty() {
        let walls = Surface::new(writer.array_vertices(vertices.iter().map(|vertex| vertex.to_array()))?, writer.array_triangles(triangles)?);
        let mut outline = Element::new(format!("{} outline", open.name), walls);
        outline.color = color;
        put(&mut outline, META_KIND, "prismoid_outline");
        parts.push(outline);
    }
    // Only when something is cut, as the masks: the kept faces of the cut
    // cells, in the outline's frame (world plan, elevations).
    let cut = &grid.cut;
    if !cut.is_empty() {
        let world = |plan: DVec2| lattice.origin + lattice.u * plan.x + lattice.v * plan.y;
        let vertices = cut.points.iter().map(|point| world(point.plan).extend(point.roof).to_array());
        let surface = Surface::new(writer.array_vertices(vertices)?, writer.array_triangles(cut.triangles.clone())?);
        let mut cut_element = Element::new(format!("{} cut", open.name), surface);
        cut_element.color = color;
        let floors = writer.array_numbers(cut.points.iter().map(|point| Some(point.floor)))?;
        cut_element.attributes.push(Attribute::from_numbers("cut_floor", Location::Vertices, floors));
        let cells = cut
            .cells
            .iter()
            .enumerate()
            .flat_map(|(index, cell)| std::iter::repeat_n(Some(f64::from(*cell)), (cut.starts[index + 1] - cut.starts[index]) as usize));
        let cells = writer.array_numbers(cells)?;
        cut_element.attributes.push(Attribute::from_numbers("cut_prismoid", Location::Primitives, cells));
        put(&mut cut_element, META_KIND, "prismoid_cut");
        parts.push(cut_element);
    }
    let mut element = Element::new(open.name.clone(), omf_crate::Composite::new(parts));
    element.color = color;
    put(&mut element, META_KIND, "prismoid_grid");
    put_item_identity(
        &mut element,
        open.id.0,
        open.state.source_name.as_deref(),
        open.state.source_format.as_deref(),
        "prismoid_grid",
    );
    let mut style = json!({ "loaded": open.state.is_visible(), "color": open.color });
    // Only a choice: a grid left on its thickness writes as before.
    if open.color_by != PrismoidColorBy::default() {
        style["color_by"] = serde_json::to_value(&open.color_by)?;
    }
    if open.shaded {
        style["shaded"] = json!(true);
    }
    put(&mut element, META_STYLE, style);
    if let Some(stratum) = &open.stratum {
        put(&mut element, META_STRATUM, serde_json::to_value(stratum)?);
    }
    if let Some(record) = &open.built_from {
        put(&mut element, META_BUILT_FROM, serde_json::to_value(record)?);
    }
    Ok(element)
}

/// A lattice's cell sizes as a regular grid where they allow one.
fn lattice_grid<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, lattice: &Lattice) -> Result<omf_crate::Grid2> {
    if lattice.is_regular() {
        let count = [u32::try_from(lattice.columns())?, u32::try_from(lattice.rows())?];
        return Ok(omf_crate::Grid2::from_size_and_count([lattice.u_sizes[0], lattice.v_sizes[0]], count));
    }
    Ok(omf_crate::Grid2::from_arrays(
        writer.array_scalars(lattice.u_sizes.iter().copied())?,
        writer.array_scalars(lattice.v_sizes.iter().copied())?,
    ))
}

/// Write a drillhole dataset as three standard OMF elements under one
/// composite, each holding every hole: collars as a point set, survey traces
/// as one line set, and intervals as one line set whose segments are the
/// intervals themselves. Every row carries a `Hole` category naming its hole,
/// so the dataset regroups exactly, and the arrays are the only copy of the
/// data. Metadata holds what the arrays cannot, such as corrections, never
/// a second copy of a row.
///
/// `readings` is the readings child already copied out of the archive the set
/// was read from, in place of encoding them again.
fn write_drill_holes<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    open: &OpenDrillHoleDataset,
    readings: Option<omf_crate::Element>,
) -> Result<Option<omf_crate::Element>> {
    use omf_crate::{Attribute, Element, LineSet, Location, PointSet};

    let holes = &open.dataset.holes;
    if holes.is_empty() {
        return Ok(None);
    }
    let hole_names = holes.iter().map(|hole| hole.dhid.clone()).collect::<Vec<_>>();
    let hole_category = |writer: &mut omf_crate::file::Writer<W>, location, rows: &dyn Fn(&DrillHole) -> usize| -> Result<Attribute> {
        let indices = holes.iter().enumerate().flat_map(|(index, hole)| std::iter::repeat_n(Some(index as u32), rows(hole)));
        Ok(Attribute::from_categories(
            DRILL_HOLE_ATTRIBUTE,
            location,
            writer.array_indices(indices)?,
            writer.array_names(hole_names.iter().cloned())?,
            None,
            [],
        ))
    };

    let mut collars = Element::new("Collars", PointSet::new(writer.array_vertices(holes.iter().map(|hole| hole.collar.to_array()))?));
    collars.attributes.push(hole_category(writer, Location::Vertices, &|_| 1)?);
    collars.attributes.push(Attribute::from_numbers(
        "Diameter",
        Location::Vertices,
        writer.array_numbers(holes.iter().map(|hole| hole.diameter.filter(|diameter| diameter.is_finite())))?,
    ));
    // Only where a hole has one: blast patterns and bare sets carry none.
    if holes.iter().any(|hole| hole.total_depth.is_some()) {
        collars.attributes.push(Attribute::from_numbers(
            "Total depth",
            Location::Vertices,
            writer.array_numbers(holes.iter().map(|hole| hole.total_depth.filter(|depth| depth.is_finite())))?,
        ));
    }
    put(&mut collars, META_KIND, "drillhole_collars");

    let mut segments = Vec::new();
    let mut first = 0u32;
    for hole in holes {
        let count = hole.trace.len() as u32;
        segments.extend((1..count).map(|index| [first + index - 1, first + index]));
        first += count;
    }
    let mut traces = Element::new(
        "Traces",
        LineSet::new(
            writer.array_vertices(holes.iter().flat_map(|hole| hole.trace.iter().map(|station| station.position.to_array())))?,
            writer.array_segments(segments)?,
        ),
    );
    traces.attributes.push(hole_category(writer, Location::Vertices, &|hole| hole.trace.len())?);
    traces.attributes.push(Attribute::from_numbers(
        "Measured depth",
        Location::Vertices,
        writer.array_numbers(holes.iter().flat_map(|hole| hole.trace.iter().map(|station| Some(station.depth))))?,
    ));
    put(&mut traces, META_KIND, "drillhole_traces");

    // Interval ends are placed on the trace so other applications draw each
    // interval where it lies; `From` and `To` remain the authority.
    let interval_count = holes.iter().map(|hole| hole.intervals.len()).sum::<usize>();
    let ends = holes.iter().flat_map(|hole| {
        hole.intervals
            .iter()
            .flat_map(|interval| [interval.from, interval.to].map(|depth| hole.position_at_depth(depth).filter(|position| position.is_finite()).unwrap_or(hole.collar).to_array()))
    });
    let mut intervals = Element::new(
        "Intervals",
        LineSet::new(
            writer.array_vertices(ends)?,
            writer.array_segments((0..interval_count as u32).map(|index| [2 * index, 2 * index + 1]))?,
        ),
    );
    intervals.attributes.push(hole_category(writer, Location::Primitives, &|hole| hole.intervals.len())?);
    let all_intervals = || holes.iter().flat_map(|hole| hole.intervals.iter());
    intervals.attributes.push(Attribute::from_numbers(
        "From",
        Location::Primitives,
        writer.array_numbers(all_intervals().map(|interval| Some(interval.from)))?,
    ));
    intervals.attributes.push(Attribute::from_numbers(
        "To",
        Location::Primitives,
        writer.array_numbers(all_intervals().map(|interval| Some(interval.to)))?,
    ));
    let keys = all_intervals().flat_map(|interval| interval.values.keys()).collect::<BTreeSet<_>>();
    for key in keys {
        let values = || all_intervals().map(|interval| interval.values.get(key));
        let numeric = values().all(|value| !matches!(value, Some(DrillValue::Category(_))));
        if numeric {
            let numbers = writer.array_numbers(values().map(|value| match value {
                Some(DrillValue::Numeric(value)) if value.is_finite() => Some(*value),
                _ => None,
            }))?;
            intervals.attributes.push(Attribute::from_numbers(key.clone(), Location::Primitives, numbers));
        } else {
            // A column holding any text is categorical; a number that shares
            // one with text is kept as its text.
            let text = |value: &DrillValue| match value {
                DrillValue::Category(text) => text.clone(),
                DrillValue::Numeric(number) => number.to_string(),
            };
            let names = values().flatten().map(text).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
            let lookup = names.iter().enumerate().map(|(index, name)| (name.as_str(), index as u32)).collect::<BTreeMap<_, _>>();
            let indices = writer.array_indices(values().map(|value| value.and_then(|value| lookup.get(text(value).as_str()).copied())))?;
            intervals.attributes.push(Attribute::from_categories(
                key.clone(),
                Location::Primitives,
                indices,
                writer.array_names(names.iter().cloned())?,
                None,
                [],
            ));
        }
    }
    put(&mut intervals, META_KIND, "drillhole_intervals");

    let mut children = vec![collars, traces, intervals];
    if let Some(copied) = readings {
        children.push(copied);
    } else if let Some(readings) = open.dataset.geophysics.as_deref().filter(|readings| !readings.is_empty())
        && let Some(child) = write_drill_geophysics(writer, holes, readings)?
    {
        children.push(child);
    }

    let mut element = drill_holes_element(open, children);
    put_drill_data_metadata(&mut element, open)?;
    Ok(Some(element))
}

/// The metadata that comes from a dataset's data, written fresh from `open`:
/// ties, charges, render ranges, orientation sources, logged intervals,
/// corrections and derived columns. Shared by the encoding and the copying of
/// a resident dataset.
fn put_drill_data_metadata(element: &mut omf_crate::Element, open: &OpenDrillHoleDataset) -> Result<()> {
    let holes = &open.dataset.holes;
    let ties = open.dataset.stored_ties();
    if !ties.is_empty() {
        put(element, META_TIE_INS, serde_json::to_value(&ties)?);
    }
    if !open.dataset.charges.is_empty() {
        put(element, META_CHARGES, serde_json::to_value(open.dataset.stored_charges())?);
    }
    // Keyed by position in the collars, which is the dataset's hole order.
    let render_ranges = holes
        .iter()
        .enumerate()
        .filter(|(_, hole)| !hole.render_ranges.is_empty())
        .map(|(index, hole)| (index.to_string(), json!(hole.render_ranges)))
        .collect::<serde_json::Map<_, _>>();
    if !render_ranges.is_empty() {
        put(element, META_RENDER_RANGES, Value::Object(render_ranges));
    }
    let orientation_sources = holes
        .iter()
        .enumerate()
        .filter(|(_, hole)| hole.orientation_source != OrientationSource::Unknown)
        .map(|(index, hole)| Ok((index.to_string(), serde_json::to_value(hole.orientation_source)?)))
        .collect::<Result<serde_json::Map<_, _>>>()?;
    if !orientation_sources.is_empty() {
        put(element, META_ORIENTATION_SOURCES, Value::Object(orientation_sources));
    }
    let logged_intervals = holes
        .iter()
        .enumerate()
        .filter_map(|(index, hole)| {
            let pairs = hole
                .intervals
                .iter()
                .enumerate()
                .filter_map(|(slot, interval)| interval.logged.as_ref().map(|logged| json!([slot, logged])))
                .collect::<Vec<_>>();
            (!pairs.is_empty()).then(|| (index.to_string(), Value::Array(pairs)))
        })
        .collect::<serde_json::Map<_, _>>();
    if !logged_intervals.is_empty() {
        put(element, META_LOGGED_INTERVALS, Value::Object(logged_intervals));
    }
    if !open.dataset.corrections.is_empty() {
        put(element, META_CORRECTIONS, serde_json::to_value(&open.dataset.corrections)?);
    }
    if !open.dataset.derived_columns.is_empty() {
        put(element, META_DERIVED_COLUMNS, serde_json::to_value(&open.dataset.derived_columns)?);
    }
    Ok(())
}

/// A drillhole dataset's composite around its `children`, carrying what
/// belongs to the item rather than to its data: name, kind, identity and
/// style. Shared by the encoding and the copying of a dataset.
fn drill_holes_element(open: &OpenDrillHoleDataset, children: Vec<omf_crate::Element>) -> omf_crate::Element {
    let mut element = omf_crate::Element::new(open.name.clone(), omf_crate::Composite::new(children));
    put(&mut element, META_KIND, "drillhole_dataset");
    put_item_identity(
        &mut element,
        open.id.0,
        open.state.source_name.as_deref(),
        open.state.source_format.as_deref(),
        "drill-holes",
    );
    put(&mut element, META_STYLE, json!({ "loaded": open.state.is_visible(), "color": open.color }));
    element
}

/// What [`write_drill_geophysics`] saves about the readings: its curves, and
/// for each hole the runs of vertices with the source of each curve on them.
#[derive(Deserialize)]
struct SavedCurve {
    name: String,
    kind: Option<crate::model::geophysics::LogKind>,
}

#[derive(Deserialize)]
struct SavedSource {
    source: String,
    fitted: Option<(f64, f64)>,
}

#[derive(Deserialize)]
struct SavedRun {
    count: usize,
    start: f64,
    step: f64,
    sources: Vec<Option<SavedSource>>,
}

#[derive(Deserialize)]
struct SavedGeophysics {
    curves: Vec<SavedCurve>,
    holes: BTreeMap<String, Vec<SavedRun>>,
}

/// The saved description of a readings child, when it reads as one and its
/// runs add up to the child's vertices with a source slot for every curve.
/// No array is read. The reader and the copy of an unchanged set both ask it.
fn saved_geophysics(child: &omf_crate::Element) -> Result<SavedGeophysics> {
    let saved = SavedGeophysics::deserialize(child.metadata.get(META_GEOPHYSICS).unwrap_or(&Value::Null))?;
    let omf_crate::Geometry::PointSet(points) = &child.geometry else {
        bail!(tr!("err-omf-drillhole-geophysics-length-mismatch", name = child.name.clone()));
    };
    let runs = saved.holes.values().flatten();
    if runs.clone().any(|run| run.sources.len() != saved.curves.len()) || runs.map(|run| run.count).sum::<usize>() as u64 != points.vertices.item_count() {
        bail!(tr!("err-omf-drillhole-geophysics-length-mismatch", name = child.name.clone()));
    }
    Ok(saved)
}

/// One grid of a hole's readings: the depths `start + i * step` for `i` up to
/// `end`, shared by the curves whose own grids sit on that lattice.
struct GeophysicsRun<'a> {
    start: f64,
    step: f64,
    end: f64,
    traces: Vec<(usize, &'a crate::model::geophysics::LogTrace)>,
}

impl GeophysicsRun<'_> {
    fn count(&self) -> usize {
        ((self.end - self.start) / self.step).round() as usize + 1
    }
}

/// The readings of a drillhole dataset as a fourth child of its composite: a
/// point set with one vertex per grid sample, each curve a plain number
/// attribute on them, empty where it has no reading, and the hole as a
/// category. A sample's depth is not stored: the metadata gives each hole's
/// runs of vertices with their first depth and step, so a sample lies at
/// `start + i * step` along its hole. Nor is its position, which the hole's
/// trace gives; the vertices are all zero, and cost next to nothing once
/// compressed.
///
/// What is read back is what was held. A run's `sources` has, for each curve
/// the run carries, `{"source": name}`, with `"fitted": [offset, resolution]`
/// too for a curve of no kind, and null for a curve it lacks. A curve of no
/// kind is written as f32 when that holds every reading to within a quarter
/// of its resolution, else as f64; drawn curves always read back from f32. A
/// single sample keeps its own step: it opens a run of its own, and joins
/// another only when its step is that run's.
fn write_drill_geophysics<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    holes: &[DrillHole],
    geophysics: &crate::model::geophysics::Geophysics,
) -> Result<Option<omf_crate::Element>> {
    use omf_crate::{Attribute, Element, Location, PointSet};

    use crate::model::geophysics::LogKind;

    // The drawn curves first, then the others as the readings name them.
    let mut curves = Vec::<(String, Option<LogKind>)>::new();
    for kind in LogKind::ALL {
        if geophysics.holes().any(|(_, logs)| logs.trace(kind).is_some()) {
            let name = match kind {
                LogKind::Gamma => "Gamma",
                LogKind::LongDensity => "Long density",
                LogKind::ShortDensity => "Short density",
            };
            curves.push((name.to_owned(), Some(kind)));
        }
    }
    curves.extend(geophysics.curve_names().iter().map(|name| (name.clone(), None)));

    // Each hole's grids first; the arrays are then streamed from them, so a
    // save holds no second copy of the readings.
    let mut planned = Vec::<(u32, Vec<GeophysicsRun>)>::new();
    for (index, hole) in holes.iter().enumerate() {
        let Some(logs) = geophysics.hole(&hole.dhid) else {
            continue;
        };
        let mut runs = Vec::<GeophysicsRun>::new();
        for (slot, (name, kind)) in curves.iter().enumerate() {
            let Some(trace) = kind.map_or_else(|| logs.curve(name), |kind| logs.trace(kind)) else {
                continue;
            };
            let on_lattice = |run: &GeophysicsRun| {
                let offset = (trace.start_depth() - run.start) / run.step;
                (trace.step() - run.step).abs() <= 1e-9 * run.step && (offset - offset.round()).abs() <= 1e-6
            };
            match runs.iter_mut().find(|run| on_lattice(run)) {
                Some(run) => {
                    run.start = run.start.min(trace.start_depth());
                    run.end = run.end.max(trace.end_depth());
                    run.traces.push((slot, trace));
                }
                None => runs.push(GeophysicsRun {
                    start: trace.start_depth(),
                    step: trace.step(),
                    end: trace.end_depth(),
                    traces: vec![(slot, trace)],
                }),
            }
        }
        if !runs.is_empty() {
            planned.push((index as u32, runs));
        }
    }
    if planned.is_empty() {
        return Ok(None);
    }
    let grids = planned
        .iter()
        .map(|(index, runs)| {
            let described = runs
                .iter()
                .map(|run| {
                    let sources = (0..curves.len())
                        .map(|curve| {
                            run.traces
                                .iter()
                                .find(|(held, _)| *held == curve)
                                .map_or(Value::Null, |(_, trace)| match trace.fitted_scale() {
                                    Some((offset, resolution)) => json!({ "source": trace.source(), "fitted": [offset, resolution] }),
                                    None => json!({ "source": trace.source() }),
                                })
                        })
                        .collect::<Vec<_>>();
                    json!({ "count": run.count(), "start": run.start, "step": run.step, "sources": sources })
                })
                .collect::<Vec<_>>();
            (index.to_string(), Value::Array(described))
        })
        .collect::<serde_json::Map<_, _>>();
    // Every vertex in order: its hole, the run it is on and its depth.
    let vertices = || {
        planned.iter().flat_map(|(index, runs)| {
            runs.iter()
                .flat_map(move |run| (0..run.count()).map(move |slot| (*index, run, run.start + slot as f64 * run.step)))
        })
    };
    // The curves of no kind that f32 cannot hold to a quarter of their
    // resolution.
    let wide = (0..curves.len())
        .map(|curve| {
            planned.iter().any(|(_, runs)| {
                runs.iter().flat_map(|run| &run.traces).filter(|(held, _)| *held == curve).any(|(_, trace)| {
                    trace.fitted_scale().is_some_and(|(_, resolution)| {
                        (0..trace.len())
                            .filter_map(|at| trace.exact_sample(at))
                            .any(|value| (f64::from(value as f32) - value).abs() > 0.25 * resolution)
                    })
                })
            })
        })
        .collect::<Vec<_>>();
    let value = |run: &GeophysicsRun, curve: usize, depth: f64| {
        run.traces.iter().find(|(held, _)| *held == curve).and_then(|(_, trace)| {
            let at = ((depth - trace.start_depth()) / trace.step()).round();
            (at >= 0.0 && (at as usize) < trace.len()).then(|| trace.exact_sample(at as usize)).flatten()
        })
    };

    let hole_names = holes.iter().map(|hole| hole.dhid.clone());
    let mut element = Element::new("Geophysics", PointSet::new(writer.array_vertices(vertices().map(|_| [0.0f32; 3]))?));
    element.attributes.push(Attribute::from_categories(
        DRILL_HOLE_ATTRIBUTE,
        Location::Vertices,
        writer.array_indices(vertices().map(|(index, ..)| Some(index)))?,
        writer.array_names(hole_names)?,
        None,
        [],
    ));
    for (curve, (name, _)) in curves.iter().enumerate() {
        let readings = vertices().map(|(_, run, depth)| value(run, curve, depth));
        let column = if wide[curve] {
            writer.array_numbers(readings)?
        } else {
            writer.array_numbers(readings.map(|reading| reading.map(|reading| reading as f32)))?
        };
        element.attributes.push(Attribute::from_numbers(name.clone(), Location::Vertices, column));
    }
    put(&mut element, META_KIND, "drillhole_geophysics");
    let listed = curves.iter().map(|(name, kind)| json!({ "name": name, "kind": kind })).collect::<Vec<_>>();
    put(&mut element, META_GEOPHYSICS, json!({ "curves": listed, "holes": grids }));
    Ok(Some(element))
}

/// `image` is the raster's pixels already in the archive, encoded afresh or
/// copied; everything else is written here.
fn write_raster<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    raster: &OpenRasterTexture,
    image: omf_crate::Array<omf_crate::array_type::Image>,
) -> Result<omf_crate::Element> {
    let [a, b, c, d, e, f] = raster.world_to_uv;
    let determinant = a * e - b * d;
    if !determinant.is_finite() || determinant.abs() <= f64::EPSILON {
        bail!(tr!("err-omf-raster-singular-transform", name = raster.name.to_string()));
    }
    let world = |u: f64, v: f64| {
        let x = (e * (u - c) - b * (v - f)) / determinant;
        let y = (-d * (u - c) + a * (v - f)) / determinant;
        DVec3::new(x, y, 0.0)
    };
    let origin = world(0.0, 0.0);
    let u_vector = world(1.0, 0.0) - origin;
    let v_vector = world(0.0, 1.0) - origin;
    let corners = [origin, origin + u_vector, origin + u_vector + v_vector, origin + v_vector];
    let mut element = omf_crate::Element::new(
        raster.name.clone(),
        omf_crate::Surface::new(
            writer.array_vertices(corners.map(|corner| corner.to_array()))?,
            writer.array_triangles([[0, 1, 2], [0, 2, 3]])?,
        ),
    );
    element.attributes.push(omf_crate::Attribute::from_texture_map(
        "Raster",
        image,
        omf_crate::Location::Vertices,
        writer.array_texcoords([[0.0_f64, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]])?,
    ));
    put(&mut element, META_KIND, "raster");
    put_item_identity(
        &mut element,
        raster.id.0,
        raster.state.source_name.as_deref(),
        raster.state.source_format.as_deref(),
        "raster",
    );
    put(
        &mut element,
        META_STYLE,
        json!({
            "loaded": raster.state.is_visible(),
            "world_to_uv": raster.world_to_uv,
            "source_size": raster.source_size,
            "preview_size": raster.preview_size,
            "projection": raster.projection,
            "driver_name": raster.driver_name,
        }),
    );
    Ok(element)
}

fn encode_png(size: [u32; 2], rgba: &[u8]) -> Result<Vec<u8>> {
    let expected = usize::try_from(u64::from(size[0]) * u64::from(size[1]) * 4).with_context(|| tr!("err-omf-raster-too-large"))?;
    if rgba.len() != expected {
        bail!(tr!("err-omf-raster-buffer-size", actual = rgba.len().to_string(), expected = expected.to_string()));
    }
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, size[0], size[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        // fdeflate's PNG-tuned mode. On an 8000x8333 orthophoto the default
        // (Balanced) took 4.9s for a file only 3% smaller, and the result also
        // decodes slower.
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
    }
    Ok(bytes)
}

/// A locator into a temporary, immutable OMF archive. No geometry or image
/// bytes are retained by an unloaded explorer entry.
#[derive(Clone, Debug)]
pub(crate) struct DeferredAsset {
    pub(crate) backing: crate::model::asset_storage::Backing,
    pub(crate) element_path: Vec<usize>,
    /// The element itself, moved out of the index parse that located it, so
    /// loading the payload or copying it into a save need not parse the whole
    /// project index again. Empty until that parse finishes, and for elements
    /// not worth retaining; either way `element_path` still finds it.
    indexed: Arc<OnceLock<IndexedElement>>,
}

/// An archive element, with the project fields its decode depends on.
#[derive(Debug)]
struct IndexedElement {
    element: omf_crate::Element,
    origin: [f64; 3],
    coordinate_reference_system: String,
    units: String,
}

impl DeferredAsset {
    pub(crate) fn new(backing: crate::model::asset_storage::Backing, element_path: Vec<usize>) -> Self {
        Self {
            backing,
            element_path,
            indexed: Arc::default(),
        }
    }

    pub(crate) fn read(&self) -> Result<ImportBundle> {
        // Natively this opens the file for positioned reads, so only the
        // element's own arrays come off disk rather than the whole archive.
        let mut reader = omf_crate::file::Reader::new(self.backing.open()?)?;
        reader.set_limits(reader_limits());
        let parsed;
        let (element, origin, crs, units) = match self.indexed.get() {
            Some(indexed) => (&indexed.element, indexed.origin, &indexed.coordinate_reference_system, &indexed.units),
            None => {
                parsed = reader.project()?.0;
                let element = locate_element(&parsed.elements, &self.element_path).with_context(|| tr!("err-omf-asset-missing-from-backing"))?;
                (element, parsed.origin, &parsed.coordinate_reference_system, &parsed.units)
            }
        };
        let mut decoder = Decoder {
            reader: &reader,
            project_origin: DVec3::from_array(origin),
            project_crs: crs.clone(),
            project_units: units.clone(),
            source_name: "asset.omf",
            bundle: ImportBundle::default(),
            generic_design: Document::new(),
            backing: None,
            element_path: Vec::new(),
            indexed: Vec::new(),
            all_unloaded: false,
        };
        decoder.walk(element)?;
        decoder.finish()
    }
}

/// Follow `path` through nested composite elements, mutably.
fn locate_element_mut<'a>(elements: &'a mut [omf_crate::Element], path: &[usize]) -> Option<&'a mut omf_crate::Element> {
    let (&first, rest) = path.split_first()?;
    let mut element = elements.get_mut(first)?;
    for &index in rest {
        let omf_crate::Geometry::Composite(group) = &mut element.geometry else {
            return None;
        };
        element = group.elements.get_mut(index)?;
    }
    Some(element)
}

/// Follow `path` through nested composite elements.
fn locate_element<'a>(elements: &'a [omf_crate::Element], path: &[usize]) -> Option<&'a omf_crate::Element> {
    let (&first, rest) = path.split_first()?;
    let mut element = elements.get(first)?;
    for &index in rest {
        let omf_crate::Geometry::Composite(group) = &element.geometry else {
            return None;
        };
        element = group.elements.get(index)?;
    }
    Some(element)
}

/// The archive element an item's payload was read from, and which payload
/// that was, so a save can copy the element's already-compressed arrays
/// rather than compress an unchanged payload all over again.
///
/// Payloads are identified by allocation, not content: an edit replaces the
/// payload `Arc`s rather than mutating them. Holding a `Weak` to each keeps
/// the allocation reserved, so a later payload can never land at the same
/// address and pass for the original, and it makes `Arc::make_mut` copy
/// instead of writing in place.
#[derive(Clone, Debug)]
pub(crate) struct PayloadSource {
    asset: DeferredAsset,
    /// The payload decoded from `asset`, or `None` while the item is
    /// unloaded - a payload that only exists in a backing cannot change.
    resident: Option<PayloadIdentity>,
}

impl PayloadSource {
    /// Record `asset` as the source of `item`'s payload as it stands now.
    pub(crate) fn for_triangulation(asset: Option<DeferredAsset>, item: &OpenTriangulation) -> Option<Self> {
        Some(Self {
            asset: asset?,
            resident: item.state.deferred.is_none().then(|| PayloadIdentity::triangulation(item)),
        })
    }

    /// Record `asset` as the source of `item`'s payload as it stands now.
    pub(crate) fn for_point_cloud(asset: Option<DeferredAsset>, item: &OpenPointCloud) -> Option<Self> {
        Some(Self {
            asset: asset?,
            resident: item.state.deferred.is_none().then(|| PayloadIdentity::point_cloud(item)),
        })
    }

    /// Record `asset` as the source of `item`'s payload as it stands now.
    pub(crate) fn for_raster(asset: Option<DeferredAsset>, item: &OpenRasterTexture) -> Option<Self> {
        Some(Self {
            asset: asset?,
            resident: item.state.deferred.is_none().then(|| PayloadIdentity::raster(item)),
        })
    }

    /// Record `asset` as the source of `item`'s payload as it stands now.
    pub(crate) fn for_drill_holes(asset: Option<DeferredAsset>, item: &OpenDrillHoleDataset) -> Option<Self> {
        Some(Self {
            asset: asset?,
            resident: item.state.deferred.is_none().then(|| PayloadIdentity::drill_holes(item)),
        })
    }

    /// The archive element that still holds exactly the payload `current`
    /// names, if there is one.
    fn unchanged(&self, deferred: bool, current: &PayloadIdentity) -> Option<&DeferredAsset> {
        let unchanged = match &self.resident {
            Some(resident) => !deferred && resident.same(current),
            None => deferred,
        };
        unchanged.then_some(&self.asset)
    }

    /// The archive element whose readings are still the readings `current`
    /// holds, for a resident dataset that has changed in some other way. None
    /// while the dataset is unloaded, or when either side has no readings.
    fn geophysics_unchanged(&self, deferred: bool, current: &PayloadIdentity) -> Option<&DeferredAsset> {
        let (Some(PayloadIdentity::DrillHole { geophysics: Some(recorded), .. }), PayloadIdentity::DrillHole { geophysics: Some(held), .. }) = (&self.resident, current) else {
            return None;
        };
        (!deferred && recorded.ptr_eq(held)).then_some(&self.asset)
    }

    /// Carry the record across the payload being unloaded. It survives only
    /// if the payload being dropped is still the one read from the archive.
    pub(crate) fn released(self, current: &PayloadIdentity) -> Option<Self> {
        match &self.resident {
            Some(resident) if resident.same(current) => Some(Self { resident: None, ..self }),
            _ => None,
        }
    }

    /// Carry the record across an unloaded payload being read back in.
    pub(crate) fn restored(self, current: PayloadIdentity) -> Option<Self> {
        self.resident.is_none().then_some(Self { resident: Some(current), ..self })
    }
}

/// Which payload allocations an item holds; see [`PayloadSource`].
#[derive(Clone, Debug)]
pub(crate) enum PayloadIdentity {
    Triangulation(std::sync::Weak<Triangulation>),
    PointCloud {
        points: std::sync::Weak<Vec<DVec3>>,
        colors: Option<std::sync::Weak<Vec<u32>>>,
        classifications: Option<std::sync::Weak<Vec<u8>>>,
    },
    Raster(std::sync::Weak<Vec<u8>>),
    BlockModel {
        blocks: std::sync::Weak<BlockBoundsSource>,
        columns: Vec<std::sync::Weak<BlockColumn>>,
    },
    /// The dataset and, apart from it, its readings: a change to the holes
    /// replaces the first and leaves the second to be copied.
    DrillHole {
        dataset: std::sync::Weak<crate::model::drill_hole::DrillHoleDataset>,
        geophysics: Option<std::sync::Weak<crate::model::geophysics::Geophysics>>,
    },
}

impl PayloadIdentity {
    pub(crate) fn block_model(item: &OpenBlockModel) -> Self {
        Self::BlockModel {
            blocks: Arc::downgrade(&item.blocks),
            columns: item.model.column_identities(),
        }
    }

    pub(crate) fn triangulation(item: &OpenTriangulation) -> Self {
        Self::Triangulation(Arc::downgrade(&item.mesh))
    }

    pub(crate) fn point_cloud(item: &OpenPointCloud) -> Self {
        Self::PointCloud {
            points: Arc::downgrade(&item.points),
            colors: item.colors.as_ref().map(Arc::downgrade),
            classifications: item.classifications.as_ref().map(Arc::downgrade),
        }
    }

    pub(crate) fn drill_holes(item: &OpenDrillHoleDataset) -> Self {
        Self::DrillHole {
            dataset: Arc::downgrade(&item.dataset),
            geophysics: item.dataset.geophysics.as_ref().map(Arc::downgrade),
        }
    }

    pub(crate) fn raster(item: &OpenRasterTexture) -> Self {
        Self::Raster(Arc::downgrade(&item.full_rgba))
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        fn same_optional<T>(a: &Option<std::sync::Weak<T>>, b: &Option<std::sync::Weak<T>>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => a.ptr_eq(b),
                _ => false,
            }
        }
        match (self, other) {
            (Self::Triangulation(a), Self::Triangulation(b)) => a.ptr_eq(b),
            (
                Self::PointCloud {
                    points: a,
                    colors: a_colors,
                    classifications: a_classes,
                },
                Self::PointCloud {
                    points: b,
                    colors: b_colors,
                    classifications: b_classes,
                },
            ) => a.ptr_eq(b) && same_optional(a_colors, b_colors) && same_optional(a_classes, b_classes),
            (Self::Raster(a), Self::Raster(b)) => a.ptr_eq(b),
            (Self::BlockModel { blocks: a, columns: a_columns }, Self::BlockModel { blocks: b, columns: b_columns }) => {
                a.ptr_eq(b) && a_columns.len() == b_columns.len() && a_columns.iter().zip(b_columns).all(|(a, b)| a.ptr_eq(b))
            }
            (
                Self::DrillHole {
                    dataset: a,
                    geophysics: a_readings,
                },
                Self::DrillHole {
                    dataset: b,
                    geophysics: b_readings,
                },
            ) => a.ptr_eq(b) && same_optional(a_readings, b_readings),
            _ => false,
        }
    }
}

type SourceReader = omf_crate::file::Reader<crate::model::asset_storage::BackingData>;

/// Archives a save copies unchanged payloads out of, each opened once however
/// many items it holds. The index is parsed only for an item whose locator did
/// not retain its element.
#[derive(Default)]
struct SourceArchives(Vec<(crate::model::asset_storage::Backing, SourceReader, OnceLock<omf_crate::Project>)>);

impl SourceArchives {
    /// The archive element holding `state`'s payload, when `current` is still
    /// exactly the payload read from it.
    ///
    /// A backing that cannot be read is logged and treated as no source: the
    /// payload can still be encoded afresh, so it must not fail the save.
    fn unchanged<'a>(&'a mut self, state: &'a project::ProjectItemState, current: &PayloadIdentity) -> Option<(&'a SourceReader, &'a omf_crate::Element)> {
        let asset = state.payload_source.as_ref()?.unchanged(state.deferred.is_some(), current)?;
        self.element_of(asset)
    }

    /// The archive element holding `state`'s readings, when `current` still
    /// holds exactly the readings read from it, whatever else has changed.
    fn geophysics_unchanged<'a>(&'a mut self, state: &'a project::ProjectItemState, current: &PayloadIdentity) -> Option<(&'a SourceReader, &'a omf_crate::Element)> {
        let asset = state.payload_source.as_ref()?.geophysics_unchanged(state.deferred.is_some(), current)?;
        self.element_of(asset)
    }

    /// `asset`'s element in its archive, opening the archive if this is the
    /// first of its items to need it.
    fn element_of<'a>(&'a mut self, asset: &'a DeferredAsset) -> Option<(&'a SourceReader, &'a omf_crate::Element)> {
        let index = match self.0.iter().position(|(backing, ..)| backing.same(&asset.backing)) {
            Some(index) => index,
            None => {
                let opened = asset.backing.open().and_then(|data| {
                    let mut reader = omf_crate::file::Reader::new(data)?;
                    reader.set_limits(reader_limits());
                    Ok(reader)
                });
                match opened {
                    Ok(reader) => self.0.push((asset.backing.clone(), reader, OnceLock::new())),
                    Err(error) => {
                        log::warn!("Encoding an unchanged item afresh: its source archive could not be read: {error:#}");
                        return None;
                    }
                }
                self.0.len() - 1
            }
        };
        let (_, reader, project) = &self.0[index];
        let (origin, element) = match asset.indexed.get() {
            Some(indexed) => (indexed.origin, &indexed.element),
            None => {
                if project.get().is_none() {
                    match reader.project() {
                        Ok((parsed, _)) => {
                            let _ = project.set(parsed);
                        }
                        Err(error) => {
                            log::warn!("Encoding an unchanged item afresh: its source archive index could not be read: {error:#}");
                            return None;
                        }
                    }
                }
                let project = project.get()?;
                (project.origin, locate_element(&project.elements, &asset.element_path)?)
            }
        };
        // Saved coordinates are relative to a zero project origin; arrays
        // stored against any other origin would move.
        if origin != [0.0; 3] {
            return None;
        }
        Some((reader, element))
    }
}

/// Copy an unchanged raster's image from the element it was read from, the
/// one array worth copying: re-encoding a large orthophoto costs far more than
/// the rest of a save. `None` when the element is not in the shape
/// [`write_raster`] produces.
fn copy_raster_image<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    reader: &SourceReader,
    element: &omf_crate::Element,
) -> Result<Option<omf_crate::Array<omf_crate::array_type::Image>>> {
    if kind(element) != Some("raster") {
        return Ok(None);
    }
    let [attribute] = element.attributes.as_slice() else {
        return Ok(None);
    };
    let omf_crate::AttributeData::MappedTexture { image, .. } = &attribute.data else {
        return Ok(None);
    };
    Ok(Some(writer.array_copy(reader, image)?))
}

/// Copy an unchanged triangulation's arrays from the element it was read
/// from. `None` when that element is not exactly what [`write_triangulation`]
/// would produce, so the caller encodes the mesh instead.
fn copy_surface<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, reader: &SourceReader, element: &omf_crate::Element) -> Result<Option<omf_crate::Geometry>> {
    let omf_crate::Geometry::Surface(surface) = &element.geometry else {
        return Ok(None);
    };
    if kind(element) != Some("triangulation") || surface.origin != [0.0; 3] || !element.attributes.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        omf_crate::Surface::new(writer.array_copy(reader, &surface.vertices)?, writer.array_copy(reader, &surface.triangles)?).into(),
    ))
}

/// Copy an unchanged point cloud's arrays from the element it was read from.
/// `None` when that element is not in the shape [`write_point_cloud`]
/// produces, so the caller encodes the cloud instead.
///
/// The payload itself is not consulted - an unloaded one is not there to
/// consult - and needn't be: it is whatever the decoder made of this element,
/// and will be again when the copy is opened.
fn copy_point_set<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    reader: &SourceReader,
    element: &omf_crate::Element,
) -> Result<Option<(omf_crate::Geometry, Vec<omf_crate::Attribute>)>> {
    let omf_crate::Geometry::PointSet(points) = &element.geometry else {
        return Ok(None);
    };
    let written_by_incline = |attribute: &omf_crate::Attribute| {
        attribute.location == omf_crate::Location::Vertices
            && match &attribute.data {
                omf_crate::AttributeData::Color { .. } => attribute.name == "Color",
                omf_crate::AttributeData::Category { attributes, .. } => {
                    attribute.name == POINT_CLASSIFICATION_ATTRIBUTE && attributes.iter().all(|code| matches!(code.data, omf_crate::AttributeData::Number { colormap: None, .. }))
                }
                _ => false,
            }
    };
    if kind(element) != Some("point_cloud") || points.origin != [0.0; 3] || !element.attributes.iter().all(written_by_incline) {
        return Ok(None);
    }
    let mut attributes = Vec::with_capacity(element.attributes.len());
    for attribute in &element.attributes {
        let data = match &attribute.data {
            omf_crate::AttributeData::Color { values } => omf_crate::AttributeData::Color {
                values: writer.array_copy(reader, values)?,
            },
            omf_crate::AttributeData::Category {
                values,
                names,
                gradient,
                attributes: codes,
            } => {
                let mut copied_codes = Vec::with_capacity(codes.len());
                for code in codes {
                    let omf_crate::AttributeData::Number { values, .. } = &code.data else {
                        unreachable!("checked above");
                    };
                    let mut copied = code.clone();
                    copied.data = omf_crate::AttributeData::Number {
                        values: writer.array_copy(reader, values)?,
                        colormap: None,
                    };
                    copied_codes.push(copied);
                }
                omf_crate::AttributeData::Category {
                    values: writer.array_copy(reader, values)?,
                    names: writer.array_copy(reader, names)?,
                    gradient: gradient.as_ref().map(|gradient| writer.array_copy(reader, gradient)).transpose()?,
                    attributes: copied_codes,
                }
            }
            _ => unreachable!("checked above"),
        };
        let mut copied = attribute.clone();
        copied.data = data;
        attributes.push(copied);
    }
    Ok(Some((omf_crate::PointSet::new(writer.array_copy(reader, &points.vertices)?).into(), attributes)))
}

/// A set's readings as read, or none with a warning when they cannot be: the
/// holes open without them. A refusal of room (the browser's working set) is
/// not damage, so it fails the read instead, and the set stays as it was.
fn readings_or_warning(
    result: Result<Option<crate::model::geophysics::Geophysics>>,
    warnings: &mut Vec<String>,
    name: &str,
) -> Result<Option<crate::model::geophysics::Geophysics>> {
    match result {
        Err(error) if error.chain().any(|cause| cause.is::<crate::model::geophysics::ReadingsOverBudget>()) => Err(error),
        Err(error) => {
            log::warn!("{error:#}");
            warnings.push(tr!("omf-element-name-geophysics-readings-unreadable", name = name.to_string()));
            Ok(None)
        }
        Ok(readings) => Ok(readings),
    }
}

/// Whether [`copy_drill_part`] can copy `element`: a point set or line set
/// with no origin, holding only the number and category attributes
/// [`write_drill_holes`] makes. Asked of every part before any is copied, so a
/// part that cannot be leaves nothing behind in the archive.
fn drill_part_copyable(element: &omf_crate::Element) -> bool {
    let at_origin = match &element.geometry {
        omf_crate::Geometry::PointSet(points) => points.origin == [0.0; 3],
        omf_crate::Geometry::LineSet(lines) => lines.origin == [0.0; 3],
        _ => false,
    };
    at_origin
        && element.attributes.iter().all(|attribute| match &attribute.data {
            omf_crate::AttributeData::Number { colormap, .. } => colormap.is_none(),
            omf_crate::AttributeData::Category { attributes, .. } => attributes.is_empty(),
            _ => false,
        })
}

/// Copy one part of a drill-hole dataset (collars, traces, intervals or
/// readings) with its attributes, array by array, as it is in the archive it
/// was read from. The part must pass [`drill_part_copyable`].
fn copy_drill_part<W: Write + Seek + Send>(writer: &mut omf_crate::file::Writer<W>, reader: &SourceReader, element: &omf_crate::Element) -> Result<omf_crate::Element> {
    let geometry: omf_crate::Geometry = match &element.geometry {
        omf_crate::Geometry::PointSet(points) => omf_crate::PointSet::new(writer.array_copy(reader, &points.vertices)?).into(),
        omf_crate::Geometry::LineSet(lines) => omf_crate::LineSet::new(writer.array_copy(reader, &lines.vertices)?, writer.array_copy(reader, &lines.segments)?).into(),
        _ => unreachable!("checked by drill_part_copyable"),
    };
    let mut copied = element.clone();
    copied.geometry = geometry;
    for attribute in &mut copied.attributes {
        attribute.data = match &attribute.data {
            omf_crate::AttributeData::Number { values, .. } => omf_crate::AttributeData::Number {
                values: writer.array_copy(reader, values)?,
                colormap: None,
            },
            omf_crate::AttributeData::Category { values, names, gradient, .. } => omf_crate::AttributeData::Category {
                values: writer.array_copy(reader, values)?,
                names: writer.array_copy(reader, names)?,
                gradient: gradient.as_ref().map(|gradient| writer.array_copy(reader, gradient)).transpose()?,
                attributes: Vec::new(),
            },
            _ => unreachable!("checked by drill_part_copyable"),
        };
    }
    Ok(copied)
}

/// Copy an unchanged drill-hole dataset from the element it was read from:
/// every part's arrays, with the item's own name, identity and style written
/// as a save writes them, and the metadata that comes from the data written
/// from the dataset when it is resident, else copied. Readings that cannot be
/// read, or that a resident set no longer holds, are left out. `None` when
/// that element is not in the shape [`write_drill_holes`] produces, so the
/// caller encodes the dataset instead.
fn copy_drill_holes<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    reader: &SourceReader,
    element: &omf_crate::Element,
    item: &OpenDrillHoleDataset,
) -> Result<Option<omf_crate::Element>> {
    let omf_crate::Geometry::Composite(group) = &element.geometry else {
        return Ok(None);
    };
    let known = |part: &omf_crate::Element| matches!(kind(part), Some("drillhole_collars" | "drillhole_traces" | "drillhole_intervals" | "drillhole_geophysics"));
    let has = |part_kind: &str| group.elements.iter().any(|part| kind(part) == Some(part_kind));
    if kind(element) != Some("drillhole_dataset") || !(has("drillhole_collars") && has("drillhole_traces") && has("drillhole_intervals")) {
        return Ok(None);
    }
    // Readings the reader would refuse are not carried forward; nor are
    // those a resident set no longer holds.
    let resident = item.state.deferred.is_none();
    let kept = group
        .elements
        .iter()
        .filter(|part| kind(part) != Some("drillhole_geophysics") || (saved_geophysics(part).is_ok() && (!resident || item.dataset.geophysics.is_some())))
        .collect::<Vec<_>>();
    if !kept.iter().all(|part| known(part) && drill_part_copyable(part)) {
        return Ok(None);
    }
    let mut children = Vec::with_capacity(kept.len());
    for part in kept {
        children.push(copy_drill_part(writer, reader, part)?);
    }
    let mut copied = drill_holes_element(item, children);
    if resident {
        put_drill_data_metadata(&mut copied, item)?;
    } else {
        for key in [
            META_TIE_INS,
            META_CHARGES,
            META_RENDER_RANGES,
            META_ORIENTATION_SOURCES,
            META_LOGGED_INTERVALS,
            META_CORRECTIONS,
            META_DERIVED_COLUMNS,
        ] {
            if let Some(value) = element.metadata.get(key) {
                put(&mut copied, key, value.clone());
            }
        }
    }
    Ok(Some(copied))
}

/// Copy a drill-hole dataset's readings from the element it was read from,
/// for a dataset whose holes changed but whose readings did not. `None` when
/// that element has no readings in the shape [`write_drill_geophysics`]
/// makes, or they are keyed by holes other than the dataset's now, so the
/// caller encodes them instead.
fn copy_drill_geophysics<W: Write + Seek + Send>(
    writer: &mut omf_crate::file::Writer<W>,
    reader: &SourceReader,
    element: &omf_crate::Element,
    holes: &[DrillHole],
) -> Result<Option<omf_crate::Element>> {
    let omf_crate::Geometry::Composite(group) = &element.geometry else {
        return Ok(None);
    };
    let Some(part) = group.elements.iter().find(|part| kind(part) == Some("drillhole_geophysics")) else {
        return Ok(None);
    };
    // The runs are saved against the hole each vertex's index names.
    let Some(omf_crate::AttributeData::Category { names, .. }) = part
        .attributes
        .iter()
        .find(|attribute| attribute.name == DRILL_HOLE_ATTRIBUTE)
        .map(|attribute| &attribute.data)
    else {
        return Ok(None);
    };
    let saved = collect_results(reader.array_names(names)?)?;
    if !drill_part_copyable(part) || saved.len() != holes.len() || !saved.iter().zip(holes).all(|(saved, hole)| *saved == hole.dhid) {
        return Ok(None);
    }
    let copied = copy_drill_part(writer, reader, part)?;
    Ok(Some(copied))
}

fn reader_limits() -> omf_crate::file::Limits {
    omf_crate::file::Limits {
        // The index carries a saved schedule's rows: a year of hourly
        // dispatch over a few stockpiles is around 80 MB of it, and a project
        // must always open after it was saved.
        json_bytes: Some(1024 * 1024 * 1024),
        image_bytes: Some(4 * 1024 * 1024 * 1024),
        image_dim: Some(65_536),
        validation: Some(1_000),
    }
}

/// Read an OMF 2 container.
#[cfg(target_arch = "wasm32")]
pub(crate) fn from_bytes(source_name: &str, bytes: Vec<u8>, progress: &Phase) -> Result<ImportBundle> {
    progress.set_fraction(0.0);
    if let Some(version) = omf1_version(&bytes) {
        let mut converted = std::io::Cursor::new(Vec::new());
        convert_omf1(bytes, &mut converted).with_context(|| tr!("err-omf-read-container", source = source_name.to_string()))?;
        let bytes = converted.into_inner();
        let backing = crate::model::asset_storage::Backing::write(&bytes)?;
        let mut bundle = read_container(source_name, bytes, backing, progress, false).context(tr!("omf-damaged"))?;
        bundle.omf1_version = Some(version);
        return Ok(bundle);
    }
    let backing = crate::model::asset_storage::Backing::write(&bytes)?;
    read_container(source_name, bytes, backing, progress, false).context(tr!("omf-damaged"))
}

/// Open a project file. The archive is read from a private copy of the file as
/// each element needs it, so it is never held in memory whole.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn from_path(source_name: &str, path: &Path, progress: &Phase) -> Result<ImportBundle> {
    read_path(source_name, path, progress, false)
}

/// Read a data reference: as [`from_path`], but with every layer and item
/// unloaded and shown, whatever the file recorded.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reference_from_path(source_name: &str, path: &Path, progress: &Phase) -> Result<ImportBundle> {
    read_path(source_name, path, progress, true)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_path(source_name: &str, path: &Path, progress: &Phase, all_unloaded: bool) -> Result<ImportBundle> {
    use std::io::Read;
    progress.set_fraction(0.0);
    let mut head = Vec::with_capacity(36);
    std::fs::File::open(path)?.take(36).read_to_end(&mut head)?;
    let omf1 = omf1_version(&head);
    let backing = match omf1 {
        // Converted straight into the private copy every element is then
        // read from, so the OMF 2 version is never held in memory whole.
        Some(_) => {
            let source = std::fs::File::open(path).with_context(|| tr!("err-store-read-path", path = path.display().to_string()))?;
            crate::model::asset_storage::Backing::write_with(|file| convert_omf1(source, file)).with_context(|| tr!("err-omf-read-container", source = source_name.to_string()))?
        }
        None => crate::model::asset_storage::Backing::copy_of(path)?,
    };
    let archive = backing.open()?;
    let mut bundle = read_container(source_name, archive, backing, progress, all_unloaded).context(tr!("omf-damaged"))?;
    bundle.omf1_version = omf1;
    Ok(bundle)
}

fn read_container<R: omf_crate::file::ReadAt>(
    source_name: &str,
    archive: R,
    backing: crate::model::asset_storage::Backing,
    progress: &Phase,
    all_unloaded: bool,
) -> Result<ImportBundle> {
    let mut reader = omf_crate::file::Reader::new(archive).with_context(|| tr!("err-omf-open-archive"))?;
    reader.set_limits(reader_limits());
    let (project, problems) = reader.project().with_context(|| tr!("err-omf-read-project-index"))?;
    let mut bundle = ImportBundle {
        project_name: project.name.clone(),
        coordinate_reference_system: project.coordinate_reference_system.clone(),
        units: project.units.clone(),
        origin: project.origin,
        ..Default::default()
    };
    let written_by_incline = project.application.starts_with("Incline ");
    if !project.description.trim().is_empty() && !written_by_incline {
        bundle.warnings.push(tr!("omf-project-description-not-retained"));
    }
    if !project.author.trim().is_empty() {
        bundle.warnings.push(tr!("omf-project-author-not-retained"));
    }
    if !project.application.trim().is_empty() && !project.application.starts_with("Incline ") {
        bundle.warnings.push(tr!("omf-application-metadata-dropped", application = project.application.to_string()));
    }
    // Parsed before any element is walked, so a name on an element's own
    // META_FOLDER below always has something to resolve against.
    if let Some(sections) = project.metadata.get(META_FOLDERS).and_then(Value::as_object) {
        for (key, names) in sections {
            let Some(section) = SectionKind::from_key(key) else { continue };
            for name in names.as_array().into_iter().flatten().filter_map(Value::as_str) {
                bundle.folders.ensure(section, name);
            }
        }
    }
    // Settings that fail to read, or to validate, are dropped for the
    // defaults and said so, never half applied.
    if let Some(value) = project.metadata.get(META_MODELLING) {
        match ModellingSettings::read(value).filter(|settings| settings.problem().is_none()) {
            Some(settings) => bundle.modelling = settings,
            None => bundle.warnings.push(tr!("omf-modelling-settings-unreadable")),
        }
    }
    if let Some(value) = project.metadata.get(META_OPTIMIZATION) {
        match crate::app::io::parse_optimization_scenarios(&value.to_string()) {
            Ok(file) => bundle.optimization = Some(file),
            Err(error) => bundle.warnings.push(tr!("omf-optimization-scenarios-unreadable", error = error.to_string())),
        }
    }
    if let Some(value) = project.metadata.get(META_REFERENCE_LINKS) {
        match serde_json::from_value(value.clone()) {
            Ok(links) => bundle.reference_links = links,
            Err(error) => bundle.warnings.push(tr!("omf-reference-links-unreadable", error = error.to_string())),
        }
    }
    let unsupported_project_metadata = project
        .metadata
        .keys()
        .filter(|key| key.as_str() != META_FOLDERS && key.as_str() != META_MODELLING && key.as_str() != META_OPTIMIZATION && key.as_str() != META_REFERENCE_LINKS)
        .cloned()
        .collect::<Vec<_>>();
    if !unsupported_project_metadata.is_empty() {
        bundle
            .warnings
            .push(tr!("omf-unsupported-metadata-keys", keys = unsupported_project_metadata.join(", ").to_string()));
    }
    let problems = problems.into_vec();
    if !problems.is_empty() {
        bundle.warnings.push(tr!("omf-validation-warnings", warnings = format!("{problems:?}")));
    }
    // Drillhole datasets in the older per-hole layout are left out, not read,
    // so the rest of the project still opens.
    let old_drill = old_drill_datasets(&project.elements);
    if !old_drill.is_empty() {
        bundle.warnings.push(tr!(
            "omf-skipped-drillhole-data-saved-older",
            names = (old_drill.iter().map(|name| format!("'{name}'")).collect::<Vec<_>>().join(", ")).to_string()
        ));
    }
    let mut decoder = Decoder {
        reader: &reader,
        project_origin: DVec3::from_array(project.origin),
        project_crs: project.coordinate_reference_system,
        project_units: project.units,
        source_name,
        bundle,
        generic_design: Document::new(),
        backing: None,
        element_path: Vec::new(),
        indexed: Vec::new(),
        all_unloaded,
    };
    decoder.backing = Some(backing);
    let total = project.elements.len().max(1) as u64;
    for (index, element) in project.elements.iter().enumerate() {
        decoder.element_path = vec![index];
        decoder.walk(element)?;
        progress.set_items(index as u64 + 1, total);
    }
    let mut elements = project.elements;
    for (path, slot) in std::mem::take(&mut decoder.indexed) {
        if let Some(element) = locate_element_mut(&mut elements, &path) {
            let element = std::mem::replace(element, omf_crate::Element::new(String::new(), omf_crate::Composite::new(Vec::new())));
            let _ = slot.set(IndexedElement {
                element,
                origin: project.origin,
                coordinate_reference_system: decoder.project_crs.clone(),
                units: decoder.project_units.clone(),
            });
        }
    }
    decoder.finish()
}

/// The version an OMF 1 file names in its header, when `head` (at least its
/// first 36 bytes) is the start of one.
fn omf1_version(head: &[u8]) -> Option<String> {
    const OMF1_MAGIC: [u8; 4] = [0x84, 0x83, 0x82, 0x81];
    if !head.starts_with(&OMF1_MAGIC) {
        return None;
    }
    let version = String::from_utf8_lossy(head.get(4..36).unwrap_or_default());
    Some(version.trim_end_matches('\0').to_owned())
}

/// Translate an OMF 1 file into an OMF 2 archive written to `output`.
fn convert_omf1(input: impl omf_crate::file::ReadAt + 'static, output: impl Write + Seek + Send) -> Result<()> {
    let mut converter = omf_crate::omf1::Converter::new();
    converter.set_limits(reader_limits());
    converter.set_compression(omf_crate::file::Compression::new(1));
    let problems = converter.convert(input, output).context(tr!("err-omf-convert-omf1"))?;
    for problem in problems.iter() {
        log::warn!("{problem}");
    }
    Ok(())
}

struct Decoder<'a, R: omf_crate::file::ReadAt> {
    reader: &'a omf_crate::file::Reader<R>,
    project_origin: DVec3,
    project_crs: String,
    project_units: String,
    source_name: &'a str,
    bundle: ImportBundle,
    generic_design: Document,
    backing: Option<crate::model::asset_storage::Backing>,
    element_path: Vec<usize>,
    /// Slots of the locators handed out, by element path, to be filled with
    /// their elements once the walk no longer borrows the project.
    indexed: Vec<(Vec<usize>, Arc<OnceLock<IndexedElement>>)>,
    /// Open every layer and item unloaded, whatever the file recorded: for a
    /// data reference, whose visibility choices are its author's, not the
    /// reader's. Nothing is decoded until it is loaded.
    all_unloaded: bool,
}

impl<R: omf_crate::file::ReadAt> Decoder<'_, R> {
    /// What a block model element holds, as a hash a later session reading the
    /// same content derives again, without decoding any of it: the element's
    /// geometry and attributes, each array named by the checksum and length of
    /// its data rather than by its file name, which a save renumbers, and the
    /// project origin the geometry is placed by. `None` when a checksum cannot
    /// be read, so nothing is ever keyed on a guess.
    fn block_model_fingerprint(&self, element: &omf_crate::Element) -> Option<u64> {
        fn rename(value: &mut serde_json::Value, checksum: &dyn Fn(&str) -> Option<(u32, u64)>) -> Option<()> {
            match value {
                serde_json::Value::Object(map) => {
                    if let Some(serde_json::Value::String(filename)) = map.get("filename") {
                        let (crc, length) = checksum(filename)?;
                        map.insert("filename".to_owned(), serde_json::json!([crc, length]));
                    }
                    map.values_mut().try_for_each(|value| rename(value, checksum))
                }
                serde_json::Value::Array(values) => values.iter_mut().try_for_each(|value| rename(value, checksum)),
                _ => Some(()),
            }
        }
        use std::hash::Hasher;
        let mut described = serde_json::to_value((&element.geometry, &element.attributes)).ok()?;
        rename(&mut described, &|filename| self.reader.member_checksum(filename).ok())?;
        let mut hash = twox_hash::XxHash3_64::new();
        hash.write(b"block model source");
        hash.write(&serde_json::to_vec(&described).ok()?);
        for coordinate in self.project_origin.to_array() {
            hash.write_u64(coordinate.to_bits());
        }
        Some(hash.finish())
    }

    fn finish(mut self) -> Result<ImportBundle> {
        if !self.generic_design.layers().is_empty() {
            self.generic_design.validate().with_context(|| tr!("err-omf-validate-line-designs"))?;
            self.bundle.designs.push(ProjectFile {
                format_version: project::PROJECT_FORMAT_VERSION,
                document: self.generic_design,
                metadata: ProjectMetadata {
                    name: file_stem(self.source_name),
                    coordinate_reference_system: self.project_crs.clone(),
                    units: self.project_units.clone(),
                    ..Default::default()
                },
                // The bundle's registry is the single source of truth for
                // membership; a decoded `ProjectFile` never carries its own.
                folders: FolderRegistry::default(),
                optimization: Default::default(),
                reference_links: Vec::new(),
            });
        }
        Ok(self.bundle)
    }

    fn walk(&mut self, element: &omf_crate::Element) -> Result<()> {
        if old_drill_layout(element) {
            return Ok(());
        }
        self.record_unsupported_content(element);
        if self.backing.is_some() && (self.all_unloaded || !style_loaded(element.metadata.get(META_STYLE))) && self.defer_element(element)? {
            return Ok(());
        }
        match kind(element) {
            Some("designs" | "design_database") => {
                let design = self.read_design(element)?;
                self.bundle.designs.push(design);
                return Ok(());
            }
            Some("drillhole_dataset") => {
                if let Some(drill_holes) = self.read_drill_dataset(element)? {
                    self.bundle.drill_holes.push(drill_holes);
                }
                return Ok(());
            }
            Some("raster") => {
                self.read_textures(element)?;
                return Ok(());
            }
            // One that breaks a rule opens as the plain surfaces it is made of.
            Some("prismoid_grid") => match self.read_prismoid_grid(element) {
                Ok(loaded) => {
                    let section = self.element_section(element, MemberKind::PrismoidGrid);
                    let folder = self.element_folder(element, section);
                    self.bundle.prismoid_grids.push(ImportedPrismoidGrid {
                        preferred_id: element_id(element),
                        source_name: element_source_name(element),
                        source_format: element_source_format(element),
                        loaded,
                        is_loaded: !self.all_unloaded && style_loaded(element.metadata.get(META_STYLE)),
                        folder,
                        section,
                    });
                    return Ok(());
                }
                Err(error) => self
                    .bundle
                    .warnings
                    .push(tr!("omf-prismoid-grid-not-kept", name = element_name(element).to_string(), error = format!("{error:#}"))),
            },
            _ => {}
        }

        match &element.geometry {
            omf_crate::Geometry::Surface(surface) => self.read_surface(element, surface)?,
            omf_crate::Geometry::GridSurface(surface) => self.read_grid_surface(element, surface)?,
            omf_crate::Geometry::PointSet(points) => self.read_point_cloud(element, points)?,
            omf_crate::Geometry::LineSet(lines) => self.read_generic_lines(element, lines)?,
            omf_crate::Geometry::BlockModel(model) => self.read_block_model(element, model)?,
            omf_crate::Geometry::Composite(composite) => {
                for (index, child) in composite.elements.iter().enumerate() {
                    self.element_path.push(index);
                    self.walk(child)?;
                    self.element_path.pop();
                }
            }
        }
        if !element.attributes.is_empty() {
            self.read_textures(element)?;
        }
        Ok(())
    }

    /// The folder `element`'s [`META_FOLDER`] name resolves to in `section`,
    /// minting the folder if the project record's list did not already carry
    /// it - so membership can never dangle past the name a file recorded for
    /// it. `None` when the element is at the section root.
    fn element_folder(&mut self, element: &omf_crate::Element, section: SectionKind) -> Option<FolderId> {
        element
            .metadata
            .get(META_FOLDER)
            .and_then(Value::as_str)
            .and_then(|name| self.bundle.folders.ensure(section, name))
    }

    /// The quality `element`, a surface or a layer by `kind`, is marked
    /// with. A mark that does not decode is said, and the item reads
    /// unmarked.
    fn element_quality(&mut self, element: &omf_crate::Element, kind: MemberKind) -> Option<QualityMark> {
        let value = element.metadata.get(META_QUALITY)?;
        QualityMark::deserialize(value)
            .inspect_err(|_| {
                let name = element.name.to_string();
                self.bundle.warnings.push(match kind {
                    MemberKind::Layer => tr!("omf-layer-quality-mark-unreadable", name = name),
                    _ => tr!("omf-quality-mark-unreadable", name = name),
                });
            })
            .ok()
    }

    /// The section `element` says its item is shown under, or the one its kind
    /// naturally sits in when it says nothing.
    fn element_section(&mut self, element: &omf_crate::Element, kind: MemberKind) -> SectionKind {
        let natural = SectionKind::natural_for(kind);
        let Some(key) = element.metadata.get(META_SECTION).and_then(Value::as_str) else {
            return natural;
        };
        let section = SectionKind::from_key(key).unwrap_or_else(|| {
            self.bundle
                .warnings
                .push(tr!("omf-element-name-names-unknown-section", name = element.name.to_string(), section = key.to_string()));
            natural
        });
        if section.admits(kind) {
            return section;
        }
        self.bundle
            .warnings
            .push(tr!("omf-element-unsupported-section", name = element.name.to_string(), section = key.to_string()));
        section.healed_for(kind)
    }

    /// Where the element being walked sits in the opened archive, when there
    /// is a backing copy of it to find it in again.
    fn payload_locator(&mut self) -> Option<DeferredAsset> {
        let locator = DeferredAsset::new(self.backing.clone()?, self.element_path.clone());
        self.indexed.push((locator.element_path.clone(), locator.indexed.clone()));
        Some(locator)
    }

    /// Warn once when a drill-hole dataset's saved `incline:style` JSON named
    /// working sections the lenient reader had to pass over, so a malformed
    /// entry stays visible without resetting the colours saved beside it. A
    /// colour state unreadable as a whole is reported by the next function.
    /// Shared by the deferred and resident drill-hole read paths: `walk`
    /// sends a given element through exactly one of them per decode, so
    /// calling this from both never doubles the warning for one load.
    fn warn_skipped_working_sections(&mut self, name: &str, style: Option<&Value>) {
        let Some(color) = style.and_then(|style| style.get("color")).filter(|color| !drill_color_unreadable(color)) else {
            return;
        };
        let count = skipped_working_sections(color);
        if count > 0 {
            self.bundle
                .warnings
                .push(tr!("omf-element-name-has-count-unreadable", name = name.to_string(), count = count.to_string()));
        }
    }

    /// Warn for each other part of a drill-hole dataset's saved style the
    /// lenient readers had to pass over or replace, once per load as above.
    fn warn_unreadable_style_parts(&mut self, name: &str, style: Option<&Value>) {
        let name = name.to_string();
        if let Some(color) = style.and_then(|style| style.get("color")) {
            // A state lost as a whole is said once, not part by part.
            if drill_color_unreadable(color) {
                self.bundle.warnings.push(tr!("omf-element-name-color-unreadable", name = name));
            } else if saved_too_few_color_stops(color) {
                self.bundle.warnings.push(tr!("omf-element-name-color-stops-unreadable", name = name));
            }
        }
    }

    /// Construct only explorer metadata. In particular, do not read any
    /// Parquet arrays, mesh accelerators, drill traces or raster pixels here.
    fn defer_element(&mut self, element: &omf_crate::Element) -> Result<bool> {
        use crate::model::{
            asset_residency::AssetSummary,
            block_model::{BlockBoundsSource, BlockModelSource},
            formats::block_model_data::{BlockModelMetadata, BlockVariable},
        };
        let style = element.metadata.get(META_STYLE);
        let name = element_name(element).to_owned();
        let preferred_id = element_id(element);
        let source_name = element_source_name(element);
        let source_format = element_source_format(element);
        let locator = self.payload_locator().with_context(|| tr!("err-omf-missing-asset-backing"))?;
        let path = virtual_path(self.source_name, &name, "omf");
        if kind(element) == Some("raster") {
            let section = self.element_section(element, MemberKind::Raster);
            let folder = self.element_folder(element, section);
            self.bundle.rasters.push(ImportedRaster {
                preferred_id,
                source_name,
                source_format,
                is_loaded: false,
                payload_source: Some(locator.clone()),
                deferred: Some((locator, AssetSummary::default())),
                folder,
                section,
                loaded: LoadedRasterTexture {
                    name,
                    path,
                    source_size: style_value(style, "source_size").unwrap_or([0; 2]),
                    preview_size: style_value(style, "preview_size").unwrap_or([0; 2]),
                    full_rgba: Arc::new(Vec::new()),
                    rgba: Arc::new(Vec::new()),
                    world_to_uv: style_value(style, "world_to_uv").unwrap_or([0.0; 6]),
                    projection: style_value(style, "projection").unwrap_or_else(|| self.project_crs.clone()),
                    driver_name: tr!("omf-texture"),
                },
            });
            return Ok(true);
        }
        if kind(element) == Some("drillhole_dataset") {
            let count = match &element.geometry {
                omf_crate::Geometry::Composite(group) => group
                    .elements
                    .iter()
                    .find(|child| kind(child) == Some("drillhole_collars"))
                    .and_then(|collars| match &collars.geometry {
                        omf_crate::Geometry::PointSet(points) => Some(points.vertices.item_count() as usize),
                        _ => None,
                    })
                    .unwrap_or_default(),
                _ => return Ok(false),
            };
            let section = self.element_section(element, MemberKind::DrillHole);
            let folder = self.element_folder(element, section);
            self.warn_skipped_working_sections(&name, style);
            self.warn_unreadable_style_parts(&name, style);
            self.bundle.drill_holes.push(ImportedDrillHoles {
                preferred_id,
                source_name,
                source_format,
                is_loaded: false,
                payload_source: Some(locator.clone()),
                deferred: Some((
                    locator,
                    AssetSummary {
                        primary_count: count,
                        ..Default::default()
                    },
                )),
                loaded: LoadedDrillHoleDataset {
                    source: DrillHoleSource::Omf { name: name.clone(), path },
                    name,
                    dataset: Arc::new(DrillHoleDataset::new(Vec::new())),
                },
                color: style_drill_color(style),
                folder,
                section,
            });
            return Ok(true);
        }
        match &element.geometry {
            omf_crate::Geometry::Surface(_) | omf_crate::Geometry::GridSurface(_) => {
                let (vertices, faces) = match &element.geometry {
                    omf_crate::Geometry::Surface(surface) => (surface.vertices.item_count() as usize, surface.triangles.item_count() as usize),
                    _ => (0, 0),
                };
                let mesh = Arc::new(Triangulation::empty());
                let spatial = Arc::new(crate::model::spatial::TriangleBvh::build(&mesh));
                let section = self.element_section(element, MemberKind::Triangulation);
                let folder = self.element_folder(element, section);
                let quality = self.element_quality(element, MemberKind::Triangulation);
                self.bundle.triangulations.push(ImportedTriangulation {
                    preferred_id,
                    source_name,
                    source_format,
                    geometry: element_geometry(element),
                    is_loaded: false,
                    payload_source: Some(locator.clone()),
                    deferred: Some((
                        locator,
                        AssetSummary {
                            primary_count: vertices,
                            secondary_count: faces,
                        },
                    )),
                    loaded: LoadedTriangulation {
                        name,
                        path,
                        mesh,
                        spatial,
                        edges: Vec::new(),
                        surface_face_order: Arc::new(Vec::new()),
                    },
                    color: style_value(style, "color").unwrap_or_else(|| element_color(element, [0.65, 0.68, 0.72, 1.0])),
                    line_color: style_value(style, "line_color").unwrap_or([0.05, 0.08, 0.10, 1.0]),
                    line_weight: style_value(style, "line_weight").unwrap_or(Some(1.0)),
                    raster_opacity: style_f32(style, "raster_opacity").unwrap_or(1.0),
                    raster_texture_id: style_value(style, "raster_texture_id"),
                    folder,
                    section,
                    quality,
                });
            }
            omf_crate::Geometry::PointSet(points) => {
                let bounds = (DVec3::ZERO, DVec3::ZERO);
                let section = self.element_section(element, MemberKind::PointCloud);
                let folder = self.element_folder(element, section);
                self.bundle.point_clouds.push(ImportedPointCloud {
                    preferred_id,
                    source_name,
                    source_format,
                    is_loaded: false,
                    payload_source: Some(locator.clone()),
                    deferred: Some((
                        locator,
                        AssetSummary {
                            primary_count: points.vertices.item_count() as usize,
                            ..Default::default()
                        },
                    )),
                    loaded: LoadedPointCloud {
                        name,
                        path,
                        points: Arc::new(Vec::new()),
                        colors: None,
                        classifications: None,
                        prepared: Arc::new(prepare_for_render(&[], None, None, bounds)),
                        bounds,
                    },
                    color: style_value(style, "color").unwrap_or_else(|| element_color(element, [0.85, 0.87, 0.9, 1.0])),
                    point_size: style_f32(style, "point_size").unwrap_or(0.1),
                    folder,
                    section,
                });
            }
            omf_crate::Geometry::BlockModel(geometry) => {
                let count = match &geometry.subblocks {
                    Some(omf_crate::Subblocks::Freeform { subblocks }) => subblocks.item_count() as usize,
                    Some(omf_crate::Subblocks::Regular { subblocks, .. }) => subblocks.item_count() as usize,
                    None => geometry
                        .grid
                        .count()
                        .into_iter()
                        .try_fold(1usize, |n, axis| n.checked_mul(axis as usize))
                        .with_context(|| tr!("err-omf-block-count-overflow"))?,
                };
                let variables: Vec<_> = element
                    .attributes
                    .iter()
                    .filter(|attribute| matches!(attribute.data, omf_crate::AttributeData::Number { .. } | omf_crate::AttributeData::Category { .. }))
                    // Typed now, before the values load, so lists of a deferred
                    // model's columns can tell numbers from categories. Loading
                    // replaces these with the full variables.
                    .map(|attribute| BlockVariable {
                        name: attribute.name.clone(),
                        // The kind the loaded model will give it, from the header
                        // alone, so the field lists of an unloaded model tell
                        // numbers from categories without reading any block.
                        physical_type: match &attribute.data {
                            omf_crate::AttributeData::Category { names, .. } if names.item_count() <= u64::from(u8::MAX) + 1 => "namedbyte",
                            omf_crate::AttributeData::Category { .. } => "namedshort",
                            _ => "double",
                        }
                        .to_owned(),
                        ..Default::default()
                    })
                    .collect();
                let variable_count = variables.len();
                let active_color_variable = style_value::<Option<String>>(style, "active_color_variable")
                    .flatten()
                    .or_else(|| variables.first().map(|variable| variable.name.clone()));
                let section = self.element_section(element, MemberKind::BlockModel);
                let folder = self.element_folder(element, section);
                self.bundle.block_models.push(ImportedBlockModel {
                    preferred_id,
                    source_name,
                    source_format,
                    is_loaded: false,
                    deferred: Some((
                        locator,
                        AssetSummary {
                            primary_count: count,
                            secondary_count: variable_count,
                        },
                    )),
                    loaded: LoadedBlockModel {
                        name,
                        source: BlockModelSource { path, csv_columns: None },
                        model: BlockModelData::unloaded(BlockModelMetadata {
                            n_blocks: count,
                            variables,
                            dims: geometry.grid.count().map(|n| n as usize),
                            ..Default::default()
                        })
                        .with_source_fingerprint(self.block_model_fingerprint(element)),
                        blocks: Arc::new(BlockBoundsSource::Explicit(Default::default())),
                        renderable_block_indices: Arc::new(RenderableBlockIndices::All(0)),
                        uniform_grid: None,
                        opaque_surface_blocks: None,
                        world_bounds: None,
                        active_color_variable,
                        active_values_cache: Default::default(),
                    },
                    color: style_value(style, "color").unwrap_or_else(|| element_color(element, [0.72, 0.72, 0.75, 1.0])),
                    slice: style_value(style, "slice"),
                    color_transfers: BTreeMap::new(),
                    hide_empty_color_values: style_bool(style, "hide_empty_color_values").unwrap_or(true),
                    reserve_mapping: style_value(style, "reserve_mapping").unwrap_or_default(),
                    reserve_included: style_bool(style, "reserve_included").unwrap_or(false),
                    folder,
                    section,
                });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn record_unsupported_content(&mut self, element: &omf_crate::Element) {
        let unknown_metadata = element
            .metadata
            .keys()
            .filter(|key| !KNOWN_ELEMENT_METADATA.contains(&key.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if !unknown_metadata.is_empty() {
            self.bundle.warnings.push(tr!(
                "err-omf-element-unsupported-metadata",
                name = element.name.to_string(),
                keys = unknown_metadata.join(", ")
            ));
        }
        if !element.description.trim().is_empty() {
            self.bundle.warnings.push(tr!("err-omf-element-description-dropped", name = element.name.to_string()));
        }

        let incline_design_kind = kind(element);
        let unsupported_attributes = element
            .attributes
            .iter()
            .filter(|attribute| {
                if matches!(
                    incline_design_kind,
                    Some("designs" | "design_database" | "design_lines" | "design_points" | "drillhole_dataset" | "raster")
                ) {
                    return false;
                }
                match &element.geometry {
                    omf_crate::Geometry::Surface(_) | omf_crate::Geometry::GridSurface(_) => !matches!(
                        attribute.data,
                        omf_crate::AttributeData::MappedTexture { .. } | omf_crate::AttributeData::ProjectedTexture { .. }
                    ),
                    omf_crate::Geometry::PointSet(_) => match attribute.data {
                        omf_crate::AttributeData::Color { .. } => false,
                        // Decoded by `read_point_classification`.
                        omf_crate::AttributeData::Category { .. } => attribute.name != POINT_CLASSIFICATION_ATTRIBUTE || attribute.location != omf_crate::Location::Vertices,
                        _ => true,
                    },
                    omf_crate::Geometry::BlockModel(_) => !matches!(attribute.data, omf_crate::AttributeData::Number { .. } | omf_crate::AttributeData::Category { .. }),
                    omf_crate::Geometry::LineSet(_) | omf_crate::Geometry::Composite(_) => true,
                }
            })
            .map(|attribute| attribute.name.clone())
            .collect::<Vec<_>>();
        if !unsupported_attributes.is_empty() {
            self.bundle.warnings.push(tr!(
                "err-omf-element-unsupported-attributes",
                name = element.name.to_string(),
                attributes = unsupported_attributes.join(", ")
            ));
        }
        for attribute in &element.attributes {
            if !attribute.description.trim().is_empty() || !attribute.metadata.is_empty() {
                self.bundle.warnings.push(tr!(
                    "err-omf-attribute-metadata-dropped",
                    attribute = attribute.name.to_string(),
                    name = element.name.to_string()
                ));
            }
        }
    }

    fn read_design(&mut self, element: &omf_crate::Element) -> Result<ProjectFile> {
        let omf_crate::Geometry::Composite(composite) = &element.geometry else {
            bail!(tr!("err-omf-designs-not-composite", name = element.name.to_string()));
        };
        let mut document = Document::new();
        // Legacy migration path: a file written before folders covered every
        // section carried the Designs list here instead of the project
        // record. `ensure` is idempotent, so carrying both keys is harmless.
        if let Some(names) = element.metadata.get(META_FOLDERS).and_then(|value| Vec::<String>::deserialize(value).ok()) {
            for name in names {
                self.bundle.folders.ensure(SectionKind::Designs, &name);
            }
        }
        for layer_element in &composite.elements {
            self.record_unsupported_content(layer_element);
            // Resolved first: `set_layer_section` below clears the layer's
            // folder when the section actually changes, so the folder must be
            // resolved against the section the layer ends up in, not Designs.
            let section = self.element_section(layer_element, MemberKind::Layer);
            let mut layer_template = layer_element.metadata.get(META_LAYER).and_then(|value| Layer::deserialize(value).ok());
            if let Some(layer) = layer_template.as_mut() {
                layer.elevation += self.project_origin.z as f32;
                if self.all_unloaded {
                    layer.loaded = false;
                }
            }
            let color = layer_template
                .as_ref()
                .map(|layer| layer.color)
                .unwrap_or_else(|| element_color(layer_element, [1.0, 1.0, 1.0, 1.0]));
            let layer_id = if let Some(layer) = layer_template.as_ref()
                && layer.id.0 <= u32::MAX as u64
                && document.layer(layer.id).is_none()
            {
                document.append_layer_snapshot(layer, std::iter::empty());
                layer.id
            } else {
                document.add_layer(
                    layer_template
                        .as_ref()
                        .map(|layer| layer.name.clone())
                        .unwrap_or_else(|| element_name(layer_element).to_owned()),
                    layer_template.as_ref().and_then(|layer| layer.color_index),
                    color,
                    !self.all_unloaded && layer_template.as_ref().is_none_or(|layer| layer.loaded),
                    layer_template.as_ref().map_or(0.0, |layer| layer.elevation),
                )
            };
            // An absent META_SECTION means the layer sits where its kind
            // naturally does - a file written before sections were tagged
            // loads every layer at Designs, same as before.
            document.set_layer_section(layer_id, section);
            // An absent key means root; a file written before folders existed
            // must load with every layer there. A name the project record did
            // not list is minted here so membership can never dangle.
            if let Some(folder) = layer_element.metadata.get(META_FOLDER).and_then(Value::as_str)
                && let Some(folder) = self.bundle.folders.ensure(section, folder)
            {
                document.set_layer_folder(layer_id, Some(folder));
            }
            document.set_layer_quality(layer_id, self.element_quality(layer_element, MemberKind::Layer));
            let children = match &layer_element.geometry {
                omf_crate::Geometry::Composite(layer) => layer.elements.as_slice(),
                _ => std::slice::from_ref(layer_element),
            };
            let mut lines = None;
            let mut points = None;
            for child in children {
                if !std::ptr::eq(layer_element, child) {
                    self.record_unsupported_content(child);
                }
                match (kind(child), &child.geometry) {
                    (Some("design_lines"), omf_crate::Geometry::LineSet(set)) => lines = Some((child, set)),
                    (Some("design_points"), omf_crate::Geometry::PointSet(set)) => points = Some((child, set)),
                    _ => self.append_design_geometry(&mut document, layer_id, child)?,
                }
            }
            let Some(records) = layer_element.metadata.get(META_OBJECTS) else {
                continue;
            };
            let records = Vec::<DesignRecord>::deserialize(records).with_context(|| tr!("err-omf-read-layer-objects", name = layer_element.name.to_string()))?;
            self.read_design_layer(&mut document, layer_id, records, lines, points)
                .with_context(|| tr!("err-omf-read-layer", name = layer_element.name.to_string()))?;
        }
        // Planning data that cannot be read is reported and left out rather
        // than failing the whole project or vanishing silently. The warning
        // also stands in front of the next save, which would otherwise
        // replace what is in the file with nothing.
        let mut unreadable = |what: &str, reason: String| {
            self.bundle.warnings.push(tr!(
                "err-omf-element-part-unreadable",
                name = element.name.to_string(),
                what = what.to_string(),
                reason = reason
            ));
        };
        if let Some(value) = element.metadata.get(META_RESERVE_FIELDS).cloned() {
            match serde_json::from_value::<Vec<ReserveField>>(value) {
                Ok(fields) => document.restore_reserve_fields(fields),
                Err(error) => unreadable(&tr!("err-omf-part-reserves"), error.to_string()),
            }
        }
        if let Some(value) = element.metadata.get(META_SOLIDS).cloned() {
            match serde_json::from_value::<Vec<Solid>>(value) {
                Ok(solids) => document.restore_solids(solids),
                Err(error) => unreadable(&tr!("err-omf-part-solids"), error.to_string()),
            }
        }
        if let Some(value) = element.metadata.get(META_HAULAGE).cloned() {
            let network = serde_json::from_value::<crate::model::haulage::HaulNetwork>(value)
                .map_err(anyhow::Error::from)
                .and_then(|mut network| network.validate().map(|()| network));
            match network {
                Ok(network) => document.restore_haulage(network),
                Err(error) => unreadable(&tr!("err-omf-part-haulage"), format!("{error:#}")),
            }
        }
        if let Some(value) = element.metadata.get(META_SCHEDULE).cloned() {
            // A schedule is refused whole rather than defaulted: a dig rate
            // that failed to parse must not come back as a plausible-looking
            // default, and a class an agent can no longer reach is a
            // reconciliation the user has to see.
            match read_schedule(value) {
                Ok(schedule) => document.restore_schedule(schedule),
                Err(reason) => unreadable("a schedule", reason),
            }
        }
        if let Some(value) = element.metadata.get(META_SCHEDULE_RESULT).cloned() {
            document.set_saved_schedule(crate::model::schedule::optimisation::blended::saved::SavedSchedule::from_value(value).map(std::sync::Arc::new));
        }
        // Files written before circles were their own variant store them as
        // closed two-vertex bulged polylines. Upgrade on load so no tool
        // downstream has to recognise the old encoding.
        document.promote_compact_circles();
        document.validate().with_context(|| tr!("err-omf-validate-designs", name = element.name.to_string()))?;
        let unloaded: Vec<_> = document.layers().iter().filter(|layer| !layer.loaded).map(|layer| layer.id).collect();
        for id in unloaded {
            if self.backing.is_some() {
                let stored = document.layer_payload(id).store()?;
                document.install_deferred_layer(id, stored);
            }
        }

        Ok(ProjectFile {
            format_version: project::PROJECT_FORMAT_VERSION,
            document,
            metadata: ProjectMetadata {
                name: element_name(element).to_owned(),
                coordinate_reference_system: self.project_crs.clone(),
                units: self.project_units.clone(),
                ..Default::default()
            },
            // The bundle's registry is the single source of truth for
            // membership; a decoded `ProjectFile` never carries its own.
            folders: FolderRegistry::default(),
            optimization: Default::default(),
            reference_links: Vec::new(),
        })
    }

    /// Rebuild a layer written by [`write_design_layer`]: each record, in
    /// order, takes the next run of `Lines` segments or the next `Points` row.
    fn read_design_layer(
        &mut self,
        document: &mut Document,
        layer: crate::model::LayerId,
        records: Vec<DesignRecord>,
        lines: Option<(&omf_crate::Element, &omf_crate::LineSet)>,
        points: Option<(&omf_crate::Element, &omf_crate::PointSet)>,
    ) -> Result<()> {
        let object_column = |element: &omf_crate::Element, name: &str| -> Result<Option<Vec<Option<f64>>>> {
            element
                .attributes
                .iter()
                .find(|attribute| attribute.name == name)
                .and_then(|attribute| match &attribute.data {
                    omf_crate::AttributeData::Number { values, .. } => Some(values),
                    _ => None,
                })
                .map(|values| read_numbers(self.reader, values))
                .transpose()
        };

        let (mut line_vertices, mut segments, mut segment_objects, mut bulges) = (Vec::new(), Vec::new(), Vec::new(), None);
        if let Some((element, set)) = lines {
            let offset = self.project_origin + DVec3::from_array(set.origin);
            line_vertices = self.read_vertices(&set.vertices)?.into_iter().map(|point| point + offset).collect();
            segments = self.reader.array_segments_vec(&set.segments)?;
            segment_objects = object_column(element, DESIGN_OBJECT_ATTRIBUTE)?.with_context(|| tr!("err-omf-design-lines-no-objects"))?;
            bulges = object_column(element, DESIGN_BULGE_ATTRIBUTE)?;
            if segment_objects.len() != segments.len() || bulges.as_ref().is_some_and(|bulges| bulges.len() != segments.len()) {
                bail!(tr!("err-omf-design-lines-length-mismatch"));
            }
        }
        let (mut point_vertices, mut point_objects) = (Vec::new(), Vec::new());
        if let Some((element, set)) = points {
            let offset = self.project_origin + DVec3::from_array(set.origin);
            point_vertices = self.read_vertices(&set.vertices)?.into_iter().map(|point| point + offset).collect();
            point_objects = object_column(element, DESIGN_OBJECT_ATTRIBUTE)?.with_context(|| tr!("err-omf-design-points-no-objects"))?;
            if point_objects.len() != point_vertices.len() {
                bail!(tr!("err-omf-design-points-length-mismatch"));
            }
        }

        let mut next_segment = 0;
        let mut next_point = 0;
        for record in records {
            let (id, hidden) = match &record {
                DesignRecord::Point { id, hidden, .. }
                | DesignRecord::Polyline { id, hidden, .. }
                | DesignRecord::PitDesign { id, hidden, .. }
                | DesignRecord::Circle { id, hidden, .. }
                | DesignRecord::Text { id, hidden, .. } => (*id, *hidden),
            };
            let belongs = |value: Option<f64>| value == Some(id as f64);
            let mut take_point = || -> Result<DVec3> {
                if !point_objects.get(next_point).copied().is_some_and(belongs) {
                    bail!(tr!("err-omf-design-object-no-point", id = id.to_string()));
                }
                next_point += 1;
                Ok(point_vertices[next_point - 1])
            };
            let run_start = next_segment;
            let mut take_run = || -> Result<std::ops::Range<usize>> {
                while segment_objects.get(next_segment).copied().is_some_and(belongs) {
                    next_segment += 1;
                }
                if next_segment == run_start {
                    bail!(tr!("err-omf-design-object-no-segments", id = id.to_string()));
                }
                Ok(run_start..next_segment)
            };
            let object_id = crate::model::ObjectId(id);
            let object = match record {
                DesignRecord::Point { color, .. } => Object::Point {
                    id: object_id,
                    layer,
                    pos: take_point()?,
                    color,
                },
                DesignRecord::Text {
                    color, content, height, rotation, ..
                } => Object::Text {
                    id: object_id,
                    layer,
                    pos: take_point()?,
                    content,
                    height,
                    rotation,
                    color,
                },
                DesignRecord::Circle {
                    color,
                    fill,
                    line_weight,
                    center,
                    radius,
                    ..
                } => {
                    take_run()?;
                    Object::Circle {
                        id: object_id,
                        layer,
                        center: center + self.project_origin,
                        radius,
                        color,
                        fill,
                        line_weight,
                    }
                }
                DesignRecord::PitDesign { color, line_weight, pit, .. } => {
                    let run = take_run()?;
                    let run_segments = &segments[run.clone()];
                    let first = run_segments[0][0];
                    let count = run_segments.len();
                    let closed = count >= 3 && run_segments[count - 1] == [first + count as u32 - 1, first];
                    let sequential = run_segments[..count - 1]
                        .iter()
                        .enumerate()
                        .all(|(index, segment)| *segment == [first + index as u32, first + index as u32 + 1]);
                    let vertices = line_vertices.get(first as usize..first as usize + count);
                    let (true, true, Some(vertices)) = (closed, sequential, vertices) else {
                        bail!(tr!("err-omf-design-polyline-not-continuous", id = id.to_string()));
                    };
                    let bulge = |index: usize| bulges.as_ref().and_then(|bulges| bulges.get(run.start + index).copied().flatten()).unwrap_or(0.0);
                    let verts: Vec<PolyVertex> = vertices.iter().enumerate().map(|(index, pos)| PolyVertex { pos: *pos, bulge: bulge(index) }).collect();
                    let mut pit = pit;
                    // Its string came offset by the file's origin; what it
                    // holds in coordinates moves with it.
                    if self.project_origin != DVec3::ZERO {
                        pit.translate(self.project_origin, &verts);
                    }
                    Object::PitDesign {
                        id: object_id,
                        layer,
                        verts,
                        color,
                        line_weight,
                        pit,
                    }
                }
                DesignRecord::Polyline { color, fill, line_weight, .. } => {
                    let run = take_run()?;
                    let run_segments = &segments[run.clone()];
                    let first = run_segments[0][0];
                    let closed = run_segments.len() >= 2 && run_segments[run_segments.len() - 1][1] == first;
                    let count = if closed { run_segments.len() } else { run_segments.len() + 1 };
                    let sequential = run_segments[..count - 1]
                        .iter()
                        .enumerate()
                        .all(|(index, segment)| *segment == [first + index as u32, first + index as u32 + 1]);
                    let vertices = line_vertices.get(first as usize..first as usize + count);
                    let (true, Some(vertices)) = (sequential, vertices) else {
                        bail!(tr!("err-omf-design-polyline-not-continuous", id = id.to_string()));
                    };
                    let bulge = |index: usize| bulges.as_ref().and_then(|bulges| bulges.get(run.start + index).copied().flatten()).unwrap_or(0.0);
                    Object::Polyline {
                        id: object_id,
                        layer,
                        verts: vertices
                            .iter()
                            .enumerate()
                            .map(|(index, pos)| PolyVertex {
                                pos: *pos,
                                bulge: if index < run_segments.len() { bulge(index) } else { 0.0 },
                            })
                            .collect(),
                        closed,
                        color,
                        fill,
                        line_weight,
                    }
                }
            };
            let id = if id <= u32::MAX as u64 && document.get_object(object_id).is_none() {
                object_id
            } else {
                document.allocate_object_id()
            };
            document.insert_object(object.with_id_and_layer(id, layer));
            if hidden {
                document.set_object_hidden(id, true);
            }
        }
        if next_segment != segments.len() || next_point != point_vertices.len() {
            bail!(tr!("err-omf-design-layer-orphan-geometry"));
        }
        Ok(())
    }

    fn append_design_geometry(&mut self, document: &mut Document, layer: crate::model::LayerId, element: &omf_crate::Element) -> Result<()> {
        match &element.geometry {
            omf_crate::Geometry::PointSet(points) => {
                let offset = self.project_origin + DVec3::from_array(points.origin);
                for point in self.read_vertices(&points.vertices)? {
                    let pos = point + offset;
                    let color = ObjectColor::Fixed(element_color(element, [1.0; 4]));
                    document.add_object(|id| Object::Point { id, layer, pos, color });
                }
            }
            omf_crate::Geometry::LineSet(lines) => {
                let offset = self.project_origin + DVec3::from_array(lines.origin);
                let vertices = self.read_vertices(&lines.vertices)?.into_iter().map(|point| point + offset).collect::<Vec<_>>();
                let segments = self.reader.array_segments_vec(&lines.segments)?;
                for (points, closed) in line_strings(&vertices, &segments) {
                    let color = ObjectColor::Fixed(element_color(element, [1.0; 4]));
                    document.add_object(|id| Object::Polyline {
                        id,
                        layer,
                        verts: points.into_iter().map(PolyVertex::straight).collect(),
                        closed,
                        color,
                        fill: FillStyle::Clear,
                        line_weight: 1.0,
                    });
                }
            }
            _ => self.bundle.warnings.push(tr!("err-omf-designs-nested-unsupported", name = element.name.to_string())),
        }
        Ok(())
    }

    fn read_generic_lines(&mut self, element: &omf_crate::Element, lines: &omf_crate::LineSet) -> Result<()> {
        let color = element_color(element, [1.0, 1.0, 1.0, 1.0]);
        let layer = self.generic_design.add_layer(element_name(element).to_owned(), None, color, true, 0.0);
        // Borrow splitting through a temporary avoids borrowing `self` and
        // `generic_design` mutably at the same time.
        let offset = self.project_origin + DVec3::from_array(lines.origin);
        let vertices = self.read_vertices(&lines.vertices)?.into_iter().map(|point| point + offset).collect::<Vec<_>>();
        let segments = self.reader.array_segments_vec(&lines.segments)?;
        for (points, closed) in line_strings(&vertices, &segments) {
            self.generic_design.add_object(|id| Object::Polyline {
                id,
                layer,
                verts: points.into_iter().map(PolyVertex::straight).collect(),
                closed,
                color: ObjectColor::ByLayer,
                fill: FillStyle::Clear,
                line_weight: 1.0,
            });
        }
        Ok(())
    }

    fn read_surface(&mut self, element: &omf_crate::Element, surface: &omf_crate::Surface) -> Result<()> {
        let offset = self.project_origin + DVec3::from_array(surface.origin);
        let vertices = self
            .read_vertices(&surface.vertices)?
            .into_iter()
            .map(|point| Vertex::new(point.x + offset.x, point.y + offset.y, point.z + offset.z))
            .collect();
        let faces = self.reader.array_triangles_vec(&surface.triangles)?;
        self.push_triangulation(element, vertices, faces)
    }

    /// A grid surface's cell sizes along `u` and `v`, and its height at every
    /// corner: zero where the file stores none.
    fn grid_surface_heights(&self, element: &omf_crate::Element, surface: &omf_crate::GridSurface) -> Result<([Vec<f64>; 2], Vec<f64>)> {
        let [u_sizes, v_sizes] = self.grid2_sizes(&surface.grid)?;
        let vertex_count = (u_sizes.len() + 1).checked_mul(v_sizes.len() + 1).with_context(|| tr!("err-omf-grid-vertex-overflow"))?;
        ensure_items(vertex_count as u64, &tr!("err-omf-items-grid-vertices"))?;
        let heights = if let Some(values) = &surface.heights {
            let values = collect_results(self.reader.array_scalars(values)?)?;
            if values.len() != vertex_count {
                bail!(tr!(
                    "err-omf-grid-heights-mismatch",
                    name = element.name.to_string(),
                    heights = values.len().to_string(),
                    vertices = vertex_count.to_string()
                ));
            }
            values
        } else {
            vec![0.0; vertex_count]
        };
        Ok(([u_sizes, v_sizes], heights))
    }

    fn read_grid_surface(&mut self, element: &omf_crate::Element, surface: &omf_crate::GridSurface) -> Result<()> {
        let ([u_sizes, v_sizes], heights) = self.grid_surface_heights(element, surface)?;
        let u_edges = cumulative_edges(&u_sizes);
        let v_edges = cumulative_edges(&v_sizes);
        let width = u_edges.len();
        let vertex_count = heights.len();
        let origin = self.project_origin + DVec3::from_array(surface.orient.origin);
        let u = DVec3::from_array(surface.orient.u);
        let v = DVec3::from_array(surface.orient.v);
        let normal = u.cross(v).normalize_or_zero();
        let mut vertices = Vec::with_capacity(vertex_count);
        for (v_index, v_offset) in v_edges.iter().copied().enumerate() {
            for (u_index, u_offset) in u_edges.iter().copied().enumerate() {
                let index = v_index * width + u_index;
                let point = origin + u * u_offset + v * v_offset + normal * heights[index];
                vertices.push(Vertex::new(point.x, point.y, point.z));
            }
        }
        let face_count = u_sizes
            .len()
            .checked_mul(v_sizes.len())
            .and_then(|cells| cells.checked_mul(2))
            .with_context(|| tr!("err-omf-grid-face-overflow"))?;
        ensure_items(face_count as u64, &tr!("err-omf-items-grid-faces"))?;
        let mut faces = Vec::with_capacity(face_count);
        for row in 0..v_sizes.len() {
            for column in 0..u_sizes.len() {
                let a = (row * width + column) as u32;
                let b = a + 1;
                let d = ((row + 1) * width + column) as u32;
                let c = d + 1;
                faces.extend([[a, b, c], [a, c, d]]);
            }
        }
        self.push_triangulation(element, vertices, faces)
    }

    fn push_triangulation(&mut self, element: &omf_crate::Element, vertices: Vec<Vertex>, faces: Vec<[u32; 3]>) -> Result<()> {
        let geometry = element_geometry(element);
        let mesh = Arc::new(Triangulation::from_vertices_and_faces(vertices, faces).with_context(|| tr!("err-omf-build-surface", name = element.name.to_string()))?);
        let spatial = Arc::new(crate::model::spatial::TriangleBvh::for_surface(&mesh));
        let edges = Vec::new();
        let surface_face_order = Arc::new(spatial_surface_face_order(&mesh));
        let style = element.metadata.get(META_STYLE);
        let color = style_value(style, "color").unwrap_or_else(|| element_color(element, [0.65, 0.68, 0.72, 1.0]));
        let section = self.element_section(element, MemberKind::Triangulation);
        let folder = self.element_folder(element, section);
        let quality = self.element_quality(element, MemberKind::Triangulation);
        let payload_source = self.payload_locator();
        self.bundle.triangulations.push(ImportedTriangulation {
            preferred_id: element_id(element),
            source_name: element_source_name(element),
            source_format: element_source_format(element),
            geometry,
            loaded: LoadedTriangulation {
                name: element_name(element).to_owned(),
                path: virtual_path(self.source_name, element_name(element), "obj"),
                mesh,
                spatial,
                edges,
                surface_face_order,
            },
            deferred: None,
            payload_source,
            is_loaded: style_loaded(style),
            color,
            line_color: style_value(style, "line_color").unwrap_or([0.05, 0.08, 0.10, 1.0]),
            line_weight: style
                .and_then(|value| value.get("line_weight"))
                .and_then(|value| Deserialize::deserialize(value).ok())
                .unwrap_or(Some(1.0)),
            raster_opacity: style_f32(style, "raster_opacity").unwrap_or(1.0),
            raster_texture_id: style_value(style, "raster_texture_id"),
            folder,
            section,
            quality,
        });
        Ok(())
    }

    fn read_point_cloud(&mut self, element: &omf_crate::Element, points: &omf_crate::PointSet) -> Result<()> {
        let offset = self.project_origin + DVec3::from_array(points.origin);
        let mut positions = self.read_vertices(&points.vertices)?;
        // Applying the offset and measuring the bounds are both full sweeps of
        // an array that can run to gigabytes, so they share one pass.
        let bounds = shift_and_measure(&mut positions, offset);
        if positions.is_empty() {
            self.bundle.warnings.push(tr!("err-omf-point-set-empty", name = element.name.to_string()));
            return Ok(());
        }
        let colors = element
            .attributes
            .iter()
            .find_map(|attribute| match (&attribute.location, &attribute.data) {
                (omf_crate::Location::Vertices, omf_crate::AttributeData::Color { values }) => Some(values),
                _ => None,
            })
            .map(|values| {
                ensure_items(values.item_count(), &tr!("err-omf-items-colours"))?;
                anyhow::Ok(
                    self.reader
                        .array_colors_vec(values)?
                        .into_iter()
                        .map(|color| u32::from_le_bytes(color.unwrap_or([255; 4])))
                        .collect::<Vec<_>>(),
                )
            })
            .transpose()?;
        let classifications = self.read_point_classification(element, positions.len())?;
        if classifications.is_none() && element.attributes.iter().any(|attribute| attribute.name == POINT_CLASSIFICATION_ATTRIBUTE) {
            self.bundle.warnings.push(tr!("err-omf-classification-undecodable", name = element.name.to_string()));
        }
        let bounds = bounds.with_context(|| tr!("err-omf-point-set-no-finite", name = element.name.to_string()))?;
        let prepared = prepare_for_render(&positions, colors.as_deref(), classifications.as_deref(), bounds);
        let style = element.metadata.get(META_STYLE);
        let section = self.element_section(element, MemberKind::PointCloud);
        let folder = self.element_folder(element, section);
        let payload_source = self.payload_locator();
        self.bundle.point_clouds.push(ImportedPointCloud {
            preferred_id: element_id(element),
            source_name: element_source_name(element),
            source_format: element_source_format(element),
            loaded: LoadedPointCloud {
                name: element_name(element).to_owned(),
                path: virtual_path(self.source_name, element_name(element), "pcd"),
                points: Arc::new(positions),
                colors: colors.map(Arc::new),
                classifications: classifications.map(Arc::new),
                prepared: Arc::new(prepared),
                bounds,
            },
            deferred: None,
            payload_source,
            is_loaded: style_loaded(style),
            color: style_value(style, "color").unwrap_or_else(|| element_color(element, [0.85, 0.87, 0.9, 1.0])),
            point_size: style_f32(style, "point_size").unwrap_or(0.1),
            folder,
            section,
        });
        Ok(())
    }

    /// Recover the ASPRS classification column written by
    /// [`write_point_classification`].
    ///
    /// Anything that does not line up - a foreign file's own `Classification`
    /// attribute, a missing code sidecar, a length that disagrees with the
    /// point count - yields `None` rather than a guess: a wrong classification
    /// silently changes which points a bare-earth surface is built from.
    fn read_point_classification(&self, element: &omf_crate::Element, point_count: usize) -> Result<Option<Vec<u8>>> {
        let Some((values, names, attributes)) = element.attributes.iter().find_map(|attribute| match (&attribute.location, &attribute.data) {
            (omf_crate::Location::Vertices, omf_crate::AttributeData::Category { values, names, attributes, .. }) if attribute.name == POINT_CLASSIFICATION_ATTRIBUTE => {
                Some((values, names, attributes))
            }
            _ => None,
        }) else {
            return Ok(None);
        };
        let category_count = collect_results(self.reader.array_names(names)?)?.len();
        let codes = attributes
            .iter()
            .find(|attribute| attribute.name == "Incline category code" && attribute.location == omf_crate::Location::Categories)
            .and_then(|attribute| match &attribute.data {
                omf_crate::AttributeData::Number { values, .. } => Some(values),
                _ => None,
            })
            .map(|values| read_numbers(self.reader, values))
            .transpose()?
            .map(|values| {
                values
                    .into_iter()
                    .map(|value| {
                        value
                            .filter(|value| value.is_finite() && value.fract() == 0.0 && (0.0..=255.0).contains(value))
                            .map(|value| value as u8)
                    })
                    .collect::<Option<Vec<u8>>>()
            });
        let Some(Some(codes)) = codes else {
            return Ok(None);
        };
        if codes.len() != category_count {
            return Ok(None);
        }
        ensure_items(values.item_count(), &tr!("err-omf-items-classifications"))?;
        let values = self.reader.array_indices_vec(values)?;
        if values.len() != point_count {
            return Ok(None);
        }
        Ok(Some(
            values
                .into_par_iter()
                .map(|value| {
                    value
                        .and_then(|index| codes.get(index as usize).copied())
                        .unwrap_or(crate::model::point_cloud::CLASS_UNCLASSIFIED)
                })
                .collect(),
        ))
    }

    fn read_block_model(&mut self, element: &omf_crate::Element, geometry: &omf_crate::BlockModel) -> Result<()> {
        let sizes = self.grid3_sizes(&geometry.grid)?;
        let edges = sizes.each_ref().map(|axis| cumulative_edges(axis));
        let count = geometry.grid.count().map(|count| count as usize);
        // Parents are kept only for a parent-block attribute to be spread over
        // its sub-blocks, which most models have none of.
        let spreads_parents = element.attributes.iter().any(|attribute| attribute.location == omf_crate::Location::Primitives);
        let location = if geometry.subblocks.is_some() {
            omf_crate::Location::Subblocks
        } else {
            omf_crate::Location::Primitives
        };
        let reader = self.reader;
        let rotation = DMat3::from_cols(
            DVec3::from_array(geometry.orient.u),
            DVec3::from_array(geometry.orient.v),
            DVec3::from_array(geometry.orient.w),
        );
        let origin = self.project_origin + DVec3::from_array(geometry.orient.origin);
        let read_geometry = || -> Result<(BlockGeometry, Vec<usize>, Option<GeometrySummary>)> {
            let mut blocks = BlockBatches::default();
            let mut parent_indices = Vec::new();
            let mut summary = None;
            match &geometry.subblocks {
                None => {
                    let total = count
                        .into_iter()
                        .try_fold(1usize, |total, count| total.checked_mul(count))
                        .with_context(|| tr!("err-omf-block-count-overflows"))?;
                    ensure_items(total as u64, &tr!("err-omf-items-blocks"))?;
                    for k in 0..count[2] {
                        for j in 0..count[1] {
                            for i in 0..count[0] {
                                blocks.push(BlockBounds {
                                    lower: DVec3::new(edges[0][i], edges[1][j], edges[2][k]),
                                    upper: DVec3::new(edges[0][i + 1], edges[1][j + 1], edges[2][k + 1]),
                                });
                            }
                        }
                    }
                }
                Some(omf_crate::Subblocks::Freeform { subblocks }) => {
                    ensure_items(subblocks.item_count(), &tr!("err-omf-items-free-subblocks"))?;
                    // Decoded and stored a row group per thread, a window of
                    // groups at a time, then added in order: one thread
                    // decoding a model of a hundred million blocks took over
                    // twenty seconds. A group's corners become its bounds in
                    // place, and what a thread hands back is already compact.
                    let groups = reader.array_freeform_subblock_groups(subblocks)?;
                    let order: Vec<usize> = (0..groups.len()).collect();
                    let mut whole = GeometrySummary::default();
                    for window in order.chunks(rayon::current_num_threads().max(1)) {
                        let decoded: Vec<Result<DecodedGroup>> = window
                            .par_iter()
                            .map(|&group| {
                                let (parents, mut corners) = groups.read(group)?;
                                for (row, parent) in parents.iter().enumerate() {
                                    for axis in 0..3 {
                                        let (lower, size) = parent_span(&edges[axis], parent[axis])?;
                                        corners[axis][row] = lower + size * corners[axis][row];
                                        corners[axis + 3][row] = lower + size * corners[axis + 3][row];
                                    }
                                }
                                let mut indices = Vec::with_capacity(if spreads_parents { parents.len() } else { 0 });
                                for parent in parents {
                                    let index = block_parent_index(parent, count)?;
                                    if spreads_parents {
                                        indices.push(index);
                                    }
                                }
                                let summary = GeometrySummary::of(&corners, origin, rotation);
                                Ok(DecodedGroup {
                                    columns: corners.map(|values| BlockColumn::from_values(&values)),
                                    parents: indices,
                                    summary,
                                })
                            })
                            .collect();
                        for group in decoded {
                            let group = group?;
                            blocks.append(group.columns);
                            parent_indices.extend(group.parents);
                            whole = whole.join(group.summary);
                        }
                    }
                    summary = Some(whole);
                }
                Some(omf_crate::Subblocks::Regular { count: sub_count, subblocks, .. }) => {
                    ensure_items(subblocks.item_count(), &tr!("err-omf-items-regular-subblocks"))?;
                    for item in reader.array_regular_subblocks(subblocks)? {
                        let (parent, corners) = item?;
                        let fractions: [f64; 3] = std::array::from_fn(|axis| f64::from(corners[axis]) / f64::from(sub_count[axis]));
                        let max_fractions: [f64; 3] = std::array::from_fn(|axis| f64::from(corners[axis + 3]) / f64::from(sub_count[axis]));
                        blocks.push(subblock_bounds(
                            parent,
                            [fractions[0], fractions[1], fractions[2], max_fractions[0], max_fractions[1], max_fractions[2]],
                            &edges,
                        )?);
                        let parent = block_parent_index(parent, count)?;
                        if spreads_parents {
                            parent_indices.push(parent);
                        }
                    }
                }
            }
            Ok((blocks.finish(), parent_indices, summary))
        };
        // Each variable is its own array, so they decode side by side; a
        // block model's variables are usually far more numerous than its row groups.
        let read_columns = |parent_indices: &[usize]| -> Result<Vec<BlockModelColumn>> {
            let read: Vec<(&omf_crate::Attribute, Option<&[usize]>)> = element
                .attributes
                .iter()
                .filter_map(|attribute| {
                    if location == omf_crate::Location::Subblocks && attribute.location == omf_crate::Location::Primitives {
                        Some((attribute, Some(parent_indices)))
                    } else if attribute.location == location {
                        Some((attribute, None))
                    } else {
                        None
                    }
                })
                .collect();
            // The threads shared between the attributes, so what is decoded
            // but not yet added stays near one row group per thread.
            let window = rayon::current_num_threads() / read.len().max(1);
            Ok(read
                .into_par_iter()
                .map(|(attribute, expansion)| read_block_column(reader, attribute, expansion, window))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect())
        };
        let upper = DVec3::new(*edges[0].last().unwrap_or(&0.0), *edges[1].last().unwrap_or(&0.0), *edges[2].last().unwrap_or(&0.0));
        // A regular grid without sub-blocks is read as the regular model it
        // is: its blocks are its grid, with no bounds held for each.
        let (model, blocks, summary) = if let (None, omf_crate::Grid3::Regular { size, .. }) = (&geometry.subblocks, &geometry.grid) {
            let total = count
                .into_iter()
                .try_fold(1usize, |total, count| total.checked_mul(count))
                .with_context(|| tr!("err-omf-block-count-overflows"))?;
            ensure_items(total as u64, &tr!("err-omf-items-blocks"))?;
            let columns = read_columns(&[])?;
            let model = BlockModelData::from_regular_grid(DVec3::ZERO, DVec3::from_array(*size), count, columns)?;
            let grid = crate::model::block_model::RegularBlockBounds::new(DVec3::ZERO, model.metadata.upper, count, None, total).map_err(anyhow::Error::msg)?;
            (model, BlockBoundsSource::Regular(grid), None)
        } else {
            // The bounds are six more arrays, and decode beside the rest unless
            // the rest need the parents they hold.
            let (blocks, summary, columns) = if spreads_parents {
                let (blocks, parent_indices, summary) = read_geometry()?;
                let columns = read_columns(&parent_indices)?;
                (blocks, summary, columns)
            } else {
                let (geometry, columns) = rayon::join(read_geometry, || read_columns(&[]));
                let (blocks, _, summary) = geometry?;
                (blocks, summary, columns?)
            };
            if blocks.len() == 0 {
                self.bundle.warnings.push(tr!("err-omf-block-model-empty", name = element.name.to_string()));
                return Ok(());
            }
            let model = BlockModelData::from_columns(blocks.len(), DVec3::ZERO, upper, columns, blocks.heap_bytes())?;
            (model, BlockBoundsSource::Explicit(blocks), summary)
        };
        let model = model.with_transform(origin, rotation)?.with_source_fingerprint(self.block_model_fingerprint(element));
        let blocks = Arc::new(blocks);
        let renderable = Arc::new(RenderableBlockIndices::All(blocks.len()));
        // What the decoding already found is not looked for again.
        let uniform_grid = match (&*blocks, &summary) {
            (BlockBoundsSource::Explicit(geometry), Some(summary)) => summary.least_lower.and_then(|origin| crate::model::block_model::detect_uniform_grid_from(geometry, origin)),
            _ => blocks.uniform_grid(),
        };
        let opaque_surface_blocks = uniform_grid.as_ref().map_or_else(
            || opaque_irregular_surface_block_count(&blocks, &renderable),
            |grid| opaque_surface_block_count(&blocks, &renderable, grid),
        );
        let world_bounds = match &summary {
            Some(summary) => summary.world,
            None => compute_world_bounds(&model, &blocks, &renderable),
        };
        let style = element.metadata.get(META_STYLE);
        let active_color_variable = style_value::<Option<String>>(style, "active_color_variable")
            .flatten()
            .filter(|name| model.variable(name).is_some())
            .or_else(|| model.color_variables().into_iter().find(|variable| !variable.special).map(|variable| variable.name.clone()));
        let active_values_cache = OpenBlockModel::prepare_active_values_cache(&model, &renderable, active_color_variable.as_deref());
        let color_transfers = self.read_block_color_transfers(element, &model, &renderable, style, active_color_variable.as_deref());
        let section = self.element_section(element, MemberKind::BlockModel);
        let folder = self.element_folder(element, section);
        self.bundle.block_models.push(ImportedBlockModel {
            preferred_id: element_id(element),
            source_name: element_source_name(element),
            source_format: element_source_format(element),
            loaded: LoadedBlockModel {
                name: element_name(element).to_owned(),
                source: crate::model::block_model::BlockModelSource {
                    path: virtual_path(self.source_name, element_name(element), "csv"),
                    csv_columns: None,
                },
                model,
                blocks,
                renderable_block_indices: renderable,
                uniform_grid,
                opaque_surface_blocks,
                world_bounds,
                active_color_variable,
                active_values_cache,
            },
            deferred: None,
            is_loaded: style_loaded(style),
            color: style_value(style, "color").unwrap_or_else(|| element_color(element, [0.72, 0.72, 0.75, 1.0])),
            slice: style_value(style, "slice"),
            color_transfers,
            hide_empty_color_values: style_bool(style, "hide_empty_color_values").unwrap_or(true),
            reserve_mapping: style_value(style, "reserve_mapping").unwrap_or_default(),
            reserve_included: style_bool(style, "reserve_included").unwrap_or(false),
            folder,
            section,
        });
        Ok(())
    }

    /// Colormaps for this element's variables, taken from the OMF attributes
    /// themselves.
    ///
    /// The attribute is the authority: a number attribute's `colormap` and a
    /// category attribute's `gradient` are where a colormap lives, so that is
    /// where Incline Design reads it from and writes it back to. `incline:style` is
    /// consulted only to migrate projects written before that was true, and is
    /// never written any more - one representation, so nothing can drift.
    ///
    /// A colormap that fails to decode is skipped with a warning rather than
    /// failing the import: colours are not worth losing a model over.
    fn read_block_color_transfers(
        &self,
        element: &omf_crate::Element,
        model: &BlockModelData,
        renderable: &RenderableBlockIndices,
        style: Option<&Value>,
        active_color_variable: Option<&str>,
    ) -> BTreeMap<String, ColorTransferFunction> {
        let variable_range = |name: &str| -> Option<(f64, f64)> {
            let variable = model.variable(name)?;
            let default = crate::model::block_model::color_variable_default(variable);
            let values = model.shared_numeric_values(name)?;
            crate::model::block_model::render_value_range(&values, renderable, default)
        };

        let mut transfers = BTreeMap::new();
        for attribute in &element.attributes {
            let Some(variable) = model.variable(&attribute.name) else {
                continue;
            };
            match &attribute.data {
                omf_crate::AttributeData::Number { colormap: Some(colormap), .. } => match read_number_colormap(self.reader, colormap) {
                    Ok(transfer) => {
                        transfers.insert(attribute.name.clone(), transfer);
                    }
                    Err(error) => crate::userspace_warn!(
                        "{}",
                        crate::i18n::tr!(
                            "omf-ignoring-colour-map-omf-attribute",
                            attribute = attribute.name.to_string(),
                            error = format!("{error:#}")
                        )
                    ),
                },
                // Category colours arrive on the column as `category_colors`
                // (see `read_block_column`) and are already merged into the
                // variable, so the colormap is built from there.
                omf_crate::AttributeData::Category { gradient: Some(_), .. } => {
                    transfers.insert(attribute.name.clone(), crate::model::block_model::categorical_color_transfer(variable));
                }
                _ => {}
            }
        }

        // Projects written before colormaps lived in the attribute.
        if let Some(stored) = style_value::<BTreeMap<String, StoredColorTransferFunction>>(style, "color_transfers") {
            for (name, transfer) in stored {
                let range = variable_range(&name);
                transfers.insert(name, transfer.resolve(range));
            }
        } else if let Some(stored) = style_value::<StoredColorTransferFunction>(style, "color_transfer") {
            // Older still: one ramp per model, belonging to whichever variable
            // was active.
            if let Some(name) = active_color_variable {
                let range = variable_range(name);
                transfers.insert(name.to_owned(), stored.resolve(range));
            }
        }
        for (name, transfer) in &mut transfers {
            transfer.sanitise(variable_range(name));
        }
        transfers
    }

    /// Rebuild a prismoid grid written by [`write_prismoid_grid`] from its
    /// roof, floor, mask and cut cells; the outline is derived, so it is not
    /// read.
    fn read_prismoid_grid(&mut self, element: &omf_crate::Element) -> Result<LoadedPrismoidGrid> {
        let name = element_name(element);
        let omf_crate::Geometry::Composite(composite) = &element.geometry else {
            bail!(tr!("err-omf-prismoid-not-composite", name = name.to_string()));
        };
        let part = |part_kind: &str| composite.elements.iter().find(|child| kind(child) == Some(part_kind));
        let (Some(roof), Some(floor)) = (part("prismoid_roof"), part("prismoid_floor")) else {
            bail!(tr!("err-omf-prismoid-no-roof-floor", name = name.to_string()));
        };
        let (omf_crate::Geometry::GridSurface(roof_surface), omf_crate::Geometry::GridSurface(floor_surface)) = (&roof.geometry, &floor.geometry) else {
            bail!(tr!("err-omf-prismoid-not-grid-surfaces", name = name.to_string()));
        };
        let (sizes, roof_heights) = self.grid_surface_heights(roof, roof_surface)?;
        let (floor_sizes, floor_heights) = self.grid_surface_heights(floor, floor_surface)?;
        let orient = roof_surface.orient;
        if orient != floor_surface.orient || sizes != floor_sizes {
            bail!(tr!("err-omf-prismoid-lattices-differ", name = name.to_string()));
        }
        if orient.u[2].abs() > 1e-9 || orient.v[2].abs() > 1e-9 {
            bail!(tr!("err-omf-prismoid-not-horizontal", name = name.to_string()));
        }
        // Heights are elevations above the orient's plane.
        let base = self.project_origin + DVec3::from_array(orient.origin);
        let [u_sizes, v_sizes] = sizes;
        let lattice = Lattice {
            origin: base.truncate(),
            u: DVec2::new(orient.u[0], orient.u[1]),
            v: DVec2::new(orient.v[0], orient.v[1]),
            u_sizes,
            v_sizes,
        };
        let mut active = vec![true; lattice.cell_count()];
        let mut masked = vec![false; lattice.cell_count()];
        let mut cell_values = Vec::new();
        for attribute in roof.attributes.iter().filter(|attribute| attribute.location == omf_crate::Location::Primitives) {
            match &attribute.data {
                omf_crate::AttributeData::Boolean { values } if attribute.name == "active" => {
                    ensure_items(values.item_count(), &tr!("err-omf-items-cell-mask"))?;
                    active = collect_results(self.reader.array_booleans(values)?)?
                        .into_iter()
                        .map(|value| value.unwrap_or(true))
                        .collect();
                }
                omf_crate::AttributeData::Boolean { values } if attribute.name == "masked" => {
                    ensure_items(values.item_count(), &tr!("err-omf-items-cell-mask"))?;
                    masked = collect_results(self.reader.array_booleans(values)?)?
                        .into_iter()
                        .map(|value| value.unwrap_or(false))
                        .collect();
                }
                omf_crate::AttributeData::Number { values, .. } => cell_values.push(CellValues {
                    name: attribute.name.clone(),
                    unit: attribute.units.clone(),
                    role: match attribute.metadata.get(META_ROLE).and_then(Value::as_str) {
                        Some("density") => CellValueRole::Density,
                        _ => CellValueRole::Quality,
                    },
                    values: read_numbers(self.reader, values)?,
                }),
                _ => {}
            }
        }
        let elevations = |heights: Vec<f64>| heights.into_iter().map(|height| base.z + height).collect::<Vec<_>>();
        let cut = match part("prismoid_cut") {
            Some(cut) => self.read_prismoid_cut(cut, &lattice, name)?,
            None => CutPrismoids::default(),
        };
        let grid = PrismoidGrid {
            lattice,
            roof: elevations(roof_heights),
            floor: elevations(floor_heights),
            active,
            masked,
            cell_values,
            cut,
        };
        grid.check().with_context(|| tr!("err-omf-prismoid-grid", name = name.to_string()))?;
        let style = element.metadata.get(META_STYLE);
        let stratum = element.metadata.get(META_STRATUM).map(|record| Stratum::deserialize(record).ok().filter(Stratum::is_whole));
        if let Some(None) = stratum {
            self.bundle.warnings.push(tr!("omf-prismoid-stratum-dropped", name = name.to_string()));
        }
        let built_from = element.metadata.get(META_BUILT_FROM).map(|record| BuildRecord::deserialize(record).ok());
        if let Some(None) = built_from {
            self.bundle.warnings.push(tr!("omf-prismoid-record-dropped", name = name.to_string()));
        }
        let (color_by, shaded) = (style_value::<PrismoidColorBy>(style, "color_by"), style_value::<bool>(style, "shaded"));
        let present = |key: &str| style.and_then(|style| style.get(key)).is_some();
        if (color_by.is_none() && present("color_by")) || (shaded.is_none() && present("shaded")) {
            self.bundle.warnings.push(tr!("omf-prismoid-style-dropped", name = name.to_string()));
        }
        Ok(LoadedPrismoidGrid {
            name: name.to_owned(),
            color: style_value(style, "color").unwrap_or_else(|| element_color(element, DEFAULT_PRISMOID_GRID_COLOR)),
            summary: grid.summary(),
            grid: Arc::new(grid),
            color_by: color_by.unwrap_or_default(),
            stratum: stratum.flatten(),
            built_from: built_from.flatten(),
            shaded: shaded.unwrap_or(false),
        })
    }

    /// The cut cells of a prismoid grid from its `prismoid_cut` surface: its
    /// triangles grouped by `cut_prismoid`, each cell given only the points
    /// its triangles use, in the lattice frame. The means are worked out, not
    /// read.
    fn read_prismoid_cut(&mut self, element: &omf_crate::Element, lattice: &Lattice, name: &str) -> Result<CutPrismoids> {
        let refused = |reason: String| anyhow::anyhow!(tr!("err-omf-prismoid-cut-malformed", name = name.to_string(), reason = reason));
        let omf_crate::Geometry::Surface(surface) = &element.geometry else {
            return Err(refused(tr!("err-omf-prismoid-cut-not-surface")));
        };
        let offset = self.project_origin + DVec3::from_array(surface.origin);
        let vertices = self.read_vertices(&surface.vertices)?;
        ensure_items(surface.triangles.item_count(), &tr!("err-omf-items-grid-faces"))?;
        let triangles = self.reader.array_triangles_vec(&surface.triangles)?;
        let number = |attribute_name: &str, location: omf_crate::Location| {
            element.attributes.iter().find_map(|attribute| match &attribute.data {
                omf_crate::AttributeData::Number { values, .. } if attribute.name == attribute_name && attribute.location == location => Some(values),
                _ => None,
            })
        };
        let Some(floors) = number("cut_floor", omf_crate::Location::Vertices) else {
            return Err(refused(tr!("err-omf-prismoid-cut-missing-attribute", attribute = "cut_floor".to_owned())));
        };
        let Some(cells) = number("cut_prismoid", omf_crate::Location::Primitives) else {
            return Err(refused(tr!("err-omf-prismoid-cut-missing-attribute", attribute = "cut_prismoid".to_owned())));
        };
        let (floors, cells) = (read_numbers(self.reader, floors)?, read_numbers(self.reader, cells)?);
        group_prismoid_cut(lattice, offset, &vertices, &floors, &triangles, &cells).map_err(refused)
    }
}

/// The cells of a cut surface's `triangles` over its `vertices`, each cell
/// holding only the points its triangles use, in the lattice frame, with
/// `floors` per vertex and `cells` per triangle read as they were saved.
/// The reason it is malformed, when it is.
fn group_prismoid_cut(lattice: &Lattice, offset: DVec3, vertices: &[DVec3], floors: &[Option<f64>], triangles: &[[u32; 3]], cells: &[Option<f64>]) -> Result<CutPrismoids, String> {
    if floors.len() != vertices.len() || cells.len() != triangles.len() {
        return Err(tr!(
            "err-omf-prismoid-cut-length-mismatch",
            vertices = vertices.len().to_string(),
            floors = floors.len().to_string(),
            triangles = triangles.len().to_string(),
            cells = cells.len().to_string()
        ));
    }
    let cell_count = lattice.cell_count();
    let mut by_cell = std::collections::BTreeMap::<usize, Vec<[u32; 3]>>::new();
    for (triangle, cell) in triangles.iter().zip(cells) {
        let cell = cell
            .filter(|cell| cell.fract() == 0.0 && *cell >= 0.0 && *cell < cell_count as f64)
            .ok_or_else(|| cell.map_or_else(|| tr!("err-omf-prismoid-cut-no-cell"), |cell| tr!("err-omf-prismoid-cut-bad-cell", cell = cell.to_string())))?;
        if triangle.iter().any(|index| *index as usize >= vertices.len()) {
            return Err(tr!("err-omf-prismoid-cut-index-past-vertices"));
        }
        by_cell.entry(cell as usize).or_default().push(*triangle);
    }
    let mut grouped = Vec::with_capacity(by_cell.len());
    for (cell, cell_triangles) in by_cell {
        let mut local = std::collections::HashMap::new();
        let mut points = Vec::new();
        let mut remapped = Vec::with_capacity(cell_triangles.len());
        for triangle in cell_triangles {
            let mut mapped = [0u32; 3];
            for (slot, index) in mapped.iter_mut().zip(triangle) {
                *slot = match local.get(&index) {
                    Some(found) => *found,
                    None => {
                        let (vertex, floor) = (
                            vertices[index as usize] + offset,
                            floors[index as usize].ok_or_else(|| tr!("err-omf-prismoid-cut-missing-floor", vertex = index.to_string()))?,
                        );
                        let at = points.len() as u32;
                        points.push(CutPoint {
                            plan: lattice.to_lattice(vertex.truncate()),
                            roof: vertex.z,
                            floor: offset.z + floor,
                        });
                        local.insert(index, at);
                        at
                    }
                };
            }
            remapped.push(mapped);
        }
        grouped.push((cell, points, remapped));
    }
    Ok(CutPrismoids::build(lattice, grouped))
}

impl<R: omf_crate::file::ReadAt> Decoder<'_, R> {
    /// Rebuild a dataset written by [`write_drill_holes`].
    fn read_drill_dataset(&mut self, element: &omf_crate::Element) -> Result<Option<ImportedDrillHoles>> {
        use crate::model::drill_hole::{DrillInterval, TraceStation};

        let omf_crate::Geometry::Composite(composite) = &element.geometry else {
            return Ok(None);
        };
        let part = |part_kind: &str| composite.elements.iter().find(|child| kind(child) == Some(part_kind));
        let (Some(collars), Some(traces), Some(intervals)) = (part("drillhole_collars"), part("drillhole_traces"), part("drillhole_intervals")) else {
            bail!(tr!("err-omf-drillhole-missing-parts", name = element.name.to_string()));
        };
        let context = |part: &str| tr!("err-omf-drillhole-read-part", part = part.to_string(), name = element.name.to_string());

        let omf_crate::Geometry::PointSet(collar_points) = &collars.geometry else {
            bail!(tr!("err-omf-drillhole-collars-not-points", name = element.name.to_string()));
        };
        let offset = self.project_origin + DVec3::from_array(collar_points.origin);
        let positions = self.read_vertices(&collar_points.vertices).with_context(|| context(&tr!("err-omf-part-collars")))?;
        let (collar_holes, names) = self.read_drill_hole_category(collars).with_context(|| context(&tr!("err-omf-part-collars")))?;
        let diameters = self.read_drill_numbers(collars, "Diameter")?.unwrap_or_default();
        let total_depths = self.read_drill_numbers(collars, "Total depth")?.unwrap_or_default();
        let mut holes = positions
            .iter()
            .enumerate()
            .map(|(index, position)| DrillHole {
                dhid: collar_holes
                    .get(index)
                    .copied()
                    .flatten()
                    .and_then(|hole| names.get(hole as usize).cloned())
                    .unwrap_or_else(|| tr!("err-omf-hole-name", number = (index + 1).to_string())),
                collar: *position + offset,
                diameter: diameters.get(index).copied().flatten(),
                trace: Vec::new(),
                render_ranges: Vec::new(),
                intervals: Vec::new(),
                orientation_source: OrientationSource::Unknown,
                total_depth: total_depths.get(index).copied().flatten().and_then(crate::model::drill_hole::recorded_total_depth),
            })
            .collect::<Vec<_>>();

        let omf_crate::Geometry::LineSet(trace_lines) = &traces.geometry else {
            bail!(tr!("err-omf-drillhole-traces-not-lines", name = element.name.to_string()));
        };
        let offset = self.project_origin + DVec3::from_array(trace_lines.origin);
        let positions = self.read_vertices(&trace_lines.vertices).with_context(|| context(&tr!("err-omf-part-traces")))?;
        let (station_holes, _) = self.read_drill_hole_category(traces).with_context(|| context(&tr!("err-omf-part-traces")))?;
        let depths = self.read_drill_numbers(traces, "Measured depth")?.with_context(|| tr!("err-omf-drillhole-no-depths"))?;
        if station_holes.len() != positions.len() || depths.len() != positions.len() {
            bail!(tr!("err-omf-drillhole-traces-length-mismatch", name = element.name.to_string()));
        }
        for ((position, hole), depth) in positions.into_iter().zip(station_holes).zip(depths) {
            if let (Some(hole), Some(depth)) = (hole.and_then(|hole| holes.get_mut(hole as usize)), depth) {
                hole.trace.push(TraceStation {
                    depth,
                    position: position + offset,
                });
            }
        }

        let (interval_holes, _) = self.read_drill_hole_category(intervals).with_context(|| context(&tr!("err-omf-part-intervals")))?;
        let from = self.read_drill_numbers(intervals, "From")?.with_context(|| tr!("err-omf-drillhole-no-from"))?;
        let to = self.read_drill_numbers(intervals, "To")?.with_context(|| tr!("err-omf-drillhole-no-to"))?;
        if from.len() != interval_holes.len() || to.len() != interval_holes.len() {
            bail!(tr!("err-omf-drillhole-intervals-length-mismatch", name = element.name.to_string()));
        }
        let mut rows = from
            .into_iter()
            .zip(to)
            .map(|(from, to)| DrillInterval {
                from: from.unwrap_or(f64::NAN),
                to: to.unwrap_or(f64::NAN),
                values: BTreeMap::new(),
                logged: None,
            })
            .collect::<Vec<_>>();
        for attribute in intervals
            .attributes
            .iter()
            .filter(|attribute| attribute.location == omf_crate::Location::Primitives && !matches!(attribute.name.as_str(), DRILL_HOLE_ATTRIBUTE | "From" | "To"))
        {
            let values: Vec<Option<DrillValue>> = match &attribute.data {
                omf_crate::AttributeData::Number { values, .. } => read_numbers(self.reader, values)?.into_iter().map(|value| value.map(DrillValue::Numeric)).collect(),
                omf_crate::AttributeData::Category { values, names, .. } => {
                    let names = collect_results(self.reader.array_names(names)?)?;
                    collect_results(self.reader.array_indices(values)?)?
                        .into_iter()
                        .map(|index| index.and_then(|index| names.get(index as usize)).map(|name| DrillValue::Category(name.clone())))
                        .collect()
                }
                _ => continue,
            };
            if values.len() != rows.len() {
                bail!(tr!("err-omf-drillhole-field-length", field = attribute.name.to_string(), name = element.name.to_string()));
            }
            for (row, value) in rows.iter_mut().zip(values) {
                if let Some(value) = value {
                    row.values.insert(attribute.name.clone(), value);
                }
            }
        }
        for (row, hole) in rows.into_iter().zip(interval_holes) {
            if let Some(hole) = hole.and_then(|hole| holes.get_mut(hole as usize)) {
                hole.intervals.push(row);
            }
        }

        if let Some(ranges) = element.metadata.get(META_RENDER_RANGES).and_then(Value::as_object) {
            for (index, ranges) in ranges {
                if let (Some(hole), Ok(ranges)) = (index.parse::<usize>().ok().and_then(|index| holes.get_mut(index)), Vec::<(f64, f64)>::deserialize(ranges)) {
                    hole.render_ranges = ranges;
                }
            }
        }
        if let Some(sources) = element.metadata.get(META_ORIENTATION_SOURCES).and_then(Value::as_object) {
            for (index, source) in sources {
                if let (Some(hole), Ok(source)) = (index.parse::<usize>().ok().and_then(|index| holes.get_mut(index)), OrientationSource::deserialize(source)) {
                    hole.orientation_source = source;
                }
            }
        }
        // A pair that cannot be read or placed is left out.
        if let Some(logged) = element.metadata.get(META_LOGGED_INTERVALS).and_then(Value::as_object) {
            for (index, pairs) in logged {
                if let (Some(hole), Some(pairs)) = (index.parse::<usize>().ok().and_then(|index| holes.get_mut(index)), pairs.as_array()) {
                    for pair in pairs {
                        if let Ok((slot, logged)) = <(usize, crate::model::drill_hole::LoggedInterval)>::deserialize(pair)
                            && slot < hole.intervals.len()
                        {
                            hole.intervals[slot].logged = Some(logged);
                        }
                    }
                }
            }
        }
        if holes.is_empty() {
            return Ok(None);
        }
        // Read against the collars' order, before `new` can fix another.
        // Damaged readings are left out with a warning; see
        // [`readings_or_warning`].
        let geophysics = match part("drillhole_geophysics") {
            Some(child) => {
                let read = self
                    .read_drill_geophysics(child, &holes, &element.name)
                    .with_context(|| context(&tr!("err-omf-part-geophysics")));
                readings_or_warning(read, &mut self.bundle.warnings, element_name(element))?
            }
            None => None,
        };
        let mut dataset = DrillHoleDataset::new(holes);
        dataset.geophysics = geophysics.map(Arc::new);
        // A list holding a record that cannot be read is left out whole.
        if let Some(stored) = element.metadata.get(META_CORRECTIONS) {
            match Vec::<crate::model::drill_hole::Correction>::deserialize(stored) {
                Ok(records) => dataset.corrections = records,
                Err(_) => self.bundle.warnings.push(crate::i18n::tr!("omf-corrections-unreadable", name = element.name.clone())),
            }
        }
        // Only columns a row still holds, in a hole or in a deletion's record:
        // a name with no column behind it would let a later import of that
        // name be written over.
        let stored = element
            .metadata
            .get(META_DERIVED_COLUMNS)
            .and_then(|value| std::collections::BTreeSet::<String>::deserialize(value).ok())
            .unwrap_or_default();
        dataset.restore_derived_columns(stored);
        // Resolved after construction: it is `new` that fixes the hole order
        // the stored names are looked up against.
        if let Some(value) = element.metadata.get(META_TIE_INS)
            && let Ok(stored) = crate::model::drill_hole::StoredTieIns::deserialize(value)
        {
            let dropped = dataset.apply_stored_ties(stored);
            if dropped > 0 {
                self.bundle
                    .warnings
                    .push(tr!("omf-element-name-has-count-tie", name = element.name.to_string(), count = dropped.to_string()));
            }
        }
        if let Some(value) = element.metadata.get(META_CHARGES)
            && let Ok(stored) = crate::model::blast::StoredCharges::deserialize(value)
        {
            let dropped = dataset.apply_stored_charges(stored);
            if dropped > 0 {
                self.bundle.warnings.push(tr!(
                    "omf-element-name-has-count-charge-naming",
                    name = element.name.to_string(),
                    count = dropped.to_string()
                ));
            }
        }
        let dataset = Arc::new(dataset);
        let path = virtual_path(self.source_name, element_name(element), "omf");
        let section = self.element_section(element, MemberKind::DrillHole);
        let folder = self.element_folder(element, section);
        let style = element.metadata.get(META_STYLE);
        self.warn_skipped_working_sections(element_name(element), style);
        self.warn_unreadable_style_parts(element_name(element), style);
        let payload_source = self.payload_locator();
        Ok(Some(ImportedDrillHoles {
            preferred_id: element_id(element),
            source_name: element_source_name(element),
            source_format: element_source_format(element),
            loaded: LoadedDrillHoleDataset {
                name: element_name(element).to_owned(),
                source: DrillHoleSource::Omf {
                    name: element_name(element).to_owned(),
                    path,
                },
                dataset,
            },
            deferred: None,
            payload_source,
            is_loaded: style_loaded(style),
            color: style_drill_color(style),
            folder,
            section,
        }))
    }

    /// Each row's hole, as an index into the returned hole names.
    fn read_drill_hole_category(&self, element: &omf_crate::Element) -> Result<(Vec<Option<u32>>, Vec<String>)> {
        let Some(omf_crate::AttributeData::Category { values, names, .. }) = element
            .attributes
            .iter()
            .find(|attribute| attribute.name == DRILL_HOLE_ATTRIBUTE)
            .map(|attribute| &attribute.data)
        else {
            bail!(tr!("err-omf-drillhole-category-missing", attribute = DRILL_HOLE_ATTRIBUTE.to_string()));
        };
        Ok((collect_results(self.reader.array_indices(values)?)?, collect_results(self.reader.array_names(names)?)?))
    }

    /// The readings [`write_drill_geophysics`] saved, or none when the child
    /// holds no trace. Each hole's vertices come back as the runs the
    /// metadata counts, at the first depth and step it gives for each, with
    /// the scale it saved for a curve of no kind. The columns are streamed one
    /// curve at a time into the run's own buffer, so at most one run and the
    /// traces built so far are held.
    fn read_drill_geophysics(&self, child: &omf_crate::Element, holes: &[DrillHole], name: &str) -> Result<Option<crate::model::geophysics::Geophysics>> {
        use crate::model::geophysics::{Geophysics, HoleLogs, LogTrace, curve_key};

        let mismatch = || tr!("err-omf-drillhole-geophysics-length-mismatch", name = name.to_string());
        let saved = saved_geophysics(child)?;
        let (vertex_holes, _) = self.read_drill_hole_category(child)?;
        // Taken in order after the hole: a curve may share its name with a
        // drawn one or with the hole's.
        let curve_attributes = child.attributes.get(1..).unwrap_or_default();
        if curve_attributes.len() != saved.curves.len() || curve_attributes.iter().zip(&saved.curves).any(|(attribute, curve)| attribute.name != curve.name) {
            bail!(mismatch());
        }

        // The runs in vertex order, checked against the hole category.
        let mut cursor = 0;
        let mut by_hole = saved.holes.iter().map(|(index, runs)| Ok((index.parse::<usize>()?, runs))).collect::<Result<Vec<_>>>()?;
        by_hole.sort_unstable_by_key(|(index, _)| *index);
        let mut plan = Vec::<(usize, &SavedRun)>::new();
        let mut hole_names = Vec::with_capacity(by_hole.len());
        for (slot, (index, runs)) in by_hole.into_iter().enumerate() {
            hole_names.push(holes.get(index).with_context(mismatch)?.dhid.clone());
            for run in runs {
                let end = cursor + run.count;
                if run.count == 0 || end > vertex_holes.len() || run.sources.len() != saved.curves.len() {
                    bail!(mismatch());
                }
                if vertex_holes[cursor..end].iter().any(|vertex| *vertex != Some(index as u32)) {
                    bail!(mismatch());
                }
                plan.push((slot, run));
                cursor = end;
            }
        }
        if cursor != vertex_holes.len() {
            bail!(mismatch());
        }
        drop(vertex_holes);

        // Room for the readings is claimed before any curve is built.
        let samples = plan.iter().map(|(_, run)| run.count * run.sources.iter().flatten().count()).sum::<usize>();
        let reservation = crate::model::geophysics::reserve_readings(crate::model::geophysics::expected_bytes(samples))?;

        let mut traces = (0..hole_names.len()).map(|_| Vec::<LogTrace>::new()).collect::<Vec<_>>();
        let mut buffer = Vec::<Option<f64>>::new();
        for (position, (curve, attribute)) in saved.curves.iter().zip(curve_attributes).enumerate() {
            let omf_crate::AttributeData::Number { values, .. } = &attribute.data else {
                bail!(mismatch());
            };
            ensure_items(values.item_count(), &tr!("err-omf-items-number-values"))?;
            with_number_stream(self.reader, values, |numbers| {
                for (slot, run) in &plan {
                    buffer.clear();
                    for _ in 0..run.count {
                        buffer.push(numbers.next().with_context(mismatch)??);
                    }
                    let Some(source) = &run.sources[position] else {
                        continue;
                    };
                    // A curve with nothing in its grid is left out.
                    if let Ok(trace) = LogTrace::from_grid(curve.kind, source.fitted, run.start, run.step, &buffer) {
                        let trace = trace.with_source(source.source.clone());
                        traces[*slot].push(if curve.kind.is_none() { trace.with_key(curve_key(&curve.name)) } else { trace });
                    }
                }
                if numbers.next().is_some() {
                    bail!(mismatch());
                }
                Ok(())
            })?;
        }
        let logged = hole_names.into_iter().zip(traces.into_iter().map(HoleLogs::new)).collect::<Vec<_>>();
        let curve_names = saved.curves.iter().filter(|curve| curve.kind.is_none()).map(|curve| curve.name.clone()).collect();
        let readings = Geophysics::with_reservation(logged, curve_names, reservation);
        Ok((!readings.is_empty()).then_some(readings))
    }

    fn read_drill_numbers(&self, element: &omf_crate::Element, name: &str) -> Result<Option<Vec<Option<f64>>>> {
        element
            .attributes
            .iter()
            .find(|attribute| attribute.name == name)
            .and_then(|attribute| match &attribute.data {
                omf_crate::AttributeData::Number { values, .. } => Some(values),
                _ => None,
            })
            .map(|values| read_numbers(self.reader, values))
            .transpose()
    }

    fn read_textures(&mut self, element: &omf_crate::Element) -> Result<()> {
        // One element can carry several textures (one push per attribute
        // below); all share the carrying element's section and folder.
        let section = self.element_section(element, MemberKind::Raster);
        let folder = self.element_folder(element, section);
        for attribute in &element.attributes {
            let (image, derived_world_to_uv) = match &attribute.data {
                omf_crate::AttributeData::ProjectedTexture { image, orient, width, height } => {
                    let origin = self.project_origin + DVec3::from_array(orient.origin);
                    let u = DVec3::from_array(orient.u);
                    let v = DVec3::from_array(orient.v);
                    (
                        image,
                        Some([u.x / *width, u.y / *width, -u.dot(origin) / *width, v.x / *height, v.y / *height, -v.dot(origin) / *height]),
                    )
                }
                omf_crate::AttributeData::MappedTexture { image, texcoords } => {
                    let omf_crate::Geometry::Surface(surface) = &element.geometry else {
                        self.bundle
                            .warnings
                            .push(tr!("err-omf-texture-not-surface", texture = attribute.name.to_string(), name = element.name.to_string()));
                        continue;
                    };
                    let offset = self.project_origin + DVec3::from_array(surface.origin);
                    let vertices = self.read_vertices(&surface.vertices)?.into_iter().map(|point| point + offset).collect::<Vec<_>>();
                    ensure_items(texcoords.item_count(), &tr!("err-omf-items-texcoords"))?;
                    let texcoords = collect_results(self.reader.array_texcoords(texcoords)?)?;
                    (image, affine_from_texcoords(&vertices, &texcoords))
                }
                _ => continue,
            };
            let decoded = self
                .reader
                .image(image)
                .with_context(|| tr!("err-omf-decode-texture", name = attribute.name.to_string()))?
                .into_rgba8();
            let size = [decoded.width(), decoded.height()];
            let style = element.metadata.get(META_STYLE);
            let world_to_uv = style
                .and_then(|style| style.get("world_to_uv"))
                .and_then(|value| <[f64; 6]>::deserialize(value).ok())
                .map(|[a, b, c, d, e, f]| {
                    [
                        a,
                        b,
                        c - a * self.project_origin.x - b * self.project_origin.y,
                        d,
                        e,
                        f - d * self.project_origin.x - e * self.project_origin.y,
                    ]
                })
                .or(derived_world_to_uv);
            let Some(world_to_uv) = world_to_uv else {
                self.bundle
                    .warnings
                    .push(tr!("err-omf-texture-not-affine", texture = attribute.name.to_string(), name = element.name.to_string()));
                continue;
            };
            let declared_source_size = style
                .and_then(|style| style.get("source_size"))
                .and_then(|value| <[u32; 2]>::deserialize(value).ok())
                .unwrap_or(size);
            if declared_source_size != size {
                self.bundle.warnings.push(tr!(
                    "err-omf-raster-size-mismatch",
                    name = element_name(element).to_string(),
                    declared_width = declared_source_size[0].to_string(),
                    declared_height = declared_source_size[1].to_string(),
                    width = size[0].to_string(),
                    height = size[1].to_string()
                ));
            }
            let preview_size = style
                .and_then(|style| style.get("preview_size"))
                .and_then(|value| <[u32; 2]>::deserialize(value).ok())
                .filter(|[width, height]| *width > 0 && *height > 0 && *width <= size[0] && *height <= size[1])
                .unwrap_or(size);
            let projection = style
                .and_then(|style| style.get("projection"))
                .and_then(Value::as_str)
                .unwrap_or(&self.project_crs)
                .to_owned();
            let full_rgba = Arc::new(decoded.into_raw());
            let rgba = if preview_size == size {
                Arc::clone(&full_rgba)
            } else {
                Arc::new(crate::model::raster::downscale_rgba(&full_rgba, size, preview_size)?)
            };
            // Only an element this app wrote holds exactly `full_rgba` in the
            // layout a save would give it; see `copy_raster_image`.
            let payload_source = if kind(element) == Some("raster") { self.payload_locator() } else { None };
            self.bundle.rasters.push(ImportedRaster {
                preferred_id: element_id(element),
                source_name: element_source_name(element),
                source_format: element_source_format(element),
                deferred: None,
                payload_source,
                is_loaded: style_loaded(style),
                loaded: LoadedRasterTexture {
                    name: if attribute.name == "Raster" {
                        element_name(element).to_owned()
                    } else {
                        format!("{} – {}", element_name(element), attribute.name)
                    },
                    path: virtual_path(self.source_name, element_name(element), "tif"),
                    source_size: size,
                    preview_size,
                    full_rgba,
                    rgba,
                    world_to_uv,
                    projection,
                    driver_name: tr!("omf-texture"),
                },
                folder,
                section,
            });
        }
        Ok(())
    }

    /// Vertex arrays are the bulk of an OMF file, so they go through the
    /// reader's bulk path: whole Parquet column blocks instead of one
    /// `Option<Result<f64>>` per coordinate, with row groups decoded in
    /// parallel. `[f64; 3]` and `DVec3` share a layout, so the cast below
    /// reuses the allocation rather than copying it.
    fn read_vertices(&self, array: &omf_crate::Array<omf_crate::array_type::Vertex>) -> Result<Vec<DVec3>> {
        ensure_items(array.item_count(), &tr!("err-omf-items-vertices"))?;
        Ok(self.reader.array_vertices_vec(array)?.into_iter().map(DVec3::from_array).collect())
    }

    fn grid2_sizes(&self, grid: &omf_crate::Grid2) -> Result<[Vec<f64>; 2]> {
        match grid {
            omf_crate::Grid2::Regular { size, count } => Ok([vec![size[0]; count[0] as usize], vec![size[1]; count[1] as usize]]),
            omf_crate::Grid2::Tensor { u, v } => Ok([collect_results(self.reader.array_scalars(u)?)?, collect_results(self.reader.array_scalars(v)?)?]),
        }
    }

    fn grid3_sizes(&self, grid: &omf_crate::Grid3) -> Result<[Vec<f64>; 3]> {
        match grid {
            omf_crate::Grid3::Regular { size, count } => Ok([vec![size[0]; count[0] as usize], vec![size[1]; count[1] as usize], vec![size[2]; count[2] as usize]]),
            omf_crate::Grid3::Tensor { u, v, w } => Ok([
                collect_results(self.reader.array_scalars(u)?)?,
                collect_results(self.reader.array_scalars(v)?)?,
                collect_results(self.reader.array_scalars(w)?)?,
            ]),
        }
    }
}

fn affine_from_texcoords(vertices: &[DVec3], texcoords: &[[f64; 2]]) -> Option<[f64; 6]> {
    let count = vertices.len().min(texcoords.len());
    for first in 0..count {
        for second in first + 1..count {
            for third in second + 1..count {
                let p0 = vertices[first];
                let p1 = vertices[second];
                let p2 = vertices[third];
                let t0 = texcoords[first];
                let t1 = texcoords[second];
                let t2 = texcoords[third];
                let dx1 = p1.x - p0.x;
                let dy1 = p1.y - p0.y;
                let dx2 = p2.x - p0.x;
                let dy2 = p2.y - p0.y;
                let determinant = dx1 * dy2 - dx2 * dy1;
                if !determinant.is_finite() || determinant.abs() <= f64::EPSILON {
                    continue;
                }
                let solve = |v0: f64, v1: f64, v2: f64| {
                    let dv1 = v1 - v0;
                    let dv2 = v2 - v0;
                    let x = (dv1 * dy2 - dv2 * dy1) / determinant;
                    let y = (-dv1 * dx2 + dv2 * dx1) / determinant;
                    [x, y, v0 - x * p0.x - y * p0.y]
                };
                let [a, b, c] = solve(t0[0], t1[0], t2[0]);
                let [d, e, f] = solve(t0[1], t1[1], t2[1]);
                let transform = [a, b, c, d, e, f];
                if transform.iter().all(|value| value.is_finite()) {
                    return Some(transform);
                }
            }
        }
    }
    None
}

/// One attribute as a column. `window` is how many of its row groups decode
/// side by side: the attributes share the threads, so a model of few
/// attributes reads each one wider.
fn read_block_column<R: omf_crate::file::ReadAt>(
    reader: &omf_crate::file::Reader<R>,
    attribute: &omf_crate::Attribute,
    expansion: Option<&[usize]>,
    window: usize,
) -> Result<Option<BlockModelColumn>> {
    match &attribute.data {
        omf_crate::AttributeData::Number { values, .. } => {
            let values = match expansion {
                None => read_number_column(reader, values, window)?,
                Some(_) => {
                    let parents = read_numbers(reader, values)?.into_iter().map(|value| value.unwrap_or(f64::NAN)).collect::<Vec<_>>();
                    expand_block_values(parents, expansion)?
                }
            };
            Ok(Some(BlockModelColumn {
                name: attribute.name.clone(),
                values: Arc::new(values),
                categories: None,
                category_colors: BTreeMap::new(),
            }))
        }
        omf_crate::AttributeData::Category {
            values,
            names,
            gradient,
            attributes,
        } => {
            let names = collect_results(reader.array_names(names)?)?;
            let original_codes = attributes
                .iter()
                .find(|attribute| attribute.name == "Incline category code" && attribute.location == omf_crate::Location::Categories)
                .and_then(|attribute| match &attribute.data {
                    omf_crate::AttributeData::Number { values, .. } => Some(values),
                    _ => None,
                })
                .map(|values| read_numbers(reader, values))
                .transpose()?
                .and_then(|values| {
                    (values.len() == names.len())
                        .then(|| {
                            values
                                .into_iter()
                                .map(|value| {
                                    value
                                        .filter(|value| value.is_finite() && value.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(value))
                                        .map(|value| value as u32)
                                })
                                .collect::<Option<Vec<_>>>()
                        })
                        .flatten()
                });
            let codes = original_codes.unwrap_or_else(|| (0..names.len() as u32).collect());
            // The file's own palette, when it ships one, beats Incline Design's
            // generic categorical colours.
            let category_colors = gradient
                .as_ref()
                .map(|gradient| collect_results(reader.array_gradient(gradient)?))
                .transpose()?
                .map(|colors| codes.iter().copied().zip(colors).map(|(code, color)| (code, linear_rgba(color))).collect())
                .unwrap_or_default();
            let categories = names.into_iter().zip(codes.iter().copied()).map(|(name, code)| (code, name)).collect();
            let code_of = |value: Option<u32>| value.and_then(|index| codes.get(index as usize).copied()).map_or(f64::NAN, f64::from);
            let values = match expansion {
                None => {
                    let groups = reader.array_index_groups(values)?;
                    read_column_groups(groups.len(), window, |group| Ok(groups.read(group)?.into_iter().map(code_of).collect()))?
                }
                Some(_) => {
                    let parents = collect_results(reader.array_indices(values)?)?.into_iter().map(code_of).collect::<Vec<_>>();
                    expand_block_values(parents, expansion)?
                }
            };
            Ok(Some(BlockModelColumn {
                name: attribute.name.clone(),
                values: Arc::new(values),
                categories: Some(categories),
                category_colors,
            }))
        }
        _ => Ok(None),
    }
}

fn ensure_items(count: u64, description: &str) -> Result<usize> {
    if count > MAX_ARRAY_ITEMS {
        bail!(tr!(
            "err-omf-items-over-limit",
            description = description.to_string(),
            count = count.to_string(),
            limit = MAX_ARRAY_ITEMS.to_string()
        ));
    }
    usize::try_from(count).with_context(|| tr!("err-omf-items-over-memory", description = description.to_string()))
}

/// Shift every point by `offset` in place and return the bounds of the finite
/// ones, in a single parallel pass.
fn shift_and_measure(positions: &mut [DVec3], offset: DVec3) -> Option<(DVec3, DVec3)> {
    let (min, max) = positions
        .par_iter_mut()
        .map(|point| {
            *point += offset;
            *point
        })
        .filter(|point| point.is_finite())
        .fold(
            || (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(min, max), point| (min.min(point), max.max(point)),
        )
        .reduce(
            || (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(min_a, max_a), (min_b, max_b)| (min_a.min(min_b), max_a.max(max_b)),
        );
    (min.is_finite() && max.is_finite()).then_some((min, max))
}

fn collect_results<T>(items: impl IntoIterator<Item = std::result::Result<T, omf_crate::error::Error>>) -> Result<Vec<T>> {
    items.into_iter().collect::<std::result::Result<Vec<_>, _>>().map_err(anyhow::Error::new)
}

fn read_numbers<R: omf_crate::file::ReadAt>(reader: &omf_crate::file::Reader<R>, array: &omf_crate::Array<omf_crate::array_type::Number>) -> Result<Vec<Option<f64>>> {
    ensure_items(array.item_count(), &tr!("err-omf-items-number-values"))?;
    let numbers = reader.array_numbers(array)?;
    if let Ok(numbers) = numbers.try_into_f64() {
        return collect_results(numbers);
    }
    let integers = reader.array_numbers(array)?.try_into_i64()?;
    Ok(collect_results(integers)?.into_iter().map(|value| value.map(|value| value as f64)).collect())
}

/// Hand `read` a number column's values one at a time, as f64 whether it was
/// saved as floats or as integers: the column is never held whole.
fn with_number_stream<R: omf_crate::file::ReadAt, T>(
    reader: &omf_crate::file::Reader<R>,
    array: &omf_crate::Array<omf_crate::array_type::Number>,
    read: impl FnOnce(&mut dyn Iterator<Item = std::result::Result<Option<f64>, omf_crate::error::Error>>) -> Result<T>,
) -> Result<T> {
    if let Ok(mut numbers) = reader.array_numbers(array)?.try_into_f64() {
        return read(&mut numbers);
    }
    let mut integers = reader.array_numbers(array)?.try_into_i64()?.map(|value| value.map(|value| value.map(|value| value as f64)));
    read(&mut integers)
}

fn cumulative_edges(sizes: &[f64]) -> Vec<f64> {
    let mut edges = Vec::with_capacity(sizes.len() + 1);
    edges.push(0.0);
    for size in sizes {
        edges.push(edges.last().copied().unwrap_or(0.0) + size);
    }
    edges
}

fn block_parent_index(parent: [u32; 3], count: [usize; 3]) -> Result<usize> {
    let [i, j, k] = parent.map(|value| value as usize);
    if i >= count[0] || j >= count[1] || k >= count[2] {
        bail!(tr!("err-omf-sub-block-parent-outside", parent = format!("{parent:?}"), count = format!("{count:?}")));
    }
    k.checked_mul(count[1])
        .and_then(|value| value.checked_add(j))
        .and_then(|value| value.checked_mul(count[0]))
        .and_then(|value| value.checked_add(i))
        .with_context(|| tr!("err-omf-parent-index-overflow"))
}

fn expand_block_values(values: Vec<f64>, expansion: Option<&[usize]>) -> Result<BlockColumn> {
    let Some(expansion) = expansion else {
        return Ok(BlockColumn::from_values(&values));
    };
    let mut column = BlockColumnBuilder::default();
    for &parent in expansion {
        column.push(
            values
                .get(parent)
                .copied()
                .with_context(|| tr!("err-omf-parent-attribute-missing", parent = parent.to_string()))?,
        );
    }
    Ok(column.finish())
}

/// A number array as a block column, encoded as it is read.
fn read_number_column<R: omf_crate::file::ReadAt>(
    reader: &omf_crate::file::Reader<R>,
    array: &omf_crate::Array<omf_crate::array_type::Number>,
    window: usize,
) -> Result<BlockColumn> {
    ensure_items(array.item_count(), &tr!("err-omf-items-number-values"))?;
    let groups = reader.array_number_groups(array)?;
    read_column_groups(groups.len(), window, |group| {
        Ok(if groups.is_integer() {
            groups.read_i64(group)?.into_iter().map(|value| value.map_or(f64::NAN, |value| value as f64)).collect()
        } else {
            groups.read_f64_or(group, f64::NAN)?
        })
    })
}

/// A column read a row group at a time: `window` groups decoded side by side,
/// then added in order. Each value read one at a time through the array's
/// iterator cost more than decoding the file did.
fn read_column_groups(groups: usize, window: usize, read: impl Fn(usize) -> Result<Vec<f64>> + Sync) -> Result<BlockColumn> {
    let mut column = BlockColumnBuilder::default();
    let order: Vec<usize> = (0..groups).collect();
    for window in order.chunks(window.max(1)) {
        let decoded: Vec<Result<BlockColumn>> = window.par_iter().map(|&group| Ok(BlockColumn::from_values(&read(group)?))).collect();
        for values in decoded {
            column.append(values?);
        }
    }
    Ok(column.finish())
}

/// Block bounds on their way to a [`BlockGeometry`], encoded a batch at a time.
#[derive(Default)]
struct BlockBatches {
    batch: Vec<BlockBounds>,
    geometry: BlockGeometryBuilder,
}

impl BlockBatches {
    fn push(&mut self, block: BlockBounds) {
        self.batch.push(block);
        if self.batch.len() == 1 << 20 {
            self.geometry.extend(&self.batch);
            self.batch.clear();
        }
    }

    /// Add blocks built into columns on their own, after any pushed before them.
    fn append(&mut self, columns: [BlockColumn; 6]) {
        self.geometry.extend(&self.batch);
        self.batch.clear();
        self.geometry.append(columns);
    }

    fn finish(mut self) -> BlockGeometry {
        self.geometry.extend(&self.batch);
        self.geometry.finish()
    }
}

/// One row group of sub-blocks, decoded and stored on a thread of its own.
struct DecodedGroup {
    /// Lower x, y and z, then upper.
    columns: [BlockColumn; 6],
    /// Each block's parent, when a parent attribute is to be spread over them.
    parents: Vec<usize>,
    summary: GeometrySummary,
}

/// What a pass over every block would find, gathered while the blocks are
/// decoded: their least lower corner, and their bounds in the world.
#[derive(Clone, Copy, Default)]
struct GeometrySummary {
    least_lower: Option<DVec3>,
    world: Option<(DVec3, DVec3)>,
}

impl GeometrySummary {
    /// Blocks whose bounds are `columns` (lower x, y, z, then upper), in the
    /// frame `origin` and `rotation` give.
    fn of(columns: &[Vec<f64>; 6], origin: DVec3, rotation: DMat3) -> Self {
        let [lx, ly, lz, ux, uy, uz] = columns;
        if lx.is_empty() {
            return Self::default();
        }
        let (mut least, mut world_least, mut world_greatest) = (DVec3::INFINITY, DVec3::INFINITY, DVec3::NEG_INFINITY);
        for row in 0..lx.len() {
            let block = BlockBounds {
                lower: DVec3::new(lx[row], ly[row], lz[row]),
                upper: DVec3::new(ux[row], uy[row], uz[row]),
            };
            let world = crate::model::block_model::block_world_bounds_in(origin, rotation, block);
            least = least.min(block.lower);
            world_least = world_least.min(world.lower);
            world_greatest = world_greatest.max(world.upper);
        }
        Self {
            least_lower: Some(least),
            world: Some((world_least, world_greatest)),
        }
    }

    fn join(self, other: Self) -> Self {
        let pick = |a: Option<DVec3>, b: Option<DVec3>, join: fn(DVec3, DVec3) -> DVec3| match (a, b) {
            (Some(a), Some(b)) => Some(join(a, b)),
            (found, None) | (None, found) => found,
        };
        Self {
            least_lower: pick(self.least_lower, other.least_lower, DVec3::min),
            world: match (self.world, other.world) {
                (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
                (found, None) | (None, found) => found,
            },
        }
    }
}

/// Where a parent block starts along one axis, and how long it is.
fn parent_span(edges: &[f64], index: u32) -> Result<(f64, f64)> {
    let index = index as usize;
    let lower = *edges.get(index).with_context(|| tr!("err-omf-sub-block-parent-range"))?;
    let upper = *edges.get(index + 1).with_context(|| tr!("err-omf-sub-block-parent-range"))?;
    Ok((lower, upper - lower))
}

fn subblock_bounds(parent: [u32; 3], corners: [f64; 6], edges: &[Vec<f64>; 3]) -> Result<BlockBounds> {
    let mut lower = [0.0; 3];
    let mut upper = [0.0; 3];
    for axis in 0..3 {
        let (parent_lower, size) = parent_span(&edges[axis], parent[axis])?;
        lower[axis] = parent_lower + size * corners[axis];
        upper[axis] = parent_lower + size * corners[axis + 3];
    }
    Ok(BlockBounds {
        lower: DVec3::from_array(lower),
        upper: DVec3::from_array(upper),
    })
}

fn line_strings(vertices: &[DVec3], segments: &[[u32; 2]]) -> Vec<(Vec<DVec3>, bool)> {
    if vertices.len() >= 2 {
        let open = segments.len() == vertices.len() - 1 && segments.iter().enumerate().all(|(index, segment)| *segment == [index as u32, index as u32 + 1]);
        let closed = segments.len() == vertices.len()
            && segments[..segments.len() - 1]
                .iter()
                .enumerate()
                .all(|(index, segment)| *segment == [index as u32, index as u32 + 1])
            && segments.last() == Some(&[(vertices.len() - 1) as u32, 0]);
        if open || closed {
            return vec![(vertices.to_vec(), closed)];
        }
    }
    segments
        .iter()
        .filter_map(|[a, b]| Some((vec![*vertices.get(*a as usize)?, *vertices.get(*b as usize)?], false)))
        .collect()
}

fn style_bool(style: Option<&Value>, key: &str) -> Option<bool> {
    style?.get(key)?.as_bool()
}

fn style_f32(style: Option<&Value>, key: &str) -> Option<f32> {
    style?.get(key)?.as_f64().map(|value| value as f32)
}

fn style_value<T: serde::de::DeserializeOwned>(style: Option<&Value>, key: &str) -> Option<T> {
    T::deserialize(style?.get(key)?).ok()
}

/// A drill-hole dataset's colour state, its ramp never left with too few
/// stops to edit.
fn style_drill_color(style: Option<&Value>) -> crate::model::drill_hole::DrillColorState {
    let mut color = style_value(style, "color").unwrap_or_else(crate::model::drill_hole::DrillColorState::for_logged_holes);
    color.settle_stops();
    color
}

/// Whether a saved colour state is present but cannot be read as a whole.
fn drill_color_unreadable(color: &Value) -> bool {
    !color.is_null() && crate::model::drill_hole::DrillColorState::deserialize(color).is_err()
}

fn file_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| tr!("omf-import"))
}

fn safe_component(name: &str) -> String {
    let component = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | ' ') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let component = component.trim().trim_matches('.');
    if component.is_empty() { "element".to_owned() } else { component.to_owned() }
}

fn virtual_path(source: &str, element: &str, extension: &str) -> PathBuf {
    PathBuf::from("omf")
        .join(safe_component(&file_stem(source)))
        .join(format!("{}.{}", safe_component(element), extension))
}

/// Older Incline OMF files stored this choice as visibility.
fn style_loaded(style: Option<&Value>) -> bool {
    style_bool(style, "loaded").or_else(|| style_bool(style, "visible")).unwrap_or(true)
}
