//! The map source contract: what a game's map tooling hands to the baker.
//!
//! A source is a directory holding
//!
//! - `provinces.png` (required): the province raster, 8-bit or 16-bit grayscale (the pixel
//!   value *is* the province id) or 8-bit RGB (the pixel colour is looked up in the
//!   definitions). Row 0 is the top; the map wraps horizontally.
//! - `provinces.jsonc` (required): the province definitions.
//! - `adjacency_overrides.jsonc` (optional): extra links and blocked borders.
//!
//! The two JSONC files may carry `//` and `/* */` comments and trailing commas.
//! Unknown fields are rejected, so a typo never silently drops data.
//!
//! ```jsonc
//! // provinces.jsonc
//! { "provinces": [
//!   { "id": 1, "key": "alpha", "kind": "land",
//!     "color": [200, 40, 40],   // required for RGB rasters only
//!     "center": [12, 30] }      // optional; defaults to the pixel centroid
//! ] }
//! // adjacency_overrides.jsonc
//! { "links": [
//!   { "a": "alpha", "b": "beta", "kind": "strait", "distance": 12 }  // kind: strait | canal | blocked
//! ] }
//! ```

use std::io::Cursor;
use std::path::{Path, PathBuf};

use parva_map::{MapSize, ProvinceKind};
use serde::Deserialize;

/// File names of the source contract.
pub const RASTER_FILE: &str = "provinces.png";
/// Province definitions file name.
pub const DEFINITIONS_FILE: &str = "provinces.jsonc";
/// Adjacency overrides file name.
pub const OVERRIDES_FILE: &str = "adjacency_overrides.jsonc";

/// Why a source could not be read.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// A file could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The raster is not a decodable PNG.
    #[error("cannot decode {RASTER_FILE}: {0}")]
    Png(String),
    /// The raster is a PNG the contract does not accept.
    #[error("unsupported {RASTER_FILE}: {0}")]
    UnsupportedPng(String),
    /// A JSONC file is malformed.
    #[error("cannot parse {file}: {message}")]
    Json {
        /// The file name.
        file: &'static str,
        /// The parser message.
        message: String,
    },
}

/// How raster pixel values are interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasterMode {
    /// The pixel value is the province id.
    Gray,
    /// The pixel value is `0xRRGGBB` and maps to an id through the definitions.
    Rgb,
}

/// The decoded province raster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRaster {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// How [`SourceRaster::values`] are interpreted.
    pub mode: RasterMode,
    /// Row-major pixel values.
    pub values: Vec<u32>,
}

/// Province kind as written in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KindDef {
    /// Land.
    Land,
    /// Sea or lake.
    Water,
    /// Never traversed.
    Impassable,
}

impl From<KindDef> for ProvinceKind {
    fn from(kind: KindDef) -> Self {
        match kind {
            KindDef::Land => ProvinceKind::Land,
            KindDef::Water => ProvinceKind::Water,
            KindDef::Impassable => ProvinceKind::Impassable,
        }
    }
}

/// One province definition.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvinceDef {
    /// Id in the raster (`1..=65535`).
    pub id: u32,
    /// Stable string key, unique across the map.
    pub key: String,
    /// Land, water or impassable.
    pub kind: KindDef,
    /// Raster colour, required when the raster is RGB.
    #[serde(default)]
    pub color: Option<[u8; 3]>,
    /// Representative pixel; defaults to the pixel centroid.
    #[serde(default)]
    pub center: Option<[i32; 2]>,
}

/// All province definitions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definitions {
    /// The provinces, in any order.
    pub provinces: Vec<ProvinceDef>,
}

/// What an override link does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    /// Links two provinces across water.
    Strait,
    /// Links two provinces through a canal.
    Canal,
    /// Forbids movement across an existing border.
    Blocked,
}

/// One override link between two provinces named by key.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkDef {
    /// Key of one province.
    pub a: String,
    /// Key of the other province.
    pub b: String,
    /// Strait, canal or blocked.
    pub kind: LinkKind,
    /// Distance in whole pixels; defaults to the centre-to-centre distance.
    #[serde(default)]
    pub distance: Option<u32>,
}

/// All adjacency overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    /// The links, in any order.
    #[serde(default)]
    pub links: Vec<LinkDef>,
}

/// A complete map source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapSource {
    /// The province raster.
    pub raster: SourceRaster,
    /// The province definitions.
    pub definitions: Definitions,
    /// The adjacency overrides.
    pub overrides: Overrides,
}

impl MapSource {
    /// Reads a source directory.
    pub fn load_dir(dir: &Path) -> Result<MapSource, SourceError> {
        let read = |name: &str| -> Result<Vec<u8>, SourceError> {
            let path = dir.join(name);
            std::fs::read(&path).map_err(|source| SourceError::Io { path, source })
        };
        let raster = decode_png(&read(RASTER_FILE)?)?;
        let text = |file: &'static str, bytes: Vec<u8>| {
            String::from_utf8(bytes).map_err(|error| SourceError::Json {
                file,
                message: format!("the file is not valid UTF-8 ({error}); save it as UTF-8"),
            })
        };
        let definitions = parse_definitions(&text(DEFINITIONS_FILE, read(DEFINITIONS_FILE)?)?)?;
        let overrides = if dir.join(OVERRIDES_FILE).exists() {
            parse_overrides(&text(OVERRIDES_FILE, read(OVERRIDES_FILE)?)?)?
        } else {
            Overrides::default()
        };
        Ok(MapSource {
            raster,
            definitions,
            overrides,
        })
    }
}

/// Parses `provinces.jsonc` text.
pub fn parse_definitions(text: &str) -> Result<Definitions, SourceError> {
    parse_jsonc(DEFINITIONS_FILE, text)
}

/// Parses `adjacency_overrides.jsonc` text.
pub fn parse_overrides(text: &str) -> Result<Overrides, SourceError> {
    parse_jsonc(OVERRIDES_FILE, text)
}

fn parse_jsonc<T: for<'de> Deserialize<'de>>(
    file: &'static str,
    text: &str,
) -> Result<T, SourceError> {
    let json = strip_jsonc(text).map_err(|message| SourceError::Json { file, message })?;
    serde_json::from_str(&json).map_err(|error| SourceError::Json {
        file,
        message: error.to_string(),
    })
}

/// Turns JSONC into JSON: removes comments (keeping line breaks) and trailing commas.
pub fn strip_jsonc(text: &str) -> Result<String, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut no_comments = String::with_capacity(text.len());
    let mut index = 0;
    let mut in_string = false;
    while index < chars.len() {
        let c = chars[index];
        if in_string {
            no_comments.push(c);
            if c == '\\' && index + 1 < chars.len() {
                no_comments.push(chars[index + 1]);
                index += 1;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            no_comments.push(c);
        } else if c == '/' && chars.get(index + 1) == Some(&'/') {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        } else if c == '/' && chars.get(index + 1) == Some(&'*') {
            index += 2;
            loop {
                match (chars.get(index), chars.get(index + 1)) {
                    (Some('*'), Some('/')) => {
                        index += 1;
                        break;
                    }
                    (Some('\n'), _) => no_comments.push('\n'),
                    (Some(_), _) => {}
                    (None, _) => return Err("unterminated block comment".to_owned()),
                }
                index += 1;
            }
            no_comments.push(' ');
        } else {
            no_comments.push(c);
        }
        index += 1;
    }

    // Drop a comma whose next significant character closes the container.
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(chars.len());
    let mut in_string = false;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if in_string {
            out.push(c);
            if c == '\\' && index + 1 < chars.len() {
                out.push(chars[index + 1]);
                index += 1;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if c == ',' {
            let next = chars[index + 1..].iter().find(|c| !c.is_whitespace());
            if !matches!(next, Some('}' | ']')) {
                out.push(c);
            }
        } else {
            out.push(c);
        }
        index += 1;
    }
    Ok(out)
}

/// Decodes `provinces.png` bytes.
pub fn decode_png(bytes: &[u8]) -> Result<SourceRaster, SourceError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 1 << 30 });
    let mut reader = decoder
        .read_info()
        .map_err(|error| SourceError::Png(error.to_string()))?;
    let (color, depth, width, height) = {
        let info = reader.info();
        (info.color_type, info.bit_depth, info.width, info.height)
    };
    if MapSize::new(width, height).is_none() {
        return Err(SourceError::UnsupportedPng(format!(
            "{width}x{height} is outside the supported raster size"
        )));
    }
    let mode = match (color, depth) {
        (png::ColorType::Grayscale, png::BitDepth::Eight | png::BitDepth::Sixteen) => {
            RasterMode::Gray
        }
        (png::ColorType::Rgb, png::BitDepth::Eight) => RasterMode::Rgb,
        _ => {
            return Err(SourceError::UnsupportedPng(format!(
                "{color:?} at {depth:?} bits; use 8/16-bit grayscale or 8-bit RGB"
            )));
        }
    };
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| SourceError::Png("image is too large".to_owned()))?;
    let mut buffer = vec![0u8; size];
    let frame = reader
        .next_frame(&mut buffer)
        .map_err(|error| SourceError::Png(error.to_string()))?;

    let mut values = Vec::with_capacity(width as usize * height as usize);
    for row in buffer[..frame.buffer_size()].chunks(frame.line_size) {
        match (color, depth) {
            (png::ColorType::Grayscale, png::BitDepth::Eight) => {
                values.extend(row.iter().map(|&v| u32::from(v)));
            }
            (png::ColorType::Grayscale, _) => {
                let (pairs, _) = row.as_chunks::<2>();
                values.extend(pairs.iter().map(|&p| u32::from(u16::from_be_bytes(p))));
            }
            _ => {
                let (triples, _) = row.as_chunks::<3>();
                values.extend(
                    triples.iter().map(|t| {
                        (u32::from(t[0]) << 16) | (u32::from(t[1]) << 8) | u32::from(t[2])
                    }),
                );
            }
        }
    }
    Ok(SourceRaster {
        width,
        height,
        mode,
        values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_and_trailing_commas() {
        let text = r#"{
            // line comment
            "provinces": [ /* block
            comment */
              { "id": 1, "key": "a//b,]", "kind": "land", },
            ],
        }"#;
        let defs = parse_definitions(text).unwrap();
        assert_eq!(defs.provinces.len(), 1);
        assert_eq!(defs.provinces[0].key, "a//b,]");
    }

    #[test]
    fn rejects_unknown_fields_and_bad_syntax() {
        assert!(parse_definitions(r#"{"provinces": [], "extra": 1}"#).is_err());
        assert!(
            parse_definitions(r#"{"provinces": [{"id": 1, "key": "a", "kind": "swamp"}]}"#)
                .is_err()
        );
        assert!(parse_definitions("{ /* never closed").is_err());
        assert!(
            parse_overrides(r#"{"links": [{"a":"x","b":"y","kind":"strait","oops":1}]}"#).is_err()
        );
    }
}
