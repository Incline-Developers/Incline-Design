//! Eviction and restoration of project payloads. Metadata stays in the explorer;
//! the backing handle is the only owner of an evicted payload.

use std::sync::Arc;

use anyhow::{Context, Result};

use super::{
    OpenItem,
    formats::omf::{self, DeferredAsset, ProjectSnapshot},
    progress::Phase,
};
use crate::i18n::tr;

#[derive(Clone, Debug, Default)]
pub(crate) struct AssetSummary {
    pub(crate) primary_count: usize,
    pub(crate) secondary_count: usize,
}

impl OpenItem {
    pub(crate) fn state(&self) -> &super::project::ProjectItemState {
        match self {
            Self::Triangulation(item) => &item.state,
            Self::BlockModel(item) => &item.state,
            Self::DrillHole(item) => &item.state,
            Self::PointCloud(item) => &item.state,
            Self::Raster(item) => &item.state,
            Self::PrismoidGrid(item) => &item.state,
        }
    }

    pub(crate) fn state_mut(&mut self) -> &mut super::project::ProjectItemState {
        match self {
            Self::Triangulation(item) => &mut item.state,
            Self::BlockModel(item) => &mut item.state,
            Self::DrillHole(item) => &mut item.state,
            Self::PointCloud(item) => &mut item.state,
            Self::Raster(item) => &mut item.state,
            Self::PrismoidGrid(item) => &mut item.state,
        }
    }

    pub(crate) fn evict(mut self, progress: &Phase) -> Result<Self> {
        // A prismoid grid is a few arrays: it stays in memory, never deferred.
        if self.state().deferred.is_some() || matches!(self, Self::PrismoidGrid(_)) {
            return Ok(self);
        }
        // Read back for a moment and not changed since: what it was read from
        // still holds it. Writing a model out again costs far more than reading it.
        if let Some((asset, identity)) = self.state_mut().restored_from.take()
            && identity.same(&self.resident_identity())
        {
            self.state_mut().deferred = Some(asset);
            self.release_payload();
            return Ok(self);
        }
        let mut snapshot = ProjectSnapshot::default();
        match &self {
            Self::Triangulation(item) => snapshot.triangulations.push((**item).clone()),
            Self::BlockModel(item) => snapshot.block_models.push((**item).clone()),
            Self::DrillHole(item) => snapshot.drill_holes.push((**item).clone()),
            Self::PointCloud(item) => snapshot.point_clouds.push((**item).clone()),
            Self::Raster(item) => snapshot.rasters.push((**item).clone()),
            Self::PrismoidGrid(_) => unreachable!("returned above"),
        }
        let backing = omf::to_backing(snapshot, omf::Compression::Scratch, progress)?;
        self.state_mut().deferred = Some(DeferredAsset::new(backing, vec![0]));
        self.release_payload();
        Ok(self)
    }

    /// The payload allocations this item holds, of whatever kind.
    fn resident_identity(&self) -> omf::PayloadIdentity {
        match self {
            Self::Triangulation(item) => omf::PayloadIdentity::triangulation(item),
            Self::BlockModel(item) => omf::PayloadIdentity::block_model(item),
            Self::DrillHole(item) => omf::PayloadIdentity::drill_holes(item),
            Self::PointCloud(item) => omf::PayloadIdentity::point_cloud(item),
            Self::Raster(item) => omf::PayloadIdentity::raster(item),
            Self::PrismoidGrid(_) => unreachable!("a prismoid grid is never deferred"),
        }
    }

    /// The payload allocations a [`omf::PayloadSource`] tracks, for the kinds
    /// a save can copy.
    fn payload_identity(&self) -> Option<omf::PayloadIdentity> {
        match self {
            Self::Triangulation(item) => Some(omf::PayloadIdentity::triangulation(item)),
            Self::DrillHole(item) => Some(omf::PayloadIdentity::drill_holes(item)),
            Self::PointCloud(item) => Some(omf::PayloadIdentity::point_cloud(item)),
            Self::Raster(item) => Some(omf::PayloadIdentity::raster(item)),
            Self::BlockModel(_) | Self::PrismoidGrid(_) => None,
        }
    }

    pub(crate) fn release_payload(&mut self) {
        // Decided before the payload goes: once it has, nothing can tell
        // whether it was still the one read from the source archive.
        let payload_source = self
            .state_mut()
            .payload_source
            .take()
            .zip(self.payload_identity())
            .and_then(|(source, current)| source.released(&current));
        self.state_mut().payload_source = payload_source;
        let summary = match self {
            Self::Triangulation(item) => {
                let summary = AssetSummary {
                    primary_count: item.mesh.vertex_count(),
                    secondary_count: item.mesh.face_count(),
                };
                item.mesh = Arc::new(super::formats::mesh_data::Triangulation::empty());
                item.spatial = Arc::new(super::spatial::TriangleBvh::build(&item.mesh));
                item.edges = Arc::default();
                item.surface_face_order = Arc::new(Vec::new());
                summary
            }
            Self::BlockModel(item) => {
                let summary = AssetSummary {
                    primary_count: item.renderable_block_indices.len(),
                    secondary_count: item.model.metadata.variables.len(),
                };
                item.model.release_values();
                item.blocks = Arc::new(super::block_model::BlockBoundsSource::Explicit(Default::default()));
                item.renderable_block_indices = Arc::new(super::block_model::RenderableBlockIndices::All(0));
                item.active_values_cache = Default::default();
                summary
            }
            Self::DrillHole(item) => {
                let summary = AssetSummary {
                    primary_count: item.dataset.holes.len(),
                    secondary_count: item.dataset.fields.len(),
                };
                item.dataset = Arc::new(super::drill_hole::DrillHoleDataset::new(Vec::new()));
                summary
            }
            Self::PointCloud(item) => {
                let summary = AssetSummary {
                    primary_count: item.points.len(),
                    secondary_count: 0,
                };
                item.points = Arc::new(Vec::new());
                item.colors = None;
                item.classifications = None;
                item.prepared = Arc::new(super::point_cloud::prepare_for_render(&[], None, None, item.bounds));
                summary
            }
            Self::Raster(item) => {
                item.full_rgba = Arc::new(Vec::new());
                item.rgba = Arc::new(Vec::new());
                AssetSummary::default()
            }
            Self::PrismoidGrid(_) => unreachable!("only evict releases, and not a prismoid grid"),
        };
        self.state_mut().summary = Some(summary);
    }

    /// Restore only payload fields; edits to the unloaded row's name/style/ID
    /// remain authoritative, even when they differ from the backing archive.
    pub(crate) fn materialize(mut self) -> Result<Self> {
        let Some(deferred) = self.state().deferred.clone() else {
            return Ok(self);
        };
        let mut bundle = deferred.read()?;
        match &mut self {
            Self::Triangulation(item) => {
                let data = bundle.triangulations.pop().with_context(|| tr!("err-store-backing-no-triangulation"))?.loaded;
                item.mesh = data.mesh;
                item.spatial = data.spatial;
                item.edges = data.edges.into();
                item.surface_face_order = data.surface_face_order;
            }
            Self::BlockModel(item) => {
                let imported = bundle.block_models.pop().with_context(|| tr!("err-store-backing-no-block-model"))?;
                let data = imported.loaded;
                item.model.restore_payload(data.model);
                item.blocks = data.blocks;
                item.renderable_block_indices = data.renderable_block_indices;
                item.uniform_grid = data.uniform_grid;
                item.opaque_surface_blocks = data.opaque_surface_blocks;
                item.world_bounds = data.world_bounds;
                for (name, transfer) in imported.color_transfers {
                    item.color_transfers.entry(name).or_insert(transfer);
                }
                item.active_values_cache =
                    super::block_model::OpenBlockModel::prepare_active_values_cache(&item.model, &item.renderable_block_indices, item.active_color_variable.as_deref());
            }
            Self::DrillHole(item) => {
                item.dataset = bundle.drill_holes.pop().with_context(|| tr!("err-store-backing-no-drillholes"))?.loaded.dataset;
            }
            Self::PointCloud(item) => {
                let data = bundle.point_clouds.pop().with_context(|| tr!("err-store-backing-no-point-cloud"))?.loaded;
                item.points = data.points;
                item.colors = data.colors;
                item.classifications = data.classifications;
                item.prepared = data.prepared;
                item.bounds = data.bounds;
            }
            Self::Raster(item) => {
                let data = bundle.rasters.pop().with_context(|| tr!("err-store-backing-no-raster"))?.loaded;
                item.full_rgba = data.full_rgba;
                item.rgba = data.rgba;
                item.source_size = data.source_size;
                item.preview_size = data.preview_size;
                item.world_to_uv = data.world_to_uv;
                item.projection = data.projection;
            }
            Self::PrismoidGrid(_) => unreachable!("a prismoid grid is never deferred"),
        }
        self.state_mut().deferred = None;
        self.state_mut().summary = None;
        let identity = self.resident_identity();
        self.state_mut().restored_from = Some((deferred, identity));
        let payload_source = self
            .state_mut()
            .payload_source
            .take()
            .zip(self.payload_identity())
            .and_then(|(source, current)| source.restored(current));
        self.state_mut().payload_source = payload_source;
        Ok(self)
    }
}
