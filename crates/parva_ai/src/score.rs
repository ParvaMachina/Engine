//! What a score expression reads: what the actor knows, and the numbers the game
//! worked out for the candidate.

use std::cell::RefCell;

use parva_det::Fx;
use parva_rules::{ColumnRef, Ctx, DataSource, KnownData, Moment, Program, Value};

/// The source of one candidate's expressions: the columns of the feature table
/// are the candidate's features, everything else is what the actor knows.
pub(crate) struct Scoring<'a> {
    pub(crate) known: KnownData<'a, 'a>,
    pub(crate) feature_table: Option<&'static str>,
    pub(crate) features: &'a [(&'static str, Fx)],
    /// Where the cells read are written down, when the turn is watched.
    pub(crate) reads: Option<&'a RefCell<Vec<(ColumnRef, u32)>>>,
}

impl DataSource for Scoring<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        if self.feature_table == Some(column.table) {
            return self
                .features
                .iter()
                .find(|(name, _)| *name == column.column)
                .map(|(_, value)| Value::Fx(*value));
        }
        if let Some(reads) = self.reads {
            reads.borrow_mut().push((column, row));
        }
        self.known.read(column, row)
    }

    fn moment(&self) -> Moment {
        self.known.moment()
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.known.event_age(id, table, row)
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        self.known.rows(table, limit)
    }
}

/// A rule of a profile: a score, a weight in percent and an optional condition.
#[derive(Clone, Debug)]
pub(crate) struct Rule {
    pub(crate) score: Program,
    pub(crate) when: Option<Program>,
    pub(crate) weight: u32,
}

impl Rule {
    /// The weighted score; `None` when the condition does not hold.
    pub(crate) fn evaluate(&self, source: &Scoring<'_>, scopes: &[Option<u32>]) -> Option<Fx> {
        let ctx = Ctx::new(source, scopes);
        if self.when.as_ref().is_some_and(|when| !when.eval_bool(&ctx)) {
            return None;
        }
        let weight = Fx::from_ratio(i64::from(self.weight), 100);
        Some(self.score.eval_fx(&ctx).saturating_mul(weight))
    }
}
