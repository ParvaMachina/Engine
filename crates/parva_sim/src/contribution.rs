//! Contributions: the itemised, timed amounts that state puts on a row (ADR-006).
//!
//! A value such as an opinion, a stability or a tax efficiency is explained by
//! **who put how much on it**. A row of the `contribution` table says that a
//! `source` (a law, an event, a war) puts `amount` on the `key` of one row of
//! any table ([`TaggedRow`]), in one [`Layer`] of the stacking order, possibly
//! fading and possibly ending. What the keys, sources and amounts are is the
//! game's business; the engine keeps them, adds them up, caps their number and
//! lists them for an explanation.
//!
//! It is a framework table that a game adds with [`add_tables`] (it is not part
//! of [`add_framework_tables`](crate::add_framework_tables)); a game that has no
//! contributions pays for nothing. For saves, register [`ContributionTable`]:
//! its row reference is in
//! [`framework::row_ref_columns`](crate::framework::row_ref_columns). Keys and
//! sources are name hashes ([`name_tag`]), not content indices, so a change of
//! content needs no rewrite.
//!
//! # One row per `(subject, key, source)`
//!
//! Adding what a source already has on a key **replaces** it (amount, layer,
//! fade, end and the tick it started): rows do not pile up.
//!
//! # Time
//!
//! Nothing walks the rows each tick. The value of a contribution is a closed
//! form of the tick asked about:
//!
//! - it is there from the tick it was written (`since`) up to, not including,
//!   `until` ([`NO_END`] for never);
//! - with a `fade`, its distance from the neutral value of its layer (zero; one
//!   for a multiplier) shrinks linearly by `fade` every [`FADE_INTERVAL`]
//!   ticks, and the contribution is gone once it reaches it.
//!
//! [`ApplyCtx::sweep_contributions`] removes the rows that are gone, a share of
//! the table at a time.
//!
//! # Totals a game writes down
//!
//! A game that keeps a total in a cell of its own stores the tick it computed it
//! at next to it. Whoever adds, replaces or removes contributions writes the
//! total again with that tick (the sweep reports what it removed for this), so
//! that [`ContributionTable::items_at`] at the stored tick explains exactly the
//! stored number.
//!
//! # Removing a row of the game
//!
//! The engine does not see a row of the game go. Whoever removes one calls
//! [`ApplyCtx::remove_contributions`] with it; [`contribution_invariant`] halts
//! a simulation in which a contribution was left behind.
//!
//! # References kept past a removal
//!
//! A slot is used again by a later row, with a higher generation. Reading and
//! removing through a reference to an earlier row of the slot finds nothing of
//! the later one, and adding through it is refused once the later row has a
//! contribution (before that the engine cannot tell, and the invariant does).

use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;

use crate::Table;
use crate::command::{Denial, DenialValue};
use crate::effect::ApplyCtx;
use crate::invariant::Invariant;
use crate::notify::Notification;
use crate::payload::NO_REFERENCE;
use crate::schedule::Slice;
use crate::system::{Access, SystemError};
use crate::table::AnyTable;
use crate::tag::{RawRef, RowRefColumn, TableTag, TagSource, TaggedRow};
use crate::world::{Snapshot, World, WorldError};

/// The most contributions one row can have, over all keys.
pub const SUBJECT_LIMIT: usize = 32;

/// The ticks over which a fading contribution loses its `fade` (a month of a
/// game whose tick is a day).
pub const FADE_INTERVAL: u64 = 30;

/// The `until` of a contribution that does not end by itself.
pub const NO_END: u64 = u64::MAX;

/// The name of the invariant of [`contribution_invariant`].
pub const CONTRIBUTION_INVARIANT: &str = "contribution.rows";

/// Where a contribution sits in the stacking order, which is
/// `(base + flats) * (1 + increases) * multipliers`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Added to the base.
    #[default]
    Flat,
    /// A fraction (`0.25` is +25%); all active increases are summed into one factor.
    Increase,
    /// A multiplier (`1.1` is x1.1); applied one after another.
    Multiply,
}

impl Layer {
    /// What an inactive contribution of this layer amounts to: `0` for flat and
    /// increase, `1` for a multiplier.
    pub fn neutral(self) -> Fx {
        match self {
            Layer::Flat | Layer::Increase => Fx::ZERO,
            Layer::Multiply => Fx::ONE,
        }
    }

    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Layer::Flat => "flat",
            Layer::Increase => "increase",
            Layer::Multiply => "multiplier",
        }
    }

    /// The number the `layer` column holds.
    pub const fn code(self) -> u32 {
        match self {
            Layer::Flat => 0,
            Layer::Increase => 1,
            Layer::Multiply => 2,
        }
    }

    /// The layer of a [`code`](Layer::code).
    pub const fn from_code(code: u32) -> Option<Layer> {
        match code {
            0 => Some(Layer::Flat),
            1 => Some(Layer::Increase),
            2 => Some(Layer::Multiply),
            _ => None,
        }
    }
}

/// The sums of flat and increase contributions, accumulated in the order they
/// are added (saturating), and the one place the stacking order is written down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerSums {
    flat: Fx,
    increase: Fx,
}

/// The running value after each layer ([`LayerSums::apply`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layered {
    /// Base plus the flat contributions.
    pub flat: Fx,
    /// `1 + sum of the increases`.
    pub factor: Fx,
    /// `flat * factor`.
    pub increased: Fx,
    /// `increased` through every multiplier in turn.
    pub multiplied: Fx,
}

impl LayerSums {
    /// Adds a contribution; multipliers are not summed, they go to
    /// [`apply`](LayerSums::apply).
    pub fn add(&mut self, layer: Layer, amount: Fx) {
        match layer {
            Layer::Flat => self.flat += amount,
            Layer::Increase => self.increase += amount,
            Layer::Multiply => {}
        }
    }

    /// Stacks the sums on `base`, then the `multipliers` in the order given.
    pub fn apply(self, base: Fx, multipliers: impl Iterator<Item = Fx>) -> Layered {
        let flat = base + self.flat;
        let factor = Fx::ONE + self.increase;
        let increased = if self.increase == Fx::ZERO {
            flat
        } else {
            flat * factor
        };
        let multiplied = multipliers.fold(increased, |value, amount| value * amount);
        Layered {
            flat,
            factor,
            increased,
            multiplied,
        }
    }
}

/// The number a contribution key or source is stored as: a hash of its name,
/// the same in every build and save, and never `u32::MAX`.
///
/// Two names can hash to one number; whoever loads content refuses that
/// ([`name_collision`]).
pub fn name_tag(name: &str) -> u32 {
    TableTag::of(name).0.min(u32::MAX - 1)
}

/// The first pair of different names that [`name_tag`] maps to one number, in
/// the order given; `None` when every name has its own.
pub fn name_collision<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<(&'a str, &'a str)> {
    let mut seen: BTreeMap<u32, &'a str> = BTreeMap::new();
    for name in names {
        let first = *seen.entry(name_tag(name)).or_insert(name);
        if first != name {
            return Some((first, name));
        }
    }
    None
}

/// A contribution: a row of the `contribution` table.
#[derive(Table)]
#[table(name = "contribution", id = ContributionId, kind = Pair, key = (subject, entry))]
pub struct Contribution {
    /// The row it is on: the [`TableTag`] of its table in the high half, its
    /// slot in the low one.
    pub subject: RawRef,
    /// The key in the high half, the source in the low one.
    pub entry: RawRef,
    /// The generation of the subject row.
    pub generation: u32,
    /// The [`Layer::code`].
    pub layer: u32,
    /// The amount as of `since`.
    pub amount: Fx,
    /// What it loses every [`FADE_INTERVAL`] ticks; zero does not fade.
    pub fade: Fx,
    /// The tick it was written at.
    pub since: u64,
    /// The first tick it is gone, or [`NO_END`].
    pub until: u64,
}

/// What [`ApplyCtx::add_contribution`] needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContributionSpec {
    /// The row it is on.
    pub subject: TaggedRow,
    /// What it affects ([`name_tag`] of the game's name for it); not `u32::MAX`.
    pub key: u32,
    /// Who puts it there ([`name_tag`]); not `u32::MAX`.
    pub source: u32,
    /// Its place in the stacking order.
    pub layer: Layer,
    /// What it adds (or multiplies by).
    pub amount: Fx,
    /// What it loses every [`FADE_INTERVAL`] ticks; zero does not fade.
    pub fade: Fx,
    /// The first tick it is gone, or [`NO_END`].
    pub until: u64,
}

impl ContributionSpec {
    /// A flat contribution that neither fades nor ends.
    pub fn new(subject: TaggedRow, key: u32, source: u32, amount: Fx) -> ContributionSpec {
        ContributionSpec {
            subject,
            key,
            source,
            layer: Layer::Flat,
            amount,
            fade: Fx::ZERO,
            until: NO_END,
        }
    }

    /// In `layer` instead of the flat one.
    #[must_use]
    pub fn layer(mut self, layer: Layer) -> ContributionSpec {
        self.layer = layer;
        self
    }

    /// Losing `fade` every [`FADE_INTERVAL`] ticks.
    #[must_use]
    pub fn fading(mut self, fade: Fx) -> ContributionSpec {
        self.fade = fade;
        self
    }

    /// Gone from tick `until` on.
    #[must_use]
    pub fn until(mut self, until: u64) -> ContributionSpec {
        self.until = until;
        self
    }
}

/// One contribution as of a tick: a line of an explanation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContributionItem {
    /// What it affects.
    pub key: u32,
    /// Who put it there.
    pub source: u32,
    /// Its place in the stacking order.
    pub layer: Layer,
    /// What it amounts to at the tick asked about (faded).
    pub amount: Fx,
    /// What it loses every [`FADE_INTERVAL`] ticks.
    pub fade: Fx,
    /// The tick it was written at.
    pub since: u64,
    /// The first tick it is gone; `None` when it does not end by itself.
    pub until: Option<u64>,
}

/// What [`ApplyCtx::add_contribution`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContributionOutcome {
    /// A new row.
    Added,
    /// The source already had one on this key; it was replaced.
    Replaced,
    /// There is no room; nothing was written.
    Dropped(Denial),
}

/// The value at `tick` of a row with these cells; `None` when it is not there.
fn value_at(layer: Layer, amount: Fx, fade: Fx, since: u64, until: u64, tick: u64) -> Option<Fx> {
    if tick < since || tick >= until {
        return None;
    }
    if fade == Fx::ZERO {
        return Some(amount);
    }
    let neutral = i128::from(layer.neutral().raw());
    let distance = i128::from(amount.raw()) - neutral;
    let lost =
        i128::from(fade.raw()).saturating_mul(i128::from(tick - since)) / i128::from(FADE_INTERVAL);
    let left = i128::try_from(distance.unsigned_abs())
        .unwrap_or(i128::MAX)
        .saturating_sub(lost);
    if left <= 0 {
        return None;
    }
    // Between the neutral value and `amount`, both of which are `Fx`.
    let value = neutral + distance.signum() * left;
    i64::try_from(value).ok().map(Fx::from_raw)
}

fn low(raw: u64) -> u32 {
    u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(NO_REFERENCE)
}

fn high(raw: u64) -> u32 {
    u32::try_from(raw >> 32).unwrap_or(u32::MAX)
}

fn subject_cell(subject: TaggedRow) -> RawRef {
    RawRef::tagged(low(subject.raw), subject.table)
}

fn entry_cell(key: u32, source: u32) -> RawRef {
    RawRef::from_raw(u64::from(key) << 32 | u64::from(source))
}

impl ContributionTable {
    /// The row that `id` is on.
    pub fn subject_of(&self, id: ContributionId) -> Option<TaggedRow> {
        let subject = self.get_subject(id)?.raw();
        let generation = self.get_generation(id)?;
        Some(TaggedRow::new(
            TableTag(high(subject)),
            u64::from(generation) << 32 | u64::from(low(subject)),
        ))
    }

    /// The row of exactly this subject, generation included, key and source.
    fn row_of(&self, subject: TaggedRow, key: u32, source: u32) -> Option<ContributionId> {
        self.find(subject_cell(subject), entry_cell(key, source))
            .filter(|id| self.get_generation(*id) == Some(high(subject.raw)))
    }

    /// Whether the slot of `subject` has a contribution of a later generation:
    /// the row `subject` names is gone and another one has its place.
    fn is_stale(&self, subject: TaggedRow) -> bool {
        let generation = high(subject.raw);
        self.iter_from(subject_cell(subject)).any(|id| {
            self.get_generation(id)
                .is_some_and(|other| other > generation)
        })
    }

    /// The rows on `subject`, dead ones included, ascending by `(key, source)`.
    fn of_subject(&self, subject: TaggedRow) -> impl Iterator<Item = ContributionId> + '_ {
        let generation = high(subject.raw);
        self.iter_from(subject_cell(subject))
            .filter(move |id| self.get_generation(*id) == Some(generation))
    }

    fn item_at(&self, id: ContributionId, tick: u64) -> Option<ContributionItem> {
        let row = self.get(id)?;
        let layer = Layer::from_code(row.layer)?;
        let amount = value_at(layer, row.amount, row.fade, row.since, row.until, tick)?;
        Some(ContributionItem {
            key: high(row.entry.raw()),
            source: low(row.entry.raw()),
            layer,
            amount,
            fade: row.fade,
            since: row.since,
            until: (row.until != NO_END).then_some(row.until),
        })
    }

    /// Every contribution `subject` has at `tick`, ascending by `(key, source)`.
    pub fn all_at(
        &self,
        subject: TaggedRow,
        tick: u64,
    ) -> impl Iterator<Item = ContributionItem> + '_ {
        self.of_subject(subject)
            .filter_map(move |id| self.item_at(id, tick))
    }

    /// The contributions `subject` has on `key` at `tick`, ascending by source:
    /// what explains the total of [`total_at`](ContributionTable::total_at).
    pub fn items_at(
        &self,
        subject: TaggedRow,
        key: u32,
        tick: u64,
    ) -> impl Iterator<Item = ContributionItem> + '_ {
        self.all_at(subject, tick)
            .filter(move |item| item.key == key)
    }

    /// `base` with the contributions of `key` on `subject` at `tick` stacked on
    /// it, layer by layer, with no caps. With flat contributions only this is
    /// `base` plus the sum of [`items_at`](ContributionTable::items_at).
    pub fn total_at(&self, subject: TaggedRow, key: u32, base: Fx, tick: u64) -> Fx {
        let mut sums = LayerSums::default();
        let mut multipliers = Vec::new();
        for item in self.items_at(subject, key, tick) {
            sums.add(item.layer, item.amount);
            if item.layer == Layer::Multiply {
                multipliers.push(item.amount);
            }
        }
        sums.apply(base, multipliers.into_iter()).multiplied
    }

    /// How many rows `subject` has, over all keys, those not swept yet included.
    pub fn count_of(&self, subject: TaggedRow) -> usize {
        self.of_subject(subject).count()
    }

    /// Whether there is room for `source` on `key` of `subject`: replacing what
    /// it already has always fits; a new row needs the subject below
    /// [`SUBJECT_LIMIT`] and the table below `table_limit` rows.
    ///
    /// # Errors
    ///
    /// A [`Denial`] `contribution.subject_full` or `contribution.table_full`,
    /// with the parameter `limit`; `contribution.stale_subject` when the slot
    /// of `subject` already has contributions of a later row.
    pub fn check_room(
        &self,
        subject: TaggedRow,
        key: u32,
        source: u32,
        table_limit: usize,
    ) -> Result<(), Denial> {
        if self.is_stale(subject) {
            return Err(Denial::new("contribution.stale_subject"));
        }
        let cell = subject_cell(subject);
        // A row an earlier generation left behind is replaced too.
        if self.find(cell, entry_cell(key, source)).is_some() {
            return Ok(());
        }
        let full = |denial: &str, limit: usize| {
            Denial::new(denial).with_param(
                "limit",
                DenialValue::Int(i64::try_from(limit).unwrap_or(i64::MAX)),
            )
        };
        if self.iter_from(cell).count() >= SUBJECT_LIMIT {
            return Err(full("contribution.subject_full", SUBJECT_LIMIT));
        }
        if self.row_count() >= table_limit {
            return Err(full("contribution.table_full", table_limit));
        }
        Ok(())
    }
}

/// Checks, from a command's `validate`, that
/// [`ApplyCtx::add_contribution`] would have room
/// ([`ContributionTable::check_room`]).
///
/// # Errors
///
/// The [`Denial`] of `check_room`, or `contribution.unavailable` when the world
/// has no `contribution` table.
pub fn check_contribution(
    view: &Snapshot,
    subject: TaggedRow,
    key: u32,
    source: u32,
    table_limit: usize,
) -> Result<(), Denial> {
    view.table::<ContributionTable>()
        .ok_or_else(|| Denial::new("contribution.unavailable"))?
        .check_room(subject, key, source, table_limit)
}

fn failed(message: &str) -> SystemError {
    SystemError::Failed(message.to_owned())
}

impl ApplyCtx<'_> {
    /// Puts a contribution on a row from this tick on, replacing what its source
    /// already had on the key.
    ///
    /// When there is no room ([`ContributionTable::check_room`]) nothing is
    /// written, the `contribution.dropped` notification is raised and the
    /// outcome says why: a system or an event carries on. A command checks in
    /// `validate` ([`check_contribution`]) so that it is refused instead.
    ///
    /// The subject must be a live row. A reference to an earlier row of a slot
    /// whose later row already has contributions is an error; otherwise the
    /// engine does not check it here, [`contribution_invariant`] does.
    ///
    /// # Errors
    ///
    /// The caller must declare the `contribution` table for writing
    /// ([`access`]); the subject must be a row, the key and the source below
    /// `u32::MAX`, the fade not negative, `until` after this tick and the
    /// subject not stale.
    pub fn add_contribution(
        &mut self,
        spec: ContributionSpec,
        table_limit: usize,
    ) -> Result<ContributionOutcome, SystemError> {
        if spec.subject.is_none() || spec.key == u32::MAX || spec.source == u32::MAX {
            return Err(failed(
                "a contribution needs a subject row, and a key and a source below u32::MAX",
            ));
        }
        if spec.fade.raw() < 0 {
            return Err(failed("a contribution fade cannot be negative"));
        }
        let now = self.tick();
        if spec.until <= now {
            return Err(failed("a contribution must end after the tick it starts"));
        }
        let table = self.table_mut::<ContributionTable>()?;
        if table.is_stale(spec.subject) {
            return Err(failed(
                "the subject of the contribution is gone and its slot has a later row",
            ));
        }
        if let Err(denial) = table.check_room(spec.subject, spec.key, spec.source, table_limit) {
            let int = |value: u32| DenialValue::Int(i64::from(value));
            self.notify(
                Notification::new("contribution.dropped")
                    .param("reason", DenialValue::Text(denial.key.clone()))
                    .param("table", int(spec.subject.table.0))
                    .param("subject", DenialValue::Id(spec.subject.raw))
                    .param("key", int(spec.key))
                    .param("source", int(spec.source)),
            );
            return Ok(ContributionOutcome::Dropped(denial));
        }
        let subject = subject_cell(spec.subject);
        let entry = entry_cell(spec.key, spec.source);
        let replaced = table.row_of(spec.subject, spec.key, spec.source).is_some();
        table
            .upsert(Contribution {
                subject,
                entry,
                generation: high(spec.subject.raw),
                layer: spec.layer.code(),
                amount: spec.amount,
                fade: spec.fade,
                since: now,
                until: spec.until,
            })
            .map_err(|source| SystemError::Failed(format!("contribution: {source}")))?;
        Ok(if replaced {
            ContributionOutcome::Replaced
        } else {
            ContributionOutcome::Added
        })
    }

    /// Removes what `source` has on `key` of `subject`. `Ok(false)` when it had
    /// nothing there, which is so for a row that is gone and whose slot has
    /// another.
    ///
    /// # Errors
    ///
    /// The caller must declare the `contribution` table for writing.
    pub fn remove_contribution(
        &mut self,
        subject: TaggedRow,
        key: u32,
        source: u32,
    ) -> Result<bool, SystemError> {
        let table = self.table_mut::<ContributionTable>()?;
        if table.row_of(subject, key, source).is_none() {
            return Ok(false);
        }
        Ok(table
            .remove_pair(subject_cell(subject), entry_cell(key, source))
            .is_some())
    }

    /// Removes everything `source` has on `subject` (a law repealed) and returns
    /// the keys that lost a contribution, ascending.
    ///
    /// # Errors
    ///
    /// The caller must declare the `contribution` table for writing.
    pub fn remove_contribution_source(
        &mut self,
        subject: TaggedRow,
        source: u32,
    ) -> Result<Vec<u32>, SystemError> {
        let own = high(subject.raw);
        self.remove_contributions_where(subject, |generation, found| {
            generation == own && found == source
        })
    }

    /// Removes every contribution on `subject` and returns the keys that had
    /// one, ascending. Whoever removes a row of the game calls this with it.
    ///
    /// What an earlier row of the slot left behind goes too; what a later one
    /// has stays.
    ///
    /// # Errors
    ///
    /// The caller must declare the `contribution` table for writing.
    pub fn remove_contributions(&mut self, subject: TaggedRow) -> Result<Vec<u32>, SystemError> {
        let own = high(subject.raw);
        self.remove_contributions_where(subject, |generation, _| generation <= own)
    }

    fn remove_contributions_where(
        &mut self,
        subject: TaggedRow,
        matches: impl Fn(u32, u32) -> bool,
    ) -> Result<Vec<u32>, SystemError> {
        let table = self.table_mut::<ContributionTable>()?;
        let cell = subject_cell(subject);
        // `matches` is asked about the generation and the source of each row.
        let entries: Vec<RawRef> = table
            .iter_from(cell)
            .filter_map(|id| Some((table.get_generation(id)?, table.get_entry(id)?)))
            .filter(|(generation, entry)| matches(*generation, low(entry.raw())))
            .map(|(_, entry)| entry)
            .collect();
        let mut keys: Vec<u32> = entries.iter().map(|entry| high(entry.raw())).collect();
        for entry in entries {
            table.remove_pair(cell, entry);
        }
        keys.dedup();
        Ok(keys)
    }

    /// Removes the contributions that are gone at this tick (ended, or faded
    /// out) among the rows of the `contribution` table that `slice` owns, and
    /// returns the `(subject, key)` pairs that lost one, ascending and without
    /// repeats, so that the caller can write their totals again.
    ///
    /// A monthly staggered share is
    /// `Schedule::monthly().staggered().slice_at(ctx.info())`; [`Slice::ALL`]
    /// sweeps everything.
    ///
    /// # Errors
    ///
    /// The caller must declare the `contribution` table for writing.
    pub fn sweep_contributions(
        &mut self,
        slice: Slice,
    ) -> Result<Vec<(TaggedRow, u32)>, SystemError> {
        let now = self.tick();
        let table = self.table_mut::<ContributionTable>()?;
        let mut gone = Vec::new();
        for id in table.ids_in(slice) {
            let Some(row) = table.get(id) else {
                continue;
            };
            let there = Layer::from_code(row.layer).is_some_and(|layer| {
                value_at(layer, row.amount, row.fade, row.since, row.until, now).is_some()
            });
            if !there && let Some(subject) = table.subject_of(id) {
                gone.push((subject, row.subject, row.entry));
            }
        }
        let mut touched = BTreeSet::new();
        for (subject, cell, entry) in gone {
            table.remove_pair(cell, entry);
            touched.insert((subject, high(entry.raw())));
        }
        Ok(touched.into_iter().collect())
    }
}

/// Adds the `contribution` table to `world`.
///
/// # Errors
///
/// [`WorldError`] when it is already there, or when a table of the game has the
/// same [`TableTag`].
pub fn add_tables(world: &mut World) -> Result<(), WorldError> {
    world.insert(ContributionTable::new())
}

/// Adds the `contribution` table to the write set of `access`.
#[must_use]
pub fn access(access: Access) -> Access {
    access.write::<ContributionTable>()
}

/// The invariant `contribution.rows`: every contribution is on a live row of a
/// table of the world, in a known layer, with a fade that is not negative. It
/// reads every row of the table.
pub fn contribution_invariant() -> Invariant {
    Invariant::new(CONTRIBUTION_INVARIANT, check_rows)
}

fn check_rows(world: &World) -> Result<(), String> {
    let Some(table) = world.table::<ContributionTable>() else {
        return Ok(());
    };
    let tables: BTreeMap<u32, &dyn AnyTable> = world
        .table_names()
        .filter_map(|name| Some((TableTag::of(name).0, world.any_table(name)?)))
        .collect();
    for id in table.ids() {
        let Some(row) = table.get(id) else {
            continue;
        };
        let (tag, slot) = (high(row.subject.raw()), low(row.subject.raw()));
        let Some(subjects) = tables.get(&tag) else {
            return Err(format!(
                "contribution {}: no table has the tag {tag}",
                id.index()
            ));
        };
        if subjects.slot_info(slot) != Some((row.generation, true)) {
            return Err(format!(
                "contribution {}: row {slot} (generation {}) of `{}` is gone",
                id.index(),
                row.generation,
                subjects.name()
            ));
        }
        if Layer::from_code(row.layer).is_none() || row.fade.raw() < 0 {
            return Err(format!(
                "contribution {}: layer {} or fade {} is not valid",
                id.index(),
                row.layer,
                row.fade
            ));
        }
    }
    Ok(())
}

pub(crate) fn row_ref_columns() -> [RowRefColumn; 1] {
    [RowRefColumn {
        table: "contribution",
        column: "subject",
        source: TagSource::KeyGeneration("subject"),
        pair_key: true,
    }]
}
