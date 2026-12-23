//! Window surface: configuration, resize, frame acquisition and recovery.
//!
//! This path needs a display and runs in no container test; `parva_app` exercises it (Faz 14,
//! measured by the user on the M4 Pro).

use crate::device::new_instance;
use crate::{GfxError, Gpu, GpuConfig};

/// How the swap chain is set up.
#[derive(Clone, Copy, Debug)]
pub struct SurfaceOptions {
    /// Wait for the display's vertical blank (`AutoVsync`) or present as fast as possible.
    pub vsync: bool,
    /// Prefer an sRGB surface format. Off by default: UI colours blend in gamma space.
    pub prefer_srgb: bool,
    /// Frames the presentation engine may queue (`desired_maximum_frame_latency`).
    pub frame_latency: u32,
}

impl Default for SurfaceOptions {
    fn default() -> Self {
        Self {
            vsync: true,
            prefer_srgb: false,
            frame_latency: 2,
        }
    }
}

/// Why no frame was handed out; the caller skips drawing and tries again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// The window has no area (minimised); nothing to configure.
    ZeroSize,
    /// The window is hidden or minimised.
    Occluded,
    /// Acquisition timed out.
    Timeout,
    /// The surface was outdated and has been reconfigured; try again.
    Reconfigured,
    /// The surface was lost and has been reconfigured; if this repeats the window has to be
    /// recreated by the caller.
    SurfaceLost,
}

/// Result of [`WindowSurface::acquire`].
pub enum Acquire {
    /// A frame to draw into and present.
    Frame(SurfaceFrame),
    /// Nothing to draw this time.
    Skip(SkipReason),
}

/// One acquired swap-chain image.
pub struct SurfaceFrame {
    texture: wgpu::SurfaceTexture,
    view: wgpu::TextureView,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    suboptimal: bool,
}

impl SurfaceFrame {
    /// View of the swap-chain image.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Size in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Texture format.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Whether the presentation engine advised reconfiguring after this frame.
    pub fn suboptimal(&self) -> bool {
        self.suboptimal
    }

    /// Presents the frame.
    pub fn present(self, gpu: &Gpu) {
        gpu.queue().present(self.texture);
    }
}

/// A configured window surface.
pub struct WindowSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    options: SurfaceOptions,
    built_for: u64,
    needs_configure: bool,
}

/// Creates the GPU context and the surface of a window in one go (the adapter has to be chosen
/// with the surface at hand). `target` is anything wgpu accepts as a window; `size` is the
/// window's physical size.
pub fn open_window(
    config: GpuConfig,
    target: impl Into<wgpu::SurfaceTarget<'static>>,
    size: (u32, u32),
    options: SurfaceOptions,
) -> Result<(Gpu, WindowSurface), GfxError> {
    let instance = new_instance();
    let surface = instance
        .create_surface(target)
        .map_err(|e| GfxError::Surface(e.to_string()))?;
    let gpu = Gpu::with_instance(instance, config, Some(&surface))?;
    let window_surface = WindowSurface::new(&gpu, surface, size, options)?;
    Ok((gpu, window_surface))
}

impl WindowSurface {
    fn new(
        gpu: &Gpu,
        surface: wgpu::Surface<'static>,
        size: (u32, u32),
        options: SurfaceOptions,
    ) -> Result<Self, GfxError> {
        let mut config = surface
            .get_default_config(gpu.adapter(), size.0.max(1), size.1.max(1))
            .ok_or_else(|| {
                GfxError::Surface("the adapter cannot present to this surface".into())
            })?;
        let capabilities = surface.get_capabilities(gpu.adapter());
        let wanted = capabilities
            .formats
            .iter()
            .copied()
            .find(|f| f.has_srgb_suffix() == options.prefer_srgb);
        if let Some(format) = wanted {
            config.format = format;
        }
        config.present_mode = if options.vsync {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::AutoNoVsync
        };
        config.desired_maximum_frame_latency = options.frame_latency;
        let mut this = Self {
            surface,
            config,
            options,
            built_for: gpu.generation(),
            needs_configure: false,
        };
        this.configure(gpu);
        Ok(this)
    }

    fn configure(&mut self, gpu: &Gpu) {
        self.surface.configure(gpu.device(), &self.config);
        self.built_for = gpu.generation();
        self.needs_configure = false;
    }

    /// Format of the swap-chain images.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    /// Size in pixels the surface is configured for.
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// The options the surface was created with.
    pub fn options(&self) -> SurfaceOptions {
        self.options
    }

    /// The wgpu surface (for [`Gpu::recover`]).
    pub fn raw(&self) -> &wgpu::Surface<'static> {
        &self.surface
    }

    /// Switches vsync on or off; takes effect at the next acquire.
    pub fn set_vsync(&mut self, vsync: bool) {
        self.options.vsync = vsync;
        self.config.present_mode = if vsync {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::AutoNoVsync
        };
        self.needs_configure = true;
    }

    /// Records a new window size (physical pixels). A zero size is remembered as "minimised"
    /// and skipped by [`WindowSurface::acquire`]; the surface is reconfigured lazily.
    pub fn resize(&mut self, width: u32, height: u32) {
        if (width, height) == (self.config.width, self.config.height) {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.needs_configure = true;
    }

    /// Configures the surface again at the next acquire, at the size it has. For a surface
    /// whose size is not the window's: the windowing system may have resized what is behind it.
    pub fn reconfigure(&mut self) {
        self.needs_configure = true;
    }

    /// Acquires the next swap-chain image. Outdated or suboptimal surfaces are reconfigured here.
    pub fn acquire(&mut self, gpu: &Gpu) -> Result<Acquire, GfxError> {
        gpu.ensure_alive()?;
        if self.config.width == 0 || self.config.height == 0 {
            return Ok(Acquire::Skip(SkipReason::ZeroSize));
        }
        if self.needs_configure || self.built_for != gpu.generation() {
            self.configure(gpu);
        }
        let (texture, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => (t, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => (t, true),
            wgpu::CurrentSurfaceTexture::Timeout => {
                return Ok(Acquire::Skip(SkipReason::Timeout));
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(Acquire::Skip(SkipReason::Occluded));
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.configure(gpu);
                return Ok(Acquire::Skip(SkipReason::Reconfigured));
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.configure(gpu);
                return Ok(Acquire::Skip(SkipReason::SurfaceLost));
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(GfxError::Surface(
                    gpu.last_uncaptured_error()
                        .unwrap_or_else(|| "validation error while acquiring a frame".into()),
                ));
            }
        };
        if suboptimal {
            // Reconfigure after this frame is presented; the image in hand is still usable.
            self.needs_configure = true;
        }
        let view = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        Ok(Acquire::Frame(SurfaceFrame {
            view,
            size: (self.config.width, self.config.height),
            format: self.config.format,
            suboptimal,
            texture,
        }))
    }

    /// Recovers from a lost device: rebuilds the GPU for this surface and reconfigures it.
    /// Dependent objects ([`crate::Resources`], [`crate::Batcher2d`], ...) rebuild on their next
    /// `sync`/`prepare`.
    pub fn recover(&mut self, gpu: &mut Gpu) -> Result<(), GfxError> {
        gpu.recover(Some(&self.surface))?;
        self.configure(gpu);
        Ok(())
    }
}
