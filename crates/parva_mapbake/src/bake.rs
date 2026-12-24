//! The baking pipeline: map source in, baked artifact and report out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use parva_det::{ByteSink, CanonWriter, Fx, StableHasher};
use parva_map::{
    BakedMap, Borders, EdgeFlags, FormatError, IdRaster, Link, MapGraph, MapPos, MapSize, Province,
    ProvinceId, ProvinceKind,
};

use crate::borders::{extract, pair_edge_counts};
use crate::geography;
use crate::report::{BakeReport, BakeStats, DiagCode, Diagnostic, Severity};
use crate::source::{
    FeatureKindDef, GeographyDef, KindDef, LinkKind, MapSource, RasterMode, RecordDef, SourceError,
};
use crate::validate;

/// A successful bake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BakeOutput {
    /// The artifact bytes, readable with [`BakedMap::decode`].
    pub artifact: Vec<u8>,
    /// Statistics and warnings.
    pub report: BakeReport,
}

/// Why a bake produced no artifact.
#[derive(Debug, thiserror::Error)]
pub enum BakeError {
    /// The source files could not be read.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// The source was read but violates the contract; no artifact was produced.
    #[error("map source rejected with {} error(s)", .0.error_count())]
    Rejected(BakeReport),
    /// The baked parts did not form a valid artifact (a baker bug).
    #[error("baked artifact is invalid: {0}")]
    Artifact(#[from] FormatError),
}

/// Bakes a source directory.
pub fn bake_dir(dir: &Path) -> Result<BakeOutput, BakeError> {
    bake(&MapSource::load_dir(dir)?)
}

struct HashSink(StableHasher);

impl ByteSink for HashSink {
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.0.write(bytes);
    }
}

fn write_opt<S: ByteSink>(writer: &mut CanonWriter<S>, value: Option<&str>) {
    match value {
        Some(text) => writer.write_bool(true).write_str(text),
        None => writer.write_bool(false),
    };
}

fn write_records<S: ByteSink>(writer: &mut CanonWriter<S>, records: &[RecordDef]) {
    let mut sorted: Vec<&RecordDef> = records.iter().collect();
    sorted.sort_by(|a, b| a.key.cmp(&b.key));
    writer.write_len(sorted.len());
    for record in sorted {
        writer.write_str(&record.key).write_len(record.attrs.len());
        for (name, &value) in &record.attrs {
            writer.write_str(name).write_i64(value);
        }
    }
}

/// Writes the geography of a source in a canonical order. Only called for a source that
/// declares geography, so every source without it keeps the hash it always had.
fn write_geography<S: ByteSink>(writer: &mut CanonWriter<S>, def: &GeographyDef) {
    writer.write_str("parva-map-geography-1");
    let mut regions: Vec<_> = def
        .regions
        .iter()
        .map(|r| (r.key.as_str(), r.parent.as_deref()))
        .collect();
    regions.sort();
    writer.write_len(regions.len());
    for (key, parent) in regions {
        writer.write_str(key);
        write_opt(writer, parent);
    }
    let mut provinces: Vec<_> = def
        .provinces
        .iter()
        .map(|p| {
            (
                p.province.as_str(),
                p.region.as_deref(),
                p.terrain.as_deref(),
            )
        })
        .collect();
    provinces.sort();
    writer.write_len(provinces.len());
    for (province, region, terrain) in provinces {
        writer.write_str(province);
        write_opt(writer, region);
        write_opt(writer, terrain);
    }
    write_records(writer, &def.terrains);
    write_records(writer, &def.edge_kinds);
    let pair = |a: &'_ String, b: &'_ String| {
        if a <= b {
            (a.clone(), b.clone())
        } else {
            (b.clone(), a.clone())
        }
    };
    let mut edges: Vec<_> = def
        .edges
        .iter()
        .map(|e| {
            let (a, b) = pair(&e.a, &e.b);
            (a, b, e.kind.clone())
        })
        .collect();
    edges.sort();
    writer.write_len(edges.len());
    for (a, b, kind) in edges {
        writer.write_str(&a).write_str(&b).write_str(&kind);
    }
    let mut features: Vec<_> = def.features.iter().collect();
    features.sort_by(|a, b| a.key.cmp(&b.key));
    writer.write_len(features.len());
    for feature in features {
        writer.write_str(&feature.key).write_u8(match feature.kind {
            FeatureKindDef::River => 0,
            FeatureKindDef::Strait => 1,
            FeatureKindDef::Pass => 2,
        });
        let mut members: Vec<&String> = feature.provinces.iter().collect();
        members.sort();
        writer.write_len(members.len());
        for key in members {
            writer.write_str(key);
        }
        let mut edges: Vec<_> = feature.edges.iter().map(|[a, b]| pair(a, b)).collect();
        edges.sort();
        writer.write_len(edges.len());
        for (a, b) in edges {
            writer.write_str(&a).write_str(&b);
        }
    }
    match &def.georef {
        Some(georef) => {
            writer.write_bool(true);
            for value in georef
                .origin_microdeg
                .into_iter()
                .chain(georef.microdeg_per_px)
            {
                writer.write_i64(value);
            }
            writer.write_str(&georef.projection);
        }
        None => {
            writer.write_bool(false);
        }
    }
}

/// Canonical hash of a (validated) source; independent of definition and override order.
pub fn source_hash(source: &MapSource) -> u64 {
    let mut writer = CanonWriter::new(HashSink(StableHasher::new()));
    let raster = &source.raster;
    writer
        .write_str("parva-map-source-1")
        .write_u32(raster.width)
        .write_u32(raster.height)
        .write_u8(match raster.mode {
            RasterMode::Gray => 0,
            RasterMode::Rgb => 1,
        });
    for &value in &raster.values {
        writer.write_u32(value);
    }
    let mut defs: Vec<_> = source.definitions.provinces.iter().collect();
    defs.sort_by_key(|def| def.id);
    writer.write_len(defs.len());
    for def in defs {
        writer
            .write_u32(def.id)
            .write_str(&def.key)
            .write_u8(match def.kind {
                KindDef::Land => 0,
                KindDef::Water => 1,
                KindDef::Impassable => 2,
            });
        let color = def.color.map(|c| c.map(i32::from));
        for optional in [color.map(|c| c.to_vec()), def.center.map(|c| c.to_vec())] {
            match optional {
                Some(values) => {
                    writer.write_bool(true);
                    for value in values {
                        writer.write_i32(value);
                    }
                }
                None => {
                    writer.write_bool(false);
                }
            }
        }
    }
    let mut links: Vec<_> = source
        .overrides
        .links
        .iter()
        .map(|link| {
            let (a, b) = if link.a <= link.b {
                (&link.a, &link.b)
            } else {
                (&link.b, &link.a)
            };
            (a.as_str(), b.as_str(), link.kind, link.distance)
        })
        .collect();
    links.sort();
    writer.write_len(links.len());
    for (a, b, kind, distance) in links {
        writer
            .write_str(a)
            .write_str(b)
            .write_u8(kind as u8)
            .write_u32(distance.unwrap_or(0))
            .write_bool(distance.is_some());
    }
    if !source.geography.is_empty() {
        write_geography(&mut writer, &source.geography);
    }
    writer.into_inner().0.finish()
}

fn reject(diagnostics: Vec<Diagnostic>) -> BakeError {
    let mut diagnostics = diagnostics;
    diagnostics.sort_by_key(|d| d.severity);
    BakeError::Rejected(BakeReport {
        diagnostics,
        stats: None,
    })
}

fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(|d| d.severity == Severity::Error)
}

fn div_round(sum: i64, count: i64) -> i64 {
    (2 * sum + count).div_euclid(2 * count)
}

fn kind_flags(a: ProvinceKind, b: ProvinceKind) -> EdgeFlags {
    match (a, b) {
        (ProvinceKind::Land, ProvinceKind::Land) => EdgeFlags::LAND,
        (ProvinceKind::Water, ProvinceKind::Water) => EdgeFlags::SEA,
        (ProvinceKind::Land, ProvinceKind::Water) | (ProvinceKind::Water, ProvinceKind::Land) => {
            EdgeFlags::COAST
        }
        _ => EdgeFlags::NONE,
    }
}

#[derive(Clone, Copy)]
struct PixelStats {
    count: u32,
    first: (u32, u32),
    sum_dx: i64,
    sum_y: i64,
    min_dx: i64,
    max_dx: i64,
    min_y: u32,
    max_y: u32,
}

/// Bakes a source. Pure and deterministic: equal sources give equal artifact bytes.
pub fn bake(source: &MapSource) -> Result<BakeOutput, BakeError> {
    let raster = &source.raster;
    let mut diags = validate::raster_size(raster.width, raster.height);
    let Some(size) = MapSize::new(raster.width, raster.height).filter(|_| raster.width >= 3) else {
        return Err(reject(diags));
    };
    if raster.values.len() as u64 != size.pixel_count() {
        return Err(reject(vec![Diagnostic::error(
            DiagCode::RasterSize,
            "raster pixel count does not match its dimensions",
        )]));
    }

    diags.extend(validate::definitions(
        &source.definitions,
        raster.mode,
        Some(size),
    ));

    // Id lookup: first definition wins (duplicates were reported above).
    let mut by_id: BTreeMap<u32, usize> = BTreeMap::new();
    let mut by_color: BTreeMap<u32, u16> = BTreeMap::new();
    let mut by_key: BTreeMap<&str, u16> = BTreeMap::new();
    for (index, def) in source.definitions.provinces.iter().enumerate() {
        let Ok(id) = u16::try_from(def.id) else {
            continue;
        };
        if id == 0 {
            continue;
        }
        by_id.entry(def.id).or_insert(index);
        by_key.entry(def.key.as_str()).or_insert(id);
        if let Some([r, g, b]) = def.color {
            by_color
                .entry((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b))
                .or_insert(id);
        }
    }

    // Resolve the raster to province ids.
    let mut ids: Vec<u16> = Vec::with_capacity(raster.values.len());
    let mut undefined: BTreeMap<u32, (u64, (u32, u32))> = BTreeMap::new();
    for (index, &value) in raster.values.iter().enumerate() {
        let resolved = match raster.mode {
            RasterMode::Gray => by_id
                .contains_key(&value)
                .then(|| u16::try_from(value).ok())
                .flatten(),
            RasterMode::Rgb => by_color.get(&value).copied(),
        };
        match resolved {
            Some(id) => ids.push(id),
            None => {
                ids.push(0);
                let at = (
                    (index as u64 % u64::from(size.width)) as u32,
                    (index as u64 / u64::from(size.width)) as u32,
                );
                let entry = undefined.entry(value).or_insert((0, at));
                entry.0 += 1;
            }
        }
    }
    let describe = |value: u32| match raster.mode {
        RasterMode::Gray => format!("id {value}"),
        RasterMode::Rgb => format!(
            "colour ({}, {}, {})",
            (value >> 16) & 0xff,
            (value >> 8) & 0xff,
            value & 0xff
        ),
    };
    validate::push_limited(
        &mut diags,
        DiagCode::UndefinedId,
        undefined
            .iter()
            .map(|(&value, &(count, (x, y)))| {
                format!(
                    "{} is not defined: {count} pixel(s), first at ({x}, {y})",
                    describe(value)
                )
            })
            .collect(),
        Diagnostic::error,
    );

    // Pixel statistics per province, in one pass.
    let mut slot_of = vec![u32::MAX; usize::from(u16::MAX) + 1];
    let mut order: Vec<usize> = by_id.values().copied().collect();
    order.sort_by_key(|&index| source.definitions.provinces[index].id);
    for (slot, &index) in order.iter().enumerate() {
        slot_of[source.definitions.provinces[index].id as usize] = slot as u32;
    }
    let mut stats: Vec<Option<PixelStats>> = vec![None; order.len()];
    for (index, &id) in ids.iter().enumerate() {
        let slot = slot_of[usize::from(id)];
        if id == 0 || slot == u32::MAX {
            continue;
        }
        let x = (index as u64 % u64::from(size.width)) as u32;
        let y = (index as u64 / u64::from(size.width)) as u32;
        let entry = stats[slot as usize].get_or_insert(PixelStats {
            count: 0,
            first: (x, y),
            sum_dx: 0,
            sum_y: 0,
            min_dx: i64::MAX,
            max_dx: i64::MIN,
            min_y: y,
            max_y: y,
        });
        let dx = size.shortest_dx(i64::from(entry.first.0), i64::from(x));
        entry.count += 1;
        entry.sum_dx += dx;
        entry.sum_y += i64::from(y);
        entry.min_dx = entry.min_dx.min(dx);
        entry.max_dx = entry.max_dx.max(dx);
        entry.min_y = entry.min_y.min(y);
        entry.max_y = entry.max_y.max(y);
    }
    let orphans: Vec<String> = order
        .iter()
        .zip(&stats)
        .filter(|(_, stat)| stat.is_none())
        .map(|(&index, _)| {
            let def = &source.definitions.provinces[index];
            format!(
                "province `{}` (id {}) has no pixel in the raster",
                def.key, def.id
            )
        })
        .collect();
    validate::push_limited(
        &mut diags,
        DiagCode::OrphanProvince,
        orphans,
        Diagnostic::error,
    );

    diags.extend(validate::overrides(&source.overrides, &by_key));
    diags.extend(validate::geography(&source.geography, &by_key));

    if has_errors(&diags) {
        return Err(reject(diags));
    }

    // From here on the raster only holds defined ids.
    let width = i64::from(size.width);
    let mut provinces: Vec<Province> = Vec::with_capacity(order.len());
    let mut stray_centres: Vec<String> = Vec::new();
    for (&index, stat) in order.iter().zip(&stats) {
        let def = &source.definitions.provinces[index];
        let stat = stat.expect("orphans were rejected above");
        let count = i64::from(stat.count);
        let x0 = i64::from(stat.first.0);
        let center = def.center.unwrap_or([
            (x0 + div_round(stat.sum_dx, count)).rem_euclid(width) as i32,
            div_round(stat.sum_y, count) as i32,
        ]);
        if def.center.is_some() {
            let at = ids[center[1] as usize * size.width as usize + center[0] as usize];
            if u32::from(at) != def.id {
                stray_centres.push(format!(
                    "province `{}` has its centre ({}, {}) on a pixel of province {at}",
                    def.key, center[0], center[1]
                ));
            }
        }
        provinces.push(Province {
            id: ProvinceId(def.id as u16),
            key: def.key.clone(),
            kind: def.kind.into(),
            center,
            aabb: [
                (x0 + stat.min_dx) as i32,
                stat.min_y as i32,
                (x0 + stat.max_dx) as i32,
                stat.max_y as i32,
            ],
            pixel_count: stat.count,
        });
    }

    validate::push_limited(
        &mut diags,
        DiagCode::CenterOutsideProvince,
        stray_centres,
        Diagnostic::warning,
    );

    // Borders and their topology check.
    let extracted = extract(&ids, size.width, size.height);
    let edge_counts = pair_edge_counts(&ids, size.width, size.height);
    diags.extend(validate::borders(&extracted, &edge_counts, size.width));
    let split: Vec<String> = validate::split_provinces(&ids, size.width, size.height)
        .into_iter()
        .map(|(id, regions)| {
            let at = provinces
                .binary_search_by_key(&id, |p| p.id.0)
                .expect("ids are defined");
            format!(
                "province `{}` (id {id}) consists of {regions} separate regions",
                provinces[at].key
            )
        })
        .collect();
    validate::push_limited(
        &mut diags,
        DiagCode::MultiComponent,
        split,
        Diagnostic::warning,
    );

    // Graph links: borders first, then overrides.
    struct Acc {
        distance: Fx,
        flags: EdgeFlags,
        border_length: u32,
    }
    let province_of = |id: u16| {
        &provinces[provinces
            .binary_search_by_key(&id, |p| p.id.0)
            .expect("known id")]
    };
    let center_distance = |a: u16, b: u16| {
        let at = |id: u16| {
            let [x, y] = province_of(id).center;
            MapPos::from_pixels(x, y)
        };
        at(a).distance(at(b), size).max(Fx::ONE)
    };
    let mut links: BTreeMap<(u16, u16), Acc> = BTreeMap::new();
    for (&(a, b), &count) in &edge_counts {
        links.insert(
            (a, b),
            Acc {
                distance: center_distance(a, b),
                flags: EdgeFlags::BORDER
                    .union(kind_flags(province_of(a).kind, province_of(b).kind)),
                border_length: u32::try_from(count).unwrap_or(u32::MAX),
            },
        );
    }
    let border_links = links.len();
    let mut override_links = 0usize;
    let mut sorted_overrides: Vec<_> = source.overrides.links.iter().collect();
    sorted_overrides.sort_by_key(|link| {
        let (a, b) = (by_key[link.a.as_str()], by_key[link.b.as_str()]);
        (link.kind, a.min(b), a.max(b))
    });
    for link in sorted_overrides {
        let (a, b) = (by_key[link.a.as_str()], by_key[link.b.as_str()]);
        let pair = (a.min(b), a.max(b));
        override_links += 1;
        match link.kind {
            LinkKind::Blocked => match links.get_mut(&pair) {
                Some(acc) => acc.flags = acc.flags.union(EdgeFlags::BLOCKED),
                None => diags.push(validate::blocked_target(&link.a, &link.b)),
            },
            LinkKind::Strait | LinkKind::Canal => {
                let marker = if link.kind == LinkKind::Strait {
                    EdgeFlags::STRAIT
                } else {
                    EdgeFlags::CANAL
                };
                let acc = links.entry(pair).or_insert_with(|| Acc {
                    distance: center_distance(pair.0, pair.1),
                    flags: kind_flags(province_of(pair.0).kind, province_of(pair.1).kind),
                    border_length: 0,
                });
                acc.flags = acc.flags.union(marker);
                if let Some(distance) = link.distance {
                    acc.distance = Fx::from_int(i64::from(distance));
                }
            }
        }
    }
    let link_pairs: BTreeSet<(u16, u16)> = links.keys().copied().collect();
    diags.extend(validate::geography_edges(
        &source.geography,
        &by_key,
        &link_pairs,
    ));
    if has_errors(&diags) {
        return Err(reject(diags));
    }

    let link_list: Vec<Link> = links
        .iter()
        .map(|(&(a, b), acc)| Link {
            a: ProvinceId(a),
            b: ProvinceId(b),
            distance: acc.distance,
            flags: acc.flags,
            border_length: acc.border_length,
        })
        .collect();
    let graph = MapGraph::from_links(provinces, &link_list).map_err(FormatError::from)?;
    let unit_edges = extracted.unit_edges;
    let borders = Borders::new(extracted.polylines, extracted.points).map_err(FormatError::from)?;
    let id_raster = IdRaster::new(size, ids).map_err(FormatError::from)?;
    let hash = source_hash(source);
    let geography = geography::build(&source.geography, graph.provinces(), &by_key);
    let map = BakedMap::with_geography(hash, graph, borders, id_raster, geography)?;
    let artifact = map.encode()?;
    if BakedMap::decode(&artifact)? != map {
        return Err(FormatError::Invalid("artifact does not round-trip".to_owned()).into());
    }

    let count_kind = |kind: ProvinceKind| {
        map.graph()
            .provinces()
            .iter()
            .filter(|p| p.kind == kind)
            .count() as u32
    };
    diags.sort_by_key(|d| d.severity);
    let report = BakeReport {
        diagnostics: diags,
        stats: Some(BakeStats {
            width: size.width,
            height: size.height,
            provinces: map.graph().province_count() as u32,
            land: count_kind(ProvinceKind::Land),
            water: count_kind(ProvinceKind::Water),
            impassable: count_kind(ProvinceKind::Impassable),
            links: map.graph().link_count() as u32,
            border_links: border_links as u32,
            override_links: override_links as u32,
            polylines: map.borders().polylines().len() as u32,
            polyline_points: map.borders().points().len() as u32,
            unit_edges,
            regions: map.geography().regions().len() as u32,
            terrains: map.geography().terrains().len() as u32,
            edge_kinds: map.geography().edge_kinds().len() as u32,
            typed_edges: map.geography().data().edge_kind_links.len() as u32,
            features: map.geography().features().len() as u32,
            source_hash: hash,
            artifact_bytes: artifact.len() as u64,
        }),
    };
    Ok(BakeOutput { artifact, report })
}
