//! A pit design object: what it holds survives saving, it says truly whether
//! its benches still match it, and it moves and explodes whole.

use glam::{DVec2, DVec3};

use super::{
    Base, DesignString, StringKind, design,
    object::{Derived, Outcome, PitObject, inputs_key},
    settings::{PitDesignSettings, StopMode},
};
use crate::model::{
    LayerId, Object, ObjectColor, ObjectId, PolyVertex,
    triangulation::{GeometryVersion, TriangulationId},
};

fn square(level: f64) -> Vec<PolyVertex> {
    [(0.0, 0.0), (300.0, 0.0), (300.0, 200.0), (0.0, 200.0)]
        .into_iter()
        .map(|(x, y)| PolyVertex::straight(DVec3::new(x, y, level)))
        .collect()
}

fn settings() -> PitDesignSettings {
    PitDesignSettings {
        benches: 3,
        ramps: vec![super::settings::RampSettings {
            start: Some(DVec2::new(300.0, 100.0)),
            ..Default::default()
        }],
        ..PitDesignSettings::default()
    }
}

/// A pit design object on `verts`, its design worked out.
fn pit_object(verts: Vec<PolyVertex>, settings: PitDesignSettings) -> Object {
    let mut pit = PitObject::new("North pit".to_owned(), settings.clone());
    let points: Vec<DVec3> = verts.iter().map(|vertex| vertex.pos).collect();
    let base = Base::from_points(&points).expect("a closed string");
    let spec = settings.spec(points[0].truncate());
    let worked = design(&base, &spec, None, &|| false).expect("a design");
    pit.derived = Some(Derived {
        inputs: inputs_key(&verts, &settings),
        ground: None,
        outcome: Outcome::Design(Box::new(worked)),
    });
    Object::PitDesign {
        id: ObjectId(7),
        layer: LayerId(1),
        verts,
        color: ObjectColor::ByLayer,
        line_weight: 1.0,
        pit: Box::new(pit),
    }
}

fn parts(object: &Object) -> (&[PolyVertex], &PitObject) {
    match object {
        Object::PitDesign { verts, pit, .. } => (verts, pit),
        _ => panic!("not a pit design"),
    }
}

#[test]
fn saves_and_reads_back_whole() {
    use super::evaluation::{BenchFigures, CategoryFigures, Evaluation, FieldValue, Figures, GroupFigures, Measured};
    let mut object = pit_object(square(100.0), settings());
    if let Object::PitDesign { pit, .. } = &mut object {
        pit.settings.face_angle = 75.0;
        pit.settings.evaluation.block_model = Some(crate::model::block_model::BlockModelId(3));
        let measured = Measured {
            covered: 900.0,
            values: vec![FieldValue {
                field: crate::model::ReserveFieldId(1),
                value: Some(2.5),
                missing: 4,
            }],
            categories: vec![CategoryFigures {
                field: crate::model::ReserveFieldId(2),
                groups: vec![GroupFigures {
                    name: "Oxide".to_owned(),
                    covered: 900.0,
                    values: vec![FieldValue {
                        field: crate::model::ReserveFieldId(1),
                        value: None,
                        missing: 0,
                    }],
                }],
            }],
        };
        let figures = Figures {
            volume: 1000.0,
            measured: Some(measured),
        };
        pit.evaluation = Some(Evaluation {
            key: 42,
            problem: None,
            total: figures.clone(),
            benches: vec![BenchFigures {
                base: 100.0,
                top: 115.0,
                figures: figures.clone(),
            }],
            shell: Some(super::evaluation::ShellFigures {
                gained: figures.clone(),
                left: figures,
                problem: None,
            }),
            rehab: Some(super::evaluation::RehabFigures {
                top: 130.0,
                volume: 1000.0,
                cut: 10.0,
                fill: 10.0,
                footprint: [100.0, 140.0],
                ..Default::default()
            }),
            daylight: vec![DesignString {
                kind: StringKind::Daylight,
                points: vec![DVec3::new(0.0, 0.0, 120.0), DVec3::new(10.0, 0.0, 121.0)],
                closed: false,
            }],
            design: 9,
        });
    }
    let json = serde_json::to_string(&object).expect("an object serialises");
    let read: Object = serde_json::from_str(&json).expect("and reads back");
    assert_eq!(read, object);
    // Settings missing from a file read as their defaults; unknown ones are refused.
    let partial: PitDesignSettings = serde_json::from_str(r#"{"bench_height": 10.0}"#).expect("partial settings read");
    assert_eq!(partial.bench_height, 10.0);
    assert_eq!(partial.face_angle, PitDesignSettings::default().face_angle);
    assert!(serde_json::from_str::<PitDesignSettings>(r#"{"bench_hieght": 10.0}"#).is_err());
}

#[test]
fn says_when_its_benches_are_stale() {
    let object = pit_object(square(100.0), settings());
    let (verts, pit) = parts(&object);
    assert!(pit.is_fresh(verts, None));
    let mut moved_vertex = verts.to_vec();
    moved_vertex[1].pos.x += 5.0;
    assert!(!pit.is_fresh(&moved_vertex, None), "an edited string makes the design stale");
    let mut changed = pit.clone();
    changed.settings.bench_height = 10.0;
    assert!(!changed.is_fresh(verts, None), "so does a changed setting");
    // What it is measured against is no part of what it is designed from.
    let mut measured = pit.clone();
    measured.settings.evaluation.block_model = Some(crate::model::block_model::BlockModelId(2));
    measured.settings.evaluation.shell = Some(TriangulationId(5));
    assert!(measured.is_fresh(verts, None), "choosing a block model leaves the design current");

    // Against ground, the ground's version counts too; without, it does not.
    assert!(pit.is_fresh(verts, Some(GeometryVersion::mint())));
    let mut daylit = pit.clone();
    {
        let settings = &mut daylit.settings;
        settings.stop = StopMode::Daylight;
        settings.topography = Some(TriangulationId(4));
    }
    let ground = GeometryVersion::mint();
    daylit.derived = Some(Derived {
        inputs: inputs_key(verts, &daylit.settings()),
        ground: Some(ground),
        outcome: Outcome::NotClosed,
    });
    assert!(daylit.is_fresh(verts, Some(ground)));
    assert!(!daylit.is_fresh(verts, Some(GeometryVersion::mint())), "the ground edited since");
}

#[test]
fn moves_whole() {
    let mut object = pit_object(square(100.0), settings());
    let before = object.clone();
    let delta = DVec3::new(50.0, -20.0, 5.0);
    object.translate(delta);
    let (verts, pit) = parts(&object);
    assert!(pit.is_fresh(verts, None), "a design that does not daylight moves with its string, still current");
    assert_eq!(pit.settings().ramps[0].start, Some(DVec2::new(350.0, 80.0)), "its ramp start moves with it");
    let moved = pit.design().expect("a design");
    let original = parts(&before).1.design().expect("a design");
    assert_eq!(moved.strings[1].points[0], original.strings[1].points[0] + delta);
    assert_eq!(moved.final_elevation(), original.final_elevation() + delta.z);
}

#[test]
fn draws_and_explodes_as_its_strings() {
    let object = pit_object(square(100.0), settings());
    let (verts, pit) = parts(&object);
    let design = pit.design().expect("a design");
    // Its own string stands for the design's first ring.
    assert!(object.pit_strings().eq(&design.strings[1..]));
    let polylines = object.pit_polylines();
    // And after its strings, its road's outline, closed.
    assert_eq!(polylines.len(), design.strings.len() + 1);
    assert!(matches!(polylines.last(), Some(Object::Polyline { closed: true, .. })));
    match &polylines[0] {
        Object::Polyline { verts: first, closed, .. } => {
            assert_eq!(first.as_slice(), verts, "the string comes first, as it was");
            assert!(closed);
        }
        _ => panic!("a polyline"),
    }
    let ramp = design.strings.iter().position(|string: &DesignString| string.kind == StringKind::RampEdge).expect("a ramp");
    match &polylines[ramp] {
        Object::Polyline { color, closed, .. } => {
            assert_eq!(*color, ObjectColor::Fixed(StringKind::RampEdge.colour()));
            assert!(!closed);
        }
        _ => panic!("a polyline"),
    }
    assert!(polylines.iter().all(|polyline| polyline.id() == object.id() && polyline.layer() == object.layer()));

    // Its daylight line draws with the design it was traced for, and only
    // that one.
    let line = DesignString {
        kind: StringKind::Daylight,
        points: vec![DVec3::new(0.0, 0.0, 120.0), DVec3::new(10.0, 0.0, 121.0)],
        closed: false,
    };
    let mut measured = object.clone();
    if let Object::PitDesign { pit, .. } = &mut measured {
        pit.evaluation = Some(super::evaluation::Evaluation {
            daylight: vec![line.clone()],
            design: pit.derived.as_ref().map_or(0, |derived| derived.inputs),
            ..super::evaluation::Evaluation::failed(1, String::new())
        });
    }
    assert_eq!(measured.pit_strings().last(), Some(&line));
    if let Object::PitDesign { pit, .. } = &mut measured
        && let Some(derived) = pit.derived.as_mut()
    {
        derived.inputs ^= 1;
    }
    assert_ne!(measured.pit_strings().last(), Some(&line), "not with a design changed since");
}

#[test]
fn rounds_corners_into_arcs() {
    use super::object::{base_points, rounded_corners};
    let square: Vec<DVec3> = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)]
        .into_iter()
        .map(|(x, y)| DVec3::new(x, y, 50.0))
        .collect();
    let area = |points: &[DVec3]| {
        (0..points.len())
            .map(|i| points[i].truncate().perp_dot(points[(i + 1) % points.len()].truncate()))
            .sum::<f64>()
            * 0.5
    };
    for (points, sign) in [(square.clone(), 1.0), (square.iter().rev().copied().collect::<Vec<_>>(), -1.0)] {
        let verts = rounded_corners(&points, 10.0);
        assert_eq!(verts.len(), 8, "each corner becomes the two ends of its arc");
        // Exact arcs, followed finely: the square less four corners' worth of
        // a radius-10 square that is not quarter circle.
        let fine = crate::model::geometry::tessellate_polyline_bulges(&verts, true);
        let expected = 100.0 * 100.0 - (4.0 - std::f64::consts::PI) * 100.0;
        assert!(
            (area(&fine) * sign - expected).abs() < 1.0,
            "the arcs bulge outward, as a rounded corner does: {} vs {expected}",
            area(&fine) * sign
        );
        // The engine's points follow the same arcs, coarser.
        let coarse = base_points(&verts);
        assert!(coarse.len() < fine.len() / 4);
        assert!((area(&coarse) * sign - expected).abs() < 15.0);
        assert!(coarse.iter().all(|point| point.z == 50.0));
    }
    // A corner tighter than its edges allow is rounded as far as they do.
    let thin: Vec<DVec3> = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)].into_iter().map(|(x, y)| DVec3::new(x, y, 0.0)).collect();
    let verts = rounded_corners(&thin, 100.0);
    assert!(verts.iter().all(|vertex| vertex.pos.is_finite() && vertex.bulge.is_finite()));
}

#[test]
fn settles_once_designed_needing_no_topography_after() {
    let object = pit_object(square(100.0), settings());
    let (verts, pit) = parts(&object);
    // Not daylit, it has nothing to let go of.
    assert!(pit.settled(verts).is_none());

    let mut daylit = pit.clone();
    daylit.settings.stop = StopMode::Daylight;
    daylit.settings.topography = Some(TriangulationId(4));
    daylit.settings.evaluation.block_model = Some(crate::model::block_model::BlockModelId(2));
    daylit.settings.evaluation.shell = Some(TriangulationId(5));
    let before = inputs_key(verts, &daylit.settings);
    let reached = daylit.design().expect("a design").benches;
    if let Some(derived) = &mut daylit.derived {
        derived.inputs = before;
        derived.ground = Some(GeometryVersion::mint());
    }
    let mut measured = super::evaluation::Evaluation::failed(1, "measured".to_owned());
    measured.design = before;
    daylit.evaluation = Some(measured);

    // Stale, a daylit design has no count to keep yet.
    let mut moved = verts.to_vec();
    moved[1].pos.x += 5.0;
    assert!(daylit.settled(&moved).is_none());

    let settled = daylit.settled(verts).expect("designed, it settles");
    assert_eq!(settled.settings.topography, None);
    assert_eq!(
        (settled.settings.evaluation.block_model, settled.settings.evaluation.shell),
        (None, None),
        "nor what it was measured against"
    );
    assert_eq!(settled.settings.stop, StopMode::Benches);
    assert_eq!(settled.settings.benches, reached, "it keeps the count it daylit at");
    // The design and its measure stand as they were, current under the
    // settled settings, with no ground to be current against.
    assert_eq!(settled.design(), daylit.design());
    assert!(settled.is_fresh(verts, None));
    assert!(settled.is_fresh(verts, Some(GeometryVersion::mint())), "ground changing changes nothing now");
    assert_eq!(settled.evaluation.as_ref().map(|evaluation| evaluation.design), Some(inputs_key(verts, &settled.settings)));
    assert!(settled.settled(verts).is_none(), "settled once");
}
