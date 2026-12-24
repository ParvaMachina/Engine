//! Loading translations: FTL files of the content layers, in layer order, into
//! [`parva_l10n::Localization`].
//!
//! `parva_l10n` reads no files (it takes `(locale, layer, path, text)`); this module is the
//! reader. FTL files of a mod are untrusted input like the rest of its content, so the read
//! goes through the content pipeline's file abstraction ([`FileSource`]: paths cannot leave the
//! layer, links are refused) and carries ceilings of its own: file size, files per layer, total
//! bytes, directory depth and entries per directory. A limit is a reported error, never a
//! panic or an unbounded allocation.
//!
//! # Layout
//!
//! Inside a layer's translation root:
//!
//! ```text
//! l10n/
//!   en/ui.ftl           files below a directory named after a locale tag
//!   en/events/famine.ftl
//!   tr.ftl              or one file named after the tag
//! ```
//!
//! Layers are applied in the order given (base first), and inside a layer in name order, so a
//! message a later source defines again replaces the earlier one (`Localization::add_source`).
//!
//! # Reload
//!
//! [`FtlLayers::load_into`] reads **everything first**. When the read fails (a limit, an I/O
//! error, a file that is not UTF-8) nothing is applied and the localization keeps what it
//! had. When it works, the old sources are dropped and the new ones added; FTL syntax and
//! markup errors do not block that (Fluent skips the broken entry and loads the rest, as
//! `parva_l10n` documents) and come back as diagnostics.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parva_content::vfs::{DirEntry, EntryKind, FsError, PathError};
use parva_content::{DiskSource, FileSource, Severity, VPath};
use parva_l10n::{L10nDiag, Locale, Localization};

/// Largest FTL file read, in bytes.
pub const MAX_FTL_FILE_BYTES: u64 = 1024 * 1024;

/// Most FTL files read from one layer.
pub const MAX_FTL_FILES: usize = 1024;

/// Most bytes read from all layers together.
pub const MAX_FTL_TOTAL_BYTES: u64 = 16 * 1024 * 1024;

/// Deepest directory nesting below the translation root (the locale directory counts as 1).
pub const MAX_FTL_DEPTH: usize = 6;

/// Most entries listed in one directory.
pub const MAX_FTL_ENTRIES: usize = 4096;

/// Most layers.
pub const MAX_FTL_LAYERS: usize = 32;

/// Most issues kept; the rest are counted in one closing line. The first error is kept even
/// when warnings have already filled the list, so a refused load is never reported as a
/// successful one.
pub const MAX_FTL_ISSUES: usize = 100;

/// A [`FileSource`] shared by reference counting, so a layer can be read again on every
/// reload (the content pipeline takes its sources by value).
#[derive(Clone)]
pub struct SharedSource(Arc<dyn FileSource>);

impl SharedSource {
    /// Shares `source`.
    pub fn new(source: impl FileSource + 'static) -> SharedSource {
        SharedSource(Arc::new(source))
    }
}

impl std::fmt::Debug for SharedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedSource")
    }
}

impl FileSource for SharedSource {
    fn list_dir(&self, dir: &VPath, limit: usize) -> Result<Vec<DirEntry>, FsError> {
        self.0.list_dir(dir, limit)
    }

    fn read_file(&self, path: &VPath, limit: u64) -> Result<Vec<u8>, FsError> {
        self.0.read_file(path, limit)
    }
}

/// One content layer's translations.
#[derive(Clone, Debug)]
pub struct FtlLayer {
    name: String,
    source: SharedSource,
    root: VPath,
    dir: Option<PathBuf>,
}

impl FtlLayer {
    /// A layer named `name` whose translation root is the root of `source`.
    pub fn new(name: impl Into<String>, source: impl FileSource + 'static) -> FtlLayer {
        FtlLayer {
            name: name.into(),
            source: SharedSource::new(source),
            root: VPath::root(),
            dir: None,
        }
    }

    /// A layer over the directory `dir` on disk.
    ///
    /// # Errors
    ///
    /// Fails when `dir` is not an existing directory.
    pub fn from_dir(name: impl Into<String>, dir: impl AsRef<Path>) -> Result<FtlLayer, FsError> {
        let mut layer = FtlLayer::new(name, DiskSource::new(dir.as_ref())?);
        layer.dir = Some(dir.as_ref().to_path_buf());
        Ok(layer)
    }

    /// The directory on disk the layer reads, when it has one (what a development watcher
    /// watches).
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The same layer with its translation root `root` inside the source (`l10n`).
    ///
    /// # Errors
    ///
    /// Fails when `root` is not a valid relative path.
    pub fn at(mut self, root: &str) -> Result<FtlLayer, PathError> {
        self.root = VPath::parse(root)?;
        Ok(self)
    }

    /// The layer's name (`base`, a mod's name).
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// A problem found while reading translations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FtlIssue {
    /// An error blocks the reload; a warning does not.
    pub severity: Severity,
    /// The layer.
    pub layer: String,
    /// The path inside the layer, empty for the layer as a whole.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

impl std::fmt::Display for FtlIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}: {}", self.layer, self.message)
        } else {
            write!(f, "{}/{}: {}", self.layer, self.path, self.message)
        }
    }
}

/// One FTL file as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FtlFile {
    /// The layer it came from.
    pub layer: String,
    /// The locale it is for.
    pub locale: Locale,
    /// The path inside the layer.
    pub path: String,
    /// The text.
    pub text: String,
}

/// What reading the layers gave.
#[derive(Clone, Debug, Default)]
pub struct FtlRead {
    /// The files, in the order they are applied.
    pub files: Vec<FtlFile>,
    /// What went wrong on the way.
    pub issues: Vec<FtlIssue>,
    /// Bytes read.
    pub bytes: u64,
}

impl FtlRead {
    /// Whether anything blocks applying the files.
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == Severity::Error)
    }
}

/// What a successful reload did.
#[derive(Clone, Debug, Default)]
pub struct FtlLoad {
    /// Files added.
    pub files: usize,
    /// Bytes read.
    pub bytes: u64,
    /// Warnings of the read (a directory that is not a locale, ...).
    pub issues: Vec<FtlIssue>,
    /// Syntax and markup problems of the files, with `file:line:column`.
    pub diagnostics: Vec<L10nDiag>,
}

/// The translation sources of the content layers, base first.
#[derive(Clone, Debug, Default)]
pub struct FtlLayers {
    layers: Vec<FtlLayer>,
}

struct Reader<'a> {
    layer: &'a FtlLayer,
    read: &'a mut FtlRead,
    files: usize,
    dropped: usize,
    stop: bool,
    over_total: bool,
}

impl Reader<'_> {
    fn issue(&mut self, severity: Severity, path: &str, message: impl Into<String>) {
        // `has_errors` looks at the kept issues only: the first error must be one of them.
        let first_error = severity == Severity::Error && !self.read.has_errors();
        if self.read.issues.len() >= MAX_FTL_ISSUES && !first_error {
            self.dropped += 1;
            return;
        }
        self.read.issues.push(FtlIssue {
            severity,
            layer: self.layer.name.clone(),
            path: path.to_owned(),
            message: message.into(),
        });
    }

    fn fail(&mut self, path: &str, error: &FsError) {
        // A limit ends the layer: reading on would only produce more of the same.
        if matches!(
            error,
            FsError::TooManyEntries { .. } | FsError::TooLarge { .. }
        ) {
            self.stop = true;
        }
        self.issue(Severity::Error, path, error.to_string());
    }

    /// Reads the layer: locale directories and `<locale>.ftl` files under its root.
    fn layer(&mut self) {
        let root = self.layer.root.clone();
        let entries = match self.layer.source.list_dir(&root, MAX_FTL_ENTRIES) {
            Ok(entries) => entries,
            // A layer without translations is normal.
            Err(FsError::NotFound(_)) => return,
            Err(error) => {
                self.fail(root.as_str(), &error);
                return;
            }
        };
        for entry in entries {
            if self.stop {
                return;
            }
            let Ok(path) = root.join(&entry.name) else {
                self.issue(Severity::Warning, &entry.name, "not a valid path; skipped");
                continue;
            };
            match entry.kind {
                EntryKind::Dir => match Locale::parse(&entry.name) {
                    Ok(locale) => self.directory(&path, &entry.name, &locale, 1),
                    Err(_) => self.issue(
                        Severity::Warning,
                        &entry.name,
                        "the directory name is not a locale tag; skipped",
                    ),
                },
                EntryKind::File => {
                    let Some(tag) = entry.name.strip_suffix(".ftl") else {
                        continue;
                    };
                    match Locale::parse(tag) {
                        Ok(locale) => self.file(&path, &entry.name, &locale),
                        Err(_) => self.issue(
                            Severity::Warning,
                            &entry.name,
                            "the file name is not a locale tag; skipped",
                        ),
                    }
                }
                EntryKind::Symlink => self.issue(
                    Severity::Error,
                    &entry.name,
                    "symbolic links are not allowed in content layers",
                ),
                EntryKind::Other => self.issue(
                    Severity::Error,
                    &entry.name,
                    "not a regular file or directory",
                ),
            }
        }
    }

    fn directory(&mut self, dir: &VPath, shown: &str, locale: &Locale, depth: usize) {
        if depth > MAX_FTL_DEPTH {
            self.issue(
                Severity::Error,
                shown,
                format!("directories nest more than {MAX_FTL_DEPTH} deep"),
            );
            self.stop = true;
            return;
        }
        let entries = match self.layer.source.list_dir(dir, MAX_FTL_ENTRIES) {
            Ok(entries) => entries,
            Err(error) => {
                self.fail(shown, &error);
                return;
            }
        };
        for entry in entries {
            if self.stop {
                return;
            }
            let (Ok(path), shown_child) =
                (dir.join(&entry.name), format!("{shown}/{}", entry.name))
            else {
                self.issue(
                    Severity::Warning,
                    shown,
                    "a path that is not valid; skipped",
                );
                continue;
            };
            match entry.kind {
                EntryKind::Dir => self.directory(&path, &shown_child, locale, depth + 1),
                EntryKind::File if entry.name.ends_with(".ftl") => {
                    self.file(&path, &shown_child, locale);
                }
                EntryKind::File => {}
                EntryKind::Symlink => self.issue(
                    Severity::Error,
                    &shown_child,
                    "symbolic links are not allowed in content layers",
                ),
                EntryKind::Other => self.issue(
                    Severity::Error,
                    &shown_child,
                    "not a regular file or directory",
                ),
            }
        }
    }

    fn file(&mut self, path: &VPath, shown: &str, locale: &Locale) {
        if self.files >= MAX_FTL_FILES {
            self.issue(
                Severity::Error,
                shown,
                format!("the layer has more than {MAX_FTL_FILES} translation files"),
            );
            self.stop = true;
            return;
        }
        let remaining = MAX_FTL_TOTAL_BYTES.saturating_sub(self.read.bytes);
        let limit = MAX_FTL_FILE_BYTES.min(remaining);
        let bytes = match self.layer.source.read_file(path, limit) {
            Ok(bytes) => bytes,
            // The file did not fit into what the total leaves.
            Err(FsError::TooLarge { .. }) if remaining < MAX_FTL_FILE_BYTES => {
                self.issue(
                    Severity::Error,
                    shown,
                    format!("the translations are more than {MAX_FTL_TOTAL_BYTES} bytes together"),
                );
                self.stop = true;
                self.over_total = true;
                return;
            }
            Err(error) => {
                self.fail(shown, &error);
                return;
            }
        };
        self.files += 1;
        self.read.bytes += bytes.len() as u64;
        let Ok(text) = String::from_utf8(bytes) else {
            self.issue(Severity::Error, shown, "the file is not valid UTF-8");
            return;
        };
        let text = if text.starts_with('\u{feff}') {
            text.trim_start_matches('\u{feff}').to_owned()
        } else {
            text
        };
        self.read.files.push(FtlFile {
            layer: self.layer.name.clone(),
            locale: locale.clone(),
            path: shown.to_owned(),
            text,
        });
    }
}

impl FtlLayers {
    /// The translation sources of `layers`, base first.
    pub fn new(layers: Vec<FtlLayer>) -> FtlLayers {
        FtlLayers { layers }
    }

    /// The layers.
    pub fn layers(&self) -> &[FtlLayer] {
        &self.layers
    }

    /// Reads every layer within the ceilings. Nothing is applied.
    pub fn read(&self) -> FtlRead {
        let mut read = FtlRead::default();
        if self.layers.len() > MAX_FTL_LAYERS {
            read.issues.push(FtlIssue {
                severity: Severity::Error,
                layer: String::new(),
                path: String::new(),
                message: format!("more than {MAX_FTL_LAYERS} translation layers"),
            });
            return read;
        }
        for layer in &self.layers {
            let mut reader = Reader {
                layer,
                read: &mut read,
                files: 0,
                dropped: 0,
                stop: false,
                over_total: false,
            };
            reader.layer();
            let (dropped, over_total) = (reader.dropped, reader.over_total);
            if dropped > 0 {
                read.issues.push(FtlIssue {
                    severity: Severity::Warning,
                    layer: layer.name.clone(),
                    path: String::new(),
                    message: format!(
                        "and {dropped} more issues (at most {MAX_FTL_ISSUES} are kept)"
                    ),
                });
            }
            if over_total {
                break;
            }
        }
        read
    }

    /// Replaces the sources of `l10n` with the layers' files.
    ///
    /// # Errors
    ///
    /// The issues that blocked the reload; `l10n` is untouched then.
    pub fn load_into(&self, l10n: &mut Localization) -> Result<FtlLoad, Vec<FtlIssue>> {
        let read = self.read();
        if read.has_errors() {
            return Err(read.issues);
        }
        l10n.clear_sources();
        let mut diagnostics = Vec::new();
        for file in &read.files {
            diagnostics.extend(l10n.add_source(&file.locale, &file.layer, &file.path, &file.text));
        }
        Ok(FtlLoad {
            files: read.files.len(),
            bytes: read.bytes,
            issues: read.issues,
            diagnostics,
        })
    }
}
