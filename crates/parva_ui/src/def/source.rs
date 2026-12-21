//! Reading definition files: comments and trailing commas, `file:line:column` errors, and
//! finding where in a file a problem found later (an unknown binding name) is written.
//!
//! `serde_json` reports the position of syntax and type errors itself. Problems that only show
//! up when the definition is built have no position in a typed tree, so they carry a path
//! (`screens.main.children[1].on_click.action`). The paths of all problems of a file are looked
//! up together in one walk over its text that follows only those paths and skips everything
//! else: time linear in the file, memory in the number of problems times their depth, whatever
//! the file holds. Columns count bytes, like `serde_json`'s.

use std::collections::BTreeMap;

use super::UiDef;

/// The largest definition file read, in bytes. A definition is untrusted input (a mod's UI);
/// bigger files are one error and nothing is parsed.
pub const MAX_DEF_FILE_BYTES: usize = 2 * 1024 * 1024;

/// Most objects (`{`) a definition file may hold. A node is an object, and a parsed node is
/// several hundred bytes, so the count bounds the memory of reading the file before the node
/// limit applies at build time.
pub const MAX_DEF_OBJECTS: usize = 60_000;

/// Longest name of a screen, style class or theme token, in bytes.
pub const MAX_DEF_NAME_BYTES: usize = 128;

/// Longest key kept in a problem's path, in bytes (longer ones are cut).
const MAX_SEG_BYTES: usize = 128;

/// Longest message a problem keeps, in bytes. Messages quote names from the definition.
const MAX_MESSAGE_BYTES: usize = 512;

/// Cuts `text` to at most `max` bytes on a character boundary, marking the cut.
pub(crate) fn clip(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

/// A problem message, cut to a bounded size.
pub(crate) fn clip_message(text: String) -> String {
    clip(text, MAX_MESSAGE_BYTES)
}

/// One definition file: its name (for messages) and its text.
#[derive(Clone, Copy, Debug)]
pub struct DefSource<'a> {
    /// The name shown in errors, usually the path.
    pub file: &'a str,
    /// The text, JSON with optional comments.
    pub text: &'a str,
}

/// A problem in a definition, with where it is written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{file}:{line}:{column}: {message}")]
pub struct DefError {
    /// The file.
    pub file: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column in bytes.
    pub column: u32,
    /// What is wrong.
    pub message: String,
    /// The definition path of the problem (`screens.main.children[1]`), empty for syntax errors.
    pub path: String,
}

/// One step of a path into a definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seg {
    /// An object member.
    Key(String),
    /// An array element.
    Index(usize),
}

impl Seg {
    /// A key segment.
    pub fn key(name: impl Into<String>) -> Self {
        Self::Key(clip(name.into(), MAX_SEG_BYTES))
    }
}

/// The path as text: `screens.main.children[1].text`.
pub fn path_string(path: &[Seg]) -> String {
    let mut out = String::new();
    for seg in path {
        match seg {
            Seg::Key(name) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(name);
            }
            Seg::Index(index) => {
                out.push('[');
                out.push_str(&index.to_string());
                out.push(']');
            }
        }
    }
    out
}

/// Blanks `//` and `/* */` comments and trailing commas, byte for byte, so that positions in
/// the result are positions in the original.
pub(crate) fn sanitize(text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    let len = bytes.len();
    let mut i = 0;
    let mut in_string = false;
    while i < len {
        let byte = bytes[i];
        if in_string {
            if byte == b'\\' {
                i += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < len && bytes[i] != b'\n' {
                    bytes[i] = b' ';
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                bytes[i] = b' ';
                bytes[i + 1] = b' ';
                i += 2;
                while i < len && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    if bytes[i] != b'\n' {
                        bytes[i] = b' ';
                    }
                    i += 1;
                }
                if i < len {
                    bytes[i] = b' ';
                    if i + 1 < len {
                        bytes[i + 1] = b' ';
                    }
                    i += 2;
                }
            }
            _ => i += 1,
        }
    }
    // Trailing commas, now that comments are blank.
    let mut pending: Option<usize> = None;
    in_string = false;
    i = 0;
    while i < len {
        let byte = bytes[i];
        if in_string {
            if byte == b'\\' {
                i += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
            pending = None;
        } else if byte == b',' {
            pending = Some(i);
        } else if !byte.is_ascii_whitespace() {
            if (byte == b']' || byte == b'}')
                && let Some(comma) = pending
            {
                bytes[comma] = b' ';
            }
            pending = None;
        }
        i += 1;
    }
    // Only ASCII bytes were replaced by ASCII spaces, but a multi-byte character inside a
    // comment was blanked byte by byte: every byte is a space now, which is valid UTF-8.
    String::from_utf8(bytes).unwrap_or_else(|_| text.to_owned())
}

struct Scan<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Scan<'a> {
    fn skip_space(&mut self) {
        while self.at < self.bytes.len() && self.bytes[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.skip_space();
        if self.bytes.get(self.at) == Some(&byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// Reads a string and returns its raw content (escapes are not resolved).
    fn string(&mut self) -> Option<&'a [u8]> {
        self.skip_space();
        if self.bytes.get(self.at) != Some(&b'"') {
            return None;
        }
        self.at += 1;
        let start = self.at;
        let bytes = self.bytes;
        while self.at < bytes.len() {
            match bytes[self.at] {
                b'\\' => self.at += 2,
                b'"' => {
                    let end = self.at;
                    self.at += 1;
                    return bytes.get(start..end);
                }
                _ => self.at += 1,
            }
        }
        None
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_space();
        match *self.bytes.get(self.at)? {
            b'"' => {
                self.string()?;
            }
            b'{' | b'[' => {
                let open = self.bytes[self.at];
                self.at += 1;
                let close = if open == b'{' { b'}' } else { b']' };
                loop {
                    self.skip_space();
                    if self.eat(close) {
                        break;
                    }
                    if open == b'{' {
                        self.string()?;
                        if !self.eat(b':') {
                            return None;
                        }
                    }
                    self.skip_value()?;
                    self.eat(b',');
                }
            }
            _ => {
                while self.at < self.bytes.len()
                    && !matches!(self.bytes[self.at], b',' | b'}' | b']')
                    && !self.bytes[self.at].is_ascii_whitespace()
                {
                    self.at += 1;
                }
            }
        }
        Some(())
    }

    /// Walks the value at the cursor along the wanted paths: records where each wanted value
    /// starts and skips everything nobody asked about.
    fn walk(&mut self, want: &mut Want) -> Option<()> {
        self.skip_space();
        want.offset = Some(self.at);
        if want.children.is_empty() {
            return self.skip_value();
        }
        match *self.bytes.get(self.at)? {
            b'{' => {
                self.at += 1;
                loop {
                    self.skip_space();
                    if self.eat(b'}') {
                        return Some(());
                    }
                    let key = self.string()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    let found = want
                        .children
                        .iter_mut()
                        .find(|(seg, _)| matches!(seg, Seg::Key(name) if name.as_bytes() == key));
                    match found {
                        Some((_, child)) => self.walk(child)?,
                        None => self.skip_value()?,
                    }
                    self.eat(b',');
                }
            }
            b'[' => {
                self.at += 1;
                let mut index = 0_usize;
                loop {
                    self.skip_space();
                    if self.eat(b']') {
                        return Some(());
                    }
                    let found = want
                        .children
                        .iter_mut()
                        .find(|(seg, _)| matches!(seg, Seg::Index(wanted) if *wanted == index));
                    match found {
                        Some((_, child)) => self.walk(child)?,
                        None => self.skip_value()?,
                    }
                    self.eat(b',');
                    index += 1;
                }
            }
            _ => self.skip_value(),
        }
    }
}

/// The paths a file is asked about, as a tree: what a lookup needs and nothing else.
#[derive(Default)]
struct Want {
    children: Vec<(Seg, Want)>,
    offset: Option<usize>,
}

impl Want {
    fn insert(&mut self, path: &[Seg]) {
        let Some((first, rest)) = path.split_first() else {
            return;
        };
        let at = match self.children.iter().position(|(seg, _)| seg == first) {
            Some(at) => at,
            None => {
                self.children.push((first.clone(), Want::default()));
                self.children.len() - 1
            }
        };
        self.children[at].1.insert(rest);
    }

    /// The offset of the value `path` names, or of the deepest part of it that exists.
    fn offset_of(&self, path: &[Seg]) -> usize {
        let mut best = self.offset.unwrap_or(0);
        let mut node = self;
        for seg in path {
            let Some((_, child)) = node.children.iter().find(|(known, _)| known == seg) else {
                break;
            };
            match child.offset {
                Some(offset) => best = offset,
                None => break,
            }
            node = child;
        }
        best
    }
}

/// A file read once: its name and the sanitised text positions refer to.
#[derive(Clone, Debug)]
pub(crate) struct Loaded {
    pub(crate) file: String,
    pub(crate) text: String,
}

impl Loaded {
    /// The line and column of each path, in one walk over the file. A path with no value in the
    /// text (a field that is missing) gets the position of the deepest part of it that exists.
    pub(crate) fn positions(&self, paths: &[&[Seg]]) -> Vec<(u32, u32)> {
        let mut want = Want::default();
        for path in paths {
            want.insert(path);
        }
        let mut scan = Scan {
            bytes: self.text.as_bytes(),
            at: 0,
        };
        let _ = scan.walk(&mut want);
        // Offsets to lines and columns in one pass over the text.
        let mut order: Vec<(usize, usize)> = paths
            .iter()
            .enumerate()
            .map(|(slot, path)| (want.offset_of(path), slot))
            .collect();
        order.sort_unstable();
        let mut found = vec![(1_u32, 1_u32); paths.len()];
        let (mut line, mut line_start, mut next) = (1_u32, 0_usize, 0_usize);
        for (offset, slot) in order {
            while next < offset.min(self.text.len()) {
                if self.text.as_bytes()[next] == b'\n' {
                    line = line.saturating_add(1);
                    line_start = next + 1;
                }
                next += 1;
            }
            let column = u32::try_from(offset.saturating_sub(line_start) + 1).unwrap_or(u32::MAX);
            found[slot] = (line, column);
        }
        found
    }
}

/// Where each named part of a merged definition was written.
#[derive(Clone, Debug, Default)]
pub(crate) struct Origins {
    pub(crate) screens: BTreeMap<String, usize>,
    pub(crate) styles: BTreeMap<String, usize>,
    pub(crate) colors: BTreeMap<String, usize>,
    pub(crate) icons: BTreeMap<String, usize>,
}

impl Origins {
    /// The index of the source file the part of the definition at `path` was written in.
    pub(crate) fn of(&self, path: &[Seg]) -> usize {
        let key = |index: usize| match path.get(index) {
            Some(Seg::Key(name)) => Some(name.as_str()),
            _ => None,
        };
        let found = match key(0) {
            Some("screens") => key(1).and_then(|name| self.screens.get(name)),
            Some("styles") => key(1).and_then(|name| self.styles.get(name)),
            Some("theme") => match (key(1), key(2)) {
                (Some("colors"), Some(token)) => self.colors.get(token),
                (Some("icons"), Some(icon)) => self.icons.get(icon),
                _ => None,
            },
            _ => None,
        };
        found.copied().unwrap_or(0)
    }
}

/// The number of objects in sanitised text (`{` outside strings).
fn count_objects(text: &str) -> usize {
    let mut count = 0;
    let mut in_string = false;
    let mut escaped = false;
    for byte in text.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
        } else if byte == b'{' {
            count += 1;
        }
    }
    count
}

/// Whether a name that ends up in a path or a map key is longer than the limit.
fn long_name(def: &UiDef) -> bool {
    def.screens
        .keys()
        .chain(def.styles.keys())
        .chain(def.theme.colors.keys())
        .chain(def.theme.icons.keys())
        .any(|name| name.len() > MAX_DEF_NAME_BYTES)
}

/// Parses every source. All syntax and type errors of all files are returned together; on
/// success the files are merged (a later file replaces a screen, class or token of the same
/// name) and the sanitised sources come back for positioning later errors.
pub(crate) fn parse_all(
    sources: &[DefSource<'_>],
) -> Result<(UiDef, Origins, Vec<Loaded>), Vec<DefError>> {
    let mut errors = Vec::new();
    let mut loaded = Vec::new();
    let mut merged = UiDef::default();
    let mut origins = Origins::default();
    for (index, source) in sources.iter().enumerate() {
        if source.text.len() > MAX_DEF_FILE_BYTES {
            errors.push(DefError {
                file: source.file.to_owned(),
                line: 1,
                column: 1,
                message: format!(
                    "the file is {} bytes; a definition file may be at most {MAX_DEF_FILE_BYTES}",
                    source.text.len()
                ),
                path: String::new(),
            });
            loaded.push(Loaded {
                file: source.file.to_owned(),
                text: String::new(),
            });
            continue;
        }
        let text = sanitize(source.text);
        let objects = count_objects(&text);
        if objects > MAX_DEF_OBJECTS {
            errors.push(DefError {
                file: source.file.to_owned(),
                line: 1,
                column: 1,
                message: format!(
                    "the file has {objects} objects; a definition file may have at most {MAX_DEF_OBJECTS}"
                ),
                path: String::new(),
            });
            loaded.push(Loaded {
                file: source.file.to_owned(),
                text: String::new(),
            });
            continue;
        }
        match serde_json::from_str::<UiDef>(&text) {
            Ok(def) if long_name(&def) => {
                errors.push(DefError {
                    file: source.file.to_owned(),
                    line: 1,
                    column: 1,
                    message: format!(
                        "a screen, style class or theme token has a name longer than {MAX_DEF_NAME_BYTES} bytes"
                    ),
                    path: String::new(),
                });
            }
            Ok(def) => {
                for (name, screen) in def.screens {
                    origins.screens.insert(name.clone(), index);
                    merged.screens.insert(name, screen);
                }
                for (name, style) in def.styles {
                    origins.styles.insert(name.clone(), index);
                    merged.styles.insert(name, style);
                }
                for (token, color) in def.theme.colors {
                    origins.colors.insert(token.clone(), index);
                    merged.theme.colors.insert(token, color);
                }
                for (icon, token) in def.theme.icons {
                    origins.icons.insert(icon.clone(), index);
                    merged.theme.icons.insert(icon, token);
                }
            }
            Err(error) => {
                let line = u32::try_from(error.line()).unwrap_or(u32::MAX).max(1);
                let column = u32::try_from(error.column()).unwrap_or(u32::MAX).max(1);
                let rendered = error.to_string();
                // serde_json appends " at line N column M"; the position is a field of its own.
                let message = rendered
                    .rsplit_once(" at line ")
                    .map_or(rendered.as_str(), |(head, _)| head)
                    .to_owned();
                errors.push(DefError {
                    file: source.file.to_owned(),
                    line,
                    column,
                    message,
                    path: String::new(),
                });
            }
        }
        loaded.push(Loaded {
            file: source.file.to_owned(),
            text,
        });
    }
    if errors.is_empty() {
        Ok((merged, origins, loaded))
    } else {
        Err(errors)
    }
}

/// Parses definition files and merges them, without building anything: the syntax and type
/// check a tool can run without a UI.
///
/// # Errors
///
/// Every syntax and type error of every file, each with `file:line:column`.
pub fn parse_sources(sources: &[DefSource<'_>]) -> Result<UiDef, Vec<DefError>> {
    parse_all(sources).map(|(def, _, _)| def)
}
