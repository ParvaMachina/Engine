//! Scopes: switching the row a name is bound to, and iterating over rows.
//!
//! A [`Schema`] declares *scopes*: named entry points (`actor`, `province`, ...),
//! each bound to a table. An evaluation context binds one row per scope. Two
//! operations change those bindings for a nested rule:
//!
//! - A **switch** ([`ScopeSwitchSpec`]) rebinds a scope to the row a row-typed
//!   expression evaluates to, e.g. `target := province.owner`. The expression
//!   must have exactly the table type of the scope; anything else is a type
//!   error at compile time. A switch to "no row" (an ownerless province) makes
//!   the nested rule fail: it has nothing to run on.
//! - A **scan** ([`ScopeScanSpec`]) rebinds a scope to each row of its table in
//!   turn, in ascending slot order, keeping the rows the optional filter
//!   accepts, and asks a [`Quantifier`] about the nested rule over them.
//!
//! Scans are the one place the language does work proportional to the data, so
//! they are bounded: one scan fetches at most [`MAX_SCOPE_ROWS`] rows, and all
//! scans of one trigger evaluation share a budget of [`MAX_SCOPE_VISITS`] row
//! visits. When either bound cuts a scan short the answer is computed from the
//! rows seen and the outcome reports it as truncated; the cut depends only on
//! counts, so it is the same on every run.

use crate::eval::{Ctx, NodeMemo};
use crate::ir::Program;
use crate::limits::{MAX_SCOPE_ROWS, MAX_SCOPE_VISITS};
use crate::schema::{Schema, Ty};
use crate::{Error, ErrorKind, Span, compile, compile_condition};

/// How many of the scanned rows must satisfy the nested rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quantifier {
    /// At least one row does (`any`).
    Any,
    /// Every row the filter accepts does; true when there are none (`all`).
    All,
    /// At least this many rows do; `AtLeast(0)` is always true.
    AtLeast(u32),
}

/// Surface form of a scope switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeSwitchSpec {
    /// Name of the scope to rebind.
    pub scope: String,
    /// Row-typed expression that picks the new row; its table must be the scope's.
    pub from: String,
}

/// Surface form of a scope scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeScanSpec {
    /// Name of the scope bound to each row in turn.
    pub scope: String,
    /// `Bool` expression (evaluated with the scope bound to the candidate row)
    /// that selects the rows to consider; `None` accepts every row.
    pub filter: Option<String>,
    /// How many accepted rows must satisfy the nested rule.
    pub quantifier: Quantifier,
}

/// A compiled scope switch.
#[derive(Clone, Debug)]
pub struct ScopeSwitch {
    scope: usize,
    name: String,
    from: Program,
}

/// A compiled scope scan.
#[derive(Clone, Debug)]
pub struct ScopeScan {
    scope: usize,
    name: String,
    table: &'static str,
    filter: Option<Program>,
    quantifier: Quantifier,
}

fn resolve_scope(name: &str, schema: &Schema) -> Result<usize, Error> {
    schema.scope_index(name).ok_or_else(|| {
        let known: Vec<&str> = schema.scope_names().collect();
        Error::new(
            ErrorKind::UnknownScope,
            format!("unknown scope `{name}`; available: {}", known.join(", ")),
            Span {
                start: 0,
                end: name.len(),
            },
        )
    })
}

impl ScopeSwitch {
    /// Compiles `spec`; the error's span refers to the text of the field named in
    /// the returned [`SwitchField`].
    pub(crate) fn compile(
        spec: &ScopeSwitchSpec,
        schema: &Schema,
    ) -> Result<ScopeSwitch, (SwitchField, Error)> {
        let scope =
            resolve_scope(&spec.scope, schema).map_err(|error| (SwitchField::Scope, error))?;
        let from = compile(&spec.from, schema).map_err(|error| (SwitchField::From, error))?;
        let table = schema.scope_table(scope).unwrap_or_default();
        if from.ty() != Ty::Row(table) {
            return Err((
                SwitchField::From,
                Error::new(
                    ErrorKind::Type,
                    format!(
                        "scope `{}` is {}, but the expression is {}",
                        spec.scope,
                        schema.ty_name(Ty::Row(table)),
                        schema.ty_name(from.ty())
                    ),
                    Span {
                        start: 0,
                        end: spec.from.len(),
                    },
                ),
            ));
        }
        Ok(ScopeSwitch {
            scope,
            name: spec.scope.clone(),
            from,
        })
    }

    /// Index of the scope this switch rebinds.
    pub fn scope(&self) -> usize {
        self.scope
    }

    /// Name of the scope this switch rebinds.
    pub fn scope_name(&self) -> &str {
        &self.name
    }

    /// The expression that picks the new row.
    pub fn from(&self) -> &Program {
        &self.from
    }

    /// Runs `body` with the scope rebound, or yields `false` when there is no row.
    /// The row expression is program `slot` of the memo.
    pub(crate) fn enter_in<M: NodeMemo>(
        &self,
        ctx: &Ctx<'_>,
        memo: &mut M,
        slot: u32,
        body: impl FnOnce(&Ctx<'_>, &mut M) -> bool,
    ) -> bool {
        memo.enter(slot);
        let Some(row) = self.from.eval_row_in(ctx, memo) else {
            return false;
        };
        let scopes = ctx.bindings_with(self.scope, row);
        body(&Ctx::new(ctx.source(), &scopes), memo)
    }
}

/// Which field of a switch an error refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwitchField {
    Scope,
    From,
}

/// Which field of a scan an error refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScanField {
    Scope,
    Filter,
}

/// The row-visit budget of one evaluation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    left: usize,
    truncated: bool,
}

impl Budget {
    pub(crate) fn new() -> Budget {
        Budget {
            left: MAX_SCOPE_VISITS,
            truncated: false,
        }
    }

    /// Spends one visit; `false` (and the truncation flag) once the budget is gone.
    fn visit(&mut self) -> bool {
        if self.left == 0 {
            self.truncated = true;
            return false;
        }
        self.left -= 1;
        true
    }

    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }
}

impl ScopeScan {
    pub(crate) fn compile(
        spec: &ScopeScanSpec,
        schema: &Schema,
    ) -> Result<ScopeScan, (ScanField, Error)> {
        let scope =
            resolve_scope(&spec.scope, schema).map_err(|error| (ScanField::Scope, error))?;
        let table = schema
            .scope_table(scope)
            .and_then(|table| schema.table(table))
            .map_or("", |meta| meta.name);
        let filter = spec
            .filter
            .as_deref()
            .map(|source| compile_condition(source, schema))
            .transpose()
            .map_err(|error| (ScanField::Filter, error))?;
        Ok(ScopeScan {
            scope,
            name: spec.scope.clone(),
            table,
            filter,
            quantifier: spec.quantifier,
        })
    }

    /// Index of the scope this scan rebinds.
    pub fn scope(&self) -> usize {
        self.scope
    }

    /// Name of the scope this scan rebinds.
    pub fn scope_name(&self) -> &str {
        &self.name
    }

    /// Name of the table the scan enumerates.
    pub fn table(&self) -> &'static str {
        self.table
    }

    /// The row filter, if any.
    pub fn filter(&self) -> Option<&Program> {
        self.filter.as_ref()
    }

    /// The quantifier applied to the rows that pass.
    pub fn quantifier(&self) -> Quantifier {
        self.quantifier
    }

    /// Visits the rows of the table, calls `body` for each row the filter accepts
    /// and applies the quantifier, stopping as soon as the answer is known.
    /// `rejected` hears about every row the filter turned down. The filter is
    /// program `filter_slot` of the memo.
    pub(crate) fn run_in<M: NodeMemo>(
        &self,
        ctx: &Ctx<'_>,
        budget: &mut Budget,
        memo: &mut M,
        filter_slot: u32,
        mut body: impl FnMut(&Ctx<'_>, &mut Budget, &mut M) -> bool,
        mut rejected: impl FnMut(u32, &Ctx<'_>),
    ) -> bool {
        let mut rows = ctx.source().rows(self.table, MAX_SCOPE_ROWS + 1);
        // Rows beyond the ceiling are never seen. That only makes the answer inexact
        // when the scan reaches the end of the rows it has: an early exit (`any` found
        // one, `all` found a counter-example) is exact whatever lies beyond.
        let cut = rows.len() > MAX_SCOPE_ROWS;
        if cut {
            rows.truncate(MAX_SCOPE_ROWS);
        }
        let mut hits: u32 = 0;
        for row in rows {
            if !budget.visit() {
                break;
            }
            let scopes = ctx.bindings_with(self.scope, row);
            let inner = Ctx::new(ctx.source(), &scopes);
            if let Some(filter) = &self.filter {
                memo.enter(filter_slot);
                if !filter.eval_bool_in(&inner, memo) {
                    rejected(row, &inner);
                    continue;
                }
            }
            let holds = body(&inner, budget, memo);
            match self.quantifier {
                Quantifier::Any if holds => return true,
                Quantifier::All if !holds => return false,
                Quantifier::AtLeast(wanted) if holds => {
                    hits += 1;
                    if hits >= wanted {
                        return true;
                    }
                }
                _ => {}
            }
        }
        if cut {
            budget.truncated = true;
        }
        match self.quantifier {
            Quantifier::Any => false,
            Quantifier::All => true,
            Quantifier::AtLeast(wanted) => hits >= wanted,
        }
    }
}
