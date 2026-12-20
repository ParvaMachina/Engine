//! GPU abstraction over wgpu: resource management, pass list, shader loading and batchers (presentation layer).
//!
//! wgpu is used only in this crate (ADR-012). Other crates reach it through the re-export
//! [`wgpu`], so they build pipelines with the version this crate pins instead of declaring the
//! dependency themselves.
//!
//! # Device loss
//!
//! [`Gpu`] watches its device. When the device is lost (a real loss, or
//! [`Gpu::simulate_loss`] in tests) [`Gpu::is_lost`] turns true and submits fail with
//! [`GfxError::DeviceLost`]; [`Gpu::recover`] then builds a new adapter and device and bumps
//! [`Gpu::generation`]. Every GPU-owning object remembers the generation it was built for and
//! rebuilds itself on the next `prepare`/`sync` call after the generation changed
//! ([`Resources::sync`], [`Batcher2d::prepare`], [`OffscreenTarget::ensure`],
//! [`ShaderLibrary::module`]). Textures and buffers that asked for a CPU copy are re-uploaded;
//! the rest come back empty and are reported by [`Resources::sync`].
//!
//! # Colour
//!
//! Nothing in this crate converts colour spaces. [`SurfaceOptions`] prefers a non-sRGB surface
//! format so UI colours blend in gamma space, as UI toolkits usually do.

mod batch2d;
mod device;
mod passes;
mod resources;
mod shader;
mod surface;
mod timing;
mod types;

pub use batch2d::{Batcher2d, DrawList, MeshVertex, QuadInstance};
pub use device::{AdapterSummary, Gpu, GpuConfig};
pub use passes::{OffscreenTarget, PassList, PassTarget, Submission};
pub use resources::{
    BufferDesc, BufferId, Resources, SyncReport, TextureDesc, TextureEntry, TextureId,
};
pub use shader::{ShaderLibrary, ShaderSource, compile_wgsl};
pub use surface::{Acquire, SkipReason, SurfaceFrame, SurfaceOptions, WindowSurface, open_window};
pub use timing::{GpuFrameTime, GpuTimer, MAX_TIMED_PASSES, StampClass, StampTally, TimerSlot};
pub use types::{Color, Rect};
pub use wgpu;

/// Everything that can go wrong in the graphics layer.
#[derive(Debug, thiserror::Error)]
pub enum GfxError {
    /// No adapter satisfied the request (headless machines without a software rasteriser).
    #[error("no suitable GPU adapter: {0}")]
    NoAdapter(String),
    /// The adapter refused to create a device.
    #[error("GPU device request failed: {0}")]
    Device(String),
    /// The device is lost; call [`Gpu::recover`].
    #[error("GPU device lost: {0}")]
    DeviceLost(String),
    /// Surface creation, configuration or acquisition failed.
    #[error("surface error: {0}")]
    Surface(String),
    /// A WGSL module failed validation.
    #[error("shader `{label}` failed to compile: {message}")]
    Shader {
        /// Label the module was loaded with.
        label: String,
        /// Compiler diagnostics.
        message: String,
    },
    /// A buffer read-back failed.
    #[error("GPU read-back failed: {0}")]
    Readback(String),
    /// A resource handle does not name a live resource (destroyed or from another registry).
    #[error("invalid or stale resource handle")]
    InvalidHandle,
    /// The call's arguments are inconsistent (size mismatch, zero extent, ...).
    #[error("invalid argument: {0}")]
    Invalid(String),
    /// Reading a shader file failed.
    #[error("cannot read `{path}`: {message}")]
    Io {
        /// Path that failed.
        path: String,
        /// Operating-system message.
        message: String,
    },
}
