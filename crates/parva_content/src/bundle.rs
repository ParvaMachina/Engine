//! The canonical source bundle of a content build (ADR-017, tasarım g).
//!
//! A replay or a crash package must be runnable on another machine, so it
//! embeds the content it was recorded against. A [`ContentBundle`] is that
//! content: the layer names, in order, and every content file of every layer,
//! in the order the loader reads them. It holds *sources*, not the compiled
//! [`ContentDb`](crate::ContentDb): the receiver compiles it with its own build
//! of the game and checks the content fingerprint, which is what makes a
//! replayed swap trustworthy.
//!
//! The byte form ([`encode`](ContentBundle::encode)) is canonical: the same
//! sources always give the same bytes. It is not compressed; the container that
//! embeds it (the replay) compresses its sections. The bundle's
//! [`source_fingerprint`](ContentBundle::source_fingerprint) equals
//! [`ContentDb::source_fingerprint`](crate::ContentDb::source_fingerprint) of
//! the build it was taken from, and [`decode`](ContentBundle::decode) refuses
//! bytes whose files do not match the fingerprint they carry.
//!
//! The bundle is as untrusted as any content: [`decode`](ContentBundle::decode)
//! applies the [`Limits`] and builds nothing before they pass.
//!
//! Layout, all integers little-endian (`CanonWriter`): the magic `PCBN`, a `u32`
//! format number (1), the 32 bytes of the source fingerprint, the number of
//! layers, then per layer its name, the number of files and per file the path
//! and the contents (strings and contents are prefixed with a `u64` length).

use std::collections::BTreeSet;

use parva_det::CanonWriter;

use crate::compile::{ContentError, source_fingerprint_of};
use crate::diag::Diagnostics;
use crate::fingerprint::Fingerprint;
use crate::limits::Limits;
use crate::vfs::{MemorySource, PathError, VPath, Vfs, VfsError, is_valid_layer_name};

const MAGIC: &[u8; 4] = b"PCBN";
const FORMAT: u32 = 1;

/// Why bytes are not a content bundle.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BundleError {
    /// The bytes do not start with the bundle magic.
    #[error("not a content bundle (bad magic)")]
    BadMagic,
    /// A format number this build does not know.
    #[error("unsupported content bundle format {0}")]
    UnsupportedFormat(u32),
    /// The bytes end inside a field.
    #[error("the content bundle is truncated")]
    Truncated,
    /// Bytes remain after the last layer.
    #[error("the content bundle has trailing bytes")]
    TrailingBytes,
    /// A name or a path is not valid UTF-8.
    #[error("the content bundle holds text that is not UTF-8")]
    NotUtf8,
    /// A layer name is not a valid layer name.
    #[error("`{0}` is not a valid layer name")]
    BadLayerName(String),
    /// Two layers share a name.
    #[error("layer `{0}` appears twice")]
    DuplicateLayer(String),
    /// A path is not a valid content path.
    #[error(transparent)]
    BadPath(#[from] PathError),
    /// A layer lists a path twice.
    #[error("`{0}` appears twice in one layer")]
    DuplicatePath(String),
    /// A ceiling of [`Limits`] is exceeded.
    #[error("the content bundle exceeds a limit: {0}")]
    Limit(&'static str),
    /// The files do not hash to the fingerprint the bundle carries.
    #[error("the content bundle is corrupt: its files do not match its fingerprint")]
    FingerprintMismatch,
}

/// One content file of a bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleFile {
    /// The path inside the layer.
    pub path: VPath,
    /// The contents.
    pub bytes: Vec<u8>,
}

/// One layer of a bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleLayer {
    /// The layer's name.
    pub name: String,
    /// Its content files, in the order the loader reads them.
    pub files: Vec<BundleFile>,
}

/// The content files of a [`Vfs`], captured to be embedded or exported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentBundle {
    layers: Vec<BundleLayer>,
}

impl ContentBundle {
    /// Reads every content file of `vfs`.
    ///
    /// # Errors
    ///
    /// Fails with the diagnostics of the scan (an unreadable layer, a link, a
    /// ceiling) like a build would.
    pub fn from_vfs(vfs: &Vfs) -> Result<ContentBundle, ContentError> {
        let mut diagnostics = Diagnostics::for_limits(vfs.limits());
        let raw = vfs.scan(&mut diagnostics);
        if diagnostics.has_errors() {
            return Err(ContentError::from_diagnostics(diagnostics));
        }
        let mut layers: Vec<BundleLayer> = vfs
            .layer_names()
            .into_iter()
            .map(|name| BundleLayer {
                name: name.to_string(),
                files: Vec::new(),
            })
            .collect();
        for file in raw {
            if let Some(layer) = layers.get_mut(file.layer) {
                layer.files.push(BundleFile {
                    path: file.path,
                    bytes: file.bytes,
                });
            }
        }
        Ok(ContentBundle { layers })
    }

    /// The layers, base first.
    pub fn layers(&self) -> &[BundleLayer] {
        &self.layers
    }

    /// Number of files in all layers.
    pub fn file_count(&self) -> usize {
        self.layers.iter().map(|layer| layer.files.len()).sum()
    }

    /// Bytes in all files.
    pub fn byte_count(&self) -> u64 {
        self.layers
            .iter()
            .flat_map(|layer| layer.files.iter())
            .map(|file| file.bytes.len() as u64)
            .sum()
    }

    /// The fingerprint of the sources: equal to
    /// [`ContentDb::source_fingerprint`](crate::ContentDb::source_fingerprint)
    /// of a build of them.
    pub fn source_fingerprint(&self) -> Fingerprint {
        let names: Vec<&str> = self
            .layers
            .iter()
            .map(|layer| layer.name.as_str())
            .collect();
        let files: Vec<(usize, &str, &[u8])> = self
            .layers
            .iter()
            .enumerate()
            .flat_map(|(index, layer)| {
                layer
                    .files
                    .iter()
                    .map(move |file| (index, file.path.as_str(), file.bytes.as_slice()))
            })
            .collect();
        source_fingerprint_of(&names, &files)
    }

    /// The layers as an in-memory [`Vfs`] under `limits`, ready for a build.
    ///
    /// # Errors
    ///
    /// Fails if a layer name or a file is rejected by the VFS (an invalid name,
    /// more layers than the limits allow).
    pub fn to_vfs(&self, limits: Limits) -> Result<Vfs, VfsError> {
        let mut vfs = Vfs::with_limits(limits);
        for layer in &self.layers {
            let mut source = MemorySource::new();
            for file in &layer.files {
                source.insert_file(file.path.as_str(), file.bytes.clone())?;
            }
            vfs.add_layer(layer.name.clone(), source)?;
        }
        Ok(vfs)
    }

    /// The canonical bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = CanonWriter::new_vec();
        writer.write_raw(MAGIC);
        writer.write_u32(FORMAT);
        writer.write_raw(self.source_fingerprint().as_bytes());
        writer.write_len(self.layers.len());
        for layer in &self.layers {
            writer.write_str(&layer.name);
            writer.write_len(layer.files.len());
            for file in &layer.files {
                writer.write_str(file.path.as_str());
                writer.write_bytes_prefixed(&file.bytes);
            }
        }
        writer.into_inner()
    }

    /// Reads [`encode`](ContentBundle::encode) output, checking it against
    /// `limits` and against its own fingerprint.
    ///
    /// # Errors
    ///
    /// Fails on anything that is not a well-formed bundle within the limits.
    pub fn decode(bytes: &[u8], limits: &Limits) -> Result<ContentBundle, BundleError> {
        let mut reader = Reader { bytes, at: 0 };
        if reader.take(4)? != MAGIC {
            return Err(BundleError::BadMagic);
        }
        let format = u32::from_le_bytes(reader.array()?);
        if format != FORMAT {
            return Err(BundleError::UnsupportedFormat(format));
        }
        let fingerprint = Fingerprint::from_bytes(reader.array()?);
        let layer_count = reader.count()?;
        if layer_count > limits.max_layers {
            return Err(BundleError::Limit("more layers than max_layers"));
        }
        let mut layers = Vec::new();
        let mut total = 0u64;
        let mut names = BTreeSet::new();
        for _ in 0..layer_count {
            let name = reader.string()?;
            if !is_valid_layer_name(&name) {
                return Err(BundleError::BadLayerName(name));
            }
            if !names.insert(name.clone()) {
                return Err(BundleError::DuplicateLayer(name));
            }
            let file_count = reader.count()?;
            if file_count > limits.max_files_per_layer {
                return Err(BundleError::Limit("more files than max_files_per_layer"));
            }
            let mut files = Vec::new();
            let mut paths = BTreeSet::new();
            for _ in 0..file_count {
                let path = VPath::parse(&reader.string()?)?;
                if path.is_root() {
                    return Err(BundleError::BadPath(PathError::EmptyComponent(
                        String::new(),
                    )));
                }
                if !paths.insert(path.clone()) {
                    return Err(BundleError::DuplicatePath(path.to_string()));
                }
                let contents = reader.bytes()?;
                if contents.len() as u64 > limits.max_file_bytes {
                    return Err(BundleError::Limit("a file is larger than max_file_bytes"));
                }
                total += contents.len() as u64;
                if total > limits.max_total_bytes {
                    return Err(BundleError::Limit("more bytes than max_total_bytes"));
                }
                files.push(BundleFile {
                    path,
                    bytes: contents.to_vec(),
                });
            }
            layers.push(BundleLayer { name, files });
        }
        if reader.at != bytes.len() {
            return Err(BundleError::TrailingBytes);
        }
        let bundle = ContentBundle { layers };
        if bundle.source_fingerprint() != fingerprint {
            return Err(BundleError::FingerprintMismatch);
        }
        Ok(bundle)
    }
}

/// A bounds-checked cursor; nothing is allocated before its length is known to
/// fit in the bytes that remain.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], BundleError> {
        let end = self.at.checked_add(len).ok_or(BundleError::Truncated)?;
        let slice = self.bytes.get(self.at..end).ok_or(BundleError::Truncated)?;
        self.at = end;
        Ok(slice)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], BundleError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn length(&mut self) -> Result<usize, BundleError> {
        usize::try_from(u64::from_le_bytes(self.array()?)).map_err(|_| BundleError::Truncated)
    }

    /// A count of items that each take at least one byte, so it cannot exceed
    /// the bytes left.
    fn count(&mut self) -> Result<usize, BundleError> {
        let count = self.length()?;
        if count > self.bytes.len() - self.at {
            return Err(BundleError::Truncated);
        }
        Ok(count)
    }

    fn bytes(&mut self) -> Result<&'a [u8], BundleError> {
        let len = self.length()?;
        self.take(len)
    }

    fn string(&mut self) -> Result<String, BundleError> {
        std::str::from_utf8(self.bytes()?)
            .map(str::to_string)
            .map_err(|_| BundleError::NotUtf8)
    }
}
