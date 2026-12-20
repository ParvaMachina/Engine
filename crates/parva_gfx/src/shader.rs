//! WGSL loading: compile with error reporting, and a named library that survives device loss.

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

/// Where a library entry gets its WGSL text from.
#[derive(Clone, Debug)]
pub enum ShaderSource {
    /// Text compiled into the binary (`include_str!`).
    Embedded(&'static str),
    /// A file read when the module is built (development overrides and hot reload).
    File(PathBuf),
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
    /// (hot reload of a [`ShaderSource::File`]).
    pub fn invalidate(&mut self, name: &str) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.name == name) {
            entry.module = None;
        }
    }

    /// The compiled module `name`, building it when needed.
    pub fn module(&mut self, gpu: &Gpu, name: &str) -> Result<&wgpu::ShaderModule, GfxError> {
        if self.built_for != gpu.generation() {
            for entry in &mut self.entries {
                entry.module = None;
            }
            self.built_for = gpu.generation();
        }
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.name == name)
            .ok_or_else(|| GfxError::Invalid(format!("unknown shader `{name}`")))?;
        if entry.module.is_none() {
            let module = match &entry.source {
                ShaderSource::Embedded(text) => compile_wgsl(gpu, name, text)?,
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
