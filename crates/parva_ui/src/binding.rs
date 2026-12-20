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

/// Names a simulation column in the UI's terms. The application assigns the numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColumnKey(pub u32);

/// A counter that changes whenever the column was written. Only equality matters.
pub type ColumnVersion = u64;

/// A read-only view of the simulation as the UI sees it.
pub trait Snapshot {
    /// The current version of `column`.
    fn column_version(&self, column: ColumnKey) -> ColumnVersion;
}

/// A query result cached against the versions of the columns it read.
#[derive(Debug)]
pub struct Binding<T> {
    reads: Vec<ColumnKey>,
    seen: Vec<ColumnVersion>,
    value: Option<T>,
    runs: u64,
}

impl<T> Binding<T> {
    /// A binding that reads `reads`. It has no value until the first refresh.
    pub fn new(reads: impl Into<Vec<ColumnKey>>) -> Self {
        Self {
            reads: reads.into(),
            seen: Vec::new(),
            value: None,
            runs: 0,
        }
    }

    /// The columns the query reads.
    pub fn reads(&self) -> &[ColumnKey] {
        &self.reads
    }

    /// The cached value.
    pub fn value(&self) -> Option<&T> {
        self.value.as_ref()
    }

    /// How many times the query ran.
    pub fn runs(&self) -> u64 {
        self.runs
    }

    /// Whether the query has to run again: it never ran, or a column it reads changed.
    pub fn is_stale<S: Snapshot + ?Sized>(&self, snapshot: &S) -> bool {
        self.value.is_none()
            || self.seen.len() != self.reads.len()
            || self
                .reads
                .iter()
                .zip(&self.seen)
                .any(|(column, seen)| snapshot.column_version(*column) != *seen)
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
        if !self.is_stale(snapshot) {
            return None;
        }
        // Versions are read before the query so a write racing in between is seen next time.
        self.seen.clear();
        self.seen.extend(
            self.reads
                .iter()
                .map(|column| snapshot.column_version(*column)),
        );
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

/// Lowercases with Turkish rules: `I` becomes `ı` and `İ` becomes `i`.
pub fn lower_tr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            'I' => out.push('ı'),
            'İ' => out.push('i'),
            other => out.extend(other.to_lowercase()),
        }
    }
    out
}

/// Turkish collation key: compare keys lexicographically to order text by the Turkish alphabet
/// (c < ç, g < ğ, ı < i, o < ö, s < ş, u < ü). Letters outside the alphabet and other
/// characters sort after it, by code point.
pub fn collation_key(text: &str) -> Vec<u32> {
    const ALPHABET: &str = "abcçdefgğhıijklmnoöprsştuüvyz";
    lower_tr(text)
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
