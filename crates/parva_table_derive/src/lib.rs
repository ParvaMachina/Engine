//! `#[derive(Table)]` procedural macro (layer 0).
//!
//! The derive turns a row struct into a column table (ADR-007):
//!
//! ```ignore
//! #[derive(Table)]
//! #[table(name = "province", id = ProvinceId, kind = Static)]
//! struct Province {
//!     #[relation]
//!     owner: CountryId,
//!     population: Fx,
//!     #[save(skip)]
//!     #[derived]
//!     supply: Fx,
//! }
//! ```
//!
//! generates, next to the struct:
//!
//! - the typed generational id (`ProvinceId`, `index` + `generation`);
//! - the column table (`ProvinceTable`, one `parva_sim::Column` per field, a
//!   generational arena, and a reverse index per `#[relation]` field);
//! - `parva_sim::Table` and `parva_sim::Reflect` implementations: the
//!   canonical visitor that saves and hashes share, and the column metadata.
//!
//! Struct attribute `#[table(..)]`: `name = "..."` (required, lowercase
//! snake case), `id = Ident` (default `<Struct>Id`), `table = Ident` (default
//! `<Struct>Table`), `kind = Static | Dynamic` (default `Static`; only dynamic
//! tables get `remove`).
//!
//! Field attributes: `#[relation]` (the field is an id of another table; keep a
//! reverse index), `#[save(skip)]` (not saved, not hashed), `#[derived]`
//! (recomputed from other state; implies not saved, not hashed).
//!
//! Pair relations: `kind = Pair, key = (from, to)` (optionally `symmetric`) makes
//! the table a relation between two rows, unique by its two key columns. The
//! generated table has `find`, `get_pair`, `iter_from`, `upsert` and
//! `remove_pair` instead of `insert`, and key columns have no setters.
//!
//! History: `#[history(len = 120, every = "monthly")]` on a canonical column adds
//! a sibling `<name>_history` column of `parva_sim::Ring<T, 120>`, sampled by the
//! systems `parva_sim::history_systems` returns.
//!
//! Knowledge: `#[observed]` on a canonical column of a `kind = Static` table
//! keeps the column's recent past for delayed news (`parva_sim::knowledge`).
//! The derive generates, next to the table, the ordinary table `<name>_frames`
//! (row struct `<Struct>Frame`, `<Struct>FrameId`, `<Struct>FrameTable`) with
//! one column per observed column (a relation column as `parva_sim::RawRef`,
//! the raw id without the relation) and a `recorded` column; and implements
//! `parva_sim::Observed` for the table.
//!
//! Column keys: for every declared column the table type gets an associated
//! constant named after it in upper case (`ProvinceTable::OWNER`), an
//! `parva_sim::ObservedColumn` for an observed one and a `parva_sim::ColumnKey`
//! otherwise, and for every relation column a `parva_sim::RelationKey`
//! (`BY_OWNER`). Knowledge views read cells through them, without handing out
//! the table.
//!
//! Balances: `#[balance(unit = "..")]` or `#[balance(unit_by = "column")]` on an
//! `Fx` column, with `overdraft` and `lines` as options, makes it a balance of
//! the ledger (`parva_sim::ledger`): no setter and no `<column>_column_mut` are
//! generated, `<column>_cell(id)` names it for a posting, and the table
//! implements `parva_sim::ledger::BalanceTable`. `upsert` of a pair table leaves
//! the balances of an existing row alone. `#[balance(sealed)]` is for the
//! ledger's own tables: a column only the ledger writes.
//!
//! Fields of type `usize`, `isize`, `f32` or `f64` are rejected at compile time
//! (ADR-010). The crate root enforces the determinism rules of ADR-010 on its
//! own code too.

#![deny(clippy::float_arithmetic)]

mod expand;
mod parse;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Derives a column table, its id type and its reflection metadata.
/// See the [crate docs](crate).
#[proc_macro_derive(
    Table,
    attributes(table, relation, save, derived, history, observed, balance)
)]
pub fn derive_table(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match parse::parse(&input) {
        Ok(table) => expand::expand(&table).into(),
        Err(error) => error.to_compile_error().into(),
    }
}
