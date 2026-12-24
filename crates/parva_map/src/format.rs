//! The baked map artifact.
//!
//! Layout (all integers little-endian):
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `PMAP` |
//! | 2 | format version ([`FORMAT_VERSION`]) |
//! | 8 | source hash (XXH64 of the map source, set by the baker) |
//! | 4 | body length `n` |
//! | `n` | body: postcard-encoded provinces, graph, borders and LZ4-compressed id raster, followed (version 2) by the geography |
//! | 4 | CRC-32 of every preceding byte |
//!
//! Version 2 appends the [`Geography`] block (region tree, terrain, typed edges, features,
//! georeference) to the version 1 body. The writer always writes version 2; the reader accepts
//! [`OLDEST_READABLE_VERSION`] up to [`FORMAT_VERSION`]. A version 1 artifact reads with
//! [`Geography::legacy`] (one root region, no terrain, no edge kinds, no georeference) and
//! decodes to the same graph, borders and raster it always did. Any other version is
//! rejected with [`FormatError::UnsupportedVersion`].
//!
//! [`BakedMap::decode`] treats its input as hostile: every length is bounded by the
//! input or by [`MAX_PIXELS`], the checksum is verified before the body is parsed,
//! and the decoded structure is validated, so truncated or corrupted bytes give an
//! error and never a panic.

use serde::{Deserialize, Serialize};

use crate::border::{BorderError, BorderPolyline, Borders};
use crate::coord::{MAX_PIXELS, MapPos, MapSize};
use crate::geography::{Geography, GeographyData, GeographyError};
use crate::graph::{Edge, GraphError, MapGraph, Province, ProvinceId};
use crate::raster::{IdRaster, RasterError};

/// The artifact magic.
pub const MAGIC: [u8; 4] = *b"PMAP";
/// Current artifact format version, the one the writer produces.
pub const FORMAT_VERSION: u16 = 2;
/// Oldest artifact format version the reader still accepts.
pub const OLDEST_READABLE_VERSION: u16 = 1;

const HEADER_LEN: usize = 4 + 2 + 8 + 4;
const CRC_LEN: usize = 4;

/// Largest magnitude of a coordinate of a province's centre. The difference of two
/// such coordinates fits `i32` and a squared distance fits `i64`. A baker writes
/// centres inside the raster, far below this.
const MAX_CENTER: u32 = (i32::MAX / 2) as u32;

/// Why an artifact could not be read or built.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// The input ends before the artifact does.
    #[error("artifact is truncated")]
    Truncated,
    /// The input does not start with the artifact magic.
    #[error("not a baked map artifact (bad magic)")]
    BadMagic,
    /// The artifact was written by an incompatible format version.
    #[error(
        "unsupported artifact format version {found} (this build reads versions {OLDEST_READABLE_VERSION} to {supported})"
    )]
    UnsupportedVersion {
        /// Version in the file.
        found: u16,
        /// Newest version this build reads and the one it writes.
        supported: u16,
    },
    /// Bytes follow the artifact.
    #[error("{0} unexpected bytes follow the artifact")]
    TrailingBytes(usize),
    /// The checksum does not match the content.
    #[error("artifact checksum mismatch")]
    ChecksumMismatch,
    /// The body could not be decoded.
    #[error("artifact body is corrupt: {0}")]
    Corrupt(String),
    /// The body decoded but is not a consistent map.
    #[error("artifact is inconsistent: {0}")]
    Invalid(String),
    /// The map is too large for the format.
    #[error("map is too large for the artifact format")]
    TooLarge,
}

impl From<GraphError> for FormatError {
    fn from(error: GraphError) -> Self {
        FormatError::Invalid(error.to_string())
    }
}

impl From<BorderError> for FormatError {
    fn from(error: BorderError) -> Self {
        FormatError::Invalid(error.to_string())
    }
}

impl From<GeographyError> for FormatError {
    fn from(error: GeographyError) -> Self {
        FormatError::Invalid(error.to_string())
    }
}

impl From<RasterError> for FormatError {
    fn from(error: RasterError) -> Self {
        FormatError::Invalid(error.to_string())
    }
}

/// The version 1 body; version 2 is this followed by [`GeographyData`] (postcard fields are
/// positional, so the prefix is byte-identical).
#[derive(Serialize, Deserialize)]
struct Body {
    width: u32,
    height: u32,
    provinces: Vec<Province>,
    offsets: Vec<u32>,
    edges: Vec<Edge>,
    polylines: Vec<BorderPolyline>,
    points: Vec<[i32; 2]>,
    raster_lz4: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct BodyV2 {
    base: Body,
    geography: GeographyData,
}

/// A baked map: province graph, border polylines, the id raster and the geography.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BakedMap {
    source_hash: u64,
    graph: MapGraph,
    borders: Borders,
    raster: IdRaster,
    geography: Geography,
}

impl BakedMap {
    /// Assembles a map and checks that the parts agree with each other: every raster
    /// pixel is a known province, every province covers exactly its recorded pixels,
    /// and every border polyline joins known provinces.
    ///
    /// The map gets the [`Geography::legacy`] geography; use [`BakedMap::with_geography`]
    /// to give it regions, terrain, typed edges, features or a georeference.
    pub fn new(
        source_hash: u64,
        graph: MapGraph,
        borders: Borders,
        raster: IdRaster,
    ) -> Result<BakedMap, FormatError> {
        let geography = Geography::legacy(&graph);
        BakedMap::assemble(source_hash, graph, borders, raster, geography)
    }

    /// Like [`BakedMap::new`], with the geography given as data. The data is checked against
    /// the graph: see [`Geography::new`].
    pub fn with_geography(
        source_hash: u64,
        graph: MapGraph,
        borders: Borders,
        raster: IdRaster,
        geography: GeographyData,
    ) -> Result<BakedMap, FormatError> {
        let geography = Geography::new(geography, &graph)?;
        BakedMap::assemble(source_hash, graph, borders, raster, geography)
    }

    fn assemble(
        source_hash: u64,
        graph: MapGraph,
        borders: Borders,
        raster: IdRaster,
        geography: Geography,
    ) -> Result<BakedMap, FormatError> {
        let size = raster.size();
        let mut counts = vec![0u32; usize::from(u16::MAX) + 1];
        for &id in raster.ids() {
            let slot = &mut counts[usize::from(id)];
            *slot = slot.saturating_add(1);
        }
        if counts[0] != 0 {
            return Err(FormatError::Invalid(
                "raster contains the reserved id 0".to_owned(),
            ));
        }
        let mut covered = 0u64;
        for province in graph.provinces() {
            let seen = counts[usize::from(province.id.0)];
            if seen != province.pixel_count || seen == 0 {
                return Err(FormatError::Invalid(format!(
                    "province {} records {} pixels but the raster has {seen}",
                    province.id.0, province.pixel_count
                )));
            }
            let [min_x, min_y, max_x, max_y] = province.aabb;
            // `x` is unwrapped across the seam, so it may leave the raster on either
            // side; only a width `max_x - min_x + 1` that does not fit is refused.
            if min_x > max_x
                || max_x.checked_sub(min_x).is_none_or(|span| span == i32::MAX)
                || min_y > max_y
                || min_y < 0
                || i64::from(max_y) >= i64::from(size.height)
            {
                return Err(FormatError::Invalid(format!(
                    "province {} has an invalid bounding box",
                    province.id.0
                )));
            }
            if province
                .center
                .iter()
                .any(|value| value.unsigned_abs() > MAX_CENTER)
            {
                return Err(FormatError::Invalid(format!(
                    "province {} has an invalid centre",
                    province.id.0
                )));
            }
            covered += u64::from(seen);
        }
        if covered != size.pixel_count() {
            return Err(FormatError::Invalid(
                "raster contains an id that is not a province".to_owned(),
            ));
        }
        for polyline in borders.polylines() {
            if graph.index_of(polyline.a).is_none() || graph.index_of(polyline.b).is_none() {
                return Err(FormatError::Invalid(
                    "border polyline joins an unknown province".to_owned(),
                ));
            }
        }
        Ok(BakedMap {
            source_hash,
            graph,
            borders,
            raster,
            geography,
        })
    }

    /// Hash of the map source this artifact was baked from.
    pub fn source_hash(&self) -> u64 {
        self.source_hash
    }

    /// The province graph.
    pub fn graph(&self) -> &MapGraph {
        &self.graph
    }

    /// The border polylines.
    pub fn borders(&self) -> &Borders {
        &self.borders
    }

    /// The id raster.
    pub fn raster(&self) -> &IdRaster {
        &self.raster
    }

    /// Regions, terrain, typed edges, features and the georeference.
    pub fn geography(&self) -> &Geography {
        &self.geography
    }

    /// Raster dimensions.
    pub fn size(&self) -> MapSize {
        self.raster.size()
    }

    /// The province under a map-space point (CPU picking).
    pub fn pick(&self, pos: MapPos) -> Option<ProvinceId> {
        self.raster.pick(pos)
    }

    /// Serialises the map as a version 2 artifact. Equal maps always produce equal bytes.
    pub fn encode(&self) -> Result<Vec<u8>, FormatError> {
        let size = self.raster.size();
        let body = BodyV2 {
            base: Body {
                width: size.width,
                height: size.height,
                provinces: self.graph.provinces().to_vec(),
                offsets: self.graph.offsets().to_vec(),
                edges: self.graph.edges().to_vec(),
                polylines: self.borders.polylines().to_vec(),
                points: self.borders.points().to_vec(),
                raster_lz4: lz4_flex::block::compress(&self.raster.to_le_bytes()),
            },
            geography: self.geography.data().clone(),
        };
        let body =
            postcard::to_stdvec(&body).map_err(|error| FormatError::Corrupt(error.to_string()))?;
        let body_len = u32::try_from(body.len()).map_err(|_| FormatError::TooLarge)?;

        let mut out = Vec::with_capacity(HEADER_LEN + body.len() + CRC_LEN);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        out.extend_from_slice(&self.source_hash.to_le_bytes());
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&body);
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        Ok(out)
    }

    /// Reads a version 1 or version 2 artifact. Never panics on malformed input.
    pub fn decode(bytes: &[u8]) -> Result<BakedMap, FormatError> {
        if bytes.len() < MAGIC.len() {
            return Err(FormatError::Truncated);
        }
        if bytes[..MAGIC.len()] != MAGIC {
            return Err(FormatError::BadMagic);
        }
        if bytes.len() < HEADER_LEN + CRC_LEN {
            return Err(FormatError::Truncated);
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if !(OLDEST_READABLE_VERSION..=FORMAT_VERSION).contains(&version) {
            return Err(FormatError::UnsupportedVersion {
                found: version,
                supported: FORMAT_VERSION,
            });
        }
        let mut hash = [0u8; 8];
        hash.copy_from_slice(&bytes[6..14]);
        let source_hash = u64::from_le_bytes(hash);
        let body_len = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]) as usize;

        let total = HEADER_LEN
            .checked_add(body_len)
            .and_then(|length| length.checked_add(CRC_LEN))
            .ok_or(FormatError::Truncated)?;
        if bytes.len() < total {
            return Err(FormatError::Truncated);
        }
        if bytes.len() > total {
            return Err(FormatError::TrailingBytes(bytes.len() - total));
        }
        let (covered, crc_bytes) = bytes.split_at(total - CRC_LEN);
        let stored = u32::from_le_bytes([crc_bytes[0], crc_bytes[1], crc_bytes[2], crc_bytes[3]]);
        if crc32fast::hash(covered) != stored {
            return Err(FormatError::ChecksumMismatch);
        }

        let corrupt = |error: postcard::Error| FormatError::Corrupt(error.to_string());
        let (body, geography, rest): (Body, Option<GeographyData>, &[u8]) = if version == 1 {
            let (body, rest) =
                postcard::take_from_bytes::<Body>(&covered[HEADER_LEN..]).map_err(corrupt)?;
            (body, None, rest)
        } else {
            let (body, rest) =
                postcard::take_from_bytes::<BodyV2>(&covered[HEADER_LEN..]).map_err(corrupt)?;
            (body.base, Some(body.geography), rest)
        };
        if !rest.is_empty() {
            return Err(FormatError::Corrupt(format!(
                "{} bytes left over in the body",
                rest.len()
            )));
        }

        let size = MapSize::new(body.width, body.height)
            .ok_or_else(|| FormatError::Invalid("raster size out of range".to_owned()))?;
        debug_assert!(size.pixel_count() <= MAX_PIXELS);
        let raster_len =
            usize::try_from(size.pixel_count() * 2).map_err(|_| FormatError::TooLarge)?;
        let raster_bytes = lz4_flex::block::decompress(&body.raster_lz4, raster_len)
            .map_err(|error| FormatError::Corrupt(error.to_string()))?;
        let raster = IdRaster::from_le_bytes(size, &raster_bytes)?;
        let graph = MapGraph::from_parts(body.provinces, body.offsets, body.edges)?;
        let borders = Borders::new(body.polylines, body.points)?;
        match geography {
            None => BakedMap::new(source_hash, graph, borders, raster),
            Some(geography) => {
                BakedMap::with_geography(source_hash, graph, borders, raster, geography)
            }
        }
    }
}
