//! A pit design's ramps are always roads in the haul network: each road
//! made from one says whose it is, and the network is kept in step with the
//! designs, whatever changed them.

use crate::{
    app::App,
    i18n::tr,
    model::{
        Object,
        haulage::RoadId,
        pit_design::{Design, StringKind},
    },
};

/// A design's ramps as the roads they make: each its centreline, named
/// after the design, in pieces from bench to bench. Dig blocks join the
/// network at its nodes, so a ramp left whole, with nodes only at its foot
/// and its exit, would leave every bench between them off the road: each
/// piece ends where the ramp reaches a bench's RL, and the pieces meet
/// there at a node of the bench's own.
fn pit_road_strings(name: &str, design: &Design) -> Vec<(String, Vec<glam::DVec3>)> {
    let centrelines: Vec<&[glam::DVec3]> = design
        .strings
        .iter()
        .filter(|string| string.kind == StringKind::RampCentreline)
        .map(|string| string.points.as_slice())
        .collect();
    let several = centrelines.len() > 1;
    centrelines
        .iter()
        .enumerate()
        .flat_map(|(index, points)| {
            let name = if several {
                tr!("pit-design-haul-road-numbered", design = name.to_owned(), number = (index + 1).to_string())
            } else {
                tr!("pit-design-haul-road", design = name.to_owned())
            };
            split_at_levels(points, &design.levels).into_iter().map(move |piece| (name.clone(), piece))
        })
        .collect()
}

/// How near an RL a point must be to count as on it.
const LEVEL_TOLERANCE: f64 = 1e-6;

/// `points`, a ramp's centreline, cut where it first reaches each of
/// `levels` strictly between its ends: the pieces, in order, each starting
/// where the last ended. Where it runs level along an RL, as on a berm, the
/// cut is where it arrives there.
fn split_at_levels(points: &[glam::DVec3], levels: &[f64]) -> Vec<Vec<glam::DVec3>> {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return vec![points.to_vec()];
    };
    let (low, high) = (first.z.min(last.z), first.z.max(last.z));
    // Each cut as the segment it falls in, how far along it, and the point.
    let mut cuts: Vec<(usize, f64, glam::DVec3)> = Vec::new();
    for &level in levels.iter().filter(|level| **level > low + LEVEL_TOLERANCE && **level < high - LEVEL_TOLERANCE) {
        let found = points.windows(2).enumerate().find_map(|(segment, pair)| {
            let (a, b) = (pair[0].z - level, pair[1].z - level);
            if a.abs() <= LEVEL_TOLERANCE {
                return Some((segment, 0.0, pair[0]));
            }
            if a * b > 0.0 {
                return None;
            }
            let along = (a / (a - b)).clamp(0.0, 1.0);
            Some((segment, along, pair[0].lerp(pair[1], along)))
        });
        cuts.extend(found);
    }
    cuts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    cuts.dedup_by(|a, b| a.2.distance(b.2) < LEVEL_TOLERANCE);
    let mut pieces = Vec::with_capacity(cuts.len() + 1);
    let mut piece = vec![*first];
    let mut next = 1;
    for (segment, _, point) in cuts {
        piece.extend_from_slice(&points[next..=segment]);
        if piece.last().is_none_or(|end| end.distance(point) > LEVEL_TOLERANCE) {
            piece.push(point);
        }
        next = segment + 1;
        if piece.len() >= 2 {
            pieces.push(std::mem::replace(&mut piece, vec![point]));
        } else {
            piece = vec![point];
        }
    }
    piece.extend_from_slice(&points[next..]);
    if piece.len() >= 2 {
        pieces.push(piece);
    }
    pieces
}

/// What a design's roads are made from, to tell when they are out of step.
fn road_strings_key(strings: &[(String, Vec<glam::DVec3>)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (name, points) in strings {
        name.hash(&mut hasher);
        for point in points {
            point.to_array().map(f64::to_bits).hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl App<'_> {
    /// Bring the haul network into step with the project's pit designs:
    /// each current design's ramps roads along their centrelines, joined to
    /// the network where they come within its join tolerance, made again
    /// where the design has changed; and the roads of a design no longer
    /// there gone. Not an undo step: like a design worked out, it follows
    /// from the designs, whichever step put them as they are.
    pub(crate) fn keep_pit_roads(&mut self) {
        let Some(document) = self.workspace.active_document() else {
            return;
        };
        let mut network = document.haulage().clone();
        let before = network.clone();
        let designs: std::collections::HashMap<u64, &Object> = document
            .objects()
            .iter()
            .filter(|object| matches!(object, Object::PitDesign { .. }))
            .map(|object| (object.id().0, object))
            .collect();
        // Roads of designs gone, or no longer designs.
        let orphans: Vec<RoadId> = network
            .roads
            .iter()
            .filter(|road| road.pit.is_some_and(|pit| !designs.contains_key(&pit.design)))
            .map(|road| road.id)
            .collect();
        for road in orphans {
            network.delete_road(road);
        }
        for (&design, object) in &designs {
            let Object::PitDesign { verts, pit, .. } = object else {
                continue;
            };
            // A design out of date keeps its roads until it is worked out.
            let ground = self.pit_ground_version(&pit.settings());
            let Some(worked) = pit.design().filter(|_| pit.is_fresh(verts.as_slice(), ground)) else {
                continue;
            };
            let strings = pit_road_strings(&pit.name, worked);
            let from = road_strings_key(&strings);
            let owned: Vec<RoadId> = network
                .roads
                .iter()
                .filter(|road| road.pit.is_some_and(|pit| pit.design == design))
                .map(|road| road.id)
                .collect();
            let current = network
                .roads
                .iter()
                .filter(|road| road.pit.is_some_and(|pit| pit.design == design))
                .all(|road| road.pit.is_some_and(|pit| pit.from == from));
            if current && (owned.is_empty() == strings.is_empty()) {
                continue;
            }
            for road in owned {
                network.delete_road(road);
            }
            let existing: std::collections::HashSet<RoadId> = network.roads.iter().map(|road| road.id).collect();
            if network.convert(&strings).is_err() {
                continue;
            }
            for road in network.roads.iter_mut().filter(|road| !existing.contains(&road.id)) {
                road.pit = Some(crate::model::haulage::PitRoad { design, from });
            }
        }
        if network == before || network.validate().is_err() {
            return;
        }
        if let Some(document) = self.workspace.active_document_mut() {
            document.set_haulage(network);
        }
        self.editor.haul_route = None;
        self.refresh_haulage_view();
    }
}

#[cfg(test)]
mod tests {
    use glam::DVec3;

    use super::split_at_levels;

    #[test]
    fn a_ramp_is_cut_at_every_bench_it_passes() {
        // Climbing 10 m a bench at 10 %, with a level run on each berm.
        let mut points = Vec::new();
        for bench in 0..3 {
            let base = f64::from(bench) * 10.0;
            let x = f64::from(bench) * 120.0;
            points.push(DVec3::new(x, 0.0, base));
            points.push(DVec3::new(x + 20.0, 0.0, base));
            points.push(DVec3::new(x + 120.0, 0.0, base + 10.0));
        }
        let pieces = split_at_levels(&points, &[0.0, 10.0, 20.0, 30.0]);
        assert_eq!(pieces.len(), 3);
        // Each piece meets the next where the ramp arrives on the bench.
        assert_eq!(pieces[0].last(), Some(&DVec3::new(120.0, 0.0, 10.0)));
        assert_eq!(pieces[1].first(), Some(&DVec3::new(120.0, 0.0, 10.0)));
        assert_eq!(pieces[1].last(), Some(&DVec3::new(240.0, 0.0, 20.0)));
        assert_eq!(pieces[2].last(), points.last());
        // Nothing of the centreline is lost or added between the cuts.
        let length = |line: &[DVec3]| line.windows(2).map(|pair| pair[0].distance(pair[1])).sum::<f64>();
        let total: f64 = pieces.iter().map(|piece| length(piece)).sum();
        assert!((total - length(&points)).abs() < 1e-9);
    }

    #[test]
    fn a_cut_between_vertices_falls_on_the_rl() {
        let points = [DVec3::new(0.0, 0.0, 0.0), DVec3::new(100.0, 0.0, 10.0), DVec3::new(200.0, 0.0, 20.0)];
        let pieces = split_at_levels(&points, &[0.0, 5.0, 20.0]);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].last(), Some(&DVec3::new(50.0, 0.0, 5.0)));
        assert_eq!(pieces[1], vec![DVec3::new(50.0, 0.0, 5.0), DVec3::new(100.0, 0.0, 10.0), DVec3::new(200.0, 0.0, 20.0)]);
    }

    #[test]
    fn a_ramp_with_no_bench_between_its_ends_stays_whole() {
        let points = [DVec3::new(0.0, 0.0, 0.0), DVec3::new(100.0, 0.0, 10.0)];
        assert_eq!(split_at_levels(&points, &[0.0, 10.0]), vec![points.to_vec()]);
    }
}
