//! The rule vocabulary: what content authors may write, generated from the schema.
//!
//! [`vocabulary`] reads a [`Schema`] and collects everything the rule language
//! accepts for it: the scopes, every table with its columns (type, whether rules
//! can read it, whether effects may write it, derived or relation), the declared
//! modifier keys with their caps, the built-in functions, the operators and the
//! input ceilings. [`Vocabulary::to_markdown`] renders it as the rule dictionary
//! document; a tool (`schema rules`, Phase 17) serialises the same data. The
//! output depends only on the schema and the crate, never on the clock or the
//! order content was loaded in, so a generated file can be checked in and diffed.

use crate::limits::{
    MAX_CALL_ARGS, MAX_EFFECT_NESTING, MAX_EFFECTS, MAX_NESTING, MAX_PATH_SEGMENTS,
    MAX_SCOPE_DEPTH, MAX_SCOPE_ROWS, MAX_SCOPE_VISITS, MAX_SOURCE_LEN, MAX_STRING_LEN,
    MAX_TREE_DEPTH, MAX_TRIGGER_NESTING, MAX_TRIGGER_NODES, MAX_WEIGHTED_OPTIONS,
};
use crate::schema::{ColumnRef, Schema, TableIx};

/// A scope: a name expressions start from, bound to a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeEntry {
    /// The name.
    pub name: String,
    /// The table it is bound to.
    pub table: String,
}

/// A column as rules see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnEntry {
    /// The column name.
    pub name: String,
    /// `Fx`, `Bool`, a row type such as ``row of `country` `` or `-` when rules cannot read the cell type.
    pub ty: String,
    /// Whether expressions can read it.
    pub readable: bool,
    /// Whether effects may write it.
    pub writable: bool,
    /// Whether it is recomputed from other state (an attribute), not stored.
    pub derived: bool,
    /// The table a relation column points at.
    pub relation: Option<String>,
}

/// A table and its columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableEntry {
    /// The table name.
    pub name: String,
    /// Columns in declaration order.
    pub columns: Vec<ColumnEntry>,
}

/// A declared modifier key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyEntry {
    /// The name.
    pub name: String,
    /// The table it applies to.
    pub target: String,
    /// Lower cap, if any.
    pub min: Option<String>,
    /// Upper cap, if any.
    pub max: Option<String>,
}

/// A built-in function of the expression language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionEntry {
    /// The name.
    pub name: &'static str,
    /// Call shape, e.g. `clamp(x, low, high)`.
    pub signature: &'static str,
    /// Result type.
    pub returns: &'static str,
    /// One-line meaning.
    pub description: &'static str,
    /// An expression that uses it and compiles against any schema with a scope
    /// (the tests compile every example).
    pub example: &'static str,
}

/// An operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperatorEntry {
    /// How it is written.
    pub symbol: &'static str,
    /// What it does and on which types.
    pub meaning: &'static str,
}

/// An input ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitEntry {
    /// The constant's name in [`limits`](crate::limits).
    pub name: &'static str,
    /// Its value.
    pub value: usize,
    /// What it bounds.
    pub meaning: &'static str,
}

/// Everything the rule language accepts for one schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vocabulary {
    /// Scopes, in declaration order.
    pub scopes: Vec<ScopeEntry>,
    /// Tables, sorted by name.
    pub tables: Vec<TableEntry>,
    /// Whether the schema declares its writable columns (otherwise every
    /// canonical column is writable).
    pub writes_declared: bool,
    /// Modifier keys, in declaration order.
    pub modifier_keys: Vec<KeyEntry>,
    /// Built-in functions, sorted by name.
    pub functions: Vec<FunctionEntry>,
    /// Operators, loosest binding first.
    pub operators: Vec<OperatorEntry>,
    /// Input ceilings.
    pub limits: Vec<LimitEntry>,
}

/// The built-in functions, sorted by name. The unit tests compile every example,
/// so this list cannot drift from the type checker.
pub const FUNCTIONS: &[FunctionEntry] = &[
    FunctionEntry {
        name: "abs",
        signature: "abs(x)",
        returns: "Fx",
        description: "Absolute value; the smallest number maps to the largest.",
        example: "abs(-3)",
    },
    FunctionEntry {
        name: "ceil",
        signature: "ceil(x)",
        returns: "Fx",
        description: "Rounds up to a whole number.",
        example: "ceil(2.1)",
    },
    FunctionEntry {
        name: "clamp",
        signature: "clamp(x, low, high)",
        returns: "Fx",
        description: "Limits x to the range low..high; high wins when low exceeds it.",
        example: "clamp(5, 0, 3)",
    },
    FunctionEntry {
        name: "day",
        signature: "day()",
        returns: "Fx",
        description: "Day of the month of the current tick, from 1.",
        example: "day() + 1",
    },
    FunctionEntry {
        name: "floor",
        signature: "floor(x)",
        returns: "Fx",
        description: "Rounds down to a whole number.",
        example: "floor(2.9)",
    },
    FunctionEntry {
        name: "had_event",
        signature: "had_event(\"id\", days)",
        returns: "Bool",
        description: "The event fired for the primary scope (scope 0) at most `days` days ago, today included.",
        example: "had_event(\"base:plague\", 30)",
    },
    FunctionEntry {
        name: "if",
        signature: "if(condition, then, otherwise)",
        returns: "Fx, Bool or row (the type of the branches)",
        description: "Only the chosen branch is evaluated; both branches have the same type.",
        example: "if(true, 1, 2)",
    },
    FunctionEntry {
        name: "max",
        signature: "max(a, b)",
        returns: "Fx",
        description: "The larger of two numbers.",
        example: "max(1, 2)",
    },
    FunctionEntry {
        name: "min",
        signature: "min(a, b)",
        returns: "Fx",
        description: "The smaller of two numbers.",
        example: "min(1, 2)",
    },
    FunctionEntry {
        name: "month",
        signature: "month()",
        returns: "Fx",
        description: "Month of the current tick, from 1.",
        example: "month() + 1",
    },
    FunctionEntry {
        name: "round",
        signature: "round(x)",
        returns: "Fx",
        description: "Rounds to the nearest whole number; halves go up.",
        example: "round(2.5)",
    },
    FunctionEntry {
        name: "sqrt",
        signature: "sqrt(x)",
        returns: "Fx",
        description: "Square root; zero for a negative number.",
        example: "sqrt(16)",
    },
    FunctionEntry {
        name: "tick",
        signature: "tick()",
        returns: "Fx",
        description: "The current simulation tick.",
        example: "tick() + 1",
    },
    FunctionEntry {
        name: "year",
        signature: "year()",
        returns: "Fx",
        description: "Calendar year of the current tick.",
        example: "year() - 1400",
    },
];

/// The operators, loosest binding first.
pub const OPERATORS: &[OperatorEntry] = &[
    OperatorEntry {
        symbol: "or",
        meaning: "Bool, short-circuit",
    },
    OperatorEntry {
        symbol: "and",
        meaning: "Bool, short-circuit",
    },
    OperatorEntry {
        symbol: "not x",
        meaning: "Bool negation",
    },
    OperatorEntry {
        symbol: "== != < <= > >=",
        meaning: "comparison of two numbers or two booleans; rows compare with `==` and `!=` only, and \"no row\" equals nothing",
    },
    OperatorEntry {
        symbol: "+ -",
        meaning: "number addition and subtraction (saturating)",
    },
    OperatorEntry {
        symbol: "* /",
        meaning: "number multiplication and division (saturating; division by zero is defined)",
    },
    OperatorEntry {
        symbol: "-x",
        meaning: "number negation",
    },
    OperatorEntry {
        symbol: "scope.column.column",
        meaning: "path: reads a column, following relation columns from the scope's row",
    },
];

fn limits() -> Vec<LimitEntry> {
    let entry = |name, value, meaning| LimitEntry {
        name,
        value,
        meaning,
    };
    vec![
        entry("MAX_SOURCE_LEN", MAX_SOURCE_LEN, "bytes in one expression"),
        entry(
            "MAX_NESTING",
            MAX_NESTING,
            "nesting of parentheses, `not` and unary `-`",
        ),
        entry(
            "MAX_TREE_DEPTH",
            MAX_TREE_DEPTH,
            "height of an expression tree",
        ),
        entry(
            "MAX_PATH_SEGMENTS",
            MAX_PATH_SEGMENTS,
            "segments in one path",
        ),
        entry("MAX_CALL_ARGS", MAX_CALL_ARGS, "arguments of one call"),
        entry(
            "MAX_STRING_LEN",
            MAX_STRING_LEN,
            "bytes in a string literal (an event id)",
        ),
        entry("MAX_EFFECTS", MAX_EFFECTS, "effects in one list"),
        entry(
            "MAX_EFFECT_NESTING",
            MAX_EFFECT_NESTING,
            "nesting of effect `if` blocks",
        ),
        entry(
            "MAX_TRIGGER_NESTING",
            MAX_TRIGGER_NESTING,
            "nesting of trigger blocks",
        ),
        entry(
            "MAX_TRIGGER_NODES",
            MAX_TRIGGER_NODES,
            "conditions and blocks in one trigger",
        ),
        entry(
            "MAX_SCOPE_DEPTH",
            MAX_SCOPE_DEPTH,
            "nesting of scope switches and scans",
        ),
        entry("MAX_SCOPE_ROWS", MAX_SCOPE_ROWS, "rows one scan fetches"),
        entry(
            "MAX_SCOPE_VISITS",
            MAX_SCOPE_VISITS,
            "rows all scans of one evaluation visit",
        ),
        entry(
            "MAX_WEIGHTED_OPTIONS",
            MAX_WEIGHTED_OPTIONS,
            "options in one weighted choice",
        ),
    ]
}

fn column_entry(schema: &Schema, table: TableIx, name: &str) -> Option<ColumnEntry> {
    let (meta, ty) = schema.column(table, name)?;
    let table_name = schema.table(table)?.name;
    Some(ColumnEntry {
        name: meta.name.to_string(),
        ty: ty.map_or_else(|| "-".to_string(), |ty| schema.ty_name(ty)),
        readable: ty.is_some(),
        writable: schema.is_writable(ColumnRef {
            table: table_name,
            column: meta.name,
        }),
        derived: meta.derived,
        relation: meta.relation.map(str::to_string),
    })
}

/// Collects the vocabulary of `schema`.
pub fn vocabulary(schema: &Schema) -> Vocabulary {
    let scopes = schema
        .scope_names()
        .enumerate()
        .map(|(index, name)| ScopeEntry {
            name: name.to_string(),
            table: schema
                .scope_table(index)
                .and_then(|table| schema.table(table))
                .map_or_else(String::new, |meta| meta.name.to_string()),
        })
        .collect();
    let mut tables: Vec<TableEntry> = (0..schema.table_count())
        .filter_map(|index| {
            let table = TableIx::try_from(index).ok()?;
            let meta = schema.table(table)?;
            Some(TableEntry {
                name: meta.name.to_string(),
                columns: meta
                    .columns
                    .iter()
                    .filter_map(|column| column_entry(schema, table, column.name))
                    .collect(),
            })
        })
        .collect();
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    let modifier_keys = schema
        .modifier_keys()
        .iter()
        .map(|key| KeyEntry {
            name: key.name.to_string(),
            target: key.target.to_string(),
            min: key.stacking.min.map(|value| value.to_string()),
            max: key.stacking.max.map(|value| value.to_string()),
        })
        .collect();
    Vocabulary {
        scopes,
        tables,
        writes_declared: schema.declares_writes(),
        modifier_keys,
        functions: FUNCTIONS.to_vec(),
        operators: OPERATORS.to_vec(),
        limits: limits(),
    }
}

fn yes(flag: bool) -> &'static str {
    if flag { "yes" } else { "-" }
}

impl Vocabulary {
    /// Renders the rule dictionary as Markdown. The text is deterministic: the
    /// same schema always yields the same bytes.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Rule vocabulary\n\n");
        out.push_str(
            "Generated from the schema; do not edit by hand. Rules are pure, total and typed: \
             an expression is a number (`Fx`), a `Bool` or a row of a table.\n\n",
        );

        out.push_str("## Scopes\n\n");
        out.push_str("Expressions start from a scope; each is bound to a table.\n\n");
        if self.scopes.is_empty() {
            out.push_str("None declared.\n\n");
        } else {
            out.push_str("| Scope | Table |\n|---|---|\n");
            for scope in &self.scopes {
                out.push_str(&format!("| `{}` | `{}` |\n", scope.name, scope.table));
            }
            out.push('\n');
        }

        out.push_str("## Tables\n\n");
        out.push_str(if self.writes_declared {
            "Effects may write only the columns marked writable (declared by the game).\n\n"
        } else {
            "No writable columns are declared: effects may write any canonical, non-derived column.\n\n"
        });
        for table in &self.tables {
            out.push_str(&format!("### `{}`\n\n", table.name));
            out.push_str("| Column | Type | Readable | Writable | Derived | Relation |\n");
            out.push_str("|---|---|---|---|---|---|\n");
            for column in &table.columns {
                out.push_str(&format!(
                    "| `{}` | {} | {} | {} | {} | {} |\n",
                    column.name,
                    column.ty,
                    yes(column.readable),
                    yes(column.writable),
                    yes(column.derived),
                    column
                        .relation
                        .as_ref()
                        .map_or_else(|| "-".to_string(), |target| format!("`{target}`")),
                ));
            }
            out.push('\n');
        }

        out.push_str("## Modifier keys\n\n");
        out.push_str(
            "Contributions to a key stack in a fixed order: flat amounts are added to the base, \
             all increases are summed into one factor `1 + sum`, each multiplier is then applied \
             in turn, and the caps clamp the result.\n\n",
        );
        if self.modifier_keys.is_empty() {
            out.push_str("None declared.\n\n");
        } else {
            out.push_str("| Key | Applies to | Lower cap | Upper cap |\n|---|---|---|---|\n");
            for key in &self.modifier_keys {
                out.push_str(&format!(
                    "| `{}` | `{}` | {} | {} |\n",
                    key.name,
                    key.target,
                    key.min.as_deref().unwrap_or("-"),
                    key.max.as_deref().unwrap_or("-"),
                ));
            }
            out.push('\n');
        }

        out.push_str("## Functions\n\n");
        out.push_str("| Call | Returns | Meaning | Example |\n|---|---|---|---|\n");
        for function in &self.functions {
            out.push_str(&format!(
                "| `{}` | {} | {} | `{}` |\n",
                function.signature, function.returns, function.description, function.example
            ));
        }
        out.push('\n');

        out.push_str("## Operators\n\nFrom the loosest binding to the tightest.\n\n");
        out.push_str("| Operator | Meaning |\n|---|---|\n");
        for operator in &self.operators {
            out.push_str(&format!(
                "| `{}` | {} |\n",
                operator.symbol, operator.meaning
            ));
        }
        out.push('\n');

        out.push_str("## Triggers and effects\n\n");
        out.push_str(
            "- A trigger is a `Bool` expression or a block: `all`, `any`, `not`, a scope switch \
             (`scope := row expression`) or a scan over the rows of a scope's table with a \
             quantifier (`any`, `all`, `at least n`) and an optional filter.\n\
             - An effect is `set target value`, `add target value` (numbers) or a conditional \
             block with `then` and `otherwise` lists. All effects of one list read the same state.\n\n",
        );

        out.push_str("## Limits\n\nInput ceilings checked before the expensive work starts.\n\n");
        out.push_str("| Limit | Value | Bounds |\n|---|---|---|\n");
        for limit in &self.limits {
            out.push_str(&format!(
                "| `{}` | {} | {} |\n",
                limit.name, limit.value, limit.meaning
            ));
        }
        out
    }
}
