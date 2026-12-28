//! The travel matrix against `distance_field`, and its rows, representatives and limits.
//!
//! Random cases are drawn from `parva_det`'s stateless generator, like those of
//! `analysis.rs`: every case is a pure function of its number and a failure names it.

use std::num::{NonZeroU64, NonZeroUsize};

use parva_det::{Fx, RngStream};
use parva_map::{
    EdgeFlags, EdgeKind, EdgeKindId, EdgeKindLink, Geography, GeographyData, Link, MAX_TRAVEL_COST,
    MAX_TRAVEL_ROWS, MapGraph, NavMap, NavOverrides, NavProfile, NavQuery, Passability, Province,
    ProvinceId, ProvinceKind, Region, RegionId, Terrain, TerrainId, TravelError, TravelMatrix,
    TravelOptions, Traversal, distance_field,
};

fn id(raw: u16) -> ProvinceId {
    ProvinceId(raw)
}

fn province(raw: u16, kind: ProvinceKind, center: [i32; 2]) -> Province {
    Province {
        id: id(raw),
        key: format!("p{raw}"),
        kind,
        center,
        aabb: [center[0], center[1], center[0], center[1]],
        pixel_count: 1,
    }
}

fn link(a: u16, b: u16, distance: i64) -> Link {
    Link {
        a: id(a),
        b: id(b),
        distance: Fx::from_int(distance),
        flags: EdgeFlags::LAND,
        border_length: 1,
    }
}

fn land(ids: impl IntoIterator<Item = u16>) -> Vec<Province> {
    ids.into_iter()
        .map(|raw| province(raw, ProvinceKind::Land, [i32::from(raw), 0]))
        .collect()
}

fn unit(steps: u64) -> NonZeroU64 {
    NonZeroU64::new(steps).unwrap()
}

/// A root region `1` with the leaves `2..2 + leaves`; `region_of` names the leaf (from 0) of
/// every province.
fn geography(graph: &MapGraph, leaves: u16, region_of: impl Fn(ProvinceId) -> u16) -> Geography {
    let regions = std::iter::once(None)
        .chain((0..leaves).map(|_| Some(RegionId(1))))
        .zip(1u16..)
        .map(|(parent, raw)| Region {
            id: RegionId(raw),
            key: format!("r{raw}"),
            parent,
            level: u8::from(parent.is_some()),
        })
        .collect();
    let data = GeographyData {
        regions,
        province_regions: graph
            .provinces()
            .iter()
            .map(|province| (province.id, RegionId(2 + region_of(province.id))))
            .collect(),
        ..GeographyData::default()
    };
    Geography::new(data, graph).unwrap()
}

/// A search with the neutral rules on a map.
fn build_neutral(
    graph: &MapGraph,
    geography: &Geography,
    options: &TravelOptions,
) -> Result<TravelMatrix, TravelError> {
    let map = NavMap::new(graph, geography);
    let (profile, pass, overrides) = (
        NavProfile::neutral(),
        Passability::new(),
        NavOverrides::new(),
    );
    let query = NavQuery::new(&map, &profile, &pass, &overrides);
    TravelMatrix::build(&query, geography, options)
}

// ---------------------------------------------------------------------------------------------
// Against the distance field
// ---------------------------------------------------------------------------------------------

struct Case {
    graph: MapGraph,
    geography: Geography,
    profile: NavProfile,
    pass: Passability,
    overrides: NavOverrides,
}

/// A random world with gaps in its ids, water, rough terrain, typed links, closed and
/// repriced links and provinces, banned transitions and, unless the number is a multiple of
/// four, regions.
fn random_case(number: u64) -> Case {
    let mut rng = RngStream::new(number, 0, 0, 0, 0);
    let mut below = |bound: u64| rng.next_below(bound);

    let count = 4 + u16::try_from(below(20)).unwrap();
    let ids: Vec<u16> = (1..=count).map(|n| n * 3).collect();
    let provinces: Vec<Province> = ids
        .iter()
        .map(|&raw| {
            let kind = match below(10) {
                0 => ProvinceKind::Impassable,
                1 | 2 => ProvinceKind::Water,
                _ => ProvinceKind::Land,
            };
            let center = [
                i32::try_from(below(100)).unwrap(),
                i32::try_from(below(50)).unwrap(),
            ];
            province(raw, kind, center)
        })
        .collect();
    let density = 8 + below(30);
    let mut links = Vec::new();
    for (position, &a) in ids.iter().enumerate() {
        for &b in &ids[position + 1..] {
            if below(100) < density {
                links.push(link(a, b, 1 + i64::try_from(below(3)).unwrap()));
            }
        }
    }
    let graph = MapGraph::from_links(provinces, &links).unwrap();

    let leaves = 2 + u16::try_from(below(5)).unwrap();
    let leaf: Vec<u16> = ids
        .iter()
        .map(|_| u16::try_from(below(u64::from(leaves))).unwrap())
        .collect();
    let mut data = if number.is_multiple_of(4) {
        Geography::legacy(&graph).data().clone()
    } else {
        geography(&graph, leaves, |of| leaf[usize::from(of.0 / 3) - 1])
            .data()
            .clone()
    };
    data.terrains = vec![Terrain {
        id: TerrainId(1),
        key: "rough".to_owned(),
        attrs: Vec::new(),
    }];
    data.province_terrains = ids
        .iter()
        .filter(|_| below(100) < 30)
        .map(|&raw| (id(raw), TerrainId(1)))
        .collect();
    data.edge_kinds = vec![EdgeKind {
        id: EdgeKindId(1),
        key: "strait".to_owned(),
        attrs: Vec::new(),
    }];
    data.edge_kind_links = links
        .iter()
        .filter(|_| below(100) < 20)
        .map(|link| EdgeKindLink {
            a: link.a,
            b: link.b,
            kind: EdgeKindId(1),
        })
        .collect();
    let geography = Geography::new(data, &graph).unwrap();

    let mut builder = NavProfile::builder();
    builder.terrain(TerrainId(1), 1000 + below(3000));
    builder.edge_kind(EdgeKindId(1), 500 + below(2000));
    for &raw in &ids {
        if below(100) < 15 {
            builder.province_entry(id(raw), 10_000 * (1 + below(3)));
        }
    }
    let profile = builder.build();

    let mut pass = Passability::new();
    if below(100) < 20 {
        pass = pass.with_province_kind(ProvinceKind::Water, false);
    }
    if below(100) < 15 {
        pass = pass.deny_terrain(TerrainId(1));
    }
    if below(100) < 20 {
        pass = pass.deny_edge_kind(EdgeKindId(1));
    }
    for traversal in [Traversal::Embark, Traversal::Disembark, Traversal::Sea] {
        if below(100) < 10 {
            pass = pass.with_traversal(traversal, false);
        }
    }
    let mut overrides = NavOverrides::new();
    for &raw in &ids {
        if below(100) < 8 {
            overrides.block_province(id(raw));
        }
    }
    for link in &links {
        match below(100) {
            0..=7 => {
                overrides.block_edge(link.a, link.b);
            }
            8..=15 => {
                overrides.set_edge_cost(link.a, link.b, 5_000 * (1 + below(6)));
            }
            _ => {}
        }
    }
    Case {
        graph,
        geography,
        profile,
        pass,
        overrides,
    }
}

#[test]
fn every_entry_is_the_distance_field_between_the_representatives() {
    let (mut reached, mut unreached, mut limited, mut empty_rows) = (0u32, 0u32, 0u32, 0u32);
    for number in 0..500u64 {
        let case = random_case(number);
        let map = NavMap::new(&case.graph, &case.geography);
        let query = NavQuery::new(&map, &case.profile, &case.pass, &case.overrides);
        let mut rng = RngStream::new(number, 1, 0, 0, 0);
        let mut options =
            TravelOptions::new(unit([1, 7, 1000, 10_000][rng.next_below(4) as usize]));
        options.limit = (rng.next_below(3) == 0).then(|| rng.next_below(150_000));
        let matrix = TravelMatrix::build(&query, &case.geography, &options).unwrap();

        let regionless = case.geography.regions().len() == 1;
        let enterable = |p: &Province| {
            case.pass.allows_province(p.kind)
                && case
                    .geography
                    .terrain_of(p.id)
                    .is_none_or(|terrain| case.pass.allows_terrain(terrain.id))
                && !case.overrides.is_province_blocked(p.id)
        };
        // The rows are the regions that hold a province (without regions, the provinces).
        let mut keys: Vec<u16> = case
            .graph
            .provinces()
            .iter()
            .map(|p| {
                if regionless {
                    p.id.0
                } else {
                    case.geography.region_of(p.id).unwrap().0
                }
            })
            .collect();
        let provinces = case.graph.provinces();
        for (p, &key) in provinces.iter().zip(&keys) {
            let context = format!("case {number}, province {}", p.id.0);
            let row = matrix.row_of(p.id).expect(&context);
            let has_one = provinces
                .iter()
                .zip(&keys)
                .any(|(other, &k)| k == key && enterable(other));
            match matrix.representative(row) {
                Some(chosen) => {
                    let chosen_province = case.graph.province(chosen).unwrap();
                    assert!(enterable(chosen_province), "{context}");
                    assert_eq!(matrix.row_of(chosen), Some(row), "{context}");
                }
                None => {
                    assert!(!has_one, "{context}");
                    empty_rows += 1;
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(matrix.len(), keys.len(), "case {number}");

        for from in provinces {
            let source = matrix.representative(matrix.row_of(from.id).unwrap());
            let field =
                source.map(|source| distance_field(&query, &[source], options.limit).unwrap());
            let unlimited = source.map(|source| distance_field(&query, &[source], None).unwrap());
            for to in provinces {
                let target = matrix.representative(matrix.row_of(to.id).unwrap());
                let expected = field
                    .as_ref()
                    .zip(target)
                    .and_then(|(field, target)| field.cost_to(target))
                    .map(|cost| (cost / options.unit).min(u64::from(MAX_TRAVEL_COST)) as u16);
                assert_eq!(
                    matrix.between(from.id, to.id),
                    expected,
                    "case {number}, {} to {}",
                    from.id.0,
                    to.id.0
                );
                let exists = unlimited
                    .as_ref()
                    .zip(target)
                    .is_some_and(|(field, target)| field.cost_to(target).is_some());
                match expected {
                    Some(_) => reached += 1,
                    None if exists => limited += 1,
                    None => unreached += 1,
                }
            }
        }

        // The number of threads changes nothing.
        for threads in [1, 3, 16] {
            options.threads = NonZeroUsize::new(threads);
            assert_eq!(
                TravelMatrix::build(&query, &case.geography, &options).unwrap(),
                matrix,
                "case {number}, {threads} threads"
            );
        }
    }
    // The cases must exercise every outcome, or the comparison says little.
    assert!(
        reached > 5000 && unreached > 5000 && limited > 500 && empty_rows > 100,
        "reached {reached}, unreached {unreached}, limited {limited}, empty rows {empty_rows}"
    );
}

// ---------------------------------------------------------------------------------------------
// Entries, rows and representatives
// ---------------------------------------------------------------------------------------------

#[test]
fn a_row_is_found_whether_or_not_the_ids_have_gaps() {
    // Ids that start at 3, with gaps after it, so that an id is not where it would be in a
    // map without them.
    let ids = [3, 4, 6, 7, 12];
    let graph = MapGraph::from_links(land(ids), &[link(3, 4, 10), link(6, 7, 10)]).unwrap();
    let geography = Geography::legacy(&graph);
    let matrix = build_neutral(&graph, &geography, &TravelOptions::new(unit(1))).unwrap();
    for (row, raw) in ids.into_iter().enumerate() {
        assert_eq!(matrix.row_of(id(raw)), Some(row), "{raw}");
    }
    for unknown in [0, 2, 5, 8, 11, 13, u16::MAX] {
        assert_eq!(matrix.row_of(id(unknown)), None, "{unknown}");
    }
}

#[test]
fn a_far_pair_saturates_and_an_unreachable_one_has_no_cost() {
    // 1 - 2 - 3, and 4 alone. One link is 10 pixels, 100_000 units of search cost.
    let graph = MapGraph::from_links(land(1..=4), &[link(1, 2, 10), link(2, 3, 10)]).unwrap();
    let geography = Geography::legacy(&graph);

    let fine = build_neutral(&graph, &geography, &TravelOptions::new(unit(1))).unwrap();
    assert_eq!(fine.len(), 4);
    assert_eq!(fine.between(id(1), id(1)), Some(0));
    assert_eq!(fine.between(id(1), id(2)), Some(MAX_TRAVEL_COST));
    assert_eq!(fine.between(id(1), id(4)), None);
    assert_eq!(fine.between(id(4), id(4)), Some(0));
    assert_eq!(fine.between(id(1), id(9)), None);
    assert_eq!(
        (fine.row_of(id(9)), fine.cost(0, 4), fine.cost(4, 0)),
        (None, None, None)
    );

    // Entries are truncated.
    let coarse = build_neutral(&graph, &geography, &TravelOptions::new(unit(30_000))).unwrap();
    assert_eq!(coarse.between(id(1), id(2)), Some(3));
    assert_eq!(coarse.between(id(1), id(3)), Some(6));

    // The limit is in search cost and includes its own value.
    let mut options = TravelOptions::new(unit(10_000));
    options.limit = Some(100_000);
    let near = build_neutral(&graph, &geography, &options).unwrap();
    assert_eq!(near.between(id(1), id(2)), Some(10));
    assert_eq!(near.between(id(1), id(3)), None);
    assert!(near.memory_bytes() >= 4 * 4 * size_of::<u16>());
}

#[test]
fn a_region_is_spoken_for_by_the_middle_of_its_largest_piece() {
    // Region A: the islet 1 and the chain 2 - 3 - 4. Region B: the chain 5 - 6.
    let graph = MapGraph::from_links(
        land(1..=6),
        &[link(2, 3, 1), link(3, 4, 1), link(4, 5, 1), link(5, 6, 1)],
    )
    .unwrap();
    let geography = geography(&graph, 2, |of| u16::from(of.0 > 4));
    let matrix = build_neutral(&graph, &geography, &TravelOptions::new(unit(10_000))).unwrap();

    assert_eq!(matrix.len(), 2);
    assert_eq!(matrix.representative(0), Some(id(3)));
    // Two provinces are equally near the middle of 5 and 6: the lower id wins.
    assert_eq!(matrix.representative(1), Some(id(5)));
    assert_eq!(matrix.representative(2), None);
    // The islet shares the costs of its region, and a region is free inside.
    assert_eq!(matrix.between(id(1), id(6)), Some(2));
    assert_eq!(matrix.between(id(1), id(4)), Some(0));
}

/// Regions A (1 to 5) and B (6, next to 1). In A the chain 1 - 2 - 3 is the mainland; 4 and 5
/// hang behind the link 3 - 4, which each query of the test closes in its own way. The
/// centres put the average of all of A next to 4.
#[test]
fn a_closed_link_splits_a_region_into_pieces() {
    let centres = [0, 1, 2, 3, 10, 0];
    let mut provinces = land(1..=6);
    for (province, x) in provinces.iter_mut().zip(centres) {
        province.center = [x, 0];
    }
    let graph = MapGraph::from_links(
        provinces,
        &[
            link(1, 2, 1),
            link(2, 3, 1),
            link(3, 4, 1),
            link(4, 5, 1),
            link(1, 6, 1),
        ],
    )
    .unwrap();
    let mut data = geography(&graph, 2, |of| u16::from(of.0 == 6))
        .data()
        .clone();
    data.edge_kinds = vec![EdgeKind {
        id: EdgeKindId(1),
        key: "strait".to_owned(),
        attrs: Vec::new(),
    }];
    data.edge_kind_links = vec![EdgeKindLink {
        a: id(3),
        b: id(4),
        kind: EdgeKindId(1),
    }];
    let geography = Geography::new(data, &graph).unwrap();
    let map = NavMap::new(&graph, &geography);
    let profile = NavProfile::neutral();
    let mut closed = NavOverrides::new();
    closed.block_edge(id(3), id(4));

    for (pass, overrides) in [
        (Passability::new(), closed),
        (
            Passability::new().deny_edge_kind(EdgeKindId(1)),
            NavOverrides::new(),
        ),
    ] {
        let query = NavQuery::new(&map, &profile, &pass, &overrides);
        let options = TravelOptions::new(unit(10_000));
        let matrix = TravelMatrix::build(&query, &geography, &options).unwrap();
        assert_eq!(matrix.representative(0), Some(id(2)));
        assert_eq!(matrix.between(id(6), id(1)), Some(2));
        assert_eq!(matrix.between(id(1), id(6)), Some(2));
    }
}

/// Region A is the land 1 - 2 - 3 with the water 4 - 5 behind it, region B is the land 6,
/// next to province 1. A mover that may disembark but not embark, or the other way round,
/// crosses the coast 3 - 4 one way only: taken as one piece, A would be spoken for by the
/// water province 4, next to the average of all five, which the land cannot make a round
/// trip to.
#[test]
fn a_one_way_link_joins_no_pieces() {
    let mut provinces = land(1..=6);
    for (province, x) in provinces.iter_mut().zip([0, 20, 40, 21, 22, 0]) {
        province.center = [x, 0];
    }
    for province in &mut provinces[3..5] {
        province.kind = ProvinceKind::Water;
    }
    let graph = MapGraph::from_links(
        provinces,
        &[
            link(1, 2, 1),
            link(2, 3, 1),
            link(3, 4, 1),
            link(4, 5, 1),
            link(1, 6, 1),
        ],
    )
    .unwrap();
    let geography = geography(&graph, 2, |of| u16::from(of.0 == 6));
    let map = NavMap::new(&graph, &geography);
    let (profile, overrides) = (NavProfile::neutral(), NavOverrides::new());

    for banned in [Traversal::Embark, Traversal::Disembark] {
        let pass = Passability::new().with_traversal(banned, false);
        let query = NavQuery::new(&map, &profile, &pass, &overrides);
        let options = TravelOptions::new(unit(10_000));
        let matrix = TravelMatrix::build(&query, &geography, &options).unwrap();
        assert_eq!(matrix.representative(0), Some(id(2)), "{banned:?}");
        assert_eq!(matrix.between(id(1), id(6)), Some(2), "{banned:?}");
        assert_eq!(matrix.between(id(6), id(1)), Some(2), "{banned:?}");
    }
}

#[test]
fn a_geography_that_misses_a_province_is_refused() {
    let small = MapGraph::from_links(land(1..=2), &[link(1, 2, 1)]).unwrap();
    let large = MapGraph::from_links(land(1..=3), &[link(1, 2, 1), link(2, 3, 1)]).unwrap();
    let geography = geography(&small, 2, |of| of.0 - 1);
    assert_eq!(
        build_neutral(&large, &geography, &TravelOptions::new(unit(1))),
        Err(TravelError::ProvinceWithoutRegion(id(3)))
    );
}

#[test]
fn more_rows_than_the_matrix_holds_are_refused() {
    let most = u16::try_from(MAX_TRAVEL_ROWS).unwrap();
    // No links and no travel: only the size is under test.
    let mut options = TravelOptions::new(unit(1));
    options.limit = Some(0);
    let too_many = TravelError::TooManyRows {
        rows: MAX_TRAVEL_ROWS + 1,
    };

    // Without regions every province is a row.
    let graph = MapGraph::from_links(land(1..=most), &[]).unwrap();
    let matrix = build_neutral(&graph, &Geography::legacy(&graph), &options).unwrap();
    assert_eq!(matrix.len(), MAX_TRAVEL_ROWS);
    assert_eq!(matrix.between(id(most), id(most)), Some(0));

    let graph = MapGraph::from_links(land(1..=most + 1), &[]).unwrap();
    assert_eq!(
        build_neutral(&graph, &Geography::legacy(&graph), &options),
        Err(too_many)
    );
    // Leaf regions are held to the same bound.
    let geography_of_many = geography(&graph, most + 1, |of| of.0 - 1);
    assert_eq!(
        build_neutral(&graph, &geography_of_many, &options),
        Err(too_many)
    );
    // Provinces above the bound are fine when there are regions.
    let geography_of_few = geography(&graph, 2, |of| of.0 % 2);
    assert_eq!(
        build_neutral(&graph, &geography_of_few, &options)
            .unwrap()
            .len(),
        2
    );
}

// ---------------------------------------------------------------------------------------------
// Build time
// ---------------------------------------------------------------------------------------------

/// 30 000 provinces on a wrapping 250 x 120 grid of six neighbours, with water, rough land
/// and leaf regions of 8 x 8 cells.
fn large_world() -> (MapGraph, Geography) {
    const COLUMNS: u16 = 250;
    const ROWS: u16 = 120;
    let mut rng = RngStream::new(1, 0, 0, 0, 0);
    let at = |column: u16, row: u16| 1 + row * COLUMNS + column % COLUMNS;
    let mut provinces = Vec::new();
    let mut links = Vec::new();
    for row in 0..ROWS {
        for column in 0..COLUMNS {
            let kind = match rng.next_below(100) {
                0..=2 => ProvinceKind::Impassable,
                3..=32 => ProvinceKind::Water,
                _ => ProvinceKind::Land,
            };
            let center = [i32::from(column) * 12, i32::from(row) * 12];
            provinces.push(province(at(column, row), kind, center));
            let mut to = vec![at(column + 1, row)];
            if row + 1 < ROWS {
                to.extend([at(column, row + 1), at(column + 1, row + 1)]);
            }
            for other in to {
                let distance = 10 + i64::try_from(rng.next_below(6)).unwrap();
                links.push(link(at(column, row), other, distance));
            }
        }
    }
    let graph = MapGraph::from_links(provinces, &links).unwrap();
    let regions = COLUMNS.div_ceil(8) * ROWS.div_ceil(8);
    let leaves = geography(&graph, regions, |of| {
        let (column, row) = ((of.0 - 1) % COLUMNS, (of.0 - 1) / COLUMNS);
        row / 8 * COLUMNS.div_ceil(8) + column / 8
    });
    let mut data = leaves.data().clone();
    data.terrains = vec![Terrain {
        id: TerrainId(1),
        key: "rough".to_owned(),
        attrs: Vec::new(),
    }];
    data.province_terrains = graph
        .provinces()
        .iter()
        .filter(|_| rng.next_below(100) < 40)
        .map(|province| (province.id, TerrainId(1)))
        .collect();
    let geography = Geography::new(data, &graph).unwrap();
    (graph, geography)
}

/// Run by hand, in release:
/// `cargo test --release -p parva_map --test travel -- --ignored --nocapture`.
#[test]
#[ignore = "a timing bound: needs a release build and a quiet machine"]
#[allow(clippy::disallowed_types)] // The wall clock measures the build; no result reads it.
fn a_map_of_30_000_provinces_builds_in_200_ms() {
    let (graph, geography) = large_world();
    let map = NavMap::new(&graph, &geography);
    let mut profile = NavProfile::builder();
    profile.terrain(TerrainId(1), 1500);
    let (profile, pass, overrides) = (profile.build(), Passability::new(), NavOverrides::new());
    let query = NavQuery::new(&map, &profile, &pass, &overrides);
    let options = TravelOptions::new(unit(10_000));

    let start = std::time::Instant::now();
    let matrix = TravelMatrix::build(&query, &geography, &options).unwrap();
    let elapsed = start.elapsed();
    println!(
        "{} provinces, {} rows, {} bytes, {elapsed:?}",
        graph.province_count(),
        matrix.len(),
        matrix.memory_bytes()
    );
    assert_eq!(graph.province_count(), 30_000);
    assert!(elapsed.as_millis() <= 200, "built in {elapsed:?}");
}
