//! Chains that fork: the one runaway an event graph shows before it runs.
//!
//! An event that starts events is a node with edges. Followed forever, a chain
//! that loops back to itself keeps the queue of the simulation at a constant size
//! when every firing starts one event of the loop, and doubles it every round
//! when some firing starts two: an event that starts itself twice, a day later,
//! queues 2^n firings after n days. `once` and a cooldown bound this (a row fires
//! the event once, or once per cooldown), so an event that has either is left out
//! of the graph.
//!
//! What is checked, exactly: among the events without `once` or a cooldown, take
//! the strongly connected components of the graph of `trigger_event` effects.
//! In a component that holds a cycle, whose events are all reachable from one
//! another, some firing starting two or more events of the component makes the
//! number of firings grow at least geometrically, so it is refused. How many
//! events one firing starts is counted along the heaviest path of its effects:
//! the two branches of an `if` are alternatives (the larger counts), and so are
//! the options of an event (one is chosen), added to what `immediate` starts.
//!
//! What it cannot know: whether a branch ever runs (triggers, `if` conditions,
//! the row an expression gives), so a fork that never happens is refused as
//! well; the runtime budget of firings per tick
//! (`parva_rules::event::EventConfig::chain_fire_budget`) is what bounds what the
//! content check let through.

use std::collections::BTreeMap;

use crate::types::EffectDef;

/// What the check reads of one event.
pub(crate) struct ForkNode {
    /// It has `once` or a cooldown: its firings per row are bounded.
    pub(crate) guarded: bool,
    /// The effects of `immediate`.
    pub(crate) immediate: Vec<EffectDef>,
    /// The effects of each option.
    pub(crate) options: Vec<Vec<EffectDef>>,
    /// The event each `trigger_event` effect starts, by the pointer of its `id`
    /// field (`/immediate/1/id`, `/options/0/effects/2/id`).
    pub(crate) targets: BTreeMap<String, usize>,
}

/// A loop that forks.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Fork {
    /// The events of the loop, ascending.
    pub(crate) members: Vec<usize>,
    /// The event one of whose firings starts several events of the loop.
    pub(crate) node: usize,
    /// How many it starts along its heaviest path.
    pub(crate) starts: u32,
    /// Pointers of the effects on that path, in document order.
    pub(crate) pointers: Vec<String>,
}

/// The forking loops of `nodes`, one per strongly connected component, ordered
/// by their lowest event.
pub(crate) fn find_forks(nodes: &[ForkNode]) -> Vec<Fork> {
    let adjacency: Vec<Vec<usize>> = nodes
        .iter()
        .map(|node| {
            if node.guarded {
                return Vec::new();
            }
            let mut next: Vec<usize> = node
                .targets
                .values()
                .copied()
                .filter(|target| nodes.get(*target).is_some_and(|other| !other.guarded))
                .collect();
            next.sort_unstable();
            next.dedup();
            next
        })
        .collect();
    let mut forks = Vec::new();
    let component = components(&adjacency);
    let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (node, &id) in component.iter().enumerate() {
        if !nodes[node].guarded {
            members.entry(id).or_default().push(node);
        }
    }
    let mut groups: Vec<Vec<usize>> = members.into_values().collect();
    groups.sort_unstable();
    for group in groups {
        let first = group[0];
        let has_cycle = group.len() > 1 || adjacency[first].contains(&first);
        if !has_cycle {
            continue;
        }
        for &node in &group {
            let inside = |pointer: &str| {
                nodes[node]
                    .targets
                    .get(pointer)
                    .is_some_and(|target| component[*target] == component[node])
            };
            let (mut starts, mut pointers) = weight(&nodes[node].immediate, "/immediate", &inside);
            let mut best: (u32, Vec<String>) = (0, Vec::new());
            for (index, effects) in nodes[node].options.iter().enumerate() {
                let found = weight(effects, &format!("/options/{index}/effects"), &inside);
                if found.0 > best.0 {
                    best = found;
                }
            }
            starts = starts.saturating_add(best.0);
            pointers.extend(best.1);
            if starts >= 2 {
                forks.push(Fork {
                    members: group.clone(),
                    node,
                    starts,
                    pointers,
                });
                break;
            }
        }
    }
    forks
}

/// How many events of the loop `effects` start along the heaviest path, and the
/// pointers of those effects. `counts(pointer)` says whether the `trigger_event`
/// at `pointer` starts an event of the loop.
fn weight(effects: &[EffectDef], base: &str, counts: &dyn Fn(&str) -> bool) -> (u32, Vec<String>) {
    let mut total = 0u32;
    let mut pointers = Vec::new();
    for (index, effect) in effects.iter().enumerate() {
        let here = format!("{base}/{index}");
        match effect {
            EffectDef::TriggerEvent { .. } => {
                let pointer = format!("{here}/id");
                if counts(&pointer) {
                    total = total.saturating_add(1);
                    pointers.push(pointer);
                }
            }
            EffectDef::If {
                then, otherwise, ..
            } => {
                let then = weight(then, &format!("{here}/then"), counts);
                let otherwise = weight(otherwise, &format!("{here}/otherwise"), counts);
                let heavier = if otherwise.0 > then.0 {
                    otherwise
                } else {
                    then
                };
                total = total.saturating_add(heavier.0);
                pointers.extend(heavier.1);
            }
            EffectDef::Set { .. } | EffectDef::Add { .. } => {}
        }
    }
    (total, pointers)
}

/// The strongly connected component of every node (Tarjan, without recursion:
/// a chain of a hundred thousand events must not exhaust the stack).
fn components(adjacency: &[Vec<usize>]) -> Vec<usize> {
    const UNSEEN: usize = usize::MAX;
    let count = adjacency.len();
    let mut index = vec![UNSEEN; count];
    let mut low = vec![0usize; count];
    let mut on_stack = vec![false; count];
    let mut component = vec![UNSEEN; count];
    let mut stack: Vec<usize> = Vec::new();
    let mut next_index = 0usize;
    let mut next_component = 0usize;
    for root in 0..count {
        if index[root] != UNSEEN {
            continue;
        }
        // (node, position of the next edge to try)
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&(node, edge)) = work.last() {
            if let Some(&target) = adjacency[node].get(edge) {
                if let Some(top) = work.last_mut() {
                    top.1 += 1;
                }
                if index[target] == UNSEEN {
                    index[target] = next_index;
                    low[target] = next_index;
                    next_index += 1;
                    stack.push(target);
                    on_stack[target] = true;
                    work.push((target, 0));
                } else if on_stack[target] {
                    low[node] = low[node].min(index[target]);
                }
            } else {
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[node]);
                }
                if low[node] == index[node] {
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        component[member] = next_component;
                        if member == node {
                            break;
                        }
                    }
                    next_component += 1;
                }
            }
        }
    }
    component
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(id: &str) -> EffectDef {
        EffectDef::TriggerEvent {
            id: id.to_owned(),
            delay_days: 1,
            scope: None,
        }
    }

    /// A node whose `immediate` starts `targets` (events by index).
    fn node(guarded: bool, targets: &[usize]) -> ForkNode {
        ForkNode {
            guarded,
            immediate: targets.iter().map(|_| chain("x")).collect(),
            options: Vec::new(),
            targets: targets
                .iter()
                .enumerate()
                .map(|(index, target)| (format!("/immediate/{index}/id"), *target))
                .collect(),
        }
    }

    #[test]
    fn components_find_the_loops() {
        // 0 -> 1 -> 2 -> 1, 3 alone.
        let adjacency = vec![vec![1], vec![2], vec![1], vec![]];
        let component = components(&adjacency);
        assert_eq!(component[1], component[2]);
        assert_ne!(component[0], component[1]);
        assert_ne!(component[3], component[1]);
    }

    #[test]
    fn a_long_chain_does_not_exhaust_the_stack() {
        let count = 200_000;
        let adjacency: Vec<Vec<usize>> = (0..count)
            .map(|i| if i + 1 < count { vec![i + 1] } else { vec![0] })
            .collect();
        let component = components(&adjacency);
        assert!(component.iter().all(|&id| id == component[0]));
    }

    #[test]
    fn only_a_loop_with_a_firing_that_starts_two_of_it_forks() {
        // A self loop twice.
        assert_eq!(find_forks(&[node(false, &[0, 0])]).len(), 1);
        // A self loop once, a ring of three once each: constant size.
        assert!(find_forks(&[node(false, &[0])]).is_empty());
        assert!(find_forks(&[node(false, &[1]), node(false, &[2]), node(false, &[0])]).is_empty());
        // A fan-out with no way back.
        assert!(find_forks(&[node(false, &[1, 1]), node(false, &[])]).is_empty());
        // A fan-out into a loop that itself does not fork.
        assert!(find_forks(&[node(false, &[1, 1]), node(false, &[1])]).is_empty());
        // Two events of a loop started by one of them.
        let forks = find_forks(&[node(false, &[1, 1]), node(false, &[0])]);
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0].members, [0, 1]);
        assert_eq!(forks[0].node, 0);
        assert_eq!(forks[0].starts, 2);
        assert_eq!(forks[0].pointers, ["/immediate/0/id", "/immediate/1/id"]);
    }

    #[test]
    fn a_guarded_event_is_outside_the_graph() {
        assert!(find_forks(&[node(true, &[0, 0])]).is_empty());
        // The guard breaks the loop a -> g -> a, so a's two starts of g are a fan-out.
        assert!(find_forks(&[node(false, &[1, 1]), node(true, &[0])]).is_empty());
        // A guard elsewhere does not cover a loop that avoids it.
        assert_eq!(
            find_forks(&[node(false, &[0, 0]), node(true, &[0])]).len(),
            1
        );
    }

    #[test]
    fn the_branches_of_an_if_are_alternatives() {
        let mut either = node(false, &[]);
        either.immediate = vec![EffectDef::If {
            condition: "true".to_owned(),
            then: vec![chain("x")],
            otherwise: vec![chain("x")],
        }];
        either.targets = [
            ("/immediate/0/then/0/id".to_owned(), 0),
            ("/immediate/0/otherwise/0/id".to_owned(), 0),
        ]
        .into_iter()
        .collect();
        assert!(find_forks(&[either]).is_empty());
    }

    #[test]
    fn options_add_their_heaviest_to_what_immediate_starts() {
        let mut event = node(false, &[0]);
        event.options = vec![vec![chain("x")], vec![chain("x"), chain("x")]];
        event
            .targets
            .insert("/options/0/effects/0/id".to_owned(), 0);
        event
            .targets
            .insert("/options/1/effects/0/id".to_owned(), 0);
        event
            .targets
            .insert("/options/1/effects/1/id".to_owned(), 0);
        let forks = find_forks(&[event]);
        assert_eq!(forks[0].starts, 3);
        assert_eq!(forks[0].pointers.len(), 3);
        // One option alone, started once, is not a fork.
        let mut single = node(false, &[]);
        single.options = vec![vec![chain("x")], vec![chain("x")]];
        single
            .targets
            .insert("/options/0/effects/0/id".to_owned(), 0);
        single
            .targets
            .insert("/options/1/effects/0/id".to_owned(), 0);
        assert!(find_forks(&[single]).is_empty());
    }
}
