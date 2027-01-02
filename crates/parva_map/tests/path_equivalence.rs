//! Every way of searching gives the answer of the plain search the crate started with.
//!
//! [`reference`] is that search: a binary heap, fresh arrays, and the price of each step
//! worked out from the public data of the inputs. It is kept here as the definition of the
//! answer, tie-break included, and shares no code with the crate. The worlds are random and
//! pure functions of their number: small grids with water, impassable land, closures,
//! repricings, and so few distinct distances that routes of equal cost are the rule.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use parva_det::{Fx, RngStream};
use parva_map::{
    EdgeFlags, EdgeKind, EdgeKindId, EdgeKindLink, Geography, GeographyData, Link, Lookup,
    MapGraph, Mobility, NavMap, NavOverrides, NavProfile, NavQuery, PERMILLE_ONE, Passability,
    PathCache, PathScratch, Province, ProvinceId, ProvinceKind, Region, RegionId, Terrain,
    TerrainId, Traversal, WeightedPath, find_path, shortest_path_tree, solve,
};

const WORLDS: u64 = 125;
const QUERIES_PER_WORLD: u64 = 96;

fn draw(rng: &mut RngStream, bound: usize) -> usize {
    usize::try_from(rng.next_below(u64::try_from(bound).unwrap())).unwrap()
}

// ---------------------------------------------------------------------------------------------
// Random worlds
// ---------------------------------------------------------------------------------------------

struct World {
    graph: MapGraph,
    geography: Geography,
    profile: NavProfile,
    passability: Passability,
    overrides: NavOverrides,
}

/// A grid `width` wide with some diagonals, ids `1..`.
fn grid(rng: &mut RngStream, width: usize, height: usize) -> (MapGraph, Vec<(u16, u16)>) {
    let id = |x: usize, y: usize| u16::try_from(y * width + x + 1).unwrap();
    // Most worlds have water and walls; some are open land, where ties are densest.
    let water = rng.next_below(3) * 8;
    let provinces = (0..width * height)
        .map(|index| {
            let kind = match rng.next_below(100) {
                roll if roll < water => ProvinceKind::Water,
                roll if roll < water + 5 => ProvinceKind::Impassable,
                _ => ProvinceKind::Land,
            };
            let raw = u16::try_from(index + 1).unwrap();
            Province {
                id: ProvinceId(raw),
                key: format!("p{raw}"),
                kind,
                center: [i32::from(raw), 0],
                aabb: [i32::from(raw), 0, i32::from(raw), 0],
                pixel_count: 1,
            }
        })
        .collect();
    let mut pairs = Vec::new();
    for y in 0..height {
        for x in 0..width {
            if x + 1 < width {
                pairs.push((id(x, y), id(x + 1, y)));
            }
            if y + 1 < height {
                pairs.push((id(x, y), id(x, y + 1)));
                if x + 1 < width && rng.chance(1, 5) {
                    pairs.push((id(x, y), id(x + 1, y + 1)));
                }
            }
        }
    }
    // One, two or many distinct distances.
    let lengths = [1, 1, 2, 9][draw(rng, 4)];
    let links: Vec<Link> = pairs
        .iter()
        .map(|&(a, b)| Link {
            a: ProvinceId(a),
            b: ProvinceId(b),
            distance: Fx::from_int(1 + i64::try_from(draw(rng, lengths)).unwrap()),
            flags: if rng.chance(1, 40) {
                EdgeFlags::BLOCKED
            } else {
                EdgeFlags::LAND
            },
            border_length: 1,
        })
        .collect();
    (MapGraph::from_links(provinces, &links).unwrap(), pairs)
}

fn geography(rng: &mut RngStream, graph: &MapGraph, pairs: &[(u16, u16)]) -> Geography {
    let terrain = |raw: u16| Terrain {
        id: TerrainId(raw),
        key: format!("t{raw}"),
        attrs: Vec::new(),
    };
    let kind = |raw: u16| EdgeKind {
        id: EdgeKindId(raw),
        key: format!("k{raw}"),
        attrs: Vec::new(),
    };
    let data = GeographyData {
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
        terrains: vec![terrain(1), terrain(2), terrain(3)],
        province_terrains: graph
            .provinces()
            .iter()
            .filter_map(|province| {
                let raw = u16::try_from(draw(rng, 4)).unwrap();
                (raw != 0).then_some((province.id, TerrainId(raw)))
            })
            .collect(),
        edge_kinds: vec![kind(1), kind(2)],
        edge_kind_links: pairs
            .iter()
            .filter(|_| rng.chance(1, 6))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|&(a, b)| EdgeKindLink {
                a: ProvinceId(a),
                b: ProvinceId(b),
                kind: EdgeKindId(1 + u16::from(rng.chance(1, 2))),
            })
            .collect(),
        features: Vec::new(),
        georef: None,
    };
    Geography::new(data, graph).unwrap()
}

fn world(number: u64) -> World {
    let mut rng = RngStream::new(0x5EED, number, 1, 0, 0);
    // A few large worlds, so that the queue of the search sees a wide spread of costs.
    let (width, height) = if number % 25 == 24 {
        (45, 40)
    } else {
        (2 + draw(&mut rng, 13), 2 + draw(&mut rng, 11))
    };
    let (graph, pairs) = grid(&mut rng, width, height);
    let geography = geography(&mut rng, &graph, &pairs);

    let mut profile = NavProfile::builder();
    if rng.chance(1, 2) {
        let factors = [500, 1000, 1000, 2000, 3000, 0];
        for raw in 1..=3 {
            profile.terrain(TerrainId(raw), factors[draw(&mut rng, factors.len())]);
        }
        for raw in 1..=2 {
            profile.edge_kind(EdgeKindId(raw), factors[draw(&mut rng, factors.len())]);
        }
        profile.traversal(Traversal::Sea, factors[draw(&mut rng, factors.len())]);
        profile.traversal(Traversal::Embark, 2000);
        for _ in 0..width {
            let province = ProvinceId(u16::try_from(1 + draw(&mut rng, width * height)).unwrap());
            profile.province_entry(province, rng.next_below(3) * 10_000);
        }
    }

    let mobility = [Mobility::Land, Mobility::Sea, Mobility::Any, Mobility::Any][draw(&mut rng, 4)];
    let mut passability = Passability::from_mobility(mobility);
    if rng.chance(1, 5) {
        passability = passability.deny_terrain(TerrainId(3));
    }
    if rng.chance(1, 5) {
        passability = passability.deny_edge_kind(EdgeKindId(2));
    }
    if rng.chance(1, 8) {
        passability = passability.with_traversal(Traversal::Disembark, false);
    }

    let mut overrides = NavOverrides::new();
    if rng.chance(3, 4) {
        for _ in 0..width * height / 10 {
            let province = ProvinceId(u16::try_from(1 + draw(&mut rng, width * height)).unwrap());
            overrides.block_province(province);
        }
        for _ in 0..pairs.len() / 10 {
            let (a, b) = pairs[draw(&mut rng, pairs.len())];
            let (a, b) = (ProvinceId(a), ProvinceId(b));
            match rng.next_below(3) {
                0 => {
                    overrides.block_edge(a, b);
                }
                // Prices that saturate a route cost.
                1 if number % 10 == 3 => {
                    overrides.set_edge_cost(a, b, u64::MAX - rng.next_below(3) * 50_000);
                }
                _ => {
                    overrides.set_edge_cost(a, b, rng.next_below(4) * 10_000);
                }
            }
        }
    }
    World {
        graph,
        geography,
        profile: profile.build(),
        passability,
        overrides,
    }
}

// ---------------------------------------------------------------------------------------------
// The reference
// ---------------------------------------------------------------------------------------------

fn scale(value: u64, permille: u64) -> u64 {
    let scaled = u128::from(value) * u128::from(permille) / u128::from(PERMILLE_ONE);
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

fn step(world: &World, from: usize, edge: usize, to: usize) -> Option<u64> {
    let provinces = world.graph.provinces();
    let link = &world.graph.edges()[edge];
    let traversal = Traversal::between(
        provinces[from].kind,
        provinces[to].kind,
        link.flags.contains(EdgeFlags::BLOCKED),
    )?;
    let pass = &world.passability;
    if !pass.allows_traversal(traversal) || !pass.allows_province(provinces[to].kind) {
        return None;
    }
    let (from_id, to_id) = (provinces[from].id, provinces[to].id);
    let terrain = world.geography.terrain_of(to_id).map(|terrain| terrain.id);
    if terrain.is_some_and(|terrain| !pass.allows_terrain(terrain)) {
        return None;
    }
    let kind = world
        .geography
        .edge_kind_between(from_id, to_id)
        .map(|kind| kind.id);
    if kind.is_some_and(|kind| !pass.allows_edge_kind(kind)) {
        return None;
    }
    if world.overrides.is_province_blocked(to_id) || world.overrides.is_edge_blocked(from_id, to_id)
    {
        return None;
    }
    let scaled = world
        .overrides
        .edge_cost(from_id, to_id)
        .unwrap_or_else(|| {
            let profile = &world.profile;
            let mut cost = u64::try_from(link.distance.raw()).unwrap_or(u64::MAX);
            cost = scale(cost, profile.traversal_permille(traversal));
            if let Some(terrain) = terrain {
                cost = scale(cost, profile.terrain_permille(terrain));
            }
            if let Some(kind) = kind {
                cost = scale(cost, profile.edge_kind_permille(kind));
            }
            cost
        });
    Some(
        scaled
            .max(1)
            .saturating_add(world.profile.entry_cost(to_id)),
    )
}

struct Reference {
    cost: Vec<u64>,
    distance: Vec<i64>,
    predecessor: Vec<usize>,
    /// Whether two predecessors offered the province its cheapest cost.
    tied: Vec<bool>,
}

/// The whole tree from the province at index `source`.
fn reference(world: &World, source: usize) -> Reference {
    let provinces = world.graph.provinces();
    let offsets = world.graph.offsets();
    let count = provinces.len();
    let mut out = Reference {
        cost: vec![u64::MAX; count],
        distance: vec![0; count],
        predecessor: vec![usize::MAX; count],
        tied: vec![false; count],
    };
    if !world.passability.allows_province(provinces[source].kind) {
        return out;
    }
    let mut settled = vec![false; count];
    let mut heap = BinaryHeap::new();
    out.cost[source] = 0;
    heap.push(Reverse((0u64, source)));
    while let Some(Reverse((spent, node))) = heap.pop() {
        if settled[node] {
            continue;
        }
        settled[node] = true;
        let first = offsets[node] as usize;
        for edge in first..offsets[node + 1] as usize {
            let link = &world.graph.edges()[edge];
            let next = world.graph.index_of(link.to).unwrap();
            if settled[next] {
                continue;
            }
            let Some(step) = step(world, node, edge, next) else {
                continue;
            };
            let candidate = spent.saturating_add(step);
            if candidate == u64::MAX {
                continue;
            }
            let travelled = out.distance[node].saturating_add(link.distance.raw());
            if candidate < out.cost[next] {
                out.cost[next] = candidate;
                out.distance[next] = travelled;
                out.predecessor[next] = node;
                out.tied[next] = false;
                heap.push(Reverse((candidate, next)));
            } else if candidate == out.cost[next] {
                out.tied[next] = true;
                if node < out.predecessor[next] {
                    out.distance[next] = travelled;
                    out.predecessor[next] = node;
                }
            }
        }
    }
    out
}

impl Reference {
    fn path(&self, graph: &MapGraph, target: usize) -> Option<WeightedPath> {
        if self.cost[target] == u64::MAX {
            return None;
        }
        let provinces = graph.provinces();
        let mut index = target;
        let mut route = vec![provinces[index].id];
        while self.predecessor[index] != usize::MAX {
            index = self.predecessor[index];
            route.push(provinces[index].id);
        }
        route.reverse();
        Some(WeightedPath {
            provinces: route,
            cost: self.cost[target],
            distance: Fx::from_raw(self.distance[target]),
        })
    }

    fn has_a_tie_on_the_way_to(&self, target: usize) -> bool {
        let mut index = target;
        while index != usize::MAX {
            if self.tied[index] {
                return true;
            }
            index = self.predecessor[index];
        }
        false
    }
}

// ---------------------------------------------------------------------------------------------
// The comparison
// ---------------------------------------------------------------------------------------------

/// One cost asked the way a game with a shared cache asks it.
fn ask(
    cache: &mut PathCache,
    scratch: &mut PathScratch,
    query: &NavQuery<'_>,
    from: ProvinceId,
    to: ProvinceId,
) -> Option<u64> {
    match cache.lookup(query, from, to) {
        Lookup::Cost(cost) => cost,
        Lookup::Search(job) => {
            let answer = solve(&job, scratch);
            cache.absorb(answer)
        }
    }
}

/// The charge of one tree of `query`'s map.
fn tree_charge(query: &NavQuery<'_>) -> usize {
    let mut cache = PathCache::with_budget(usize::MAX);
    cache.tree(query, query.map().graph().provinces()[0].id);
    cache.used_bytes()
}

#[test]
fn every_search_agrees_with_the_reference_over_ten_thousand_queries() {
    // Kept across the worlds, whose sizes differ: nothing of one may reach another.
    let mut scratch = PathScratch::new();
    let mut trees = PathCache::default();
    let mut roomy = PathCache::default();
    let mut none = PathCache::with_budget(0);
    let (mut queries, mut routes, mut ties, mut closed) = (0u32, 0u32, 0u32, 0u32);

    for number in 0..WORLDS {
        let world = world(number);
        let map = NavMap::new(&world.graph, &world.geography);
        let query = NavQuery::new(&map, &world.profile, &world.passability, &world.overrides);
        let mut tight = PathCache::with_budget(2 * tree_charge(&query));
        let provinces = world.graph.provinces();
        let mut rng = RngStream::new(0x5EED, number, 2, 0, 0);
        // Few origins, so that some are asked twice and again.
        let origins: Vec<usize> = (0..16).map(|_| draw(&mut rng, provinces.len())).collect();
        let mut known = BTreeMap::new();

        for asked in 0..QUERIES_PER_WORLD {
            let source = if rng.chance(1, 2) {
                origins[draw(&mut rng, origins.len())]
            } else {
                draw(&mut rng, provinces.len())
            };
            let target = draw(&mut rng, provinces.len());
            let (from, to) = (provinces[source].id, provinces[target].id);
            let (expected, tree) = known.entry(source).or_insert_with(|| {
                (
                    reference(&world, source),
                    shortest_path_tree(&query, from).unwrap(),
                )
            });
            let path = expected.path(&world.graph, target);
            let cost = path.as_ref().map(|path| path.cost);
            let context = format!("world {number}, query {asked}: {from:?} -> {to:?}");

            assert_eq!(find_path(&query, from, to), path, "early stop, {context}");
            assert_eq!(tree.path_to(to), path, "whole tree, {context}");
            assert_eq!(trees.find_path(&query, from, to), path, "cache, {context}");
            assert_eq!(trees.cost(&query, from, to), cost, "cache, {context}");
            assert_eq!(
                trees.distance(&query, from, to),
                path.as_ref().map(|path| path.distance),
                "cache, {context}"
            );
            for (name, cache) in [
                ("roomy", &mut roomy),
                ("tight", &mut tight),
                ("no budget", &mut none),
            ] {
                let found = ask(cache, &mut scratch, &query, from, to);
                assert_eq!(found, cost, "{name} lookup, {context}");
            }

            queries += 1;
            routes += u32::from(path.is_some());
            ties += u32::from(path.is_some() && expected.has_a_tie_on_the_way_to(target));
            closed += u32::from(path.is_some() && !world.overrides.is_empty());
        }
        // The trees the jobs built are the trees the cache builds itself.
        for &source in &origins {
            let from = provinces[source].id;
            let expected = reference(&world, source);
            let kept = roomy.tree(&query, from).unwrap();
            for (target, province) in provinces.iter().enumerate() {
                assert_eq!(
                    kept.path_to(province.id),
                    expected.path(&world.graph, target),
                    "kept tree, world {number}: {from:?} -> {:?}",
                    province.id
                );
            }
        }
    }

    println!("{queries} queries, {routes} routes, {ties} with a tie, {closed} under overrides");
    // The worlds must go on exercising what they are here for.
    assert!(queries >= 10_000, "{queries}");
    assert!(routes > 5_000, "{routes}");
    assert!(ties > 1_000, "{ties}");
    assert!(closed > 2_000, "{closed}");
    assert!(roomy.stats().hits > 500, "{:?}", roomy.stats());
    assert_eq!(none.len(), 0);
}

/// Closes, reopens or reprices something of `world`.
fn change_the_state(world: &mut World, rng: &mut RngStream) {
    let provinces = world.graph.provinces();
    let province = provinces[draw(rng, provinces.len())].id;
    let links = world.graph.edges_of(province);
    let other = links[draw(rng, links.len())].to;
    let overrides = &mut world.overrides;
    match rng.next_below(6) {
        0 => {
            overrides.block_province(province);
        }
        1 => {
            overrides.block_edge(province, other);
        }
        2 => {
            overrides.set_edge_cost(province, other, 1);
        }
        3 => {
            overrides.set_edge_cost(province, other, rng.next_below(9) * 40_000);
        }
        // Back to a state the cache may still hold trees of.
        4 => {
            overrides.clear();
        }
        _ => {
            overrides.unblock_province(province);
            overrides.unblock_edge(province, other);
            overrides.clear_edge_cost(province, other);
        }
    }
}

#[test]
fn a_lookup_never_answers_from_before_a_closure_or_a_new_price() {
    let mut scratch = PathScratch::new();
    let (mut new_states, mut changed) = (0u32, 0u32);
    for number in 0..20 {
        let mut world = world(number);
        let mut rng = RngStream::new(0x5EED, number, 5, 0, 0);
        // One cache for the whole life of the map; the origins stay, the state does not.
        let mut cache = PathCache::default();
        let mut seen = BTreeSet::new();
        let open: Vec<usize> = (0..world.graph.provinces().len())
            .filter(|&index| world.graph.provinces()[index].kind == ProvinceKind::Land)
            .collect();
        if open.is_empty() {
            continue;
        }
        world.passability = Passability::new();
        let origins = [open[0], open[open.len() / 2]];
        let targets: Vec<usize> = (0..6).map(|_| open[draw(&mut rng, open.len())]).collect();
        let mut before: Vec<Option<u64>> = Vec::new();

        for state in 0..40 {
            change_the_state(&mut world, &mut rng);
            let new = seen.insert(world.overrides.fingerprint());
            let map = NavMap::new(&world.graph, &world.geography);
            let query = NavQuery::new(&map, &world.profile, &world.passability, &world.overrides);
            let mut now = Vec::new();
            for origin in origins {
                let from = world.graph.provinces()[origin].id;
                let expected = reference(&world, origin);
                let stats = cache.stats();
                // In a new state the first question stops early, the second builds the
                // tree and the rest read it.
                for &target in &targets {
                    let to = world.graph.provinces()[target].id;
                    let cost = expected.path(&world.graph, target).map(|path| path.cost);
                    let found = ask(&mut cache, &mut scratch, &query, from, to);
                    assert_eq!(
                        found, cost,
                        "world {number}, state {state}: {from:?} -> {to:?}"
                    );
                    now.push(cost);
                }
                if new {
                    new_states += 1;
                    assert_eq!(cache.stats().misses - stats.misses, 2);
                    assert_eq!(cache.stats().hits - stats.hits, 4);
                }
            }
            changed += u32::from(!before.is_empty() && before != now);
            before = now;
        }
    }
    // Without answers that differ from the state before, a stale one would go unnoticed.
    assert!(new_states > 500, "{new_states}");
    assert!(changed > 100, "{changed}");
}

#[test]
fn jobs_may_run_late_in_any_order_and_at_the_same_time() {
    let world = world(24);
    let map = NavMap::new(&world.graph, &world.geography);
    let query = NavQuery::new(&map, &world.profile, &world.passability, &world.overrides);
    let provinces = world.graph.provinces();
    let mut rng = RngStream::new(0x5EED, 24, 3, 0, 0);
    // Four origins asked again and again before any answer comes back.
    let pairs: Vec<(ProvinceId, ProvinceId)> = (0..24)
        .map(|number| {
            let from = provinces[(number % 4) * 97].id;
            (from, provinces[draw(&mut rng, provinces.len())].id)
        })
        .collect();

    let mut cache = PathCache::default();
    let jobs: Vec<_> = pairs
        .iter()
        .map(|&(from, to)| match cache.lookup(&query, from, to) {
            Lookup::Search(job) => job,
            Lookup::Cost(cost) => panic!("nothing is kept yet, got {cost:?}"),
        })
        .collect();
    let mut answers: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = jobs
            .iter()
            .enumerate()
            .rev()
            .map(|(number, job)| scope.spawn(move || (number, solve(job, &mut PathScratch::new()))))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect()
    });
    answers.sort_by_key(|&(number, _)| number % 7);

    for (number, answer) in answers {
        let (from, to) = pairs[number];
        let expected = find_path(&query, from, to).map(|path| path.cost);
        assert_eq!(cache.absorb(answer), expected, "{from:?} -> {to:?}");
    }
    assert!(cache.len() <= 4, "one tree per origin: {}", cache.len());
    assert_eq!(cache.used_bytes(), cache.len() * tree_charge(&query));
}

#[test]
fn the_first_question_of_an_origin_searches_only_as_far_as_it_must() {
    let mut rng = RngStream::new(0x5EED, 0, 4, 0, 0);
    let (width, height) = (60, 60);
    let (graph, pairs) = grid(&mut rng, width, height);
    let geography = geography(&mut rng, &graph, &pairs);
    let map = NavMap::new(&graph, &geography);
    let profile = NavProfile::neutral();
    let passability = Passability::new();
    let overrides = NavOverrides::new();
    let query = NavQuery::new(&map, &profile, &passability, &overrides);
    // A land province in the middle of the grid and one next to it.
    let from = graph.provinces()[30 * width + 30..]
        .iter()
        .find(|province| province.kind == ProvinceKind::Land)
        .unwrap()
        .id;
    let near = graph
        .edges_of(from)
        .iter()
        .find(|edge| find_path(&query, from, edge.to).is_some_and(|path| path.provinces.len() == 2))
        .unwrap()
        .to;
    let whole = u64::try_from(
        shortest_path_tree(&query, from)
            .unwrap()
            .reachable()
            .count(),
    )
    .unwrap();
    assert!(whole > 1_000, "{whole}");

    let mut scratch = PathScratch::new();
    let mut cache = PathCache::default();
    let mut work = |cache: &mut PathCache, to: ProvinceId| {
        let before = cache.settled();
        let found = ask(cache, &mut scratch, &query, from, to);
        assert_eq!(found, find_path(&query, from, to).map(|path| path.cost));
        cache.settled() - before
    };

    let first = work(&mut cache, near);
    assert!(first < 100, "{first}");
    assert_eq!(cache.len(), 0, "one question keeps no tree");
    assert_eq!(work(&mut cache, near), whole, "the second builds it");
    assert_eq!(cache.len(), 1);
    assert_eq!(work(&mut cache, near), 0, "the third reads it");
    assert_eq!((cache.stats().hits, cache.stats().misses), (1, 2));

    let mut small = PathCache::with_budget(16);
    for _ in 0..3 {
        assert_eq!(work(&mut small, near), first, "no tree would fit");
    }
    assert!(small.is_empty());
}
