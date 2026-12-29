//! Knowledge: what an actor knows, as opposed to what is (ADR-031).
//!
//! An actor reads the world through delayed news. The recent past of the
//! `#[observed]` columns of a static table is kept once for all actors, in an
//! ordinary table `<name>_frames` the derive generates: one **frame** every
//! [`FRAME_INTERVAL`] ticks, the last [`FRAME_COUNT`] of them. What an actor
//! knows of a row is that row in the frame as old as the news takes to arrive,
//! so there is no per-actor state, and the frames are hashed, saved, diffed and
//! queried like any other table.
//!
//! # Frames
//!
//! Frames are addressed by slot: row `frame * stride + subject`, where `frame =
//! (tick / FRAME_INTERVAL) % FRAME_COUNT` and `stride` is the subject table's
//! slot count rounded up to a column chunk, so that writing one frame copies and
//! rehashes only its own chunks. The `recorded` column says whether the subject
//! existed when the frame was written: a subject added later is unknown in the
//! older frames, and the frames are laid out anew when the subjects outgrow the
//! stride.
//!
//! The frame written during tick `t` holds the state at the end of that tick,
//! and is what [`Known::as_of`] names. Before a simulation has run, every frame
//! holds the state it was created with ([`ensure_frames`]); a sample before tick
//! `0` reports tick `0`. A save that had no frames gets them filled with the
//! state it loads with, so its news look fresher than they are until the last
//! frame has been overwritten.
//!
//! A frame is addressed by slot and holds a relation as the raw id, which is no
//! relation column: a migration that reorders rows (`RemapRows`) moves neither.
//! When it reorders an observed table, or a table an observed relation points
//! at, it must also empty the frames table (drop it and add it again with no
//! rows); [`ensure_frames`] fills it.
//!
//! Sampling is a system ([`knowledge_system`]), because state only changes
//! through systems. Register it after the systems that write the observed
//! table, so that a frame holds the end of its tick.
//!
//! # Reading
//!
//! [`ActorView`] (a decide system) and [`PlayerView`] (the presentation) read for
//! one [`Observer`] through the game's [`KnowledgePolicy`]. They give:
//!
//! - [`known`](KnowledgeView::known): an observed cell as the observer knows it,
//!   a [`Known`] with its age and [`Source`];
//! - [`read`](KnowledgeView::read): a cell as it is, where the observer may see
//!   it (its own rows, public columns, observed columns of rows it sees);
//! - the observer's own rows ([`owned`](KnowledgeView::owned),
//!   [`owned_by`](KnowledgeView::owned_by)), the rows that can be asked about
//!   ([`subjects`](KnowledgeView::subjects)) and the game's resources, the map
//!   among them ([`resource`](KnowledgeView::resource)).
//!
//! No view has a way to a table: columns are named by the keys the derive adds
//! (`ProvinceTable::OWNER`), so reading what is not known does not compile.
//! The one opening is [`TruthView::for_devtools`].
//!
//! The protection is against reading the truth by accident. A decide system also
//! holds its [`DecideCtx`], which reads every table it declared, so keep what
//! chooses and scores in functions that take the view alone.

use std::marker::PhantomData;
use std::ops::Deref;

use parva_det::Fx;

use crate::column::{AnyColumn, Cell, Column, DEFAULT_CHUNK_SHIFT};
use crate::effect::ApplyCtx;
use crate::id::RowId;
use crate::reflect::{CellValue, Reflect, TableMeta};
use crate::resource::{Resource, ResourceError};
use crate::schedule::Schedule;
use crate::system::{
    Access, AccessMode, DecideCtx, ExclusiveFn, SystemError, SystemSpec, TableAccessError,
};
use crate::table::{AnyTable, Table};
use crate::tag::RawRef;
use crate::world::{Snapshot, World, WorldError};

/// Ticks between two frames.
pub const FRAME_INTERVAL: u64 = 4;
/// Frames kept: news older than `FRAME_COUNT * FRAME_INTERVAL` ticks reads as
/// the oldest frame.
pub const FRAME_COUNT: u32 = 32;

/// The frames table column saying whether the row existed when the frame was
/// recorded.
const RECORDED: &str = "recorded";

/// Frame strides are multiples of the rows of a column chunk.
const STRIDE_STEP: usize = 1 << DEFAULT_CHUNK_SHIFT;

const FRAMES: usize = FRAME_COUNT as usize;

/// The table suffix of the frames the derive generates.
const FRAMES_SUFFIX: &str = "_frames";

/// The subject of `table` when it is a frames table: `<subject>_frames` with a
/// `recorded` column.
pub(crate) fn frames_subject(table: &dyn AnyTable) -> Option<&'static str> {
    let subject = table.name().strip_suffix(FRAMES_SUFFIX)?;
    table.column_by_name(RECORDED).map(|_| subject)
}

/// A static table with `#[observed]` columns. Implemented by the derive, never
/// by hand.
pub trait Observed: Table {
    /// The frames table, `<name>_frames`.
    type Frames: Table;
    /// Name of the sampling system (`knowledge:<name>`).
    const SYSTEM: &'static str;

    /// A frames table of `rows` default rows.
    fn blank_frames(rows: usize) -> Self::Frames;

    /// Writes the observed columns of every slot into the rows of `frames` that
    /// start at `first_row`, and marks them recorded.
    fn record_frame(&self, frames: &mut Self::Frames, first_row: usize);

    /// Copies `rows` rows of every frames column, from `old_row` of `old` to
    /// `new_row` of `new`.
    fn copy_frame(
        old: &Self::Frames,
        old_row: usize,
        new: &mut Self::Frames,
        new_row: usize,
        rows: usize,
    );
}

/// Copies `len` cells of `source` from `source_row` into `target` at
/// `target_row`, chunk stretch by chunk stretch: `write` turns the source cells
/// into target cells where `same` says the target does not hold them yet. A
/// stretch that already holds the values is left alone, so its chunk stays
/// shared with snapshots and keeps its hash.
fn copy_stretches<V: Cell, W: Cell>(
    source: &Column<V>,
    source_row: usize,
    target: &mut Column<W>,
    target_row: usize,
    len: usize,
    same: impl Fn(&[W], &[V]) -> bool,
    write: impl Fn(&mut [W], &[V]),
) {
    let (source_chunk, target_chunk) = (source.chunk_rows(), target.chunk_rows());
    let mut done = 0;
    while done < len {
        let from = source_row + done;
        let to = target_row + done;
        let take = (len - done)
            .min(source_chunk - from % source_chunk)
            .min(target_chunk - to % target_chunk);
        let (from_offset, to_offset) = (from % source_chunk, to % target_chunk);
        let Some(cells) = source
            .chunk(from / source_chunk)
            .and_then(|chunk| chunk.get(from_offset..from_offset + take))
        else {
            return;
        };
        let unchanged = target
            .chunk(to / target_chunk)
            .and_then(|chunk| chunk.get(to_offset..to_offset + take))
            .is_some_and(|held| same(held, cells));
        if !unchanged
            && let Some(held) = target
                .chunk_mut(to / target_chunk)
                .and_then(|chunk| chunk.get_mut(to_offset..to_offset + take))
        {
            write(held, cells);
        }
        done += take;
    }
}

/// Copies `len` cells into a frames column of the same type.
#[doc(hidden)]
pub fn copy_cells<V: Cell>(
    source: &Column<V>,
    source_row: usize,
    target: &mut Column<V>,
    target_row: usize,
    len: usize,
) {
    copy_stretches(
        source,
        source_row,
        target,
        target_row,
        len,
        |held, cells| held == cells,
        |held, cells| held.clone_from_slice(cells),
    );
}

/// Copies `len` ids of a relation column into a frames column, as raw ids.
#[doc(hidden)]
pub fn copy_ids<I: Cell + RowId>(
    source: &Column<I>,
    source_row: usize,
    target: &mut Column<RawRef>,
    target_row: usize,
    len: usize,
) {
    let raw = |id: &I| RawRef::from_raw(id.to_raw());
    copy_stretches(
        source,
        source_row,
        target,
        target_row,
        len,
        |held, ids| held.iter().copied().eq(ids.iter().map(raw)),
        |held, ids| {
            for (cell, id) in held.iter_mut().zip(ids) {
                *cell = raw(id);
            }
        },
    );
}

/// Sets `len` cells of the `recorded` column from `first_row` on.
#[doc(hidden)]
pub fn mark_recorded(recorded: &mut Column<bool>, first_row: usize, len: usize) {
    let chunk_rows = recorded.chunk_rows();
    let mut done = 0;
    while done < len {
        let to = first_row + done;
        let offset = to % chunk_rows;
        let take = (len - done).min(chunk_rows - offset);
        let range = offset..offset + take;
        let marked = recorded
            .chunk(to / chunk_rows)
            .and_then(|chunk| chunk.get(range.clone()))
            .is_some_and(|held| held.iter().all(|cell| *cell));
        if !marked
            && let Some(held) = recorded
                .chunk_mut(to / chunk_rows)
                .and_then(|chunk| chunk.get_mut(range))
        {
            held.fill(true);
        }
        done += take;
    }
}

/// The stride that holds `subjects` slots.
fn stride_for(subjects: usize) -> usize {
    subjects.max(1).next_multiple_of(STRIDE_STEP)
}

/// The stride of a frames table of `rows` rows; `None` when the rows are not
/// laid out as frames.
fn stride_of(rows: usize) -> Option<usize> {
    let stride = rows / FRAMES;
    (rows.is_multiple_of(FRAMES) && stride > 0 && stride.is_multiple_of(STRIDE_STEP))
        .then_some(stride)
}

/// The frame a reader at `now` gets for news that takes `delay` ticks (`None`:
/// news that never arrives), and the tick that frame reports.
///
/// The frame of tick `t` is written after tick `t` decided, so the newest one a
/// reader can have is the last sample before `now`.
fn frame_for(now: u64, delay: Option<u32>) -> (usize, u64) {
    const EVERY: i64 = FRAME_INTERVAL as i64;
    const KEPT: i64 = FRAME_COUNT as i64;
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let newest = (now - 1).div_euclid(EVERY);
    let oldest = newest - (KEPT - 1);
    let sample = delay.map_or(oldest, |delay| {
        (now - i64::from(delay))
            .div_euclid(EVERY)
            .clamp(oldest, newest)
    });
    (
        usize::try_from(sample.rem_euclid(KEPT)).unwrap_or(0),
        u64::try_from(sample * EVERY).unwrap_or(0),
    )
}

/// Fills every frame with the rows of `source` as they are.
fn fill<T: Observed>(source: &T, frames: &mut T::Frames) {
    let stride = stride_for(source.row_count());
    *frames = T::blank_frames(FRAMES * stride);
    for frame in 0..FRAMES {
        source.record_frame(frames, frame * stride);
    }
}

/// Lays the frames out for the subjects of `source` if they are not: fills
/// missing ones, and moves the existing ones to a wider stride when the subjects
/// outgrew theirs. Returns the stride.
fn lay_out<T: Observed>(source: &T, frames: &mut T::Frames) -> usize {
    let subjects = source.row_count();
    let Some(stride) = stride_of(frames.row_count()) else {
        fill(source, frames);
        return stride_for(subjects);
    };
    if stride >= subjects {
        return stride;
    }
    let wider = stride_for(subjects);
    let mut moved = T::blank_frames(FRAMES * wider);
    for frame in 0..FRAMES {
        T::copy_frame(frames, frame * stride, &mut moved, frame * wider, stride);
    }
    *frames = moved;
    wider
}

fn sample<T: Observed>(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let tick = ctx.tick();
    let due = tick.is_multiple_of(FRAME_INTERVAL);
    let subjects = ctx.table::<T>()?.row_count();
    let laid_out = stride_of(ctx.table::<T::Frames>()?.row_count());
    if !due && laid_out.is_some_and(|stride| stride >= subjects) {
        return Ok(());
    }
    // A handle on the columns, so that the frames can be written beside it.
    let source = ctx.table::<T>()?.clone();
    let frames = ctx.table_mut::<T::Frames>()?;
    let stride = lay_out(&source, frames);
    if due {
        let frame = usize::try_from((tick / FRAME_INTERVAL) % u64::from(FRAME_COUNT)).unwrap_or(0);
        source.record_frame(frames, frame * stride);
    }
    Ok(())
}

/// The system that keeps the frames of `T`: an exclusive system that reads `T`
/// and writes `T::Frames`, records a frame every [`FRAME_INTERVAL`] ticks, and
/// lays the frames out when they are missing or too narrow.
///
/// Add the frames table to the world ([`ensure_frames`]) and register this
/// system after the systems that write `T`.
pub fn knowledge_system<T: Observed>() -> SystemSpec {
    let run: ExclusiveFn = sample::<T>;
    SystemSpec::exclusive(
        T::SYSTEM,
        Schedule::daily(),
        Access::new().read::<T>().write::<T::Frames>(),
        run,
    )
}

/// Why [`ensure_frames`] could not prepare the frames of a world.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KnowledgeError {
    /// The world has no subject table.
    #[error(transparent)]
    Table(#[from] TableAccessError),
    /// The frames table could not be added.
    #[error(transparent)]
    World(#[from] WorldError),
}

/// Gives `world` the frames of `T`: adds the frames table when the world has
/// none, and fills it with the rows of `T` as they are when it holds no frames.
/// Frames that are there are kept, so it is safe on a loaded world; call it when
/// a world is created, after its rows, and after a load.
///
/// # Errors
///
/// The world has no table `T`, or the frames table cannot be added.
pub fn ensure_frames<T: Observed>(world: &mut World) -> Result<(), KnowledgeError> {
    let missing = |table| TableAccessError::Missing { table };
    let source = world
        .table::<T>()
        .ok_or_else(|| missing(T::table_meta().name))?
        .clone();
    if world.table::<T::Frames>().is_none() {
        world.insert(T::blank_frames(0))?;
    }
    let ready = world
        .table::<T::Frames>()
        .and_then(|frames| stride_of(frames.row_count()))
        .is_some_and(|stride| stride >= source.row_count());
    if ready {
        return Ok(());
    }
    let frames = world
        .table_mut::<T::Frames>()
        .ok_or_else(|| missing(<T::Frames as Reflect>::table_meta().name))?;
    lay_out(&source, frames);
    Ok(())
}

/// A cell type a view can hand out: the integers, `bool`, [`Fx`] and row ids.
pub trait FromCellValue: Cell {
    /// The cell `value` stands for; `None` for a value of another kind.
    fn from_cell_value(value: &CellValue) -> Option<Self>;
}

macro_rules! from_cell_value {
    ($($ty:ty => $variant:ident),* $(,)?) => {
        $(
            impl FromCellValue for $ty {
                fn from_cell_value(value: &CellValue) -> Option<Self> {
                    match value {
                        CellValue::$variant(cell) => <$ty>::try_from(*cell).ok(),
                        _ => None,
                    }
                }
            }
        )*
    };
}

from_cell_value! {
    u8 => Unsigned,
    u16 => Unsigned,
    u32 => Unsigned,
    u64 => Unsigned,
    i32 => Signed,
    i64 => Signed,
    bool => Bool,
    Fx => Fx,
}

impl<I: RowId> FromCellValue for I {
    fn from_cell_value(value: &CellValue) -> Option<Self> {
        let CellValue::Id(raw) = value else {
            return None;
        };
        let index = u32::try_from(raw & u64::from(u32::MAX)).ok()?;
        let generation = u32::try_from(raw >> 32).ok()?;
        Some(I::new(index, generation))
    }
}

/// The name of a column of table `T` holding cells of type `V`. The derive adds
/// one for every declared column, `ProvinceTable::KIND`.
pub struct ColumnKey<T, V> {
    name: &'static str,
    observed: bool,
    marker: PhantomData<fn(&T) -> V>,
}

impl<T, V> ColumnKey<T, V> {
    /// The key of the column `name`; for the derive.
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        ColumnKey {
            name,
            observed: false,
            marker: PhantomData,
        }
    }

    /// The column.
    pub const fn name(self) -> &'static str {
        self.name
    }
}

impl<T, V> Clone for ColumnKey<T, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, V> Copy for ColumnKey<T, V> {}

/// The key of an `#[observed]` column: what [`KnowledgeView::known`] takes. It
/// turns into a [`ColumnKey`] where a plain column is asked for.
pub struct ObservedColumn<T, V> {
    name: &'static str,
    marker: PhantomData<fn(&T) -> V>,
}

impl<T, V> ObservedColumn<T, V> {
    /// The key of the column `name`; for the derive.
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        ObservedColumn {
            name,
            marker: PhantomData,
        }
    }

    /// The column.
    pub const fn name(self) -> &'static str {
        self.name
    }
}

impl<T, V> Clone for ObservedColumn<T, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, V> Copy for ObservedColumn<T, V> {}

impl<T, V> From<ObservedColumn<T, V>> for ColumnKey<T, V> {
    fn from(column: ObservedColumn<T, V>) -> Self {
        ColumnKey {
            name: column.name,
            observed: true,
            marker: PhantomData,
        }
    }
}

/// The key of the reverse index of a relation column of `T` pointing at rows
/// with ids of type `K`, `ArmyTable::BY_OWNER`.
pub struct RelationKey<T, K> {
    name: &'static str,
    marker: PhantomData<fn(&T) -> K>,
}

impl<T, K> RelationKey<T, K> {
    /// The key of the relation column `name`; for the derive.
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        RelationKey {
            name,
            marker: PhantomData,
        }
    }
}

impl<T, K> Clone for RelationKey<T, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, K> Copy for RelationKey<T, K> {}

/// Where a [`Known`] value comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Read from the state as it is.
    Live,
    /// News: a frame of the past.
    Report,
    /// Nothing is known.
    Unknown,
}

/// A value as an observer knows it. It is not the value: take it out with
/// [`Known::value`], which answers `None` for what is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known<T> {
    value: T,
    as_of: u64,
    age: u64,
    source: Source,
}

impl<T: Clone + Default> Known<T> {
    fn live(value: T, now: u64) -> Known<T> {
        Known {
            value,
            as_of: now,
            age: 0,
            source: Source::Live,
        }
    }

    fn report(value: T, as_of: u64, now: u64) -> Known<T> {
        Known {
            value,
            as_of,
            age: now.saturating_sub(as_of),
            source: Source::Report,
        }
    }

    fn unknown() -> Known<T> {
        Known {
            value: T::default(),
            as_of: 0,
            age: 0,
            source: Source::Unknown,
        }
    }

    /// The value; `None` when unknown.
    pub fn value(&self) -> Option<T> {
        (self.source != Source::Unknown).then(|| self.value.clone())
    }

    /// The tick the value is of: the current one for a live value, the tick of
    /// the frame for a report. `None` when unknown.
    pub fn as_of(&self) -> Option<u64> {
        (self.source != Source::Unknown).then_some(self.as_of)
    }

    /// How many ticks old the value is (`0` for a live one). `None` when unknown.
    pub fn age(&self) -> Option<u64> {
        (self.source != Source::Unknown).then_some(self.age)
    }

    /// Where the value comes from.
    pub fn source(&self) -> Source {
        self.source
    }
}

/// Where [`KnowledgeView::cell`] finds a cell.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewCell {
    /// The observer reads it as it is ([`KnowledgeView::reads_live`]); the view
    /// does not hand it out by name.
    Live,
    /// The report about it and the tick it is of
    /// ([`KnowledgeView::known_cell`]).
    Report(CellValue, u64),
    /// Neither: the column is not observed, nothing is known or the frames may
    /// not be read.
    Unknown,
}

/// The row of an actor table that reads: a country, a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observer {
    /// The actor table.
    pub table: &'static str,
    /// The slot of the actor's row.
    pub row: u32,
}

impl Observer {
    /// The actor at row `id` of table `T`.
    pub fn new<T: Table>(id: T::Id) -> Observer {
        Observer {
            table: T::table_meta().name,
            row: id.index(),
        }
    }
}

/// The game's rules of who knows what. Rows are slots of the named table.
///
/// An answer must be a function of the state the reader reads (its snapshot and
/// resources), as everything a decide system does (ADR-010). The observer's own
/// row is its own without asking.
pub trait KnowledgePolicy {
    /// Whether the row belongs to the observer: every column of it is read as it
    /// is.
    fn owns(&self, observer: Observer, table: &str, row: u32) -> bool {
        let _ = (observer, table, row);
        false
    }

    /// Whether the observer sees the observed columns of the row as they are (a
    /// neighbour, say).
    fn sees(&self, observer: Observer, table: &str, row: u32) -> bool {
        let _ = (observer, table, row);
        false
    }

    /// Whether everybody knows the column as it is: a tag, a kind of terrain.
    fn public(&self, table: &str, column: &str) -> bool {
        let _ = (table, column);
        false
    }

    /// The ticks (days) news of the row takes to reach the observer; `None` when
    /// it never does, which reads as the oldest frame.
    fn delay(&self, observer: Observer, table: &str, row: u32) -> Option<u32>;
}

/// What a view reads from. Private: there is no way from a view to it.
#[derive(Clone, Copy)]
enum Truth<'a> {
    Decide(&'a DecideCtx<'a>),
    Snapshot(&'a Snapshot),
}

impl<'a> Truth<'a> {
    fn now(self) -> u64 {
        match self {
            Truth::Decide(ctx) => ctx.tick(),
            Truth::Snapshot(snapshot) => snapshot.tick(),
        }
    }

    fn table<T: Table>(self) -> Result<&'a T, TableAccessError> {
        match self {
            Truth::Decide(ctx) => ctx.table::<T>(),
            Truth::Snapshot(snapshot) => snapshot.table::<T>().ok_or(TableAccessError::Missing {
                table: T::table_meta().name,
            }),
        }
    }

    /// Whether the reader may read the table called `name`.
    fn may_read(self, name: &str) -> bool {
        match self {
            Truth::Decide(ctx) => ctx.access.can_read(name),
            Truth::Snapshot(_) => true,
        }
    }

    /// The world read, for what is no secret whatever the reader declared: the
    /// shape of the tables and which rows are there.
    fn world(self) -> &'a World {
        match self {
            Truth::Decide(ctx) => ctx.snapshot.as_world(),
            Truth::Snapshot(snapshot) => snapshot.as_world(),
        }
    }

    /// The frames of the table called `table`, readable or not, under their
    /// name.
    fn frames_of(self, table: &str) -> Option<(&'static str, &'a dyn AnyTable)> {
        let world = self.world();
        let (_, name) = world
            .frames_tables()
            .iter()
            .find(|(subject, _)| *subject == table)?;
        Some((*name, world.any_table(name)?))
    }
}

/// Observed tables a view keeps at hand; those beyond are looked up by name on
/// every read.
const FRAMES_AT_HAND: usize = 4;

/// The frames of one observed table, found once for a view.
#[derive(Clone, Copy)]
struct FramesOf<'a> {
    subject: &'static str,
    /// The shape of the observed table, when the world has it.
    meta: Option<&'static TableMeta>,
    frames: &'a dyn AnyTable,
    /// Whether the reader may read them.
    readable: bool,
}

/// The world as one observer knows it. Had through an [`ActorView`] or a
/// [`PlayerView`].
///
/// Every method that reads a table answers [`TableAccessError`] where the reader
/// may not: a decide system declares the tables it reads, the frames tables
/// (`ProvinceFrameTable`) among them.
#[derive(Clone, Copy)]
pub struct KnowledgeView<'a> {
    truth: Truth<'a>,
    observer: Observer,
    policy: &'a dyn KnowledgePolicy,
    /// Rules read cell after cell: they do not look through the world for each.
    at_hand: [Option<FramesOf<'a>>; FRAMES_AT_HAND],
}

impl std::fmt::Debug for KnowledgeView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KnowledgeView")
            .field("observer", &self.observer)
            .field("now", &self.now())
            .finish_non_exhaustive()
    }
}

impl<'a> KnowledgeView<'a> {
    fn new(
        truth: Truth<'a>,
        observer: Observer,
        policy: &'a dyn KnowledgePolicy,
    ) -> KnowledgeView<'a> {
        let mut at_hand = [None; FRAMES_AT_HAND];
        let world = truth.world();
        for (slot, &(subject, name)) in at_hand.iter_mut().zip(world.frames_tables()) {
            *slot = world.any_table(name).map(|frames| FramesOf {
                subject,
                meta: world.any_table(subject).map(AnyTable::meta),
                frames,
                readable: truth.may_read(name),
            });
        }
        KnowledgeView {
            truth,
            observer,
            policy,
            at_hand,
        }
    }

    /// The frames of the table called `table`, readable or not.
    fn frames_of(&self, table: &str) -> Option<FramesOf<'a>> {
        let at_hand = self.at_hand.iter().flatten();
        if let Some(frames) = at_hand.into_iter().find(|frames| frames.subject == table) {
            return Some(*frames);
        }
        let (name, frames) = self.truth.frames_of(table)?;
        let subject = name.strip_suffix(FRAMES_SUFFIX)?;
        Some(FramesOf {
            subject,
            meta: self.truth.world().any_table(subject).map(AnyTable::meta),
            frames,
            readable: self.truth.may_read(name),
        })
    }

    /// Who reads.
    pub fn observer(&self) -> Observer {
        self.observer
    }

    /// The tick being read at.
    pub fn now(&self) -> u64 {
        self.truth.now()
    }

    /// The cell of the observed column `column` of row `row`, as the observer
    /// knows it: live for its own rows, those it sees and public columns,
    /// otherwise the report of the frame as old as news of the row takes.
    ///
    /// # Errors
    ///
    /// The table (for a live cell) or its frames may not be read.
    pub fn known<T: Observed, V: FromCellValue>(
        &self,
        column: ObservedColumn<T, V>,
        row: T::Id,
    ) -> Result<Known<V>, TableAccessError> {
        let table = T::table_meta().name;
        if self.is_live(table, column.name, row.index(), true) {
            let value = live_cell(self.truth.table::<T>()?, column.name, row);
            return Ok(value.map_or_else(Known::unknown, |value| Known::live(value, self.now())));
        }
        // The frames at hand, or the lookup that says why there are none.
        let at_hand = self.frames_of(table).filter(|found| found.readable);
        let frames = match at_hand.and_then(|found| found.frames.as_any().downcast_ref()) {
            Some(frames) => frames,
            None => self.truth.table::<T::Frames>()?,
        };
        Ok(T::Frames::column_dyn(frames, column.name)
            .and_then(|cells| self.report(frames, cells, table, row.index()))
            .and_then(|(cell, as_of)| {
                V::from_cell_value(&cell).map(|value| Known::report(value, as_of, self.now()))
            })
            .unwrap_or_else(Known::unknown))
    }

    /// The cell of `column` in row `row` as it is, when the observer may see it
    /// so: in a row of its own, in a public column, or in an observed column of a
    /// row it sees. `None` otherwise, and for a row that is not live.
    ///
    /// # Errors
    ///
    /// The table may not be read.
    pub fn read<T: Table, V: FromCellValue>(
        &self,
        column: impl Into<ColumnKey<T, V>>,
        row: T::Id,
    ) -> Result<Option<V>, TableAccessError> {
        let column = column.into();
        if !self.is_live(
            T::table_meta().name,
            column.name,
            row.index(),
            column.observed,
        ) {
            return Ok(None);
        }
        Ok(live_cell(self.truth.table::<T>()?, column.name, row))
    }

    /// Whether row `row` of `T` belongs to the observer.
    pub fn owns<T: Table>(&self, row: T::Id) -> bool {
        self.owns_row(T::table_meta().name, row.index())
    }

    /// The observer's rows of `T`, ascending by slot. It asks the policy about
    /// every live row: for a large table use [`KnowledgeView::owned_by`].
    ///
    /// # Errors
    ///
    /// The table may not be read.
    pub fn owned<T: Table>(&self) -> Result<Vec<T::Id>, TableAccessError> {
        Ok(live_ids(self.truth.table::<T>()?)
            .filter(|id| self.owns::<T>(*id))
            .collect())
    }

    /// The observer's rows of `T` whose relation `column` points at `target`,
    /// ascending by slot, found through the reverse index.
    ///
    /// # Errors
    ///
    /// The table may not be read.
    pub fn owned_by<T: Table, K: RowId>(
        &self,
        column: RelationKey<T, K>,
        target: K,
    ) -> Result<Vec<T::Id>, TableAccessError> {
        Ok(self
            .truth
            .table::<T>()?
            .related_rows(column.name, target.to_raw())
            .iter()
            .copied()
            .filter(|id| self.owns::<T>(*id))
            .collect())
    }

    /// The rows of an observed table, ascending by slot: what there is to know
    /// about. That a row exists is no secret; what is in it is.
    ///
    /// # Errors
    ///
    /// The table may not be read.
    pub fn subjects<T: Observed>(&self) -> Result<Vec<T::Id>, TableAccessError> {
        Ok(live_ids(self.truth.table::<T>()?).collect())
    }

    /// The resource of type `R`: immutable game data, the map among it.
    ///
    /// # Errors
    ///
    /// There is none, or a decide system did not declare it.
    pub fn resource<R: Resource>(&self) -> Result<&'a R, ResourceError> {
        match self.truth {
            Truth::Decide(ctx) => ctx.resource::<R>(),
            Truth::Snapshot(snapshot) => snapshot
                .resource::<R>()
                .ok_or(ResourceError::Missing { resource: R::NAME }),
        }
    }

    /// Whether row `row` of the table called `table` belongs to the observer:
    /// its own row, or one the policy says it owns.
    pub fn owns_row(&self, table: &str, row: u32) -> bool {
        (table == self.observer.table && row == self.observer.row)
            || self.policy.owns(self.observer, table, row)
    }

    /// Whether the cell is read as it is, by name; for a data source of the rule
    /// language. [`KnowledgeView::known`] and [`KnowledgeView::read`] answer
    /// the same way.
    pub fn reads_live(&self, table: &str, column: &str, row: u32) -> bool {
        let observed = column != RECORDED
            && self
                .frames_of(table)
                .is_some_and(|found| found.frames.column_by_name(column).is_some());
        self.is_live(table, column, row, observed)
    }

    /// The report about a cell of an observed column, by name, with the tick it
    /// is of: what [`KnowledgeView::known`] answers for a cell that is not read
    /// live. `None` when the column is not observed, nothing is known or the
    /// frames may not be read: check [`KnowledgeView::require_reports`] first.
    pub fn known_cell(&self, table: &str, column: &str, row: u32) -> Option<(CellValue, u64)> {
        if column == RECORDED {
            return None;
        }
        let FramesOf {
            frames, readable, ..
        } = self.frames_of(table)?;
        if !readable {
            return None;
        }
        self.report(frames, frames.column_by_name(column)?, table, row)
    }

    /// [`KnowledgeView::reads_live`] and [`KnowledgeView::known_cell`] in one
    /// look, for a data source of the rule language, which reads cell after
    /// cell.
    pub fn cell(&self, table: &str, column: &str, row: u32) -> ViewCell {
        let observed = (column != RECORDED)
            .then(|| self.frames_of(table))
            .flatten()
            .and_then(|found| Some((found, found.frames.column_by_name(column)?)));
        if self.is_live(table, column, row, observed.is_some()) {
            return ViewCell::Live;
        }
        observed
            .filter(|(found, _)| found.readable)
            .and_then(|(found, cells)| self.report(found.frames, cells, table, row))
            .map_or(ViewCell::Unknown, |(cell, as_of)| {
                ViewCell::Report(cell, as_of)
            })
    }

    /// Whether the table called `table` has observed columns.
    pub fn is_observed(&self, table: &str) -> bool {
        self.frames_of(table).is_some()
    }

    /// Checks that the reader may read the frames of every observed table of the
    /// world. A report asked for by name that may not be read is answered like
    /// one that knows nothing, which a rule takes for a value: a data source of
    /// the rule language checks this before it reads.
    ///
    /// # Errors
    ///
    /// A decide system did not declare one of the frames tables.
    pub fn require_reports(&self) -> Result<(), TableAccessError> {
        match self
            .truth
            .world()
            .frames_tables()
            .iter()
            .find(|(_, name)| !self.truth.may_read(name))
        {
            Some(&(_, table)) => Err(TableAccessError::Undeclared {
                table,
                mode: AccessMode::Read,
            }),
            None => Ok(()),
        }
    }

    /// Whether the row that the raw id `target`, held by the relation column
    /// `column` of `table`, names is still there: a freed slot is given to
    /// another row, which a report of the old one must not lead to. `true` for a
    /// column that is no relation.
    pub fn target_stands(&self, table: &str, column: &str, target: u64) -> bool {
        let world = self.truth.world();
        let meta = self
            .frames_of(table)
            .and_then(|found| found.meta)
            .or_else(|| world.any_table(table).map(AnyTable::meta));
        let Some(related) = meta
            .and_then(|meta| meta.column(column))
            .and_then(|column| column.relation)
        else {
            return true;
        };
        let id = RawRef::from_raw(target);
        world
            .any_table(related)
            .is_some_and(|rows| rows.slot_info(id.index()) == Some((id.generation(), true)))
    }

    fn is_live(&self, table: &str, column: &str, row: u32, observed: bool) -> bool {
        self.owns_row(table, row)
            || self.policy.public(table, column)
            || (observed && self.policy.sees(self.observer, table, row))
    }

    /// The report in `cells`, a column of `frames`, about row `row` of `table`.
    fn report(
        &self,
        frames: &dyn AnyTable,
        cells: &dyn AnyColumn,
        table: &str,
        row: u32,
    ) -> Option<(CellValue, u64)> {
        let stride = stride_of(frames.live_rows())?;
        let slot = usize::try_from(row).ok().filter(|slot| *slot < stride)?;
        let delay = self.policy.delay(self.observer, table, row);
        let (frame, as_of) = frame_for(self.now(), delay);
        let at = frame * stride + slot;
        if frames.column_by_name(RECORDED)?.cell_value(at)? != CellValue::Bool(true) {
            return None;
        }
        Some((cells.cell_value(at)?, as_of))
    }
}

/// The cell of a live row as it is.
fn live_cell<T: Table, V: FromCellValue>(table: &T, column: &str, row: T::Id) -> Option<V> {
    if table.slot_state(row.index()) != Some((row.generation(), true)) {
        return None;
    }
    let cell = table
        .column_dyn(column)?
        .cell_value(usize::try_from(row.index()).ok()?)?;
    V::from_cell_value(&cell)
}

/// The ids of the live rows, ascending by slot.
fn live_ids<T: Table>(table: &T) -> impl Iterator<Item = T::Id> {
    table
        .live_slots_dyn()
        .into_iter()
        .map(|(index, generation)| <T::Id as RowId>::new(index, generation))
}

/// What a decide system's actor knows. It derefs to [`KnowledgeView`], which
/// has what it can be asked.
///
/// The system declares what the view reads: the observed table, its frames table
/// and whatever else the actor asks about.
#[derive(Clone, Copy, Debug)]
pub struct ActorView<'a> {
    view: KnowledgeView<'a>,
}

impl<'a> ActorView<'a> {
    /// The view of `observer` on the snapshot of `ctx`, under `policy`.
    pub fn new(
        ctx: &'a DecideCtx<'a>,
        observer: Observer,
        policy: &'a dyn KnowledgePolicy,
    ) -> ActorView<'a> {
        ActorView {
            view: KnowledgeView::new(Truth::Decide(ctx), observer, policy),
        }
    }
}

impl<'a> Deref for ActorView<'a> {
    type Target = KnowledgeView<'a>;

    fn deref(&self) -> &KnowledgeView<'a> {
        &self.view
    }
}

/// What the player's actor knows, for panels. It derefs to [`KnowledgeView`],
/// which has what it can be asked.
#[derive(Clone, Copy, Debug)]
pub struct PlayerView<'a> {
    view: KnowledgeView<'a>,
}

impl<'a> PlayerView<'a> {
    /// The view of `observer` on a published snapshot, under `policy`.
    pub fn new(
        snapshot: &'a Snapshot,
        observer: Observer,
        policy: &'a dyn KnowledgePolicy,
    ) -> PlayerView<'a> {
        PlayerView {
            view: KnowledgeView::new(Truth::Snapshot(snapshot), observer, policy),
        }
    }
}

impl<'a> Deref for PlayerView<'a> {
    type Target = KnowledgeView<'a>;

    fn deref(&self) -> &KnowledgeView<'a> {
        &self.view
    }
}

/// The state as it is, for development tools: the one named way past what an
/// observer knows.
#[derive(Clone, Copy, Debug)]
pub struct TruthView<'a> {
    snapshot: &'a Snapshot,
}

impl<'a> TruthView<'a> {
    /// The truth of `snapshot`. For devtools: what a player or an actor is shown
    /// goes through [`PlayerView`] and [`ActorView`].
    pub fn for_devtools(snapshot: &'a Snapshot) -> TruthView<'a> {
        TruthView { snapshot }
    }

    /// The table of type `T`.
    pub fn table<T: Table>(&self) -> Option<&'a T> {
        self.snapshot.table::<T>()
    }

    /// The snapshot.
    pub fn snapshot(&self) -> &'a Snapshot {
        self.snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_of_a_delay_is_the_last_sample_old_enough() {
        // At tick 9 the samples of ticks 0, 4 and 8 exist.
        assert_eq!(frame_for(9, Some(0)), (2, 8));
        assert_eq!(frame_for(9, Some(1)), (2, 8));
        assert_eq!(frame_for(9, Some(2)), (1, 4));
        assert_eq!(frame_for(9, Some(5)), (1, 4));
        assert_eq!(frame_for(9, Some(6)), (0, 0));
        // Before tick 0 are the frames the world was created with.
        assert_eq!(frame_for(9, Some(10)), (31, 0));
        // At tick 8 the frame of tick 8 is not written yet.
        assert_eq!(frame_for(8, Some(0)), (1, 4));
        assert_eq!(frame_for(0, Some(0)), (31, 0));
    }

    #[test]
    fn news_past_the_kept_frames_reads_as_the_oldest() {
        // The newest sample before 1001 is 1000 (frame 250 % 32 = 26).
        assert_eq!(frame_for(1001, Some(0)), (26, 1000));
        assert_eq!(frame_for(1001, None), (27, 876));
        assert_eq!(frame_for(1001, Some(125)), (27, 876));
        assert_eq!(frame_for(1001, Some(u32::MAX)), (27, 876));
        assert_eq!(frame_for(1001, Some(121)), (28, 880));
    }

    #[test]
    fn stride_is_a_multiple_of_a_chunk() {
        assert_eq!(stride_for(0), 1024);
        assert_eq!(stride_for(1024), 1024);
        assert_eq!(stride_for(30_000), 30_720);
        assert_eq!(stride_of(32 * 1024), Some(1024));
        assert_eq!(stride_of(0), None);
        assert_eq!(stride_of(32 * 1000), None);
        assert_eq!(stride_of(32 * 1024 + 1), None);
    }
}
