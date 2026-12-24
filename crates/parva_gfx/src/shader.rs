//! WGSL loading: compile with error reporting, and a named library that survives device loss
//! and can swap a module for new text while the program runs (hot reload).
//!
//! The library never touches the file system for a reload: [`ShaderLibrary::reload`] takes the
//! new text, so a test (or a host that gets its text from somewhere else) drives it without
//! files, and the file watcher of `parva_watch` lives in the layer that wires the two.

use std::borrow::Cow;
use std::path::PathBuf;

use crate::{GfxError, Gpu};

/// Compiles a WGSL module and reports validation failures as an error instead of an
/// uncaptured wgpu error.
pub fn compile_wgsl(gpu: &Gpu, label: &str, source: &str) -> Result<wgpu::ShaderModule, GfxError> {
    gpu.ensure_alive()?;
    let scope = gpu.device().push_error_scope(wgpu::ErrorFilter::Validation);
    let module = gpu
        .device()
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(source)),
        });
    match pollster::block_on(scope.pop()) {
        None => Ok(module),
        Some(error) => Err(GfxError::Shader {
            label: label.to_owned(),
            message: error.to_string(),
        }),
    }
}

/// Runs `build` (creating pipelines, say) and turns a wgpu validation failure into an error
/// instead of an uncaptured wgpu error, which would abort the program.
pub fn with_validation<T>(
    gpu: &Gpu,
    label: &str,
    build: impl FnOnce(&wgpu::Device) -> T,
) -> Result<T, GfxError> {
    gpu.ensure_alive()?;
    let scope = gpu.device().push_error_scope(wgpu::ErrorFilter::Validation);
    let built = build(gpu.device());
    match pollster::block_on(scope.pop()) {
        None => Ok(built),
        Some(error) => Err(GfxError::Shader {
            label: label.to_owned(),
            message: error.to_string(),
        }),
    }
}

/// Where a library entry gets its WGSL text from.
#[derive(Clone, Debug)]
pub enum ShaderSource {
    /// Text compiled into the binary (`include_str!`).
    Embedded(&'static str),
    /// A file read when the module is built (development overrides). A successful
    /// [`ShaderLibrary::reload`] replaces this with [`ShaderSource::Owned`]: the entry then
    /// belongs to the reloaded text and [`ShaderLibrary::invalidate`] no longer reads the file.
    /// Pick one way to reload an entry: the file (`invalidate`) or the text (`reload`).
    File(PathBuf),
    /// Text supplied at run time. [`ShaderLibrary::reload`] stores it, so the module is built
    /// from the reloaded text again after a device rebuild.
    Owned(String),
}

struct Entry {
    name: String,
    source: ShaderSource,
    module: Option<wgpu::ShaderModule>,
}

/// Named WGSL modules, compiled on first use and again after a device rebuild.
#[derive(Default)]
pub struct ShaderLibrary {
    entries: Vec<Entry>,
    built_for: u64,
}

impl ShaderLibrary {
    /// An empty library.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers (or replaces) a module source; the module is compiled lazily.
    pub fn register(&mut self, name: &str, source: ShaderSource) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.name == name) {
            entry.source = source;
            entry.module = None;
        } else {
            self.entries.push(Entry {
                name: name.to_owned(),
                source,
                module: None,
            });
        }
    }

    /// Drops a compiled module so the next [`ShaderLibrary::module`] call re-reads its source
    /// (hot reload of a [`ShaderSource::File`]; for an entry that was [`reloaded`](Self::reload)
    /// the source is the reloaded text, not a file).
    pub fn invalidate(&mut self, name: &str) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.name == name) {
            entry.module = None;
        }
    }

    /// Drops every compiled module when the device was rebuilt since they were built.
    fn follow_generation(&mut self, gpu: &Gpu) {
        if self.built_for != gpu.generation() {
            for entry in &mut self.entries {
                entry.module = None;
            }
            self.built_for = gpu.generation();
        }
    }

    /// Replaces the text of the registered module `name` and compiles it now.
    ///
    /// Hot reload: when the new text does not compile, the error comes back and the module (and
    /// its source) stay as they were, so whoever draws with it keeps working. Callers that
    /// borrowed the module through [`ShaderLibrary::module`] keep their handle; they pick the
    /// new module up the next time they ask for it, or through
    /// [`ShaderLibrary::reload_checked`].
    pub fn reload(&mut self, gpu: &Gpu, name: &str, source: &str) -> Result<(), GfxError> {
        self.reload_checked(gpu, name, source, |_| Ok(()))
    }

    /// Like [`ShaderLibrary::reload`], but the new module must also pass `check` (building the
    /// pipelines that use it, say) before it replaces the old one. When `check` fails nothing
    /// changes and its error is returned.
    pub fn reload_checked(
        &mut self,
        gpu: &Gpu,
        name: &str,
        source: &str,
        check: impl FnOnce(&wgpu::ShaderModule) -> Result<(), GfxError>,
    ) -> Result<(), GfxError> {
        self.follow_generation(gpu);
        if !self.entries.iter().any(|e| e.name == name) {
            return Err(GfxError::Invalid(format!("unknown shader `{name}`")));
        }
        let module = compile_wgsl(gpu, name, source)?;
        check(&module)?;
        if let Some(entry) = self.entries.iter_mut().find(|e| e.name == name) {
            entry.source = ShaderSource::Owned(source.to_owned());
            entry.module = Some(module);
        }
        Ok(())
    }

    /// The compiled module `name`, building it when needed.
    pub fn module(&mut self, gpu: &Gpu, name: &str) -> Result<&wgpu::ShaderModule, GfxError> {
        self.follow_generation(gpu);
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.name == name)
            .ok_or_else(|| GfxError::Invalid(format!("unknown shader `{name}`")))?;
        if entry.module.is_none() {
            let module = match &entry.source {
                ShaderSource::Embedded(text) => compile_wgsl(gpu, name, text)?,
                ShaderSource::Owned(text) => compile_wgsl(gpu, name, text)?,
                ShaderSource::File(path) => {
                    let text = std::fs::read_to_string(path).map_err(|e| GfxError::Io {
                        path: path.display().to_string(),
                        message: e.to_string(),
                    })?;
                    compile_wgsl(gpu, name, &text)?
                }
            };
            entry.module = Some(module);
        }
        entry.module.as_ref().ok_or(GfxError::InvalidHandle)
    }
}
