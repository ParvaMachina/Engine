//! The paths a tool call of `mcp` may name (ADR-028).
//!
//! A server reads from its *read roots* and its *work directory* and writes to
//! the work directory only. A tool argument is never a path of the machine: it
//! is relative, with `/` separators, and names
//!
//! - a file of the first read root that has it (`content/base`),
//! - a file of one root by number (`root2:content/base`), or
//! - a file of the work directory (`work:runs/a.prvs`).
//!
//! Absolute paths, `..`, `.`, backslashes, colons, control characters and names
//! Windows reads as something else are refused, and so is every symbolic link
//! below a root or the work directory: links are not followed. The directories
//! the server was started with are the user's choice and may be reached through
//! a link; they are resolved once, when the server starts.
//!
//! A path is checked before the command that uses it starts, and a command opens
//! it by name later. [`Checked::unchanged`] looks again when the command is over,
//! so that a result is withheld when a link was put in the way meanwhile. **This
//! does not close the race.** A second local process that can write to a read
//! root or to the work directory can swap a directory for a link at the right
//! moment and make the command write a file outside these directories (through
//! the work directory or a directory above it) or read one from outside them.
//! Such a file stays where it is, also when the result is withheld, and a link
//! that is swapped back before the command ends is not seen at all. An
//! experiment that changes after the server has read it is likewise not held to
//! `--max-years` and `--max-seeds`, only to the limits of `lab run` and to
//! `--max-seconds`. Nor are hard links and mounts seen.
//!
//! The server is not a sandbox against processes of the user; it bounds what its
//! client can name. Let only processes trusted as much as the server write to
//! its directories.

use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use parva_content::VPath;
use serde_json::Value;

/// Outputs may not start with this: the server keeps its own files there.
const RESERVED_PREFIX: &str = ".mcp-";
/// The server's own directory of the results that are too long.
pub(crate) const RESULTS_DIR: &str = ".mcp-results";
/// The names Windows reserves for devices, whatever their extension.
const DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

/// What names a file or directory apart from its path.
type Identity = (u64, u64);

#[cfg(unix)]
fn identity(metadata: &Metadata) -> Identity {
    use std::os::unix::fs::MetadataExt as _;
    (metadata.dev(), metadata.ino())
}

#[cfg(not(unix))]
fn identity(_: &Metadata) -> Identity {
    (0, 0)
}

#[cfg(windows)]
fn is_link(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// What an input has to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A regular file or a directory.
    FileOrDir,
}

impl Kind {
    fn admits(self, metadata: &Metadata) -> bool {
        match self {
            Kind::File => metadata.is_file(),
            Kind::Dir => metadata.is_dir(),
            Kind::FileOrDir => metadata.is_file() || metadata.is_dir(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::File => "a file",
            Kind::Dir => "a directory",
            Kind::FileOrDir => "a file or a directory",
        }
    }
}

/// A path that passed the checks, and what it went through.
#[derive(Debug)]
pub(crate) struct Checked {
    /// The path of the machine.
    pub(crate) path: PathBuf,
    /// Every directory and file of the path that was there, and its identity.
    seen: Vec<(PathBuf, Identity)>,
    /// What was not there yet and the command may make.
    pending: Vec<PathBuf>,
}

impl Checked {
    /// Whether the path still goes through what was checked and through no link.
    pub(crate) fn unchanged(&self) -> bool {
        let same = self.seen.iter().all(|(path, seen)| {
            fs::symlink_metadata(path).is_ok_and(|now| !is_link(&now) && identity(&now) == *seen)
        });
        same && self
            .pending
            .iter()
            .all(|path| match fs::symlink_metadata(path) {
                Ok(now) => !is_link(&now),
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            })
    }
}

/// Where a path argument starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Base {
    /// The first root that has it.
    AnyRoot,
    Root(usize),
    Work,
}

struct Dir {
    path: PathBuf,
    identity: Identity,
}

/// The read roots and the work directory of a server.
pub(crate) struct Area {
    roots: Vec<Dir>,
    work: Dir,
}

fn open_dir(path: &Path) -> Result<Dir, String> {
    let shown = path.display();
    let canonical = fs::canonicalize(path).map_err(|error| format!("{shown}: {error}"))?;
    let metadata = fs::metadata(&canonical).map_err(|error| format!("{shown}: {error}"))?;
    if !metadata.is_dir() {
        return Err(format!("{shown}: not a directory"));
    }
    if canonical.to_str().is_none() {
        return Err(format!("{shown}: the path is not valid UTF-8"));
    }
    Ok(Dir {
        path: canonical,
        identity: identity(&metadata),
    })
}

/// Why `component` cannot be part of a path, apart from what [`VPath`] refuses.
fn unportable(component: &str) -> Option<&'static str> {
    if component.ends_with('.') || component.ends_with(' ') {
        return Some("a name may not end in a dot or a space");
    }
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|port| {
        stem.strip_prefix(port)
            .is_some_and(|number| number.chars().count() == 1 && "0123456789¹²³".contains(number))
    });
    (numbered || DEVICE_NAMES.contains(&stem.as_str())).then_some("the name of a device")
}

impl Area {
    /// Resolves the directories of a server. The work directory may lie inside a
    /// read root; it may not be one or hold one, or the root could be written.
    pub(crate) fn open(roots: &[PathBuf], work: &Path) -> Result<Area, String> {
        let roots = roots
            .iter()
            .map(|root| open_dir(root))
            .collect::<Result<Vec<_>, _>>()?;
        let work = open_dir(work)?;
        for root in &roots {
            // By identity too: a file system may spell one directory two ways.
            let held = root.path.ancestors().any(|ancestor| {
                ancestor == work.path
                    || (cfg!(unix)
                        && fs::metadata(ancestor)
                            .is_ok_and(|metadata| identity(&metadata) == work.identity))
            });
            if held {
                return Err(format!(
                    "the work directory {} is or holds the read root {}; the work directory is \
                     the only one written, so a root may not lie in it",
                    work.path.display(),
                    root.path.display()
                ));
            }
        }
        Ok(Area { roots, work })
    }

    /// The work directory.
    pub(crate) fn work(&self) -> &Path {
        &self.work.path
    }

    /// Splits `text` into where it starts and the components below.
    fn parse(&self, text: &str) -> Result<(Base, Vec<String>), String> {
        let (base, rest) = match text.split_once(':') {
            Some(("work", rest)) => (Base::Work, rest),
            Some((name, rest)) => match name
                .strip_prefix("root")
                .filter(|number| number.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|number| number.parse::<usize>().ok())
            {
                Some(number) if (1..=self.roots.len()).contains(&number) => {
                    (Base::Root(number - 1), rest)
                }
                Some(_) => {
                    return Err(format!(
                        "`{text}`: the server has {} read root(s)",
                        self.roots.len()
                    ));
                }
                None => (Base::AnyRoot, text),
            },
            None => (Base::AnyRoot, text),
        };
        let path = VPath::parse(rest).map_err(|error| {
            format!(
                "`{text}` is not allowed: a path is relative, with `/` separators and without \
                 `..`, `.`, `\\` or `:` ({error})"
            )
        })?;
        if path.is_root() {
            return Err(format!("`{text}` names no file or directory"));
        }
        let components: Vec<String> = path.components().map(str::to_owned).collect();
        if let Some(why) = components
            .iter()
            .find_map(|component| unportable(component))
        {
            return Err(format!("`{text}` is not allowed: {why}"));
        }
        Ok((base, components))
    }

    /// Follows `components` below `dir` as far as they exist. Returns what was
    /// gone through, the metadata of the whole path when all of it is there and
    /// the parts that are not.
    fn walk(
        dir: &Dir,
        components: &[String],
        text: &str,
    ) -> Result<(Checked, Option<Metadata>), String> {
        let base = fs::symlink_metadata(&dir.path)
            .ok()
            .filter(|now| !is_link(now) && identity(now) == dir.identity)
            .ok_or_else(|| {
                format!("`{text}`: a directory the server was started with is not there any more")
            })?;
        let mut checked = Checked {
            path: dir.path.clone(),
            seen: vec![(dir.path.clone(), dir.identity)],
            pending: Vec::new(),
        };
        let mut found = Some(base);
        for component in components {
            checked.path.push(component);
            if found.as_ref().is_some_and(Metadata::is_dir) {
                found = match fs::symlink_metadata(&checked.path) {
                    Ok(metadata) if is_link(&metadata) => {
                        return Err(format!(
                            "`{text}` is or passes through a symbolic link, which is not followed"
                        ));
                    }
                    Ok(metadata) => Some(metadata),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(format!("`{text}`: {error}")),
                };
            } else if found.is_some() {
                return Err(format!("`{text}`: a part of the path is not a directory"));
            }
            match &found {
                Some(metadata) => checked
                    .seen
                    .push((checked.path.clone(), identity(metadata))),
                None => checked.pending.push(checked.path.clone()),
            }
        }
        Ok((checked, found))
    }

    /// A file or directory to read.
    pub(crate) fn input(&self, text: &str, kind: Kind) -> Result<Checked, String> {
        let (base, components) = self.parse(text)?;
        let dirs: Vec<&Dir> = match base {
            Base::AnyRoot => self.roots.iter().collect(),
            Base::Root(index) => self.roots.get(index).into_iter().collect(),
            Base::Work => vec![&self.work],
        };
        for dir in dirs {
            let (checked, found) = Area::walk(dir, &components, text)?;
            if let Some(metadata) = found {
                if !kind.admits(&metadata) {
                    return Err(format!("`{text}` is not {}", kind.name()));
                }
                return Ok(checked);
            }
        }
        Err(match base {
            // A path the server handed out itself.
            Base::Work if components.first().is_some_and(|name| name == RESULTS_DIR) => format!(
                "`{text}` does not exist. A server keeps at most 64 MiB of long results and \
                 removes its oldest ones, so it was probably removed: make the call that \
                 wrote it again"
            ),
            Base::AnyRoot => format!(
                "`{text}`: no read root has it (a file of the work directory is `work:{text}`)"
            ),
            Base::Root(_) | Base::Work => format!("`{text}` does not exist"),
        })
    }

    /// The components of an output: in the work directory and not in the
    /// server's own part of it.
    fn output(&self, text: &str) -> Result<Vec<String>, String> {
        let (base, components) = self.parse(text)?;
        if matches!(base, Base::Root(_)) {
            return Err(format!(
                "`{text}`: only the work directory is written; name a path in it"
            ));
        }
        if components
            .first()
            .is_some_and(|first| first.to_ascii_lowercase().starts_with(RESERVED_PREFIX))
        {
            return Err(format!(
                "`{text}`: names starting with `{RESERVED_PREFIX}` are the server's own"
            ));
        }
        Ok(components)
    }

    /// A file of the work directory a command writes, with the extension
    /// `extension`. Its missing directories are made.
    pub(crate) fn output_file(&self, text: &str, extension: &str) -> Result<Checked, String> {
        let components = self.output(text)?;
        let named = components.last().is_some_and(|name| {
            name.strip_suffix(extension)
                .is_some_and(|stem| stem.len() > 1 && stem.ends_with('.'))
        });
        if !named {
            return Err(format!(
                "`{text}`: the file name must end in `.{extension}`"
            ));
        }
        let parents = &components[..components.len() - 1];
        for length in 1..=parents.len() {
            let (checked, found) = Area::walk(&self.work, &parents[..length], text)?;
            match found {
                Some(metadata) if metadata.is_dir() => {}
                Some(_) => {
                    return Err(format!("`{text}`: a part of the path is not a directory"));
                }
                // Its parent was just checked. What appears under the name
                // meanwhile is looked at by the walk below.
                None => match fs::create_dir(&checked.path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(format!("`{text}`: {error}")),
                },
            }
        }
        let (mut checked, found) = Area::walk(&self.work, &components, text)?;
        match found {
            Some(metadata) if !metadata.is_file() => {
                return Err(format!("`{text}` exists and is not a file"));
            }
            // The command decides whether it may replace a file. The file is
            // replaced, not written into, so its identity may change.
            Some(_) => {
                checked.seen.pop();
            }
            None => {
                checked.pending.pop();
            }
        }
        if checked.seen.len() != components.len() {
            return Err(format!("`{text}`: its directory cannot be made"));
        }
        checked.pending.push(checked.path.clone());
        Ok(checked)
    }

    /// A directory of the work directory a command writes into; it need not
    /// exist.
    pub(crate) fn output_dir(&self, text: &str) -> Result<Checked, String> {
        let components = self.output(text)?;
        let (checked, found) = Area::walk(&self.work, &components, text)?;
        if found.is_some_and(|metadata| !metadata.is_dir()) {
            return Err(format!("`{text}` is not a directory"));
        }
        Ok(checked)
    }

    /// A directory of the server's own in the work directory, made when it is
    /// missing.
    pub(crate) fn own_dir(&self, name: &str) -> Result<PathBuf, String> {
        let path = self.work.path.join(name);
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("work:{name}: {error}")),
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => Ok(path),
            _ => Err(format!("work:{name} is not a directory")),
        }
    }

    /// Writes the paths of the machine in `value` the way the tools take them.
    pub(crate) fn show(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                if let Some(shown) = self.shown(text) {
                    *text = shown;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.show(item)),
            Value::Object(entries) => entries.values_mut().for_each(|item| self.show(item)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    /// `text` with every path below a directory of the server written relative
    /// to it; `None` when it names none.
    pub(crate) fn shown(&self, text: &str) -> Option<String> {
        let mut bases: Vec<(String, String)> = std::iter::once((&self.work, "work:".to_owned()))
            .chain(self.roots.iter().enumerate().map(|(index, root)| {
                let prefix = if index == 0 {
                    String::new()
                } else {
                    format!("root{}:", index + 1)
                };
                (root, prefix)
            }))
            // Below the root of the file system every absolute path lies.
            .filter(|(dir, _)| dir.path.parent().is_some())
            .filter_map(|(dir, prefix)| {
                let base = dir.path.to_str()?;
                Some((format!("{base}{}", std::path::MAIN_SEPARATOR), prefix))
            })
            .collect();
        // The longest first: the work directory may lie in a root.
        bases.sort_by_key(|(base, _)| std::cmp::Reverse(base.len()));

        let mut shown = String::with_capacity(text.len());
        let mut replaced = false;
        let mut previous: Option<char> = None;
        let mut rest = text;
        while let Some(next) = rest.chars().next() {
            let starts = previous.is_none_or(|c| c.is_whitespace() || "\"'`([=:,".contains(c));
            let base = starts
                .then(|| {
                    bases
                        .iter()
                        .find(|(base, _)| rest.starts_with(base.as_str()))
                })
                .flatten();
            if let Some((base, prefix)) = base {
                shown.push_str(prefix);
                rest = &rest[base.len()..];
                previous = Some(std::path::MAIN_SEPARATOR);
                replaced = true;
                continue;
            }
            shown.push(next);
            rest = &rest[next.len_utf8()..];
            previous = Some(next);
        }
        if replaced && cfg!(windows) {
            shown = shown.replace('\\', "/");
        }
        replaced.then_some(shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_windows_reads_otherwise_are_refused() {
        for name in ["CON", "nul.prvs", "Com1", "lpt9.x", "aux .txt", "a.", "b "] {
            assert!(unportable(name).is_some(), "{name}");
        }
        for name in [
            "console", "com", "com10", "a.b", ".hidden", "-x", "nullable",
        ] {
            assert!(unportable(name).is_none(), "{name}");
        }
    }
}
