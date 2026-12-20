//! Calendar: the day counter and the game-provided mapping to dates.
//!
//! The engine counts [`Day`]s; what a day *means* (months, years, eras) is a
//! [`Calendar`] the game supplies (ADR-009). One tick is one day in M1, so the
//! simulation clock is [`Clock`]: tick `t` is day `start_day + t`.
//!
//! The engine ships two calendars: [`DayCalendar`], the proleptic Gregorian
//! calendar with day `0` = `0001-01-01`, and [`UniformCalendar`], a fixed
//! `months x days` calendar for games that do not want real-world months.
//!
//! # Years, eras and negative dates
//!
//! [`Date::year`] is astronomical: year `1` follows year `0`, which follows
//! year `-1`. Days before the epoch are negative and map to years `<= 0`.
//! [`Date::era_year`] gives the human reading (`1 BCE` is year `0`).
//!
//! # Duration arithmetic
//!
//! - [`Calendar::add_days`] is exact: `day_of(add_days(d, n)) == day_of(d) + n`.
//! - [`Calendar::add_months`] moves the month index by exactly `n` and keeps
//!   the day of month, **clamped to the length of the target month**
//!   (`Jan 31 + 1 month = Feb 28/29`). It is therefore not invertible and not
//!   associative for days past the 28th; for day <= 28 it is both.
//! - [`Calendar::add_years`] is `add_months(12 * n)` (`Feb 29 + 1 year = Feb 28`).
//! - [`Calendar::months_between`] returns the whole months `n` such that
//!   `add_months(from, n) <= to < add_months(from, n + 1)` (mirrored for `to < from`).
//!
//! Every operation is checked: nothing wraps or saturates, out-of-range
//! results are [`CalendarError::OutOfRange`]. Supported years are
//! `-MAX_YEAR..=MAX_YEAR`.

use std::fmt;
use std::sync::Arc;

/// Largest supported absolute (astronomical) year.
pub const MAX_YEAR: i32 = 1_000_000;

/// Errors of calendar conversions and arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CalendarError {
    /// The date does not exist in the calendar.
    #[error("{0} is not a valid date")]
    InvalidDate(Date),
    /// The day, tick or result is outside the supported range.
    #[error("the day or date is outside the supported calendar range")]
    OutOfRange,
}

/// A day number. `0` is the calendar's epoch; negative days come before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(pub i64);

impl Day {
    /// `self + days`, or `None` on overflow.
    pub const fn checked_add(self, days: i64) -> Option<Day> {
        match self.0.checked_add(days) {
            Some(value) => Some(Day(value)),
            None => None,
        }
    }

    /// Signed number of days from `self` to `other` (`other - self`), or
    /// `None` on overflow.
    pub const fn checked_days_until(self, other: Day) -> Option<i64> {
        other.0.checked_sub(self.0)
    }
}

/// Which side of the epoch of eras a year is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Era {
    /// Year `1` and later.
    Common,
    /// Year `0` and earlier (year `0` is `1 BCE`).
    Before,
}

/// A calendar date. Fields order chronologically, so the derived `Ord` is the
/// time order of valid dates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    /// Astronomical year (`0` exists, negative years come before it).
    pub year: i32,
    /// Month, from `1`.
    pub month: u8,
    /// Day of month, from `1`.
    pub day: u8,
}

impl Date {
    /// Builds a date without validating it; the calendar decides validity.
    pub const fn new(year: i32, month: u8, day: u8) -> Date {
        Date { year, month, day }
    }

    /// The year as people read it: era and a positive year number
    /// (`year 0` is `(Before, 1)`).
    pub fn era_year(self) -> (Era, u32) {
        if self.year >= 1 {
            (Era::Common, self.year.unsigned_abs())
        } else {
            // `1 - year` is at most `1 + 2^31`, which fits in `u32`.
            (Era::Before, 1 + self.year.unsigned_abs())
        }
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (era, year) = self.era_year();
        match era {
            Era::Common => write!(f, "{year:04}-{:02}-{:02}", self.month, self.day),
            Era::Before => write!(f, "{year:04} BCE-{:02}-{:02}", self.month, self.day),
        }
    }
}

/// The game's mapping between day numbers and dates. See the
/// [module docs](self) for the arithmetic contract.
///
/// Implementations must have a constant number of months per year, and
/// `date_of` / `day_of` must be inverse bijections between the supported day
/// range and the valid dates.
pub trait Calendar: Send + Sync {
    /// Months in every year (constant).
    fn months_per_year(&self) -> u8;

    /// Days in the shortest month of any year. A staggered monthly system
    /// spreads its work over this many days (see [`Schedule`](crate::Schedule)).
    fn shortest_month(&self) -> u8;

    /// Days in the shortest year. A staggered yearly system spreads its work
    /// over this many days.
    fn shortest_year(&self) -> u32;

    /// Days in `month` of `year`; `None` when the month does not exist or the
    /// year is outside `-MAX_YEAR..=MAX_YEAR`.
    fn days_in_month(&self, year: i32, month: u8) -> Option<u8>;

    /// The date of a day.
    fn date_of(&self, day: Day) -> Result<Date, CalendarError>;

    /// The day of a date.
    fn day_of(&self, date: Date) -> Result<Day, CalendarError>;

    /// Whether `date` exists in this calendar.
    fn is_valid(&self, date: Date) -> bool {
        matches!(
            self.days_in_month(date.year, date.month),
            Some(len) if date.day >= 1 && date.day <= len
        )
    }

    /// Days in `year`.
    fn days_in_year(&self, year: i32) -> u32 {
        (1..=self.months_per_year())
            .filter_map(|month| self.days_in_month(year, month))
            .map(u32::from)
            .sum()
    }

    /// One-based day of the year of `date`.
    fn day_of_year(&self, date: Date) -> Result<u32, CalendarError> {
        let first = self.day_of(Date::new(date.year, 1, 1))?;
        let this = self.day_of(date)?;
        let offset = first
            .checked_days_until(this)
            .ok_or(CalendarError::OutOfRange)?;
        u32::try_from(offset + 1).map_err(|_| CalendarError::OutOfRange)
    }

    /// `date` moved by `days` (negative goes back). Exact.
    fn add_days(&self, date: Date, days: i64) -> Result<Date, CalendarError> {
        let day = self.day_of(date)?;
        self.date_of(day.checked_add(days).ok_or(CalendarError::OutOfRange)?)
    }

    /// `date` moved by `months`; the day of month is clamped to the length of
    /// the target month.
    fn add_months(&self, date: Date, months: i64) -> Result<Date, CalendarError> {
        let index = self.month_index(date)?;
        let index = index.checked_add(months).ok_or(CalendarError::OutOfRange)?;
        let per_year = i64::from(self.months_per_year());
        let year =
            i32::try_from(index.div_euclid(per_year)).map_err(|_| CalendarError::OutOfRange)?;
        let month =
            u8::try_from(index.rem_euclid(per_year) + 1).map_err(|_| CalendarError::OutOfRange)?;
        let len = self
            .days_in_month(year, month)
            .ok_or(CalendarError::OutOfRange)?;
        Ok(Date::new(year, month, date.day.min(len)))
    }

    /// `date` moved by `years` (twelve calendar months each in the Gregorian
    /// calendar); the day of month is clamped like [`Calendar::add_months`].
    fn add_years(&self, date: Date, years: i64) -> Result<Date, CalendarError> {
        let months = years
            .checked_mul(i64::from(self.months_per_year()))
            .ok_or(CalendarError::OutOfRange)?;
        self.add_months(date, months)
    }

    /// Whole months from `from` to `to`: the `n` with
    /// `add_months(from, n) <= to < add_months(from, n + 1)` when `to >= from`,
    /// and the mirrored value (`<= 0`) when `to < from`.
    fn months_between(&self, from: Date, to: Date) -> Result<i64, CalendarError> {
        let raw = self.month_index(to)? - self.month_index(from)?;
        let mut months = raw;
        if raw > 0 && self.add_months(from, raw)? > to {
            months -= 1;
        } else if raw < 0 && self.add_months(from, raw)? < to {
            months += 1;
        }
        Ok(months)
    }

    /// Months since year 0, month 1 (a total order on months). Validates `date`.
    fn month_index(&self, date: Date) -> Result<i64, CalendarError> {
        if !self.is_valid(date) {
            return Err(CalendarError::InvalidDate(date));
        }
        Ok(i64::from(date.year) * i64::from(self.months_per_year()) + i64::from(date.month) - 1)
    }
}

/// Everything a system may want to know about the current tick's date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickInfo {
    /// The tick being processed.
    pub tick: u64,
    /// The day it falls on.
    pub day: Day,
    /// The date of that day.
    pub date: Date,
    /// Length of the current month in days.
    pub days_in_month: u8,
    /// One-based day of the year.
    pub day_of_year: u32,
    /// Length of the current year in days.
    pub days_in_year: u32,
    /// Days of the shortest month ([`Calendar::shortest_month`]).
    pub month_cycle: u8,
    /// Days of the shortest year ([`Calendar::shortest_year`]).
    pub year_cycle: u32,
}

/// Maps ticks to days and dates: tick `t` is day `start_day + t`.
#[derive(Clone)]
pub struct Clock {
    calendar: Arc<dyn Calendar>,
    start_day: Day,
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Clock")
            .field("start_day", &self.start_day)
            .finish_non_exhaustive()
    }
}

impl Clock {
    /// Clock whose tick `0` is `start_day` of `calendar`.
    pub fn new(calendar: Arc<dyn Calendar>, start_day: Day) -> Clock {
        Clock {
            calendar,
            start_day,
        }
    }

    /// The calendar.
    pub fn calendar(&self) -> &dyn Calendar {
        &*self.calendar
    }

    /// The day of tick `0`.
    pub fn start_day(&self) -> Day {
        self.start_day
    }

    /// The day tick `tick` falls on.
    pub fn day_at(&self, tick: u64) -> Result<Day, CalendarError> {
        let offset = i64::try_from(tick).map_err(|_| CalendarError::OutOfRange)?;
        self.start_day
            .checked_add(offset)
            .ok_or(CalendarError::OutOfRange)
    }

    /// The date tick `tick` falls on.
    pub fn date_at(&self, tick: u64) -> Result<Date, CalendarError> {
        self.calendar.date_of(self.day_at(tick)?)
    }

    /// Full [`TickInfo`] of `tick`.
    pub fn info_at(&self, tick: u64) -> Result<TickInfo, CalendarError> {
        let day = self.day_at(tick)?;
        let date = self.calendar.date_of(day)?;
        let days_in_month = self
            .calendar
            .days_in_month(date.year, date.month)
            .ok_or(CalendarError::OutOfRange)?;
        Ok(TickInfo {
            tick,
            day,
            date,
            days_in_month,
            day_of_year: self.calendar.day_of_year(date)?,
            days_in_year: self.calendar.days_in_year(date.year),
            month_cycle: self.calendar.shortest_month(),
            year_cycle: self.calendar.shortest_year(),
        })
    }
}

/// Unix day number of `0001-01-01`, the epoch of [`DayCalendar`].
const GREGORIAN_EPOCH_UNIX_DAYS: i64 = -719_162;

/// Days beyond which a day number cannot map to a supported year.
const MAX_ABS_DAYS: u64 = 400_000_000;

fn is_leap_year(year: i32) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

/// Days since `1970-01-01` of a proleptic Gregorian date (Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Inverse of [`days_from_civil`]: `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// The default calendar: proleptic Gregorian, day `0` = `0001-01-01`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DayCalendar;

impl Calendar for DayCalendar {
    fn months_per_year(&self) -> u8 {
        12
    }

    fn shortest_month(&self) -> u8 {
        28
    }

    fn shortest_year(&self) -> u32 {
        365
    }

    fn days_in_month(&self, year: i32, month: u8) -> Option<u8> {
        if year.unsigned_abs() > MAX_YEAR.unsigned_abs() {
            return None;
        }
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
            4 | 6 | 9 | 11 => Some(30),
            2 => Some(if is_leap_year(year) { 29 } else { 28 }),
            _ => None,
        }
    }

    fn date_of(&self, day: Day) -> Result<Date, CalendarError> {
        if day.0.unsigned_abs() > MAX_ABS_DAYS {
            return Err(CalendarError::OutOfRange);
        }
        let (year, month, day_of_month) = civil_from_days(day.0 + GREGORIAN_EPOCH_UNIX_DAYS);
        let year = i32::try_from(year).map_err(|_| CalendarError::OutOfRange)?;
        if year.unsigned_abs() > MAX_YEAR.unsigned_abs() {
            return Err(CalendarError::OutOfRange);
        }
        // `month` is 1..=12 and `day_of_month` 1..=31 by construction.
        Ok(Date::new(year, month as u8, day_of_month as u8))
    }

    fn day_of(&self, date: Date) -> Result<Day, CalendarError> {
        if !self.is_valid(date) {
            return Err(CalendarError::InvalidDate(date));
        }
        let unix = days_from_civil(
            i64::from(date.year),
            i64::from(date.month),
            i64::from(date.day),
        );
        Ok(Day(unix - GREGORIAN_EPOCH_UNIX_DAYS))
    }
}

/// A calendar with a fixed number of equally long months, no leap years.
/// Day `0` is year `1`, month `1`, day `1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UniformCalendar {
    months: u8,
    days_per_month: u8,
}

impl UniformCalendar {
    /// `months` per year of `days_per_month` days each; `None` if either is `0`.
    pub fn new(months: u8, days_per_month: u8) -> Option<UniformCalendar> {
        (months > 0 && days_per_month > 0).then_some(UniformCalendar {
            months,
            days_per_month,
        })
    }

    fn year_length(&self) -> i64 {
        i64::from(self.months) * i64::from(self.days_per_month)
    }
}

impl Calendar for UniformCalendar {
    fn months_per_year(&self) -> u8 {
        self.months
    }

    fn shortest_month(&self) -> u8 {
        self.days_per_month
    }

    fn shortest_year(&self) -> u32 {
        u32::from(self.months) * u32::from(self.days_per_month)
    }

    fn days_in_month(&self, year: i32, month: u8) -> Option<u8> {
        (year.unsigned_abs() <= MAX_YEAR.unsigned_abs() && (1..=self.months).contains(&month))
            .then_some(self.days_per_month)
    }

    fn date_of(&self, day: Day) -> Result<Date, CalendarError> {
        let year_length = self.year_length();
        let year = i32::try_from(day.0.div_euclid(year_length) + 1)
            .map_err(|_| CalendarError::OutOfRange)?;
        if year.unsigned_abs() > MAX_YEAR.unsigned_abs() {
            return Err(CalendarError::OutOfRange);
        }
        let within_year = day.0.rem_euclid(year_length);
        let per_month = i64::from(self.days_per_month);
        // Both quotients are below `u8::MAX + 1` by construction.
        Ok(Date::new(
            year,
            (within_year / per_month + 1) as u8,
            (within_year % per_month + 1) as u8,
        ))
    }

    fn day_of(&self, date: Date) -> Result<Day, CalendarError> {
        if !self.is_valid(date) {
            return Err(CalendarError::InvalidDate(date));
        }
        let per_month = i64::from(self.days_per_month);
        Ok(Day((i64::from(date.year) - 1) * self.year_length()
            + (i64::from(date.month) - 1) * per_month
            + i64::from(date.day)
            - 1))
    }
}
