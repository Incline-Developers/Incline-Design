use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    i18n::tr,
    model::{Document, FolderId, FolderRegistry, Layer, LayerId, MemberKind, SectionKind},
};

/// One data reference: an OMF file named in Preferences > Data whose contents
/// are shown, read-only, beside every project's own.
///
/// An organisation keeps its shared data - the latest survey, the
/// infrastructure, the resource models - in files everyone references, so
/// each project shows the current copy without holding one of its own. A
/// referenced layer or item sits in the ordinary collections tagged with its
/// reference: it draws, selects and feeds tools like any other, but it is
/// locked against editing, never written by a save, and never unsaved work.
/// Bringing it into the project clears the tag, after which it is the
/// project's own. A project item of the same kind and name shadows the
/// referenced one, so a brought-in copy is not shown twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ReferenceId(pub(crate) u32);

/// Why an open project cannot be saved back to the file it came from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ReadOnlyReason {
    /// The file is OMF 1, which Incline reads but never writes.
    Omf1,
    /// Someone else holds the file's lock: they are editing it.
    #[cfg(not(target_arch = "wasm32"))]
    LockedBy(crate::model::file_lock::LockHolder),
}

/// How far a data reference has got with showing its file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ReferenceStatus {
    /// Its file is being read.
    Loading,
    /// Its contents are shown: this many layers and items.
    #[cfg(not(target_arch = "wasm32"))]
    Loaded { shown: usize },
    /// Its file is not where it was.
    #[cfg(not(target_arch = "wasm32"))]
    Missing,
    /// Its file is the project open now: what it holds is the project's own,
    /// so it is not shown a second time.
    #[cfg(not(target_arch = "wasm32"))]
    OpenAsProject,
    /// Its file could not be read, for this reason.
    Failed(String),
}

/// Persistence state shared by every project-owned dataset. The source name
/// is informational provenance only; it is never used to reload content.
///
/// Two counters, deliberately: `revision` only ever climbs and is what GPU and
/// view caches key on, while `epoch` names *which* content the item is holding.
/// Undoing an edit puts the old epoch back (see
/// [`Self::restore_epoch`]) while still advancing the revision, so a caches-are-
/// stale signal and a this-matches-what-was-saved signal never have to be the
/// same number. Without the split, undoing back to the last save would leave
/// the item starred forever, or reusing the revision would hand a stale GPU
/// buffer to different content.
#[derive(Clone, Debug)]
pub(crate) struct ProjectItemState {
    pub(crate) source_name: Option<String>,
    pub(crate) source_format: Option<String>,
    /// Whether the payload is held in memory. A file records whether the
    /// item was visible - loaded and not hidden - so a project opens with
    /// only what was being looked at loaded.
    pub(crate) loaded: bool,
    /// Kept out of the viewport while loaded: the explorer's eye, separate
    /// from loading. Meaningless while unloaded, and never written.
    pub(crate) hidden: bool,
    pub(crate) deferred: Option<crate::model::formats::omf::DeferredAsset>,
    /// Where an unchanged payload's encoded arrays can be copied from on save.
    pub(crate) payload_source: Option<crate::model::formats::omf::PayloadSource>,
    /// The backing a resident payload was last read from, while it is still that
    /// payload, so unloading it again need not write it out again.
    pub(crate) restored_from: Option<(crate::model::formats::omf::DeferredAsset, crate::model::formats::omf::PayloadIdentity)>,
    pub(crate) summary: Option<crate::model::asset_residency::AssetSummary>,
    /// Explorer folder this item sits in, or `None` for its section root.
    ///
    /// One field here covers all five item kinds, each already carrying a
    /// `ProjectItemState`; a move goes through `touch` like any other edit,
    /// so undo can take it back. Not serialized - the id is meaningless
    /// outside the open project; a file records the folder's name instead.
    pub(crate) folder: Option<FolderId>,
    /// Explorer section this item is shown under.
    ///
    /// A tag on the item, not a consequence of which collection holds it,
    /// so a section may show items of more than one kind. Unlike `folder`,
    /// the value means the same thing in every project, so a file records it.
    pub(crate) section: SectionKind,
    /// The data reference this item was read from, if it is not the
    /// project's own. See [`ReferenceId`].
    pub(crate) reference: Option<ReferenceId>,
    revision: u64,
    epoch: u64,
    saved_epoch: u64,
}

impl ProjectItemState {
    pub(crate) fn dirty(kind: MemberKind, source_name: Option<String>) -> Self {
        Self::dirty_with_format(kind, source_name, None)
    }

    pub(crate) fn dirty_with_format(kind: MemberKind, source_name: Option<String>, source_format: Option<String>) -> Self {
        let source_name = provenance_filename(source_name);
        let source_format = provenance_format(source_format).or_else(|| {
            source_name
                .as_deref()
                .and_then(|name| Path::new(name).extension())
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.to_ascii_lowercase())
        });
        Self {
            source_name,
            source_format,
            loaded: true,
            hidden: false,
            deferred: None,
            payload_source: None,
            restored_from: None,
            summary: None,
            folder: None,
            section: SectionKind::natural_for(kind),
            reference: None,
            revision: 1,
            epoch: 1,
            saved_epoch: 0,
        }
    }

    pub(crate) fn with_deferred(mut self, deferred: Option<(crate::model::formats::omf::DeferredAsset, crate::model::asset_residency::AssetSummary)>) -> Self {
        if let Some((locator, summary)) = deferred {
            self.deferred = Some(locator);
            self.summary = Some(summary);
        }
        self
    }

    pub(crate) fn with_loaded(mut self, loaded: bool) -> Self {
        self.loaded = loaded;
        self
    }

    /// Whether the item draws: loaded, and not hidden.
    pub(crate) fn is_visible(&self) -> bool {
        self.loaded && !self.hidden
    }

    pub(crate) fn with_folder(mut self, folder: Option<FolderId>) -> Self {
        self.folder = folder;
        self
    }

    /// Show the item under `section` rather than where its kind would put it.
    pub(crate) fn with_section(mut self, section: SectionKind) -> Self {
        self.section = section;
        self
    }

    /// Fold what the explorer tree draws of this item into a view key.
    pub(crate) fn hash_row(&self, hasher: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.loaded.hash(hasher);
        self.hidden.hash(hasher);
        self.revision.hash(hasher);
        self.folder.hash(hasher);
        self.section.hash(hasher);
        self.reference.hash(hasher);
    }

    /// Record that the item's content changed, giving it an epoch no earlier
    /// state can collide with. Returns the epoch it was holding, which is what
    /// an undo step keeps so it can put the identity back.
    pub(crate) fn touch(&mut self) -> u64 {
        let previous = self.epoch;
        self.revision = self.revision.wrapping_add(1);
        self.epoch = self.revision;
        previous
    }

    /// Record that the item was paged in or out. The revision advances, so
    /// anything keyed on it reloads, but the epoch does not: the item is
    /// holding the same content it was holding before, in a different place.
    pub(crate) fn touch_residency(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Put back an epoch captured by an earlier [`Self::touch`], after undo or
    /// redo has restored the content that epoch named. The revision still
    /// advances: the bytes changed even though the identity is an old one.
    pub(crate) fn restore_epoch(&mut self, epoch: u64) {
        self.revision = self.revision.wrapping_add(1);
        self.epoch = epoch;
    }

    pub(crate) fn set_provenance(&mut self, source_name: Option<String>, source_format: Option<String>) {
        let source_name = provenance_filename(source_name);
        self.source_format = provenance_format(source_format).or_else(|| {
            source_name
                .as_deref()
                .and_then(|name| Path::new(name).extension())
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.to_ascii_lowercase())
        });
        self.source_name = source_name;
    }

    /// Whether the item has changes a save would write. A referenced item
    /// is never written, so it never has.
    pub(crate) fn is_dirty(&self) -> bool {
        self.reference.is_none() && self.epoch != self.saved_epoch
    }

    /// Whether the item belongs to the project, rather than being shown from
    /// a data reference.
    pub(crate) fn is_working(&self) -> bool {
        self.reference.is_none()
    }

    /// Monotonic mutation counter. Cache keys only - never compare it against
    /// a saved baseline, because undo deliberately advances it while putting
    /// older content back. Use [`Self::epoch`] for that.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn mark_snapshot_saved(&mut self, epoch: u64) {
        self.saved_epoch = epoch;
    }

    pub(crate) fn mark_saved(&mut self) {
        self.saved_epoch = self.epoch;
    }
}

/// The same two-counter split as [`ProjectItemState`], for the project-level
/// content outside the design document: which items exist, and every
/// item-owned field an OMF save writes. `revision` keys the dirty cache;
/// `epoch` is folded into the project content hash, so putting an old epoch
/// back is what lets undo clear the title-bar dirty marker.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectContentState {
    revision: u64,
    epoch: u64,
}

impl ProjectContentState {
    pub(crate) fn touch(&mut self) -> u64 {
        let previous = self.epoch;
        self.revision = self.revision.wrapping_add(1);
        self.epoch = self.revision;
        previous
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn restore_epoch(&mut self, epoch: u64) {
        self.revision = self.revision.wrapping_add(1);
        self.epoch = epoch;
    }
}

fn provenance_filename(source_name: Option<String>) -> Option<String> {
    let source_name = source_name?;
    let filename = Path::new(&source_name).file_name().and_then(|name| name.to_str()).unwrap_or(&source_name).trim();
    (!filename.is_empty()).then(|| filename.to_owned())
}

fn provenance_format(source_format: Option<String>) -> Option<String> {
    let source_format = source_format?;
    let source_format = source_format.trim();
    (!source_format.is_empty()).then(|| source_format.to_owned())
}

/// Content epochs captured alongside an immutable whole-project OMF snapshot,
/// paired with the id each belongs to. Completion applies these exact epochs,
/// so edits made while encoding stay dirty instead of being accidentally
/// acknowledged by the older save - and an undo back to the snapshotted state
/// still reads as saved, because it restores the same epoch.
#[derive(Clone, Debug, Default)]
pub(crate) struct SaveToken {
    /// The folder names each section held when the snapshot was taken. A
    /// section's heading is dirty while its folders differ from this, which
    /// is how an empty folder - unmentioned by any item's epoch - still
    /// reads as unsaved work.
    ///
    /// Boxed to keep this variant no bigger than it has to be: it rides
    /// inside a pending-save enum next to much smaller fields.
    pub(crate) folders: Box<FolderRegistry>,
    pub(crate) triangulations: Vec<(u64, u64)>,
    pub(crate) block_models: Vec<(u64, u64)>,
    pub(crate) drill_holes: Vec<(u64, u64)>,
    pub(crate) point_clouds: Vec<(u64, u64)>,
    pub(crate) rasters: Vec<(u64, u64)>,
    pub(crate) prismoid_grids: Vec<(u64, u64)>,
}

pub(crate) const PROJECT_FORMAT_VERSION: u32 = 2;

#[cfg(target_arch = "wasm32")]
pub(crate) type ProjectId = uuid::Uuid;

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProjectPersistence {
    Untitled,
    NativePath(PathBuf),
    ImportedFile { source_name: String },
    BrowserRecord(ProjectId),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectMetadata {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) coordinate_reference_system: String,
    #[serde(default)]
    pub(crate) units: String,
    /// Left out while it holds the defaults; a project without it reads
    /// the defaults.
    #[serde(default, skip_serializing_if = "ModellingSettings::is_default")]
    pub(crate) modelling: ModellingSettings,
}

/// How Build Surface draws its grid through the points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SurfaceMethod {
    /// The thin plate spline, exact through every point.
    #[default]
    ThinPlateSpline,
}

/// The least steep-pair distance, in metres: the smallest the settings line
/// shows as more than zero (it shows two places).
pub(crate) const MIN_STEEP_DISTANCE: f64 = 0.01;

/// The project-level settings for Build Surface, edited in the Modelling
/// Settings dialog. The defaults build the exact spline; an unknown field is
/// ignored on read.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ModellingSettings {
    pub(crate) surface_method: SurfaceMethod,
    /// Pairs of points closer than this in plan, in metres, and steeper than
    /// `steep_degrees` are named in a build's warning; by default the grid
    /// spacing.
    pub(crate) steep_distance: f64,
    pub(crate) steep_degrees: f64,
    /// The depth below ground, in metres, Clip to Surface last kept a seam
    /// above. It differs per deposit, so there is none until one is typed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cut_depth: Option<f64>,
    /// The most Fill Segment's new vertices are apart, in metres: the last
    /// spacing set.
    pub(crate) fill_spacing: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) envelope: Option<ModelEnvelope>,
}

impl ModellingSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn hash_into(&self, hasher: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.surface_method.hash(hasher);
        for value in [self.steep_distance, self.steep_degrees, self.fill_spacing] {
            value.to_bits().hash(hasher);
        }
        self.cut_depth.map(f64::to_bits).hash(hasher);
        self.envelope.map(|envelope| envelope.bits()).hash(hasher);
    }

    /// Why these settings cannot be built with, or `None` when they can.
    pub(crate) fn problem(&self) -> Option<String> {
        if !(self.steep_distance.is_finite() && self.steep_distance >= MIN_STEEP_DISTANCE) {
            return Some(tr!("project-steep-pair-distance-least"));
        }
        if !(self.steep_degrees.is_finite() && self.steep_degrees > 0.0 && self.steep_degrees <= 90.0) {
            return Some(tr!("project-steep-pair-angle-range"));
        }
        if self.cut_depth.is_some_and(|depth| !(depth.is_finite() && depth > 0.0)) {
            return Some(tr!("project-cut-depth-positive"));
        }
        if !(self.fill_spacing.is_finite() && self.fill_spacing > 0.0) {
            return Some(tr!("project-fill-spacing-positive"));
        }
        self.envelope.as_ref().and_then(ModelEnvelope::problem)
    }

    /// The settings as a project stored them.
    pub(crate) fn read(stored: &serde_json::Value) -> Option<Self> {
        Self::deserialize(stored).ok()
    }
}

impl ModellingSettings {
    /// The method as the run record and the Build Surface dialog name it.
    pub(crate) fn method_description(&self) -> String {
        match self.surface_method {
            SurfaceMethod::ThinPlateSpline => tr!("project-thin-plate-spline-exact"),
        }
    }

    /// Every setting in one line, for the Build Surface dialog and the log.
    pub(crate) fn summary(&self) -> String {
        let summary = tr!(
            "project-method-steep-pairs-under",
            method = self.method_description(),
            distance = trimmed(self.steep_distance, 2),
            degrees = trimmed(self.steep_degrees, 1)
        );
        match &self.envelope {
            Some(envelope) => format!("{summary} · {}", envelope.summary()),
            None => summary,
        }
    }
}

/// `value` to at most `decimals` places, without trailing zeros.
pub(crate) fn trimmed(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

impl Default for ModellingSettings {
    fn default() -> Self {
        Self {
            surface_method: SurfaceMethod::ThinPlateSpline,
            steep_distance: 5.0,
            steep_degrees: 80.0,
            cut_depth: None,
            fill_spacing: super::rbf::DEFAULT_SPACING,
            envelope: None,
        }
    }
}

/// What every grid spacing Build Surface offers divides: the least common
/// multiple of [`GRID_SPACINGS`]. The model envelope's edges sit on whole
/// multiples of it, so a node on a whole multiple of its spacing from the
/// coordinate origin is one from the envelope's corner too.
///
/// [`GRID_SPACINGS`]: crate::app::commands::triangulation::reference_surface::GRID_SPACINGS
pub(crate) const LATTICE_UNIT: f64 = 100.0;

/// The project's mine space: a plan rectangle between two RLs that every
/// surface grid, prismoid grid and derived block model is built inside.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ModelEnvelope {
    /// The corner at the least easting and northing, at the base RL.
    pub(crate) origin: [f64; 3],
    /// Width along the rectangle's first side (east unrotated), length along
    /// its second (north), height from base to top RL; metres.
    pub(crate) size: [f64; 3],
    /// Anticlockwise about Z from east, degrees. Zero until rotated
    /// envelopes are built (`problem` refuses any other).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) rotation_degrees: f64,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

impl ModelEnvelope {
    /// The north-aligned envelope holding the box from `lower` to `upper`:
    /// its plan edges moved outward to whole multiples of [`LATTICE_UNIT`],
    /// its base and top RL as given.
    pub(crate) fn from_box(lower: glam::DVec3, upper: glam::DVec3) -> Self {
        let west = (lower.x / LATTICE_UNIT).floor() * LATTICE_UNIT;
        let south = (lower.y / LATTICE_UNIT).floor() * LATTICE_UNIT;
        let east = (upper.x / LATTICE_UNIT).ceil() * LATTICE_UNIT;
        let north = (upper.y / LATTICE_UNIT).ceil() * LATTICE_UNIT;
        Self {
            origin: [west, south, lower.z],
            size: [east - west, north - south, upper.z - lower.z],
            rotation_degrees: 0.0,
        }
    }

    pub(crate) fn lower(&self) -> glam::DVec3 {
        glam::DVec3::from_array(self.origin)
    }

    pub(crate) fn upper(&self) -> glam::DVec3 {
        self.lower() + glam::DVec3::from_array(self.size)
    }

    /// The plan rectangle, anticlockwise from the corner.
    pub(crate) fn ring(&self) -> [glam::DVec2; 4] {
        let (lower, upper) = (self.lower().truncate(), self.upper().truncate());
        [lower, glam::DVec2::new(upper.x, lower.y), upper, glam::DVec2::new(lower.x, upper.y)]
    }

    /// Whether `at` lies in the plan rectangle, within [`kernel::XY_TOL`].
    ///
    /// [`kernel::XY_TOL`]: super::kernel::XY_TOL
    pub(crate) fn contains_xy(&self, at: glam::DVec2) -> bool {
        let (lower, upper) = (self.lower().truncate(), self.upper().truncate());
        let tolerance = glam::DVec2::splat(super::kernel::XY_TOL);
        at.cmpge(lower - tolerance).all() && at.cmple(upper + tolerance).all()
    }

    /// Whether `z` lies from the base RL to the top RL, within
    /// [`kernel::XY_TOL`] as the plan is: [`kernel::Z_TOL`]'s 5 cm would let
    /// a derived block model's boxes leave its extent.
    ///
    /// [`kernel::XY_TOL`]: super::kernel::XY_TOL
    /// [`kernel::Z_TOL`]: super::kernel::Z_TOL
    pub(crate) fn contains_z(&self, z: f64) -> bool {
        (self.lower().z - super::kernel::XY_TOL..=self.upper().z + super::kernel::XY_TOL).contains(&z)
    }

    /// The eight corners, indexed by bit: 1 east, 2 north, 4 the top RL.
    pub(crate) fn corners(&self) -> [glam::DVec3; 8] {
        let (lower, upper) = (self.lower(), self.upper());
        std::array::from_fn(|index| {
            glam::DVec3::new(
                if index & 1 == 0 { lower.x } else { upper.x },
                if index & 2 == 0 { lower.y } else { upper.y },
                if index & 4 == 0 { lower.z } else { upper.z },
            )
        })
    }

    /// The twelve edges, each joining two corners one bit apart.
    pub(crate) fn edges(&self) -> impl Iterator<Item = (glam::DVec3, glam::DVec3)> {
        let corners = self.corners();
        (0..8).flat_map(move |from| {
            [1, 2, 4]
                .into_iter()
                .filter(move |bit| from & bit == 0)
                .map(move |bit| (corners[from], corners[from | bit]))
        })
    }

    /// Every number's bits, for fingerprints and keys.
    pub(crate) fn bits(&self) -> [u64; 7] {
        let [x, y, z] = self.origin;
        let [width, length, height] = self.size;
        [x, y, z, width, length, height, self.rotation_degrees].map(f64::to_bits)
    }

    fn problem(&self) -> Option<String> {
        let [width, length, height] = self.size;
        if !(width.is_finite() && width > 0.0 && length.is_finite() && length > 0.0) {
            return Some(tr!("project-envelope-size-positive"));
        }
        if !(height.is_finite() && height > 0.0 && self.origin[2].is_finite()) {
            return Some(tr!("project-envelope-top-above-base"));
        }
        let (lower, upper) = (self.lower(), self.upper());
        if ![lower.x, lower.y, upper.x, upper.y].iter().all(|edge| (edge / LATTICE_UNIT).fract() == 0.0) {
            return Some(tr!("project-envelope-on-lattice", unit = LATTICE_UNIT.to_string()));
        }
        if self.rotation_degrees != 0.0 {
            return Some(tr!("project-envelope-rotation-later"));
        }
        None
    }

    /// The envelope in one line, for the settings summary and messages.
    pub(crate) fn summary(&self) -> String {
        let (lower, upper) = (self.lower(), self.upper());
        tr!(
            "project-envelope-summary",
            west = trimmed(lower.x, 3),
            east = trimmed(upper.x, 3),
            south = trimmed(lower.y, 3),
            north = trimmed(upper.y, 3),
            base = trimmed(lower.z, 3),
            top = trimmed(upper.z, 3)
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectFile {
    pub(crate) format_version: u32,
    pub(crate) document: Document,
    pub(crate) metadata: ProjectMetadata,
    /// Every explorer folder in the project, for every section.
    ///
    /// Beside the document: most sections hold items the `App`
    /// owns, not layers, so there's nowhere else to save their empty
    /// folders from.
    #[serde(default)]
    pub(crate) folders: FolderRegistry,
    /// The project's pit optimization scenarios and Results column choices,
    /// saved in the OMF project record so each project keeps its own.
    #[serde(default)]
    pub(crate) optimization: crate::model::optimization::ScenarioFile,
    /// The project's links to items a data reference shows: see
    /// [`ReferenceLink`].
    #[serde(default)]
    pub(crate) reference_links: Vec<ReferenceLink>,
}

/// A link from the project to an item a data reference shows, as it is
/// saved: the reference's file by name and the item by its name, since the
/// item's id is new each time the reference is read. Matched to the item
/// again whenever the reference is read; links to the project's own items
/// are its ids, as ever, and have none of these.
///
/// The file by name, not path: the same shared folder sits at a different
/// path on each colleague's machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReferenceLink {
    pub(crate) site: LinkSite,
    pub(crate) file: String,
    pub(crate) name: String,
    /// Matched to an item this session. One that is not, waits for its
    /// reference; one that was and has since been cleared, was cleared.
    #[serde(skip)]
    pub(crate) resolved: bool,
}

/// Where in the project a link to an item is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LinkSite {
    /// The raster draped over the project's surface.
    Drape(crate::model::triangulation::TriangulationId),
    /// A solid's design surface.
    SolidSurface(crate::model::SolidId),
    /// A solid's topography.
    SolidTopography(crate::model::SolidId),
    /// The block model a solid reserves against.
    SolidBlockModel(crate::model::SolidId),
}

impl LinkSite {
    /// The kind of item it links to.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn kind(self) -> crate::model::MemberKind {
        match self {
            Self::Drape(_) => crate::model::MemberKind::Raster,
            Self::SolidSurface(_) | Self::SolidTopography(_) => crate::model::MemberKind::Triangulation,
            Self::SolidBlockModel(_) => crate::model::MemberKind::BlockModel,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct OpenProject {
    #[cfg(target_arch = "wasm32")]
    pub(crate) id: ProjectId,
    /// Stable identity for this open instance, unique for the life of the
    /// process: it is the session token a queued command carries so that an
    /// edit drawn against one project is refused by its replacement.
    /// Namespace zero is reserved for persistent IDs.
    pub(crate) runtime_id: u32,
    pub(crate) path: Option<PathBuf>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) persistence: ProjectPersistence,
    pub(crate) project: ProjectFile,
    /// Content reported by the OMF decoder that Incline Design cannot guarantee it
    /// will reproduce. Native Open retains these until a confirmed rewrite
    /// succeeds; Merge reports them without attaching them to the target.
    pub(crate) lossy_save_warnings: Vec<String>,
    pub(crate) lossy_save_confirmed: bool,
    /// Why the project cannot be saved to its own file, if it cannot. It
    /// can still be edited; saving asks for another file to save to.
    pub(crate) read_only: Option<ReadOnlyReason>,
    /// Identity of project-owned content outside the design document. Every
    /// aggregate membership change advances it; each item's own state tracks
    /// its payload, style and loaded flag. Public so an [`crate::model::EditTarget`] can borrow it
    /// alongside the document, which lives one field over.
    pub(crate) content: ProjectContentState,
    /// Namespace-invariant content fingerprint of the complete project at its
    /// last successful load/save. `None` means the project has never been
    /// saved. Replaces whole-document JSON snapshots: an interactive drag
    /// used to re-clone and re-serialize the full project per pointer event.
    saved_content_hash: Option<u64>,
    /// Per-layer fingerprints (keyed by the layer id's 32-bit local half) at
    /// the last successful load/save. `None` means never saved: every layer
    /// counts as dirty.
    saved_layer_hashes: Option<HashMap<u64, u64>>,
    /// Changes whenever a successful load/save establishes a new dirty-state
    /// baseline. The document revision can stay unchanged while an async save
    /// completes, so UI caches cannot use that revision alone.
    savepoint_revision: u64,
    /// Per-object hash cache backing [`Document::content_hash`].
    content_hash_cache: RefCell<HashMap<crate::model::ObjectId, (u64, u64)>>,
    dirty_cache: RefCell<Option<ProjectDirtyCache>>,
    /// Dirty-layer set cached against the document revision it was computed at.
    layer_dirty_cache: RefCell<Option<(u64, HashSet<LayerId>)>>,
}

/// Cached whole-project dirty result. Document mutations bump `revision`; the
/// other serialized project fields are included directly in the cache key.
#[derive(Clone, Debug)]
struct ProjectDirtyCache {
    revision: u64,
    content_revision: u64,
    content_epoch: u64,
    format_version: u32,
    metadata: ProjectMetadata,
    dirty: bool,
}

impl OpenProject {
    pub(crate) fn has_unsaved_changes(&self) -> bool {
        let Some(saved_content_hash) = self.saved_content_hash else {
            return true;
        };
        let revision = self.project.document.revision();
        if let Some(cache) = self.dirty_cache.borrow().as_ref()
            && cache.revision == revision
            && cache.content_revision == self.content.revision()
            && cache.content_epoch == self.content.epoch()
            && cache.format_version == self.project.format_version
            && cache.metadata == self.project.metadata
        {
            return cache.dirty;
        }

        let dirty = self.content_hash() != saved_content_hash;
        *self.dirty_cache.borrow_mut() = Some(ProjectDirtyCache {
            revision,
            content_revision: self.content.revision(),
            content_epoch: self.content.epoch(),
            format_version: self.project.format_version,
            metadata: self.project.metadata.clone(),
            dirty,
        });
        dirty
    }

    /// Fingerprint of everything the project file serializes, computed from the
    /// runtime document with cached per-object hashes - only objects touched
    /// since the previous call re-hash.
    fn content_hash(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.project.format_version.hash(&mut hasher);
        self.project.metadata.name.hash(&mut hasher);
        self.project.metadata.coordinate_reference_system.hash(&mut hasher);
        self.project.metadata.units.hash(&mut hasher);
        self.project.metadata.modelling.hash_into(&mut hasher);
        self.content.epoch().hash(&mut hasher);
        // Folder names, so an empty folder still counts as unsaved work.
        self.project.folders.hash_into(&mut hasher);
        // Hashed, not epoch-touched: an undo restores the epoch, and must not
        // hide a scenario edit it did not record.
        serde_json::to_string(&self.project.optimization).unwrap_or_default().hash(&mut hasher);
        self.project
            .document
            .content_hash(&mut self.content_hash_cache.borrow_mut(), &self.project.folders)
            .hash(&mut hasher);
        hasher.finish()
    }

    pub(crate) fn current_content_hash(&self) -> u64 {
        self.content_hash()
    }

    pub(crate) fn touch_content(&mut self) -> u64 {
        let previous = self.content.touch();
        *self.dirty_cache.borrow_mut() = None;
        previous
    }

    /// Per-layer fingerprints of the current document state. Captured next to
    /// [`Self::current_content_hash`] when an asynchronous saver snapshots the
    /// project.
    pub(crate) fn current_layer_hashes(&self) -> HashMap<u64, u64> {
        self.project.document.layer_content_hashes(&mut self.content_hash_cache.borrow_mut(), &self.project.folders)
    }

    /// [`Self::current_layer_hashes`] for the project's own layers only: what
    /// a save baseline records and unsaved changes are measured against. A
    /// layer shown from a data reference is never saved, so it is never
    /// unsaved work, and its coming and going is no change to the project.
    /// (Residency still keys on every layer's hash, so that map keeps them.)
    pub(crate) fn working_layer_hashes(&self) -> HashMap<u64, u64> {
        let mut hashes = self.current_layer_hashes();
        for layer in self.project.document.layers().iter().filter(|layer| layer.reference.is_some()) {
            hashes.remove(&(layer.id.0 & u64::from(u32::MAX)));
        }
        hashes
    }

    /// Record the exact snapshot written by an asynchronous saver. If edits
    /// happened while it was writing, `has_unsaved_changes` compares the live
    /// content with this hash and correctly remains dirty.
    pub(crate) fn mark_snapshot_saved(&mut self, snapshot_hash: u64, snapshot_layer_hashes: HashMap<u64, u64>) {
        self.saved_content_hash = Some(snapshot_hash);
        self.saved_layer_hashes = Some(snapshot_layer_hashes);
        self.savepoint_revision = self.savepoint_revision.wrapping_add(1);
        self.dirty_cache = RefCell::new(None);
        self.layer_dirty_cache = RefCell::new(None);
    }

    /// Replace the project's optimization scenarios; the project reads as
    /// unsaved until the next save writes them.
    pub(crate) fn set_optimization(&mut self, optimization: crate::model::optimization::ScenarioFile) {
        self.project.optimization = optimization;
        self.dirty_cache = RefCell::new(None);
    }

    pub(crate) fn mark_saved(&mut self) {
        self.saved_content_hash = Some(self.content_hash());
        self.saved_layer_hashes = Some(self.working_layer_hashes());
        self.savepoint_revision = self.savepoint_revision.wrapping_add(1);
        self.dirty_cache = RefCell::new(None);
        self.layer_dirty_cache = RefCell::new(None);
    }

    pub(crate) fn savepoint_revision(&self) -> u64 {
        self.savepoint_revision
    }

    /// Layers whose content differs from the last successful load/save.
    /// Recomputed only when the document revision changes.
    pub(crate) fn dirty_layer_ids(&self) -> HashSet<LayerId> {
        let revision = self.project.document.revision();
        if let Some((cached_revision, dirty)) = self.layer_dirty_cache.borrow().as_ref()
            && *cached_revision == revision
        {
            return dirty.clone();
        }
        let dirty: HashSet<LayerId> = match &self.saved_layer_hashes {
            None => self
                .project
                .document
                .layers()
                .iter()
                .filter(|layer| layer.reference.is_none())
                .map(|layer| layer.id)
                .collect(),
            Some(saved) => {
                let current = self.working_layer_hashes();
                self.project
                    .document
                    .layers()
                    .iter()
                    .filter(|layer| layer.reference.is_none())
                    .filter(|layer| {
                        let key = layer.id.0 & LOCAL_MASK;
                        saved.get(&key) != current.get(&key)
                    })
                    .map(|layer| layer.id)
                    .collect()
            }
        };
        *self.layer_dirty_cache.borrow_mut() = Some((revision, dirty.clone()));
        dirty
    }

    /// Whether the Designs collection itself differs from the save baseline.
    /// Comparing the complete layer-hash maps catches deleted layers after
    /// their explorer rows have disappeared.
    pub(crate) fn designs_dirty(&self, saved_folders: &FolderRegistry) -> bool {
        self.section_layers_dirty(SectionKind::Designs, saved_folders)
    }

    /// The same for any section that shows layers, reading only the layers
    /// tagged with it. The baseline records no section, so a moved layer is
    /// unsaved work where it lands, and a deleted one in every section a
    /// layer can sit in: nothing left says which held it.
    pub(crate) fn section_layers_dirty(&self, section: SectionKind, saved_folders: &FolderRegistry) -> bool {
        const LOCAL_MASK: u64 = u32::MAX as u64;
        if self.project.folders.names(section) != saved_folders.names(section) {
            return true;
        }
        let Some(saved) = &self.saved_layer_hashes else {
            return self.project.document.layers().iter().any(|layer| layer.reference.is_none() && layer.section == section);
        };
        let current = self.working_layer_hashes();
        let tagged_changed = self.project.document.layers().iter().any(|layer| {
            let key = layer.id.0 & LOCAL_MASK;
            layer.reference.is_none() && layer.section == section && saved.get(&key) != current.get(&key)
        });
        tagged_changed || saved.keys().any(|key| !current.contains_key(key))
    }
}

/// Runtime namespaces are handed out by the process, not by a store.
///
/// Closing a project replaces the whole [`ProjectStore`], so a counter living
/// in the store would restart at 1 with every open and the second project of
/// a session would inherit the first one's identity. Anything that addresses
/// a project across a frame boundary - a queued UI command, and later an
/// asynchronous pick or calculation - would then be accepted by its
/// replacement. Namespace zero stays reserved for persistent ids.
static NEXT_RUNTIME_NAMESPACE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// The next runtime namespace, saturating rather than wrapping back onto a
/// namespace some open project already has.
fn next_runtime_namespace() -> u32 {
    NEXT_RUNTIME_NAMESPACE
        .try_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |current| {
            Some(current.saturating_add(1))
        })
        .unwrap_or(u32::MAX)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectStore {
    /// The single native project, represented as a one-element collection
    /// while older document helpers are progressively simplified.
    pub(crate) projects: Vec<OpenProject>,
    /// `Some(0)` while a project is open, otherwise `None`.
    pub(crate) active_index: Option<usize>,
}

impl ProjectStore {
    pub(crate) fn active_project(&self) -> Option<&OpenProject> {
        self.active_index.and_then(|index| self.projects.get(index))
    }

    pub(crate) fn active_project_mut(&mut self) -> Option<&mut OpenProject> {
        self.active_index.and_then(|index| self.projects.get_mut(index))
    }

    pub(crate) fn active_document(&self) -> Option<&Document> {
        self.active_project().map(|p| &p.project.document)
    }

    pub(crate) fn active_document_mut(&mut self) -> Option<&mut Document> {
        self.active_project_mut().map(|p| &mut p.project.document)
    }

    pub(crate) fn has_active_project(&self) -> bool {
        self.active_index.is_some_and(|index| index < self.projects.len())
    }

    pub(crate) fn project_index_for_runtime_id(&self, runtime_id: u32) -> Option<usize> {
        self.projects.iter().position(|project| project.runtime_id == runtime_id)
    }

    pub(crate) fn project_index_for_object(&self, object_id: crate::model::ObjectId) -> Option<usize> {
        self.projects.iter().position(|project| project.project.document.get_object(object_id).is_some())
    }

    pub(crate) fn project_index_for_layer(&self, layer_id: LayerId) -> Option<usize> {
        self.projects.iter().position(|project| project.project.document.layer(layer_id).is_some())
    }

    /// Install the one native project and make it the editing target.
    pub(crate) fn add_and_activate(&mut self, mut project: OpenProject) -> usize {
        self.prepare_project(&mut project);
        self.projects.clear();
        self.projects.push(project);
        self.active_index = Some(0);
        0
    }

    fn prepare_project(&mut self, project: &mut OpenProject) {
        let namespace = next_runtime_namespace();
        project.runtime_id = namespace;
        project.project.document.apply_runtime_namespace(namespace);
        // `open_project` hashes disk-local ObjectIds to establish the saved
        // baseline. The hash values are namespace-invariant, but those cache
        // keys are not; retaining them would permanently duplicate every
        // entry after runtime ids are assigned.
        project.content_hash_cache.borrow_mut().clear();
    }

    /// Replace the project at `index` with a freshly parsed copy (revert to
    /// disk). The replacement gets a new runtime namespace, so the caller must
    /// drop undo history and selections that reference the old namespace.
    /// Loaded states come from the replacement project. Returns its new
    /// runtime id.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn replace_project(&mut self, index: usize, mut project: OpenProject) -> Option<u32> {
        if index >= self.projects.len() {
            return None;
        }
        self.prepare_project(&mut project);
        let runtime_id = project.runtime_id;
        self.projects[index] = project;
        Some(runtime_id)
    }

    pub(crate) fn set_active_index(&mut self, index: usize) {
        if index < self.projects.len() {
            self.active_index = Some(index);
        }
    }

    /// Fingerprint of everything `scene_document()` reads: the active
    /// document's revision (bumped by logical edits, including load toggles).
    /// Equal keys guarantee an identical composite, letting callers skip
    /// the rebuild.
    pub(crate) fn composite_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for project in &self.projects {
            project.runtime_id.hash(&mut hasher);
            project.project.document.revision().hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Build the runtime document rendered and queried by the viewport from
    /// the loaded layers in the retained project document.
    pub(crate) fn scene_document(&self) -> Document {
        let mut scene = Document::new();
        for project in &self.projects {
            let document = &project.project.document;
            let mut per_layer: HashMap<LayerId, Vec<usize>> = HashMap::new();
            for (index, object) in document.objects().iter().enumerate() {
                if project.project.document.layer(object.layer()).is_some_and(Layer::is_visible) && !document.is_object_hidden(object.id()) {
                    per_layer.entry(object.layer()).or_default().push(index);
                }
            }
            for layer in document.layers() {
                if !layer.is_visible() {
                    continue;
                }
                let indices = per_layer.remove(&layer.id).unwrap_or_default();
                scene.append_layer_snapshot_unindexed(
                    layer,
                    indices.iter().map(|&index| {
                        let object = &document.objects()[index];
                        (object, document.object_revision(object.id()))
                    }),
                );
            }
            // Not geometry, but this composite is what UI code reads project
            // data through (see `App::render`'s `document` parameter) - the
            // Reserves Field List needs to survive the rebuild too.
            scene.clone_reserve_fields_from(document);
            scene.clone_solids_from(document);
            scene.append_haulage_from(document);
        }
        scene.rebuild_object_index();
        scene
    }
}

pub(crate) fn new_empty(path: Option<PathBuf>) -> ProjectFile {
    let document = Document::new();

    ProjectFile {
        format_version: PROJECT_FORMAT_VERSION,
        document,
        metadata: ProjectMetadata {
            name: project_name(path.as_deref(), &tr!("common-untitled")),
            ..Default::default()
        },
        folders: FolderRegistry::default(),
        optimization: Default::default(),
        reference_links: Vec::new(),
    }
}

impl ProjectFile {
    /// Drop design-layer memberships the registry cannot resolve.
    ///
    /// `EditTarget::heal_folders` heals item memberships, since it can see
    /// the `App`-owned collections; this half covers the document, wherever
    /// it arrives without its folder list.
    pub(crate) fn heal_folders(&mut self) -> bool {
        self.document.heal_layers(&self.folders)
    }
}

pub(crate) fn validate(project: &mut ProjectFile) -> Result<()> {
    if project.format_version != PROJECT_FORMAT_VERSION {
        bail!(tr!(
            "err-store-project-format-version",
            found = project.format_version.to_string(),
            expected = PROJECT_FORMAT_VERSION.to_string()
        ));
    }
    // Enforce model invariants before runtime namespacing: duplicate or
    // out-of-range ids would otherwise silently alias distinct records once
    // ids are masked into the 32-bit local namespace.
    project.document.validate().with_context(|| tr!("err-store-project-document-invalid"))?;
    project.folders.validate().with_context(|| tr!("err-store-project-folders-invalid"))?;
    // Serialized counters are advisory only; derive them from the actual ids.
    project.document.recompute_id_counters();
    project.folders.recompute_next_id();
    project.document.rebuild_object_index();
    // Healed, not rejected - a missing folder doesn't invalidate the layer.
    project.heal_folders();
    Ok(())
}

/// How an incoming folder list meets the one already in the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FolderMergeMode {
    /// A folder of the same name in the same section is the same folder.
    /// What native Open wants, so reopening a project doesn't double folders.
    Reuse,
    /// Every incoming folder becomes a new one, its name suffixed until it is
    /// free, matching the treatment its layers and items already get.
    Distinct,
}

/// Bring `imported`'s folders into `target`, for every section at once, and
/// report which target folder each imported id became. Sections are merged
/// independently, so a "Pit" under Triangulations can never absorb one under
/// Designs.
pub(crate) fn merge_folders(target: &mut FolderRegistry, imported: &FolderRegistry, mode: FolderMergeMode) -> HashMap<FolderId, FolderId> {
    let mut map = HashMap::new();
    for section in SectionKind::ALL {
        for folder in imported.folders(section) {
            let merged = match mode {
                FolderMergeMode::Reuse => target.ensure(section, &folder.name),
                FolderMergeMode::Distinct => {
                    let name = unique_item_name(folder.name.clone(), target.folders(section).iter().map(|folder| folder.name.as_str()));
                    target.add(section, name)
                }
            };
            if let Some(merged) = merged {
                map.insert(folder.id, merged);
            }
        }
    }
    map
}

/// Membership for one incoming member: the target folder its imported folder
/// became, or `None` for a member that was at the root or whose folder did not
/// survive the merge.
pub(crate) fn merged_folder(folders: &HashMap<FolderId, FolderId>, imported: Option<FolderId>) -> Option<FolderId> {
    imported.and_then(|folder| folders.get(&folder).copied())
}

/// Give a freshly merged layer the placement its imported twin had: the
/// section it is shown under, then the folder within that section.
///
/// The tag goes first because moving sections clears the folder, and a
/// folder tied to a section this layer no longer sits in is dropped too.
fn carry_layer_placement(target: &mut Document, id: LayerId, imported: &Layer, folders: &HashMap<FolderId, FolderId>) {
    let section = imported.section.healed_for(MemberKind::Layer);
    target.set_layer_section(id, section);
    let folder = (section == imported.section).then(|| merged_folder(folders, imported.folder)).flatten();
    target.set_layer_folder(id, folder);
}

/// `folders` is the map [`merge_folders`] returned for the same merge: the
/// registry is merged once for the whole file, and each document merge looks
/// its layers' membership up in it.
pub(crate) fn merge_document(target: &mut Document, imported: &Document, folders: &HashMap<FolderId, FolderId>) -> usize {
    let mut layer_map = HashMap::new();
    for layer in imported.layers() {
        let target_layer = match target.layer_id_by_name(&layer.name) {
            // A layer that is already here keeps the folder the user put it
            // in: an import that happens to share a name must not rearrange
            // the tree.
            Some(existing) => existing,
            None => {
                let id = target.add_layer(layer.name.clone(), layer.color_index, layer.color, layer.loaded, layer.elevation);
                // Set after insertion: `add_layer` always lands a layer at the
                // root of the section its kind puts it in.
                carry_layer_placement(target, id, layer, folders);
                id
            }
        };
        layer_map.insert(layer.id, target_layer);
    }

    copy_objects(target, imported, &layer_map, false)
}

/// Merge a foreign design while keeping every incoming layer distinct. Name
/// collisions receive conventional numbered suffixes and every object gets a
/// fresh target id, avoiding aliases with native OMF ids already in use.
pub(crate) fn merge_document_unique_layers(target: &mut Document, imported: &Document, folders: &HashMap<FolderId, FolderId>) -> usize {
    merge_document_layers(target, imported, folders, true)
}

#[cfg(not(target_arch = "wasm32"))]
/// Merge a data reference's design, its layers keeping their own names: a
/// reference is another file, so a name the project has too is no clash.
pub(crate) fn merge_reference_layers(target: &mut Document, imported: &Document) -> usize {
    merge_document_layers(target, imported, &HashMap::new(), false)
}

fn merge_document_layers(target: &mut Document, imported: &Document, folders: &HashMap<FolderId, FolderId>, rename: bool) -> usize {
    let mut layer_map = HashMap::new();
    for layer in imported.layers() {
        let name = if rename { unique_layer_name(target, &layer.name) } else { layer.name.clone() };
        let target_layer = target.add_layer(name, layer.color_index, layer.color, layer.loaded, layer.elevation);
        carry_layer_placement(target, target_layer, layer, folders);
        layer_map.insert(layer.id, target_layer);
    }

    copy_objects(target, imported, &layer_map, false)
}

/// Largest id a native OMF assigns locally; anything above came from elsewhere.
const LOCAL_MASK: u64 = u32::MAX as u64;

/// Merge documents belonging to one native OMF while preserving stable local
/// IDs whenever they are valid and unused. Legacy multi-composite files can
/// contain collisions, which are remapped into the target document.
pub(crate) fn merge_document_preserve_ids(target: &mut Document, imported: &Document, folders: &HashMap<FolderId, FolderId>) -> usize {
    let mut layer_map = HashMap::new();
    for layer in imported.layers() {
        let target_layer = if layer.id.0 <= LOCAL_MASK && target.layer(layer.id).is_none() {
            target.append_layer_snapshot(layer, std::iter::empty());
            layer.id
        } else {
            let mut remapped = layer.clone();
            remapped.id = target.allocate_layer_id();
            remapped.name = unique_layer_name(target, &remapped.name);
            let id = remapped.id;
            target.append_layer_snapshot(&remapped, std::iter::empty());
            id
        };
        carry_layer_placement(target, target_layer, layer, folders);
        layer_map.insert(layer.id, target_layer);
    }

    // Older planning files reference a design layer by id. Keep that
    // ownership when importing into a document whose default layer collided.
    for solid in &mut target.solids {
        if let Some(source) = imported.solid(solid.id) {
            for bench in &mut solid.blasting.benches {
                if let Some(old) = source.blasting.bench(bench.base).and_then(|entry| entry.cut_layer) {
                    bench.cut_layer = layer_map.get(&old).copied().or(Some(old));
                }
            }
        }
    }

    copy_objects(target, imported, &layer_map, true)
}

/// Copy `imported`'s objects, and its deferred layers, onto the target layers
/// `layer_map` gives them, returning how many objects were added. With
/// `preserve_ids`, an object keeps its id wherever that is a valid local id
/// the target has not used; otherwise every object gets a fresh one.
fn copy_objects(target: &mut Document, imported: &Document, layer_map: &HashMap<LayerId, LayerId>, preserve_ids: bool) -> usize {
    target.copy_deferred_layers(imported, layer_map, preserve_ids);
    let mut added = 0;
    for object in imported.objects() {
        let layer = layer_map.get(&object.layer()).copied().unwrap_or_else(|| target.ensure_default_layer());
        let source_id = object.id();
        let id = if preserve_ids && source_id.0 <= LOCAL_MASK && target.get_object(source_id).is_none() {
            source_id
        } else {
            target.allocate_object_id()
        };
        target.insert_object(object.with_id_and_layer(id, layer));
        if imported.is_object_hidden(source_id) {
            target.set_object_hidden(id, true);
        }
        added += 1;
    }
    added
}

fn unique_layer_name(document: &Document, requested: &str) -> String {
    let fallback;
    let base = if requested.trim().is_empty() {
        fallback = tr!("common-layer");
        fallback.as_str()
    } else {
        requested.trim()
    };
    if document.layer_id_by_name(base).is_none() {
        return base.to_owned();
    }
    for suffix in 2u64.. {
        let candidate = format!("{base} ({suffix})");
        if document.layer_id_by_name(&candidate).is_none() {
            return candidate;
        }
    }
    unreachable!()
}

/// Resolve a project-item display name without using a source path as its
/// identity. Imports and generated data share this rule across all dataset
/// families.
pub(crate) fn unique_item_name<'a>(requested: String, existing: impl Iterator<Item = &'a str>) -> String {
    let base = if requested.trim().is_empty() {
        tr!("project-item")
    } else {
        requested.trim().to_owned()
    };
    let existing = existing.collect::<HashSet<_>>();
    if !existing.contains(base.as_str()) {
        return base;
    }
    for suffix in 2u64.. {
        let candidate = format!("{base} ({suffix})");
        if !existing.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Derive the name of an imported project item from its source filename.
/// Provenance retains the complete filename; only the in-project display name
/// drops the final extension.
pub(crate) fn imported_item_name(path: &Path, fallback: &str) -> String {
    path.file_stem()
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

fn project_name(path: Option<&Path>, fallback: &str) -> String {
    path.and_then(Path::file_stem)
        .and_then(|name| name.to_str())
        .or_else(|| Path::new(fallback).file_stem().and_then(|name| name.to_str()))
        .unwrap_or(fallback)
        .to_owned()
}

pub(crate) fn open_project(path: Option<PathBuf>, mut project: ProjectFile) -> Result<OpenProject> {
    validate(&mut project)?;
    let mut project = OpenProject {
        #[cfg(target_arch = "wasm32")]
        id: uuid::Uuid::new_v4(),
        runtime_id: 0,
        #[cfg(target_arch = "wasm32")]
        persistence: path.clone().map(ProjectPersistence::NativePath).unwrap_or(ProjectPersistence::Untitled),
        path,
        project,
        lossy_save_warnings: Vec::new(),
        lossy_save_confirmed: false,
        read_only: None,
        content: ProjectContentState::default(),
        saved_content_hash: None,
        saved_layer_hashes: None,
        savepoint_revision: 0,
        content_hash_cache: RefCell::new(HashMap::new()),
        dirty_cache: RefCell::new(None),
        layer_dirty_cache: RefCell::new(None),
    };
    // A pathless project has never been saved and stays dirty; the hash is
    // namespace-invariant, so capturing it before runtime namespacing is fine.
    if project.path.is_some() {
        project.mark_saved();
    }
    Ok(project)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn open_imported_project(source_name: String, mut project: ProjectFile) -> Result<OpenProject> {
    validate(&mut project)?;
    let mut project = OpenProject {
        #[cfg(target_arch = "wasm32")]
        id: uuid::Uuid::new_v4(),
        runtime_id: 0,
        path: None,
        persistence: ProjectPersistence::ImportedFile { source_name },
        project,
        lossy_save_warnings: Vec::new(),
        lossy_save_confirmed: false,
        read_only: None,
        content: ProjectContentState::default(),
        saved_content_hash: None,
        saved_layer_hashes: None,
        savepoint_revision: 0,
        content_hash_cache: RefCell::new(HashMap::new()),
        dirty_cache: RefCell::new(None),
        layer_dirty_cache: RefCell::new(None),
    };
    project.mark_saved();
    Ok(project)
}
