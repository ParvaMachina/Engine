//! The pass list: an ordered list of render passes recorded into one command buffer, plus the
//! offscreen render target (headless rendering, tests, screenshots).

use std::sync::mpsc;

use crate::{Color, GfxError, Gpu, GpuTimer, SurfaceFrame};

/// An offscreen colour target that can be drawn into and read back.
pub struct OffscreenTarget {
    label: String,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    built_for: u64,
}

impl OffscreenTarget {
    /// Creates a render target of `width` x `height` texels.
    pub fn new(
        gpu: &Gpu,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<Self, GfxError> {
        if width == 0 || height == 0 {
            return Err(GfxError::Invalid(format!(
                "offscreen target `{label}` has a zero extent"
            )));
        }
        if format.block_copy_size(None).is_none() {
            return Err(GfxError::Invalid(format!(
                "offscreen target format {format:?} is not supported"
            )));
        }
        gpu.ensure_alive()?;
        let (texture, view) = Self::make(gpu, label, width, height, format);
        Ok(Self {
            label: label.to_owned(),
            width,
            height,
            format,
            texture,
            view,
            built_for: gpu.generation(),
        })
    }

    fn make(
        gpu: &Gpu,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = gpu.device().create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    /// Recreates the texture when the device was rebuilt (the contents are lost). Returns whether
    /// it did.
    pub fn ensure(&mut self, gpu: &Gpu) -> bool {
        if self.built_for == gpu.generation() {
            return false;
        }
        let (texture, view) = Self::make(gpu, &self.label, self.width, self.height, self.format);
        self.texture = texture;
        self.view = view;
        self.built_for = gpu.generation();
        true
    }

    /// View to render into.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// The texture.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Texel format.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Copies the target into CPU memory: `height` rows of `width x texel size` bytes, no row
    /// padding. Waits for the GPU.
    pub fn read_pixels(&self, gpu: &Gpu) -> Result<Vec<u8>, GfxError> {
        gpu.ensure_alive()?;
        let texel = self
            .format
            .block_copy_size(None)
            .ok_or_else(|| GfxError::Readback("unsupported format".to_owned()))?;
        let row = self.width * texel;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_row = row.div_ceil(alignment) * alignment;
        let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("pixel read-back"),
            size: u64::from(padded_row) * u64::from(self.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pixel read-back"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        gpu.submit([encoder.finish()])?;
        let (sender, receiver) = mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |outcome| {
                // The receiver outlives the wait below; a send failure only means it gave up.
                let _ = sender.send(outcome);
            });
        gpu.poll(true);
        receiver
            .recv()
            .map_err(|e| GfxError::Readback(e.to_string()))?
            .map_err(|e| GfxError::Readback(e.to_string()))?;
        let view = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|e| GfxError::Readback(e.to_string()))?;
        let mut pixels = Vec::with_capacity(row as usize * self.height as usize);
        for y in 0..self.height as usize {
            let start = y * padded_row as usize;
            pixels.extend_from_slice(&view[start..start + row as usize]);
        }
        drop(view);
        buffer.unmap();
        Ok(pixels)
    }
}

/// What a pass draws into.
#[derive(Clone, Copy)]
pub enum PassTarget<'a> {
    /// The acquired swap-chain image of a window.
    Surface(&'a SurfaceFrame),
    /// An offscreen target.
    Offscreen(&'a OffscreenTarget),
    /// Any texture view with a colour format.
    View(&'a wgpu::TextureView),
}

impl<'a> PassTarget<'a> {
    fn view(&self) -> &'a wgpu::TextureView {
        match *self {
            PassTarget::Surface(frame) => frame.view(),
            PassTarget::Offscreen(target) => target.view(),
            PassTarget::View(view) => view,
        }
    }
}

type Recorder<'a> = Box<dyn FnOnce(&mut wgpu::RenderPass<'_>) + 'a>;

struct PassEntry<'a> {
    label: &'a str,
    view: &'a wgpu::TextureView,
    clear: Option<Color>,
    record: Recorder<'a>,
}

/// What [`PassList::submit`] did.
#[derive(Debug)]
pub struct Submission {
    /// The queue submission, to wait on with `PollType::Wait`.
    pub index: Option<wgpu::SubmissionIndex>,
    /// Whether the frame carries GPU timestamps.
    pub timed: bool,
    /// Number of passes recorded.
    pub passes: usize,
}

/// An ordered list of render passes recorded into one command buffer.
///
/// Each pass names its target, an optional clear colour (otherwise the target's contents are
/// kept) and a closure that records draws. With a [`GpuTimer`] the first pass writes the frame's
/// start timestamp and the last pass its end (with the timer's pass detail on, every pass writes
/// its own pair as well).
pub struct PassList<'a> {
    label: &'a str,
    passes: Vec<PassEntry<'a>>,
}

impl<'a> PassList<'a> {
    /// An empty list; `label` names the command buffer in graphics debuggers.
    pub fn new(label: &'a str) -> Self {
        Self {
            label,
            passes: Vec::new(),
        }
    }

    /// Appends a pass.
    pub fn pass(
        &mut self,
        label: &'a str,
        target: PassTarget<'a>,
        clear: Option<Color>,
        record: impl FnOnce(&mut wgpu::RenderPass<'_>) + 'a,
    ) -> &mut Self {
        self.passes.push(PassEntry {
            label,
            view: target.view(),
            clear,
            record: Box::new(record),
        });
        self
    }

    /// Number of passes.
    pub fn len(&self) -> usize {
        self.passes.len()
    }

    /// Whether the list has no passes.
    pub fn is_empty(&self) -> bool {
        self.passes.is_empty()
    }

    /// Records and submits every pass. `timing` is the frame timer and the frame's tag; the frame
    /// is drawn untimed when every timing slot is busy. Fails with [`GfxError::DeviceLost`] while
    /// the device is lost.
    pub fn submit(
        self,
        gpu: &Gpu,
        timing: Option<(&GpuTimer, u64)>,
    ) -> Result<Submission, GfxError> {
        profiling::scope!("PassList::submit");
        gpu.ensure_alive()?;
        let count = self.passes.len();
        if count == 0 {
            return Ok(Submission {
                index: None,
                timed: false,
                passes: 0,
            });
        }
        let slot = timing.and_then(|(timer, tag)| {
            if timer.is_current(gpu) {
                timer.reserve(tag).map(|slot| (timer, slot))
            } else {
                None
            }
        });
        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some(self.label),
            });
        for (i, pass) in self.passes.into_iter().enumerate() {
            let writes = slot
                .as_ref()
                .and_then(|(timer, slot)| timer.pass_writes(*slot, i, count));
            let load = match pass.clear {
                Some(color) => wgpu::LoadOp::Clear(color.to_wgpu()),
                None => wgpu::LoadOp::Load,
            };
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(pass.label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: pass.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: writes,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            (pass.record)(&mut render_pass);
        }
        let submitted = gpu.submit([encoder.finish()]);
        match (submitted, slot) {
            (Ok(index), Some((timer, slot))) => {
                timer.submitted(gpu, slot);
                Ok(Submission {
                    index,
                    timed: true,
                    passes: count,
                })
            }
            (Ok(index), None) => Ok(Submission {
                index,
                timed: false,
                passes: count,
            }),
            (Err(error), slot) => {
                if let Some((timer, slot)) = slot {
                    timer.release(slot);
                }
                Err(error)
            }
        }
    }
}
