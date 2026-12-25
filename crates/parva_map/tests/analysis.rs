//! The map analysis functions against brute force over random worlds, and their edge cases.
//!
//! Cases are drawn from `parva_det`'s stateless generator, like those of `nav.rs`: every case
//! is a pure function of its number and a failure names it.

use parva_det::{Fx, RngStream};
use parva_map::{
    AnalysisError, EdgeFlags, Geography, Link, MapGraph, Mobility, NavMap, NavOverrides,
    NavProfile, NavQuery, Passability, PixelBox, Province, ProvinceId, ProvinceKind, Traversal,
    components, distance_field, shortest_path_tree, within_box, within_hops,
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

/// A chain 1 - 2 - ... - `count` of land provinces, every link `distance` long.
fn chain(count: u16, distance: i64) -> MapGraph {
    let provinces = (1..=count)
        .map(|raw| province(raw, ProvinceKind::Land, [i32::from(raw), 0]))
        .collect();
    let links: Vec<Link> = (1..count).map(|a| link(a, a + 1, distance)).collect();
    MapGraph::from_links(provinces, &links).unwrap()
}

struct Case {
    graph: MapGraph,
    geography: Geography,
    profile: NavProfile,
    pass: Passability,
    overrides: NavOverrides,
}

/// A random world. Distances are small whole numbers, so equal costs are common. Ids have
/// gaps, so an id is never its own dense index.
fn random_case(number: u64) -> Case {
    let mut rng = RngStream::new(number, 0, 0, 0, 0);
    let mut below = |bound: u64| rng.next_below(bound);

    let count = 4 + u16::try_from(below(14)).unwrap();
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

    let density = 10 + below(30);
    let mut links = Vec::new();
    for (position, &a) in ids.iter().enumerate() {
        for &b in &ids[position + 1..] {
            if below(100) < density {
                let mut next = link(a, b, 1 + i64::try_from(below(3)).unwrap());
                if below(100) < 10 {
                    next.flags = next.flags.union(EdgeFlags::BLOCKED);
                }
                links.push(next);
            }
        }
    }
    let graph = MapGraph::from_links(provinces, &links).unwrap();
    let geography = Geography::legacy(&graph);

    let mut builder = NavProfile::builder();
    if below(100) < 50 {
        builder
            .traversal(Traversal::Embark, 2000)
            .traversal(Traversal::Sea, 500);
    }
    for &raw in &ids {
        if below(100) < 15 {
            builder.province_entry(id(raw), 10_000 * (1 + below(3)));
        }
    }
    let profile = builder.build();

    let mut pass = Passability::new();
    if below(100) < 20 {
        pass = Passability::from_mobility(Mobility::Land);
    }
    if below(100) < 20 {
        pass = pass.with_traversal(Traversal::Disembark, false);
    }

    let mut overrides = NavOverrides::new();
    for &raw in &ids {
        if below(100) < 8 {
            overrides.block_province(id(raw));
        }
    }
    for link in &links {
        match below(100) {
            0..=6 => {
                overrides.block_edge(link.a, link.b);
            }
            7..=14 => {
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

fn ids_of(graph: &MapGraph) -> Vec<ProvinceId> {
    graph
        .provinces()
        .iter()
        .map(|province| province.id)
        .collect()
}

fn pick(rng: &mut RngStream, from: &[ProvinceId]) -> ProvinceId {
    let index = rng.next_below(u64::try_from(from.len()).unwrap());
    from[usize::try_from(index).unwrap()]
}

/// Whether the map itself lets a mover cross the link.
fn crossable(graph: &MapGraph, from: ProvinceId, to: ProvinceId) -> bool {
    graph.traversal(from, to).is_some()
}

// ---------------------------------------------------------------------------------------------
// Distance field
// ---------------------------------------------------------------------------------------------

#[test]
fn a_distance_field_equals_the_best_of_one_search_per_source() {
    let (mut reached, mut unreached, mut tied, mut limited) = (0u32, 0u32, 0u32, 0u32);
    for number in 0..500u64 {
        let case = random_case(number);
        let map = NavMap::new(&case.graph, &case.geography);
        let query = NavQuery::new(&map, &case.profile, &case.pass, &case.overrides);
        let ids = ids_of(&case.graph);
        let mut rng = RngStream::new(number, 1, 0, 0, 0);
        let sources: Vec<ProvinceId> = (0..rng.next_below(5))
            .map(|_| pick(&mut rng, &ids))
            .collect();
        let limit = (rng.next_below(2) == 0).then(|| rng.next_below(120_000));
        let trees: Vec<_> = sources
            .iter()
            .map(|&source| (source, shortest_path_tree(&query, source).unwrap()))
            .collect();

        let field = distance_field(&query, &sources, limit).unwrap();
        let mut expected = Vec::new();
        for &to in &ids {
            let mut best: Option<(u64, ProvinceId)> = None;
            let mut equal = false;
            for (source, tree) in &trees {
                let Some(cost) = tree.cost_to(to) else {
                    continue;
                };
                equal |= best.is_some_and(|(known, other)| known == cost && other != *source);
                if best.is_none_or(|known| (cost, *source) < known) {
                    best = Some((cost, *source));
                }
            }
            if best
                .zip(limit)
                .is_some_and(|((cost, _), limit)| cost > limit)
            {
                best = None;
                limited += 1;
            }
            tied += u32::from(equal);
            let context = format!("case {number}, to {}", to.0);
            assert_eq!(field.cost_to(to), best.map(|(cost, _)| cost), "{context}");
            assert_eq!(field.source_of(to), best.map(|(_, from)| from), "{context}");
            match best {
                Some((cost, source)) => {
                    reached += 1;
                    expected.push((to, cost, source));
                }
                None => unreached += 1,
            }
        }
        assert_eq!(
            field.reachable().collect::<Vec<_>>(),
            expected,
            "case {number}"
        );

        // Neither the order of the sources nor a repeated one changes anything.
        let mut shuffled = sources.clone();
        shuffled.reverse();
        shuffled.extend_from_slice(&sources);
        let turn = usize::try_from(rng.next_below(7)).unwrap();
        let length = shuffled.len();
        if length > 0 {
            shuffled.rotate_left(turn % length);
        }
        assert_eq!(
            distance_field(&query, &shuffled, limit).unwrap(),
            field,
            "case {number}: source order"
        );
    }
    // The cases must exercise every outcome, or the comparison says little.
    assert!(
        reached > 1000 && unreached > 1000 && tied > 100 && limited > 100,
        "reached {reached}, unreached {unreached}, tied {tied}, limited {limited}"
    );
}

#[test]
fn equally_near_sources_give_way_to_the_lowest_id() {
    let graph = chain(5, 10);
    let geography = Geography::legacy(&graph);
    let map = NavMap::new(&graph, &geography);
    let (profile, pass, overrides) = (
        NavProfile::neutral(),
        Passability::new(),
        NavOverrides::new(),
    );
    let query = NavQuery::new(&map, &profile, &pass, &overrides);
    let step = u64::try_from(Fx::from_int(10).raw()).unwrap();

    let field = distance_field(&query, &[id(5), id(1)], None).unwrap();
    assert_eq!(field.cost_to(id(3)), Some(2 * step));
    assert_eq!(field.source_of(id(3)), Some(id(1)));
    assert_eq!(field.source_of(id(4)), Some(id(5)));
    assert_eq!(field.cost_to(id(5)), Some(0));
    assert_eq!(field.source_of(id(9)), None, "unknown province");

    // The limit is a cost and includes its own value.
    let within = |limit| {
        distance_field(&query, &[id(1)], Some(limit))
            .unwrap()
            .reachable()
            .map(|(province, _, _)| province.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(within(0), vec![1]);
    assert_eq!(within(step - 1), vec![1]);
    assert_eq!(within(step), vec![1, 2]);

    let none = distance_field(&query, &[], None).unwrap();
    assert_eq!(none.reachable().count(), 0);
    assert!(none.memory_bytes() >= 5 * 12);

    assert_eq!(
        distance_field(&query, &[id(9), id(1), id(7)], None),
        Err(AnalysisError::UnknownProvince(id(7))),
        "the lowest unknown source, whatever the order"
    );
    assert_eq!(
        AnalysisError::UnknownProvince(id(7)).to_string(),
        "unknown province 7"
    );
}

#[test]
fn a_distance_field_follows_the_direction_of_travel_and_the_mover() {
    let provinces = vec![
        province(1, ProvinceKind::Land, [0, 0]),
        province(2, ProvinceKind::Water, [1, 0]),
        province(3, ProvinceKind::Land, [2, 0]),
    ];
    let graph = MapGraph::from_links(provinces, &[link(1, 2, 1), link(2, 3, 1)]).unwrap();
    let geography = Geography::legacy(&graph);
    let map = NavMap::new(&graph, &geography);
    let mut builder = NavProfile::builder();
    builder.province_entry(id(3), 7);
    let (profile, overrides) = (builder.build(), NavOverrides::new());

    // A source of a kind the mover may not enter reaches nothing, not even itself.
    let land_only = Passability::from_mobility(Mobility::Land);
    let query = NavQuery::new(&map, &profile, &land_only, &overrides);
    let field = distance_field(&query, &[id(2)], None).unwrap();
    assert_eq!(field.reachable().count(), 0);

    // A closed source cannot be entered but can still be left.
    let mut closed = NavOverrides::new();
    closed.block_province(id(1));
    let open = Passability::new();
    let query = NavQuery::new(&map, &profile, &open, &closed);
    let field = distance_field(&query, &[id(1)], None).unwrap();
    assert_eq!(field.reachable().count(), 3);

    // Entering 3 costs extra, leaving it does not.
    let query = NavQuery::new(&map, &profile, &open, &overrides);
    let out = distance_field(&query, &[id(1)], None).unwrap();
    let back = distance_field(&query, &[id(3)], None).unwrap();
    assert_eq!(out.cost_to(id(3)), back.cost_to(id(1)).map(|cost| cost + 7));
}

// ---------------------------------------------------------------------------------------------
// Connectivity
// ---------------------------------------------------------------------------------------------

#[test]
fn components_equal_label_propagation() {
    let (mut several, mut skipped) = (0u32, 0u32);
    for number in 0..500u64 {
        let graph = random_case(number).graph;
        let ids = ids_of(&graph);
        let mut rng = RngStream::new(number, 2, 0, 0, 0);
        let owners: Vec<Option<u8>> = ids
            .iter()
            .map(|_| match rng.next_below(7) {
                0 => None,
                owner => Some(u8::try_from(owner % 3).unwrap()),
            })
            .collect();
        let owner = |province: ProvinceId| owners[graph.index_of(province).unwrap()];

        // Every province takes the lowest id it can get from a neighbour of its owner.
        let mut label = ids.clone();
        loop {
            let mut changed = false;
            for (from, &province) in ids.iter().enumerate() {
                for edge in graph.edges_of(province) {
                    let to = graph.index_of(edge.to).unwrap();
                    if owners[from].is_some()
                        && owners[from] == owners[to]
                        && crossable(&graph, province, edge.to)
                        && label[from] < label[to]
                    {
                        label[to] = label[from];
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let mut roots: Vec<ProvinceId> = ids
            .iter()
            .enumerate()
            .filter(|&(index, &province)| owners[index].is_some() && label[index] == province)
            .map(|(_, &province)| province)
            .collect();
        roots.sort_unstable();

        let found = components(&graph, owner);
        assert_eq!(found.len(), roots.len(), "case {number}");
        assert_eq!(found.is_empty(), roots.is_empty(), "case {number}");
        for (component, &root) in roots.iter().enumerate() {
            let members: Vec<ProvinceId> = ids
                .iter()
                .enumerate()
                .filter(|&(index, _)| owners[index].is_some() && label[index] == root)
                .map(|(_, &province)| province)
                .collect();
            assert_eq!(found.members(component), members, "case {number}");
            assert_eq!(found.key(component), owner(root), "case {number}");
            for member in members {
                assert_eq!(found.component_of(member), Some(component), "case {number}");
            }
        }
        assert_eq!(found.iter().count(), found.len());
        for (index, &province) in ids.iter().enumerate() {
            if owners[index].is_none() {
                assert_eq!(found.component_of(province), None, "case {number}");
                skipped += 1;
            }
        }
        assert_eq!(found.key(found.len()), None);
        assert!(found.members(found.len()).is_empty());
        assert_eq!(found.component_of(id(1)), None, "unknown province");
        several += u32::from(found.len() > 3);
    }
    assert!(
        several > 100 && skipped > 100,
        "several {several}, skipped {skipped}"
    );
}

#[test]
fn the_province_kind_as_the_key_gives_land_masses_and_seas() {
    let kinds = [
        ProvinceKind::Land,
        ProvinceKind::Land,
        ProvinceKind::Water,
        ProvinceKind::Water,
        ProvinceKind::Land,
    ];
    let provinces = (1u16..)
        .zip(kinds)
        .map(|(raw, kind)| province(raw, kind, [i32::from(raw), 0]))
        .collect();
    let links: Vec<Link> = (1..5).map(|a| link(a, a + 1, 1)).collect();
    let graph = MapGraph::from_links(provinces, &links).unwrap();

    let found = components(&graph, |id| {
        graph.province(id).map(|province| province.kind)
    });
    assert_eq!(
        found.iter().collect::<Vec<_>>(),
        vec![
            (ProvinceKind::Land, &[id(1), id(2)][..]),
            (ProvinceKind::Water, &[id(3), id(4)][..]),
            (ProvinceKind::Land, &[id(5)][..]),
        ]
    );
}

#[test]
fn a_blocked_link_and_an_impassable_province_connect_nothing() {
    let provinces = vec![
        province(1, ProvinceKind::Land, [0, 0]),
        province(2, ProvinceKind::Land, [1, 0]),
        province(3, ProvinceKind::Impassable, [2, 0]),
        province(4, ProvinceKind::Land, [3, 0]),
    ];
    let mut shut = link(1, 2, 1);
    shut.flags = shut.flags.union(EdgeFlags::BLOCKED);
    let graph = MapGraph::from_links(provinces, &[shut, link(2, 3, 1), link(3, 4, 1)]).unwrap();

    let all = components(&graph, |_| Some(()));
    assert_eq!(all.len(), 4);
    assert_eq!(within_hops(&graph, id(2), 9), Ok(vec![id(2)]));
}

// ---------------------------------------------------------------------------------------------
// Area queries
// ---------------------------------------------------------------------------------------------

#[test]
fn within_hops_equals_repeated_expansion() {
    for number in 0..300u64 {
        let graph = random_case(number).graph;
        for from in ids_of(&graph) {
            let mut expected = vec![from];
            for hops in 0..5 {
                assert_eq!(
                    within_hops(&graph, from, hops).unwrap(),
                    expected,
                    "case {number}, {} hops {hops}",
                    from.0
                );
                let grown: Vec<ProvinceId> = expected
                    .iter()
                    .flat_map(|&province| {
                        let graph = &graph;
                        graph
                            .edges_of(province)
                            .iter()
                            .map(|edge| edge.to)
                            .filter(move |&to| crossable(graph, province, to))
                    })
                    .collect();
                expected.extend(grown);
                expected.sort_unstable();
                expected.dedup();
            }
        }
    }
}

#[test]
fn within_hops_takes_any_radius_and_rejects_an_unknown_origin() {
    let graph = chain(4, 1);
    assert_eq!(within_hops(&graph, id(2), 0), Ok(vec![id(2)]));
    assert_eq!(within_hops(&graph, id(2), 1), Ok(vec![id(1), id(2), id(3)]));
    assert_eq!(within_hops(&graph, id(1), u32::MAX), Ok(ids_of(&graph)));
    assert_eq!(
        within_hops(&graph, id(9), 1),
        Err(AnalysisError::UnknownProvince(id(9)))
    );
}

#[test]
fn within_box_scans_centres_and_crosses_the_seam() {
    // Centres at x = 1 ..= 6, all on row 0.
    let graph = chain(6, 1);
    let found = |min_x, min_y, max_x, max_y| {
        within_box(
            &graph,
            PixelBox {
                min_x,
                min_y,
                max_x,
                max_y,
            },
        )
        .iter()
        .map(|province| province.0)
        .collect::<Vec<_>>()
    };
    assert_eq!(found(2, 0, 4, 0), vec![2, 3, 4], "bounds are included");
    assert_eq!(found(3, -5, 3, 5), vec![3]);
    assert_eq!(found(5, 0, 2, 0), vec![1, 2, 5, 6], "across the seam");
    assert_eq!(found(1, 1, 6, 9), Vec::<u16>::new(), "below every centre");
    assert_eq!(found(1, 1, 6, -1), Vec::<u16>::new(), "no vertical wrap");
}

#[test]
fn within_box_equals_a_column_by_column_scan() {
    for number in 0..300u64 {
        let graph = random_case(number).graph;
        let mut rng = RngStream::new(number, 3, 0, 0, 0);
        let mut at = |bound: u64| i32::try_from(rng.next_below(bound)).unwrap();
        let area = PixelBox {
            min_x: at(100),
            min_y: at(50),
            max_x: at(100),
            max_y: at(50),
        };
        // Walk east from the left edge to the right one, round the cylinder of width 100.
        let span = (area.max_x - area.min_x).rem_euclid(100);
        let expected: Vec<ProvinceId> = graph
            .provinces()
            .iter()
            .filter(|province| {
                let [x, y] = province.center;
                (area.min_y..=area.max_y).contains(&y) && (x - area.min_x).rem_euclid(100) <= span
            })
            .map(|province| province.id)
            .collect();
        assert_eq!(within_box(&graph, area), expected, "case {number}");
    }
}
