//! Draws egui's output through `parva_gfx`.
//!
//! `egui-wgpu` is not used (it builds on another wgpu major version than the engine). egui hands
//! out textures (the font atlas) as deltas and the frame as triangle meshes in points; this module
//! keeps the textures in a [`Resources`] registry and replays every mesh into a
//! [`Batcher2d`], whose mesh pipeline takes premultiplied vertex colours times a premultiplied RGBA
//! texture, which is exactly what egui produces.

use egui::epaint::{ImageDelta, Primitive};
use egui::{ClippedPrimitive, TextureId, TexturesDelta};
use parva_gfx::wgpu;
use parva_gfx::{
    Batcher2d, GfxError, Gpu, MeshVertex, Rect, Resources, TextureDesc, TextureId as GpuTexture,
};

struct Slot {
    egui: TextureId,
    gpu: GpuTexture,
    size: [u32; 2],
}

/// The egui renderer: textures, a 2D batcher and the conversion between them.
pub struct EguiRenderer {
    batcher: Batcher2d,
    textures: Vec<Slot>,
    /// Textures egui asked to free. They are still referenced by the frame that was just
    /// recorded, so they go at the start of the next one.
    pending_free: Vec<TextureId>,
    vertices: Vec<MeshVertex>,
    meshes: usize,
}

impl EguiRenderer {
    /// A renderer for targets of `format`.
    ///
    /// # Errors
    ///
    /// Fails when the batcher's pipelines cannot be built.
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Result<EguiRenderer, GfxError> {
        Ok(EguiRenderer {
            batcher: Batcher2d::new(gpu, format)?,
            textures: Vec::new(),
            pending_free: Vec::new(),
            vertices: Vec::new(),
            meshes: 0,
        })
    }

    /// Meshes drawn by the last prepared frame.
    pub fn meshes(&self) -> usize {
        self.meshes
    }

    /// Textures alive.
    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Applies the texture changes of a frame. Textures freed by the previous frame are dropped
    /// first; the ones this delta frees are dropped at the next call.
    ///
    /// # Errors
    ///
    /// Fails when a texture cannot be created or written.
    pub fn update_textures(
        &mut self,
        gpu: &Gpu,
        resources: &mut Resources,
        delta: &TexturesDelta,
    ) -> Result<(), GfxError> {
        for id in std::mem::take(&mut self.pending_free) {
            if let Some(position) = self.textures.iter().position(|slot| slot.egui == id) {
                let slot = self.textures.swap_remove(position);
                resources.destroy_texture(slot.gpu);
            }
        }
        for (id, deltas) in &delta.set {
            for change in deltas {
                self.set_texture(gpu, resources, *id, change)?;
            }
        }
        self.pending_free.extend(delta.free.iter().copied());
        Ok(())
    }

    fn set_texture(
        &mut self,
        gpu: &Gpu,
        resources: &mut Resources,
        id: TextureId,
        change: &ImageDelta,
    ) -> Result<(), GfxError> {
        let egui::ImageData::Color(image) = &change.image;
        let [width, height] = image.resolution();
        let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
            return Err(GfxError::Invalid("an egui texture is too large".to_owned()));
        };
        if width == 0 || height == 0 {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(image.pixels().len() * 4);
        for pixel in image.pixels() {
            bytes.extend_from_slice(&pixel.to_array());
        }
        match change.pos {
            None => {
                // A whole-texture update replaces what was there (the size may have changed).
                if let Some(position) = self.textures.iter().position(|slot| slot.egui == id) {
                    let old = self.textures.swap_remove(position);
                    resources.destroy_texture(old.gpu);
                }
                let mut desc = TextureDesc::new(
                    "egui texture",
                    width,
                    height,
                    wgpu::TextureFormat::Rgba8Unorm,
                )
                .retained();
                if change.options.magnification == egui::TextureFilter::Linear {
                    desc = desc.linear();
                }
                let gpu_id = resources.create_texture(gpu, desc, Some(&bytes))?;
                self.textures.push(Slot {
                    egui: id,
                    gpu: gpu_id,
                    size: [width, height],
                });
            }
            Some([x, y]) => {
                let Some(slot) = self.textures.iter().find(|slot| slot.egui == id) else {
                    // A patch for a texture that does not exist (its whole-texture update was
                    // lost with a failed frame): nothing to patch.
                    return Ok(());
                };
                let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
                    return Ok(());
                };
                if x.saturating_add(width) > slot.size[0] || y.saturating_add(height) > slot.size[1]
                {
                    return Ok(());
                }
                resources.write_texture(gpu, slot.gpu, (x, y), (width, height), &bytes)?;
            }
        }
        Ok(())
    }

    /// Converts the frame's meshes (in points) to pixels and uploads them. `size` is the target
    /// in pixels. Returns whether there is anything to draw.
    ///
    /// # Errors
    ///
    /// Fails when the upload fails.
    pub fn prepare(
        &mut self,
        gpu: &Gpu,
        resources: &mut Resources,
        primitives: &[ClippedPrimitive],
        pixels_per_point: f32,
        size: (u32, u32),
    ) -> Result<bool, GfxError> {
        self.batcher.begin(size.0, size.1);
        self.meshes = 0;
        for primitive in primitives {
            let Primitive::Mesh(mesh) = &primitive.primitive else {
                continue;
            };
            let Some(slot) = self
                .textures
                .iter()
                .find(|slot| slot.egui == mesh.texture_id)
            else {
                continue;
            };
            let clip = primitive.clip_rect;
            let scissor = Rect::new(
                clip.min.x * pixels_per_point,
                clip.min.y * pixels_per_point,
                (clip.max.x - clip.min.x) * pixels_per_point,
                (clip.max.y - clip.min.y) * pixels_per_point,
            );
            self.vertices.clear();
            self.vertices
                .extend(mesh.vertices.iter().map(|vertex| MeshVertex {
                    pos: [
                        vertex.pos.x * pixels_per_point,
                        vertex.pos.y * pixels_per_point,
                    ],
                    uv: [vertex.uv.x, vertex.uv.y],
                    color: vertex.color.to_array(),
                }));
            self.batcher
                .mesh(&self.vertices, &mesh.indices, Some(slot.gpu), Some(scissor));
            self.meshes += 1;
        }
        if self.meshes == 0 {
            return Ok(false);
        }
        self.batcher.prepare(gpu, resources)?;
        Ok(true)
    }

    /// Records the prepared frame.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.meshes > 0 {
            self.batcher.draw(pass);
        }
    }
}
