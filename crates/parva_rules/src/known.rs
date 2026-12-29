//! The rule language over what an actor knows (ADR-031).
//!
//! A rule an actor's decision rests on must not read what the actor does not
//! know. [`KnownData`] is that [`DataSource`]: it sits between a program and the
//! host's source of truth and lets through what the actor's [`KnowledgeView`]
//! reads live, answers the rest from the reports, and has nothing for what is
//! not known.

use parva_det::Fx;
use parva_sim::id::NONE_INDEX;
use parva_sim::{CellValue, KnowledgeView, TableAccessError, ViewCell};

use crate::eval::{DataSource, Value};
use crate::schema::ColumnRef;
use crate::temporal::Moment;

/// A [`DataSource`] that knows what the view knows.
///
/// - A cell of the observer's own row, of a public column, or of an observed
///   column of a row it sees is read from the source of truth.
/// - Any other cell of an observed column is read from the report. An id of a
///   report that names a row no longer there reads as no row.
/// - Everything else is missing, which the language reads as the type's default.
/// - `had_event` answers for the observer's own rows only.
/// - A scan over a table with observed columns visits its rows (that they exist
///   is no secret); over any other table, the observer's own rows.
///
/// Values depend on the observer: do not share a [`RuleCache`](crate::RuleCache)
/// between observers, or between a known and a true source.
#[derive(Clone, Copy)]
pub struct KnownData<'v, 'a> {
    view: &'v KnowledgeView<'a>,
    truth: &'v dyn DataSource,
}

impl<'v, 'a> KnownData<'v, 'a> {
    /// What `view` knows, with `truth` as the source of the cells it reads live.
    ///
    /// # Errors
    ///
    /// The reader may not read the frames of an observed table
    /// ([`KnowledgeView::require_reports`]): a decide system declares all of
    /// them, or its rules would take a missing report for a value.
    pub fn new(
        view: &'v KnowledgeView<'a>,
        truth: &'v dyn DataSource,
    ) -> Result<KnownData<'v, 'a>, TableAccessError> {
        view.require_reports()?;
        Ok(KnownData { view, truth })
    }
}

impl DataSource for KnownData<'_, '_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        let cell = match self.view.cell(column.table, column.column, row) {
            ViewCell::Live => return self.truth.read(column, row),
            ViewCell::Report(cell, _) => cell,
            ViewCell::Unknown => return None,
        };
        if let CellValue::Id(target) = cell
            && !self.view.target_stands(column.table, column.column, target)
        {
            return Some(Value::Row(None));
        }
        value_of(&cell)
    }

    fn moment(&self) -> Moment {
        self.truth.moment()
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.view
            .owns_row(table, row)
            .then(|| self.truth.event_age(id, table, row))
            .flatten()
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        if self.view.is_observed(table) {
            return self.truth.rows(table, limit);
        }
        let mut rows = self.truth.rows(table, usize::MAX);
        rows.retain(|row| self.view.owns_row(table, *row));
        rows.truncate(limit);
        rows
    }
}

/// A cell as a rule value; `None` for a series, which the language cannot read.
fn value_of(cell: &CellValue) -> Option<Value> {
    Some(match *cell {
        CellValue::Bool(value) => Value::Bool(value),
        CellValue::Unsigned(value) => {
            Value::Fx(Fx::from_int(i64::try_from(value).unwrap_or(i64::MAX)))
        }
        CellValue::Signed(value) => Value::Fx(Fx::from_int(value)),
        CellValue::Fx(value) => Value::Fx(value),
        CellValue::Id(raw) => {
            let index = u32::try_from(raw & u64::from(u32::MAX)).ok()?;
            Value::Row((index != NONE_INDEX).then_some(index))
        }
        CellValue::Series(_) => return None,
    })
}
