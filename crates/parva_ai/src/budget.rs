//! The work one turn of one actor may do, counted in the things it does.
//!
//! The units are counted, never timed: they do not depend on the clock, a cache
//! or the number of threads, so a turn is cut off at the same place in every run
//! (ADR-032). Each actor has a budget of its own each turn; there is no pool the
//! actors share, which would tie what one does to the order of the others.

use parva_sim::ROW_COMMAND_LIMIT;

/// The ceilings of one turn.
///
/// A game gives a turn its ceiling ([`Turn::with_limits`](crate::Turn)), a
/// profile can only narrow it, and the engine's limit of commands per row
/// ([`ROW_COMMAND_LIMIT`]) caps the orders whatever is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Candidates the game may offer.
    pub candidates: u32,
    /// Nodes of whatever the game walks to find them (provinces, plots).
    pub nodes: u32,
    /// Bounded route searches.
    pub routes: u32,
    /// Orders given.
    pub orders: u32,
}

impl Limits {
    /// The ceilings of a turn that asks for nothing else.
    pub const DEFAULT: Limits = Limits {
        candidates: 64,
        nodes: 512,
        routes: 2,
        orders: ROW_COMMAND_LIMIT,
    };

    /// The lower of each ceiling of `self` and `other`.
    #[must_use]
    pub fn narrowed(self, other: Limits) -> Limits {
        Limits {
            candidates: self.candidates.min(other.candidates),
            nodes: self.nodes.min(other.nodes),
            routes: self.routes.min(other.routes),
            orders: self.orders.min(other.orders),
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits::DEFAULT
    }
}

/// What a turn has used of its [`Limits`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Candidates offered.
    pub candidates: u32,
    /// Nodes visited.
    pub nodes: u32,
    /// Route searches made.
    pub routes: u32,
    /// Orders given.
    pub orders: u32,
}

/// The budget of one turn: what may be done, what was done, and whether anything
/// was left out for it.
///
/// Candidates and orders are counted by the framework. Nodes and routes are the
/// game's own walking, so the game asks before it walks ([`Budget::node`],
/// [`Budget::route`]) and leaves out the rest, in a fixed order.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    limits: Limits,
    used: Usage,
    truncated: bool,
}

/// Takes `units` of what is left of `limit`.
fn take(used: &mut u32, limit: u32, units: u32) -> bool {
    if units > limit.saturating_sub(*used) {
        return false;
    }
    *used += units;
    true
}

impl Budget {
    pub(crate) fn new(limits: Limits) -> Budget {
        Budget {
            limits: limits.narrowed(Limits {
                candidates: u32::MAX,
                nodes: u32::MAX,
                routes: u32::MAX,
                orders: ROW_COMMAND_LIMIT,
            }),
            used: Usage::default(),
            truncated: false,
        }
    }

    /// Takes `units` nodes. `false`, with nothing taken and the turn counted as
    /// truncated, when fewer are left.
    pub fn node(&mut self, units: u32) -> bool {
        let taken = take(&mut self.used.nodes, self.limits.nodes, units);
        self.truncated |= !taken;
        taken
    }

    /// Takes one route search. `false`, with the turn counted as truncated, when
    /// none is left.
    pub fn route(&mut self) -> bool {
        let taken = take(&mut self.used.routes, self.limits.routes, 1);
        self.truncated |= !taken;
        taken
    }

    pub(crate) fn candidate(&mut self) -> bool {
        let taken = take(&mut self.used.candidates, self.limits.candidates, 1);
        self.truncated |= !taken;
        taken
    }

    /// Whether another order may be given; counts the turn as truncated when not.
    pub(crate) fn has_order(&mut self) -> bool {
        let left = self.used.orders < self.limits.orders;
        self.truncated |= !left;
        left
    }

    pub(crate) fn count_order(&mut self) {
        self.used.orders = self.used.orders.saturating_add(1);
    }

    /// The ceilings.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// What was used.
    pub fn used(&self) -> Usage {
        self.used
    }

    /// Marks the turn as truncated: for a limit of the game's own that cut its
    /// work short.
    pub fn truncate(&mut self) {
        self.truncated = true;
    }

    /// Whether something was left out.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_budget_takes_nothing_past_its_limit_and_remembers_it_cut() {
        let mut budget = Budget::new(Limits {
            candidates: 2,
            nodes: 5,
            routes: 1,
            orders: 100,
        });
        assert_eq!(budget.limits().orders, ROW_COMMAND_LIMIT);
        assert!(budget.node(3) && !budget.is_truncated());
        assert!(!budget.node(3));
        assert!(budget.node(2));
        assert_eq!(budget.used().nodes, 5);
        assert!(budget.is_truncated());
        assert!(budget.route() && !budget.route());
        assert!(budget.candidate() && budget.candidate() && !budget.candidate());
        assert_eq!(budget.used().candidates, 2);
    }

    #[test]
    fn narrowing_takes_the_lower_of_each() {
        let narrow = Limits {
            candidates: 4,
            nodes: 9_000,
            routes: 0,
            orders: 3,
        };
        assert_eq!(
            Limits::DEFAULT.narrowed(narrow),
            Limits {
                candidates: 4,
                nodes: 512,
                routes: 0,
                orders: 3,
            }
        );
    }
}
