//! Temporal conditions: the clock and the event history rules can ask about.
//!
//! Dates and event ages are *data*, not ambient state: a rule reads them through
//! the [`DataSource`](crate::DataSource) like any column, so evaluation stays a
//! pure function of the world and replays identically. The functions are
//!
//! | call | type | meaning |
//! |---|---|---|
//! | `tick()` | number | the current simulation tick |
//! | `year()`, `month()`, `day()` | number | the calendar date of the tick (month and day from 1) |
//! | `had_event("id", days)` | `Bool` | the event `id` fired for the primary scope (scope 0 of the schema) at most `days` days ago, today included |
//!
//! `days` is rounded down; a negative value never matches. An event that never
//! fired has no age and does not match.

use parva_det::Fx;

/// The date and tick a [`DataSource`](crate::DataSource) reports.
///
/// The default is the all-zero moment, which is what a source without a clock
/// (a test fixture, a tool) reads as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    /// Simulation tick.
    pub tick: u64,
    /// Calendar year (astronomical numbering, `0` exists).
    pub year: i32,
    /// Month, from 1.
    pub month: u8,
    /// Day of the month, from 1.
    pub day: u8,
}

/// Which part of the [`Moment`] a clock call reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockField {
    /// `tick()`.
    Tick,
    /// `year()`.
    Year,
    /// `month()`.
    Month,
    /// `day()`.
    Day,
}

impl ClockField {
    /// Source spelling of the call, without the parentheses.
    pub fn name(self) -> &'static str {
        match self {
            ClockField::Tick => "tick",
            ClockField::Year => "year",
            ClockField::Month => "month",
            ClockField::Day => "day",
        }
    }
}

impl Moment {
    /// The field as a number.
    pub fn field(self, field: ClockField) -> Fx {
        match field {
            ClockField::Tick => Fx::from_int(i64::try_from(self.tick).unwrap_or(i64::MAX)),
            ClockField::Year => Fx::from_int(i64::from(self.year)),
            ClockField::Month => Fx::from_int(i64::from(self.month)),
            ClockField::Day => Fx::from_int(i64::from(self.day)),
        }
    }
}

/// Whether an event of age `age_days` falls inside the window `days`.
///
/// `days` is floored to whole days; negative windows match nothing.
pub(crate) fn within_window(age_days: u64, days: Fx) -> bool {
    let whole = days.raw().div_euclid(parva_det::fx::SCALE);
    u64::try_from(whole).is_ok_and(|window| age_days <= window)
}
