//! The bake report: diagnostics and statistics.

use std::fmt;

use serde::{Serialize, Serializer};

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The source is rejected; no artifact is produced.
    Error,
    /// The artifact is produced; the author should look.
    Warning,
}

/// Stable identifier of a diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiagCode {
    /// The raster is narrower than 3 pixels or outside the supported size.
    RasterSize,
    /// A definition id is `0` or above 65535.
    InvalidId,
    /// Two definitions share an id.
    DuplicateId,
    /// Two definitions share a key, or a key is empty.
    DuplicateKey,
    /// Two definitions share a colour.
    DuplicateColor,
    /// An RGB raster needs a colour on every definition.
    MissingColor,
    /// A definition centre lies outside the raster.
    CenterOutOfRange,
    /// A raster pixel has no definition.
    UndefinedId,
    /// A definition has no pixel in the raster.
    OrphanProvince,
    /// An override names a key that is not defined.
    UnknownLinkProvince,
    /// An override joins a province to itself.
    SelfLink,
    /// The same override appears twice.
    DuplicateLink,
    /// An override distance is zero.
    InvalidLinkDistance,
    /// A `blocked` override names two provinces that do not share a border.
    BlockedNotAdjacent,
    /// The extracted borders are inconsistent with the raster.
    BorderTopology,
    /// A province consists of more than one connected region.
    MultiComponent,
    /// A definition centre lies on a pixel of another province.
    CenterOutsideProvince,
    /// A geography record (region, terrain, edge kind, feature) has an empty, over-long or duplicate key.
    GeographyKey,
    /// A region names a parent that is not defined.
    UnknownRegionParent,
    /// Following region parents leads back to the region.
    RegionCycle,
    /// The region tree is nested deeper than 255 levels.
    RegionTooDeep,
    /// A region is declared but a province names no region.
    ProvinceWithoutRegion,
    /// A province is attached to a region that has child regions.
    RegionNotLeaf,
    /// `geography.jsonc` names a province, region, terrain or edge kind that is not defined.
    UnknownGeographyRef,
    /// A province or link appears twice in the same geography list.
    DuplicateAssignment,
    /// A typed edge or a feature edge names two provinces that are not linked.
    EdgeNotLinked,
    /// A feature has no province and no edge.
    EmptyFeature,
    /// A terrain or edge kind has too many attributes or an unusable attribute name.
    InvalidAttrs,
    /// The georeference is unusable (zero scale, out of range, bad projection label).
    InvalidGeoref,
}

impl DiagCode {
    /// The stable catalogue string.
    pub fn as_str(self) -> &'static str {
        match self {
            DiagCode::RasterSize => "MAPBAKE_RASTER_SIZE",
            DiagCode::InvalidId => "MAPBAKE_INVALID_ID",
            DiagCode::DuplicateId => "MAPBAKE_DUPLICATE_ID",
            DiagCode::DuplicateKey => "MAPBAKE_DUPLICATE_KEY",
            DiagCode::DuplicateColor => "MAPBAKE_DUPLICATE_COLOR",
            DiagCode::MissingColor => "MAPBAKE_MISSING_COLOR",
            DiagCode::CenterOutOfRange => "MAPBAKE_CENTER_OUT_OF_RANGE",
            DiagCode::UndefinedId => "MAPBAKE_UNDEFINED_ID",
            DiagCode::OrphanProvince => "MAPBAKE_ORPHAN_PROVINCE",
            DiagCode::UnknownLinkProvince => "MAPBAKE_UNKNOWN_LINK_PROVINCE",
            DiagCode::SelfLink => "MAPBAKE_SELF_LINK",
            DiagCode::DuplicateLink => "MAPBAKE_DUPLICATE_LINK",
            DiagCode::InvalidLinkDistance => "MAPBAKE_INVALID_LINK_DISTANCE",
            DiagCode::BlockedNotAdjacent => "MAPBAKE_BLOCKED_NOT_ADJACENT",
            DiagCode::BorderTopology => "MAPBAKE_BORDER_TOPOLOGY",
            DiagCode::MultiComponent => "MAPBAKE_MULTI_COMPONENT",
            DiagCode::CenterOutsideProvince => "MAPBAKE_CENTER_OUTSIDE_PROVINCE",
            DiagCode::GeographyKey => "MAPBAKE_GEOGRAPHY_KEY",
            DiagCode::UnknownRegionParent => "MAPBAKE_UNKNOWN_REGION_PARENT",
            DiagCode::RegionCycle => "MAPBAKE_REGION_CYCLE",
            DiagCode::RegionTooDeep => "MAPBAKE_REGION_TOO_DEEP",
            DiagCode::ProvinceWithoutRegion => "MAPBAKE_PROVINCE_WITHOUT_REGION",
            DiagCode::RegionNotLeaf => "MAPBAKE_REGION_NOT_LEAF",
            DiagCode::UnknownGeographyRef => "MAPBAKE_UNKNOWN_GEOGRAPHY_REF",
            DiagCode::DuplicateAssignment => "MAPBAKE_DUPLICATE_ASSIGNMENT",
            DiagCode::EdgeNotLinked => "MAPBAKE_EDGE_NOT_LINKED",
            DiagCode::EmptyFeature => "MAPBAKE_EMPTY_FEATURE",
            DiagCode::InvalidAttrs => "MAPBAKE_INVALID_ATTRS",
            DiagCode::InvalidGeoref => "MAPBAKE_INVALID_GEOREF",
        }
    }
}

impl Serialize for DiagCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// One finding of the baker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// Error or warning.
    pub severity: Severity,
    /// Stable code.
    pub code: DiagCode,
    /// Human-readable description.
    pub message: String,
}

impl Diagnostic {
    /// An error.
    pub fn error(code: DiagCode, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            code,
            message: message.into(),
        }
    }

    /// A warning.
    pub fn warning(code: DiagCode, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Warning,
            code,
            message: message.into(),
        }
    }
}

/// Numbers describing a baked map.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BakeStats {
    /// Raster width in pixels.
    pub width: u32,
    /// Raster height in pixels.
    pub height: u32,
    /// Number of provinces.
    pub provinces: u32,
    /// Land provinces.
    pub land: u32,
    /// Water provinces.
    pub water: u32,
    /// Impassable provinces.
    pub impassable: u32,
    /// Undirected graph links, borders and overrides together.
    pub links: u32,
    /// Links that are a shared pixel border.
    pub border_links: u32,
    /// Links added or changed by overrides (strait, canal, blocked).
    pub override_links: u32,
    /// Border polylines.
    pub polylines: u32,
    /// Border polyline points.
    pub polyline_points: u32,
    /// Pixel edges between different provinces.
    pub unit_edges: u64,
    /// Regions in the region tree.
    pub regions: u32,
    /// Terrain types.
    pub terrains: u32,
    /// Edge kinds.
    pub edge_kinds: u32,
    /// Links that carry an edge kind.
    pub typed_edges: u32,
    /// Geographic features.
    pub features: u32,
    /// Hash of the map source.
    pub source_hash: u64,
    /// Artifact size in bytes.
    pub artifact_bytes: u64,
}

/// Everything the baker found out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BakeReport {
    /// Errors first, then warnings, each group in discovery order.
    pub diagnostics: Vec<Diagnostic>,
    /// Statistics; present only when an artifact was produced.
    pub stats: Option<BakeStats>,
}

impl BakeReport {
    /// Number of errors.
    pub fn error_count(&self) -> usize {
        self.count(Severity::Error)
    }

    /// Number of warnings.
    pub fn warning_count(&self) -> usize {
        self.count(Severity::Warning)
    }

    /// `true` when at least one diagnostic carries `code`.
    pub fn has_code(&self, code: DiagCode) -> bool {
        self.diagnostics.iter().any(|d| d.code == code)
    }

    fn count(&self, severity: Severity) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == severity)
            .count()
    }
}

impl fmt::Display for BakeReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for d in &self.diagnostics {
            let level = match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            writeln!(f, "{level}[{}]: {}", d.code.as_str(), d.message)?;
        }
        if let Some(s) = &self.stats {
            writeln!(
                f,
                "baked {}x{} map: {} provinces ({} land, {} water, {} impassable), {} links ({} borders, {} overrides), {} border polylines",
                s.width,
                s.height,
                s.provinces,
                s.land,
                s.water,
                s.impassable,
                s.links,
                s.border_links,
                s.override_links,
                s.polylines
            )?;
            writeln!(
                f,
                "geography: {} regions, {} terrains, {} edge kinds ({} typed links), {} features",
                s.regions, s.terrains, s.edge_kinds, s.typed_edges, s.features
            )?;
        }
        write!(
            f,
            "{} error(s), {} warning(s)",
            self.error_count(),
            self.warning_count()
        )
    }
}
