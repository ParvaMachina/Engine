//! Calendar properties: day <-> date round trips and the duration arithmetic
//! contract, on the Gregorian and a uniform calendar.

use std::sync::Arc;

use parva_sim::{
    Calendar, CalendarError, Clock, Date, Day, DayCalendar, Era, MAX_YEAR, Schedule,
    UniformCalendar,
};
use proptest::prelude::*;

/// Days covering roughly +-800,000 years: well inside the supported range.
const WIDE: i64 = 300_000_000;

fn valid_date(calendar: &impl Calendar, year: i32, month: u8, day: u8) -> Date {
    let month = month % calendar.months_per_year() + 1;
    let len = calendar.days_in_month(year, month).unwrap();
    Date::new(year, month, day % len + 1)
}

fn gregorian_date() -> impl Strategy<Value = Date> {
    (-5_000i32..5_000, any::<u8>(), any::<u8>())
        .prop_map(|(year, month, day)| valid_date(&DayCalendar, year, month, day))
}

// --- anchors ------------------------------------------------------------------------

#[test]
fn gregorian_anchors() {
    let cal = DayCalendar;
    assert_eq!(cal.day_of(Date::new(1, 1, 1)), Ok(Day(0)));
    assert_eq!(cal.date_of(Day(0)), Ok(Date::new(1, 1, 1)));
    assert_eq!(cal.day_of(Date::new(1970, 1, 1)), Ok(Day(719_162)));
    assert_eq!(
        cal.day_of(Date::new(2000, 3, 1)).unwrap().0 - cal.day_of(Date::new(2000, 2, 1)).unwrap().0,
        29
    );
    // Negative days are years before 1 CE; year 0 exists and is a leap year.
    assert_eq!(cal.date_of(Day(-1)), Ok(Date::new(0, 12, 31)));
    assert_eq!(cal.date_of(Day(-366)), Ok(Date::new(0, 1, 1)));
    assert_eq!(cal.days_in_month(0, 2), Some(29));
    assert_eq!(cal.days_in_month(1900, 2), Some(28));
    assert_eq!(cal.days_in_month(2000, 2), Some(29));
    assert_eq!(cal.days_in_month(-4, 2), Some(29));
    assert_eq!(cal.days_in_year(2000), 366);
    assert_eq!(cal.days_in_year(2001), 365);
    assert_eq!(cal.days_in_year(1900), 365);
    assert!(!cal.is_valid(Date::new(1900, 2, 29)));
    assert!(!cal.is_valid(Date::new(2001, 13, 1)));
    assert!(!cal.is_valid(Date::new(2001, 4, 31)));
    assert!(!cal.is_valid(Date::new(2001, 0, 1)));
    assert!(!cal.is_valid(Date::new(2001, 1, 0)));
    assert_eq!(
        cal.day_of(Date::new(1900, 2, 29)),
        Err(CalendarError::InvalidDate(Date::new(1900, 2, 29)))
    );
    assert_eq!(cal.day_of_year(Date::new(2000, 12, 31)), Ok(366));
    assert_eq!(cal.day_of_year(Date::new(2001, 12, 31)), Ok(365));
}

#[test]
fn eras_and_display() {
    assert_eq!(Date::new(44, 3, 15).era_year(), (Era::Common, 44));
    assert_eq!(Date::new(0, 1, 1).era_year(), (Era::Before, 1));
    assert_eq!(Date::new(-43, 3, 15).era_year(), (Era::Before, 44));
    assert_eq!(Date::new(1444, 11, 11).to_string(), "1444-11-11");
    assert_eq!(Date::new(-43, 3, 15).to_string(), "0044 BCE-03-15");
}

#[test]
fn out_of_range_is_an_error_not_a_wrap() {
    let cal = DayCalendar;
    assert_eq!(cal.date_of(Day(i64::MAX)), Err(CalendarError::OutOfRange));
    assert_eq!(cal.date_of(Day(i64::MIN)), Err(CalendarError::OutOfRange));
    let last = Date::new(MAX_YEAR, 12, 31);
    assert!(cal.is_valid(last));
    assert_eq!(cal.add_days(last, 1), Err(CalendarError::OutOfRange));
    assert_eq!(cal.add_days(last, i64::MAX), Err(CalendarError::OutOfRange));
    assert_eq!(cal.add_months(last, 1), Err(CalendarError::OutOfRange));
    assert_eq!(
        cal.add_years(last, i64::MAX),
        Err(CalendarError::OutOfRange)
    );
    assert!(!cal.is_valid(Date::new(MAX_YEAR + 1, 1, 1)));
    let first = Date::new(-MAX_YEAR, 1, 1);
    assert_eq!(cal.add_days(first, -1), Err(CalendarError::OutOfRange));
}

#[test]
fn month_arithmetic_clamps_to_the_month_end() {
    let cal = DayCalendar;
    assert_eq!(
        cal.add_months(Date::new(2001, 1, 31), 1),
        Ok(Date::new(2001, 2, 28))
    );
    assert_eq!(
        cal.add_months(Date::new(2000, 1, 31), 1),
        Ok(Date::new(2000, 2, 29))
    );
    assert_eq!(
        cal.add_months(Date::new(2000, 1, 31), 3),
        Ok(Date::new(2000, 4, 30))
    );
    assert_eq!(
        cal.add_months(Date::new(2000, 3, 31), -1),
        Ok(Date::new(2000, 2, 29))
    );
    assert_eq!(
        cal.add_months(Date::new(2000, 1, 15), -1),
        Ok(Date::new(1999, 12, 15))
    );
    assert_eq!(
        cal.add_months(Date::new(1, 1, 15), -1),
        Ok(Date::new(0, 12, 15))
    );
    assert_eq!(
        cal.add_years(Date::new(2000, 2, 29), 1),
        Ok(Date::new(2001, 2, 28))
    );
    assert_eq!(
        cal.add_years(Date::new(2000, 2, 29), 4),
        Ok(Date::new(2004, 2, 29))
    );
    // Clamping makes month arithmetic non-invertible past the 28th.
    let jan31 = Date::new(2001, 1, 31);
    let there_and_back = cal
        .add_months(cal.add_months(jan31, 1).unwrap(), -1)
        .unwrap();
    assert_eq!(there_and_back, Date::new(2001, 1, 28));
    // Whole months between dates.
    assert_eq!(
        cal.months_between(Date::new(2001, 1, 31), Date::new(2001, 2, 28)),
        Ok(1)
    );
    assert_eq!(
        cal.months_between(Date::new(2001, 1, 15), Date::new(2001, 2, 14)),
        Ok(0)
    );
    assert_eq!(
        cal.months_between(Date::new(2001, 1, 15), Date::new(2001, 2, 15)),
        Ok(1)
    );
    assert_eq!(
        cal.months_between(Date::new(2001, 2, 15), Date::new(2001, 1, 15)),
        Ok(-1)
    );
    assert_eq!(
        cal.months_between(Date::new(2001, 2, 15), Date::new(2001, 1, 16)),
        Ok(0)
    );
    assert_eq!(
        cal.months_between(Date::new(1999, 12, 1), Date::new(2001, 1, 1)),
        Ok(13)
    );
}

// --- Gregorian properties ---------------------------------------------------------

proptest! {
    #[test]
    fn gregorian_day_date_day_round_trips(day in -WIDE..WIDE) {
        let cal = DayCalendar;
        let date = cal.date_of(Day(day)).unwrap();
        prop_assert!(cal.is_valid(date), "{date:?}");
        prop_assert_eq!(cal.day_of(date), Ok(Day(day)));
    }

    #[test]
    fn gregorian_date_day_date_round_trips(date in gregorian_date()) {
        let cal = DayCalendar;
        let day = cal.day_of(date).unwrap();
        prop_assert_eq!(cal.date_of(day), Ok(date));
    }

    #[test]
    fn consecutive_days_are_consecutive_dates(day in -WIDE..WIDE) {
        let cal = DayCalendar;
        let today = cal.date_of(Day(day)).unwrap();
        let tomorrow = cal.date_of(Day(day + 1)).unwrap();
        prop_assert!(today < tomorrow);
        let len = cal.days_in_month(today.year, today.month).unwrap();
        let expected = if today.day < len {
            Date::new(today.year, today.month, today.day + 1)
        } else if today.month < 12 {
            Date::new(today.year, today.month + 1, 1)
        } else {
            Date::new(today.year + 1, 1, 1)
        };
        prop_assert_eq!(tomorrow, expected);
    }

    #[test]
    fn day_order_is_date_order(a in gregorian_date(), b in gregorian_date()) {
        let cal = DayCalendar;
        prop_assert_eq!(cal.day_of(a).unwrap().cmp(&cal.day_of(b).unwrap()), a.cmp(&b));
    }

    #[test]
    fn add_days_is_exact(date in gregorian_date(), n in -2_000_000i64..2_000_000) {
        let cal = DayCalendar;
        let moved = cal.add_days(date, n).unwrap();
        let from = cal.day_of(date).unwrap();
        let to = cal.day_of(moved).unwrap();
        prop_assert_eq!(from.checked_days_until(to), Some(n));
        prop_assert_eq!(cal.add_days(moved, -n), Ok(date));
        // Adding is associative.
        prop_assert_eq!(
            cal.add_days(cal.add_days(date, n).unwrap(), 17),
            cal.add_days(date, n + 17)
        );
    }

    #[test]
    fn add_months_moves_the_month_index_exactly(date in gregorian_date(), n in -50_000i64..50_000) {
        let cal = DayCalendar;
        let moved = cal.add_months(date, n).unwrap();
        prop_assert!(cal.is_valid(moved));
        prop_assert_eq!(
            cal.month_index(moved).unwrap() - cal.month_index(date).unwrap(),
            n
        );
        let len = cal.days_in_month(moved.year, moved.month).unwrap();
        prop_assert_eq!(moved.day, date.day.min(len));
    }

    #[test]
    fn add_months_is_associative_and_invertible_up_to_the_28th(
        date in gregorian_date(),
        a in -30_000i64..30_000,
        b in -30_000i64..30_000,
    ) {
        let cal = DayCalendar;
        let date = Date::new(date.year, date.month, date.day.min(28));
        let stepwise = cal.add_months(cal.add_months(date, a).unwrap(), b).unwrap();
        prop_assert_eq!(stepwise, cal.add_months(date, a + b).unwrap());
        prop_assert_eq!(cal.add_months(cal.add_months(date, a).unwrap(), -a), Ok(date));
    }

    #[test]
    fn add_years_is_twelve_months_each(date in gregorian_date(), n in -4_000i64..4_000) {
        let cal = DayCalendar;
        prop_assert_eq!(cal.add_years(date, n), cal.add_months(date, 12 * n));
        let moved = cal.add_years(date, n).unwrap();
        prop_assert_eq!(i64::from(moved.year) - i64::from(date.year), n);
        prop_assert_eq!(moved.month, date.month);
    }

    #[test]
    fn months_between_brackets_the_target(a in gregorian_date(), b in gregorian_date()) {
        let cal = DayCalendar;
        let n = cal.months_between(a, b).unwrap();
        if a <= b {
            prop_assert!(n >= 0);
            prop_assert!(cal.add_months(a, n).unwrap() <= b);
            prop_assert!(b < cal.add_months(a, n + 1).unwrap());
        } else {
            prop_assert!(n <= 0);
            prop_assert!(cal.add_months(a, n).unwrap() >= b);
            prop_assert!(b > cal.add_months(a, n - 1).unwrap());
        }
    }

    #[test]
    fn months_between_inverts_add_months(date in gregorian_date(), n in -20_000i64..20_000) {
        let cal = DayCalendar;
        let moved = cal.add_months(date, n).unwrap();
        // Clamping can leave the result a day short of a whole month, never more.
        let measured = cal.months_between(date, moved).unwrap();
        prop_assert_eq!(measured, n);
    }

    #[test]
    fn day_of_year_counts_from_one(date in gregorian_date()) {
        let cal = DayCalendar;
        let n = cal.day_of_year(date).unwrap();
        prop_assert!(n >= 1 && n <= cal.days_in_year(date.year));
        let jan1 = Date::new(date.year, 1, 1);
        prop_assert_eq!(cal.add_days(jan1, i64::from(n) - 1), Ok(date));
    }
}

// --- the uniform calendar ---------------------------------------------------------

proptest! {
    #[test]
    fn uniform_round_trips(months in 1u8..=24, per_month in 1u8..=60, day in -50_000i64..50_000) {
        let cal = UniformCalendar::new(months, per_month).unwrap();
        let date = cal.date_of(Day(day)).unwrap();
        prop_assert!(cal.is_valid(date), "{date:?}");
        prop_assert_eq!(cal.day_of(date), Ok(Day(day)));
        prop_assert_eq!(cal.date_of(Day(day + 1)).map(|next| next > date), Ok(true));
    }

    #[test]
    fn uniform_arithmetic_has_no_clamping(
        months in 1u8..=24,
        per_month in 1u8..=60,
        year in -3_000i32..3_000,
        month in any::<u8>(),
        day in any::<u8>(),
        n in -10_000i64..10_000,
    ) {
        let cal = UniformCalendar::new(months, per_month).unwrap();
        let date = valid_date(&cal, year, month, day);
        let moved = cal.add_months(date, n).unwrap();
        prop_assert_eq!(moved.day, date.day);
        prop_assert_eq!(cal.add_months(moved, -n), Ok(date));
        prop_assert_eq!(cal.days_in_year(year), u32::from(months) * u32::from(per_month));
        prop_assert_eq!(
            cal.add_years(date, n).unwrap().year,
            i32::try_from(i64::from(date.year) + n).unwrap()
        );
    }
}

#[test]
fn uniform_calendar_rejects_degenerate_shapes_and_dates() {
    assert!(UniformCalendar::new(0, 30).is_none());
    assert!(UniformCalendar::new(12, 0).is_none());
    let cal = UniformCalendar::new(10, 36).unwrap();
    assert_eq!(cal.day_of(Date::new(1, 1, 1)), Ok(Day(0)));
    assert_eq!(cal.day_of(Date::new(2, 1, 1)), Ok(Day(360)));
    assert_eq!(cal.date_of(Day(-1)), Ok(Date::new(0, 10, 36)));
    assert!(!cal.is_valid(Date::new(1, 11, 1)));
    assert!(!cal.is_valid(Date::new(1, 1, 37)));
}

/// Ticks in `0..ticks` on which a system with `schedule` owns `key`.
fn owned_ticks(clock: &Clock, schedule: Schedule, key: u64, ticks: u64) -> Vec<u64> {
    (0..ticks)
        .filter(|tick| {
            let info = clock.info_at(*tick).unwrap();
            schedule
                .slice_at(&info)
                .is_some_and(|slice| slice.contains(key))
        })
        .collect()
}

// --- the clock and the schedules ----------------------------------------------------

proptest! {
    #[test]
    fn the_clock_maps_ticks_to_consecutive_dates(start in -WIDE..WIDE, tick in 0u64..100_000) {
        let clock = Clock::new(Arc::new(DayCalendar), Day(start));
        let info = clock.info_at(tick).unwrap();
        prop_assert_eq!(info.day, Day(start + i64::try_from(tick).unwrap()));
        prop_assert_eq!(clock.date_at(tick), Ok(info.date));
        prop_assert!(clock.date_at(tick + 1).unwrap() > info.date);
        prop_assert_eq!(info.days_in_month, DayCalendar.days_in_month(info.date.year, info.date.month).unwrap());
        prop_assert_eq!(info.days_in_year, DayCalendar.days_in_year(info.date.year));
        prop_assert!(info.day_of_year >= 1 && info.day_of_year <= info.days_in_year);
    }

    /// Over one calendar month a monthly staggered system owns each key on exactly one day.
    #[test]
    fn monthly_staggering_owns_each_key_once(year in -2_000i32..2_000, month in 0u8..12, key in any::<u64>()) {
        let cal = DayCalendar;
        let first = cal.day_of(Date::new(year, month + 1, 1)).unwrap();
        let clock = Clock::new(Arc::new(DayCalendar), first);
        let len = u64::from(cal.days_in_month(year, month + 1).unwrap());
        let owned = (0..len)
            .filter(|tick| {
                let info = clock.info_at(*tick).unwrap();
                Schedule::monthly()
                    .staggered()
                    .slice_at(&info)
                    .is_some_and(|slice| slice.contains(key))
            })
            .count();
        prop_assert_eq!(owned, 1);
    }

    /// A staggered monthly key runs on the same day of the month every month, so
    /// two runs are always one month apart (28..=31 days), never bunched up.
    #[test]
    fn monthly_staggering_has_a_steady_cadence(start in -WIDE..WIDE, key in any::<u64>()) {
        let clock = Clock::new(Arc::new(DayCalendar), Day(start));
        let runs = owned_ticks(&clock, Schedule::monthly().staggered(), key, 3 * 366);
        prop_assert!(runs.len() >= 34, "{} runs in three years", runs.len());
        for pair in runs.windows(2) {
            let gap = pair[1] - pair[0];
            prop_assert!((28..=31).contains(&gap), "gap of {gap} days");
        }
    }

    /// The same for a yearly key: one year (364..=366 days) between runs.
    #[test]
    fn yearly_staggering_has_a_steady_cadence(start in -WIDE..WIDE, key in any::<u64>()) {
        let clock = Clock::new(Arc::new(DayCalendar), Day(start));
        let runs = owned_ticks(&clock, Schedule::yearly().staggered(), key, 6 * 366);
        prop_assert!(runs.len() >= 5, "{} runs in six years", runs.len());
        for pair in runs.windows(2) {
            let gap = pair[1] - pair[0];
            prop_assert!((364..=366).contains(&gap), "gap of {gap} days");
        }
    }

    /// Unstaggered monthly work runs on the first day of the month and no other.
    #[test]
    fn monthly_runs_on_day_one_only(start in -WIDE..WIDE, tick in 0u64..5_000) {
        let clock = Clock::new(Arc::new(DayCalendar), Day(start));
        let info = clock.info_at(tick).unwrap();
        prop_assert_eq!(Schedule::monthly().slice_at(&info).is_some(), info.date.day == 1);
        prop_assert_eq!(
            Schedule::yearly().slice_at(&info).is_some(),
            info.date.day == 1 && info.date.month == 1
        );
    }
}
