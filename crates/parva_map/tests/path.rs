//! Shortest-path behaviour: deterministic tie-breaks, wrap, mobility and blocked links.

use parva_det::Fx;
use parva_map::{
    EdgeFlags, Geography, Link, MapGraph, MapPos, MapSize, Mobility, NavMap, NavOverrides,
    NavProfile, NavQuery, Passability, Province, ProvinceId, ProvinceKind, find_path,
    shortest_path, shortest_path_tree, travel_time,
};

fn province(id: u16, kind: ProvinceKind, x: i32) -> Province {
    Province {
        id: ProvinceId(id),
        key: format!("p{id}"),
        kind,
        center: [x, 0],
        aabb: [x, 0, x, 0],
        pixel_count: 1,
    }
}

fn link(a: u16, b: u16, distance: i64) -> Link {
    Link {
        a: ProvinceId(a),
        b: ProvinceId(b),
        distance: Fx::from_int(distance),
        flags: EdgeFlags::LAND,
        border_length: 1,
    }
}

fn ids(path: &[ProvinceId]) -> Vec<u16> {
    path.iter().map(|id| id.0).collect()
}

fn land(count: u16) -> Vec<Province> {
    (1..=count)
        .map(|id| province(id, ProvinceKind::Land, i32::from(id)))
        .collect()
}

/// The link order does not matter (`from_links` sorts), so the loop below only guards against
/// input-order effects; the tie-break rule itself is exercised by the relabelled graph in
/// `tie_break_follows_ids_not_topology`.
#[test]
fn equal_cost_routes_pick_the_same_one_every_time() {
    // 1 -> {2, 3} -> {4, 5} -> 6, every link costs the same, so 8 routes tie.
    let base = [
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
    for rotation in 0..base.len() {
        for reversed in [false, true] {
            let mut links = base.to_vec();
            links.rotate_left(rotation);
            if reversed {
                links.reverse();
            }
            let graph = MapGraph::from_links(land(6), &links).unwrap();
            let path = shortest_path(&graph, ProvinceId(1), ProvinceId(6), Mobility::Land).unwrap();
            assert_eq!(path.distance, Fx::from_int(15));
            let route = ids(&path.provinces);
            // The lowest predecessor id wins at every step, read from the destination.
            assert_eq!(route, vec![1, 2, 4, 6]);
            assert_eq!(*expected.get_or_insert(route.clone()), route);
        }
    }
}

#[test]
fn tie_break_follows_ids_not_topology() {
    // The same lattice as above with every id mirrored (i -> 7 - i): 6 -> {5, 4} -> {3, 2} -> 1.
    // The lowest predecessor id wins from the destination backwards: 1 <- 2 <- 4 <- 6.
    let base = [
        (1, 2),
        (1, 3),
        (2, 4),
        (2, 5),
        (3, 4),
        (3, 5),
        (4, 6),
        (5, 6),
    ];
    let links: Vec<Link> = base.iter().map(|&(a, b)| link(7 - a, 7 - b, 5)).collect();
    let graph = MapGraph::from_links(land(6), &links).unwrap();
    let path = shortest_path(&graph, ProvinceId(6), ProvinceId(1), Mobility::Land).unwrap();
    assert_eq!(ids(&path.provinces), vec![6, 4, 2, 1]);

    // Swapping the labels of the two middle branches swaps the answer.
    let swapped: Vec<Link> = base
        .iter()
        .map(|&(a, b)| {
            let relabel = |i: u16| match i {
                2 => 3,
                3 => 2,
                other => other,
            };
            link(relabel(a), relabel(b), 5)
        })
        .collect();
    let graph = MapGraph::from_links(land(6), &swapped).unwrap();
    let path = shortest_path(&graph, ProvinceId(1), ProvinceId(6), Mobility::Land).unwrap();
    assert_eq!(ids(&path.provinces), vec![1, 2, 4, 6]);
}

#[test]
fn a_cheaper_route_beats_the_tie_break() {
    let links = [link(1, 2, 9), link(2, 4, 9), link(1, 3, 4), link(3, 4, 4)];
    let graph = MapGraph::from_links(land(4), &links).unwrap();
    let path = shortest_path(&graph, ProvinceId(1), ProvinceId(4), Mobility::Land).unwrap();
    assert_eq!(ids(&path.provinces), vec![1, 3, 4]);
    assert_eq!(path.distance, Fx::from_int(8));
}

#[test]
fn routes_cross_the_seam() {
    let size = MapSize::new(100, 10).unwrap();
    let centers = [(1u16, 5), (2, 95), (3, 50), (4, 97)];
    let provinces: Vec<Province> = centers
        .iter()
        .map(|&(id, x)| province(id, ProvinceKind::Land, x))
        .collect();
    let at = |id: u16| {
        let x = centers.iter().find(|c| c.0 == id).unwrap().1;
        MapPos::from_pixels(x, 0)
    };
    let wrapped = |a: u16, b: u16| Link {
        a: ProvinceId(a),
        b: ProvinceId(b),
        distance: at(a).distance(at(b), size),
        flags: EdgeFlags::LAND,
        border_length: 1,
    };
    // 1 and 2 are 10 apart across the seam and 90 apart the long way; 4 hangs off 2.
    let links = [wrapped(1, 2), wrapped(1, 3), wrapped(3, 2), wrapped(2, 4)];
    let graph = MapGraph::from_links(provinces, &links).unwrap();

    let direct = shortest_path(&graph, ProvinceId(1), ProvinceId(2), Mobility::Land).unwrap();
    assert_eq!(ids(&direct.provinces), vec![1, 2]);
    assert_eq!(direct.distance, Fx::from_int(10));

    let beyond = shortest_path(&graph, ProvinceId(1), ProvinceId(4), Mobility::Land).unwrap();
    assert_eq!(ids(&beyond.provinces), vec![1, 2, 4]);
    assert_eq!(beyond.distance, Fx::from_int(12));
}

#[test]
fn mobility_and_blocked_links_are_respected() {
    let provinces = vec![
        province(1, ProvinceKind::Land, 1),
        province(2, ProvinceKind::Water, 2),
        province(3, ProvinceKind::Land, 3),
        province(4, ProvinceKind::Impassable, 4),
        province(5, ProvinceKind::Water, 5),
    ];
    let mut blocked = link(1, 3, 1);
    blocked.flags = EdgeFlags::LAND.union(EdgeFlags::BLOCKED);
    let links = [
        link(1, 4, 1),
        link(4, 3, 1),
        blocked,
        Link {
            flags: EdgeFlags::COAST,
            ..link(1, 2, 2)
        },
        Link {
            flags: EdgeFlags::COAST,
            ..link(2, 3, 2)
        },
        Link {
            flags: EdgeFlags::SEA,
            ..link(2, 5, 2)
        },
    ];
    let graph = MapGraph::from_links(provinces, &links).unwrap();
    let route = |from: u16, to: u16, mobility| {
        shortest_path(&graph, ProvinceId(from), ProvinceId(to), mobility)
            .map(|path| ids(&path.provinces))
    };

    // Land movement may not cross water, the impassable province or the blocked link.
    assert_eq!(route(1, 3, Mobility::Land), None);
    assert_eq!(route(1, 3, Mobility::Any), Some(vec![1, 2, 3]));
    assert_eq!(route(2, 5, Mobility::Sea), Some(vec![2, 5]));
    assert_eq!(route(1, 5, Mobility::Sea), None);
    assert_eq!(route(1, 4, Mobility::Any), None);
    assert_eq!(route(1, 1, Mobility::Land), Some(vec![1]));
    assert_eq!(route(1, 99, Mobility::Any), None);
}

#[test]
fn travel_time_divides_distance_by_speed() {
    assert_eq!(
        travel_time(Fx::from_int(12), Fx::from_int(4)),
        Some(Fx::from_int(3))
    );
    assert_eq!(
        travel_time(Fx::from_int(1), Fx::from_int(4)),
        Some(Fx::from_ratio(1, 4))
    );
    assert_eq!(travel_time(Fx::from_int(12), Fx::ZERO), None);
    assert_eq!(travel_time(Fx::from_int(12), Fx::from_int(-1)), None);
}

/// The weighted layer breaks ties exactly like the plain one: lowest predecessor id, read
/// from the destination, whatever the profile multiplies costs by.
#[test]
fn weighted_ties_follow_the_same_rule_as_plain_ties() {
    let base = [
        (1, 2),
        (1, 3),
        (2, 4),
        (2, 5),
        (3, 4),
        (3, 5),
        (4, 6),
        (5, 6),
    ];
    let links: Vec<Link> = base.iter().map(|&(a, b)| link(a, b, 5)).collect();
    let graph = MapGraph::from_links(land(6), &links).unwrap();
    let geography = Geography::legacy(&graph);
    let map = NavMap::new(&graph, &geography);
    let mut builder = NavProfile::builder();
    builder.traversal(parva_map::Traversal::Land, 1700);
    let (profile, pass, overrides) = (builder.build(), Passability::new(), NavOverrides::new());
    let query = NavQuery::new(&map, &profile, &pass, &overrides);

    let path = find_path(&query, ProvinceId(1), ProvinceId(6)).unwrap();
    assert_eq!(ids(&path.provinces), vec![1, 2, 4, 6]);
    assert_eq!(path.cost, 3 * 5 * 1700 * 10);
    assert_eq!(path.distance, Fx::from_int(15));

    // The tree gives the same route and covers every province, the origin at zero.
    let tree = shortest_path_tree(&query, ProvinceId(1)).unwrap();
    assert_eq!(tree.source(), ProvinceId(1));
    assert_eq!(tree.path_to(ProvinceId(6)), Some(path));
    assert_eq!(tree.cost_to(ProvinceId(1)), Some(0));
    assert_eq!(tree.reachable().count(), 6);
    assert_eq!(tree.cost_to(ProvinceId(99)), None);
}

#[test]
fn weighted_paths_do_not_cross_blocked_links_or_unknown_provinces() {
    let mut blocked = link(1, 2, 3);
    blocked.flags = EdgeFlags::LAND.union(EdgeFlags::BLOCKED);
    let graph = MapGraph::from_links(land(3), &[blocked, link(2, 3, 3)]).unwrap();
    let geography = Geography::legacy(&graph);
    let map = NavMap::new(&graph, &geography);
    let (profile, pass, overrides) = (
        NavProfile::neutral(),
        Passability::new(),
        NavOverrides::new(),
    );
    let query = NavQuery::new(&map, &profile, &pass, &overrides);
    assert!(find_path(&query, ProvinceId(1), ProvinceId(3)).is_none());
    assert!(find_path(&query, ProvinceId(99), ProvinceId(3)).is_none());
    assert!(shortest_path_tree(&query, ProvinceId(99)).is_none());
    let reachable: Vec<u16> = shortest_path_tree(&query, ProvinceId(2))
        .unwrap()
        .reachable()
        .map(|(province, _)| province.0)
        .collect();
    assert_eq!(reachable, vec![2, 3]);
}
