//! Shipment allocation: hand-made cases, and properties over random networks.
//!
//! Random cases are drawn from `parva_det`'s stateless generator, like those of `analysis.rs`:
//! every case is a pure function of its number and a failure names it.

use parva_det::{Fx, RngStream};
use parva_map::{
    FlowBudget, FlowEdge, FlowError, FlowNetwork, FlowPlan, FlowRoute, Shipment, allocate,
};

fn fx(value: i64) -> Fx {
    Fx::from_int(value)
}

fn edge(from: u32, to: u32, capacity: i64, cost: u64) -> FlowEdge {
    FlowEdge {
        from,
        to,
        capacity: fx(capacity),
        cost,
    }
}

fn network(node_count: u32, edges: &[FlowEdge]) -> FlowNetwork {
    FlowNetwork::new(node_count, edges.to_vec()).unwrap()
}

fn ship(from: u32, to: u32, amount: i64) -> Shipment {
    Shipment::new(from, to, fx(amount))
}

fn plan(network: &FlowNetwork, shipments: &[Shipment]) -> FlowPlan {
    allocate(network, shipments, FlowBudget::UNLIMITED).unwrap()
}

fn route(shipment: usize, amount: i64, cost: u64, edges: &[u32]) -> FlowRoute {
    FlowRoute {
        shipment,
        amount: fx(amount),
        cost,
        edges: edges.to_vec(),
    }
}

#[test]
fn one_hop_is_limited_by_the_capacity_of_the_edge() {
    let net = network(2, &[edge(0, 1, 5, 3)]);
    let result = plan(&net, &[ship(0, 1, 8)]);
    assert_eq!(result.edge_flow, [fx(5)]);
    assert_eq!(result.unmet, [fx(3)]);
    assert_eq!(result.routes, [route(0, 5, 3, &[0])]);
    assert!(!result.truncated);
}

#[test]
fn an_edge_is_used_only_in_its_direction() {
    let net = network(2, &[edge(0, 1, 5, 1)]);
    let result = plan(&net, &[ship(1, 0, 2)]);
    assert_eq!(result.edge_flow, [Fx::ZERO]);
    assert_eq!(result.unmet, [fx(2)]);
}

#[test]
fn several_hops_carry_the_same_amount_on_every_edge() {
    let net = network(4, &[edge(0, 1, 9, 2), edge(1, 2, 4, 2), edge(2, 3, 9, 2)]);
    let result = plan(&net, &[ship(0, 3, 7)]);
    assert_eq!(result.edge_flow, [fx(4), fx(4), fx(4)]);
    assert_eq!(result.unmet, [fx(3)]);
    assert_eq!(result.routes, [route(0, 4, 6, &[0, 1, 2])]);
}

#[test]
fn a_full_route_is_followed_by_the_next_cheapest() {
    let net = network(3, &[edge(0, 2, 3, 1), edge(0, 1, 10, 2), edge(1, 2, 10, 2)]);
    let result = plan(&net, &[ship(0, 2, 8)]);
    assert_eq!(
        result.routes,
        [route(0, 3, 1, &[0]), route(0, 5, 4, &[1, 2])]
    );
    assert_eq!(result.edge_flow, [fx(3), fx(5), fx(5)]);
    assert_eq!(result.unmet, [Fx::ZERO]);
}

#[test]
fn a_cost_limit_keeps_a_shipment_off_dearer_routes() {
    let net = network(3, &[edge(0, 2, 3, 1), edge(0, 1, 10, 2), edge(1, 2, 10, 2)]);
    let result = plan(&net, &[ship(0, 2, 8).within(3)]);
    assert_eq!(result.routes, [route(0, 3, 1, &[0])]);
    assert_eq!(result.unmet, [fx(5)]);
    assert!(!result.truncated);
    // The limit is inclusive.
    assert_eq!(plan(&net, &[ship(0, 2, 8).within(4)]).unmet, [Fx::ZERO]);
}

#[test]
fn a_route_costing_u64_max_is_never_used() {
    for edges in [
        vec![edge(0, 1, 5, u64::MAX)],
        vec![edge(0, 2, 5, u64::MAX - 1), edge(2, 1, 5, 1)],
    ] {
        let result = plan(&network(3, &edges), &[ship(0, 1, 5)]);
        assert!(result.routes.is_empty());
        assert_eq!(result.unmet, [fx(5)]);
        assert!(!result.truncated);
    }
    let net = network(2, &[edge(0, 1, 5, u64::MAX - 1)]);
    assert_eq!(plan(&net, &[ship(0, 1, 5)]).unmet, [Fx::ZERO]);
}

#[test]
fn earlier_shipments_take_the_capacity_first() {
    let net = network(3, &[edge(0, 1, 5, 1), edge(1, 2, 5, 1)]);
    let result = plan(&net, &[ship(0, 2, 4), ship(1, 2, 4)]);
    assert_eq!(result.unmet, [Fx::ZERO, fx(3)]);
    let reversed = plan(&net, &[ship(1, 2, 4), ship(0, 2, 4)]);
    assert_eq!(reversed.unmet, [Fx::ZERO, fx(3)]);
    assert_eq!(reversed.edge_flow, [fx(1), fx(5)]);
}

#[test]
fn equal_costs_go_to_the_lowest_edge_number() {
    // Parallel edges.
    let net = network(2, &[edge(0, 1, 2, 5), edge(0, 1, 2, 5)]);
    assert_eq!(plan(&net, &[ship(0, 1, 1)]).routes, [route(0, 1, 5, &[0])]);

    // Two routes to node 3: the one through node 2 enters it by the lower edge number, although
    // its nodes and its first edge are numbered higher.
    let net = network(
        4,
        &[
            edge(0, 1, 9, 1),
            edge(2, 3, 9, 1),
            edge(1, 3, 9, 1),
            edge(0, 2, 9, 1),
        ],
    );
    let result = plan(&net, &[ship(0, 3, 1)]);
    assert_eq!(result.routes, [route(0, 1, 2, &[3, 1])]);
}

#[test]
fn nothing_moves_over_an_edge_without_capacity() {
    let net = network(2, &[edge(0, 1, 0, 1)]);
    let result = plan(&net, &[ship(0, 1, 1)]);
    assert!(result.routes.is_empty());
    assert_eq!(result.unmet, [fx(1)]);
}

#[test]
fn a_shipment_to_its_origin_or_of_nothing_needs_no_search() {
    let net = network(2, &[edge(0, 1, 5, 1)]);
    let result = allocate(
        &net,
        &[ship(1, 1, 4), ship(0, 1, 0)],
        FlowBudget { visited_nodes: 0 },
    )
    .unwrap();
    assert_eq!(result.unmet, [Fx::ZERO, Fx::ZERO]);
    assert!(result.routes.is_empty());
    assert_eq!(result.visited_nodes, 0);
    assert!(!result.truncated);
}

#[test]
fn a_spent_budget_truncates_and_reports_what_was_not_moved() {
    let net = network(3, &[edge(0, 1, 10, 1), edge(1, 2, 10, 1)]);
    let shipments = [ship(0, 1, 2), ship(0, 2, 3), ship(1, 2, 4)];

    let complete = plan(&net, &shipments);
    assert_eq!(complete.visited_nodes, 2 + 3 + 2);
    assert!(!complete.truncated);

    let exact = allocate(&net, &shipments, FlowBudget { visited_nodes: 7 }).unwrap();
    assert_eq!(exact, complete);

    // The budget ends inside the second search; the third shipment gets nothing either.
    let cut = allocate(&net, &shipments, FlowBudget { visited_nodes: 4 }).unwrap();
    assert!(cut.truncated);
    assert_eq!(cut.visited_nodes, 4);
    assert_eq!(cut.unmet, [Fx::ZERO, fx(3), fx(4)]);
    assert_eq!(cut.routes, [route(0, 2, 1, &[0])]);
    assert_eq!(cut.edge_flow, [fx(2), Fx::ZERO]);
}

#[test]
fn the_search_memory_of_one_shipment_does_not_leak_into_the_next() {
    let net = network(4, &[edge(0, 1, 9, 1), edge(1, 3, 9, 1), edge(2, 3, 9, 7)]);
    let result = plan(&net, &[ship(0, 3, 1), ship(2, 3, 1), ship(2, 1, 1)]);
    assert_eq!(
        result.routes,
        [route(0, 1, 2, &[0, 1]), route(1, 1, 7, &[2])]
    );
    assert_eq!(result.unmet, [Fx::ZERO, Fx::ZERO, fx(1)]);
}

#[test]
fn bad_networks_and_shipments_are_refused() {
    let refused = |edges: Vec<FlowEdge>| FlowNetwork::new(2, edges).unwrap_err();
    assert_eq!(
        refused(vec![edge(0, 1, 1, 1), edge(0, 2, 1, 1)]),
        FlowError::EdgeNode { edge: 1, node: 2 }
    );
    assert_eq!(
        refused(vec![edge(0, 1, -1, 1)]),
        FlowError::NegativeCapacity { edge: 0 }
    );
    assert_eq!(
        refused(vec![edge(0, 1, 1, 0)]),
        FlowError::ZeroCost { edge: 0 }
    );

    let net = network(2, &[edge(0, 1, 1, 1)]);
    let refused =
        |shipments: &[Shipment]| allocate(&net, shipments, FlowBudget::UNLIMITED).unwrap_err();
    assert_eq!(
        refused(&[ship(0, 1, 1), ship(3, 1, 1)]),
        FlowError::ShipmentNode {
            shipment: 1,
            node: 3
        }
    );
    assert_eq!(
        refused(&[ship(0, 1, -1)]),
        FlowError::NegativeAmount { shipment: 0 }
    );
}

#[test]
fn an_empty_network_and_an_empty_list_give_an_empty_plan() {
    let result = plan(&network(0, &[]), &[]);
    assert!(result.edge_flow.is_empty() && result.unmet.is_empty() && result.routes.is_empty());
}

// ---------------------------------------------------------------------------------------------
// Random networks
// ---------------------------------------------------------------------------------------------

struct Case {
    network: FlowNetwork,
    shipments: Vec<Shipment>,
}

/// A random network. Costs are tiny, so equal costs are common; amounts and capacities have a
/// fraction.
fn random_case(number: u64) -> Case {
    let mut rng = RngStream::new(number, 0, 0, 0, 0);
    let mut below = |bound: u64| rng.next_below(bound);
    let node = |value: u64| u32::try_from(value).unwrap();
    let amount = |value: u64| Fx::from_raw(i64::try_from(value).unwrap());

    let count = 2 + below(6);
    let edges: Vec<FlowEdge> = (0..below(count * 3))
        .map(|_| FlowEdge {
            from: node(below(count)),
            to: node(below(count)),
            capacity: amount(below(60_000)),
            cost: 1 + below(3),
        })
        .collect();
    let shipments = (0..1 + below(8))
        .map(|_| {
            let shipment = Shipment::new(
                node(below(count)),
                node(below(count)),
                amount(below(90_000)),
            );
            if below(4) == 0 {
                shipment.within(1 + below(6))
            } else {
                shipment
            }
        })
        .collect();
    Case {
        network: network(node(count), &edges),
        shipments,
    }
}

const CASES: u64 = 3000;

/// The checks every plan has to pass, truncated or not.
fn check_plan(case: &Case, result: &FlowPlan, number: u64) {
    let edges = case.network.edges();
    let mut flow = vec![0i128; edges.len()];
    let mut delivered = vec![0i128; case.shipments.len()];
    for part in &result.routes {
        let shipment = case.shipments[part.shipment];
        assert!(part.amount > Fx::ZERO, "case {number}");
        let mut node = shipment.from;
        let mut cost = 0;
        for &edge in &part.edges {
            let link = edges[edge as usize];
            assert_eq!(link.from, node, "case {number}: the route is not a path");
            node = link.to;
            cost += link.cost;
            flow[edge as usize] += i128::from(part.amount.raw());
        }
        assert_eq!(node, shipment.to, "case {number}");
        assert_eq!(part.cost, cost, "case {number}");
        assert!(cost <= shipment.max_cost, "case {number}");
        delivered[part.shipment] += i128::from(part.amount.raw());
    }

    for (number_of_edge, (link, &carried)) in edges.iter().zip(&result.edge_flow).enumerate() {
        assert!(carried <= link.capacity, "case {number}: over capacity");
        assert_eq!(
            i128::from(carried.raw()),
            flow[number_of_edge],
            "case {number}: edge {number_of_edge}"
        );
    }

    // What enters a node and what was sent from it equals what leaves and what arrived.
    let mut balance = vec![0i128; case.network.node_count() as usize];
    for (link, carried) in edges.iter().zip(&result.edge_flow) {
        balance[link.to as usize] += i128::from(carried.raw());
        balance[link.from as usize] -= i128::from(carried.raw());
    }
    for (position, (shipment, unmet)) in case.shipments.iter().zip(&result.unmet).enumerate() {
        assert!(*unmet >= Fx::ZERO, "case {number}");
        let moved = i128::from(shipment.amount.raw() - unmet.raw());
        if shipment.from == shipment.to {
            assert_eq!(*unmet, Fx::ZERO, "case {number}");
        } else {
            assert_eq!(delivered[position], moved, "case {number}");
        }
        balance[shipment.from as usize] += delivered[position];
        balance[shipment.to as usize] -= delivered[position];
    }
    assert!(
        balance.iter().all(|&value| value == 0),
        "case {number}: {balance:?}"
    );
}

/// Every simple route from `from` to `to` over the edges with capacity, as edge numbers.
fn all_routes(network: &FlowNetwork, open: &[bool], from: u32, to: u32) -> Vec<Vec<u32>> {
    fn walk(
        network: &FlowNetwork,
        open: &[bool],
        node: u32,
        to: u32,
        seen: &mut Vec<u32>,
        taken: &mut Vec<u32>,
        found: &mut Vec<Vec<u32>>,
    ) {
        if node == to {
            found.push(taken.clone());
            return;
        }
        for (number, link) in (0u32..).zip(network.edges()) {
            if link.from == node && open[number as usize] && !seen.contains(&link.to) {
                seen.push(link.to);
                taken.push(number);
                walk(network, open, link.to, to, seen, taken, found);
                taken.pop();
                seen.pop();
            }
        }
    }
    let mut found = Vec::new();
    let (mut seen, mut taken) = (vec![from], Vec::new());
    walk(network, open, from, to, &mut seen, &mut taken, &mut found);
    found
}

#[test]
fn plans_respect_capacity_and_conserve_at_every_node() {
    for number in 0..CASES {
        let case = random_case(number);
        let result = plan(&case.network, &case.shipments);
        check_plan(&case, &result, number);
        assert!(!result.truncated, "case {number}");
    }
}

/// Replays a plan route by route against an exhaustive search: each route is the cheapest at its
/// moment, ties go to the lowest edge number from the destination backwards, and a shipment is
/// left unmet only when no route remains.
#[test]
fn every_route_is_the_one_an_exhaustive_search_picks() {
    for number in 0..CASES {
        let case = random_case(number);
        let result = plan(&case.network, &case.shipments);
        let edges = case.network.edges();
        let mut residual: Vec<Fx> = edges.iter().map(|edge| edge.capacity).collect();
        let mut parts = result.routes.iter().peekable();
        let cost_of = |route: &[u32]| route.iter().map(|&e| edges[e as usize].cost).sum::<u64>();

        for (position, shipment) in case.shipments.iter().enumerate() {
            if shipment.from == shipment.to {
                continue;
            }
            let mut left = shipment.amount;
            while left > Fx::ZERO {
                let open: Vec<bool> = residual.iter().map(|&r| r > Fx::ZERO).collect();
                let best = all_routes(&case.network, &open, shipment.from, shipment.to)
                    .into_iter()
                    .filter(|route| cost_of(route) <= shipment.max_cost)
                    .min_by_key(|route| {
                        let backwards: Vec<u32> = route.iter().rev().copied().collect();
                        (cost_of(route), backwards)
                    });
                let Some(best) = best else { break };
                let part = parts.next().unwrap_or_else(|| {
                    panic!("case {number}: shipment {position} stopped with a route open")
                });
                assert_eq!(part.shipment, position, "case {number}");
                assert_eq!(part.edges, best, "case {number}");
                let narrowest = best.iter().map(|&e| residual[e as usize]).min().unwrap();
                assert_eq!(part.amount, left.min(narrowest), "case {number}");
                for &edge in &best {
                    residual[edge as usize] -= part.amount;
                }
                left -= part.amount;
            }
            assert_eq!(result.unmet[position], left, "case {number}");
        }
        assert!(parts.next().is_none(), "case {number}");
    }
}

#[test]
fn a_budget_cuts_the_complete_plan_short_without_changing_it() {
    for number in 0..CASES {
        let case = random_case(number);
        let complete = plan(&case.network, &case.shipments);
        let visited_nodes =
            RngStream::new(number, 1, 0, 0, 0).next_below(complete.visited_nodes + 2);
        let budget = FlowBudget { visited_nodes };
        let cut = allocate(&case.network, &case.shipments, budget).unwrap();

        check_plan(&case, &cut, number);
        assert_eq!(
            cut.truncated,
            visited_nodes < complete.visited_nodes,
            "case {number}"
        );
        assert_eq!(
            cut.visited_nodes,
            visited_nodes.min(complete.visited_nodes),
            "case {number}"
        );
        assert!(complete.routes.starts_with(&cut.routes), "case {number}");
        for (short, full) in cut.unmet.iter().zip(&complete.unmet) {
            assert!(short >= full, "case {number}");
        }
    }
}

#[test]
fn equal_input_gives_an_equal_plan() {
    for number in 0..CASES {
        let case = random_case(number);
        let again = random_case(number);
        assert_eq!(
            plan(&case.network, &case.shipments),
            plan(&again.network, &again.shipments),
            "case {number}"
        );
    }
}
