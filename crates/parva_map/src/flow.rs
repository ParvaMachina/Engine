//! Capacitated shipments over a directed network.
//!
//! [`allocate`] takes a [`FlowNetwork`] and a list of [`Shipment`]s and decides which edges carry
//! what. It is a pure function of its arguments (ADR-010): it keeps no state, reads no clock and
//! uses integer arithmetic only, so equal inputs give equal plans on every platform.
//!
//! Nodes are plain numbers from `0`, so they need not be provinces: a game builds the network
//! from markets, ports or depots as it likes, and writes the outcome to its own state.
//!
//! # Rules
//!
//! - Shipments are served one at a time, in the order given. What an earlier one takes, a later
//!   one does not get; the plan is not the cheapest possible in total.
//! - A shipment takes the cheapest route over the edges that still have capacity, moves as much
//!   as the narrowest of them allows and looks again, until nothing is left, no route remains or
//!   the budget runs out.
//! - Among routes of equal total cost, the one that enters the destination by the lowest edge
//!   number wins, then the same at the node before it, back to the origin.
//! - The budget counts the nodes the searches visit, never time ([`FlowBudget`]).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use parva_det::Fx;

use crate::path::UNREACHED;

/// Marks the origin of a search, which no edge enters. Never a valid edge number.
const NO_EDGE: u32 = u32::MAX;

/// A directed edge of a [`FlowNetwork`]. A connection usable both ways is two edges, each with
/// its own capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowEdge {
    /// Node the edge leaves.
    pub from: u32,
    /// Node the edge enters.
    pub to: u32,
    /// How much all shipments of one allocation may move over the edge together; not negative.
    pub capacity: Fx,
    /// Price of using the edge when routes are compared; at least 1. It does not grow with the
    /// amount moved. The cost of a route is the saturating sum of its edges, and a route that
    /// reaches [`u64::MAX`] is never used.
    pub cost: u64,
}

/// Something to move from one node to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shipment {
    /// Origin node.
    pub from: u32,
    /// Destination node.
    pub to: u32,
    /// How much to move; not negative.
    pub amount: Fx,
    /// Routes whose total cost is above this are not used. [`u64::MAX`] sets no limit of its
    /// own (see [`FlowEdge::cost`] for the one every route has).
    pub max_cost: u64,
}

impl Shipment {
    /// A shipment that may take a route of any cost.
    pub const fn new(from: u32, to: u32, amount: Fx) -> Shipment {
        Shipment {
            from,
            to,
            amount,
            max_cost: u64::MAX,
        }
    }

    /// The same shipment restricted to routes costing at most `max_cost`.
    pub const fn within(self, max_cost: u64) -> Shipment {
        Shipment { max_cost, ..self }
    }
}

/// How much searching one [`allocate`] call may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowBudget {
    /// The most nodes the searches of all shipments may visit together. A search visits a node
    /// when it settles the cheapest route to it, its origin included.
    pub visited_nodes: u64,
}

impl FlowBudget {
    /// No limit.
    pub const UNLIMITED: FlowBudget = FlowBudget {
        visited_nodes: u64::MAX,
    };
}

/// Why a network or a list of shipments was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FlowError {
    /// More edges than edge numbers.
    #[error("too many edges")]
    TooManyEdges,
    /// An edge names a node the network does not have.
    #[error("edge {edge} refers to unknown node {node}")]
    EdgeNode {
        /// Edge number.
        edge: usize,
        /// The node it names.
        node: u32,
    },
    /// An edge with a capacity below zero.
    #[error("edge {edge} has a negative capacity")]
    NegativeCapacity {
        /// Edge number.
        edge: usize,
    },
    /// An edge that costs nothing.
    #[error("edge {edge} has a cost of zero")]
    ZeroCost {
        /// Edge number.
        edge: usize,
    },
    /// A shipment names a node the network does not have.
    #[error("shipment {shipment} refers to unknown node {node}")]
    ShipmentNode {
        /// Position in the shipment list.
        shipment: usize,
        /// The node it names.
        node: u32,
    },
    /// A shipment of an amount below zero.
    #[error("shipment {shipment} has a negative amount")]
    NegativeAmount {
        /// Position in the shipment list.
        shipment: usize,
    },
}

/// Nodes `0..node_count` joined by directed edges. An edge is numbered by its position in the
/// list the network was built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowNetwork {
    node_count: u32,
    edges: Vec<FlowEdge>,
    /// `outgoing[offsets[n]..offsets[n + 1]]` are the numbers of the edges leaving node `n`.
    offsets: Vec<u32>,
    outgoing: Vec<u32>,
}

impl FlowNetwork {
    /// Checks the edges and indexes them by the node they leave. Parallel edges are allowed.
    ///
    /// # Errors
    ///
    /// The first edge, by number, that names an unknown node, has a negative capacity or has a
    /// cost of zero.
    pub fn new(node_count: u32, edges: Vec<FlowEdge>) -> Result<FlowNetwork, FlowError> {
        if u32::try_from(edges.len()).is_err() {
            return Err(FlowError::TooManyEdges);
        }
        for (edge, link) in edges.iter().enumerate() {
            if let Some(node) = [link.from, link.to].into_iter().find(|&n| n >= node_count) {
                return Err(FlowError::EdgeNode { edge, node });
            }
            if link.capacity < Fx::ZERO {
                return Err(FlowError::NegativeCapacity { edge });
            }
            if link.cost == 0 {
                return Err(FlowError::ZeroCost { edge });
            }
        }

        let mut offsets = vec![0u32; node_count as usize + 1];
        for link in &edges {
            offsets[link.from as usize + 1] += 1;
        }
        for node in 0..node_count as usize {
            offsets[node + 1] += offsets[node];
        }
        let mut next = offsets.clone();
        let mut outgoing = vec![0u32; edges.len()];
        for (number, link) in (0u32..).zip(&edges) {
            let slot = &mut next[link.from as usize];
            outgoing[*slot as usize] = number;
            *slot += 1;
        }

        Ok(FlowNetwork {
            node_count,
            edges,
            offsets,
            outgoing,
        })
    }

    /// The number of nodes.
    pub fn node_count(&self) -> u32 {
        self.node_count
    }

    /// The edges, by number.
    pub fn edges(&self) -> &[FlowEdge] {
        &self.edges
    }

    fn outgoing(&self, node: u32) -> &[u32] {
        let node = node as usize;
        &self.outgoing[self.offsets[node] as usize..self.offsets[node + 1] as usize]
    }
}

/// One amount moved over one route. A shipment split over several routes has several.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowRoute {
    /// Position of the shipment in the list given to [`allocate`].
    pub shipment: usize,
    /// How much moves, above zero.
    pub amount: Fx,
    /// Total cost of the edges.
    pub cost: u64,
    /// Edge numbers from the origin to the destination.
    pub edges: Vec<u32>,
}

/// What [`allocate`] decided.
///
/// At every node, what arrives over the edges plus what was sent from it equals what leaves over
/// the edges plus what was delivered to it: nothing stays on the way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowPlan {
    /// Amount carried by every edge, by edge number; never above its capacity.
    pub edge_flow: Vec<Fx>,
    /// Amount that was not moved, by shipment position.
    pub unmet: Vec<Fx>,
    /// The routes used, in the order they were taken (so by shipment position).
    pub routes: Vec<FlowRoute>,
    /// Nodes the searches visited.
    pub visited_nodes: u64,
    /// `true` when the budget ran out while something was still to be moved. The shipments it
    /// cut short keep the rest in [`unmet`](Self::unmet); a route might have existed.
    pub truncated: bool,
}

/// How a search ended.
enum Outcome {
    Found,
    Unreachable,
    OutOfBudget,
}

/// The working memory of the searches, reused so that a short search costs little on a large
/// network.
struct Search {
    cost: Vec<u64>,
    /// The edge by which the cheapest route enters a node; meaningful where `cost` is set.
    incoming: Vec<u32>,
    settled: Vec<bool>,
    /// The nodes whose `cost` and `settled` the next search has to clear.
    touched: Vec<u32>,
    heap: BinaryHeap<Reverse<(u64, u32)>>,
}

impl Search {
    fn new(node_count: u32) -> Search {
        let count = node_count as usize;
        Search {
            cost: vec![UNREACHED; count],
            incoming: vec![NO_EDGE; count],
            settled: vec![false; count],
            touched: Vec::new(),
            heap: BinaryHeap::new(),
        }
    }

    /// Looks for the cheapest route of `shipment` over the edges with capacity left.
    fn run(
        &mut self,
        network: &FlowNetwork,
        residual: &[Fx],
        shipment: Shipment,
        budget: FlowBudget,
        visited_nodes: &mut u64,
    ) -> Outcome {
        for node in self.touched.drain(..) {
            self.cost[node as usize] = UNREACHED;
            self.settled[node as usize] = false;
        }
        self.heap.clear();

        let origin = shipment.from;
        self.cost[origin as usize] = 0;
        self.incoming[origin as usize] = NO_EDGE;
        self.touched.push(origin);
        self.heap.push(Reverse((0, origin)));

        while let Some(Reverse((spent, node))) = self.heap.pop() {
            if self.settled[node as usize] {
                continue;
            }
            if *visited_nodes >= budget.visited_nodes {
                return Outcome::OutOfBudget;
            }
            *visited_nodes += 1;
            self.settled[node as usize] = true;
            if node == shipment.to {
                return Outcome::Found;
            }
            for &number in network.outgoing(node) {
                let link = &network.edges[number as usize];
                let next = link.to as usize;
                if self.settled[next] || residual[number as usize] <= Fx::ZERO {
                    continue;
                }
                let candidate = spent.saturating_add(link.cost);
                if candidate == UNREACHED || candidate > shipment.max_cost {
                    continue;
                }
                // Every edge costs at least 1, so every optimal predecessor of `next` is settled
                // before `next` is: the lowest edge number always gets to claim it.
                if candidate < self.cost[next] {
                    if self.cost[next] == UNREACHED {
                        self.touched.push(link.to);
                    }
                    self.cost[next] = candidate;
                    self.incoming[next] = number;
                    self.heap.push(Reverse((candidate, link.to)));
                } else if candidate == self.cost[next] && number < self.incoming[next] {
                    self.incoming[next] = number;
                }
            }
        }
        Outcome::Unreachable
    }

    /// The edges of the route found to `to`, origin first.
    fn route(&self, network: &FlowNetwork, to: u32) -> Vec<u32> {
        let mut edges = Vec::new();
        let mut node = to;
        while self.incoming[node as usize] != NO_EDGE {
            let number = self.incoming[node as usize];
            edges.push(number);
            node = network.edges[number as usize].from;
        }
        edges.reverse();
        edges
    }
}

/// Moves `shipments` over `network` by the rules of the [module docs](self).
///
/// A shipment whose origin is its destination is delivered without a route. When the budget
/// runs out, what was routed until then stays in the plan, the rest is
/// [`unmet`](FlowPlan::unmet) and the plan is [`truncated`](FlowPlan::truncated).
///
/// # Errors
///
/// The first shipment, by position, that names an unknown node or has a negative amount.
/// Nothing is allocated then.
pub fn allocate(
    network: &FlowNetwork,
    shipments: &[Shipment],
    budget: FlowBudget,
) -> Result<FlowPlan, FlowError> {
    for (position, shipment) in shipments.iter().enumerate() {
        let unknown = [shipment.from, shipment.to]
            .into_iter()
            .find(|&node| node >= network.node_count);
        if let Some(node) = unknown {
            return Err(FlowError::ShipmentNode {
                shipment: position,
                node,
            });
        }
        if shipment.amount < Fx::ZERO {
            return Err(FlowError::NegativeAmount { shipment: position });
        }
    }

    let mut residual: Vec<Fx> = network.edges.iter().map(|edge| edge.capacity).collect();
    let mut search = Search::new(network.node_count);
    let mut unmet = Vec::with_capacity(shipments.len());
    let mut routes = Vec::new();
    let mut visited_nodes = 0;
    let mut truncated = false;

    for (position, &shipment) in shipments.iter().enumerate() {
        let mut left = if shipment.from == shipment.to {
            Fx::ZERO
        } else {
            shipment.amount
        };
        // Each route either finishes the shipment or fills an edge, so this ends.
        while left > Fx::ZERO {
            match search.run(network, &residual, shipment, budget, &mut visited_nodes) {
                Outcome::Found => {}
                Outcome::Unreachable => break,
                Outcome::OutOfBudget => {
                    truncated = true;
                    break;
                }
            }
            let edges = search.route(network, shipment.to);
            let amount = edges
                .iter()
                .fold(left, |least, &edge| least.min(residual[edge as usize]));
            for &edge in &edges {
                residual[edge as usize] -= amount;
            }
            left -= amount;
            routes.push(FlowRoute {
                shipment: position,
                amount,
                cost: search.cost[shipment.to as usize],
                edges,
            });
        }
        unmet.push(left);
    }

    let edge_flow = network
        .edges
        .iter()
        .zip(residual)
        .map(|(edge, left)| edge.capacity - left)
        .collect();
    Ok(FlowPlan {
        edge_flow,
        unmet,
        routes,
        visited_nodes,
        truncated,
    })
}
