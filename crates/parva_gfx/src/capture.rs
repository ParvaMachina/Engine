//! Frame capture: reading a texture back as an RGBA image, PNG encoding and decoding, and the
//! image comparator of the visual tests.
//!
//! * [`read_texture`] copies any 2D colour texture (an [`OffscreenTarget`](crate::OffscreenTarget),
//!   a render target the caller made) into an [`Image`]: tightly packed RGBA, rows without the
//!   alignment padding the GPU copy needs, `BGRA` formats swizzled. The texture needs
//!   `COPY_SRC`. Nothing is converted between colour spaces: the bytes are what the target held.
//! * [`encode_png`], [`write_png`] and [`decode_png`] move an [`Image`] to and from PNG.
//! * [`compare`] decides whether two images are "the same picture" under a [`Tolerance`], and
//!   returns the counts and a difference image for a person to look at.
//!
//! # The comparison rule
//!
//! Software rasterisers differ a little between versions, so a byte-exact comparison would fail
//! for no reason, and a relative threshold would miss a single missing glyph in a large frame.
//! The rule has two parts, counted per pixel on the largest absolute difference of any of its
//! four channels (`delta`):
//!
//! * a pixel is *different* when `delta > noise`; the images fail when more than `max_pixels`
//!   pixels are different (an absolute count: one glyph is about 150 pixels at 1280 x 720);
//! * a pixel is *hard* when `delta > hard`; the images fail when more than `max_hard` pixels are
//!   hard (`0` means a single badly wrong pixel fails the comparison).
//!
//! [`Tolerance::DEFAULT`] holds the starting values of the visual regression suite; the suite's
//! own phase measures the real difference between environments and fixes them.

use std::io::{Cursor, Write};
use std::path::Path;
use std::sync::mpsc;

use crate::{GfxError, Gpu};

/// A picture in memory: `width x height` pixels of 8-bit RGBA, rows top to bottom with no
/// padding. The bytes are whatever the source held: nothing is converted between colour spaces
/// or between straight and premultiplied alpha (a capture of a target the batcher drew into
/// carries premultiplied colour, and the PNG written from it does too).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    /// An image from tightly packed RGBA bytes.
    ///
    /// # Errors
    ///
    /// `rgba` is not exactly `width * height * 4` bytes, or an extent is zero.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, GfxError> {
        if width == 0 || height == 0 {
            return Err(GfxError::Invalid("an image has a zero extent".to_owned()));
        }
        let expected = u64::from(width) * u64::from(height) * 4;
        if rgba.len() as u64 != expected {
            return Err(GfxError::Invalid(format!(
                "a {width}x{height} image needs {expected} bytes, got {}",
                rgba.len()
            )));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// An image filled with one colour.
    ///
    /// # Errors
    ///
    /// An extent is zero or the image would not fit in memory addressing.
    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Result<Self, GfxError> {
        let bytes = usize::try_from(u64::from(width) * u64::from(height))
            .ok()
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| GfxError::Invalid("the image is too large".to_owned()))?;
        let mut data = Vec::with_capacity(bytes);
        for _ in 0..bytes / 4 {
            data.extend_from_slice(&rgba);
        }
        Self::new(width, height, data)
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels: `height` rows of `width * 4` bytes.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// The pixels, mutable.
    pub fn rgba_mut(&mut self) -> &mut [u8] {
        &mut self.rgba
    }

    /// Gives the bytes back.
    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }

    /// The pixel at `(x, y)`, or `None` outside the image.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let at = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba
            .get(at..at + 4)
            .map(|texel| [texel[0], texel[1], texel[2], texel[3]])
    }

    /// Copies the `width x height` block at `(x, y)` of `source` into this image at `(x, y)`,
    /// clipped to both images. Used to assemble tiles.
    pub fn blit(&mut self, source: &Image, x: u32, y: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let columns = source.width.min(self.width - x) as usize;
        let rows = source.height.min(self.height - y) as usize;
        for row in 0..rows {
            let from = row * source.width as usize * 4;
            let to = ((y as usize + row) * self.width as usize + x as usize) * 4;
            self.rgba[to..to + columns * 4].copy_from_slice(&source.rgba[from..from + columns * 4]);
        }
    }
}

/// Copies a 2D texture (mip level 0) into an [`Image`] and waits for the GPU.
///
/// Supported formats are `Rgba8Unorm`, `Rgba8UnormSrgb`, `Bgra8Unorm` and `Bgra8UnormSrgb`; the
/// texture must have been created with `COPY_SRC`, one layer and no multisampling.
///
/// # Errors
///
/// The texture cannot be read (format, usage, size), the device is lost, or the read-back fails.
pub fn read_texture(gpu: &Gpu, texture: &wgpu::Texture) -> Result<Image, GfxError> {
    gpu.ensure_alive()?;
    let swap_red_blue = match texture.format() {
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => false,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => true,
        other => {
            return Err(GfxError::Invalid(format!(
                "cannot capture a texture of format {other:?}; use an 8-bit RGBA or BGRA format"
            )));
        }
    };
    if !texture.usage().contains(wgpu::TextureUsages::COPY_SRC) {
        return Err(GfxError::Invalid(
            "the texture was created without COPY_SRC, so it cannot be captured".to_owned(),
        ));
    }
    if texture.dimension() != wgpu::TextureDimension::D2
        || texture.depth_or_array_layers() != 1
        || texture.sample_count() != 1
    {
        return Err(GfxError::Invalid(
            "only single-layer, single-sample 2D textures can be captured".to_owned(),
        ));
    }
    let (width, height) = (texture.width(), texture.height());
    if width == 0 || height == 0 {
        return Err(GfxError::Invalid(
            "the texture has a zero extent".to_owned(),
        ));
    }
    let row = width * 4;
    let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_row = row.div_ceil(alignment) * alignment;
    let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("capture read-back"),
        size: u64::from(padded_row) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("capture read-back"),
        });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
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
    let mut rgba = Vec::with_capacity(row as usize * height as usize);
    for y in 0..height as usize {
        let start = y * padded_row as usize;
        rgba.extend_from_slice(&view[start..start + row as usize]);
    }
    drop(view);
    buffer.unmap();
    if swap_red_blue {
        for texel in rgba.as_chunks_mut::<4>().0 {
            texel.swap(0, 2);
        }
    }
    Image::new(width, height, rgba)
}

fn png_error(error: impl std::fmt::Display) -> GfxError {
    GfxError::Image(error.to_string())
}

/// Encodes `image` as an 8-bit RGBA PNG into `out`.
///
/// # Errors
///
/// Writing to `out` failed.
pub fn encode_png(image: &Image, out: impl Write) -> Result<(), GfxError> {
    let mut encoder = png::Encoder::new(out, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(png_error)?;
    writer.write_image_data(&image.rgba).map_err(png_error)?;
    writer.finish().map_err(png_error)
}

/// Writes `image` to `path` as a PNG, replacing the file.
///
/// # Errors
///
/// The file could not be created or written.
pub fn write_png(image: &Image, path: &Path) -> Result<(), GfxError> {
    let file = std::fs::File::create(path).map_err(|e| GfxError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    let mut buffered = std::io::BufWriter::new(file);
    encode_png(image, &mut buffered)?;
    buffered.flush().map_err(|e| GfxError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })
}

/// Decodes a PNG of any colour type into an [`Image`] (palette and grey images are expanded,
/// 16-bit channels reduced to 8 bits, missing alpha set to opaque).
///
/// # Errors
///
/// The bytes are not a decodable PNG.
pub fn decode_png(bytes: &[u8]) -> Result<Image, GfxError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(png_error)?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| GfxError::Image("the PNG is too large to decode".to_owned()))?;
    let mut buffer = vec![0u8; size];
    let info = reader.next_frame(&mut buffer).map_err(png_error)?;
    buffer.truncate(info.buffer_size());
    if info.bit_depth != png::BitDepth::Eight {
        return Err(GfxError::Image(format!(
            "unsupported PNG bit depth {:?}",
            info.bit_depth
        )));
    }
    let rgba = match info.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::Rgb => buffer
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Grayscale => buffer.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buffer
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Indexed => {
            return Err(GfxError::Image(
                "an indexed PNG was not expanded".to_owned(),
            ));
        }
    };
    Image::new(info.width, info.height, rgba)
}

/// How different two images may be and still count as the same picture. See the
/// [module documentation](self) for the rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tolerance {
    /// A pixel whose channels all differ by at most this much counts as equal.
    pub noise: u8,
    /// Most pixels allowed to differ by more than `noise`.
    pub max_pixels: u32,
    /// A pixel with a channel difference above this is "hard".
    pub hard: u8,
    /// Most hard pixels allowed (`0`: none).
    pub max_hard: u32,
}

impl Tolerance {
    /// Starting values of the visual regression suite: noise of 8/255, 64 differing pixels, hard
    /// above 64/255, no hard pixel.
    pub const DEFAULT: Tolerance = Tolerance {
        noise: 8,
        max_pixels: 64,
        hard: 64,
        max_hard: 0,
    };

    /// Byte-exact: any difference fails.
    pub const EXACT: Tolerance = Tolerance {
        noise: 0,
        max_pixels: 0,
        hard: 0,
        max_hard: 0,
    };
}

impl Default for Tolerance {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The outcome of [`compare`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    /// Pixels with a channel difference above [`Tolerance::noise`].
    pub differing: u32,
    /// Pixels with a channel difference above [`Tolerance::hard`].
    pub hard: u32,
    /// Largest channel difference anywhere.
    pub max_delta: u8,
    /// Whether the counts are within the tolerance.
    pub passed: bool,
    /// A picture of the difference: pixels within the noise are the expected image dimmed to
    /// grey, pixels beyond the noise are orange, hard pixels are red.
    pub diff_image: Image,
}

/// Compares `actual` with `expected` under `tolerance`.
///
/// # Errors
///
/// The images have different sizes (that is a failure of its own; there is no per-pixel answer).
pub fn compare(expected: &Image, actual: &Image, tolerance: Tolerance) -> Result<Diff, GfxError> {
    if (expected.width, expected.height) != (actual.width, actual.height) {
        return Err(GfxError::Invalid(format!(
            "the images differ in size: expected {}x{}, actual {}x{}",
            expected.width, expected.height, actual.width, actual.height
        )));
    }
    let mut differing = 0u32;
    let mut hard = 0u32;
    let mut max_delta = 0u8;
    let mut picture = Vec::with_capacity(expected.rgba.len());
    for (e, a) in expected
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(actual.rgba.as_chunks::<4>().0)
    {
        let delta = e
            .iter()
            .zip(a)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        max_delta = max_delta.max(delta);
        if delta > tolerance.hard {
            hard = hard.saturating_add(1);
        }
        if delta > tolerance.noise {
            differing = differing.saturating_add(1);
            picture.extend_from_slice(if delta > tolerance.hard {
                &[255, 0, 0, 255]
            } else {
                &[255, 160, 0, 255]
            });
        } else {
            // Rec. 601 luma of the expected pixel, dimmed so the marks stand out.
            let luma =
                (u32::from(e[0]) * 299 + u32::from(e[1]) * 587 + u32::from(e[2]) * 114) / 1000;
            let dim = (luma / 3) as u8;
            picture.extend_from_slice(&[dim, dim, dim, 255]);
        }
    }
    Ok(Diff {
        differing,
        hard,
        max_delta,
        passed: differing <= tolerance.max_pixels && hard <= tolerance.max_hard,
        diff_image: Image::new(expected.width, expected.height, picture)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Image {
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&f(x, y));
            }
        }
        Image::new(width, height, data).expect("image")
    }

    #[test]
    fn an_image_checks_its_size_and_clips_blits() {
        assert!(Image::new(0, 4, vec![]).is_err());
        assert!(Image::new(2, 2, vec![0; 15]).is_err());
        let mut canvas = Image::filled(4, 4, [0, 0, 0, 255]).expect("canvas");
        let tile = Image::filled(3, 3, [9, 8, 7, 255]).expect("tile");
        canvas.blit(&tile, 2, 2);
        assert_eq!(canvas.pixel(1, 1), Some([0, 0, 0, 255]));
        assert_eq!(canvas.pixel(2, 2), Some([9, 8, 7, 255]));
        assert_eq!(canvas.pixel(3, 3), Some([9, 8, 7, 255]));
        assert_eq!(canvas.pixel(4, 0), None);
        // Entirely outside: nothing happens.
        canvas.blit(&tile, 4, 0);
    }

    #[test]
    fn a_png_round_trips_exactly() {
        let source = image(37, 5, |x, y| {
            [x as u8 * 6, y as u8 * 40, (x * y) as u8, 255 - x as u8]
        });
        let mut bytes = Vec::new();
        encode_png(&source, &mut bytes).expect("encode");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let back = decode_png(&bytes).expect("decode");
        assert_eq!(back, source);
        assert!(decode_png(b"not a png").is_err());
    }

    #[test]
    fn identical_images_pass_even_with_no_tolerance() {
        let a = image(8, 8, |x, y| [x as u8 * 30, y as u8 * 30, 0, 255]);
        let diff = compare(&a, &a.clone(), Tolerance::EXACT).expect("compare");
        assert_eq!((diff.differing, diff.hard, diff.max_delta), (0, 0, 0));
        assert!(diff.passed);
    }

    #[test]
    fn noise_below_the_threshold_is_ignored_and_above_it_counts() {
        let a = Image::filled(10, 10, [100, 100, 100, 255]).expect("a");
        let mut b = a.clone();
        // 8 apart: noise. 9 apart: a different pixel, not hard.
        b.rgba_mut()[..4].copy_from_slice(&[108, 100, 100, 255]);
        b.rgba_mut()[4..8].copy_from_slice(&[100, 109, 100, 255]);
        let diff = compare(&a, &b, Tolerance::DEFAULT).expect("compare");
        assert_eq!((diff.differing, diff.hard, diff.max_delta), (1, 0, 9));
        assert!(diff.passed);
        assert_eq!(diff.diff_image.pixel(1, 0), Some([255, 160, 0, 255]));
    }

    #[test]
    fn the_pixel_count_is_absolute_so_a_missing_glyph_fails_a_big_frame() {
        let a = Image::filled(200, 200, [0, 0, 0, 255]).expect("a");
        let mut b = a.clone();
        // A "glyph": 150 pixels differing by 40 (above noise, below hard).
        for i in 0..150 {
            b.rgba_mut()[i * 4] = 40;
        }
        let diff = compare(&a, &b, Tolerance::DEFAULT).expect("compare");
        assert_eq!((diff.differing, diff.hard), (150, 0));
        assert!(!diff.passed, "150 differing pixels exceed max_pixels = 64");
        let few = {
            let mut c = a.clone();
            for i in 0..64 {
                c.rgba_mut()[i * 4] = 40;
            }
            compare(&a, &c, Tolerance::DEFAULT).expect("compare")
        };
        assert!(few.passed, "64 differing pixels are within max_pixels");
    }

    #[test]
    fn a_single_hard_pixel_fails() {
        let a = Image::filled(50, 50, [10, 10, 10, 255]).expect("a");
        let mut b = a.clone();
        b.rgba_mut()[3] = 255 - 70;
        let diff = compare(&a, &b, Tolerance::DEFAULT).expect("compare");
        assert_eq!((diff.differing, diff.hard), (1, 1));
        assert!(!diff.passed);
        assert_eq!(diff.diff_image.pixel(0, 0), Some([255, 0, 0, 255]));
    }

    #[test]
    fn different_sizes_are_an_error() {
        let a = Image::filled(4, 4, [0; 4]).expect("a");
        let b = Image::filled(4, 5, [0; 4]).expect("b");
        assert!(matches!(
            compare(&a, &b, Tolerance::DEFAULT),
            Err(GfxError::Invalid(_))
        ));
    }
}
