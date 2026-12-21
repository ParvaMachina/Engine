//! Map export: the whole map, or a region of it, as an image.
//!
//! The picture is independent of any camera: the request names the size in pixels and,
//! optionally, the region of the map. The renderer's current map mode and theme decide the
//! colours, and the borders are drawn as they are on screen at that zoom. The region is scaled
//! uniformly to fit the image and centred; what is left over shows the theme's background (the
//! space above and below the map, or a rounding strip of less than a pixel).
//!
//! An image larger than one render target may be is drawn tile by tile: every tile is a camera
//! looking at its own part of the same scale and position, so the tiles join without a seam.
//! The tile side is at most [`MAX_TILE_SIDE`] ([`ExportRequest::tile_side`]) and never more than
//! the device's `max_texture_dimension_2d`. Sizes beyond [`MAX_EXPORT_SIDE`] or [`MAX_EXPORT_PIXELS`] are an
//! error ([`ExportError::TooLarge`]), never silently scaled down.
//!
//! The export borrows the renderer: it restores the selection and the border level of detail it
//! had, so an interactive session is not disturbed (the next frame re-uploads nothing but the
//! uniforms).

use std::io::Write;

use parva_gfx::capture::{self, Image};
use parva_gfx::{GfxError, Gpu, OffscreenTarget, PassTarget};
use parva_map::MapSize;

use crate::{Camera, MapFrame, MapRenderError, MapRenderer};

/// Longest side of an exported image, in pixels.
pub const MAX_EXPORT_SIDE: u32 = 65_536;

/// Most pixels an exported image may have (the RGBA buffer is four times this many bytes).
pub const MAX_EXPORT_PIXELS: u64 = 1 << 28;

/// Longest side of one render tile, in pixels.
pub const MAX_TILE_SIDE: u32 = 4_096;

/// A rectangle of the map, in map pixels. `x` is continuous and may leave `0..width` (the map
/// wraps horizontally); `y` outside the map shows the background.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapRegion {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width, positive.
    pub width: f64,
    /// Height, positive.
    pub height: f64,
}

impl MapRegion {
    /// The whole map.
    pub fn whole(size: MapSize) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: f64::from(size.width),
            height: f64::from(size.height),
        }
    }

    fn is_valid(&self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|v| v.is_finite())
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// What to export.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExportRequest {
    /// Width of the image in pixels.
    pub width: u32,
    /// Height of the image in pixels.
    pub height: u32,
    /// The part of the map to show; `None` is the whole map.
    pub region: Option<MapRegion>,
    /// Whether to draw province and country borders.
    pub borders: bool,
    /// Whether to include the selection highlight (the renderer's selected province).
    pub selection: bool,
    /// Physical pixels per logical pixel; scales border widths like on screen.
    pub dpi: f32,
    /// Longest side of one render tile, `16..=`[`MAX_TILE_SIDE`] (and never more than the
    /// device allows). The picture does not depend on it up to rounding of the tile cameras;
    /// a smaller side only bounds the memory of one tile.
    pub tile_side: u32,
}

impl ExportRequest {
    /// An image of `width` x `height` pixels of the whole map, with borders and without the
    /// selection highlight, at a dpi of 1.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            region: None,
            borders: true,
            selection: false,
            dpi: 1.0,
            tile_side: MAX_TILE_SIDE,
        }
    }

    /// An image `width` pixels wide that fits the whole map of `size` exactly (the height
    /// follows from the map's proportions).
    pub fn whole_map_width(size: MapSize, width: u32) -> Self {
        let height = (f64::from(width) * f64::from(size.height) / f64::from(size.width))
            .round()
            .max(1.0);
        // The height is at most `width * height / width` of a map and was just rounded.
        Self::new(width, height as u32)
    }

    /// Shows only `region` of the map.
    pub fn with_region(mut self, region: MapRegion) -> Self {
        self.region = Some(region);
        self
    }

    /// Draws (or leaves out) the borders.
    pub fn with_borders(mut self, borders: bool) -> Self {
        self.borders = borders;
        self
    }

    /// Includes (or leaves out) the selection highlight.
    pub fn with_selection(mut self, selection: bool) -> Self {
        self.selection = selection;
        self
    }

    /// Sets the dpi that scales border widths.
    pub fn with_dpi(mut self, dpi: f32) -> Self {
        self.dpi = dpi;
        self
    }

    /// Sets the longest side of one render tile.
    pub fn with_tile_side(mut self, tile_side: u32) -> Self {
        self.tile_side = tile_side;
        self
    }
}

/// Everything that can go wrong in an export.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The image has a zero side.
    #[error("the export size {width}x{height} has a zero side")]
    ZeroSize {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// The image is larger than an export may be; nothing was drawn.
    #[error(
        "the export size {width}x{height} is too large (at most {MAX_EXPORT_SIDE} pixels a side and {MAX_EXPORT_PIXELS} pixels in all)"
    )]
    TooLarge {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// The region is empty, negative or not finite, the dpi is not a positive number, or the
    /// tile side is outside `16..=`[`MAX_TILE_SIDE`].
    #[error("the export region, dpi or tile side is not valid")]
    InvalidRequest,
    /// The renderer failed while drawing a tile.
    #[error(transparent)]
    Render(#[from] MapRenderError),
    /// Reading a tile back, or encoding the picture, failed.
    #[error(transparent)]
    Gfx(#[from] GfxError),
}

/// Draws the map as `request` asks and returns the picture.
///
/// # Errors
///
/// The request is invalid or too large, or the GPU work failed (a lost device is
/// [`GfxError::DeviceLost`] inside [`ExportError::Render`] or [`ExportError::Gfx`]).
pub fn export(
    renderer: &mut MapRenderer,
    gpu: &Gpu,
    request: &ExportRequest,
) -> Result<Image, ExportError> {
    profiling::scope!("export");
    let (width, height) = (request.width, request.height);
    if width == 0 || height == 0 {
        return Err(ExportError::ZeroSize { width, height });
    }
    if width > MAX_EXPORT_SIDE
        || height > MAX_EXPORT_SIDE
        || u64::from(width) * u64::from(height) > MAX_EXPORT_PIXELS
    {
        return Err(ExportError::TooLarge { width, height });
    }
    let size = renderer.map().size();
    let region = request.region.unwrap_or_else(|| MapRegion::whole(size));
    if !region.is_valid()
        || !(request.dpi.is_finite() && request.dpi > 0.0)
        || !(16..=MAX_TILE_SIDE).contains(&request.tile_side)
    {
        return Err(ExportError::InvalidRequest);
    }

    // One scale for both axes; the region is centred in the image.
    let scale = (f64::from(width) / region.width).min(f64::from(height) / region.height);
    let centre = (
        region.x + region.width / 2.0,
        region.y + region.height / 2.0,
    );
    let side = request
        .tile_side
        .min(gpu.device().limits().max_texture_dimension_2d);
    let (tile_w, tile_h) = (width.min(side), height.min(side));
    let target = OffscreenTarget::new(gpu, "map export tile", tile_w, tile_h, renderer.format)?;

    // The export must not depend on what the interactive session did before, and must leave it
    // as it was.
    let saved = (renderer.selected, renderer.lod);
    if !request.selection {
        renderer.selected = 0;
    }
    renderer.lod = 0;
    let outcome = draw_tiles(
        renderer,
        gpu,
        request,
        &target,
        scale,
        centre,
        (width, height),
    );
    renderer.selected = saved.0;
    renderer.lod = saved.1;
    outcome
}

fn draw_tiles(
    renderer: &mut MapRenderer,
    gpu: &Gpu,
    request: &ExportRequest,
    target: &OffscreenTarget,
    scale: f64,
    centre: (f64, f64),
    (width, height): (u32, u32),
) -> Result<Image, ExportError> {
    let (tile_w, tile_h) = target.size();
    let mut picture = Image::filled(width, height, [0, 0, 0, 255])?;
    let map_w = f64::from(renderer.map().size().width);
    let columns = width.div_ceil(tile_w);
    let rows = height.div_ceil(tile_h);
    for row in 0..rows {
        // The last tile of a row or column is pulled back so every tile has the target's size;
        // the overlap is drawn twice with identical pixels.
        let top = (row * tile_h).min(height - tile_h);
        for column in 0..columns {
            let left = (column * tile_w).min(width - tile_w);
            let mut camera = Camera::new(renderer.map().size());
            // The camera is set field by field: `normalize` would clamp the zoom and the view
            // to the map, which an export of a zoomed-out or off-map region must not.
            camera.scale = scale;
            camera.center_x = (centre.0
                + (f64::from(left) + f64::from(tile_w) / 2.0 - f64::from(width) / 2.0) / scale)
                .rem_euclid(map_w);
            camera.center_y = centre.1
                + (f64::from(top) + f64::from(tile_h) / 2.0 - f64::from(height) / 2.0) / scale;
            let frame = MapFrame {
                camera,
                viewport: (tile_w, tile_h),
                dpi: request.dpi,
                draw_borders: request.borders,
            };
            renderer.render(gpu, PassTarget::Offscreen(target), &frame, None)?;
            let tile = capture::read_texture(gpu, target.texture())?;
            picture.blit(&tile, left, top);
        }
    }
    Ok(picture)
}

/// [`export`], encoded as a PNG into `out`.
///
/// # Errors
///
/// As [`export`], and the PNG could not be written.
pub fn export_png(
    renderer: &mut MapRenderer,
    gpu: &Gpu,
    request: &ExportRequest,
    out: impl Write,
) -> Result<(), ExportError> {
    let picture = export(renderer, gpu, request)?;
    capture::encode_png(&picture, out)?;
    Ok(())
}
