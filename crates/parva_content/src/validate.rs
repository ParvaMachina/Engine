//! Schema validation with diagnostics an author can act on.
//!
//! A merged definition is checked against its kind's JSON Schema. The
//! `jsonschema` errors are translated into stable codes and positioned on the
//! offending value through the [`Node`] tree, so a missing field points at the
//! object that lacks it and a wrong type at the value itself:
//!
//! | Schema failure | Code |
//! |---|---|
//! | `required` | `content.missing_field` |
//! | `type` | `content.wrong_type` |
//! | `additionalProperties` | `content.unknown_field` |
//! | `enum`, `const`, ranges, lengths, patterns, any other | `content.invalid_value` |
//!
//! Typos get a suggestion: a missing field that has a near-miss among the
//! unknown keys, an unknown field close to a declared one, an enum value close
//! to an allowed one.

use jsonschema::error::{TypeKind, ValidationError, ValidationErrorKind};
use serde_json::Value;

use crate::diag::{Code, Diagnostic, Diagnostics, Location, SourceMap};
use crate::jsonc::Node;
use crate::schema::Kind;
use crate::walk::properties_at;

/// Most unknown fields reported for one object (each costs a lookup and a suggestion).
const MAX_UNEXPECTED_REPORTED: usize = 8;

/// Most schema errors reported for one definition.
const MAX_ERRORS_PER_DEFINITION: usize = 32;

/// Validates `data` (the JSON form of `node`) against `kind`; returns whether
/// it is valid.
pub(crate) fn validate(
    kind: &Kind,
    node: &Node,
    data: &Value,
    label: &str,
    sources: &SourceMap,
    diagnostics: &mut Diagnostics,
) -> bool {
    let context = Context {
        kind,
        node,
        data,
        label,
        sources,
    };
    let mut valid = true;
    for error in kind
        .validator
        .iter_errors(data)
        .take(MAX_ERRORS_PER_DEFINITION)
    {
        valid = false;
        context.report(&error, diagnostics);
    }
    valid
}

struct Context<'a> {
    kind: &'a Kind,
    node: &'a Node,
    data: &'a Value,
    label: &'a str,
    sources: &'a SourceMap,
}

fn depth(error: &ValidationError<'_>) -> usize {
    error.instance_path().as_str().matches('/').count()
}

fn describe_type(kind: &TypeKind) -> String {
    match kind {
        TypeKind::Single(single) => single.to_string(),
        TypeKind::Multiple(set) => set
            .into_iter()
            .map(|single| single.to_string())
            .collect::<Vec<_>>()
            .join(" or "),
    }
}

/// At most 120 characters of `text`.
fn truncate(text: &str) -> String {
    if text.chars().count() > 120 {
        format!("{}...", text.chars().take(120).collect::<String>())
    } else {
        text.to_string()
    }
}

fn show(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 40 {
        format!("{}...", text.chars().take(40).collect::<String>())
    } else {
        text
    }
}

impl Context<'_> {
    fn location(&self, pointer: &str) -> Option<Location> {
        self.sources.location(self.node.nearest(pointer).span)
    }

    fn push(
        &self,
        diagnostics: &mut Diagnostics,
        code: Code,
        location: Option<Location>,
        message: String,
        help: Option<String>,
    ) {
        let mut diagnostic =
            Diagnostic::error(code, format!("{}: {message}", self.label)).at(location);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        diagnostics.push(diagnostic);
    }

    fn report(&self, error: &ValidationError<'_>, diagnostics: &mut Diagnostics) {
        let pointer = error.instance_path().as_str().to_string();
        match error.kind() {
            ValidationErrorKind::Required { property } => {
                let name = property.as_str().unwrap_or("?");
                let allowed = properties_at(&self.kind.schema, self.data, &pointer);
                let unknown: Vec<&str> = self
                    .data
                    .pointer(&pointer)
                    .and_then(Value::as_object)
                    .map(|map| {
                        map.keys()
                            .map(String::as_str)
                            .filter(|key| !allowed.iter().any(|name| name == key))
                            .collect()
                    })
                    .unwrap_or_default();
                let help = match diagnostics.suggest(name, unknown) {
                    Some(found) => format!("`{found}` looks like a misspelling of `{name}`"),
                    None => format!("add the field `\"{name}\"`"),
                };
                self.push(
                    diagnostics,
                    Code::MISSING_FIELD,
                    self.location(&pointer),
                    format!("missing required field `{name}`"),
                    Some(help),
                );
            }
            ValidationErrorKind::Type { kind } => {
                let found = self
                    .node
                    .at_pointer(&pointer)
                    .map_or("a value", Node::type_name);
                self.push(
                    diagnostics,
                    Code::WRONG_TYPE,
                    self.location(&pointer),
                    format!("expected {}, found {found}", describe_type(kind)),
                    None,
                );
            }
            ValidationErrorKind::AdditionalProperties { unexpected } => {
                let allowed = properties_at(&self.kind.schema, self.data, &pointer);
                for key in unexpected.iter().take(MAX_UNEXPECTED_REPORTED) {
                    let at = self
                        .node
                        .at_pointer(&pointer)
                        .and_then(|object| object.member(key))
                        .and_then(|member| self.sources.location(member.key_span))
                        .or_else(|| self.location(&pointer));
                    let help = match diagnostics.suggest(key, allowed.iter().map(String::as_str)) {
                        Some(near) => format!("did you mean `{near}`?"),
                        None if allowed.is_empty() => "this object takes no fields".to_string(),
                        None => format!("valid fields: {}", allowed.join(", ")),
                    };
                    self.push(
                        diagnostics,
                        Code::UNKNOWN_FIELD,
                        at,
                        format!("unknown field `{key}`"),
                        Some(help),
                    );
                }
            }
            ValidationErrorKind::Enum { options } => {
                let value = self.data.pointer(&pointer).cloned().unwrap_or(Value::Null);
                let choices: Vec<Value> = options.as_array().cloned().unwrap_or_default();
                self.report_choice(diagnostics, &pointer, &value, &choices);
            }
            ValidationErrorKind::AnyOf { context }
            | ValidationErrorKind::OneOfNotValid { context } => {
                self.report_alternatives(error, context, diagnostics);
            }
            ValidationErrorKind::OneOfMultipleValid { .. } => self.push(
                diagnostics,
                Code::INVALID_VALUE,
                self.location(&pointer),
                "the value matches more than one variant".to_string(),
                None,
            ),
            // The library's own text quotes the offending value; a megabyte of
            // content must not become a megabyte of message.
            ValidationErrorKind::MaxLength { limit } => self.push(
                diagnostics,
                Code::INVALID_VALUE,
                self.location(&pointer),
                format!("the text is longer than {limit} characters"),
                None,
            ),
            ValidationErrorKind::MinLength { limit } => self.push(
                diagnostics,
                Code::INVALID_VALUE,
                self.location(&pointer),
                format!("the text is shorter than {limit} characters"),
                None,
            ),
            other => self.push(
                diagnostics,
                Code::INVALID_VALUE,
                self.location(&pointer),
                format!(
                    "the value violates the schema keyword `{}`",
                    other.keyword()
                ),
                Some(truncate(&error.to_string())),
            ),
        }
    }

    fn report_choice(
        &self,
        diagnostics: &mut Diagnostics,
        pointer: &str,
        value: &Value,
        choices: &[Value],
    ) {
        let names: Vec<String> = choices
            .iter()
            .map(|choice| choice.as_str().map_or_else(|| show(choice), str::to_string))
            .collect();
        let help = value
            .as_str()
            .and_then(|text| diagnostics.suggest(text, names.iter().map(String::as_str)))
            .map(|near| format!("did you mean `{near}`?"))
            .unwrap_or_else(|| format!("allowed values: {}", names.join(", ")));
        self.push(
            diagnostics,
            Code::INVALID_VALUE,
            self.location(pointer),
            format!("{} is not an allowed value", show(value)),
            Some(help),
        );
    }

    /// A failed `anyOf`/`oneOf`: report the errors of the branch that came
    /// closest, or, when every branch rejects the same discriminator, the list
    /// of variants.
    fn report_alternatives(
        &self,
        error: &ValidationError<'_>,
        branches: &[Vec<ValidationError<'static>>],
        diagnostics: &mut Diagnostics,
    ) {
        let pointer = error.instance_path().as_str();
        let discriminators: Vec<Option<&ValidationError<'static>>> = branches
            .iter()
            .map(|branch| {
                branch.iter().find(|candidate| {
                    matches!(candidate.kind(), ValidationErrorKind::Constant { .. })
                        && candidate.instance_path().as_str().starts_with(pointer)
                })
            })
            .collect();
        if !branches.is_empty() && discriminators.iter().all(|found| found.is_some()) {
            let first_path =
                discriminators[0].map(|found| found.instance_path().as_str().to_string());
            let same_place = discriminators.iter().all(|found| {
                found.map(|found| found.instance_path().as_str().to_string()) == first_path
            });
            if let (true, Some(path)) = (same_place, first_path) {
                let choices: Vec<Value> = discriminators
                    .iter()
                    .filter_map(|found| match (*found)?.kind() {
                        ValidationErrorKind::Constant { expected_value } => {
                            Some((**expected_value).clone())
                        }
                        _ => None,
                    })
                    .collect();
                let value = self.data.pointer(&path).cloned().unwrap_or(Value::Null);
                self.report_choice(diagnostics, &path, &value, &choices);
                return;
            }
        }
        let best = branches
            .iter()
            .enumerate()
            .max_by_key(|(index, branch)| {
                let deepest = branch.iter().map(depth).max().unwrap_or(0);
                (
                    deepest,
                    std::cmp::Reverse(branch.len()),
                    std::cmp::Reverse(*index),
                )
            })
            .map(|(_, branch)| branch);
        match best {
            Some(branch) if !branch.is_empty() => {
                for inner in branch {
                    self.report(inner, diagnostics);
                }
            }
            _ => self.push(
                diagnostics,
                Code::INVALID_VALUE,
                self.location(pointer),
                "the value matches none of the allowed shapes".to_string(),
                None,
            ),
        }
    }
}
