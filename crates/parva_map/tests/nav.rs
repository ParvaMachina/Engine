//! Weighted, dynamic and restricted navigation, and the path cache.
//!
//! `proptest` is not a dependency of this crate, so the property tests draw their cases from
//! `parva_det`'s stateless generator: every case is a pure function of its number, a failure
//! names the case, and the run is identical on every platform.

use parva_det::{Fx, RngStream};
use parva_map::{
    EdgeFlags, EdgeKind, EdgeKindId, EdgeKindLink, Geography, GeographyData, Link, MapGraph,
    Mobility, NavMap, NavOverrides, NavProfile, NavQuery, Passability, PathCache, Province,
    ProvinceId, ProvinceKind, Region, RegionId, Terrain, TerrainId, Traversal, WeightedPath,
    find_path, shortest_path, shortest_path_tree,
};

const PLAINS: TerrainId = TerrainId(1);
const HILLS: TerrainId = TerrainId(2);
const MOUNTAINS: TerrainId = TerrainId(3);
const RIVER: EdgeKindId = EdgeKindId(1);
const PASS: EdgeKindId = EdgeKindId(2);

fn id(raw: u16) -> ProvinceId {
    ProvinceId(raw)
}

fn ids(path: &WeightedPath) -> Vec<u16> {
    path.provinces.iter().map(|province| province.0).collect()
}

fn province(raw: u16, kind: ProvinceKind) -> Province {
    Province {
        id: id(raw),
        key: format!("p{raw}"),
        kind,
        center: [i32::from(raw), 0],
        aabb: [i32::from(raw), 0, i32::from(raw), 0],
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

fn attrs(pairs: &[(&str, i64)]) -> Vec<(String, i64)> {
    pairs.iter().map(|&(k, v)| (k.to_owned(), v)).collect()
}

/// Terrains `plains` (1000), `hills` (2000), `mountains` (5000) and edge kinds `river` (3000),
/// `pass` (500), each carrying its per-mille factor as `movement_cost`.
fn geography_data(
    graph: &MapGraph,
    province_terrains: &[(u16, TerrainId)],
    edge_kind_links: &[(u16, u16, EdgeKindId)],
) -> GeographyData {
    let terrain = |raw: u16, key: &str, cost: i64| Terrain {
        id: TerrainId(raw),
        key: key.to_owned(),
        attrs: attrs(&[("movement_cost", cost)]),
    };
    let kind = |kind: EdgeKindId, key: &str, cost: i64| EdgeKind {
        id: kind,
        key: key.to_owned(),
        attrs: attrs(&[("movement_cost", cost)]),
    };
    GeographyData {
        regions: vec![Region {
            id: RegionId(1),
            key: "world".to_owned(),
            parent: None,
            level: 0,
        }],
        province_regions: graph
            .provinces()
            .iter()
            .map(|province| (province.id, RegionId(1)))
            .collect(),
        terrains: vec![
            terrain(1, "plains", 1000),
            terrain(2, "hills", 2000),
            terrain(3, "mountains", 5000),
        ],
        province_terrains: province_terrains
            .iter()
            .map(|&(province, terrain)| (id(province), terrain))
            .collect(),
        edge_kinds: vec![kind(RIVER, "river", 3000), kind(PASS, "pass", 500)],
        edge_kind_links: edge_kind_links
            .iter()
            .map(|&(a, b, kind)| EdgeKindLink {
                a: id(a),
                b: id(b),
                kind,
            })
            .collect(),
        features: Vec::new(),
        georef: None,
    }
}

struct World {
    graph: MapGraph,
    geography: Geography,
}

impl World {
    fn new(
        provinces: Vec<Province>,
        links: &[Link],
        terrains: &[(u16, TerrainId)],
        kinds: &[(u16, u16, EdgeKindId)],
    ) -> World {
        let graph = MapGraph::from_links(provinces, links).unwrap();
        let data = geography_data(&graph, terrains, kinds);
        let geography = Geography::new(data, &graph).unwrap();
        World { graph, geography }
    }

    fn map(&self) -> NavMap<'_> {
        NavMap::new(&self.graph, &self.geography)
    }
}

fn land(count: u16) -> Vec<Province> {
    (1..=count)
        .map(|raw| province(raw, ProvinceKind::Land))
        .collect()
}

/// Two routes from 1 to 4: through 2 (short, 20) and through 3 (long, 30).
fn two_routes(terrains: &[(u16, TerrainId)], kinds: &[(u16, u16, EdgeKindId)]) -> World {
    World::new(
        land(4),
        &[
            link(1, 2, 10),
            link(2, 4, 10),
            link(1, 3, 15),
            link(3, 4, 15),
        ],
        terrains,
        kinds,
    )
}

fn units(whole: i64) -> u64 {
    u64::try_from(Fx::from_int(whole).raw()).unwrap()
}

fn path_of(
    map: &NavMap<'_>,
    profile: &NavProfile,
    pass: &Passability,
    overrides: &NavOverrides,
    from: u16,
    to: u16,
) -> Option<WeightedPath> {
    find_path(
        &NavQuery::new(map, profile, pass, overrides),
        id(from),
        id(to),
    )
}

// ---------------------------------------------------------------------------------------------
// Weighted navigation
// ---------------------------------------------------------------------------------------------

#[test]
fn a_neutral_profile_charges_the_raw_distance() {
    let world = two_routes(&[(2, MOUNTAINS)], &[]);
    let map = world.map();
    let (pass, overrides) = (Passability::new(), NavOverrides::new());
    let path = path_of(&map, &NavProfile::neutral(), &pass, &overrides, 1, 4).unwrap();
    assert_eq!(ids(&path), vec![1, 2, 4]);
    assert_eq!(path.cost, units(20));
    assert_eq!(path.distance, Fx::from_int(20));
}

#[test]
fn terrain_factors_make_the_cheapest_route_differ_from_the_shortest() {
    // Entering province 2 (mountains) costs five times its distance.
    let world = two_routes(&[(2, MOUNTAINS)], &[]);
    let map = world.map();
    let plain = shortest_path(&world.graph, id(1), id(4), Mobility::Land).unwrap();
    assert_eq!(
        plain.provinces.iter().map(|p| p.0).collect::<Vec<_>>(),
        vec![1, 2, 4]
    );

    let mut builder = NavProfile::builder();
    builder.terrains_from_attr(&world.geography, "movement_cost");
    let profile = builder.build();
    assert_eq!(profile.terrain_permille(MOUNTAINS), 5000);
    let (pass, overrides) = (Passability::new(), NavOverrides::new());
    let weighted = path_of(&map, &profile, &pass, &overrides, 1, 4).unwrap();

    assert_eq!(ids(&weighted), vec![1, 3, 4]);
    assert_eq!(weighted.cost, units(30));
    assert_eq!(weighted.distance, Fx::from_int(30));
    // The detour really is the cheapest: the short route costs 10 * 5 + 10 = 60.
    let mut through_two = NavOverrides::new();
    through_two.block_province(id(3));
    let forced = path_of(&map, &profile, &pass, &through_two, 1, 4).unwrap();
    assert_eq!(ids(&forced), vec![1, 2, 4]);
    assert_eq!(forced.cost, units(60));
}

#[test]
fn link_kind_transition_and_entry_factors_apply_in_order() {
    // 1 -> 2 crosses a river (3000), 2 -> 3 embarks (2000) and 3 is a sea province worth 7 to enter.
    let provinces = vec![
        province(1, ProvinceKind::Land),
        province(2, ProvinceKind::Land),
        province(3, ProvinceKind::Water),
    ];
    let coast = Link {
        flags: EdgeFlags::COAST,
        ..link(2, 3, 10)
    };
    let world = World::new(
        provinces,
        &[link(1, 2, 10), coast],
        &[(2, HILLS)],
        &[(1, 2, RIVER)],
    );
    let map = world.map();
    let mut builder = NavProfile::builder();
    builder
        .terrains_from_attr(&world.geography, "movement_cost")
        .edge_kinds_from_attr(&world.geography, "movement_cost")
        .traversal(Traversal::Embark, 2000)
        .province_entry(id(3), 7);
    let profile = builder.build();
    let (pass, overrides) = (Passability::new(), NavOverrides::new());

    // 10 pixels * hills 2.0 (province 2) * river 3.0 = 60; then 10 * embark 2.0 = 20, plus 7.
    let to_two = path_of(&map, &profile, &pass, &overrides, 1, 2).unwrap();
    assert_eq!(to_two.cost, units(60));
    let to_three = path_of(&map, &profile, &pass, &overrides, 1, 3).unwrap();
    assert_eq!(to_three.cost, units(60) + units(20) + 7);
    // Leaving by sea back to land is a disembark and keeps the neutral factor.
    let back = path_of(&map, &profile, &pass, &overrides, 3, 2).unwrap();
    assert_eq!(back.cost, units(10) * 2);
}

#[test]
fn factors_clamp_and_a_step_never_costs_nothing() {
    let world = two_routes(&[(2, PLAINS), (4, PLAINS)], &[]);
    let map = world.map();
    let mut builder = NavProfile::builder();
    builder.terrain(PLAINS, 0).terrain(HILLS, u64::MAX);
    let free = builder.build();
    assert_eq!(free.terrain_permille(HILLS), parva_map::MAX_PERMILLE);
    let (pass, overrides) = (Passability::new(), NavOverrides::new());
    let path = path_of(&map, &free, &pass, &overrides, 1, 4).unwrap();
    assert_eq!(path.cost, 2, "two steps of the 1-unit floor");
    assert_eq!(ids(&path), vec![1, 2, 4]);
}

#[test]
fn equal_cost_routes_pick_the_lowest_predecessor() {
    // A lattice where everything ties; the profile's factors keep it tied.
    let links = [
        link(1, 2, 5),
        link(1, 3, 5),
        link(2, 4, 5),
        link(2, 5, 5),
        link(3, 4, 5),
        link(3, 5, 5),
        link(4, 6, 5),
        link(5, 6, 5),
    ];
    let mut expected = None;
    for rotation in 0..links.len() {
        let mut shuffled = links.to_vec();
        shuffled.rotate_left(rotation);
        let world = World::new(land(6), &shuffled, &[], &[]);
        let map = world.map();
        let (pass, overrides) = (Passability::new(), NavOverrides::new());
        let mut builder = NavProfile::builder();
        builder.traversal(Traversal::Land, 3000);
        let path = path_of(&map, &builder.build(), &pass, &overrides, 1, 6).unwrap();
        assert_eq!(path.cost, units(45));
        assert_eq!(ids(&path), vec![1, 2, 4, 6]);
        assert_eq!(*expected.get_or_insert(path.clone()), path);
    }
}

// ---------------------------------------------------------------------------------------------
// Dynamic navigation and restrictions
// ---------------------------------------------------------------------------------------------

#[test]
fn closing_a_province_a_link_or_a_price_changes_the_route() {
    let world = two_routes(&[], &[]);
    let map = world.map();
    let (profile, pass) = (NavProfile::neutral(), Passability::new());
    let mut overrides = NavOverrides::new();
    let route = |overrides: &NavOverrides| {
        path_of(&map, &profile, &pass, overrides, 1, 4).map(|path| ids(&path))
    };
    assert_eq!(route(&overrides), Some(vec![1, 2, 4]));

    assert!(overrides.block_province(id(2)));
    assert_eq!(overrides.generation(), 1);
    assert_eq!(route(&overrides), Some(vec![1, 3, 4]));
    assert!(overrides.unblock_province(id(2)));
    assert_eq!(route(&overrides), Some(vec![1, 2, 4]));

    // Links close in both directions, whichever way they were named.
    assert!(overrides.block_edge(id(4), id(2)));
    assert_eq!(route(&overrides), Some(vec![1, 3, 4]));
    assert_eq!(
        path_of(&map, &profile, &pass, &overrides, 4, 1).map(|p| ids(&p)),
        Some(vec![4, 3, 1])
    );
    assert!(overrides.unblock_edge(id(2), id(4)));

    // A price replaces the scaled cost of the link; making the long way cheap flips the choice.
    assert!(overrides.set_edge_cost(id(3), id(1), units(1)));
    assert!(overrides.set_edge_cost(id(4), id(3), units(1)));
    let cheap = path_of(&map, &profile, &pass, &overrides, 1, 4).unwrap();
    assert_eq!(ids(&cheap), vec![1, 3, 4]);
    assert_eq!(cheap.cost, units(2));
    assert_eq!(cheap.distance, Fx::from_int(30), "distance stays geometric");

    // Closing everything leaves no route.
    overrides.block_province(id(2));
    overrides.block_province(id(3));
    assert_eq!(route(&overrides), None);
    assert!(overrides.clear());
    assert_eq!(route(&overrides), Some(vec![1, 2, 4]));
}

#[test]
fn a_mover_may_leave_a_closed_province_but_not_enter_one() {
    let world = two_routes(&[], &[]);
    let map = world.map();
    let (profile, pass) = (NavProfile::neutral(), Passability::new());
    let mut overrides = NavOverrides::new();
    overrides.block_province(id(1));
    let out = path_of(&map, &profile, &pass, &overrides, 1, 4).unwrap();
    assert_eq!(ids(&out), vec![1, 2, 4]);
    assert!(path_of(&map, &profile, &pass, &overrides, 4, 1).is_none());
    assert!(path_of(&map, &profile, &pass, &overrides, 1, 99).is_none());
    assert!(path_of(&map, &profile, &pass, &overrides, 99, 1).is_none());
    let stay = path_of(&map, &profile, &pass, &overrides, 1, 1).unwrap();
    assert_eq!((ids(&stay), stay.cost), (vec![1], 0));
}

#[test]
fn passability_restricts_provinces_transitions_terrains_and_link_kinds() {
    let provinces = vec![
        province(1, ProvinceKind::Land),
        province(2, ProvinceKind::Land),
        province(3, ProvinceKind::Water),
        province(4, ProvinceKind::Land),
        province(5, ProvinceKind::Water),
    ];
    let coast = |a, b| Link {
        flags: EdgeFlags::COAST,
        ..link(a, b, 5)
    };
    let sea = Link {
        flags: EdgeFlags::SEA,
        ..link(3, 5, 4)
    };
    let world = World::new(
        provinces,
        &[link(1, 2, 4), link(2, 4, 4), coast(1, 3), coast(3, 4), sea],
        &[(2, MOUNTAINS)],
        &[(2, 4, PASS)],
    );
    let map = world.map();
    let (profile, overrides) = (NavProfile::neutral(), NavOverrides::new());
    let route = |pass: &Passability, from: u16, to: u16| {
        path_of(&map, &profile, pass, &overrides, from, to).map(|p| ids(&p))
    };

    let open = Passability::new();
    assert_eq!(route(&open, 1, 4), Some(vec![1, 2, 4]));

    let no_mountains = Passability::new().deny_terrain(MOUNTAINS);
    assert_eq!(route(&no_mountains, 1, 4), Some(vec![1, 3, 4]));
    let no_pass = Passability::new().deny_edge_kind(PASS);
    assert_eq!(route(&no_pass, 1, 4), Some(vec![1, 3, 4]));
    let landlocked = Passability::from_mobility(Mobility::Land).deny_edge_kind(PASS);
    assert_eq!(
        route(&landlocked, 1, 4),
        None,
        "the pass was the only land link"
    );

    let no_embark = Passability::new().with_traversal(Traversal::Embark, false);
    assert_eq!(route(&no_embark, 1, 3), None);
    assert_eq!(
        route(&no_embark, 3, 1),
        Some(vec![3, 1]),
        "landing is a separate transition"
    );

    let sea_only = Passability::from_mobility(Mobility::Sea);
    assert_eq!(route(&sea_only, 3, 5), Some(vec![3, 5]));
    assert_eq!(route(&sea_only, 1, 3), None, "the origin is not enterable");
    assert!(
        shortest_path_tree(&NavQuery::new(&map, &profile, &sea_only, &overrides), id(1))
            .unwrap()
            .reachable()
            .next()
            .is_none()
    );
    assert!(!Passability::new().allows_province(ProvinceKind::Impassable));
}

// ---------------------------------------------------------------------------------------------
// The cache
// ---------------------------------------------------------------------------------------------

#[test]
fn one_tree_serves_every_destination_and_a_closure_invalidates_it() {
    let world = two_routes(&[(2, MOUNTAINS)], &[]);
    let map = world.map();
    let mut builder = NavProfile::builder();
    builder.terrains_from_attr(&world.geography, "movement_cost");
    let (profile, pass) = (builder.build(), Passability::new());
    let mut overrides = NavOverrides::new();
    let mut cache = PathCache::default();

    let ask = |cache: &mut PathCache, overrides: &NavOverrides, to: u16| {
        let query = NavQuery::new(&map, &profile, &pass, overrides);
        let cached = cache.find_path(&query, id(1), id(to));
        assert_eq!(
            cached,
            find_path(&query, id(1), id(to)),
            "cached == uncached"
        );
        cached.map(|path| ids(&path))
    };

    assert_eq!(ask(&mut cache, &overrides, 4), Some(vec![1, 3, 4]));
    assert_eq!(cache.stats().misses, 1);
    assert_eq!(ask(&mut cache, &overrides, 3), Some(vec![1, 3]));
    assert_eq!(ask(&mut cache, &overrides, 2), Some(vec![1, 2]));
    assert_eq!((cache.stats().hits, cache.stats().misses), (2, 1));

    // Closing province 3 invalidates the cached answer: the route changes and a new tree is built.
    overrides.block_province(id(3));
    assert_eq!(ask(&mut cache, &overrides, 4), Some(vec![1, 2, 4]));
    assert_eq!(cache.stats().misses, 2);
    assert_eq!(ask(&mut cache, &overrides, 3), None);

    // Reopening it returns to content seen before, so the old tree answers again.
    overrides.unblock_province(id(3));
    assert_eq!(ask(&mut cache, &overrides, 4), Some(vec![1, 3, 4]));
    assert_eq!(cache.stats().misses, 2);
    assert_eq!(cache.len(), 2);
    assert!(overrides.generation() >= 2);

    // The mover class and restriction are part of the key too.
    let other = NavProfile::neutral();
    let query = NavQuery::new(&map, &other, &pass, &overrides);
    assert_eq!(
        cache.find_path(&query, id(1), id(4)).map(|p| ids(&p)),
        Some(vec![1, 2, 4])
    );
    assert_eq!(cache.stats().misses, 3);
    let no_hills = Passability::new().deny_terrain(MOUNTAINS);
    let query = NavQuery::new(&map, &profile, &no_hills, &overrides);
    assert_eq!(
        cache.find_path(&query, id(1), id(4)).map(|p| ids(&p)),
        Some(vec![1, 3, 4])
    );
    assert_eq!(cache.stats().misses, 4);
    assert_eq!(cache.cost(&query, id(1), id(4)), Some(units(30)));
    assert_eq!(cache.distance(&query, id(1), id(4)), Some(Fx::from_int(30)));
    assert!(
        cache.tree(&query, id(99)).is_none(),
        "an unknown origin is not cached"
    );
    assert_eq!(cache.len(), 4);
    cache.clear();
    assert!(cache.is_empty());
}

#[test]
fn eviction_is_bounded_deterministic_and_never_changes_an_answer() {
    let world = two_routes(&[], &[]);
    let map = world.map();
    let (profile, pass, overrides) = (
        NavProfile::neutral(),
        Passability::new(),
        NavOverrides::new(),
    );
    let query = NavQuery::new(&map, &profile, &pass, &overrides);

    let one = tree_charge(&query);
    let run = |budget: usize| {
        let mut cache = PathCache::with_budget(budget);
        let mut answers = Vec::new();
        for origin in [1u16, 2, 3, 1, 4, 2, 1, 3] {
            for to in 1..=4u16 {
                answers.push(cache.find_path(&query, id(origin), id(to)));
            }
            assert!(cache.used_bytes() <= budget);
            assert_eq!(cache.used_bytes(), cache.len() * one);
        }
        (answers, cache.stats())
    };
    let (reference, _) = run(usize::MAX);
    // One byte short of two trees keeps one: a bound that is off by a byte shows here.
    for budget in [one, 2 * one - 1, 2 * one, 3 * one + one / 2] {
        let (answers, stats) = run(budget);
        assert_eq!(answers, reference, "budget {budget}");
        assert!(stats.evictions > 0);
        assert_eq!(run(budget).1, stats, "same calls, same statistics");
    }
    // A budget that no tree fits in keeps nothing and still answers.
    for budget in [0, one - 1] {
        let (answers, stats) = run(budget);
        assert_eq!(answers, reference, "budget {budget}");
        assert_eq!((stats.hits, stats.evictions), (0, 0));
    }
    assert_eq!(PathCache::default().budget(), parva_map::DEFAULT_BUDGET);

    // Least recently used goes first: touching 1 keeps it, so 2 is the victim.
    let mut cache = PathCache::with_budget(2 * one);
    cache.tree(&query, id(1));
    cache.tree(&query, id(2));
    cache.tree(&query, id(1));
    cache.tree(&query, id(3));
    let before = cache.stats();
    cache.tree(&query, id(1));
    assert_eq!(cache.stats().hits, before.hits + 1, "1 survived");
    cache.tree(&query, id(2));
    assert_eq!(cache.stats().misses, before.misses + 1, "2 was evicted");
    cache.clear();
    assert_eq!(cache.used_bytes(), 0);
}

/// The budget one tree of the query's map takes.
fn tree_charge(query: &NavQuery<'_>) -> usize {
    let mut cache = PathCache::with_budget(usize::MAX);
    let first = query.map().graph().provinces()[0].id;
    let tree_bytes = cache.tree(query, first).unwrap().memory_bytes();
    assert!(cache.used_bytes() > tree_bytes, "the entry is charged too");
    cache.used_bytes()
}

#[test]
fn a_tree_larger_than_the_budget_leaves_the_kept_trees_alone() {
    let small = two_routes(&[], &[]);
    let large = World::new(land(200), &[link(1, 2, 5)], &[], &[]);
    let (small_map, large_map) = (small.map(), large.map());
    let (profile, pass, overrides) = (
        NavProfile::neutral(),
        Passability::new(),
        NavOverrides::new(),
    );
    let small_query = NavQuery::new(&small_map, &profile, &pass, &overrides);
    let large_query = NavQuery::new(&large_map, &profile, &pass, &overrides);
    let budget = 2 * tree_charge(&small_query);
    assert!(tree_charge(&large_query) > budget);

    let mut cache = PathCache::with_budget(budget);
    cache.tree(&small_query, id(1));
    cache.tree(&small_query, id(2));
    assert_eq!(
        cache.find_path(&large_query, id(1), id(2)),
        find_path(&large_query, id(1), id(2))
    );
    assert_eq!((cache.len(), cache.stats().evictions), (2, 0));
    assert!(cache.used_bytes() <= budget);
}

// ---------------------------------------------------------------------------------------------
// Properties over random worlds
// ---------------------------------------------------------------------------------------------

struct Case {
    world: World,
    profile: NavProfile,
    pass: Passability,
    overrides: NavOverrides,
}

fn random_case(number: u64) -> Case {
    let mut rng = RngStream::new(number, 0, 0, 0, 0);
    let mut below = |bound: u64| rng.next_below(bound);

    let count = 5 + u16::try_from(below(8)).unwrap();
    let provinces: Vec<Province> = (1..=count)
        .map(|raw| {
            let kind = match below(10) {
                0 => ProvinceKind::Impassable,
                1 | 2 => ProvinceKind::Water,
                _ => ProvinceKind::Land,
            };
            province(raw, kind)
        })
        .collect();

    let mut links = Vec::new();
    for a in 1..=count {
        for b in a + 1..=count {
            if below(100) < 38 {
                let mut flags = EdgeFlags::BORDER;
                if below(100) < 8 {
                    flags = flags.union(EdgeFlags::BLOCKED);
                }
                links.push(Link {
                    a: id(a),
                    b: id(b),
                    // Fractional distances too: raw units between 0.5 and 30 pixels.
                    distance: Fx::from_raw(5_000 + i64::try_from(below(295_000)).unwrap()),
                    flags,
                    border_length: 1,
                });
            }
        }
    }
    let mut terrains: Vec<(u16, TerrainId)> = Vec::new();
    for raw in 1..=count {
        if below(100) < 60 {
            terrains.push((raw, TerrainId(1 + u16::try_from(below(3)).unwrap())));
        }
    }
    let mut kinds: Vec<(u16, u16, EdgeKindId)> = Vec::new();
    for link in &links {
        if below(100) < 30 {
            kinds.push((
                link.a.0,
                link.b.0,
                EdgeKindId(1 + u16::try_from(below(2)).unwrap()),
            ));
        }
    }
    let world = World::new(provinces, &links, &terrains, &kinds);

    let factors = [0u64, 250, 500, 1000, 1000, 2500, 7000, 123_456];
    let mut builder = NavProfile::builder();
    for terrain in [PLAINS, HILLS, MOUNTAINS] {
        builder.terrain(terrain, factors[usize::try_from(below(8)).unwrap()]);
    }
    for kind in [RIVER, PASS] {
        builder.edge_kind(kind, factors[usize::try_from(below(8)).unwrap()]);
    }
    for traversal in parva_map::TRAVERSALS {
        builder.traversal(traversal, factors[usize::try_from(below(8)).unwrap()]);
    }
    for raw in 1..=count {
        if below(100) < 20 {
            builder.province_entry(id(raw), below(900_000));
        }
    }
    let profile = builder.build();

    let mut pass = Passability::new();
    if below(100) < 25 {
        pass = pass.with_province_kind(ProvinceKind::Water, false);
    }
    if below(100) < 20 {
        pass = pass.with_traversal(Traversal::Embark, false);
    }
    if below(100) < 25 {
        pass = pass.deny_terrain(TerrainId(1 + u16::try_from(below(3)).unwrap()));
    }
    if below(100) < 25 {
        pass = pass.deny_edge_kind(EdgeKindId(1 + u16::try_from(below(2)).unwrap()));
    }

    let mut overrides = NavOverrides::new();
    for raw in 1..=count {
        if below(100) < 10 {
            overrides.block_province(id(raw));
        }
    }
    for link in &links {
        match below(100) {
            0..=7 => {
                overrides.block_edge(link.b, link.a);
            }
            8..=17 => {
                overrides.set_edge_cost(link.b, link.a, below(1_000_000));
            }
            _ => {}
        }
    }
    Case {
        world,
        profile,
        pass,
        overrides,
    }
}

/// An independent statement of the step rule, written against the public accessors only.
fn reference_step(case: &Case, from: u16, to: u16) -> Option<u64> {
    let graph = &case.world.graph;
    let geography = &case.world.geography;
    let edge = graph.edge(id(from), id(to))?;
    if edge.flags.contains(EdgeFlags::BLOCKED) {
        return None;
    }
    let traversal = graph.traversal(id(from), id(to))?;
    let destination = graph.province(id(to))?;
    if !case.pass.allows_traversal(traversal) || !case.pass.allows_province(destination.kind) {
        return None;
    }
    let terrain = geography.terrain_of(id(to)).map(|t| t.id);
    if terrain.is_some_and(|terrain| !case.pass.allows_terrain(terrain)) {
        return None;
    }
    let kind = geography.edge_kind_between(id(from), id(to)).map(|k| k.id);
    if kind.is_some_and(|kind| !case.pass.allows_edge_kind(kind)) {
        return None;
    }
    if case.overrides.is_province_blocked(id(to))
        || case.overrides.is_edge_blocked(id(from), id(to))
    {
        return None;
    }
    let scale = |value: u128, permille: u64| value * u128::from(permille) / 1000;
    let scaled = match case.overrides.edge_cost(id(from), id(to)) {
        Some(cost) => u128::from(cost),
        None => {
            let mut cost = u128::try_from(edge.distance.raw()).unwrap();
            cost = scale(cost, case.profile.traversal_permille(traversal));
            if let Some(terrain) = terrain {
                cost = scale(cost, case.profile.terrain_permille(terrain));
            }
            if let Some(kind) = kind {
                cost = scale(cost, case.profile.edge_kind_permille(kind));
            }
            cost
        }
    };
    let total = scaled.max(1) + u128::from(case.profile.entry_cost(id(to)));
    Some(u64::try_from(total).unwrap())
}

/// Bellman-Ford over the reference step: the cheapest cost to every province.
fn reference_costs(case: &Case, from: u16) -> Vec<Option<u64>> {
    let graph = &case.world.graph;
    let provinces = graph.provinces();
    let mut best: Vec<Option<u64>> = vec![None; provinces.len()];
    let source = graph.index_of(id(from)).unwrap();
    if !case.pass.allows_province(provinces[source].kind) {
        return best;
    }
    best[source] = Some(0);
    for _ in 0..provinces.len() {
        for (u, from_province) in provinces.iter().enumerate() {
            let Some(spent) = best[u] else { continue };
            for edge in graph.edges_of(from_province.id) {
                let Some(step) = reference_step(case, from_province.id.0, edge.to.0) else {
                    continue;
                };
                let v = graph.index_of(edge.to).unwrap();
                let candidate = spent + step;
                if best[v].is_none_or(|known| candidate < known) {
                    best[v] = Some(candidate);
                }
            }
        }
    }
    best
}

#[test]
fn cached_and_uncached_paths_are_equal_and_optimal_over_random_worlds() {
    let mut reached = 0usize;
    for number in 0..300u64 {
        let case = random_case(number);
        let map = case.world.map();
        let query = NavQuery::new(&map, &case.profile, &case.pass, &case.overrides);
        let graph = &case.world.graph;
        // Two cache sizes: one that keeps everything and one that evicts (it is thrashed below).
        let mut roomy = PathCache::default();
        let mut tight = PathCache::with_budget(tree_charge(&query));

        for source in graph.provinces() {
            let from = source.id;
            let best = reference_costs(&case, from.0);
            let tree = shortest_path_tree(&query, from).unwrap();

            for (index, target) in graph.provinces().iter().enumerate() {
                let to = target.id;
                let context = format!("case {number}, {} -> {}", from.0, to.0);
                assert_eq!(tree.cost_to(to), best[index], "{context}: cost");

                let direct = find_path(&query, from, to);
                assert_eq!(
                    direct,
                    tree.path_to(to),
                    "{context}: early stop == full tree"
                );
                assert_eq!(
                    roomy.find_path(&query, from, to),
                    direct,
                    "{context}: roomy cache"
                );
                assert_eq!(
                    tight.find_path(&query, from, to),
                    direct,
                    "{context}: tight cache"
                );

                let Some(path) = direct else {
                    assert_eq!(best[index], None, "{context}: reachable but no path");
                    continue;
                };
                reached += 1;
                assert_eq!(path.provinces.first(), Some(&from), "{context}");
                assert_eq!(path.provinces.last(), Some(&to), "{context}");

                // The route is walkable, costs what it says and is as geometrically long as it says.
                let (mut cost, mut distance) = (0u64, 0i64);
                for pair in path.provinces.windows(2) {
                    cost += reference_step(&case, pair[0].0, pair[1].0)
                        .unwrap_or_else(|| panic!("{context}: illegal step {pair:?}"));
                    distance += graph.edge(pair[0], pair[1]).unwrap().distance.raw();
                }
                assert_eq!(cost, path.cost, "{context}: summed cost");
                assert_eq!(distance, path.distance.raw(), "{context}: summed distance");

                // Tie-break: at every node of the route the predecessor is the lowest id among
                // all that reach it at the optimal cost.
                for pair in path.provinces.windows(2) {
                    let (before, here) = (pair[0], pair[1]);
                    let here_index = graph.index_of(here).unwrap();
                    for candidate in graph.provinces() {
                        let c = graph.index_of(candidate.id).unwrap();
                        let optimal = best[c]
                            .zip(reference_step(&case, candidate.id.0, here.0))
                            .is_some_and(|(spent, step)| Some(spent + step) == best[here_index]);
                        if optimal {
                            assert!(
                                before <= candidate.id,
                                "{context}: {} precedes {} but {} ties",
                                before.0,
                                here.0,
                                candidate.id.0
                            );
                        }
                    }
                }
            }
        }

        // Thrash the one-tree cache: destination-first order swaps the origin on every query, so
        // each tree is evicted and rebuilt many times and must answer exactly as before.
        let before = tight.stats();
        for target in graph.provinces() {
            for source in graph.provinces() {
                assert_eq!(
                    tight.find_path(&query, source.id, target.id),
                    find_path(&query, source.id, target.id),
                    "case {number}, {} -> {}: rebuilt after eviction",
                    source.id.0,
                    target.id.0
                );
            }
        }
        let after = tight.stats();
        let provinces = u64::try_from(graph.province_count()).unwrap();
        assert_eq!(tight.len(), 1, "case {number}");
        assert!(
            after.evictions - before.evictions >= provinces * (provinces - 1),
            "case {number}: expected eviction on every origin change, got {after:?}"
        );
        assert!(
            after.misses - before.misses >= provinces * (provinces - 1),
            "case {number}: evicted trees must be rebuilt, got {after:?}"
        );
    }
    assert!(
        reached > 1000,
        "the cases must actually route things (got {reached})"
    );
}

#[test]
fn a_neutral_weighted_search_matches_the_plain_shortest_path() {
    for number in 0..300u64 {
        let case = random_case(number);
        let map = case.world.map();
        let (profile, overrides) = (NavProfile::neutral(), NavOverrides::new());
        let graph = &case.world.graph;
        for mobility in [Mobility::Land, Mobility::Sea, Mobility::Any] {
            let pass = Passability::from_mobility(mobility);
            let query = NavQuery::new(&map, &profile, &pass, &overrides);
            for from in graph.provinces() {
                for to in graph.provinces() {
                    let plain = shortest_path(graph, from.id, to.id, mobility);
                    let weighted = find_path(&query, from.id, to.id);
                    assert_eq!(
                        plain.as_ref().map(|p| &p.provinces),
                        weighted.as_ref().map(|p| &p.provinces),
                        "case {number} {mobility:?}: {} -> {}",
                        from.id.0,
                        to.id.0
                    );
                    if let (Some(plain), Some(weighted)) = (plain, weighted) {
                        assert_eq!(plain.distance, weighted.distance);
                        assert_eq!(i64::try_from(weighted.cost).unwrap(), plain.distance.raw());
                    }
                }
            }
        }
    }
}

#[test]
fn the_cache_key_follows_content_not_construction_order() {
    let world = two_routes(&[], &[]);
    let map = world.map();
    let (profile, pass) = (NavProfile::neutral(), Passability::new());

    let mut one = NavOverrides::new();
    one.block_province(id(2));
    one.set_edge_cost(id(1), id(3), 5);
    let mut two = NavOverrides::new();
    two.set_edge_cost(id(3), id(1), 9);
    two.block_province(id(9));
    two.set_edge_cost(id(3), id(1), 5);
    two.unblock_province(id(9));
    two.block_province(id(2));
    assert_eq!(one.fingerprint(), two.fingerprint());

    let mut cache = PathCache::default();
    let first = cache.find_path(&NavQuery::new(&map, &profile, &pass, &one), id(1), id(4));
    let second = cache.find_path(&NavQuery::new(&map, &profile, &pass, &two), id(1), id(4));
    assert_eq!(first, second);
    assert_eq!((cache.stats().hits, cache.stats().misses), (1, 1));
}

/// Applies one random change to the game state: closes or reopens a province or a link,
/// reprices a link (often one that already has a price) or clears everything.
fn mutate(overrides: &mut NavOverrides, graph: &MapGraph, rng: &mut RngStream) {
    let count = u64::try_from(graph.province_count()).unwrap();
    let a = graph.provinces()[usize::try_from(rng.next_below(count)).unwrap()].id;
    let neighbours = graph.edges_of(a);
    let b = if neighbours.is_empty() {
        a
    } else {
        let pick = rng.next_below(u64::try_from(neighbours.len()).unwrap());
        neighbours[usize::try_from(pick).unwrap()].to
    };
    match rng.next_below(10) {
        0 => {
            overrides.block_province(a);
        }
        1 => {
            overrides.unblock_province(a);
        }
        2 => {
            overrides.block_edge(a, b);
        }
        3 => {
            overrides.unblock_edge(b, a);
        }
        4..=6 => {
            overrides.set_edge_cost(a, b, rng.next_below(2_000_000));
        }
        7 => {
            overrides.clear_edge_cost(b, a);
        }
        8 if rng.next_below(4) == 0 => {
            overrides.clear();
        }
        _ => {}
    }
}

#[test]
fn the_cache_never_serves_a_stale_tree_while_the_state_changes() {
    let mut changed = 0usize;
    for number in 0..200u64 {
        let case = random_case(number);
        let map = case.world.map();
        let graph = &case.world.graph;
        let mut rng = RngStream::new(number, 1, 0, 0, 0);
        let profiles = [
            case.profile.clone(),
            NavProfile::neutral(),
            random_case(number + 1000).profile,
        ];
        let passes = [
            case.pass.clone(),
            Passability::new(),
            Passability::new().deny_terrain(HILLS),
        ];
        let mut overrides = case.overrides.clone();
        // A cache that keeps everything and one so small it keeps evicting.
        let mut roomy = PathCache::default();
        let one = tree_charge(&NavQuery::new(&map, &profiles[0], &passes[0], &overrides));
        let mut tight = PathCache::with_budget(2 * one);
        let count = u64::try_from(graph.province_count()).unwrap();

        for step in 0..60 {
            let before = overrides.fingerprint();
            mutate(&mut overrides, graph, &mut rng);
            if overrides.fingerprint() != before {
                changed += 1;
            }
            let profile = &profiles[usize::try_from(rng.next_below(3)).unwrap()];
            let pass = &passes[usize::try_from(rng.next_below(3)).unwrap()];
            let query = NavQuery::new(&map, profile, pass, &overrides);
            for _ in 0..4 {
                let pick = |rng: &mut RngStream| {
                    graph.provinces()[usize::try_from(rng.next_below(count)).unwrap()].id
                };
                let (from, to) = (pick(&mut rng), pick(&mut rng));
                let fresh = find_path(&query, from, to);
                assert_eq!(
                    roomy.find_path(&query, from, to),
                    fresh,
                    "case {number}, step {step}: roomy cache is stale for {} -> {}",
                    from.0,
                    to.0
                );
                assert_eq!(
                    tight.find_path(&query, from, to),
                    fresh,
                    "case {number}, step {step}: tight cache is stale for {} -> {}",
                    from.0,
                    to.0
                );
            }
        }
        assert!(tight.used_bytes() <= tight.budget(), "case {number}");
        assert!(tight.stats().evictions > 0, "case {number}");
    }
    assert!(
        changed > 2000,
        "the state must really change (got {changed})"
    );
}

#[test]
fn repricing_a_link_changes_the_fingerprint_and_the_cached_route() {
    let world = two_routes(&[], &[]);
    let map = world.map();
    let (profile, pass) = (NavProfile::neutral(), Passability::new());
    let mut overrides = NavOverrides::new();
    let mut cache = PathCache::default();
    let mut seen = Vec::new();

    // The same link at three different prices: three digests, and the route follows the price.
    for (price, expected) in [
        (units(5), vec![1, 3, 4]),
        (units(1), vec![1, 3, 4]),
        (units(40), vec![1, 2, 4]),
    ] {
        overrides.set_edge_cost(id(3), id(1), price);
        overrides.set_edge_cost(id(3), id(4), units(1));
        assert!(!seen.contains(&overrides.fingerprint()), "price {price}");
        seen.push(overrides.fingerprint());
        let query = NavQuery::new(&map, &profile, &pass, &overrides);
        let cached = cache.find_path(&query, id(1), id(4)).unwrap();
        assert_eq!(ids(&cached), expected, "price {price}");
        assert_eq!(Some(cached), find_path(&query, id(1), id(4)));
    }
    assert_eq!(cache.stats().misses, 3, "every price needs its own tree");
}
