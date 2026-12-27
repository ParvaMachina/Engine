//! System frequency and per-entity staggering.
//!
//! A [`Schedule`] says on which ticks a system runs: every tick, every `n`
//! ticks, on the first day of each month, or on the first day of each year.
//!
//! **Staggering** spreads a periodic job over the whole period instead of
//! running it on one boundary day (the Cogarium monthly-by-actor pattern). A
//! staggered system runs on *every* tick of the period and receives a
//! [`Slice`] naming the share of entities it owns that day: key `k` belongs to
//! the slice when `k % count == index`. Over one period each key is therefore
//! handled exactly once, and the load is flat instead of spiking on day one.
//! A system whose key is a row index walks only its share with the table's
//! `ids_in(ctx.slice())` instead of asking `owns` for every row.
//!
//! The period a staggered run is spread over is the calendar's *shortest* month
//! ([`Calendar::shortest_month`](crate::Calendar::shortest_month), 28 days in
//! the Gregorian calendar) or *shortest* year (365 days), not the current one.
//! The trade-off: a key runs on the same day of the month (or of the year) every
//! time, so the gap between two runs is exactly one month (one year), never a
//! few days after a long month and two months after a short one; the cost is
//! that the days past the shortest month (29th to 31st) and the 366th day of a
//! leap year do no staggered work. Over any one period every key is still handled
//! exactly once.
//!
//! **A start offset** ([`Schedule::starting_after`]) keeps a staggered system off
//! the first ticks of its period: it does nothing on them and spreads its keys
//! over the rest, so a monthly system offset by one starts on the 2nd and cuts
//! the month into one slice fewer. It is for work that should not land on the
//! day the unstaggered monthly and yearly systems already load. Every key is
//! still handled exactly once per period.

use crate::calendar::TickInfo;

/// How often a system runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frequency {
    /// Every tick.
    Daily,
    /// On ticks divisible by the period (tick `0` included).
    Every(u64),
    /// On the first day of each month.
    Monthly,
    /// On the first day of each year.
    Yearly,
}

/// Errors of an invalid [`Schedule`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleError {
    /// `Every(0)`.
    #[error("a period of zero ticks is not a schedule")]
    ZeroPeriod,
    /// A daily system has no period to spread over.
    #[error("a daily system cannot be staggered")]
    StaggeredDaily,
    /// A start offset on a schedule that is not staggered.
    #[error("only a staggered system can have a start offset")]
    OffsetWithoutStagger,
    /// A start offset that leaves no tick of the period to run on.
    #[error("the start offset leaves no tick of the period")]
    OffsetPastPeriod,
}

/// The share of entities a staggered run owns. See the [module docs](self).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slice {
    index: u64,
    count: u64,
}

impl Slice {
    /// Every key (the slice of a run that is not staggered).
    pub const ALL: Slice = Slice { index: 0, count: 1 };

    /// Slice number `index` of `count` (`index` is reduced modulo `count`).
    pub const fn new(index: u64, count: u64) -> Slice {
        if count == 0 {
            return Slice { index: 0, count: 0 };
        }
        Slice {
            index: index % count,
            count,
        }
    }

    /// This slice's position.
    pub const fn index(self) -> u64 {
        self.index
    }

    /// Number of slices the period is cut into.
    pub const fn count(self) -> u64 {
        self.count
    }

    /// Whether `key` (an entity id, a row index) belongs to this slice.
    pub const fn contains(self, key: u64) -> bool {
        self.count != 0 && key % self.count == self.index
    }
}

/// When a system runs. Build one with [`Schedule::daily`], [`Schedule::every`],
/// [`Schedule::monthly`] or [`Schedule::yearly`], optionally
/// [`Schedule::staggered`] and, staggered,
/// [`Schedule::starting_after`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    frequency: Frequency,
    staggered: bool,
    offset: u32,
}

impl Schedule {
    /// Every tick.
    pub const fn daily() -> Schedule {
        Schedule {
            frequency: Frequency::Daily,
            staggered: false,
            offset: 0,
        }
    }

    /// Every `period` ticks.
    pub const fn every(period: u64) -> Schedule {
        Schedule {
            frequency: Frequency::Every(period),
            staggered: false,
            offset: 0,
        }
    }

    /// First day of each month.
    pub const fn monthly() -> Schedule {
        Schedule {
            frequency: Frequency::Monthly,
            staggered: false,
            offset: 0,
        }
    }

    /// First day of each year.
    pub const fn yearly() -> Schedule {
        Schedule {
            frequency: Frequency::Yearly,
            staggered: false,
            offset: 0,
        }
    }

    /// The same frequency, spread over its period by entity key.
    pub const fn staggered(self) -> Schedule {
        Schedule {
            frequency: self.frequency,
            staggered: true,
            offset: self.offset,
        }
    }

    /// The same staggered schedule, doing nothing on the first `ticks` ticks of
    /// each period and spreading its keys over the rest (see the
    /// [module docs](self)).
    pub const fn starting_after(self, ticks: u32) -> Schedule {
        Schedule {
            frequency: self.frequency,
            staggered: self.staggered,
            offset: ticks,
        }
    }

    /// The frequency.
    pub const fn frequency(self) -> Frequency {
        self.frequency
    }

    /// Whether runs are staggered.
    pub const fn is_staggered(self) -> bool {
        self.staggered
    }

    /// The ticks at the start of each period on which a staggered system does
    /// nothing ([`Schedule::starting_after`]).
    pub const fn start_offset(self) -> u32 {
        self.offset
    }

    /// Checks the schedule is well formed. Whether a start offset fits a
    /// monthly or a yearly period depends on the calendar:
    /// [`SimBuilder::build`](crate::SimBuilder::build) checks that.
    pub fn validate(self) -> Result<(), ScheduleError> {
        match (self.frequency, self.staggered) {
            (Frequency::Every(0), _) => Err(ScheduleError::ZeroPeriod),
            (Frequency::Daily, true) => Err(ScheduleError::StaggeredDaily),
            (_, false) if self.offset != 0 => Err(ScheduleError::OffsetWithoutStagger),
            (Frequency::Every(period), true) if u64::from(self.offset) >= period => {
                Err(ScheduleError::OffsetPastPeriod)
            }
            _ => Ok(()),
        }
    }

    /// [`Schedule::validate`] for the periods `calendar` sets.
    pub(crate) fn validate_in(
        self,
        calendar: &dyn crate::calendar::Calendar,
    ) -> Result<(), ScheduleError> {
        let period = match (self.frequency, self.staggered) {
            (Frequency::Monthly, true) => u32::from(calendar.shortest_month()),
            (Frequency::Yearly, true) => calendar.shortest_year(),
            _ => return Ok(()),
        };
        if self.offset != 0 && self.offset >= period {
            return Err(ScheduleError::OffsetPastPeriod);
        }
        Ok(())
    }

    /// The slice a system with this schedule owns on `info`'s tick, or `None`
    /// when it does not run that tick. Assumes [`Schedule::validate`] passed.
    pub fn slice_at(self, info: &TickInfo) -> Option<Slice> {
        // The slice of tick `index` of a period of `count` ticks.
        let spread = |index: u64, count: u64| {
            let offset = u64::from(self.offset);
            let index = index.checked_sub(offset)?;
            let count = count.saturating_sub(offset);
            (index < count).then(|| Slice::new(index, count))
        };
        match (self.frequency, self.staggered) {
            (Frequency::Daily, _) => Some(Slice::ALL),
            (Frequency::Every(0), _) => None,
            (Frequency::Every(period), false) => {
                info.tick.is_multiple_of(period).then_some(Slice::ALL)
            }
            (Frequency::Every(period), true) => spread(info.tick % period, period),
            (Frequency::Monthly, false) => (info.date.day == 1).then_some(Slice::ALL),
            (Frequency::Monthly, true) => spread(
                u64::from(info.date.day.saturating_sub(1)),
                u64::from(info.month_cycle),
            ),
            (Frequency::Yearly, false) => {
                (info.date.month == 1 && info.date.day == 1).then_some(Slice::ALL)
            }
            (Frequency::Yearly, true) => spread(
                u64::from(info.day_of_year.saturating_sub(1)),
                u64::from(info.year_cycle),
            ),
        }
    }
}
