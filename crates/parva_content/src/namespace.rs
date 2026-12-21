//! Layer namespaces (ADR-017, tasarım k).
//!
//! A layer may declare a namespace in its manifest, `layer.jsonc` at the layer
//! root:
//!
//! ```jsonc
//! { "namespace": "test_mod" }
//! ```
//!
//! Every definition the layer adds then gets the id `test_mod:<id>`, so mods
//! cannot collide with each other or with the base. A layer without a manifest
//! (the base, and every layer written before namespaces existed) has no
//! namespace: its ids are bare, exactly as before, and so are the content
//! fingerprints of such content.
//!
//! # Resolution
//!
//! - A qualified id (`ns:id`) is used as written.
//! - A bare id written in a layer with a namespace is looked up in that
//!   namespace first, then among the bare ids (the base). This holds for the
//!   target of `replace`, `patch` and `remove`, and for `extends`.
//! - A bare reference inside a definition resolves relative to the namespace of
//!   *that definition's id*: `ns:id` first, then `id`. A definition that
//!   belongs to the base (including a base definition a mod patched) therefore
//!   cannot name a mod's definitions by their bare id; a patch that wants to
//!   reference one writes the qualified id.
//! - A layer can only `add` into its own namespace.
//!
//! A manifest without a `namespace` key (`{}`) declares nothing: the layer
//! keeps bare ids.
//!
//! Qualified ids are at most [`Limits::max_id_len`] bytes long (reference
//! fields are limited to that by their schema), so a long namespace leaves less
//! room for the id.

use std::collections::BTreeMap;

use crate::diag::{Code, Diagnostic, Diagnostics, Location, SourceMap, Span};
use crate::jsonc;
use crate::limits::{Limits, MAX_NAMESPACE_LEN};
use crate::schema::is_valid_identifier;
use crate::vfs::RawFile;

/// The manifest file name, at the root of a layer.
pub(crate) const MANIFEST_FILE: &str = "layer.jsonc";

/// The namespace an id is qualified with: `Some("m")` for `m:thing`.
pub fn namespace_of(id: &str) -> Option<&str> {
    id.split_once(':').map(|(namespace, _)| namespace)
}

/// The id without its namespace: `thing` for `m:thing` and for `thing`.
pub fn local_id(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, local)| local)
}

/// `namespace:local`.
pub(crate) fn qualify(namespace: &str, local: &str) -> String {
    format!("{namespace}:{local}")
}

/// Whether `text` is a bare identifier or `identifier:identifier`, at most
/// `max_len` bytes in all.
pub(crate) fn is_valid_qualified(text: &str, max_len: usize) -> bool {
    if text.len() > max_len {
        return false;
    }
    match text.split_once(':') {
        Some((namespace, local)) => {
            is_valid_identifier(namespace, MAX_NAMESPACE_LEN) && is_valid_identifier(local, max_len)
        }
        None => is_valid_identifier(text, max_len),
    }
}

/// Reads the manifest `file` of layer `layer`. Returns the namespace it declares.
///
/// `claimed` maps the namespaces taken so far to where they were declared.
pub(crate) fn read_manifest(
    file: &RawFile,
    display: &str,
    sources: &mut SourceMap,
    limits: &Limits,
    claimed: &mut BTreeMap<String, Option<Location>>,
    diagnostics: &mut Diagnostics,
) -> Option<String> {
    let Ok(text) = String::from_utf8(file.bytes.clone()) else {
        diagnostics.push(Diagnostic::error(
            Code::ENCODING,
            format!("{display}: the file is not valid UTF-8"),
        ));
        return None;
    };
    let id = sources.add(display, text);
    let root = match jsonc::parse(sources.text(id).unwrap_or_default(), id, limits) {
        Ok(root) => root,
        Err(issues) => {
            for issue in issues {
                diagnostics.push(
                    Diagnostic::error(issue.code, issue.message)
                        .at(sources.location_at(id, issue.offset)),
                );
            }
            return None;
        }
    };
    let manifest_error =
        |diagnostics: &mut Diagnostics, span: Span, message: String, help: Option<String>| {
            let mut diagnostic =
                Diagnostic::error(Code::MANIFEST, message).at(sources.location(span));
            if let Some(help) = help {
                diagnostic = diagnostic.with_help(help);
            }
            diagnostics.push(diagnostic);
        };
    let Some(members) = root.members() else {
        manifest_error(
            diagnostics,
            root.span,
            format!("a layer manifest is an object, found {}", root.type_name()),
            Some("write `{ \"namespace\": \"my_mod\" }`".to_string()),
        );
        return None;
    };
    let mut ok = true;
    for member in members {
        if member.key != "namespace" {
            let help = diagnostics
                .suggest(&member.key, ["namespace"])
                .map(|near| format!("did you mean `{near}`?"))
                .unwrap_or_else(|| "a layer manifest has one key, `namespace`".to_string());
            manifest_error(
                diagnostics,
                member.key_span,
                format!("unknown key `{}` in a layer manifest", member.key),
                Some(help),
            );
            ok = false;
        }
    }
    let node = root.get("namespace")?;
    let Some(name) = node.as_str() else {
        manifest_error(
            diagnostics,
            node.span,
            format!("`namespace` must be a string, found {}", node.type_name()),
            None,
        );
        return None;
    };
    if !is_valid_identifier(name, MAX_NAMESPACE_LEN) || name == "base" {
        manifest_error(
            diagnostics,
            node.span,
            format!("`{name}` is not a valid namespace"),
            Some(format!(
                "namespaces are lowercase letters, digits and `_`, start with a letter, have at most {MAX_NAMESPACE_LEN} characters and are not `base`"
            )),
        );
        return None;
    }
    let here = sources.location(node.span);
    if let Some(first) = claimed.get(name) {
        diagnostics.push(
            Diagnostic::error(
                Code::NAMESPACE_CONFLICT,
                format!("namespace `{name}` is already claimed by another layer"),
            )
            .at(here)
            .with_help("give each layer its own namespace")
            .with_related("first claimed here", first.clone()),
        );
        return None;
    }
    claimed.insert(name.to_string(), here);
    ok.then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_split_into_namespace_and_local_part() {
        assert_eq!(namespace_of("m:thing"), Some("m"));
        assert_eq!(namespace_of("thing"), None);
        assert_eq!(local_id("m:thing"), "thing");
        assert_eq!(local_id("thing"), "thing");
        assert_eq!(qualify("m", "thing"), "m:thing");
    }

    #[test]
    fn qualified_ids_are_two_identifiers() {
        assert!(is_valid_qualified("thing", 64));
        assert!(is_valid_qualified("m:thing", 64));
        assert!(!is_valid_qualified("m:", 64));
        assert!(!is_valid_qualified(":thing", 64));
        assert!(!is_valid_qualified("a:b:c", 64));
        assert!(!is_valid_qualified("M:thing", 64));
        assert!(!is_valid_qualified("m:thing", 5));
    }
}
