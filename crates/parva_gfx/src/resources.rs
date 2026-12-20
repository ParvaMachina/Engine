//! Textures and buffers behind generational handles, rebuilt after a device loss.
//!
//! A resource that was created with `retain_cpu_copy` keeps its bytes on the CPU; after
//! [`Gpu::recover`] the next [`Resources::sync`] recreates it and uploads the copy again.
//! Other resources come back empty and are listed in [`SyncReport`] so their owner can fill them
//! again (a glyph atlas simply clears its cache).

use crate::{GfxError, Gpu};

/// Handle of a texture in a [`Resources`] registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureId {
    index: u32,
    generation: u32,
}

/// Handle of a buffer in a [`Resources`] registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferId {
    index: u32,
    generation: u32,
}

/// Description of a 2D texture.
#[derive(Clone, Debug)]
pub struct TextureDesc {
    /// Debug label.
    pub label: String,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Texel format (colour, uncompressed).
    pub format: wgpu::TextureFormat,
    /// Usages on top of `TEXTURE_BINDING | COPY_DST`, which every texture has.
    pub extra_usage: wgpu::TextureUsages,
    /// Filter used when the batcher samples the texture.
    pub filter: wgpu::FilterMode,
    /// Keep the contents on the CPU so they survive a device loss.
    pub retain_cpu_copy: bool,
}

impl TextureDesc {
    /// A sampled texture with nearest filtering and no CPU copy.
    pub fn new(label: &str, width: u32, height: u32, format: wgpu::TextureFormat) -> Self {
        Self {
            label: label.to_owned(),
            width,
            height,
            format,
            extra_usage: wgpu::TextureUsages::empty(),
            filter: wgpu::FilterMode::Nearest,
            retain_cpu_copy: false,
        }
    }

    /// The same texture with a CPU copy retained.
    #[must_use]
    pub fn retained(mut self) -> Self {
        self.retain_cpu_copy = true;
        self
    }

    /// The same texture sampled with linear filtering.
    #[must_use]
    pub fn linear(mut self) -> Self {
        self.filter = wgpu::FilterMode::Linear;
        self
    }
}

/// Description of a buffer.
#[derive(Clone, Debug)]
pub struct BufferDesc {
    /// Debug label.
    pub label: String,
    /// Size in bytes.
    pub size: u64,
    /// Usages (`COPY_DST` is added).
    pub usage: wgpu::BufferUsages,
    /// Keep the contents on the CPU so they survive a device loss.
    pub retain_cpu_copy: bool,
}

/// A live texture and what is known about it.
pub struct TextureEntry {
    desc: TextureDesc,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    shadow: Option<Vec<u8>>,
    bytes_per_texel: u32,
    version: u64,
    content_lost: bool,
}

impl TextureEntry {
    /// The wgpu texture.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// A default view of the whole texture.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// The description the texture was created with.
    pub fn desc(&self) -> &TextureDesc {
        &self.desc
    }

    /// Changes whenever the underlying wgpu texture is recreated; caches key on it.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Whether the contents were lost in a rebuild (the texture is blank until written again).
    pub fn content_lost(&self) -> bool {
        self.content_lost
    }

    /// The retained CPU copy, tightly packed rows.
    pub fn cpu_copy(&self) -> Option<&[u8]> {
        self.shadow.as_deref()
    }
}

struct BufferEntry {
    desc: BufferDesc,
    buffer: wgpu::Buffer,
    shadow: Option<Vec<u8>>,
    version: u64,
    content_lost: bool,
}

struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// What a [`Resources::sync`] call did.
#[derive(Clone, Debug, Default)]
pub struct SyncReport {
    /// The GPU generation changed and every resource was recreated.
    pub rebuilt: bool,
    /// Textures that came back blank because they kept no CPU copy.
    pub textures_lost_content: Vec<TextureId>,
    /// Buffers that came back blank because they kept no CPU copy.
    pub buffers_lost_content: Vec<BufferId>,
}

/// Registry of textures and buffers.
#[derive(Default)]
pub struct Resources {
    textures: Vec<Slot<TextureEntry>>,
    buffers: Vec<Slot<BufferEntry>>,
    free_textures: Vec<u32>,
    free_buffers: Vec<u32>,
    built_for: u64,
    next_version: u64,
    pending: SyncReport,
}

fn alloc<T>(slots: &mut Vec<Slot<T>>, free: &mut Vec<u32>, value: T) -> (u32, u32) {
    if let Some(index) = free.pop() {
        let slot = &mut slots[index as usize];
        slot.value = Some(value);
        (index, slot.generation)
    } else {
        let index = u32::try_from(slots.len()).unwrap_or(u32::MAX);
        slots.push(Slot {
            generation: 0,
            value: Some(value),
        });
        (index, 0)
    }
}

fn texel_size(format: wgpu::TextureFormat) -> Result<u32, GfxError> {
    format
        .block_copy_size(None)
        .filter(|size| *size > 0)
        .ok_or_else(|| GfxError::Invalid(format!("texture format {format:?} is not supported")))
}

impl Resources {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Generation of the [`Gpu`] the resources were last built for.
    pub fn built_for(&self) -> u64 {
        self.built_for
    }

    fn version(&mut self) -> u64 {
        self.next_version += 1;
        self.next_version
    }

    fn make_texture(gpu: &Gpu, desc: &TextureDesc) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = gpu.device().create_texture(&wgpu::TextureDescriptor {
            label: Some(&desc.label),
            size: wgpu::Extent3d {
                width: desc.width,
                height: desc.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: desc.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | desc.extra_usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn upload_full(gpu: &Gpu, entry: &TextureEntry, data: &[u8]) {
        write_region(
            gpu,
            &entry.texture,
            (0, 0),
            (entry.desc.width, entry.desc.height),
            entry.bytes_per_texel,
            data,
        );
    }

    /// Creates a texture, optionally with initial contents (tightly packed rows).
    pub fn create_texture(
        &mut self,
        gpu: &Gpu,
        desc: TextureDesc,
        initial: Option<&[u8]>,
    ) -> Result<TextureId, GfxError> {
        if desc.width == 0 || desc.height == 0 {
            return Err(GfxError::Invalid(format!(
                "texture `{}` has a zero extent",
                desc.label
            )));
        }
        let bytes_per_texel = texel_size(desc.format)?;
        let full = u64::from(desc.width) * u64::from(desc.height) * u64::from(bytes_per_texel);
        let full = usize::try_from(full)
            .map_err(|_| GfxError::Invalid("texture is too large".to_owned()))?;
        if let Some(data) = initial
            && data.len() != full
        {
            return Err(GfxError::Invalid(format!(
                "texture `{}` expects {full} bytes, got {}",
                desc.label,
                data.len()
            )));
        }
        gpu.ensure_alive()?;
        self.sync_inner(gpu)?;
        let (texture, view) = Self::make_texture(gpu, &desc);
        let shadow = desc
            .retain_cpu_copy
            .then(|| initial.map_or_else(|| vec![0; full], <[u8]>::to_vec));
        let version = self.version();
        let entry = TextureEntry {
            desc,
            texture,
            view,
            shadow,
            bytes_per_texel,
            version,
            content_lost: false,
        };
        if let Some(data) = initial {
            Self::upload_full(gpu, &entry, data);
        }
        let (index, generation) = alloc(&mut self.textures, &mut self.free_textures, entry);
        Ok(TextureId { index, generation })
    }

    /// Writes a rectangle of texels (`data` is tightly packed rows of `width` texels).
    pub fn write_texture(
        &mut self,
        gpu: &Gpu,
        id: TextureId,
        origin: (u32, u32),
        size: (u32, u32),
        data: &[u8],
    ) -> Result<(), GfxError> {
        gpu.ensure_alive()?;
        self.sync_inner(gpu)?;
        let entry = self.texture_mut(id)?;
        let (tw, th) = (entry.desc.width, entry.desc.height);
        let bpt = entry.bytes_per_texel as usize;
        let fits = origin.0.checked_add(size.0).is_some_and(|r| r <= tw)
            && origin.1.checked_add(size.1).is_some_and(|b| b <= th);
        if !fits || size.0 == 0 || size.1 == 0 {
            return Err(GfxError::Invalid(format!(
                "write of {}x{} at {:?} does not fit the {tw}x{th} texture",
                size.0, size.1, origin
            )));
        }
        if data.len() != size.0 as usize * size.1 as usize * bpt {
            return Err(GfxError::Invalid(format!(
                "write expects {} bytes, got {}",
                size.0 as usize * size.1 as usize * bpt,
                data.len()
            )));
        }
        if let Some(shadow) = entry.shadow.as_mut() {
            let row = size.0 as usize * bpt;
            for y in 0..size.1 as usize {
                let dst = ((origin.1 as usize + y) * tw as usize + origin.0 as usize) * bpt;
                shadow[dst..dst + row].copy_from_slice(&data[y * row..(y + 1) * row]);
            }
        }
        write_region(
            gpu,
            &entry.texture,
            origin,
            size,
            entry.bytes_per_texel,
            data,
        );
        entry.content_lost = false;
        Ok(())
    }

    /// Destroys a texture; its handle (and copies of it) become stale.
    pub fn destroy_texture(&mut self, id: TextureId) -> bool {
        let Some(slot) = self.textures.get_mut(id.index as usize) else {
            return false;
        };
        if slot.generation != id.generation || slot.value.is_none() {
            return false;
        }
        slot.value = None;
        slot.generation = slot.generation.wrapping_add(1);
        self.free_textures.push(id.index);
        true
    }

    /// The texture behind a handle, if it is still alive.
    pub fn texture(&self, id: TextureId) -> Option<&TextureEntry> {
        let slot = self.textures.get(id.index as usize)?;
        if slot.generation == id.generation {
            slot.value.as_ref()
        } else {
            None
        }
    }

    fn texture_mut(&mut self, id: TextureId) -> Result<&mut TextureEntry, GfxError> {
        let slot = self
            .textures
            .get_mut(id.index as usize)
            .ok_or(GfxError::InvalidHandle)?;
        if slot.generation != id.generation {
            return Err(GfxError::InvalidHandle);
        }
        slot.value.as_mut().ok_or(GfxError::InvalidHandle)
    }

    /// Creates a buffer, optionally with initial contents.
    pub fn create_buffer(
        &mut self,
        gpu: &Gpu,
        desc: BufferDesc,
        initial: Option<&[u8]>,
    ) -> Result<BufferId, GfxError> {
        if desc.size == 0 {
            return Err(GfxError::Invalid(format!(
                "buffer `{}` has zero size",
                desc.label
            )));
        }
        if let Some(data) = initial
            && data.len() as u64 > desc.size
        {
            return Err(GfxError::Invalid(format!(
                "buffer `{}` holds {} bytes, got {}",
                desc.label,
                desc.size,
                data.len()
            )));
        }
        gpu.ensure_alive()?;
        self.sync_inner(gpu)?;
        let buffer = Self::make_buffer(gpu, &desc);
        let size = usize::try_from(desc.size)
            .map_err(|_| GfxError::Invalid("buffer is too large".to_owned()))?;
        let shadow = desc.retain_cpu_copy.then(|| {
            let mut copy = vec![0; size];
            if let Some(data) = initial {
                copy[..data.len()].copy_from_slice(data);
            }
            copy
        });
        if let Some(data) = initial {
            gpu.queue().write_buffer(&buffer, 0, data);
        }
        let version = self.version();
        let entry = BufferEntry {
            desc,
            buffer,
            shadow,
            version,
            content_lost: false,
        };
        let (index, generation) = alloc(&mut self.buffers, &mut self.free_buffers, entry);
        Ok(BufferId { index, generation })
    }

    fn make_buffer(gpu: &Gpu, desc: &BufferDesc) -> wgpu::Buffer {
        gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some(&desc.label),
            size: desc.size,
            usage: desc.usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Writes bytes into a buffer at `offset` (a multiple of 4, like wgpu requires).
    pub fn write_buffer(
        &mut self,
        gpu: &Gpu,
        id: BufferId,
        offset: u64,
        data: &[u8],
    ) -> Result<(), GfxError> {
        gpu.ensure_alive()?;
        self.sync_inner(gpu)?;
        let entry = self.buffer_mut(id)?;
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|end| *end <= entry.desc.size)
            .ok_or_else(|| GfxError::Invalid("buffer write is out of range".to_owned()))?;
        if let Some(shadow) = entry.shadow.as_mut() {
            // `end` fits the buffer size, which fits `usize` (checked at creation).
            shadow[offset as usize..end as usize].copy_from_slice(data);
        }
        gpu.queue().write_buffer(&entry.buffer, offset, data);
        entry.content_lost = false;
        Ok(())
    }

    /// Destroys a buffer; its handle becomes stale.
    pub fn destroy_buffer(&mut self, id: BufferId) -> bool {
        let Some(slot) = self.buffers.get_mut(id.index as usize) else {
            return false;
        };
        if slot.generation != id.generation || slot.value.is_none() {
            return false;
        }
        slot.value = None;
        slot.generation = slot.generation.wrapping_add(1);
        self.free_buffers.push(id.index);
        true
    }

    /// The wgpu buffer behind a handle, if it is still alive.
    pub fn buffer(&self, id: BufferId) -> Option<&wgpu::Buffer> {
        let slot = self.buffers.get(id.index as usize)?;
        if slot.generation == id.generation {
            slot.value.as_ref().map(|entry| &entry.buffer)
        } else {
            None
        }
    }

    /// Version of a buffer (changes when it is recreated).
    pub fn buffer_version(&self, id: BufferId) -> Option<u64> {
        let slot = self.buffers.get(id.index as usize)?;
        if slot.generation == id.generation {
            slot.value.as_ref().map(|entry| entry.version)
        } else {
            None
        }
    }

    fn buffer_mut(&mut self, id: BufferId) -> Result<&mut BufferEntry, GfxError> {
        let slot = self
            .buffers
            .get_mut(id.index as usize)
            .ok_or(GfxError::InvalidHandle)?;
        if slot.generation != id.generation {
            return Err(GfxError::InvalidHandle);
        }
        slot.value.as_mut().ok_or(GfxError::InvalidHandle)
    }

    /// Number of live textures and buffers.
    pub fn live_counts(&self) -> (usize, usize) {
        (
            self.textures.iter().filter(|s| s.value.is_some()).count(),
            self.buffers.iter().filter(|s| s.value.is_some()).count(),
        )
    }

    /// Total bytes of live textures (rough: width x height x texel size).
    pub fn texture_bytes(&self) -> u64 {
        self.textures
            .iter()
            .filter_map(|s| s.value.as_ref())
            .map(|e| {
                u64::from(e.desc.width) * u64::from(e.desc.height) * u64::from(e.bytes_per_texel)
            })
            .sum()
    }

    /// Recreates every resource when the [`Gpu`] was rebuilt since the last call and reports
    /// what was lost. Call once per frame, before using any handle. Does nothing (and allocates
    /// nothing) when the generation did not change. Creating or writing a resource syncs as
    /// well, so the report of such an implicit sync is returned by the next explicit call.
    pub fn sync(&mut self, gpu: &Gpu) -> Result<SyncReport, GfxError> {
        self.sync_inner(gpu)?;
        Ok(std::mem::take(&mut self.pending))
    }

    /// Rebuilds the resources for a new [`Gpu`] generation like [`Resources::sync`], but keeps the
    /// report for the next `sync` call. For code that needs working textures in the middle of a
    /// frame (the glyph atlas) without taking the report away from the frame's own `sync`.
    pub fn ensure_built(&mut self, gpu: &Gpu) -> Result<(), GfxError> {
        self.sync_inner(gpu)
    }

    fn sync_inner(&mut self, gpu: &Gpu) -> Result<(), GfxError> {
        if self.built_for == gpu.generation() {
            return Ok(());
        }
        gpu.ensure_alive()?;
        self.pending.rebuilt = true;
        let mut next_version = self.next_version;
        for (index, slot) in self.textures.iter_mut().enumerate() {
            let Some(entry) = slot.value.as_mut() else {
                continue;
            };
            let (texture, view) = Self::make_texture(gpu, &entry.desc);
            entry.texture = texture;
            entry.view = view;
            next_version += 1;
            entry.version = next_version;
            if let Some(shadow) = entry.shadow.take() {
                Self::upload_full(gpu, entry, &shadow);
                entry.shadow = Some(shadow);
                entry.content_lost = false;
            } else {
                entry.content_lost = true;
                self.pending.textures_lost_content.push(TextureId {
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    generation: slot.generation,
                });
            }
        }
        for (index, slot) in self.buffers.iter_mut().enumerate() {
            let Some(entry) = slot.value.as_mut() else {
                continue;
            };
            entry.buffer = Self::make_buffer(gpu, &entry.desc);
            next_version += 1;
            entry.version = next_version;
            if let Some(shadow) = entry.shadow.as_ref() {
                gpu.queue().write_buffer(&entry.buffer, 0, shadow);
                entry.content_lost = false;
            } else {
                entry.content_lost = true;
                self.pending.buffers_lost_content.push(BufferId {
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    generation: slot.generation,
                });
            }
        }
        self.next_version = next_version;
        self.built_for = gpu.generation();
        Ok(())
    }
}

fn write_region(
    gpu: &Gpu,
    texture: &wgpu::Texture,
    origin: (u32, u32),
    size: (u32, u32),
    bytes_per_texel: u32,
    data: &[u8],
) {
    gpu.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: origin.0,
                y: origin.1,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * bytes_per_texel),
            rows_per_image: Some(size.1),
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}
