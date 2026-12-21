//! The UI data layer: queries over a snapshot, bindings that re-run only when what they read
//! changed, virtual row sources and collation.
//!
//! Nothing here knows about nodes, taffy or widgets. A widget library sits on top of it, which
//! is what ADR-014 asks for: replacing the widget layer leaves this module untouched.
//!
//! # Change tracking
//!
//! The simulation tracks writes per column chunk. The application folds that into one
//! [`ColumnVersion`] per [`ColumnKey`] it exposes and implements [`Snapshot`] over its snapshot
//! type. A [`Binding`] remembers the versions it saw when it last ran its query; while every
//! column it reads still reports the same version, [`Binding::refresh`] does nothing, so a
//! panel costs nothing on frames where the simulation did not touch what it shows.
//!
//! The tracking has two levels. A read of a whole column compares the column's version; a read
//! of one row ([`ColumnRef::row`]) compares [`Snapshot::row_version`], which an application
//! backed by chunked storage answers with the hash of the chunk the row lives in. A panel that
//! shows the selected province then ignores writes to the other provinces.
//!
//! Letter case is the localisation crate's business (`parva_l10n::casing`); this module keeps
//! only the Turkish collation key.

use std::sync::OnceLock;

use parva_l10n::{Locale, casing};

/// Names a simulation column in the UI's terms. The application assigns the numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColumnKey(pub u32);

/// A counter that changes whenever the column was written. Only equality matters.
pub type ColumnVersion = u64;

/// What a binding reads: a whole column, or one row of it.
///
/// A row-level read (`row` is `Some`) is compared through [`Snapshot::row_version`], so a write
/// to another row of the same column leaves the binding alone. This is the second step of the
/// change tracking: the first (a column version) is cheap but coarse, the second needs the
/// application's snapshot to know which chunk a row lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColumnRef {
    /// The column.
    pub column: ColumnKey,
    /// The row; `None` reads the whole column.
    pub row: Option<u32>,
}

impl ColumnRef {
    /// A read of a whole column.
    pub const fn column(column: ColumnKey) -> Self {
        Self { column, row: None }
    }

    /// A read of one row of a column.
    pub const fn row(column: ColumnKey, row: u32) -> Self {
        Self {
            column,
            row: Some(row),
        }
    }
}

impl From<ColumnKey> for ColumnRef {
    fn from(column: ColumnKey) -> Self {
        Self::column(column)
    }
}

/// A read-only view of the simulation as the UI sees it.
pub trait Snapshot {
    /// The current version of `column`.
    fn column_version(&self, column: ColumnKey) -> ColumnVersion;

    /// The current version of one row of `column`. An application that can tell which chunk of
    /// the column holds the row returns that chunk's hash; the default is the version of the
    /// whole column, which is correct but coarse.
    fn row_version(&self, column: ColumnKey, _row: u32) -> ColumnVersion {
        self.column_version(column)
    }
}

/// A query result cached against the versions of what it read.
#[derive(Debug)]
pub struct Binding<T> {
    reads: Vec<ColumnRef>,
    seen: Vec<ColumnVersion>,
    epoch: u64,
    value: Option<T>,
    runs: u64,
}

impl<T> Binding<T> {
    /// A binding that reads whole columns. It has no value until the first refresh.
    pub fn new(reads: impl Into<Vec<ColumnKey>>) -> Self {
        let reads: Vec<ColumnKey> = reads.into();
        Self::with_refs(reads.into_iter().map(ColumnRef::column).collect::<Vec<_>>())
    }

    /// A binding that reads columns or single rows of them.
    pub fn with_refs(reads: impl Into<Vec<ColumnRef>>) -> Self {
        Self {
            reads: reads.into(),
            seen: Vec::new(),
            epoch: 0,
            value: None,
            runs: 0,
        }
    }

    /// What the query reads.
    pub fn reads(&self) -> &[ColumnRef] {
        &self.reads
    }

    /// Replaces what the query reads. The cached value is forgotten when the list differs
    /// (a binding scoped to the selected province must re-run when another one is selected,
    /// whatever the versions say). Returns whether it changed.
    pub fn retarget(&mut self, reads: &[ColumnRef]) -> bool {
        if self.reads == reads {
            return false;
        }
        self.reads.clear();
        self.reads.extend_from_slice(reads);
        self.value = None;
        true
    }

    /// The cached value.
    pub fn value(&self) -> Option<&T> {
        self.value.as_ref()
    }

    /// How many times the query ran.
    pub fn runs(&self) -> u64 {
        self.runs
    }

    fn version_of<S: Snapshot + ?Sized>(snapshot: &S, read: &ColumnRef) -> ColumnVersion {
        match read.row {
            Some(row) => snapshot.row_version(read.column, row),
            None => snapshot.column_version(read.column),
        }
    }

    /// Whether the query has to run again: it never ran, or something it reads changed.
    pub fn is_stale<S: Snapshot + ?Sized>(&self, snapshot: &S) -> bool {
        self.is_stale_at(snapshot, 0)
    }

    /// Like [`Binding::is_stale`] for a binding that also depends on a counter outside the
    /// snapshot (the localisation version, which behaves like one more column): stale when
    /// `epoch` differs from the one of the last run.
    pub fn is_stale_at<S: Snapshot + ?Sized>(&self, snapshot: &S, epoch: u64) -> bool {
        self.value.is_none()
            || self.epoch != epoch
            || self.seen.len() != self.reads.len()
            || self
                .reads
                .iter()
                .zip(&self.seen)
                .any(|(read, seen)| Self::version_of(snapshot, read) != *seen)
    }

    /// Forgets the cached value: the next refresh runs the query.
    pub fn invalidate(&mut self) {
        self.value = None;
    }

    /// Runs `query` when [`Binding::is_stale`] and returns the new value; returns `None` (and
    /// does not call `query`) while nothing the binding reads changed.
    pub fn refresh<S: Snapshot + ?Sized>(
        &mut self,
        snapshot: &S,
        query: impl FnOnce(&S) -> T,
    ) -> Option<&T> {
        self.refresh_at(snapshot, 0, query)
    }

    /// [`Binding::refresh`] with an outside counter, see [`Binding::is_stale_at`].
    pub fn refresh_at<S: Snapshot + ?Sized>(
        &mut self,
        snapshot: &S,
        epoch: u64,
        query: impl FnOnce(&S) -> T,
    ) -> Option<&T> {
        if !self.is_stale_at(snapshot, epoch) {
            return None;
        }
        // Versions are read before the query so a write racing in between is seen next time.
        self.seen.clear();
        self.seen.extend(
            self.reads
                .iter()
                .map(|read| Self::version_of(snapshot, read)),
        );
        self.epoch = epoch;
        self.runs += 1;
        self.value = Some(query(snapshot));
        self.value.as_ref()
    }
}

/// How one cell orders against another in a sorted column.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SortKey {
    /// Numeric order.
    Number(i64),
    /// Text order by a collation key (see [`collation_key`]).
    Text(Vec<u32>),
}

impl SortKey {
    /// A text key with Turkish collation.
    pub fn text(text: &str) -> Self {
        Self::Text(collation_key(text))
    }
}

/// A virtual list of rows: the table asks for the cells it shows, never for all of them.
pub trait RowSource {
    /// Changes whenever any row changed. The table rebuilds its sorted view only then.
    fn version(&self) -> u64;

    /// Number of rows.
    fn len(&self) -> usize;

    /// Whether there are no rows.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Writes the text of one cell into `out` (cleared by the caller).
    fn cell(&self, row: usize, column: usize, out: &mut String);

    /// The sort key of one cell.
    fn sort_key(&self, row: usize, column: usize) -> SortKey;
}

/// The Turkish locale letter case is mapped with.
fn turkish() -> &'static Locale {
    static TURKISH: OnceLock<Locale> = OnceLock::new();
    TURKISH.get_or_init(|| {
        // "tr" is a well-formed tag; the fallback is only a way not to panic.
        Locale::parse("tr").unwrap_or_else(|_| unreachable!("`tr` is a valid language tag"))
    })
}

/// Turkish collation key: compare keys lexicographically to order text by the Turkish alphabet
/// (c < ç, g < ğ, ı < i, o < ö, s < ş, u < ü). Letters outside the alphabet and other
/// characters sort after it, by code point. Letter case comes from `parva_l10n`.
pub fn collation_key(text: &str) -> Vec<u32> {
    const ALPHABET: &str = "abcçdefgğhıijklmnoöprsştuüvyz";
    casing::lower(turkish(), text)
        .chars()
        .map(|c| match ALPHABET.chars().position(|a| a == c) {
            Some(position) => 100 + u32::try_from(position).unwrap_or(0),
            None => 1_000 + u32::from(c),
        })
        .collect()
}

/// Source indices of `0..len` in display order: sorted by `column` of `source` (ascending or
/// descending), or in source order when `sort` is `None`.
///
/// The order is stable and deterministic: rows with equal keys keep their source order in both
/// directions.
pub fn sorted_view(source: &dyn RowSource, sort: Option<(usize, bool)>) -> Vec<u32> {
    let len = u32::try_from(source.len()).unwrap_or(u32::MAX);
    let mut view: Vec<u32> = (0..len).collect();
    if let Some((column, ascending)) = sort {
        let keys: Vec<SortKey> = view
            .iter()
            .map(|&row| source.sort_key(row as usize, column))
            .collect();
        view.sort_by(|&a, &b| {
            let order = keys[a as usize].cmp(&keys[b as usize]);
            let order = if ascending { order } else { order.reverse() };
            order.then_with(|| a.cmp(&b))
        });
    }
    view
}
