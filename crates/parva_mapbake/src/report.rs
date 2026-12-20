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
        }
        write!(
            f,
            "{} error(s), {} warning(s)",
            self.error_count(),
            self.warning_count()
        )
    }
}
