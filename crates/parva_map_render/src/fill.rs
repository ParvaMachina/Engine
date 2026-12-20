//! The GPU side shared by the fill and border passes: the uniform block, the bind group layout,
//! the id texture and the palette texture.

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use parva_gfx::wgpu;
use parva_map::IdRaster;

use crate::palette::{PALETTE_SIDE, Palette};

/// Rows of the id raster uploaded per `write_texture` call.
const UPLOAD_ROWS: u32 = 256;

/// The uniform block of both passes. The layout matches `Globals` in the shaders (112 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Globals {
    /// View centre in map pixels.
    pub center: [f32; 2],
    /// Target size in physical pixels.
    pub viewport: [f32; 2],
    /// Map size in pixels.
    pub map_size: [f32; 2],
    /// Physical pixels per map pixel.
    pub scale: f32,
    /// Physical pixels per logical pixel.
    pub dpi: f32,
    /// Shift of the wrap copy this slot draws, in map pixels.
    pub wrap_offset: f32,
    /// Selected province id (`0` = none).
    pub selected: u32,
    /// Opacity factor of province borders (they fade out when zoomed far out).
    pub province_alpha: f32,
    /// Padding.
    pub pad: f32,
    /// Background colour outside the map.
    pub background: [f32; 4],
    /// Selection colour; alpha is the mix strength.
    pub selection: [f32; 4],
    /// Province border colour; alpha is the opacity at full zoom.
    pub province_border: [f32; 4],
    /// Country border colour.
    pub country_border: [f32; 4],
}

/// Byte size of [`Globals`].
pub const GLOBALS_SIZE: u64 = std::mem::size_of::<Globals>() as u64;

fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// The layout both passes share: uniform (dynamic offset), id texture, palette texture, border
/// segments and border styles.
pub fn bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("parva_map_render layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(GLOBALS_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            storage_entry(3),
            storage_entry(4),
        ],
    })
}

fn texture(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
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
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

/// Creates the `R16Uint` id texture and uploads the raster in bands of rows.
pub fn create_id_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    raster: &IdRaster,
) -> wgpu::Texture {
    let size = raster.size();
    let id_texture = texture(
        device,
        "parva_map_render ids",
        size.width,
        size.height,
        wgpu::TextureFormat::R16Uint,
    );
    let width = size.width as usize;
    let mut row = 0;
    while row < size.height {
        let rows = UPLOAD_ROWS.min(size.height - row);
        let from = row as usize * width;
        let to = (row + rows) as usize * width;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &id_texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: row, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::cast_slice(&raster.ids()[from..to]),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.width * 2),
                rows_per_image: Some(rows),
            },
            wgpu::Extent3d {
                width: size.width,
                height: rows,
                depth_or_array_layers: 1,
            },
        );
        row += rows;
    }
    id_texture
}

/// Creates the palette texture (blank).
pub fn create_palette_texture(device: &wgpu::Device) -> wgpu::Texture {
    texture(
        device,
        "parva_map_render palette",
        PALETTE_SIDE,
        PALETTE_SIDE,
        wgpu::TextureFormat::Rgba8Unorm,
    )
}

/// Writes rows `lo..=hi` of the palette in one `write_texture` call; returns the row count.
pub fn write_palette_rows(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    palette: &Palette,
    lo: u32,
    hi: u32,
) -> u32 {
    let rows = hi - lo + 1;
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: lo, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        palette.rows(lo, hi),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(PALETTE_SIDE * 4),
            rows_per_image: Some(rows),
        },
        wgpu::Extent3d {
            width: PALETTE_SIDE,
            height: rows,
            depth_or_array_layers: 1,
        },
    );
    rows
}

/// Builds a render pipeline for one of the two draws (fill, borders); `vertex` and `fragment`
/// are the shader's entry points.
pub fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    [vertex, fragment]: [&str; 2],
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    topology: wgpu::PrimitiveTopology,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(vertex),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vertex),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
