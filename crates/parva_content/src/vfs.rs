//! Layered virtual file system for content.
//!
//! Content lives in *layers* (`base`, then mods in load order). Each layer is a
//! [`FileSource`]: a directory on disk ([`DiskSource`]) or an in-memory tree
//! ([`MemorySource`], used by tests and tools). All file access goes through the
//! trait, so the loader never touches `std::fs` directly.
//!
//! The VFS is the trust boundary for paths (ADR-016: content is untrusted):
//!
//! - A [`VPath`] is always relative to its layer root. Absolute paths (`/x`,
//!   `C:\x`), `..`, `.`, empty components, backslashes and control characters are
//!   rejected when the path is parsed, so a path cannot name anything outside the
//!   root.
//! - Symbolic links are rejected, not followed: [`DiskSource`] checks every
//!   component of every access with `symlink_metadata`, and a scan that meets a
//!   link reports it as an error.
//! - Every read is bounded ([`Limits`]): file size, file count, directory depth
//!   and total bytes.
//!
//! One residual race remains: a path can be swapped for a link between the check
//! and the open. Content directories are as trusted as the game binary; the VFS
//! stops *content* from reaching outside, not a hostile process that can already
//! write there.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::diag::{Code, Diagnostic, Diagnostics};
use crate::limits::{Limits, MAX_COMPONENT_LEN, MAX_PATH_LEN};

/// Why a path was rejected.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// The path starts with `/` (or `\`), or names a drive.
    #[error("absolute paths are not allowed: `{0}`")]
    Absolute(String),
    /// A component is `..`.
    #[error("`..` is not allowed in a path: `{0}`")]
    ParentDir(String),
    /// A component is `.`.
    #[error("`.` is not allowed in a path: `{0}`")]
    CurrentDir(String),
    /// Two slashes in a row, or a trailing slash.
    #[error("empty path component in `{0}`")]
    EmptyComponent(String),
    /// A backslash, a colon or a control character.
    #[error("`{0}` contains a character that is not allowed in a content path")]
    BadCharacter(String),
    /// Longer than [`MAX_PATH_LEN`] or a component longer than [`MAX_COMPONENT_LEN`].
    #[error("path is too long: `{0}`")]
    TooLong(String),
}

/// A validated path relative to a layer root, with `/` separators.
///
/// The empty path is the root itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VPath(String);

impl VPath {
    /// The layer root.
    pub fn root() -> VPath {
        VPath(String::new())
    }

    /// Parses and validates `text`.
    ///
    /// # Errors
    ///
    /// Rejects absolute paths, `..`, `.`, empty components, backslashes, colons,
    /// control characters and over-long paths.
    pub fn parse(text: &str) -> Result<VPath, PathError> {
        if text.is_empty() {
            return Ok(VPath::root());
        }
        if text.len() > MAX_PATH_LEN {
            return Err(PathError::TooLong(truncate(text)));
        }
        if text.starts_with('/') || text.starts_with('\\') {
            return Err(PathError::Absolute(text.to_string()));
        }
        for component in text.split('/') {
            check_component(component, text)?;
        }
        Ok(VPath(text.to_string()))
    }

    /// The path of the child `name` of this directory.
    ///
    /// # Errors
    ///
    /// As [`VPath::parse`], for the single component `name` and the joined path.
    pub fn join(&self, name: &str) -> Result<VPath, PathError> {
        check_component(name, name)?;
        if self.0.is_empty() {
            VPath::parse(name)
        } else {
            VPath::parse(&format!("{}/{name}", self.0))
        }
    }

    /// The path text, empty for the root.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is the layer root.
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// The components, outermost first.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/').filter(|part| !part.is_empty())
    }

    /// The last component.
    pub fn file_name(&self) -> Option<&str> {
        self.components().last()
    }
}

impl fmt::Display for VPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn truncate(text: &str) -> String {
    text.chars().take(64).collect()
}

fn check_component(component: &str, whole: &str) -> Result<(), PathError> {
    if component.is_empty() {
        return Err(PathError::EmptyComponent(truncate(whole)));
    }
    if component == ".." {
        return Err(PathError::ParentDir(truncate(whole)));
    }
    if component == "." {
        return Err(PathError::CurrentDir(truncate(whole)));
    }
    if component.len() > MAX_COMPONENT_LEN {
        return Err(PathError::TooLong(truncate(whole)));
    }
    if component
        .chars()
        .any(|c| c == '\\' || c == ':' || c == '/' || c.is_control())
    {
        return Err(PathError::BadCharacter(truncate(whole)));
    }
    Ok(())
}

/// What a directory entry is. Links are reported as such, never followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link (or, on Windows, another reparse point).
    Symlink,
    /// Anything else: socket, device, pipe, a name that is not UTF-8.
    Other,
}

/// One entry of a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// File name (one component).
    pub name: String,
    /// What it is.
    pub kind: EntryKind,
}

/// A file access failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FsError {
    /// No such file or directory.
    #[error("`{0}` does not exist")]
    NotFound(String),
    /// The path is, or passes through, a symbolic link.
    #[error("`{0}` is or passes through a symbolic link, which content may not use")]
    Symlink(String),
    /// A directory was expected.
    #[error("`{0}` is not a directory")]
    NotADirectory(String),
    /// A regular file was expected.
    #[error("`{0}` is not a regular file")]
    NotAFile(String),
    /// The file is larger than the ceiling.
    #[error("`{path}` is larger than the {limit} byte limit")]
    TooLarge {
        /// The file.
        path: String,
        /// The ceiling it exceeded.
        limit: u64,
    },
    /// A directory (or a layer) holds more entries than the ceiling.
    #[error("`{path}` holds more than {limit} directory entries")]
    TooManyEntries {
        /// The directory.
        path: String,
        /// The ceiling it exceeded.
        limit: usize,
    },
    /// Any other I/O failure.
    #[error("cannot read `{path}`: {message}")]
    Io {
        /// The path.
        path: String,
        /// What the operating system said.
        message: String,
    },
}

impl FsError {
    /// The diagnostic code this failure is reported under.
    pub fn code(&self) -> Code {
        match self {
            FsError::Symlink(_) => Code::SYMLINK,
            FsError::TooLarge { .. } | FsError::TooManyEntries { .. } => Code::LIMIT,
            _ => Code::IO,
        }
    }
}

/// Where a layer's files come from. All file I/O of the content loader goes
/// through this trait.
pub trait FileSource: Send + Sync {
    /// Lists a directory, sorted by name. Links appear as [`EntryKind::Symlink`].
    /// At most `limit` entries are read; a larger directory is an error, so a
    /// directory of millions of files is never loaded whole.
    ///
    /// # Errors
    ///
    /// Fails if `dir` does not exist, is not a directory, is or passes through a
    /// link, holds more than `limit` entries, or cannot be read.
    fn list_dir(&self, dir: &VPath, limit: usize) -> Result<Vec<DirEntry>, FsError>;

    /// Reads a regular file of at most `limit` bytes.
    ///
    /// # Errors
    ///
    /// Fails if the file does not exist, is not a regular file, is or passes
    /// through a link, exceeds `limit`, or cannot be read.
    fn read_file(&self, path: &VPath, limit: u64) -> Result<Vec<u8>, FsError>;
}

/// A layer backed by a directory on disk.
#[derive(Clone, Debug)]
pub struct DiskSource {
    root: PathBuf,
}

impl DiskSource {
    /// Opens `root` (which must be an existing directory; the root itself is
    /// trusted and may be reached through a link, everything below it may not).
    ///
    /// # Errors
    ///
    /// Fails if `root` does not exist or is not a directory.
    pub fn new(root: impl AsRef<Path>) -> Result<DiskSource, FsError> {
        let shown = root.as_ref().display().to_string();
        let canonical =
            std::fs::canonicalize(root.as_ref()).map_err(|error| io_error(&shown, &error))?;
        if !canonical.is_dir() {
            return Err(FsError::NotADirectory(shown));
        }
        Ok(DiskSource { root: canonical })
    }

    /// Resolves `path` below the root, checking every component for links.
    fn resolve(&self, path: &VPath) -> Result<(PathBuf, std::fs::Metadata), FsError> {
        let mut current = self.root.clone();
        let mut metadata =
            std::fs::symlink_metadata(&current).map_err(|error| io_error(path.as_str(), &error))?;
        for component in path.components() {
            current.push(component);
            metadata = std::fs::symlink_metadata(&current)
                .map_err(|error| io_error(path.as_str(), &error))?;
            if is_link(&metadata) {
                return Err(FsError::Symlink(path.to_string()));
            }
        }
        Ok((current, metadata))
    }
}

fn io_error(path: &str, error: &std::io::Error) -> FsError {
    if error.kind() == std::io::ErrorKind::NotFound {
        FsError::NotFound(path.to_string())
    } else {
        FsError::Io {
            path: path.to_string(),
            message: error.to_string(),
        }
    }
}

#[cfg(windows)]
fn is_link(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

impl FileSource for DiskSource {
    fn list_dir(&self, dir: &VPath, limit: usize) -> Result<Vec<DirEntry>, FsError> {
        let (path, metadata) = self.resolve(dir)?;
        if !metadata.is_dir() {
            return Err(FsError::NotADirectory(dir.to_string()));
        }
        let reader = std::fs::read_dir(&path).map_err(|error| io_error(dir.as_str(), &error))?;
        let mut entries = Vec::new();
        for entry in reader {
            if entries.len() >= limit {
                return Err(FsError::TooManyEntries {
                    path: dir.to_string(),
                    limit,
                });
            }
            let entry = entry.map_err(|error| io_error(dir.as_str(), &error))?;
            let file_type = entry
                .file_type()
                .map_err(|error| io_error(dir.as_str(), &error))?;
            let (name, named) = match entry.file_name().into_string() {
                Ok(name) => (name, true),
                Err(raw) => (raw.to_string_lossy().into_owned(), false),
            };
            let kind = if !named {
                EntryKind::Other
            } else if file_type.is_symlink() {
                EntryKind::Symlink
            } else if file_type.is_dir() {
                #[cfg(windows)]
                {
                    // A junction reports as a directory; ask for the attributes.
                    match entry.metadata() {
                        Ok(metadata) if is_link(&metadata) => EntryKind::Symlink,
                        _ => EntryKind::Dir,
                    }
                }
                #[cfg(not(windows))]
                EntryKind::Dir
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            entries.push(DirEntry { name, kind });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn read_file(&self, path: &VPath, limit: u64) -> Result<Vec<u8>, FsError> {
        let (resolved, metadata) = self.resolve(path)?;
        if !metadata.is_file() {
            return Err(FsError::NotAFile(path.to_string()));
        }
        if metadata.len() > limit {
            return Err(FsError::TooLarge {
                path: path.to_string(),
                limit,
            });
        }
        let file =
            std::fs::File::open(&resolved).map_err(|error| io_error(path.as_str(), &error))?;
        let mut bytes = Vec::new();
        // The size above can be stale; the read itself is bounded too.
        file.take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| io_error(path.as_str(), &error))?;
        if bytes.len() as u64 > limit {
            return Err(FsError::TooLarge {
                path: path.to_string(),
                limit,
            });
        }
        Ok(bytes)
    }
}

#[derive(Clone, Debug)]
enum MemoryEntry {
    File(Vec<u8>),
    Symlink,
}

/// A layer held in memory. Symbolic links can be simulated so the rejection
/// rules are testable on every platform.
#[derive(Clone, Debug, Default)]
pub struct MemorySource {
    entries: BTreeMap<String, MemoryEntry>,
}

impl MemorySource {
    /// An empty tree.
    pub fn new() -> MemorySource {
        MemorySource::default()
    }

    /// Adds (or replaces) a file; parent directories are implied.
    ///
    /// # Errors
    ///
    /// Fails if `path` is not a valid [`VPath`].
    pub fn insert_file(
        &mut self,
        path: &str,
        contents: impl Into<Vec<u8>>,
    ) -> Result<(), PathError> {
        let path = VPath::parse(path)?;
        self.entries
            .insert(path.to_string(), MemoryEntry::File(contents.into()));
        Ok(())
    }

    /// Adds a symbolic link entry at `path`.
    ///
    /// # Errors
    ///
    /// Fails if `path` is not a valid [`VPath`].
    pub fn insert_symlink(&mut self, path: &str) -> Result<(), PathError> {
        let path = VPath::parse(path)?;
        self.entries.insert(path.to_string(), MemoryEntry::Symlink);
        Ok(())
    }

    fn check_links(&self, path: &VPath) -> Result<(), FsError> {
        let mut prefix = String::new();
        for component in path.components() {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            if matches!(self.entries.get(&prefix), Some(MemoryEntry::Symlink)) {
                return Err(FsError::Symlink(path.to_string()));
            }
        }
        Ok(())
    }
}

impl FileSource for MemorySource {
    fn list_dir(&self, dir: &VPath, limit: usize) -> Result<Vec<DirEntry>, FsError> {
        self.check_links(dir)?;
        if matches!(self.entries.get(dir.as_str()), Some(MemoryEntry::File(_))) {
            return Err(FsError::NotADirectory(dir.to_string()));
        }
        let prefix = if dir.is_root() {
            String::new()
        } else {
            format!("{}/", dir.as_str())
        };
        let mut children: BTreeMap<String, EntryKind> = BTreeMap::new();
        // Only the entries below `dir`: a range scan, not a pass over the whole
        // tree for every directory.
        for (key, entry) in self.entries.range(prefix.clone()..) {
            let Some(rest) = key.strip_prefix(&prefix) else {
                break;
            };
            match rest.split_once('/') {
                Some((first, _)) => {
                    children.entry(first.to_string()).or_insert(EntryKind::Dir);
                }
                None => {
                    let kind = match entry {
                        MemoryEntry::File(_) => EntryKind::File,
                        MemoryEntry::Symlink => EntryKind::Symlink,
                    };
                    children.insert(rest.to_string(), kind);
                }
            }
            if children.len() > limit {
                return Err(FsError::TooManyEntries {
                    path: dir.to_string(),
                    limit,
                });
            }
        }
        if children.is_empty() && !dir.is_root() {
            return Err(FsError::NotFound(dir.to_string()));
        }
        if children.len() > limit {
            return Err(FsError::TooManyEntries {
                path: dir.to_string(),
                limit,
            });
        }
        Ok(children
            .into_iter()
            .map(|(name, kind)| DirEntry { name, kind })
            .collect())
    }

    fn read_file(&self, path: &VPath, limit: u64) -> Result<Vec<u8>, FsError> {
        self.check_links(path)?;
        match self.entries.get(path.as_str()) {
            Some(MemoryEntry::File(bytes)) => {
                if bytes.len() as u64 > limit {
                    Err(FsError::TooLarge {
                        path: path.to_string(),
                        limit,
                    })
                } else {
                    Ok(bytes.clone())
                }
            }
            Some(MemoryEntry::Symlink) => Err(FsError::Symlink(path.to_string())),
            None => Err(FsError::NotFound(path.to_string())),
        }
    }
}

/// Why a layer could not be added or a file could not be read through the VFS.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VfsError {
    /// The path is not a valid [`VPath`].
    #[error(transparent)]
    Path(#[from] PathError),
    /// The access failed.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// Layer names are 1-64 characters of `A-Z a-z 0-9 _ - .`, not starting with a dot.
    #[error("`{0}` is not a valid layer name")]
    BadLayerName(String),
    /// Two layers share a name.
    #[error("layer `{0}` is added twice")]
    DuplicateLayer(String),
    /// More layers than [`Limits::max_layers`].
    #[error("more than {0} layers")]
    TooManyLayers(usize),
    /// No layer with that index.
    #[error("no layer {0}")]
    NoSuchLayer(usize),
}

/// Whether `name` is a valid layer name.
pub(crate) fn is_valid_layer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

struct Layer {
    name: String,
    source: Box<dyn FileSource>,
}

/// A content file as read from a layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFile {
    /// Index of the layer.
    pub layer: usize,
    /// Path inside the layer.
    pub path: VPath,
    /// File contents.
    pub bytes: Vec<u8>,
}

/// The directory at the root of a layer that holds its interface definitions.
///
/// The UI pipeline reads it (`<layer>/ui` is a UI layer of its own); the content loader skips it,
/// so a layer may carry both game content and interface, and the interface never changes the
/// content or its fingerprint.
pub const UI_DIR: &str = "ui";

/// An ordered stack of layers: the first is the base, later layers are applied
/// on top of earlier ones.
pub struct Vfs {
    layers: Vec<Layer>,
    limits: Limits,
}

impl Default for Vfs {
    fn default() -> Self {
        Vfs::new()
    }
}

impl Vfs {
    /// An empty VFS with the default [`Limits`].
    pub fn new() -> Vfs {
        Vfs::with_limits(Limits::default())
    }

    /// An empty VFS with explicit limits.
    pub fn with_limits(limits: Limits) -> Vfs {
        Vfs {
            layers: Vec::new(),
            limits,
        }
    }

    /// The limits in force.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Adds a layer on top of the existing ones.
    ///
    /// # Errors
    ///
    /// Fails on an invalid or duplicate name, or when there are too many layers.
    pub fn add_layer(
        &mut self,
        name: impl Into<String>,
        source: impl FileSource + 'static,
    ) -> Result<usize, VfsError> {
        let name = name.into();
        if !is_valid_layer_name(&name) {
            return Err(VfsError::BadLayerName(name));
        }
        if self.layers.iter().any(|layer| layer.name == name) {
            return Err(VfsError::DuplicateLayer(name));
        }
        if self.layers.len() >= self.limits.max_layers {
            return Err(VfsError::TooManyLayers(self.limits.max_layers));
        }
        self.layers.push(Layer {
            name,
            source: Box::new(source),
        });
        Ok(self.layers.len() - 1)
    }

    /// Layer names, base first.
    pub fn layer_names(&self) -> Vec<&str> {
        self.layers
            .iter()
            .map(|layer| layer.name.as_str())
            .collect()
    }

    /// Reads `path` from layer `layer`. The path is validated first, so `..` and
    /// absolute paths never reach the source.
    ///
    /// # Errors
    ///
    /// Fails on an invalid path, a missing layer or file, a link, or a file over
    /// [`Limits::max_file_bytes`].
    pub fn read(&self, layer: usize, path: &str) -> Result<Vec<u8>, VfsError> {
        let path = VPath::parse(path)?;
        let layer = self.layers.get(layer).ok_or(VfsError::NoSuchLayer(layer))?;
        Ok(layer.source.read_file(&path, self.limits.max_file_bytes)?)
    }

    /// Display name of a file: `<layer>/<path>`.
    pub(crate) fn display_name(&self, layer: usize, path: &VPath) -> String {
        let name = self
            .layers
            .get(layer)
            .map_or("?", |layer| layer.name.as_str());
        format!("{name}/{path}")
    }

    /// Reads every `.jsonc` and `.json` file of every layer, base first, in a
    /// deterministic order (directories depth first, names sorted bytewise). The
    /// [`UI_DIR`] directory at the root of a layer is skipped.
    /// Problems become diagnostics; files that were fine are still returned.
    pub(crate) fn scan(&self, diagnostics: &mut Diagnostics) -> Vec<RawFile> {
        let mut files = Vec::new();
        let mut total = 0u64;
        for (index, layer) in self.layers.iter().enumerate() {
            let mut state = ScanState {
                vfs: self,
                layer: index,
                source: layer.source.as_ref(),
                count: 0,
                entries: 0,
                total: &mut total,
                stop: false,
            };
            state.walk(&VPath::root(), 0, &mut files, diagnostics);
            if state.stop {
                break;
            }
        }
        files
    }
}

struct ScanState<'a> {
    vfs: &'a Vfs,
    layer: usize,
    source: &'a dyn FileSource,
    count: usize,
    /// Directory entries listed so far in this layer, of any kind.
    entries: usize,
    total: &'a mut u64,
    stop: bool,
}

impl ScanState<'_> {
    fn report(&self, diagnostics: &mut Diagnostics, code: Code, path: &VPath, message: String) {
        diagnostics.push(Diagnostic::error(
            code,
            format!("{}: {message}", self.vfs.display_name(self.layer, path)),
        ));
    }

    fn walk(
        &mut self,
        dir: &VPath,
        depth: usize,
        files: &mut Vec<RawFile>,
        diagnostics: &mut Diagnostics,
    ) {
        let limits = self.vfs.limits();
        let remaining = limits.max_entries_per_layer.saturating_sub(self.entries);
        let entries = match self.source.list_dir(dir, remaining) {
            Ok(entries) => entries,
            Err(error) => {
                if matches!(error, FsError::TooManyEntries { .. }) {
                    self.stop = true;
                }
                self.report(diagnostics, error.code(), dir, error.to_string());
                return;
            }
        };
        self.entries += entries.len();
        for entry in entries {
            if self.stop {
                return;
            }
            let path = match dir.join(&entry.name) {
                Ok(path) => path,
                Err(error) => {
                    self.report(diagnostics, Code::PATH, dir, error.to_string());
                    continue;
                }
            };
            match entry.kind {
                EntryKind::Symlink => self.report(
                    diagnostics,
                    Code::SYMLINK,
                    &path,
                    "symbolic links are not allowed in content layers".to_string(),
                ),
                EntryKind::Other => self.report(
                    diagnostics,
                    Code::IO,
                    &path,
                    "not a regular file or directory".to_string(),
                ),
                // The interface definitions of a layer live in `ui/` and are read by the UI
                // pipeline; they are not game content.
                EntryKind::Dir if dir.is_root() && entry.name == UI_DIR => {}
                EntryKind::Dir => {
                    if depth + 1 > limits.max_dir_depth {
                        self.report(
                            diagnostics,
                            Code::LIMIT,
                            &path,
                            format!("directories nest more than {} deep", limits.max_dir_depth),
                        );
                    } else {
                        self.walk(&path, depth + 1, files, diagnostics);
                    }
                }
                EntryKind::File => {
                    if !(entry.name.ends_with(".jsonc") || entry.name.ends_with(".json")) {
                        continue;
                    }
                    self.count += 1;
                    if self.count > limits.max_files_per_layer {
                        self.report(
                            diagnostics,
                            Code::LIMIT,
                            &path,
                            format!(
                                "more than {} content files in one layer",
                                limits.max_files_per_layer
                            ),
                        );
                        self.stop = true;
                        return;
                    }
                    match self.source.read_file(&path, limits.max_file_bytes) {
                        Ok(bytes) => {
                            *self.total += bytes.len() as u64;
                            if *self.total > limits.max_total_bytes {
                                self.report(
                                    diagnostics,
                                    Code::LIMIT,
                                    &path,
                                    format!(
                                        "content exceeds {} bytes in total",
                                        limits.max_total_bytes
                                    ),
                                );
                                self.stop = true;
                                return;
                            }
                            files.push(RawFile {
                                layer: self.layer,
                                path,
                                bytes,
                            });
                        }
                        Err(error) => {
                            self.report(diagnostics, error.code(), &path, error.to_string())
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_reject_escapes() {
        for bad in [
            "/etc/passwd",
            "\\x",
            "a/../b",
            "..",
            "./a",
            "a//b",
            "a/",
            "C:\\x",
            "a\\b",
            "a\0b",
        ] {
            assert!(VPath::parse(bad).is_err(), "{bad:?} must be rejected");
        }
        assert!(VPath::parse("events/a.jsonc").is_ok());
        assert!(VPath::parse("").unwrap().is_root());
    }

    #[test]
    fn memory_source_lists_sorted_children() {
        let mut source = MemorySource::new();
        source.insert_file("b/x.jsonc", "1").unwrap();
        source.insert_file("a.jsonc", "2").unwrap();
        let names: Vec<_> = source
            .list_dir(&VPath::root(), 100)
            .unwrap()
            .into_iter()
            .map(|entry| (entry.name, entry.kind))
            .collect();
        assert_eq!(
            names,
            vec![
                ("a.jsonc".to_string(), EntryKind::File),
                ("b".to_string(), EntryKind::Dir)
            ]
        );
    }
}
