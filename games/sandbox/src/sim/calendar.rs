//! The sandbox calendar: days, grouped into the proleptic Gregorian months and
//! years the engine's [`DayCalendar`] provides.
//!
//! Tick `0` is the first day of [`START_YEAR`]. A year is 365 or 366 ticks, so
//! the monthly systems run on the first of each month and the staggered ones
//! spread their work over the 28 days every month has (see [`parva_sim::Schedule`]).

use std::sync::Arc;

use parva_sim::{Calendar, Date, Day, DayCalendar};

/// The year the simulation starts in.
pub const START_YEAR: i32 = 1400;

/// The calendar the simulation runs on.
pub fn calendar() -> Arc<dyn Calendar> {
    Arc::new(DayCalendar)
}

/// The day number of tick `0`: the first of January of [`START_YEAR`].
pub fn start_day() -> Day {
    // The date is valid, so the lookup cannot fail; the fallback keeps the
    // function total without a panic path.
    DayCalendar
        .day_of(Date::new(START_YEAR, 1, 1))
        .unwrap_or(Day(0))
}

/// The date of tick `tick`; the first day, for a tick no date exists for.
pub fn date_of(tick: u64) -> Date {
    let days = i64::try_from(tick).unwrap_or(i64::MAX);
    DayCalendar
        .date_of(Day(start_day().0.saturating_add(days)))
        .unwrap_or(Date::new(START_YEAR, 1, 1))
}
