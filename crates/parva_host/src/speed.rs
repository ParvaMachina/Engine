//! Simulation speed and the pacing arithmetic behind it.
//!
//! [`Speed`] is what a player asks for: paused, or so many ticks per second.
//! [`Pacer`] turns elapsed wall time into a number of ticks that are *owed*,
//! using integer arithmetic only, so the same sequence of elapsed times always
//! gives the same sequence of tick counts. The pacer never reads a clock; the
//! host loop hands it the time that passed, which keeps it testable without
//! sleeping.
//!
//! Two limits protect the frame loop:
//!
//! - the **per-frame tick budget** ([`PacerLimits::max_ticks_per_frame`]) caps how many
//!   owed ticks one frame may run, so the loop stays responsive to commands and
//!   speed changes;
//! - the **catch-up limit** ([`PacerLimits::max_catch_up_ticks`]) caps the debt itself.
//!   A host that fell behind (a long pause in the thread, a slow tick) does not
//!   try to replay the lost time: ticks beyond the limit are dropped and counted.

use std::time::Duration;

/// Highest accepted tick rate. Far above anything a frame loop can honour;
/// it only keeps the arithmetic obviously inside `u128`.
pub const MAX_TICKS_PER_SECOND: u32 = 1_000_000;

const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// The speed a session runs at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    /// No ticks run on their own; [`Session::step`](crate::Session::step) still works.
    Paused,
    /// Run at this many ticks per second of wall time. Build it with
    /// [`Speed::running`], which checks the range; the variant cannot be built
    /// directly outside this crate.
    #[non_exhaustive]
    Running {
        /// Target rate, `1..=`[`MAX_TICKS_PER_SECOND`].
        ticks_per_second: u32,
    },
}

impl Speed {
    /// A running speed, or `None` when the rate is zero or above [`MAX_TICKS_PER_SECOND`].
    pub fn running(ticks_per_second: u32) -> Option<Speed> {
        (1..=MAX_TICKS_PER_SECOND)
            .contains(&ticks_per_second)
            .then_some(Speed::Running { ticks_per_second })
    }

    /// Whether the speed is [`Speed::Paused`].
    pub fn is_paused(self) -> bool {
        matches!(self, Speed::Paused)
    }

    /// Rate in ticks per second; `0` when paused.
    pub fn ticks_per_second(self) -> u32 {
        match self {
            Speed::Paused => 0,
            Speed::Running { ticks_per_second } => ticks_per_second,
        }
    }
}

/// The two limits of the frame loop. See the [module docs](self).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacerLimits {
    /// Most ticks one frame runs.
    pub max_ticks_per_frame: u32,
    /// Most owed ticks kept; the rest are dropped.
    pub max_catch_up_ticks: u32,
}

/// Converts elapsed time into owed ticks.
#[derive(Clone, Debug)]
pub struct Pacer {
    speed: Speed,
    limits: PacerLimits,
    /// Fractional tick credit, in tick-nanoseconds: one tick is [`NANOS_PER_SECOND`].
    credit: u128,
    owed: u32,
}

impl Pacer {
    /// A pacer at `speed`.
    pub fn new(speed: Speed, limits: PacerLimits) -> Pacer {
        Pacer {
            speed,
            limits,
            credit: 0,
            owed: 0,
        }
    }

    /// The current speed.
    pub fn speed(&self) -> Speed {
        self.speed
    }

    /// Changes the speed. Credit and debt of the old speed are forgotten: a
    /// player who slows the game down does not owe the time spent faster.
    pub fn set_speed(&mut self, speed: Speed) {
        self.speed = speed;
        self.credit = 0;
        self.owed = 0;
    }

    /// Ticks owed right now.
    pub fn owed(&self) -> u32 {
        self.owed
    }

    /// Adds the ticks `elapsed` is worth. Returns how many ticks the catch-up
    /// limit dropped (`0` almost always).
    pub fn advance(&mut self, elapsed: Duration) -> u64 {
        let rate = u128::from(self.speed.ticks_per_second());
        if rate == 0 {
            return 0;
        }
        self.credit = self
            .credit
            .saturating_add(elapsed.as_nanos().saturating_mul(rate));
        let whole = self.credit / NANOS_PER_SECOND;
        self.credit %= NANOS_PER_SECOND;

        let limit = u128::from(self.limits.max_catch_up_ticks);
        let total = u128::from(self.owed).saturating_add(whole);
        if total > limit {
            self.owed = self.limits.max_catch_up_ticks;
            u64::try_from(total - limit).unwrap_or(u64::MAX)
        } else {
            // `total <= limit <= u32::MAX`.
            self.owed = u32::try_from(total).unwrap_or(u32::MAX);
            0
        }
    }

    /// Marks `ticks` of the debt as run.
    pub fn consume(&mut self, ticks: u32) {
        self.owed = self.owed.saturating_sub(ticks);
    }

    /// How many ticks the next frame may run: the debt, capped by the
    /// per-frame budget.
    pub fn frame_allowance(&self) -> u32 {
        self.owed.min(self.limits.max_ticks_per_frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: PacerLimits = PacerLimits {
        max_ticks_per_frame: 4,
        max_catch_up_ticks: 10,
    };

    fn running(rate: u32) -> Pacer {
        Pacer::new(Speed::running(rate).unwrap(), LIMITS)
    }

    #[test]
    fn rates_outside_the_range_are_refused() {
        assert_eq!(Speed::running(0), None);
        assert_eq!(Speed::running(MAX_TICKS_PER_SECOND + 1), None);
        assert!(Speed::running(1).is_some());
        assert!(Speed::running(MAX_TICKS_PER_SECOND).is_some());
    }

    #[test]
    fn whole_seconds_are_worth_the_rate() {
        let mut pacer = running(5);
        assert_eq!(pacer.advance(Duration::from_secs(1)), 0);
        assert_eq!(pacer.owed(), 5);
    }

    #[test]
    fn fractions_are_carried_not_lost() {
        // 3 ticks per second, 100 ms frames: 0.3 ticks each, so every ten frames pay exactly 3.
        let mut pacer = running(3);
        let mut total = 0;
        for _ in 0..10 {
            pacer.advance(Duration::from_millis(100));
            total += pacer.owed();
            let owed = pacer.owed();
            pacer.consume(owed);
        }
        assert_eq!(total, 3);
    }

    #[test]
    fn paused_owes_nothing() {
        let mut pacer = Pacer::new(Speed::Paused, LIMITS);
        assert_eq!(pacer.advance(Duration::from_secs(60)), 0);
        assert_eq!(pacer.owed(), 0);
        assert_eq!(pacer.frame_allowance(), 0);
    }

    #[test]
    fn the_frame_allowance_caps_one_frame() {
        let mut pacer = running(8);
        pacer.advance(Duration::from_secs(1));
        assert_eq!(pacer.owed(), 8);
        assert_eq!(pacer.frame_allowance(), 4);
        pacer.consume(4);
        assert_eq!(pacer.frame_allowance(), 4);
        pacer.consume(4);
        assert_eq!(pacer.frame_allowance(), 0);
    }

    #[test]
    fn the_catch_up_limit_drops_the_excess_and_counts_it() {
        let mut pacer = running(100);
        let dropped = pacer.advance(Duration::from_secs(1));
        assert_eq!(pacer.owed(), 10);
        assert_eq!(dropped, 90);
        // Already at the limit: everything new is dropped.
        assert_eq!(pacer.advance(Duration::from_secs(1)), 100);
        assert_eq!(pacer.owed(), 10);
    }

    #[test]
    fn changing_the_speed_forgets_the_old_debt() {
        let mut pacer = running(100);
        pacer.advance(Duration::from_millis(50));
        assert!(pacer.owed() > 0);
        pacer.set_speed(Speed::Paused);
        assert_eq!(pacer.owed(), 0);
        pacer.set_speed(Speed::running(1).unwrap());
        pacer.advance(Duration::from_millis(999));
        assert_eq!(pacer.owed(), 0, "the credit of the old speed must not leak");
    }

    #[test]
    fn huge_elapsed_times_do_not_overflow() {
        let mut pacer = Pacer::new(Speed::running(MAX_TICKS_PER_SECOND).unwrap(), LIMITS);
        let dropped = pacer.advance(Duration::MAX);
        assert_eq!(pacer.owed(), 10);
        assert!(dropped > 0);
    }
}
