//! JSONC parsing into a tree that remembers where every value came from.
//!
//! Content files are JSON with comments and trailing commas (the `jsonc-parser`
//! dialect, with its JSON5 extras switched off: no single quotes, hex numbers,
//! bare words or missing commas). The result is a [`Node`] tree whose nodes carry
//! a [`Span`], so a diagnostic about a merged, validated value can still point at
//! `file:line:column` of the text the author wrote. Duplicate object keys, which
//! JSON allows and silently resolves, are an error here.
//!
//! Parsing is bounded: file size is checked before this module sees the text
//! (see [`Limits`]), nesting depth is checked while converting.

use std::collections::BTreeSet;
use std::str::FromStr;

use jsonc_parser::{CollectOptions, ParseOptions, ast};
use serde_json::{Map, Number, Value};

use crate::diag::{Code, Span};
use crate::limits::Limits;

/// A parsed value and where it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Byte range of the value in its file.
    pub span: Span,
    /// The value.
    pub value: NodeValue,
}

/// The value of a [`Node`].
#[derive(Clone, Debug, PartialEq)]
pub enum NodeValue {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number, kept in its exact JSON form.
    Number(Number),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Node>),
    /// An object; members keep source order and keys are unique.
    Object(Vec<Member>),
}

/// One `"key": value` pair of an object.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// The key.
    pub key: String,
    /// Where the key is.
    pub key_span: Span,
    /// The value.
    pub value: Node,
}

impl Node {
    /// The plain JSON value (spans dropped). Object keys come out sorted.
    pub fn to_json(&self) -> Value {
        match &self.value {
            NodeValue::Null => Value::Null,
            NodeValue::Bool(flag) => Value::Bool(*flag),
            NodeValue::Number(number) => Value::Number(number.clone()),
            NodeValue::String(text) => Value::String(text.clone()),
            NodeValue::Array(items) => Value::Array(items.iter().map(Node::to_json).collect()),
            NodeValue::Object(members) => {
                let mut map = Map::new();
                for member in members {
                    map.insert(member.key.clone(), member.value.to_json());
                }
                Value::Object(map)
            }
        }
    }

    /// `object`, `array`, `string`, `number`, `boolean` or `null`.
    pub fn type_name(&self) -> &'static str {
        match &self.value {
            NodeValue::Null => "null",
            NodeValue::Bool(_) => "boolean",
            NodeValue::Number(_) => "number",
            NodeValue::String(_) => "string",
            NodeValue::Array(_) => "array",
            NodeValue::Object(_) => "object",
        }
    }

    /// The members, if this is an object.
    pub fn members(&self) -> Option<&[Member]> {
        match &self.value {
            NodeValue::Object(members) => Some(members),
            _ => None,
        }
    }

    /// The elements, if this is an array.
    pub fn items(&self) -> Option<&[Node]> {
        match &self.value {
            NodeValue::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The text, if this is a string.
    pub fn as_str(&self) -> Option<&str> {
        match &self.value {
            NodeValue::String(text) => Some(text),
            _ => None,
        }
    }

    /// The member called `key`, if this is an object that has it.
    pub fn member(&self, key: &str) -> Option<&Member> {
        self.members()?.iter().find(|member| member.key == key)
    }

    /// The value of the member called `key`.
    pub fn get(&self, key: &str) -> Option<&Node> {
        self.member(key).map(|member| &member.value)
    }

    /// The value of the member called `key`, mutably.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Node> {
        match &mut self.value {
            NodeValue::Object(members) => members
                .iter_mut()
                .find(|member| member.key == key)
                .map(|member| &mut member.value),
            _ => None,
        }
    }

    /// The node an RFC 6901 JSON pointer (`/a/0/b`) names.
    pub fn at_pointer(&self, pointer: &str) -> Option<&Node> {
        let mut node = self;
        if pointer.is_empty() {
            return Some(node);
        }
        for segment in pointer.strip_prefix('/')?.split('/') {
            let segment = segment.replace("~1", "/").replace("~0", "~");
            node = match &node.value {
                NodeValue::Object(_) => node.get(&segment)?,
                NodeValue::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(node)
    }

    /// The deepest node that exists along `pointer`. Used to place a diagnostic
    /// about a value that is missing.
    pub fn nearest(&self, pointer: &str) -> &Node {
        let mut node = self;
        let Some(rest) = pointer.strip_prefix('/') else {
            return node;
        };
        for segment in rest.split('/') {
            let segment = segment.replace("~1", "/").replace("~0", "~");
            let next = match &node.value {
                NodeValue::Object(_) => node.get(&segment),
                NodeValue::Array(items) => segment.parse::<usize>().ok().and_then(|i| items.get(i)),
                _ => None,
            };
            match next {
                Some(next) => node = next,
                None => break,
            }
        }
        node
    }
}

/// Escapes one object key for use in a JSON pointer.
pub fn escape_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

/// One problem found while parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// [`Code::SYNTAX`], [`Code::DUPLICATE_KEY`] or [`Code::LIMIT`].
    pub code: Code,
    /// What is wrong.
    pub message: String,
    /// Where, as a byte offset into the text.
    pub offset: usize,
}

/// Parses `text` (file number `file` of the build).
///
/// # Errors
///
/// Returns every problem found: the first syntax error (the parser stops there),
/// or all duplicate keys, or a nesting-depth violation.
pub fn parse(text: &str, file: u32, limits: &Limits) -> Result<Node, Vec<Issue>> {
    let (body, base) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (rest, '\u{feff}'.len_utf8()),
        None => (text, 0),
    };
    let options = ParseOptions {
        allow_comments: true,
        allow_loose_object_property_names: false,
        allow_trailing_commas: true,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    };
    let parsed = match jsonc_parser::parse_to_ast(body, &CollectOptions::default(), &options) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(vec![Issue {
                code: Code::SYNTAX,
                message: error.kind().to_string(),
                offset: base + error.range().start,
            }]);
        }
    };
    let Some(root) = parsed.value else {
        return Err(vec![Issue {
            code: Code::SYNTAX,
            message: "the file is empty; expected a JSON value".to_string(),
            offset: base,
        }]);
    };
    let mut converter = Converter {
        file,
        base,
        max_depth: limits.max_json_depth,
        max_members: limits.max_object_members,
        max_key: limits.max_key_len,
        max_path: limits.max_json_path_len,
        issues: Vec::new(),
    };
    let node = converter.value(&root, 1, 0);
    if converter.issues.is_empty() {
        node.ok_or_else(Vec::new)
    } else {
        Err(converter.issues)
    }
}

/// Most parse issues kept for one file.
const MAX_ISSUES: usize = 256;

struct Converter {
    file: u32,
    base: usize,
    max_depth: usize,
    max_members: usize,
    max_key: usize,
    max_path: usize,
    issues: Vec<Issue>,
}

impl Converter {
    fn span(&self, range: jsonc_parser::common::Range) -> Span {
        let clamp = |offset: usize| u32::try_from(offset + self.base).unwrap_or(u32::MAX);
        Span {
            file: self.file,
            start: clamp(range.start),
            end: clamp(range.end),
        }
    }

    fn issue(&mut self, code: Code, message: String, range: jsonc_parser::common::Range) {
        // A hostile file could have a million of the same problem; the first
        // few say everything there is to say.
        if self.issues.len() >= MAX_ISSUES {
            return;
        }
        self.issues.push(Issue {
            code,
            message,
            offset: range.start + self.base,
        });
    }

    /// `path_len` is the length of the JSON pointer of this value so far.
    fn value(&mut self, value: &ast::Value<'_>, depth: usize, path_len: usize) -> Option<Node> {
        use jsonc_parser::common::Ranged;
        let range = value.range();
        if self.issues.len() >= MAX_ISSUES {
            return None;
        }
        if path_len > self.max_path {
            self.issue(
                Code::LIMIT,
                format!("a value sits at a path longer than {} bytes", self.max_path),
                range,
            );
            return None;
        }
        let container = matches!(value, ast::Value::Array(_) | ast::Value::Object(_));
        if container && depth > self.max_depth {
            self.issue(
                Code::LIMIT,
                format!("JSON nests more than {} levels deep", self.max_depth),
                range,
            );
            return None;
        }
        let span = self.span(range);
        let node_value = match value {
            ast::Value::NullKeyword(_) => NodeValue::Null,
            ast::Value::BooleanLit(lit) => NodeValue::Bool(lit.value),
            ast::Value::StringLit(lit) => NodeValue::String(lit.value.to_string()),
            ast::Value::NumberLit(lit) => match Number::from_str(lit.value) {
                Ok(number) => NodeValue::Number(number),
                Err(_) => {
                    self.issue(
                        Code::SYNTAX,
                        format!(
                            "`{}` is not a representable number",
                            lit.value.chars().take(40).collect::<String>()
                        ),
                        lit.range,
                    );
                    return None;
                }
            },
            ast::Value::Array(array) => {
                let mut items = Vec::with_capacity(array.elements.len());
                for element in &array.elements {
                    items.extend(self.value(element, depth + 1, path_len + 8));
                }
                NodeValue::Array(items)
            }
            ast::Value::Object(object) => {
                if object.properties.len() > self.max_members {
                    self.issue(
                        Code::LIMIT,
                        format!("an object has more than {} members", self.max_members),
                        object.range,
                    );
                    return None;
                }
                let mut members: Vec<Member> = Vec::with_capacity(object.properties.len());
                // Keys seen so far; a set keeps the duplicate check O(n log n).
                let mut seen: BTreeSet<String> = BTreeSet::new();
                for property in &object.properties {
                    let key_range = match &property.name {
                        ast::ObjectPropName::String(lit) => lit.range,
                        ast::ObjectPropName::Word(lit) => lit.range,
                    };
                    if property.name.as_str().len() > self.max_key {
                        self.issue(
                            Code::LIMIT,
                            format!("an object key is longer than {} bytes", self.max_key),
                            key_range,
                        );
                        continue;
                    }
                    let key = property.name.as_str().to_string();
                    if !seen.insert(key.clone()) {
                        self.issue(
                            Code::DUPLICATE_KEY,
                            format!("the key `{key}` appears twice in this object"),
                            key_range,
                        );
                        continue;
                    }
                    let key_span = self.span(key_range);
                    if let Some(value) =
                        self.value(&property.value, depth + 1, path_len + 1 + key.len())
                    {
                        members.push(Member {
                            key,
                            key_span,
                            value,
                        });
                    }
                }
                NodeValue::Object(members)
            }
        };
        Some(Node {
            span,
            value: node_value,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(text: &str) -> Node {
        parse(text, 0, &Limits::default()).unwrap()
    }

    #[test]
    fn comments_and_trailing_commas_are_accepted() {
        let node = parse_ok("// head\n{ \"a\": [1, 2,], /* c */ \"b\": null, }");
        assert_eq!(node.to_json(), serde_json::json!({"a": [1, 2], "b": null}));
    }

    #[test]
    fn json5_extras_are_rejected() {
        for text in [
            "{'a': 1}", "{a: 1}", "[0x10]", "[1 2]", "[NaN]", "[+1]", "[.5]",
        ] {
            assert!(parse(text, 0, &Limits::default()).is_err(), "{text}");
        }
    }

    #[test]
    fn spans_point_at_the_text() {
        let node = parse_ok("{\"a\": 12}");
        let value = node.get("a").unwrap();
        assert_eq!((value.span.start, value.span.end), (6, 8));
        assert_eq!(node.member("a").unwrap().key_span.start, 1);
    }

    #[test]
    fn duplicate_keys_are_reported() {
        let issues = parse("{\"a\": 1, \"a\": 2}", 0, &Limits::default()).unwrap_err();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, Code::DUPLICATE_KEY);
        assert_eq!(issues[0].offset, 9);
    }

    #[test]
    fn nesting_is_bounded() {
        let limits = Limits {
            max_json_depth: 4,
            ..Limits::default()
        };
        assert!(parse("[[[[1]]]]", 0, &limits).is_ok());
        let issues = parse("[[[[[1]]]]]", 0, &limits).unwrap_err();
        assert_eq!(issues[0].code, Code::LIMIT);
    }

    #[test]
    fn bom_shifts_offsets() {
        let node = parse("\u{feff}{\"a\": 1}", 0, &Limits::default()).unwrap();
        assert_eq!(node.span.start, 3);
    }

    #[test]
    fn pointers_resolve_and_fall_back() {
        let node = parse_ok("{\"a\": [{\"b/c\": 1}]}");
        assert_eq!(
            node.at_pointer("/a/0/b~1c").unwrap().to_json(),
            serde_json::json!(1)
        );
        assert!(node.at_pointer("/a/1").is_none());
        assert_eq!(
            node.nearest("/a/1/x").to_json(),
            node.get("a").unwrap().to_json()
        );
    }
}
