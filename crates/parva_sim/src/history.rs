//! History rings: a column's recent past, kept in the state.
//!
//! `#[history(len = 120, every = "monthly")]` on a canonical column makes the
//! derive add a sibling column `<name>_history` whose cells are
//! [`Ring<T, N>`]: the last `N` values the column had when the engine sampled it.
//! The ring is part of the state: hashed, saved, snapshotted and visible to
//! rules ("the treasury twelve months ago") and to charts after a load.
//!
//! Sampling is a system, because state only changes through systems.
//! [`history_systems`] returns one exclusive system per sampling frequency the
//! table uses; the game registers them on the [`SimBuilder`](crate::SimBuilder).
//! A system samples every *live* row and leaves free slots alone, so a recycled
//! slot starts with an empty ring.
//!
//! A ring has no "filled" marker: slots that were never written hold the
//! value type's default. A consumer that must tell "zero" from "not yet
//! recorded" keeps a second column (or samples a counter).

use crate::column::Cell;
use crate::command::{ByteReader, DecodeError};
use crate::effect::ApplyCtx;
use crate::reflect::CellValue;
use crate::schedule::Schedule;
use crate::system::{Access, ExclusiveFn, SystemError, SystemSpec};
use crate::table::Table;
use parva_det::{ByteSink, CanonWriter};

/// Largest ring a history column can have.
pub const MAX_HISTORY_LEN: usize = u16::MAX as usize;

/// How often a history column is sampled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HistoryEvery {
    /// Every tick.
    Daily,
    /// On the first day of each month.
    Monthly,
    /// On the first day of each year.
    Yearly,
}

impl HistoryEvery {
    /// The schedule of the sampling system.
    pub const fn schedule(self) -> Schedule {
        match self {
            HistoryEvery::Daily => Schedule::daily(),
            HistoryEvery::Monthly => Schedule::monthly(),
            HistoryEvery::Yearly => Schedule::yearly(),
        }
    }

    /// Lowercase name, as written in `#[history(every = "..")]`.
    pub const fn name(self) -> &'static str {
        match self {
            HistoryEvery::Daily => "daily",
            HistoryEvery::Monthly => "monthly",
            HistoryEvery::Yearly => "yearly",
        }
    }
}

/// A fixed-width ring of the last `N` values of a column.
///
/// Canonical form: the `N` slots in storage order, then the head (`u16`, the
/// slot the next sample goes to). Two rings are equal when slots and head are.
///
/// `N` is checked when a ring is built: `1..=65535`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ring<T: Cell, const N: usize> {
    slots: Vec<T>,
    head: u16,
}

impl<T: Cell, const N: usize> Ring<T, N> {
    const VALID: () = assert!(
        N >= 1 && N <= MAX_HISTORY_LEN,
        "a history ring holds between 1 and 65535 samples"
    );

    /// A ring of `N` default values, the head at slot `0`.
    pub fn new() -> Self {
        let () = Self::VALID;
        Ring {
            slots: vec![T::default(); N],
            head: 0,
        }
    }

    /// Number of slots, `N`.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Records a sample, overwriting the oldest one.
    pub fn push(&mut self, value: T) {
        let head = usize::from(self.head);
        self.slots[head] = value;
        // `N <= u16::MAX`, so the next head fits.
        self.head = u16::try_from((head + 1) % N).unwrap_or(0);
    }

    /// The sample `age` pushes ago: `0` is the latest. `None` from `N` on.
    pub fn back(&self, age: usize) -> Option<&T> {
        if age >= N {
            return None;
        }
        let head = usize::from(self.head);
        self.slots.get((head + N - 1 - age) % N)
    }

    /// The latest sample (the default value before the first push).
    pub fn latest(&self) -> &T {
        self.back(0).unwrap_or(&self.slots[0])
    }

    /// The `N` slots from the oldest to the newest.
    pub fn iter(&self) -> impl Iterator<Item = &T> + '_ {
        let head = usize::from(self.head);
        self.slots[head..].iter().chain(self.slots[..head].iter())
    }

    /// The slot the next sample goes to.
    pub fn head(&self) -> usize {
        usize::from(self.head)
    }
}

impl<T: Cell, const N: usize> Default for Ring<T, N> {
    fn default() -> Self {
        Ring::new()
    }
}

impl<T: Cell, const N: usize> Cell for Ring<T, N> {
    const TYPE_NAME: &'static str = "Ring";
    const HEAP_BYTES: usize = N * (std::mem::size_of::<T>() + T::HEAP_BYTES);

    fn write_canon<S: ByteSink>(&self, writer: &mut CanonWriter<S>) {
        for slot in &self.slots {
            slot.write_canon(writer);
        }
        writer.write_u16(self.head);
    }

    fn read_canon(reader: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let () = Self::VALID;
        let mut slots = Vec::with_capacity(N);
        for _ in 0..N {
            slots.push(T::read_canon(reader)?);
        }
        let head = reader.read_u16()?;
        if usize::from(head) >= N {
            return Err(DecodeError::Invalid);
        }
        Ok(Ring { slots, head })
    }

    fn to_value(&self) -> CellValue {
        CellValue::Series(self.iter().map(Cell::to_value).collect())
    }
}

/// A sampling system the derive declares for a table: the frequency and the
/// system's name (`history:<table>:<every>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistorySampler {
    /// How often it runs.
    pub every: HistoryEvery,
    /// The system's registration name.
    pub system: &'static str,
}

/// A table with `#[history]` columns. Implemented by the derive.
pub trait HistoryTable: Table {
    /// The samplers the table needs, one per distinct frequency.
    const SAMPLERS: &'static [HistorySampler];

    /// Records the current value of every history column whose frequency is
    /// `every`, for every live row.
    fn sample_history(&mut self, every: HistoryEvery);
}

fn sample_daily<T: HistoryTable>(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    sample::<T>(ctx, HistoryEvery::Daily)
}

fn sample_monthly<T: HistoryTable>(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    sample::<T>(ctx, HistoryEvery::Monthly)
}

fn sample_yearly<T: HistoryTable>(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    sample::<T>(ctx, HistoryEvery::Yearly)
}

fn sample<T: HistoryTable>(ctx: &mut ApplyCtx<'_>, every: HistoryEvery) -> Result<(), SystemError> {
    ctx.table_mut::<T>()?.sample_history(every);
    Ok(())
}

/// The sampling systems of table `T`, ready for
/// [`SimBuilder::add_system`](crate::SimBuilder::add_system): exclusive
/// systems that write only `T`.
pub fn history_systems<T: HistoryTable>() -> Vec<SystemSpec> {
    T::SAMPLERS
        .iter()
        .map(|sampler| {
            let run: ExclusiveFn = match sampler.every {
                HistoryEvery::Daily => sample_daily::<T>,
                HistoryEvery::Monthly => sample_monthly::<T>,
                HistoryEvery::Yearly => sample_yearly::<T>,
            };
            SystemSpec::exclusive(
                sampler.system,
                sampler.every.schedule(),
                Access::new().write::<T>(),
                run,
            )
        })
        .collect()
}
