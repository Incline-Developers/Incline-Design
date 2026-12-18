//! Boolean operations held to what a sound result is: the right area, one
//! closed string per piece of ground with its holes keyholed in, no edge
//! crossing another, and every point at an RL one of the inputs gives it.
//! The plain cases come first, then the ones built to break it: shapes that
//! share edges or only touch, copies of one shape, slivers thinner than the
//! weld, strings drawn backwards or crossing themselves, mine-grid
//! coordinates, and seeded random shapes checked against rules any union
//! must keep.

use glam::{DVec2, DVec3};

use super::{BooleanOp, BooleanResult, HeightRule, combine, flat_rl, operate};
use crate::model::{
    arrangement,
    kernel::{self, PolyContainment, SegSeg},
};

/// A flat string through `points` at RL `z`.
fn flat(points: &[(f64, f64)], z: f64) -> Vec<DVec3> {
    points.iter().map(|&(x, y)| DVec3::new(x, y, z)).collect()
}

fn square(x: f64, y: f64, size: f64) -> Vec<DVec3> {
    flat(&[(x, y), (x + size, y), (x + size, y + size), (x, y + size)], 0.0)
}

fn union(strings: &[Vec<DVec3>]) -> BooleanResult {
    combine(BooleanOp::Union, strings, &[], HeightRule::Highest)
}

fn plan(string: &[DVec3]) -> Vec<DVec2> {
    string.iter().map(|point| point.truncate()).collect()
}

/// The area of a string, as the app reads it: the shoelace over its points,
/// keyhole bridge and all.
fn area(string: &[DVec3]) -> f64 {
    arrangement::signed_area(&plan(string))
}

fn total_area(result: &BooleanResult) -> f64 {
    result.strings.iter().map(|string| area(string)).sum()
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    assert!((actual - expected).abs() <= 1e-6 * expected.abs().max(1.0), "{what}: {actual} != {expected}");
}

/// No edge of a result string crosses another of any result string. Edges
/// that meet at a shared point, or lie along each other (the two sides of a
/// keyhole bridge), are allowed; edges whose interiors cross are not.
fn assert_no_crossings(result: &BooleanResult) {
    let mut edges = Vec::new();
    for string in &result.strings {
        let points = plan(string);
        for index in 0..points.len() {
            edges.push((points[index], points[(index + 1) % points.len()]));
        }
    }
    for (i, &(a, b)) in edges.iter().enumerate() {
        for &(c, d) in &edges[i + 1..] {
            // Edges that share an end meet there and nowhere else; near
            // enough in line, the kernel's straddle test cannot tell.
            if a == c || a == d || b == c || b == d {
                continue;
            }
            if let SegSeg::Crossing { point, .. } = kernel::segment_segment(a, b, c, d) {
                panic!("edges {a}->{b} and {c}->{d} cross at {point}");
            }
        }
    }
}

/// Every string runs anticlockwise, so its area counts as ground.
fn assert_anticlockwise(result: &BooleanResult) {
    for string in &result.strings {
        assert!(area(string) > 0.0, "a result string runs clockwise: {string:?}");
    }
}

fn inside_any(strings: &[Vec<DVec3>], point: DVec2) -> Option<bool> {
    let mut inside = false;
    for string in strings {
        match kernel::point_in_polyline(point, plan(string)) {
            PolyContainment::OnBoundary => return None,
            PolyContainment::Inside => inside = true,
            PolyContainment::Outside => {}
        }
    }
    Some(inside)
}

// Plain cases.

#[test]
fn union_of_overlapping_squares_is_one_string_with_their_combined_area() {
    let result = union(&[square(0.0, 0.0, 10.0), square(5.0, 5.0, 10.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.holes, 0);
    assert_close(total_area(&result), 175.0, "area");
    assert_eq!(result.strings[0].len(), 8, "the two crossing points join the six corners left outside");
    assert_no_crossings(&result);
    assert_anticlockwise(&result);
}

#[test]
fn union_of_separate_squares_keeps_them_separate() {
    let result = union(&[square(0.0, 0.0, 10.0), square(20.0, 0.0, 10.0)]);
    assert_eq!(result.strings.len(), 2);
    assert_close(total_area(&result), 200.0, "area");
}

#[test]
fn union_of_one_string_is_that_string() {
    let shape = flat(&[(0.0, 0.0), (10.0, 0.0), (10.0, 4.0), (4.0, 4.0), (4.0, 10.0), (0.0, 10.0)], 5.0);
    let result = union(std::slice::from_ref(&shape));
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.strings[0].len(), shape.len(), "no point is added or lost");
    assert_close(total_area(&result), area(&shape), "area");
}

#[test]
fn union_of_a_string_inside_another_is_the_outer_one() {
    let result = union(&[square(0.0, 0.0, 10.0), square(2.0, 2.0, 3.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.holes, 0);
    assert_close(total_area(&result), 100.0, "area");
}

#[test]
fn union_that_encloses_ground_keyholes_the_hole_into_one_string() {
    // A U and a bar across its mouth leave a closed courtyard.
    let u = flat(
        &[(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (20.0, 30.0), (20.0, 10.0), (10.0, 10.0), (10.0, 30.0), (0.0, 30.0)],
        0.0,
    );
    let bar = flat(&[(0.0, 25.0), (30.0, 25.0), (30.0, 35.0), (0.0, 35.0)], 0.0);
    let result = union(&[u, bar]);
    assert_eq!(result.strings.len(), 1, "the hole joins its outer ring");
    assert_eq!(result.holes, 1);
    // 30 x 35 outside, less the 10 x 15 courtyard.
    assert_close(total_area(&result), 30.0 * 35.0 - 10.0 * 15.0, "area with the hole taken out");
    assert_no_crossings(&result);
    assert!(inside_any(&result.strings, DVec2::new(15.0, 17.0)) == Some(false), "the courtyard is not ground");
    assert!(inside_any(&result.strings, DVec2::new(5.0, 5.0)) == Some(true));
}

#[test]
fn union_with_several_holes_keyholes_each_without_crossing() {
    // A frame of four bars around two courtyards split by a middle bar.
    let bars = vec![
        flat(&[(0.0, 0.0), (50.0, 0.0), (50.0, 5.0), (0.0, 5.0)], 0.0),
        flat(&[(0.0, 25.0), (50.0, 25.0), (50.0, 30.0), (0.0, 30.0)], 0.0),
        flat(&[(0.0, 0.0), (5.0, 0.0), (5.0, 30.0), (0.0, 30.0)], 0.0),
        flat(&[(45.0, 0.0), (50.0, 0.0), (50.0, 30.0), (45.0, 30.0)], 0.0),
        flat(&[(22.0, 0.0), (27.0, 0.0), (27.0, 30.0), (22.0, 30.0)], 0.0),
    ];
    let result = union(&bars);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.holes, 2);
    // Courtyards of 17 x 20 and 18 x 20.
    assert_close(total_area(&result), 50.0 * 30.0 - (17.0 + 18.0) * 20.0, "area");
    assert_no_crossings(&result);
}

// Heights.

#[test]
fn crossing_points_take_the_rl_along_the_graded_edge() {
    // A ramp rising 1 m per metre east, crossed by a flat square at RL 100.
    // Where the ramp's edges are cut, the new points sit on its grade.
    let ramp = vec![
        DVec3::new(0.0, 0.0, 0.0),
        DVec3::new(10.0, 0.0, 10.0),
        DVec3::new(10.0, 4.0, 10.0),
        DVec3::new(0.0, 4.0, 0.0),
    ];
    let square = flat(&[(4.0, -2.0), (6.0, -2.0), (6.0, 6.0), (4.0, 6.0)], 100.0);
    let result = combine(BooleanOp::Union, &[ramp], &[square], HeightRule::Lowest);
    let string = &result.strings[0];
    let at = |x: f64, y: f64| string.iter().find(|point| point.truncate().distance(DVec2::new(x, y)) < 1e-6).map(|point| point.z);
    assert_eq!(at(0.0, 0.0), Some(0.0), "the user's own points keep their RL");
    assert_eq!(at(4.0, -2.0), Some(100.0));
    // The crossing at (4, 0) is on both strings: the ramp says 4, the
    // square 100, and the rule asked for the lowest.
    assert_close(at(4.0, 0.0).expect("crossing point"), 4.0, "RL at the crossing");
    assert_close(at(6.0, 4.0).expect("crossing point"), 6.0, "RL at the crossing");
    assert_eq!(result.disputed_heights, 4);
}

#[test]
fn the_height_rule_settles_only_points_the_strings_disagree_on() {
    let low = square(0.0, 0.0, 10.0);
    let high: Vec<DVec3> = square(5.0, 5.0, 10.0).into_iter().map(|point| point + DVec3::Z * 20.0).collect();
    let rl_at_crossing = |rule| {
        let result = combine(BooleanOp::Union, &[low.clone(), high.clone()], &[], rule);
        let crossing = result.strings[0]
            .iter()
            .find(|point| point.truncate().distance(DVec2::new(10.0, 5.0)) < 1e-6)
            .expect("crossing point");
        (crossing.z, result.disputed_heights)
    };
    assert_eq!(rl_at_crossing(HeightRule::Highest), (20.0, 2));
    assert_eq!(rl_at_crossing(HeightRule::Lowest), (0.0, 2));
    assert_eq!(rl_at_crossing(HeightRule::Average), (10.0, 2));
    assert_eq!(rl_at_crossing(HeightRule::Set(55.5)), (55.5, 2));
}

#[test]
fn strings_that_agree_on_height_are_not_counted_as_disputed() {
    let result = union(&[square(0.0, 0.0, 10.0), square(5.0, 5.0, 10.0)]);
    assert_eq!(result.disputed_heights, 0);
}

// Adversarial cases.

#[test]
fn identical_strings_union_to_one_copy() {
    let result = union(&[square(0.0, 0.0, 10.0), square(0.0, 0.0, 10.0), square(0.0, 0.0, 10.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.strings[0].len(), 4);
    assert_close(total_area(&result), 100.0, "area");
}

#[test]
fn strings_sharing_an_edge_merge_and_the_seam_disappears() {
    let result = union(&[square(0.0, 0.0, 10.0), square(10.0, 0.0, 10.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.strings[0].len(), 4, "the seam's ends lie in line along the sides, so they go");
    assert_eq!(result.dropped_points, 2);
    assert_close(total_area(&result), 200.0, "area");
}

#[test]
fn a_users_point_that_bends_the_line_even_slightly_is_kept() {
    // The middle point of the top side sits 0.5 mm above the line between
    // its neighbours: over 100 m that is 0.025 m2 of ground, so it stays.
    let bent = flat(&[(0.0, 0.0), (100.0, 0.0), (100.0, 10.0), (50.0, 10.0005), (0.0, 10.0)], 0.0);
    let result = union(&[bent]);
    assert_eq!(result.strings[0].len(), 5);
    assert_eq!(result.dropped_points, 0);
}

#[test]
fn a_users_point_in_line_in_plan_but_changing_grade_is_kept() {
    let mut graded = flat(&[(0.0, 0.0), (100.0, 0.0), (100.0, 10.0), (50.0, 10.0), (0.0, 10.0)], 0.0);
    graded[3].z = 5.0;
    let result = union(&[graded]);
    assert_eq!(result.strings[0].len(), 5);
    assert_eq!(result.dropped_points, 0);
}

#[test]
fn a_users_point_in_line_on_the_flat_is_dropped_without_changing_the_area() {
    let straight = flat(&[(0.0, 0.0), (100.0, 0.0), (100.0, 10.0), (50.0, 10.0), (0.0, 10.0)], 0.0);
    let result = union(&[straight]);
    assert_eq!(result.strings[0].len(), 4);
    assert_eq!(result.dropped_points, 1);
    assert_close(total_area(&result), 1000.0, "area");
}

#[test]
fn strings_sharing_part_of_an_edge_merge() {
    let result = union(&[square(0.0, 0.0, 10.0), square(10.0, 3.0, 4.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_close(total_area(&result), 116.0, "area");
    assert_no_crossings(&result);
}

#[test]
fn strings_touching_only_at_a_corner_stay_two_strings() {
    let result = union(&[square(0.0, 0.0, 10.0), square(10.0, 10.0, 10.0)]);
    assert_eq!(result.strings.len(), 2);
    assert_close(total_area(&result), 200.0, "area");
    assert_anticlockwise(&result);
}

#[test]
fn a_hole_touching_its_outer_ring_at_one_point_still_joins_cleanly() {
    // The bar across the U's mouth ends exactly at the U's inner corner
    // line, so the courtyard's east side runs along the U.
    let u = flat(
        &[(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (20.0, 30.0), (20.0, 10.0), (10.0, 10.0), (10.0, 30.0), (0.0, 30.0)],
        0.0,
    );
    let bar = flat(&[(0.0, 30.0), (30.0, 30.0), (30.0, 40.0), (0.0, 40.0)], 0.0);
    let result = union(&[u, bar]);
    assert_close(total_area(&result), 30.0 * 40.0 - 10.0 * 20.0, "area");
    assert_no_crossings(&result);
}

#[test]
fn clockwise_strings_and_repeated_closing_points_are_read_as_drawn() {
    let mut backwards = square(0.0, 0.0, 10.0);
    backwards.reverse();
    let mut closed = square(5.0, 5.0, 10.0);
    closed.push(closed[0]);
    closed.insert(2, closed[1]);
    let result = union(&[backwards, closed]);
    assert_eq!(result.strings.len(), 1);
    assert_close(total_area(&result), 175.0, "area");
    assert_anticlockwise(&result);
}

#[test]
fn a_string_crossing_itself_counts_both_lobes_as_ground() {
    let bow_tie = flat(&[(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0)], 0.0);
    let result = union(&[bow_tie]);
    assert_close(total_area(&result), 50.0, "both lobes");
    assert_anticlockwise(&result);
    assert_no_crossings(&result);
}

#[test]
fn a_keyholed_string_unions_like_the_ground_it_holds() {
    // Union the courtyard result again with a square sitting in the hole:
    // the hole shrinks by the square.
    let u = flat(
        &[(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (20.0, 30.0), (20.0, 10.0), (10.0, 10.0), (10.0, 30.0), (0.0, 30.0)],
        0.0,
    );
    let bar = flat(&[(0.0, 25.0), (30.0, 25.0), (30.0, 35.0), (0.0, 35.0)], 0.0);
    let keyholed = union(&[u, bar]).strings;
    let result = union(&[keyholed[0].clone(), square(12.0, 12.0, 4.0)]);
    assert_eq!(result.strings.len(), 2, "the island in the hole is its own string");
    assert_close(total_area(&result), 30.0 * 35.0 - 10.0 * 15.0 + 16.0, "area");
}

#[test]
fn edges_nearer_than_a_tenth_of_a_millimetre_weld_without_slivers() {
    let result = union(&[square(0.0, 0.0, 10.0), square(10.00004, 0.0, 10.0)]);
    assert_eq!(result.strings.len(), 1, "a 0.04 mm gap is one surveyed line");
    assert!((total_area(&result) - 200.0).abs() < 0.01);
}

#[test]
fn degenerate_strings_are_left_out() {
    let line = flat(&[(0.0, 0.0), (10.0, 0.0), (0.0, 0.0)], 0.0);
    let point = flat(&[(5.0, 5.0), (5.0, 5.0), (5.0, 5.0)], 0.0);
    let result = union(&[line, point, square(0.0, 0.0, 1.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_close(total_area(&result), 1.0, "area");
    assert_eq!(union(&[]), BooleanResult::default());
}

#[test]
fn mine_grid_coordinates_give_the_same_result_as_local_ones() {
    let (east, north) = (512_345.678, 7_234_567.891);
    let local = union(&[square(0.0, 0.0, 10.0), square(5.0, 5.0, 10.0)]);
    let far = union(&[square(east, north, 10.0), square(east + 5.0, north + 5.0, 10.0)]);
    assert_eq!(local.strings.len(), far.strings.len());
    assert!((total_area(&far) - total_area(&local)).abs() < 1e-4, "{} vs {}", total_area(&far), total_area(&local));
    for (a, b) in local.strings[0].iter().zip(&far.strings[0]) {
        assert!((*b - DVec3::new(east, north, 0.0) - *a).length() < 1e-6);
    }
}

// Seeded random checks.

/// A small deterministic generator, so a failure names its seed and repeats.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.next()
    }
}

/// A star-shaped string about a centre somewhere in a `spread` square:
/// never crossing itself, often concave, and with edges at every angle.
fn random_star(random: &mut SplitMix, spread: f64, size: f64) -> Vec<DVec3> {
    let centre = DVec2::new(random.range(0.0, spread), random.range(0.0, spread));
    // One point in each of `count` equal slices round the centre, so the
    // string goes all the way round it and never crosses itself.
    let count = 3 + (random.next() * 9.0) as usize;
    let slice = std::f64::consts::TAU / count as f64;
    (0..count)
        .map(|index| (index as f64 + random.range(0.1, 0.9)) * slice)
        .collect::<Vec<_>>()
        .into_iter()
        .map(|angle| (centre + DVec2::from_angle(angle) * random.range(0.2, 1.0) * size).extend(random.range(90.0, 110.0)))
        .collect()
}

#[test]
fn random_unions_keep_the_area_rules_and_never_cross() {
    for seed in 0..300 {
        let mut random = SplitMix(seed);
        let a = random_star(&mut random, 20.0, 15.0);
        let b = random_star(&mut random, 20.0, 15.0);
        let result = combine(BooleanOp::Union, std::slice::from_ref(&a), std::slice::from_ref(&b), HeightRule::Average);
        assert_no_crossings(&result);
        assert_anticlockwise(&result);

        // The union's area is both areas less what they share, the share
        // worked out by the arrangement's own overlap, independently.
        let shared = arrangement::overlap_area(&[plan(&a)], &[plan(&b)]);
        let expected = area(&a) + area(&b) - shared;
        let actual = total_area(&result);
        assert!((actual - expected).abs() <= 1e-6 * expected.max(1.0), "seed {seed}: area {actual}, expected {expected}");

        // Points scattered over the plan are ground in the result exactly
        // where they are ground in either input.
        for _ in 0..50 {
            let point = DVec2::new(random.range(-20.0, 40.0), random.range(-20.0, 40.0));
            let (Some(expected), Some(actual)) = (inside_any(&[a.clone(), b.clone()], point), inside_any(&result.strings, point)) else {
                continue;
            };
            assert_eq!(actual, expected, "seed {seed}: point {point} classified wrongly");
        }

        // Every point of the result lies on an input, at an RL inside the
        // range of the inputs' own.
        for point in result.strings.iter().flatten() {
            assert!((90.0 - 1e-9..=110.0 + 1e-9).contains(&point.z), "seed {seed}: RL {} out of range", point.z);
        }
    }
}

#[test]
fn random_unions_do_not_depend_on_the_order_of_the_strings() {
    for seed in 1000..1100 {
        let mut random = SplitMix(seed);
        let strings: Vec<Vec<DVec3>> = (0..4).map(|_| random_star(&mut random, 30.0, 12.0)).collect();
        let forward = union(&strings);
        let mut reversed = strings.clone();
        reversed.reverse();
        let backward = union(&reversed);
        assert_eq!(forward.strings.len(), backward.strings.len(), "seed {seed}");
        assert!((total_area(&forward) - total_area(&backward)).abs() < 1e-6, "seed {seed}");
        assert_no_crossings(&forward);
    }
}

#[test]
fn union_is_idempotent_on_random_strings() {
    for seed in 2000..2100 {
        let mut random = SplitMix(seed);
        let strings: Vec<Vec<DVec3>> = (0..3).map(|_| random_star(&mut random, 30.0, 12.0)).collect();
        let once = union(&strings);
        let twice = union(&once.strings);
        assert!((total_area(&once) - total_area(&twice)).abs() < 1e-6, "seed {seed}");
    }
}

#[test]
fn union_of_twenty_five_strings_overlapping_in_a_chain_is_one_string() {
    // A 5 x 5 block of 12 m squares at 10 m spacing: every square overlaps
    // its neighbours, so the whole block is one 52 m square.
    let squares: Vec<Vec<DVec3>> = (0..25).map(|index| square(f64::from(index % 5) * 10.0, f64::from(index / 5) * 10.0, 12.0)).collect();
    let result = union(&squares);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.holes, 0);
    assert_close(total_area(&result), 52.0 * 52.0, "area");
    // The squares' own corners along the block's sides lie in line with their
    // neighbours and are dropped: eight a side, leaving the four corners.
    assert_eq!(result.strings[0].len(), 4);
    assert_eq!(result.dropped_points, 32);
    for corner in [(0.0, 0.0), (52.0, 0.0), (52.0, 52.0), (0.0, 52.0)] {
        assert!(result.strings[0].iter().any(|point| point.truncate() == DVec2::from(corner)), "corner {corner:?} missing");
    }
}

#[test]
fn union_of_twenty_five_finely_pointed_circles_is_quick_and_sound() {
    // Circles of 300 points each, as 0.15 m spacing makes of a 7 m circle,
    // in a ring that closes on itself and leaves a hole in the middle.
    let circles: Vec<Vec<DVec3>> = (0..25)
        .map(|index| {
            let centre = DVec2::from_angle(f64::from(index) * std::f64::consts::TAU / 25.0) * 40.0 + DVec2::new(512_000.0, 7_234_000.0);
            (0..300)
                .map(|step| (centre + DVec2::from_angle(f64::from(step) * std::f64::consts::TAU / 300.0) * 7.0).extend(100.0))
                .collect()
        })
        .collect();
    let started = std::time::Instant::now();
    let result = union(&circles);
    let elapsed = started.elapsed();
    assert_eq!(result.strings.len(), 1, "the ring of circles is one string with its middle keyholed");
    assert_eq!(result.holes, 1);
    assert_no_crossings(&result);
    let points_in: usize = circles.iter().map(Vec::len).sum();
    assert!(result.strings[0].len() < points_in, "overlaps are cut away, so fewer points come out than go in");
    // Generous, for a debug build on a slow machine.
    assert!(elapsed.as_secs_f64() < 10.0, "took {elapsed:?}");
}

/// A string through points scattered anywhere about a centre, in any order:
/// most cross themselves, some many times.
fn random_tangle(random: &mut SplitMix, spread: f64, size: f64) -> Vec<DVec3> {
    let centre = DVec2::new(random.range(0.0, spread), random.range(0.0, spread));
    let count = 4 + (random.next() * 8.0) as usize;
    (0..count)
        .map(|_| (centre + DVec2::new(random.range(-size, size), random.range(-size, size))).extend(random.range(90.0, 110.0)))
        .collect()
}

#[test]
fn random_tangled_strings_union_to_sound_strings_covering_the_same_ground() {
    for seed in 3000..3300 {
        let mut random = SplitMix(seed);
        let strings: Vec<Vec<DVec3>> = (0..3).map(|_| random_tangle(&mut random, 20.0, 12.0)).collect();
        let result = union(&strings);
        assert_no_crossings(&result);
        assert_anticlockwise(&result);
        for _ in 0..50 {
            let point = DVec2::new(random.range(-15.0, 35.0), random.range(-15.0, 35.0));
            let (Some(expected), Some(actual)) = (inside_any(&strings, point), inside_any(&result.strings, point)) else {
                continue;
            };
            assert_eq!(actual, expected, "seed {seed}: point {point} classified wrongly");
        }
    }
}

#[test]
fn flat_rl_averages_each_strings_average_so_point_counts_do_not_weigh() {
    // A 4 point string at RL 100 and a 12 point one at RL 110, as in the
    // mockup: each string counts once, giving 105 rather than 107.5.
    let few = flat(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], 100.0);
    let many: Vec<DVec3> = (0..12)
        .map(|index| (DVec2::from_angle(f64::from(index) * std::f64::consts::TAU / 12.0) * 5.0 + DVec2::new(20.0, 5.0)).extend(110.0))
        .collect();
    let strings = [few, many];
    assert_close(flat_rl(&strings, HeightRule::Average), 105.0, "average");
    assert_close(flat_rl(&strings, HeightRule::Highest), 110.0, "highest");
    assert_close(flat_rl(&strings, HeightRule::Lowest), 100.0, "lowest");
    assert_close(flat_rl(&strings, HeightRule::Set(42.5)), 42.5, "set");
}

// Intersection.

fn intersection(first: &[Vec<DVec3>], second: &[Vec<DVec3>]) -> BooleanResult {
    combine(BooleanOp::Intersection, first, second, HeightRule::Average)
}

#[test]
fn intersection_of_overlapping_squares_is_the_ground_they_share() {
    let result = intersection(&[square(0.0, 0.0, 10.0)], &[square(5.0, 5.0, 10.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.strings[0].len(), 4);
    assert_close(total_area(&result), 25.0, "area");
    assert_anticlockwise(&result);
}

#[test]
fn intersection_of_separate_strings_is_nothing() {
    let result = intersection(&[square(0.0, 0.0, 10.0)], &[square(20.0, 0.0, 10.0)]);
    assert!(result.strings.is_empty());
}

#[test]
fn intersection_of_strings_touching_along_an_edge_or_at_a_corner_is_nothing() {
    assert!(intersection(&[square(0.0, 0.0, 10.0)], &[square(10.0, 0.0, 10.0)]).strings.is_empty());
    assert!(intersection(&[square(0.0, 0.0, 10.0)], &[square(10.0, 10.0, 10.0)]).strings.is_empty());
}

#[test]
fn intersection_with_a_string_all_around_is_the_inner_string() {
    let inner = square(2.0, 2.0, 5.0);
    let result = intersection(std::slice::from_ref(&inner), &[square(0.0, 0.0, 20.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_close(total_area(&result), 25.0, "area");
}

#[test]
fn intersection_with_nothing_is_nothing() {
    assert!(intersection(&[square(0.0, 0.0, 10.0)], &[]).strings.is_empty());
    assert!(intersection(&[], &[square(0.0, 0.0, 10.0)]).strings.is_empty());
}

#[test]
fn intersection_of_a_string_with_itself_is_that_string() {
    let result = intersection(&[square(0.0, 0.0, 10.0)], &[square(0.0, 0.0, 10.0)]);
    assert_eq!(result.strings.len(), 1);
    assert_eq!(result.strings[0].len(), 4);
    assert_close(total_area(&result), 100.0, "area");
}

#[test]
fn intersection_can_split_a_string_into_pieces() {
    // A U-shaped string clipped by a bar across its arms leaves two pieces.
    let u = flat(
        &[(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (20.0, 30.0), (20.0, 10.0), (10.0, 10.0), (10.0, 30.0), (0.0, 30.0)],
        0.0,
    );
    let bar = flat(&[(-5.0, 20.0), (35.0, 20.0), (35.0, 25.0), (-5.0, 25.0)], 0.0);
    let result = intersection(&[u], &[bar]);
    assert_eq!(result.strings.len(), 2);
    assert_close(total_area(&result), 100.0, "area");
}

#[test]
fn intersection_can_leave_a_hole_keyholed() {
    // A ring-shaped second set (a square with a keyholed courtyard) cuts a
    // hole out of the first string.
    let ring = flat(
        &[
            (0.0, 0.0),
            (30.0, 0.0),
            (30.0, 30.0),
            (0.0, 30.0),
            (0.0, 10.0),
            (10.0, 10.0),
            (10.0, 20.0),
            (20.0, 20.0),
            (20.0, 10.0),
            (0.0, 10.0),
        ],
        0.0,
    );
    let result = intersection(&[square(-5.0, -5.0, 40.0)], &[ring]);
    assert_eq!(result.strings.len(), 1);
    assert_close(total_area(&result), 800.0, "area");
    assert_no_crossings(&result);
}

#[test]
fn intersection_reads_each_set_as_the_ground_of_all_its_strings() {
    // Two strings in the first set, one in the second over both.
    let result = intersection(
        &[square(0.0, 0.0, 10.0), square(20.0, 0.0, 10.0)],
        &[flat(&[(5.0, 2.0), (25.0, 2.0), (25.0, 8.0), (5.0, 8.0)], 0.0)],
    );
    assert_eq!(result.strings.len(), 2);
    assert_close(total_area(&result), 60.0, "area");
}

#[test]
fn random_intersections_keep_the_area_rule_and_never_cross() {
    for seed in 4000..4300 {
        let mut random = SplitMix(seed);
        let a = random_star(&mut random, 20.0, 15.0);
        let b = random_star(&mut random, 20.0, 15.0);
        let result = intersection(std::slice::from_ref(&a), std::slice::from_ref(&b));
        assert_no_crossings(&result);
        assert_anticlockwise(&result);

        let expected = arrangement::overlap_area(&[plan(&a)], &[plan(&b)]);
        let actual = total_area(&result);
        assert!((actual - expected).abs() <= 1e-6 * expected.max(1.0), "seed {seed}: area {actual}, expected {expected}");

        for _ in 0..50 {
            let point = DVec2::new(random.range(-20.0, 40.0), random.range(-20.0, 40.0));
            let (Some(in_a), Some(in_b), Some(actual)) = (
                inside_any(std::slice::from_ref(&a), point),
                inside_any(std::slice::from_ref(&b), point),
                inside_any(&result.strings, point),
            ) else {
                continue;
            };
            assert_eq!(actual, in_a && in_b, "seed {seed}: point {point} classified wrongly");
        }
    }
}

#[test]
fn random_intersections_do_not_depend_on_which_set_is_first() {
    for seed in 5000..5100 {
        let mut random = SplitMix(seed);
        let a = random_star(&mut random, 20.0, 15.0);
        let b = random_star(&mut random, 20.0, 15.0);
        let one = total_area(&intersection(std::slice::from_ref(&a), std::slice::from_ref(&b)));
        let other = total_area(&intersection(std::slice::from_ref(&b), std::slice::from_ref(&a)));
        assert!((one - other).abs() <= 1e-6 * one.max(1.0), "seed {seed}: {one} against {other}");
    }
}

#[test]
fn intersection_at_mine_grid_coordinates_matches_local_ones() {
    let offset = DVec3::new(512_345.678, 7_234_567.891, 0.0);
    let shift = |string: Vec<DVec3>| string.into_iter().map(|point| point + offset).collect::<Vec<_>>();
    let local = intersection(&[square(0.0, 0.0, 10.0)], &[square(5.0, 5.0, 10.0)]);
    let far = intersection(&[shift(square(0.0, 0.0, 10.0))], &[shift(square(5.0, 5.0, 10.0))]);
    assert_close(total_area(&far), total_area(&local), "area");
}

// Intersection as the dialog runs it: each string clipped on its own.

#[test]
fn clipping_keeps_each_string_its_own_and_leaves_out_those_not_reached() {
    // Three dig blocks under a pit limit that covers the first, half of the
    // second and none of the third.
    let blocks = [square(0.0, 0.0, 10.0), square(10.0, 0.0, 10.0), square(40.0, 0.0, 10.0)];
    let limit = flat(&[(-5.0, -5.0), (15.0, -5.0), (15.0, 15.0), (-5.0, 15.0)], 0.0);
    let result = operate(BooleanOp::Intersection, &blocks, &[limit], HeightRule::Highest);
    assert_eq!(result.strings.len(), 2, "two blocks reach the limit, and stay two strings though they touch");
    let mut areas: Vec<f64> = result.strings.iter().map(|string| area(string)).collect();
    areas.sort_by(f64::total_cmp);
    assert_close(areas[0], 50.0, "half block");
    assert_close(areas[1], 100.0, "whole block");
}

#[test]
fn clipping_by_several_strings_clips_by_all_their_ground() {
    let block = square(0.0, 0.0, 30.0);
    let limits = [square(-5.0, -5.0, 10.0), square(20.0, 20.0, 15.0)];
    let result = operate(BooleanOp::Intersection, &[block], &limits, HeightRule::Highest);
    assert_eq!(result.strings.len(), 2);
    assert_close(total_area(&result), 25.0 + 100.0, "area");
}

#[test]
fn clipping_at_each_strings_own_rl_keeps_each_at_its_parent_average() {
    let blocks = [
        flat(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], 100.0),
        flat(&[(20.0, 0.0), (30.0, 0.0), (30.0, 10.0), (20.0, 10.0)], 120.0),
    ];
    let mut tilted = blocks[1].clone();
    tilted[2].z = 124.0;
    tilted[3].z = 124.0;
    let limit = flat(&[(-5.0, -5.0), (35.0, -5.0), (35.0, 15.0), (-5.0, 15.0)], 50.0);
    let result = operate(BooleanOp::Intersection, &[blocks[0].clone(), tilted], &[limit], HeightRule::EachString);
    assert_eq!(result.rl, None);
    let mut rls: Vec<f64> = result.strings.iter().map(|string| string[0].z).collect();
    rls.sort_by(f64::total_cmp);
    assert_close(rls[0], 100.0, "first block's RL");
    assert_close(rls[1], 122.0, "second block's average RL");
    for string in &result.strings {
        assert!(string.iter().all(|point| point.z == string[0].z), "each result is flat");
    }
}

#[test]
fn clipping_with_one_rl_lays_every_result_at_it() {
    let blocks = [flat(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], 100.0)];
    let limit = flat(&[(5.0, 5.0), (15.0, 5.0), (15.0, 15.0), (5.0, 15.0)], 80.0);
    let lowest = operate(BooleanOp::Intersection, &blocks, std::slice::from_ref(&limit), HeightRule::Lowest);
    assert_eq!(lowest.rl, Some(80.0));
    assert!(lowest.strings.iter().flatten().all(|point| point.z == 80.0));
    let set = operate(BooleanOp::Intersection, &blocks, &[limit], HeightRule::Set(12.5));
    assert!(set.strings.iter().flatten().all(|point| point.z == 12.5));
}

#[test]
fn union_through_operate_is_flat_at_the_rule_rl() {
    let result = operate(
        BooleanOp::Union,
        &[
            flat(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], 100.0),
            flat(&[(5.0, 5.0), (15.0, 5.0), (15.0, 15.0), (5.0, 15.0)], 110.0),
        ],
        &[],
        HeightRule::Average,
    );
    assert_eq!(result.rl, Some(105.0));
    assert!(result.strings.iter().flatten().all(|point| point.z == 105.0));
}
