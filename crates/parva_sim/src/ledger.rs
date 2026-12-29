//! The ledger: the one way a balance changes (ADR-021, ADR-024).
//!
//! A **balance** is an [`Fx`] column of a game's own table marked with
//! `#[balance]`: money, a stock of goods, a head count. The column stays where it
//! is (it is read, observed, framed and saved like any other), but the derive
//! gives it **no setter and no write access to the column**. It changes only by
//! a posting, which moves an amount between two accounts:
//!
//! ```ignore
//! #[derive(Table)]
//! #[table(name = "country", id = CountryId)]
//! struct Country {
//!     #[balance(unit = "coin", overdraft, lines)]
//!     treasury: Fx,
//! }
//!
//! #[derive(Table)]
//! #[table(name = "stock", id = StockId)]
//! struct Stock {
//!     kind: u32,
//!     #[balance(unit_by = "kind")]
//!     held: Fx,
//! }
//!
//! ledger::post(
//!     ctx,
//!     Party::External,
//!     Party::Cell(CountryTable::treasury_cell(country)),
//!     amount,
//!     Reason::new("found"),
//! )?;
//! ```
//!
//! # Units
//!
//! Every balance counts one [`Unit`]. `unit = "coin"` gives the whole column one
//! unit; `unit_by = "kind"` reads it, row by row, from the column `kind` of the
//! same row (a `u8`, `u16` or `u32`, usually an index into the content), and the
//! units of all such columns called `kind` are the same. A posting moves one unit
//! between accounts of that unit; nothing is converted.
//!
//! # Double entry and conservation
//!
//! What comes into the world or leaves it (production, consumption, birth, death,
//! an event) is posted against [`Party::External`], the other world, whose account
//! is kept by unit and [`Reason`] in the table `ledger_external`. So for every
//! unit
//!
//! ```text
//! sum of every balance column + the external account = 0
//! ```
//!
//! An external account is therefore **negative** for what came into the world and
//! positive for what left it. [`SimBuilder::add_ledger`](crate::SimBuilder::add_ledger)
//! makes the tick check this, as the invariant `ledger.conservation`, on the raw
//! values and in `i128`; a balance changed outside the ledger (a row inserted
//! with an amount and never booked, a row removed with one, a column written from
//! inside the module that declares its table) halts the simulation at the end of
//! that tick, naming the unit.
//!
//! A balance marked `lines` also has its postings added up by reason, for this
//! month and the month before, in the table `ledger_line`. The invariant
//! `ledger.lines` checks that the balance at the start of the month plus the
//! lines of the month is the balance. The month is closed by the tick itself, at
//! the start of the first day of each month.
//!
//! The lines of a removed row are dropped at a later month end, once both of its
//! months are empty.
//!
//! # Arithmetic
//!
//! Postings never saturate: an amount that does not fit is refused, as is one an
//! account without `overdraft` does not hold ([`post_up_to`] moves what is
//! there). [`apportion`] splits an amount into parts that add up to it exactly.
//!
//! # Setting up
//!
//! A game calls [`add_tables`] when it builds its world, declares its tables with
//! a [`Ledger`], and hands that to the builder. Balances the world starts with
//! (from content, or from a save of a version without a ledger) are booked once
//! with [`Ledger::open`].
//!
//! For a save the game registers `ledger_external` and `ledger_line`, declares
//! [`row_ref_columns`], and, when a `unit_by` column holds content indices,
//! declares `ledger_external.unit_member` as a reference of that content kind.
//! The column can be declared once, so one game can have only one `unit_by`
//! column name that holds content.
//!
//! # What a posting leaves behind
//!
//! Postings are not state. With the [causality log](crate::causality) on, each is
//! kept in a ring of its own, with the command, system or event that made it;
//! without it, only the balances, the external account and the lines remain.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use parva_det::{CanonWriter, Fx, StableHasher};

use crate::Table;
use crate::column::{Cell, Column};
use crate::effect::ApplyCtx;
use crate::payload::NO_REFERENCE;
use crate::system::{Access, SystemError, TableAccessError};
use crate::tag::{RawRef, RowRefColumn, TableTag, TagSource};
use crate::world::{World, WorldError};

/// What a balance counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Unit {
    family: &'static str,
    member: u32,
}

impl Unit {
    /// The unit of the balances declared `unit = "name"`.
    pub const fn named(name: &'static str) -> Unit {
        Unit {
            family: name,
            member: NO_REFERENCE,
        }
    }

    /// The unit `member` of the balances declared `unit_by = "column"`.
    pub const fn member(column: &'static str, member: u32) -> Unit {
        Unit {
            family: column,
            member,
        }
    }

    /// The name of a `unit`, or of the column of a `unit_by`.
    pub const fn family(self) -> &'static str {
        self.family
    }

    /// The value of the `unit_by` column; `None` for a `unit`.
    pub fn index(self) -> Option<u32> {
        (self.member != NO_REFERENCE).then_some(self.member)
    }
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.index() {
            Some(index) => write!(f, "{} #{index}", self.family),
            None => f.write_str(self.family),
        }
    }
}

/// Why an amount moved: the name the books are kept under.
///
/// The state keeps [`Reason::key`], a hash of the name, so renaming a reason
/// changes the world hash and starts new accounts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Reason(&'static str);

impl Reason {
    /// The balance an account had when the ledger took it up. Reserved: no
    /// posting may use it.
    pub const OPENING: Reason = Reason("opening");

    /// The reason called `name`.
    pub const fn new(name: &'static str) -> Reason {
        Reason(name)
    }

    /// Its name.
    pub const fn name(self) -> &'static str {
        self.0
    }

    /// The number the tables store for it.
    pub fn key(self) -> u32 {
        TableTag::of(self.0).0
    }
}

/// The permission to write a sealed column. Only the ledger makes one, so the
/// write methods the derive generates for balances cannot be called from
/// elsewhere.
#[derive(Debug)]
pub struct LedgerKey(());

/// The types a `unit_by` column may have.
pub trait UnitMember: Cell + Copy {
    /// The index of the unit.
    fn unit_member(self) -> u32;
}

macro_rules! impl_unit_member {
    ($($ty:ty),*) => {
        $(
            impl UnitMember for $ty {
                fn unit_member(self) -> u32 {
                    u32::from(self)
                }
            }
        )*
    };
}

impl_unit_member!(u8, u16, u32);

/// What the derive declares of one `#[balance]` column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BalanceMeta {
    /// The column.
    pub column: &'static str,
    /// The column the unit is read from (`unit_by`), or `None` (`unit`).
    pub unit_column: Option<&'static str>,
    /// Whether the balance may go below zero.
    pub overdraft: bool,
    /// Whether its postings are added up by reason and month.
    pub lines: bool,
}

/// A table with `#[balance]` columns. The derive implements it; nothing else
/// should.
pub trait BalanceTable: Table {
    /// The table name.
    const TABLE: &'static str;
    /// Its balance columns, in declaration order.
    const BALANCES: &'static [BalanceMeta];

    /// The amount and the unit of balance `balance` at slot `row`.
    #[doc(hidden)]
    fn balance_at(&self, balance: usize, row: usize) -> Option<(Fx, Unit)>;

    /// Writes balance `balance` at slot `row`.
    #[doc(hidden)]
    fn write_balance(&mut self, key: &LedgerKey, balance: usize, row: usize, value: Fx) -> bool;

    /// Adds every balance column to `totals`.
    #[doc(hidden)]
    fn add_totals(&self, totals: &mut Totals);
}

/// The sums per unit that conservation is checked on.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Totals {
    families: Vec<Family>,
}

/// Members below this are summed in a dense array.
const DENSE_MEMBERS: u32 = 1024;

#[derive(Debug)]
struct Family {
    name: &'static str,
    /// The sum of the `unit` balances.
    fixed: i128,
    /// The sums of the `unit_by` balances, by member.
    dense: Vec<i128>,
    sparse: BTreeMap<u32, i128>,
}

impl Family {
    fn add(&mut self, member: u32, raw: i128) {
        if member == NO_REFERENCE {
            self.fixed += raw;
        } else if member < DENSE_MEMBERS {
            let at = member as usize;
            if self.dense.len() <= at {
                self.dense.resize(at + 1, 0);
            }
            self.dense[at] += raw;
        } else {
            *self.sparse.entry(member).or_default() += raw;
        }
    }

    fn units(&self) -> impl Iterator<Item = (Unit, i128)> + '_ {
        let fixed = std::iter::once((Unit::named(self.name), self.fixed));
        let dense = (0u32..)
            .zip(&self.dense)
            .map(|(member, sum)| (Unit::member(self.name, member), *sum));
        let sparse = self
            .sparse
            .iter()
            .map(|(member, sum)| (Unit::member(self.name, *member), *sum));
        fixed.chain(dense).chain(sparse)
    }
}

/// The sum of one chunk, kept in 64-bit halves so that the loop stays cheap. A
/// chunk has at most 2^20 rows, so neither half overflows.
fn sum_cells(cells: &[Fx]) -> i128 {
    let (mut high, mut low) = (0i64, 0i64);
    for cell in cells {
        let raw = cell.raw();
        high += raw >> 32;
        low += raw & 0xFFFF_FFFF;
    }
    (i128::from(high) << 32) + i128::from(low)
}

impl Totals {
    fn family(&mut self, name: &'static str) -> &mut Family {
        let at = match self.families.iter().position(|family| family.name == name) {
            Some(at) => at,
            None => {
                self.families.push(Family {
                    name,
                    fixed: 0,
                    dense: Vec::new(),
                    sparse: BTreeMap::new(),
                });
                self.families.len() - 1
            }
        };
        &mut self.families[at]
    }

    /// Adds a column of one unit.
    pub fn add(&mut self, unit: &'static str, column: &Column<Fx>) {
        self.family(unit).fixed += column.chunks().map(sum_cells).sum::<i128>();
    }

    /// Adds a column whose unit is read from `members`.
    pub fn add_by<M: UnitMember>(
        &mut self,
        family: &'static str,
        column: &Column<Fx>,
        members: &Column<M>,
    ) {
        let family = self.family(family);
        for (value, member) in column.iter().zip(members.iter()) {
            // Free slots and empty stocks, the common case, add nothing.
            if value.raw() != 0 {
                family.add(member.unit_member(), i128::from(value.raw()));
            }
        }
    }

    fn units(&self) -> impl Iterator<Item = (Unit, i128)> + '_ {
        self.families.iter().flat_map(Family::units)
    }
}

/// The amount and unit of a live row, or `None`.
type Held = Option<(Fx, Unit)>;

/// How the ledger reaches one table without knowing its type.
struct TableOps {
    table: &'static str,
    balances: &'static [BalanceMeta],
    /// `false` when the world has no such table.
    totals: fn(&World, &mut Totals) -> bool,
    /// The amount and unit of a live row, from the world.
    peek: fn(&World, usize, u64) -> Held,
    /// The same, within the declared access of a context.
    read: fn(&ApplyCtx<'_>, usize, u64) -> Result<Held, TableAccessError>,
    /// Refuses a context that may not write the table.
    claim: fn(&mut ApplyCtx<'_>) -> Result<(), TableAccessError>,
    write: fn(&mut ApplyCtx<'_>, usize, usize, Fx) -> Result<(), TableAccessError>,
}

trait HasOps {
    const OPS: &'static TableOps;
}

impl<T: BalanceTable> HasOps for T {
    const OPS: &'static TableOps = &TableOps {
        table: T::TABLE,
        balances: T::BALANCES,
        totals: totals_of::<T>,
        peek: peek_of::<T>,
        read: read_of::<T>,
        claim: claim_of::<T>,
        write: write_of::<T>,
    };
}

fn totals_of<T: BalanceTable>(world: &World, totals: &mut Totals) -> bool {
    let Some(table) = world.table::<T>() else {
        return false;
    };
    table.add_totals(totals);
    true
}

fn slot_of(raw: u64) -> u32 {
    u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(u32::MAX)
}

fn live_balance<T: BalanceTable>(table: &T, balance: usize, raw: u64) -> Option<(Fx, Unit)> {
    let slot = slot_of(raw);
    let (generation, alive) = table.slot_state(slot)?;
    if !alive || u64::from(generation) != raw >> 32 {
        return None;
    }
    table.balance_at(balance, slot as usize)
}

fn peek_of<T: BalanceTable>(world: &World, balance: usize, raw: u64) -> Option<(Fx, Unit)> {
    live_balance(world.table::<T>()?, balance, raw)
}

fn read_of<T: BalanceTable>(
    ctx: &ApplyCtx<'_>,
    balance: usize,
    raw: u64,
) -> Result<Option<(Fx, Unit)>, TableAccessError> {
    Ok(live_balance(ctx.table::<T>()?, balance, raw))
}

fn claim_of<T: BalanceTable>(ctx: &mut ApplyCtx<'_>) -> Result<(), TableAccessError> {
    ctx.table_mut::<T>().map(|_| ())
}

fn write_of<T: BalanceTable>(
    ctx: &mut ApplyCtx<'_>,
    balance: usize,
    row: usize,
    value: Fx,
) -> Result<(), TableAccessError> {
    ctx.table_mut::<T>()?
        .write_balance(&LedgerKey(()), balance, row, value);
    Ok(())
}

/// One balance of one row. A game gets it from the method the derive generates
/// for the column (`CountryTable::treasury_cell(id)`).
#[derive(Clone, Copy)]
pub struct BalanceCell {
    ops: &'static TableOps,
    balance: usize,
    row: u64,
}

impl BalanceCell {
    /// The balance `balance` of the row with the raw id `row`. Used by the
    /// generated code.
    #[doc(hidden)]
    pub fn new<T: BalanceTable>(balance: usize, row: u64) -> BalanceCell {
        BalanceCell {
            ops: <T as HasOps>::OPS,
            balance,
            row,
        }
    }

    /// The table.
    pub fn table(&self) -> &'static str {
        self.ops.table
    }

    /// The column.
    pub fn column(&self) -> &'static str {
        self.ops
            .balances
            .get(self.balance)
            .map_or("", |meta| meta.column)
    }

    /// The raw id of the row ([`RowId::to_raw`](crate::RowId::to_raw)).
    pub fn row(&self) -> u64 {
        self.row
    }

    fn meta(&self) -> Option<&'static BalanceMeta> {
        self.ops.balances.get(self.balance)
    }

    fn key(&self) -> (&'static str, usize, u64) {
        (self.ops.table, self.balance, self.row)
    }
}

impl PartialEq for BalanceCell {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for BalanceCell {}

impl PartialOrd for BalanceCell {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BalanceCell {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

impl fmt::Debug for BalanceCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}",
            self.table(),
            slot_of(self.row),
            self.column()
        )
    }
}

/// One side of a posting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Party {
    /// A balance in the world.
    Cell(BalanceCell),
    /// Outside the world: where production, consumption, births, deaths and
    /// events come from and go to.
    External,
}

/// Why the ledger refused. Nothing was written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    /// A table access outside the declaration, or a missing table.
    #[error(transparent)]
    Table(#[from] TableAccessError),
    /// Amounts are never negative: swap the two sides instead.
    #[error("an amount of {0} is negative")]
    NegativeAmount(Fx),
    /// A unit of the posting has no balance in it: both sides are
    /// [`Party::External`], or a batch moves the unit only outside the world.
    #[error("a posting needs an account in the world")]
    NoAccount,
    /// The row of a balance is not live.
    #[error("{0:?} is not a live row")]
    DeadRow(BalanceCell),
    /// The row of a `unit_by` balance names no unit.
    #[error("{0:?} has no unit")]
    NoUnit(BalanceCell),
    /// The two sides count different units.
    #[error("cannot move {from} into {to}")]
    UnitMismatch {
        /// The unit of the side the amount leaves.
        from: Unit,
        /// The unit of the side it enters.
        to: Unit,
    },
    /// An account without `overdraft` does not hold the amount.
    #[error("{cell:?} holds {balance}, {amount} is needed")]
    Insufficient {
        /// The account.
        cell: BalanceCell,
        /// What it holds.
        balance: Fx,
        /// What would leave it.
        amount: Fx,
    },
    /// A balance, an external account or a line would not fit.
    #[error("an amount of {0} overflows")]
    Overflow(Unit),
    /// What a batch takes and what it gives of a unit are not equal.
    #[error("the batch does not balance in {unit}: it gives {difference} more than it takes")]
    Unbalanced {
        /// The unit.
        unit: Unit,
        /// Given minus taken.
        difference: Fx,
    },
    /// Two reasons of one posting are stored under the same key.
    #[error("the reasons `{first}` and `{second}` hash alike: rename one")]
    ReasonClash {
        /// One name.
        first: &'static str,
        /// The other.
        second: &'static str,
    },
    /// A posting used [`Reason::OPENING`].
    #[error("the reason `opening` is reserved")]
    ReservedReason,
    /// [`Ledger::open`] on books that already have entries.
    #[error("the ledger already has entries")]
    NotEmpty,
    /// A ledger table has no free row.
    #[error("the ledger table is full")]
    Full,
}

impl From<LedgerError> for SystemError {
    fn from(error: LedgerError) -> SystemError {
        match error {
            LedgerError::Table(table) => SystemError::Table(table),
            other => SystemError::Failed(other.to_string()),
        }
    }
}

/// The external account: one row per unit and reason.
#[derive(Table)]
#[table(name = "ledger_external", id = LedgerExternalId, kind = Static)]
pub struct LedgerExternal {
    /// The tag of the name of the unit (of the column, for a `unit_by`).
    pub unit_family: u32,
    /// The value of the `unit_by` column, or `u32::MAX` for a `unit`.
    pub unit_member: u32,
    /// [`Reason::key`].
    pub reason: u32,
    /// Negative for what came into the world, positive for what left it.
    #[balance(sealed)]
    pub amount: Fx,
}

/// The lines of the balances marked `lines`: one row per account and reason, and
/// one for the balance the month began with ([`Reason::OPENING`]).
#[derive(Table)]
#[table(name = "ledger_line", id = LedgerLineId, kind = Pair, key = (owner, entry))]
pub struct LedgerLine {
    /// The row of the account, as a raw id of a row of its table.
    pub owner: RawRef,
    /// The column of the account and the reason.
    pub entry: RawRef,
    /// The tag of the account's table ([`TableTag`]), for a save.
    pub table: u32,
    /// What this month added.
    #[balance(sealed)]
    pub current: Fx,
    /// What the month before added.
    #[balance(sealed)]
    pub previous: Fx,
}

/// Adds the tables `ledger_external` and `ledger_line` to `world`.
///
/// # Errors
///
/// [`WorldError`] when one is already there, or when a table of the game has the
/// same [`TableTag`] as one of them.
pub fn add_tables(world: &mut World) -> Result<(), WorldError> {
    world.insert(LedgerExternalTable::new())?;
    world.insert(LedgerLineTable::new())
}

/// Adds the two ledger tables to the write set of `access`: what a system or
/// handler that posts declares besides the tables of its balances.
#[must_use]
pub fn access(access: Access) -> Access {
    access
        .write::<LedgerExternalTable>()
        .write::<LedgerLineTable>()
}

/// The row references of the ledger tables (`ledger_line.owner`), for a save to
/// rewrite when rows move (`TableRegistry::declare_row_refs`).
pub fn row_ref_columns() -> [RowRefColumn; 1] {
    [RowRefColumn {
        table: "ledger_line",
        column: "owner",
        source: TagSource::Column("table"),
        pair_key: true,
    }]
}

/// The stored name of a balance column.
fn column_key(table: &str, column: &str) -> u32 {
    let mut writer = CanonWriter::new(StableHasher::new());
    writer.write_str(table).write_str(column);
    let hash = writer.into_inner().finish();
    u32::try_from((hash >> 32) ^ (hash & 0xFFFF_FFFF)).unwrap_or(u32::MAX)
}

fn line_entry(cell: &BalanceCell, reason: Reason) -> RawRef {
    RawRef::tagged(
        reason.key(),
        TableTag(column_key(cell.table(), cell.column())),
    )
}

fn entry_reason(entry: RawRef) -> u32 {
    slot_of(entry.raw())
}

fn entry_column(entry: RawRef) -> u32 {
    u32::try_from(entry.raw() >> 32).unwrap_or(u32::MAX)
}

fn external_row(table: &LedgerExternalTable, unit: Unit, reason: u32) -> Option<LedgerExternalId> {
    let family = TableTag::of(unit.family).0;
    table.ids().find(|id| {
        table.get_reason(*id) == Some(reason)
            && table.get_unit_member(*id) == Some(unit.member)
            && table.get_unit_family(*id) == Some(family)
    })
}

/// What the external account of `unit` holds under `reason`: negative for what
/// came into the world, positive for what left it, over the whole run.
pub fn external(world: &World, unit: Unit, reason: Reason) -> Fx {
    world
        .table::<LedgerExternalTable>()
        .and_then(|table| table.get_amount(external_row(table, unit, reason.key())?))
        .unwrap_or(Fx::ZERO)
}

/// The amount in `cell`; `None` when its row is not live.
pub fn balance(world: &World, cell: BalanceCell) -> Option<Fx> {
    (cell.ops.peek)(world, cell.balance, cell.row).map(|(amount, _)| amount)
}

/// The unit of `cell`; `None` when its row is not live.
pub fn unit(world: &World, cell: BalanceCell) -> Option<Unit> {
    (cell.ops.peek)(world, cell.balance, cell.row).map(|(_, unit)| unit)
}

/// One line of an account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Line {
    /// This month.
    pub current: Fx,
    /// The month before.
    pub previous: Fx,
}

/// The line of `cell` for `reason`; `None` when nothing was ever posted there
/// under it. For [`Reason::OPENING`] it is the balance each month began with.
pub fn line(world: &World, cell: BalanceCell, reason: Reason) -> Option<Line> {
    let lines = world.table::<LedgerLineTable>()?;
    let row = lines.find(RawRef::from_raw(cell.row), line_entry(&cell, reason))?;
    Some(Line {
        current: lines.get_current(row)?,
        previous: lines.get_previous(row)?,
    })
}

/// One leg of a [`Batch`].
#[derive(Clone, Copy, Debug)]
struct Leg {
    party: Party,
    /// The unit, for the external side; a cell has its own.
    unit: Option<Unit>,
    amount: Fx,
    take: bool,
    reason: Reason,
}

/// Postings of many accounts that are made together or not at all
/// ([`post_batch`]). What it takes and what it gives of every unit must be equal.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    legs: Vec<Leg>,
}

impl Batch {
    /// An empty batch.
    pub fn new() -> Batch {
        Batch::default()
    }

    /// Takes `amount` out of `cell`.
    pub fn take(&mut self, cell: BalanceCell, amount: Fx, reason: Reason) -> &mut Batch {
        self.push(Party::Cell(cell), None, amount, true, reason)
    }

    /// Puts `amount` into `cell`.
    pub fn give(&mut self, cell: BalanceCell, amount: Fx, reason: Reason) -> &mut Batch {
        self.push(Party::Cell(cell), None, amount, false, reason)
    }

    /// Takes `amount` of `unit` from outside the world.
    pub fn take_external(&mut self, unit: Unit, amount: Fx, reason: Reason) -> &mut Batch {
        self.push(Party::External, Some(unit), amount, true, reason)
    }

    /// Sends `amount` of `unit` out of the world.
    pub fn give_external(&mut self, unit: Unit, amount: Fx, reason: Reason) -> &mut Batch {
        self.push(Party::External, Some(unit), amount, false, reason)
    }

    /// The number of legs.
    pub fn len(&self) -> usize {
        self.legs.len()
    }

    /// Whether the batch has no legs.
    pub fn is_empty(&self) -> bool {
        self.legs.is_empty()
    }

    fn push(
        &mut self,
        party: Party,
        unit: Option<Unit>,
        amount: Fx,
        take: bool,
        reason: Reason,
    ) -> &mut Batch {
        self.legs.push(Leg {
            party,
            unit,
            amount,
            take,
            reason,
        });
        self
    }
}

/// One leg of a posting that was made, as the
/// [causality log](crate::causality) keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Posting {
    /// The account.
    pub party: Party,
    /// What moved.
    pub unit: Unit,
    /// What the account gained; negative for what left it.
    pub delta: Fx,
    /// Why.
    pub reason: Reason,
}

/// A balance as a posting finds it.
#[derive(Clone, Copy)]
struct Found {
    amount: Fx,
    unit: Unit,
    meta: &'static BalanceMeta,
}

fn find_cell(ctx: &ApplyCtx<'_>, cell: BalanceCell) -> Result<Found, LedgerError> {
    let meta = cell.meta().ok_or(LedgerError::DeadRow(cell))?;
    let (amount, unit) =
        (cell.ops.read)(ctx, cell.balance, cell.row)?.ok_or(LedgerError::DeadRow(cell))?;
    if meta.unit_column.is_some() && unit.index().is_none() {
        return Err(LedgerError::NoUnit(cell));
    }
    Ok(Found { amount, unit, meta })
}

fn fits(value: i128, unit: Unit) -> Result<Fx, LedgerError> {
    i64::try_from(value)
        .map(Fx::from_raw)
        .map_err(|_| LedgerError::Overflow(unit))
}

/// Moves `amount` from `from` to `to`. An external side counts the unit of the
/// other side.
///
/// The system or handler must declare the tables of the balances for writing,
/// `ledger_external` when a side is external and `ledger_line` when a balance
/// has `lines` ([`access()`] adds both).
///
/// # Errors
///
/// [`LedgerError`]; nothing is written then.
pub fn post(
    ctx: &mut ApplyCtx<'_>,
    from: Party,
    to: Party,
    amount: Fx,
    reason: Reason,
) -> Result<(), LedgerError> {
    let (from_unit, to_unit) = match (from, to) {
        (Party::External, Party::External) => return Err(LedgerError::NoAccount),
        (Party::Cell(cell), Party::External) | (Party::External, Party::Cell(cell)) => {
            let unit = find_cell(ctx, cell)?.unit;
            (unit, unit)
        }
        (Party::Cell(from), Party::Cell(to)) => {
            (find_cell(ctx, from)?.unit, find_cell(ctx, to)?.unit)
        }
    };
    if from_unit != to_unit {
        return Err(LedgerError::UnitMismatch {
            from: from_unit,
            to: to_unit,
        });
    }
    let leg = |party, take| Leg {
        party,
        unit: Some(from_unit),
        amount,
        take,
        reason,
    };
    execute(ctx, &[leg(from, true), leg(to, false)])
}

/// Moves as much of `amount` as `from` holds (all of it from an account with
/// `overdraft` or from outside) and returns what moved.
///
/// # Errors
///
/// As [`post`], except that too little is not an error.
pub fn post_up_to(
    ctx: &mut ApplyCtx<'_>,
    from: Party,
    to: Party,
    amount: Fx,
    reason: Reason,
) -> Result<Fx, LedgerError> {
    if amount < Fx::ZERO {
        return Err(LedgerError::NegativeAmount(amount));
    }
    let moved = match from {
        Party::Cell(cell) => {
            let found = find_cell(ctx, cell)?;
            if found.meta.overdraft {
                amount
            } else {
                amount.min(found.amount.max(Fx::ZERO))
            }
        }
        Party::External => amount,
    };
    post(ctx, from, to, moved, reason)?;
    Ok(moved)
}

/// Makes every posting of `batch`, or none of them.
///
/// An account may appear in several legs: it is judged on what the whole batch
/// leaves it with. Every unit needs a balance among the legs
/// ([`LedgerError::NoAccount`]): nothing is posted from outside to outside.
///
/// # Errors
///
/// [`LedgerError`], [`LedgerError::Unbalanced`] among them; nothing is written
/// then.
pub fn post_batch(ctx: &mut ApplyCtx<'_>, batch: &Batch) -> Result<(), LedgerError> {
    execute(ctx, &batch.legs)
}

/// Judges every leg, then writes: nothing is written before the last check.
fn execute(ctx: &mut ApplyCtx<'_>, legs: &[Leg]) -> Result<(), LedgerError> {
    let mut cells: BTreeMap<BalanceCell, (Found, i128)> = BTreeMap::new();
    let mut outside: BTreeMap<(Unit, Reason), i128> = BTreeMap::new();
    let mut lines: BTreeMap<(BalanceCell, Reason), i128> = BTreeMap::new();
    let mut units: BTreeMap<Unit, i128> = BTreeMap::new();
    let mut postings = Vec::with_capacity(legs.len());
    // The distinct reasons seen, with their keys.
    let mut reasons: Vec<(Reason, u32)> = vec![(Reason::OPENING, Reason::OPENING.key())];
    for leg in legs {
        if leg.amount < Fx::ZERO {
            return Err(LedgerError::NegativeAmount(leg.amount));
        }
        if leg.reason == Reason::OPENING {
            return Err(LedgerError::ReservedReason);
        }
        if !reasons.iter().any(|(known, _)| *known == leg.reason) {
            let key = leg.reason.key();
            if let Some((known, _)) = reasons.iter().find(|(_, other)| *other == key) {
                return Err(LedgerError::ReasonClash {
                    first: known.name(),
                    second: leg.reason.name(),
                });
            }
            reasons.push((leg.reason, key));
        }
        let delta = if leg.take { -leg.amount } else { leg.amount };
        let raw = i128::from(delta.raw());
        let unit = match leg.party {
            Party::Cell(cell) => {
                let found = match cells.get_mut(&cell) {
                    Some((found, net)) => {
                        *net += raw;
                        *found
                    }
                    None => {
                        let found = find_cell(ctx, cell)?;
                        cells.insert(cell, (found, raw));
                        found
                    }
                };
                if found.meta.lines && raw != 0 {
                    *lines.entry((cell, leg.reason)).or_default() += raw;
                }
                found.unit
            }
            Party::External => {
                let unit = leg.unit.ok_or(LedgerError::NoAccount)?;
                if raw != 0 {
                    *outside.entry((unit, leg.reason)).or_default() += raw;
                }
                unit
            }
        };
        *units.entry(unit).or_default() += raw;
        if raw != 0 {
            postings.push(Posting {
                party: leg.party,
                unit,
                delta,
                reason: leg.reason,
            });
        }
    }
    if let Some((unit, difference)) = units.iter().find(|(_, sum)| **sum != 0) {
        return Err(LedgerError::Unbalanced {
            unit: *unit,
            difference: fits(*difference, *unit)?,
        });
    }

    // An external side needs a balance of its unit in the same posting.
    let held: BTreeSet<Unit> = cells.values().map(|(found, _)| found.unit).collect();
    if legs
        .iter()
        .filter_map(|leg| leg.unit)
        .any(|unit| !held.contains(&unit))
    {
        return Err(LedgerError::NoAccount);
    }

    let mut balances = Vec::with_capacity(cells.len());
    for (cell, (found, net)) in &cells {
        let value = fits(i128::from(found.amount.raw()) + net, found.unit)?;
        if *net < 0 && value < Fx::ZERO && !found.meta.overdraft {
            return Err(LedgerError::Insufficient {
                cell: *cell,
                balance: found.amount,
                amount: fits(-net, found.unit)?,
            });
        }
        if *net != 0 {
            balances.push((*cell, value));
        }
    }
    let mut external_values = Vec::with_capacity(outside.len());
    if !outside.is_empty() {
        let table = ctx.table::<LedgerExternalTable>()?;
        for ((unit, reason), delta) in outside {
            let held = external_row(table, unit, reason.key())
                .and_then(|row| table.get_amount(row))
                .unwrap_or(Fx::ZERO);
            let value = fits(i128::from(held.raw()) + delta, unit)?;
            external_values.push((unit, reason, value));
        }
    }
    let mut line_values = Vec::with_capacity(lines.len());
    if !lines.is_empty() {
        let table = ctx.table::<LedgerLineTable>()?;
        for ((cell, reason), delta) in lines {
            let held = table
                .find(RawRef::from_raw(cell.row), line_entry(&cell, reason))
                .and_then(|row| table.get_current(row))
                .unwrap_or(Fx::ZERO);
            // Every cell with a line is among the cells.
            let Some((found, _)) = cells.get(&cell) else {
                continue;
            };
            let value = fits(i128::from(held.raw()) + delta, found.unit)?;
            line_values.push((cell, reason, found.amount, value));
        }
    }

    // The declared access of every table that will be written.
    for (cell, _) in &balances {
        (cell.ops.claim)(ctx)?;
    }
    if !external_values.is_empty() {
        ctx.table_mut::<LedgerExternalTable>()?;
    }
    if !line_values.is_empty() {
        ctx.table_mut::<LedgerLineTable>()?;
    }

    // Every missing row first: that is the only step left that can fail, and a
    // new row holds what leaves the books right if nothing else follows.
    let mut external_rows = Vec::with_capacity(external_values.len());
    if !external_values.is_empty() {
        let table = ctx.table_mut::<LedgerExternalTable>()?;
        for (unit, reason, value) in external_values {
            let row = match external_row(table, unit, reason.key()) {
                Some(row) => row,
                None => insert_external(table, unit, reason, Fx::ZERO)?,
            };
            external_rows.push((row, value));
        }
    }
    let mut line_rows = Vec::with_capacity(line_values.len());
    if !line_values.is_empty() {
        let table = ctx.table_mut::<LedgerLineTable>()?;
        for (cell, reason, before, value) in line_values {
            ensure_line(table, &cell, Reason::OPENING, before)?;
            line_rows.push((ensure_line(table, &cell, reason, Fx::ZERO)?, value));
        }
    }

    let key = LedgerKey(());
    if !external_rows.is_empty() {
        let table = ctx.table_mut::<LedgerExternalTable>()?;
        for (row, value) in external_rows {
            table.write_sealed_amount(&key, row.index() as usize, value);
        }
    }
    if !line_rows.is_empty() {
        let table = ctx.table_mut::<LedgerLineTable>()?;
        for (row, value) in line_rows {
            table.write_sealed_current(&key, row.index() as usize, value);
        }
    }
    for (cell, value) in balances {
        (cell.ops.write)(ctx, cell.balance, slot_of(cell.row) as usize, value)?;
    }
    if !postings.is_empty()
        && let Some(journal) = ctx.journal()
    {
        journal.push(postings);
    }
    Ok(())
}

fn insert_external(
    table: &mut LedgerExternalTable,
    unit: Unit,
    reason: Reason,
    amount: Fx,
) -> Result<LedgerExternalId, LedgerError> {
    table
        .insert(LedgerExternal {
            unit_family: TableTag::of(unit.family).0,
            unit_member: unit.member,
            reason: reason.key(),
            amount,
        })
        .ok_or(LedgerError::Full)
}

/// The line of `cell` for `reason`, added with `current` when there is none.
fn ensure_line(
    table: &mut LedgerLineTable,
    cell: &BalanceCell,
    reason: Reason,
    current: Fx,
) -> Result<LedgerLineId, LedgerError> {
    let owner = RawRef::from_raw(cell.row);
    let entry = line_entry(cell, reason);
    if let Some(row) = table.find(owner, entry) {
        return Ok(row);
    }
    table
        .upsert(LedgerLine {
            owner,
            entry,
            table: TableTag::of(cell.table()).0,
            current,
            previous: Fx::ZERO,
        })
        .map_err(|_| LedgerError::Full)
}

/// The sums of rows from this slot up are kept in a map: a damaged save may
/// name any slot, so the array of a column is not sized by it. The bound is
/// fixed, so an account is always summed in the same place.
const DENSE_SLOTS: usize = 1 << 20;

/// Per slot: the raw id of the account's row and the sum of its lines.
type SlotSums = Vec<Option<(u64, i128)>>;

/// The sums of this month's lines per account, `(row, column key)`. Indexed by
/// the slot of the row, so that the every-tick check does no searching.
#[derive(Default)]
struct AccountSums {
    /// `(column key, by slot: (raw id, sum))`.
    columns: Vec<(u32, SlotSums)>,
    /// Accounts past [`DENSE_SLOTS`], and rows that had the slot of another
    /// account.
    others: BTreeMap<(u64, u32), i128>,
}

impl AccountSums {
    fn of(lines: &LedgerLineTable) -> AccountSums {
        let mut sums = AccountSums::default();
        let rows = lines
            .owner_column()
            .iter()
            .zip(lines.entry_column().iter())
            .zip(lines.current_column().iter());
        for ((owner, entry), current) in rows {
            if owner.raw() != RawRef::NONE.raw() {
                sums.add(owner.raw(), entry_column(*entry), current.raw());
            }
        }
        sums
    }

    fn add(&mut self, row: u64, column: u32, raw: i64) {
        let at = match self.columns.iter().position(|(key, _)| *key == column) {
            Some(at) => at,
            None => {
                self.columns.push((column, Vec::new()));
                self.columns.len() - 1
            }
        };
        let slots = &mut self.columns[at].1;
        let slot = slot_of(row) as usize;
        if slot >= DENSE_SLOTS {
            *self.others.entry((row, column)).or_default() += i128::from(raw);
            return;
        }
        if slot >= slots.len() {
            slots.resize(slot + 1, None);
        }
        match &mut slots[slot] {
            Some((held, sum)) if *held == row => *sum += i128::from(raw),
            Some(_) => *self.others.entry((row, column)).or_default() += i128::from(raw),
            empty => *empty = Some((row, i128::from(raw))),
        }
    }

    fn get(&self, row: u64, column: u32) -> Option<i128> {
        let slots = self
            .columns
            .iter()
            .find(|(key, _)| *key == column)
            .map(|(_, slots)| slots);
        match slots.and_then(|slots| slots.get(slot_of(row) as usize)) {
            Some(Some((held, sum))) if *held == row => Some(*sum),
            _ => self.others.get(&(row, column)).copied(),
        }
    }

    /// `((row, column key), sum)` of every account.
    fn iter(&self) -> impl Iterator<Item = ((u64, u32), i128)> + '_ {
        self.columns
            .iter()
            .flat_map(|(column, slots)| {
                slots
                    .iter()
                    .flatten()
                    .map(|(row, sum)| ((*row, *column), *sum))
            })
            .chain(self.others.iter().map(|(key, sum)| (*key, *sum)))
    }
}

/// Starts a new month in the lines: this month's become the month before, and
/// the opening line takes the balance. The tick calls it on the first day of a
/// month; a world without the table pays nothing.
///
/// A line of a removed row is dropped once both its months are empty, which is
/// at the second month end after the removal at the latest. `ledger` tells which
/// table an account is of; without one, every line is kept.
pub(crate) fn close_period(world: &mut World, ledger: Option<&Ledger>) {
    let Some(lines) = world.table::<LedgerLineTable>() else {
        return;
    };
    if lines.is_empty() {
        return;
    }
    let sums = AccountSums::of(lines);
    let opening = Reason::OPENING.key();
    let columns = ledger.map(Ledger::line_columns).unwrap_or_default();
    let removed = |owner: RawRef, entry: RawRef| {
        columns
            .iter()
            .find(|(key, _, _)| *key == entry_column(entry))
            .is_some_and(|(_, ops, at)| (ops.peek)(world, *at, owner.raw()).is_none())
    };
    let mut gone: Vec<(RawRef, RawRef)> = Vec::new();
    let values: Vec<(usize, Fx, Fx)> = lines
        .ids()
        .filter_map(|id| {
            let owner = lines.get_owner(id)?;
            let entry = lines.get_entry(id)?;
            let current = lines.get_current(id)?;
            // The balance at the start of the month and what the month added.
            let next = if entry_reason(entry) == opening {
                let sum = sums.get(owner.raw(), entry_column(entry))?;
                let limit = if sum < 0 { i64::MIN } else { i64::MAX };
                Fx::from_raw(i64::try_from(sum).unwrap_or(limit))
            } else {
                Fx::ZERO
            };
            if current == Fx::ZERO && next == Fx::ZERO && removed(owner, entry) {
                gone.push((owner, entry));
            }
            Some((id.index() as usize, current, next))
        })
        .collect();
    let Some(lines) = world.table_mut::<LedgerLineTable>() else {
        return;
    };
    let key = LedgerKey(());
    for (row, previous, current) in values {
        lines.write_sealed_previous(&key, row, previous);
        lines.write_sealed_current(&key, row, current);
    }
    for (owner, entry) in gone {
        lines.remove_pair(owner, entry);
    }
}

/// The balances of a game: which tables have them. See the [module docs](self).
#[derive(Clone, Default)]
pub struct Ledger {
    tables: Vec<&'static TableOps>,
}

impl fmt::Debug for Ledger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.tables.iter().map(|ops| ops.table))
            .finish()
    }
}

impl Ledger {
    /// A ledger of no tables.
    pub fn new() -> Ledger {
        Ledger::default()
    }

    /// Adds the balances of table `T`. **Every** table with a `#[balance]` must
    /// be added: the sums of a unit leave out what is not.
    #[must_use]
    pub fn table<T: BalanceTable>(mut self) -> Ledger {
        self.add(<T as HasOps>::OPS);
        self
    }

    fn add(&mut self, ops: &'static TableOps) {
        if !self.tables.iter().any(|known| known.table == ops.table) {
            self.tables.push(ops);
        }
    }

    /// Takes over the tables of `other`.
    pub(crate) fn merge(&mut self, other: Ledger) {
        for ops in other.tables {
            self.add(ops);
        }
    }

    /// `(column key, table, balance)` of every balance with `lines`.
    fn line_columns(&self) -> Vec<(u32, &'static TableOps, usize)> {
        self.tables
            .iter()
            .flat_map(|&ops| {
                ops.balances
                    .iter()
                    .enumerate()
                    .filter(|(_, meta)| meta.lines)
                    .map(move |(at, meta)| (column_key(ops.table, meta.column), ops, at))
            })
            .collect()
    }

    /// Two units, or two columns with `lines`, whose stored names hash alike:
    /// their accounts could not be told apart.
    pub(crate) fn name_clash(&self, world: &World) -> Option<(String, String)> {
        let mut totals = Totals::default();
        for ops in &self.tables {
            (ops.totals)(world, &mut totals);
        }
        let mut units: BTreeMap<u32, &str> = BTreeMap::new();
        for family in &totals.families {
            if let Some(other) = units.insert(TableTag::of(family.name).0, family.name) {
                return Some((other.to_owned(), family.name.to_owned()));
            }
        }
        let mut columns: BTreeMap<u32, String> = BTreeMap::new();
        for (key, ops, at) in self.line_columns() {
            let name = format!("{}.{}", ops.table, ops.balances.get(at)?.column);
            if let Some(other) = columns.insert(key, name.clone()) {
                return Some((other, name));
            }
        }
        None
    }

    /// The first table this ledger needs that `world` does not have.
    pub(crate) fn missing_table(&self, world: &World) -> Option<&'static str> {
        if world.table::<LedgerExternalTable>().is_none() {
            return Some("ledger_external");
        }
        let lines = self
            .tables
            .iter()
            .any(|ops| ops.balances.iter().any(|meta| meta.lines));
        if lines && world.table::<LedgerLineTable>().is_none() {
            return Some("ledger_line");
        }
        self.tables
            .iter()
            .find(|ops| !(ops.totals)(world, &mut Totals::default()))
            .map(|ops| ops.table)
    }

    fn totals(&self, world: &World) -> Result<Totals, String> {
        let mut totals = Totals::default();
        for ops in &self.tables {
            if !(ops.totals)(world, &mut totals) {
                return Err(format!("the world has no table `{}`", ops.table));
            }
        }
        Ok(totals)
    }

    /// Books the balances the world already holds: the external account takes
    /// the other side of each unit under [`Reason::OPENING`]. For a world that
    /// is set up with amounts, or loaded from a save without a ledger, **once**.
    ///
    /// # Errors
    ///
    /// [`LedgerError::NotEmpty`] when the books have an entry already,
    /// [`LedgerError::Table`] for a missing table, [`LedgerError::Overflow`].
    pub fn open(&self, world: &mut World) -> Result<(), LedgerError> {
        let missing = |table| LedgerError::Table(TableAccessError::Missing { table });
        if let Some(table) = self.missing_table(world) {
            return Err(missing(table));
        }
        let external = world
            .table::<LedgerExternalTable>()
            .ok_or_else(|| missing("ledger_external"))?;
        let lines = world.table::<LedgerLineTable>();
        if !external.is_empty() || lines.is_some_and(|lines| !lines.is_empty()) {
            return Err(LedgerError::NotEmpty);
        }
        let mut totals = Totals::default();
        for ops in &self.tables {
            (ops.totals)(world, &mut totals);
        }
        let entries = totals
            .units()
            .filter(|(_, sum)| *sum != 0)
            .map(|(unit, sum)| Ok((unit, fits(-sum, unit)?)))
            .collect::<Result<Vec<_>, LedgerError>>()?;
        if entries.is_empty() {
            return Ok(());
        }
        let external = world
            .table_mut::<LedgerExternalTable>()
            .ok_or_else(|| missing("ledger_external"))?;
        for (unit, amount) in entries {
            insert_external(external, unit, Reason::OPENING, amount)?;
        }
        Ok(())
    }

    /// Both invariants, outside a simulation.
    ///
    /// # Errors
    ///
    /// What is wrong, naming the unit or the account.
    pub fn check(&self, world: &World) -> Result<(), String> {
        self.check_conservation(world)?;
        self.check_lines(world)
    }

    /// Every unit's balances and external account add up to zero.
    pub(crate) fn check_conservation(&self, world: &World) -> Result<(), String> {
        let mut totals = self.totals(world)?;
        let external = world
            .table::<LedgerExternalTable>()
            .ok_or("the world has no table `ledger_external`")?;
        let families: Vec<(u32, &'static str)> = totals
            .families
            .iter()
            .map(|family| (TableTag::of(family.name).0, family.name))
            .collect();
        for id in external.ids() {
            let (Some(tag), Some(member), Some(amount)) = (
                external.get_unit_family(id),
                external.get_unit_member(id),
                external.get_amount(id),
            ) else {
                continue;
            };
            match families.iter().find(|(known, _)| *known == tag) {
                Some((_, name)) => totals.family(name).add(member, i128::from(amount.raw())),
                // No balance column counts this unit any more.
                None if amount.raw() != 0 => {
                    return Err(format!(
                        "row {} of `ledger_external` holds {amount} of a unit no balance has",
                        id.index()
                    ));
                }
                None => {}
            }
        }
        if let Some((unit, sum)) = totals.units().find(|(_, sum)| *sum != 0) {
            let limit = if sum < 0 { i64::MIN } else { i64::MAX };
            let sum = Fx::from_raw(i64::try_from(sum).unwrap_or(limit));
            return Err(format!(
                "unit `{unit}`: the balances and the external account add up to {sum}, not 0"
            ));
        }
        Ok(())
    }

    /// The balance at the start of the month plus the month's lines is the
    /// balance, for every account that has lines.
    pub(crate) fn check_lines(&self, world: &World) -> Result<(), String> {
        let Some(lines) = world.table::<LedgerLineTable>() else {
            return Ok(());
        };
        if lines.is_empty() {
            return Ok(());
        }
        let columns = self.line_columns();
        for ((row, column), sum) in AccountSums::of(lines).iter() {
            let Some((_, ops, at)) = columns.iter().find(|(key, _, _)| *key == column) else {
                return Err(format!(
                    "`ledger_line` has lines of row {} for a column no balance table has",
                    slot_of(row)
                ));
            };
            // The lines of a removed row add up to the nothing it left.
            let (amount, unit) = match (ops.peek)(world, *at, row) {
                Some((amount, unit)) => (amount, unit.to_string()),
                None => (Fx::ZERO, "removed row".to_owned()),
            };
            if sum != i128::from(amount.raw()) {
                let cell = BalanceCell {
                    ops,
                    balance: *at,
                    row,
                };
                return Err(format!(
                    "unit `{unit}`: {cell:?} holds {amount}, its opening balance and lines do not add up to it"
                ));
            }
        }
        Ok(())
    }
}

/// Why [`apportion`] cannot split.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApportionError {
    /// A weight below zero.
    #[error("weight {0} is negative")]
    NegativeWeight(usize),
    /// Something to split and no weight above zero.
    #[error("there is no weight to split by")]
    NoWeight,
}

/// Splits `total` in proportion to `weights`. The parts add up to `total`
/// exactly: each gets its share rounded towards zero, and the units of the last
/// decimal place that are left go one each to the largest remainders, the
/// earlier part first among equal ones. A negative total is split like its
/// magnitude.
///
/// # Errors
///
/// [`ApportionError`]. A total of zero needs no weight.
pub fn apportion(total: Fx, weights: &[Fx]) -> Result<Vec<Fx>, ApportionError> {
    if let Some(at) = weights.iter().position(|weight| *weight < Fx::ZERO) {
        return Err(ApportionError::NegativeWeight(at));
    }
    if total == Fx::ZERO {
        return Ok(vec![Fx::ZERO; weights.len()]);
    }
    let whole: i128 = weights.iter().map(|weight| i128::from(weight.raw())).sum();
    if whole == 0 {
        return Err(ApportionError::NoWeight);
    }
    let magnitude = i128::from(total.raw()).abs();
    let mut parts = Vec::with_capacity(weights.len());
    let mut remainders = Vec::with_capacity(weights.len());
    let mut left = magnitude;
    for (at, weight) in weights.iter().enumerate() {
        // Both factors are below 2^63 in magnitude, so the product fits.
        let product = magnitude * i128::from(weight.raw());
        parts.push(product / whole);
        remainders.push((Reverse(product % whole), at));
        left -= product / whole;
    }
    remainders.sort_unstable();
    // Fewer units are left than there are parts.
    for (_, at) in remainders {
        if left == 0 {
            break;
        }
        parts[at] += 1;
        left -= 1;
    }
    let sign: i128 = if total < Fx::ZERO { -1 } else { 1 };
    Ok(parts
        .into_iter()
        // No part is larger than the total, so each fits.
        .map(|part| Fx::from_raw(i64::try_from(sign * part).unwrap_or(0)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_is_summed_in_one_place_whatever_came_between() {
        // The first row is past the dense bound; the second grows the array to
        // within that bound of it.
        let (far, near) = (DENSE_SLOTS as u64 + 50_000, 100_000);
        let mut sums = AccountSums::default();
        sums.add(far, 7, 3);
        sums.add(near, 7, 5);
        sums.add(far, 7, 4);
        assert_eq!(sums.get(far, 7), Some(7));
        assert_eq!(sums.get(near, 7), Some(5));
        assert_eq!(sums.iter().count(), 2);
    }
}
