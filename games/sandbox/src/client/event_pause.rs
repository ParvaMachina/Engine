//! The game stops when the played country is asked something (a pending choice), and goes on at
//! the speed it had once everything that waits is answered.
//!
//! The host does the stopping: it is given [`pause_condition`] and runs no tick after the one a
//! choice of the player opens at ([`parva_host::pause`]). The simulation is not told and runs
//! the same either way. What is left to the client is what follows an answer ([`EventPause`]).
//!
//! - A choice stops the game once. When the player runs on without answering, the same choice
//!   does not stop it again; a new one does.
//! - A speed the player sets by hand ends the stop: nothing goes on by itself after that.

use std::collections::{BTreeMap, BTreeSet};

use parva_host::{PauseCondition, Speed};
use parva_sim::{PendingChoiceTable, RowId, World};

use crate::sim::commands::issuer_of;
use crate::sim::tables::CountryTable;

/// Ticks an answered choice may still read as waiting before the answer counts as not taken.
const ANSWER_GRACE_TICKS: u64 = 32;

/// Collects the pending choices of the countries the AI does not order, as raw row ids.
pub fn waiting_for_player(world: &World, keys: &mut BTreeSet<u64>) {
    let (Some(countries), Some(pending)) = (
        world.table::<CountryTable>(),
        world.table::<PendingChoiceTable>(),
    ) else {
        return;
    };
    let players: BTreeSet<u32> = countries
        .ids()
        .filter(|id| countries.get_ai(*id) == Some(false))
        .map(|id| issuer_of(id).0)
        .collect();
    keys.extend(
        pending
            .ids()
            .filter(|id| {
                pending
                    .get(*id)
                    .is_some_and(|choice| players.contains(&choice.owner))
            })
            .map(RowId::to_raw),
    );
}

/// The rule the sandbox gives its host.
pub fn pause_condition() -> PauseCondition {
    PauseCondition::new(waiting_for_player)
}

/// What an answer calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterAnswer {
    /// The host stopped the running game and nothing waits any more: go on at this speed.
    Resume(Speed),
    /// The game stays paused and nothing waits any more: run the one tick that applies the
    /// answers.
    Step,
    /// Other choices wait, or the game runs anyway.
    Nothing,
}

/// The choices of the player that wait and the answers on their way.
#[derive(Debug, Default)]
pub struct EventPause {
    waiting: BTreeSet<u64>,
    /// Answered choices to the tick the answer was given at.
    answered: BTreeMap<u64, u64>,
    tick: u64,
}

impl EventPause {
    /// The choices answered that the simulation has not taken yet.
    pub fn answered(&self) -> &BTreeMap<u64, u64> {
        &self.answered
    }

    /// Looks at the choices `waiting` for the player at `tick` and returns the answered ones
    /// that still wait long after: they are open again.
    pub fn observe(&mut self, tick: u64, waiting: BTreeSet<u64>) -> Vec<u64> {
        // The world went back: what was answered has not happened yet.
        if tick < self.tick {
            self.answered.clear();
        }
        self.tick = tick;
        let reopened: Vec<u64> = self
            .answered
            .iter()
            .filter(|(choice, at)| {
                waiting.contains(*choice) && tick > at.saturating_add(ANSWER_GRACE_TICKS)
            })
            .map(|(choice, _)| *choice)
            .collect();
        for choice in &reopened {
            self.answered.remove(choice);
        }
        self.answered.retain(|choice, _| waiting.contains(choice));
        self.waiting = waiting;
        reopened
    }

    /// The player answered `choice`. `held` is the speed the host that stopped goes back to,
    /// `None` when it did not stop by itself; `paused` is whether the game is paused.
    pub fn answer(&mut self, choice: u64, held: Option<Speed>, paused: bool) -> AfterAnswer {
        self.answered.insert(choice, self.tick);
        if self
            .waiting
            .iter()
            .any(|waiting| !self.answered.contains_key(waiting))
        {
            return AfterAnswer::Nothing;
        }
        match held {
            Some(resume) if !resume.is_paused() => AfterAnswer::Resume(resume),
            _ if paused => AfterAnswer::Step,
            _ => AfterAnswer::Nothing,
        }
    }

    /// The world was replaced (a loaded game).
    pub fn world_replaced(&mut self) {
        self.waiting.clear();
        self.answered.clear();
        self.tick = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speed() -> Speed {
        Speed::running(30).expect("a speed")
    }

    fn set(choices: &[u64]) -> BTreeSet<u64> {
        choices.iter().copied().collect()
    }

    #[test]
    fn the_last_answer_lets_a_stopped_game_go_on() {
        let mut pause = EventPause::default();
        pause.observe(5, set(&[7, 8]));
        assert_eq!(pause.answer(7, Some(speed()), true), AfterAnswer::Nothing);
        assert_eq!(
            pause.answer(8, Some(speed()), true),
            AfterAnswer::Resume(speed())
        );
    }

    #[test]
    fn a_paused_game_takes_one_tick_and_a_running_one_nothing() {
        let mut pause = EventPause::default();
        pause.observe(5, set(&[7]));
        // Paused by the player, or stopped while it was only stepped.
        assert_eq!(pause.answer(7, None, true), AfterAnswer::Step);
        assert_eq!(
            pause.answer(7, Some(Speed::Paused), true),
            AfterAnswer::Step
        );
        assert_eq!(pause.answer(7, None, false), AfterAnswer::Nothing);
    }

    #[test]
    fn going_back_or_loading_forgets_the_answers() {
        let mut pause = EventPause::default();
        pause.observe(40, set(&[7]));
        pause.answer(7, None, true);
        assert!(pause.answered().contains_key(&7));
        pause.observe(39, set(&[7]));
        assert!(pause.answered().is_empty(), "not answered at that tick");
        pause.answer(7, None, true);
        pause.world_replaced();
        assert!(pause.answered().is_empty());
    }

    #[test]
    fn an_answer_that_is_not_taken_opens_the_choice_again() {
        let mut pause = EventPause::default();
        pause.observe(5, set(&[7]));
        pause.answer(7, Some(speed()), true);
        assert!(pause.observe(6, set(&[7])).is_empty());
        let late = 6 + ANSWER_GRACE_TICKS;
        assert_eq!(pause.observe(late, set(&[7])), [7]);
        assert!(pause.answered().is_empty());
    }
}
