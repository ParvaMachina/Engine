//! AI framework: goals, memory, counted budgets and scoring by content (layer 2,
//! ADR-032).
//!
//! The crate holds what every computer-played actor needs and no mechanic of any
//! game: **the game's Rust code offers candidates, content scores them**.
//!
//! - [`tables`]: the `ai_goal` and `ai_memory` tables, state like any other,
//!   bounded to [`MAX_GOALS`] and [`MAX_MEMORIES`] rows per actor;
//! - [`profile`]: the content kind `ai_profile`, the weights and score
//!   expressions that make one actor's character, in the rule language;
//! - [`turn`]: the two turns of an actor. A [`strategy`] turn, run rarely,
//!   keeps its goals; an [`operation`] turn, run often, turns the candidates of
//!   those goals into commands;
//! - [`budget`]: work counted in candidates, visited nodes, route searches and
//!   orders, never in time;
//! - [`confirm`]: how a command says it went through, which is what tells a
//!   refused order from an accepted one;
//! - [`trace`]: why an actor decided as it did. Every turn tells the causality
//!   log what it looked at and chose, and a [`DecisionTracer`] installed as the
//!   probe captures one actor's candidates, score trees and knowledge ages as
//!   they are worked out.
//!
//! # Wiring a game
//!
//! 1. Declare a [`Vocabulary`]: the goal kinds, the actions and the scopes their
//!    expressions may name.
//! 2. Register the `ai_profile` kind ([`register_profiles`]), and compile the
//!    built content with [`Profiles::compile`]. A definition of the game refers
//!    to its profile with a `Ref<`[`AiProfileKind`]`>`.
//! 3. Add the tables to the world ([`add_tables`]) and to the saves: register
//!    [`AiGoalTable`] and [`AiMemoryTable`], declare [`row_ref_columns`] and the
//!    two index columns of [`Vocabulary::content_columns`].
//! 4. Implement [`Strategist`] and [`Operator`], and register two row systems
//!    ([`SystemSpec::decide_each`](parva_sim::SystemSpec::decide_each)) over the
//!    actor table, each with [`access`] added to its declaration, which also
//!    reads the tables of the targets. A row function builds an
//!    [`ActorView`](parva_sim::ActorView) and a [`Turn`], and calls [`strategy`]
//!    or [`operation`]. The game reads what its actor holds and remembers with
//!    [`Turn::goals`] and [`Turn::recall`].
//! 5. In `apply` of every command an action with [`Confirm::ByCommand`] sends,
//!    call [`confirm`].
//!
//! `tests/common` is a small game wired this way.
//!
//! # Knowledge and determinism
//!
//! Scores read through [`KnownData`](parva_rules::KnownData): what the actor
//! knows (ADR-031), not what is. A turn is a function of the tick's snapshot:
//! candidates are cut off in the order they were offered, ties are broken by
//! score, then name, then target row, and the only randomness is the actor's own
//! stream ([`Turn::rng`]). The crate root enforces the determinism rules of
//! ADR-010.

#![deny(clippy::float_arithmetic)]

pub mod budget;
mod effects;
pub mod profile;
mod score;
pub mod tables;
pub mod trace;
pub mod turn;

pub use budget::{Budget, Limits, Usage};
pub use effects::{Forget, Remember, confirm, forget_actor};
pub use profile::{
    ActionDef, ActionKind, AiProfileKind, BackoffDef, BudgetDef, Confirm, DefinitionError,
    FeatureTable, GoalDef, GoalKind, PROFILE_KIND, Profile, ProfileError, Profiles, Vocabulary,
    register_profiles,
};
pub use tables::{
    AiGoal, AiGoalId, AiGoalTable, AiMemory, AiMemoryId, AiMemoryTable, GOAL_KIND_IDS, Goal,
    MAX_GOALS, MAX_MEMORIES, MEMORY_KEY_IDS, Memory, access, add_tables, row_ref_columns,
};
pub use trace::{CandidateTrace, DecisionTracer, KnowledgeRead, TurnKind, TurnTrace};
pub use turn::{
    ActionOffer, ActionOffers, Choice, GoalOffer, GoalOffers, Operator, Progress, Ranked, Stage,
    Strategist, Turn, TurnReport, Verdict, operation, strategy,
};
