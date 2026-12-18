//! Floating dialogs and viewport-docked tool panels.
//!
//! Dialogs are grouped by workflow while their draw functions remain
//! re-exported here to keep existing call sites concise.

use crate::model::{Axis, ObjectId};

pub(crate) mod about;
pub(crate) mod alerts;
pub(crate) mod charging;
pub(crate) mod confirmations;
pub(crate) mod drill_hole;
pub(crate) mod drill_pattern;
pub(crate) mod editing;
pub(crate) mod files;
pub(crate) mod import_export;
pub(crate) mod npv_schedule;
pub(crate) mod npv_schedule_results;
pub(crate) mod object_edit;
pub(crate) mod optimization;
pub(crate) mod optimization_results;
pub(crate) mod pit_design;
pub(crate) mod point_cloud;
pub(crate) mod polygon_boolean;
pub(crate) mod products;
pub(crate) mod reference_points;
pub(crate) mod reference_surface;
pub(crate) mod reserve_fields;
pub(crate) mod schedule;
pub(crate) mod selection_pick;
pub(crate) mod sequence_editor;
pub(crate) mod solids;
pub(crate) mod survey;
pub(crate) mod triangulation;
pub(crate) mod video_export;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MoveToAxisDialog {
    pub(crate) object_ids: Vec<ObjectId>,
    pub(crate) axis: Axis,
    pub(crate) value: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InsertPointAtElevationDialog {
    pub(crate) object_ids: Vec<ObjectId>,
    pub(crate) elevation: f64,
    /// Lowest and highest vertex Z across `object_ids`; nothing can be
    /// inserted outside that band, so the entry box is bounded to it.
    pub(crate) min_elevation: f64,
    pub(crate) max_elevation: f64,
}
