//! Parsing and validation of the derive input.

use syn::spanned::Spanned;
use syn::{
    Data, DeriveInput, Error, Fields, GenericArgument, Ident, LitStr, PathArguments, Result, Type,
    Visibility,
};

/// Whether rows can be removed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Static,
    Dynamic,
}

pub(crate) struct FieldInput {
    pub ident: Ident,
    pub ty: Type,
    pub relation: bool,
    pub derived: bool,
    /// Part of the canonical state (saved and hashed).
    pub canonical: bool,
}

pub(crate) struct TableInput {
    pub row: Ident,
    pub vis: Visibility,
    pub name: String,
    pub id: Ident,
    pub table: Ident,
    pub kind: Kind,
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
                    _ => {
                        return Err(Error::new(
                            value.span(),
                            "`kind` must be `Static` or `Dynamic`",
                        ));
                    }
                };
            } else {
                return Err(
                    meta.error("unknown `table` option; expected `name`, `id`, `table` or `kind`")
                );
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

    Ok(TableInput {
        row,
        vis: input.vis.clone(),
        name,
        id,
        table,
        kind,
        fields,
    })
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
    for attr in &field.attrs {
        if attr.path().is_ident("relation") {
            attr.meta.require_path_only()?;
            relation = true;
        } else if attr.path().is_ident("derived") {
            attr.meta.require_path_only()?;
            derived = true;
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
    Ok(FieldInput {
        ident,
        ty: field.ty.clone(),
        relation,
        derived,
        canonical: !(derived || skip),
    })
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
