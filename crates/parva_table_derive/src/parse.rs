//! Parsing and validation of the derive input.

use syn::spanned::Spanned;
use syn::{
    Data, DeriveInput, Error, Fields, GenericArgument, Ident, LitInt, LitStr, PathArguments,
    Result, Token, Type, Visibility, parenthesized, parse_quote,
};

/// Whether rows can be removed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Static,
    Dynamic,
    /// A relation between two rows, unique by its two key columns.
    Pair,
}

/// How often a history ring is sampled.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Every {
    Daily,
    Monthly,
    Yearly,
}

impl Every {
    pub fn name(self) -> &'static str {
        match self {
            Every::Daily => "daily",
            Every::Monthly => "monthly",
            Every::Yearly => "yearly",
        }
    }

    pub fn variant(self) -> &'static str {
        match self {
            Every::Daily => "Daily",
            Every::Monthly => "Monthly",
            Every::Yearly => "Yearly",
        }
    }
}

/// `#[history(len = .., every = "..")]` on a declared column.
#[derive(Clone, Copy)]
pub(crate) struct HistoryAttr {
    pub len: u32,
    pub every: Every,
}

/// Where a column of the table comes from.
pub(crate) enum Origin {
    /// A field of the row struct.
    Declared { history: Option<HistoryAttr> },
    /// The ring the derive adds for the history of `source`.
    History {
        source: Ident,
        value_ty: Box<Type>,
        attr: HistoryAttr,
    },
}

/// Which unit a balance counts.
pub(crate) enum UnitAttr {
    /// `unit = "name"`: the whole column counts one unit.
    Named(LitStr),
    /// `unit_by = "column"`: each row's unit is read from another column.
    By(Ident),
}

/// `#[balance(..)]` on a column: it has no setter and changes only by the
/// ledger.
pub(crate) enum BalanceAttr {
    /// A balance of the game.
    Account {
        unit: UnitAttr,
        overdraft: bool,
        lines: bool,
    },
    /// `sealed`: a column of the ledger's own tables.
    Sealed,
}

pub(crate) struct FieldInput {
    pub ident: Ident,
    pub ty: Type,
    pub relation: bool,
    pub derived: bool,
    /// Part of the canonical state (saved and hashed).
    pub canonical: bool,
    /// `#[observed]`: the column's recent past is kept in the frames table.
    pub observed: bool,
    /// `#[balance(..)]`.
    pub balance: Option<BalanceAttr>,
    pub origin: Origin,
}

impl FieldInput {
    /// Whether the column is a field of the row struct (not a generated ring).
    pub fn is_declared(&self) -> bool {
        matches!(self.origin, Origin::Declared { .. })
    }
}

/// The key of a pair table.
pub(crate) struct PairInput {
    pub first: Ident,
    pub second: Ident,
    pub symmetric: bool,
}

pub(crate) struct TableInput {
    pub row: Ident,
    pub vis: Visibility,
    pub name: String,
    pub id: Ident,
    pub table: Ident,
    pub kind: Kind,
    pub pair: Option<PairInput>,
    /// Every column: the declared ones, then the generated history rings.
    pub fields: Vec<FieldInput>,
}

/// Types whose width or arithmetic differs between platforms (ADR-010).
const FORBIDDEN: &[(&str, &str)] = &[
    (
        "usize",
        "`usize` has a platform-dependent width and is not allowed in simulation state; use `u32` or `u64`",
    ),
    (
        "isize",
        "`isize` has a platform-dependent width and is not allowed in simulation state; use `i32` or `i64`",
    ),
    (
        "f32",
        "floating point is not allowed in simulation state; use `parva_det::Fx`",
    ),
    (
        "f64",
        "floating point is not allowed in simulation state; use `parva_det::Fx`",
    ),
];

pub(crate) fn parse(input: &DeriveInput) -> Result<TableInput> {
    if !input.generics.params.is_empty() {
        return Err(Error::new(
            input.generics.span(),
            "`#[derive(Table)]` does not support generic structs",
        ));
    }
    let Data::Struct(data) = &input.data else {
        return Err(Error::new(
            input.ident.span(),
            "`#[derive(Table)]` only supports structs",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(Error::new(
            input.ident.span(),
            "`#[derive(Table)]` needs a struct with named fields",
        ));
    };
    if named.named.is_empty() {
        return Err(Error::new(
            input.ident.span(),
            "a table needs at least one column",
        ));
    }

    let mut name: Option<String> = None;
    let mut id: Option<Ident> = None;
    let mut table: Option<Ident> = None;
    let mut kind = Kind::Static;
    let mut key: Option<(Ident, Ident)> = None;
    let mut symmetric = false;
    let mut seen_table_attr = false;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("table")) {
        seen_table_attr = true;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                let value: LitStr = meta.value()?.parse()?;
                validate_name(&value)?;
                name = Some(value.value());
            } else if meta.path.is_ident("id") {
                id = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("table") {
                table = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("kind") {
                let value: Ident = meta.value()?.parse()?;
                kind = match value.to_string().as_str() {
                    "Static" => Kind::Static,
                    "Dynamic" => Kind::Dynamic,
                    "Pair" => Kind::Pair,
                    _ => {
                        return Err(Error::new(
                            value.span(),
                            "`kind` must be `Static`, `Dynamic` or `Pair`",
                        ));
                    }
                };
            } else if meta.path.is_ident("key") {
                let content;
                let value = meta.value()?;
                parenthesized!(content in value);
                let first: Ident = content.parse()?;
                content.parse::<Token![,]>()?;
                let second: Ident = content.parse()?;
                if content.peek(Token![,]) {
                    content.parse::<Token![,]>()?;
                }
                if !content.is_empty() {
                    return Err(content.error("a pair key has exactly two columns"));
                }
                key = Some((first, second));
            } else if meta.path.is_ident("symmetric") {
                symmetric = true;
            } else {
                return Err(meta.error(
                    "unknown `table` option; expected `name`, `id`, `table`, `kind`, `key` or `symmetric`",
                ));
            }
            Ok(())
        })?;
    }
    if !seen_table_attr {
        return Err(Error::new(
            input.ident.span(),
            "missing `#[table(name = \"...\")]` attribute",
        ));
    }
    let name = name
        .ok_or_else(|| Error::new(input.ident.span(), "`#[table(..)]` needs `name = \"...\"`"))?;

    let row = input.ident.clone();
    let id = id.unwrap_or_else(|| Ident::new(&format!("{row}Id"), row.span()));
    let table = table.unwrap_or_else(|| Ident::new(&format!("{row}Table"), row.span()));
    for generated in [&id, &table] {
        if *generated == row {
            return Err(Error::new(
                generated.span(),
                "generated type name clashes with the row struct",
            ));
        }
    }
    if id == table {
        return Err(Error::new(
            id.span(),
            "`id` and `table` must be different types",
        ));
    }

    let mut fields = Vec::with_capacity(named.named.len());
    for field in &named.named {
        let Some(ident) = field.ident.clone() else {
            continue;
        };
        if ident.to_string().starts_with("__") {
            return Err(Error::new(
                ident.span(),
                "column names starting with `__` are reserved",
            ));
        }
        check_type(&field.ty)?;
        fields.push(parse_field(ident, field)?);
    }

    check_observed(kind, &fields)?;
    let pair = parse_pair(&input.ident, kind, key, symmetric, &fields)?;
    check_balances(pair.as_ref(), &fields)?;
    add_history_rings(&mut fields)?;

    Ok(TableInput {
        row,
        vis: input.vis.clone(),
        name,
        id,
        table,
        kind,
        pair,
        fields,
    })
}

/// Checks the `key` and `symmetric` options against the table kind and fields.
fn parse_pair(
    table: &Ident,
    kind: Kind,
    key: Option<(Ident, Ident)>,
    symmetric: bool,
    fields: &[FieldInput],
) -> Result<Option<PairInput>> {
    if kind != Kind::Pair {
        if let Some((first, _)) = key {
            return Err(Error::new(
                first.span(),
                "`key` is only valid with `kind = Pair`",
            ));
        }
        if symmetric {
            return Err(Error::new(
                table.span(),
                "`symmetric` is only valid with `kind = Pair`",
            ));
        }
        return Ok(None);
    }
    let Some((first, second)) = key else {
        return Err(Error::new(
            table.span(),
            "a pair table needs `key = (first, second)` naming its two key columns",
        ));
    };
    if first == second {
        return Err(Error::new(
            second.span(),
            "the two key columns of a pair must be different columns",
        ));
    }
    for column in [&first, &second] {
        let Some(field) = fields.iter().find(|field| field.ident == *column) else {
            return Err(Error::new(
                column.span(),
                format!("`{column}` is not a column of this table"),
            ));
        };
        if !field.canonical {
            return Err(Error::new(
                column.span(),
                "a pair key column is authoritative state and cannot be `#[derived]` or `#[save(skip)]`",
            ));
        }
        if matches!(field.origin, Origin::Declared { history: Some(_) }) {
            return Err(Error::new(
                column.span(),
                "a pair key column cannot have a `#[history]`: its value never changes",
            ));
        }
    }
    Ok(Some(PairInput {
        first,
        second,
        symmetric,
    }))
}

/// The column the frames table adds beside the observed ones: whether the row
/// existed when a frame was recorded.
pub(crate) const RECORDED_COLUMN: &str = "recorded";

/// Frames are addressed by row slot, so only a table whose slots never change
/// owner can be observed.
fn check_observed(kind: Kind, fields: &[FieldInput]) -> Result<()> {
    for field in fields.iter().filter(|field| field.observed) {
        if kind != Kind::Static {
            return Err(Error::new(
                field.ident.span(),
                "`#[observed]` needs a `kind = Static` table: a frame is addressed by row slot, and a freed slot of a dynamic or pair table is given to another row",
            ));
        }
        if field.ident == RECORDED_COLUMN {
            return Err(Error::new(
                field.ident.span(),
                format!(
                    "`{RECORDED_COLUMN}` is the name of a column of the frames table; rename the observed column"
                ),
            ));
        }
    }
    Ok(())
}

/// A balance is not a pair key, and the column its unit is read from is a saved
/// column that is no balance itself.
fn check_balances(pair: Option<&PairInput>, fields: &[FieldInput]) -> Result<()> {
    for field in fields {
        let Some(balance) = &field.balance else {
            continue;
        };
        if pair.is_some_and(|pair| pair.first == field.ident || pair.second == field.ident) {
            return Err(Error::new(
                field.ident.span(),
                "a pair key column cannot be a `#[balance]`",
            ));
        }
        let BalanceAttr::Account {
            unit: UnitAttr::By(column),
            ..
        } = balance
        else {
            continue;
        };
        let Some(unit) = fields.iter().find(|other| other.ident == *column) else {
            return Err(Error::new(
                column.span(),
                format!("`{column}` is not a column of this table"),
            ));
        };
        if !unit.canonical || unit.balance.is_some() {
            return Err(Error::new(
                column.span(),
                "the `unit_by` column must be saved state and not a `#[balance]`",
            ));
        }
    }
    Ok(())
}

/// Appends the `<column>_history` ring of every `#[history]` column.
fn add_history_rings(fields: &mut Vec<FieldInput>) -> Result<()> {
    let mut rings = Vec::new();
    for field in fields.iter() {
        let Origin::Declared {
            history: Some(attr),
        } = field.origin
        else {
            continue;
        };
        let ident = Ident::new(&format!("{}_history", field.ident), field.ident.span());
        if fields.iter().any(|other| other.ident == ident) {
            return Err(Error::new(
                ident.span(),
                format!(
                    "`{ident}` is the name of the history ring of `{}`; rename the column",
                    field.ident
                ),
            ));
        }
        let value_ty = Box::new(field.ty.clone());
        let len = proc_macro2::Literal::usize_unsuffixed(attr.len as usize);
        let ty: Type = parse_quote!(::parva_sim::Ring<#value_ty, #len>);
        rings.push(FieldInput {
            ident,
            ty,
            relation: false,
            derived: false,
            canonical: true,
            observed: false,
            balance: None,
            origin: Origin::History {
                source: field.ident.clone(),
                value_ty,
                attr,
            },
        });
    }
    fields.extend(rings);
    Ok(())
}

fn validate_name(value: &LitStr) -> Result<()> {
    let text = value.value();
    let valid = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !text.starts_with(|c: char| c.is_ascii_digit());
    if valid {
        Ok(())
    } else {
        Err(Error::new(
            value.span(),
            "table name must be lowercase snake case (`[a-z_][a-z0-9_]*`)",
        ))
    }
}

fn parse_field(ident: Ident, field: &syn::Field) -> Result<FieldInput> {
    let mut relation = false;
    let mut derived = false;
    let mut skip = false;
    let mut observed = false;
    let mut history: Option<HistoryAttr> = None;
    let mut balance: Option<BalanceAttr> = None;
    for attr in &field.attrs {
        if attr.path().is_ident("relation") {
            attr.meta.require_path_only()?;
            relation = true;
        } else if attr.path().is_ident("derived") {
            attr.meta.require_path_only()?;
            derived = true;
        } else if attr.path().is_ident("observed") {
            attr.meta.require_path_only()?;
            observed = true;
        } else if attr.path().is_ident("history") {
            if history.is_some() {
                return Err(Error::new(attr.span(), "duplicate `#[history]`"));
            }
            history = Some(parse_history(attr)?);
        } else if attr.path().is_ident("balance") {
            if balance.is_some() {
                return Err(Error::new(attr.span(), "duplicate `#[balance]`"));
            }
            balance = Some(parse_balance(attr)?);
        } else if attr.path().is_ident("save") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("skip") {
                    skip = true;
                    Ok(())
                } else {
                    Err(meta.error("unknown `save` option; expected `skip`"))
                }
            })?;
        }
    }
    if relation && (derived || skip) {
        return Err(Error::new(
            ident.span(),
            "a `#[relation]` column is authoritative state and cannot be `#[derived]` or `#[save(skip)]`",
        ));
    }
    if history.is_some() && (derived || skip) {
        return Err(Error::new(
            ident.span(),
            "a `#[history]` column must be authoritative state: sampling a `#[derived]` or `#[save(skip)]` column would make the saved history depend on a value that is not saved",
        ));
    }
    if observed && (derived || skip) {
        return Err(Error::new(
            ident.span(),
            "an `#[observed]` column must be authoritative state: framing a `#[derived]` or `#[save(skip)]` column would make the saved frames depend on a value that is not saved",
        ));
    }
    if balance.is_some() && (relation || derived || skip) {
        return Err(Error::new(
            ident.span(),
            "a `#[balance]` column must be saved state: not `#[relation]`, `#[derived]` or `#[save(skip)]`",
        ));
    }
    if matches!(balance, Some(BalanceAttr::Account { .. })) && !is_fx(&field.ty) {
        return Err(Error::new(
            field.ty.span(),
            "a `#[balance]` column holds a `parva_det::Fx`",
        ));
    }
    Ok(FieldInput {
        ident,
        ty: field.ty.clone(),
        relation,
        derived,
        canonical: !(derived || skip),
        observed,
        balance,
        origin: Origin::Declared { history },
    })
}

/// Whether `ty` is written as `Fx`, by whatever path.
fn is_fx(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Fx"),
        Type::Paren(paren) => is_fx(&paren.elem),
        Type::Group(group) => is_fx(&group.elem),
        _ => false,
    }
}

fn parse_balance(attr: &syn::Attribute) -> Result<BalanceAttr> {
    const OPTIONS: &str = "`#[balance(..)]` takes `unit = \"..\"` or `unit_by = \"..\"`, then `overdraft` and `lines`";
    let mut units: Vec<UnitAttr> = Vec::new();
    let mut overdraft = false;
    let mut lines = false;
    let mut sealed = false;
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Err(Error::new(attr.span(), OPTIONS));
    }
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("unit") {
            let value: LitStr = meta.value()?.parse()?;
            validate_name(&value)?;
            units.push(UnitAttr::Named(value));
        } else if meta.path.is_ident("unit_by") {
            let value: LitStr = meta.value()?.parse()?;
            units.push(UnitAttr::By(value.parse()?));
        } else if meta.path.is_ident("overdraft") {
            overdraft = true;
        } else if meta.path.is_ident("lines") {
            lines = true;
        } else if meta.path.is_ident("sealed") {
            sealed = true;
        } else {
            return Err(meta.error(OPTIONS));
        }
        Ok(())
    })?;
    if sealed {
        if !units.is_empty() || overdraft || lines {
            return Err(Error::new(
                attr.span(),
                "`sealed` takes no other `#[balance]` option",
            ));
        }
        return Ok(BalanceAttr::Sealed);
    }
    let mut units = units.into_iter();
    match (units.next(), units.next()) {
        (Some(unit), None) => Ok(BalanceAttr::Account {
            unit,
            overdraft,
            lines,
        }),
        _ => Err(Error::new(
            attr.span(),
            "`#[balance(..)]` needs exactly one of `unit` and `unit_by`",
        )),
    }
}

fn parse_history(attr: &syn::Attribute) -> Result<HistoryAttr> {
    let mut len: Option<u32> = None;
    let mut every: Option<Every> = None;
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("len") {
            let value: LitInt = meta.value()?.parse()?;
            let parsed: u32 = value.base10_parse()?;
            if !(1..=65_535).contains(&parsed) {
                return Err(Error::new(
                    value.span(),
                    "`len` must be between 1 and 65535",
                ));
            }
            len = Some(parsed);
        } else if meta.path.is_ident("every") {
            let value: LitStr = meta.value()?.parse()?;
            every = Some(match value.value().as_str() {
                "daily" => Every::Daily,
                "monthly" => Every::Monthly,
                "yearly" => Every::Yearly,
                _ => {
                    return Err(Error::new(
                        value.span(),
                        "`every` must be \"daily\", \"monthly\" or \"yearly\"",
                    ));
                }
            });
        } else {
            return Err(meta.error("unknown `history` option; expected `len` or `every`"));
        }
        Ok(())
    })?;
    match (len, every) {
        (Some(len), Some(every)) => Ok(HistoryAttr { len, every }),
        _ => Err(Error::new(
            attr.span(),
            "`#[history(len = .., every = \"..\")]` needs both `len` and `every`",
        )),
    }
}

/// Rejects forbidden types anywhere inside `ty`.
fn check_type(ty: &Type) -> Result<()> {
    match ty {
        Type::Path(path) => {
            if let Some(qself) = &path.qself {
                check_type(&qself.ty)?;
            }
            for segment in &path.path.segments {
                if let Some((_, message)) = FORBIDDEN
                    .iter()
                    .find(|(forbidden, _)| segment.ident == forbidden)
                {
                    return Err(Error::new(segment.ident.span(), *message));
                }
                match &segment.arguments {
                    PathArguments::AngleBracketed(args) => {
                        for arg in &args.args {
                            if let GenericArgument::Type(inner) = arg {
                                check_type(inner)?;
                            }
                        }
                    }
                    PathArguments::Parenthesized(args) => {
                        for inner in &args.inputs {
                            check_type(inner)?;
                        }
                    }
                    PathArguments::None => {}
                }
            }
            Ok(())
        }
        Type::Array(array) => check_type(&array.elem),
        Type::Slice(slice) => check_type(&slice.elem),
        Type::Reference(reference) => check_type(&reference.elem),
        Type::Paren(paren) => check_type(&paren.elem),
        Type::Group(group) => check_type(&group.elem),
        Type::Tuple(tuple) => tuple.elems.iter().try_for_each(check_type),
        _ => Ok(()),
    }
}
