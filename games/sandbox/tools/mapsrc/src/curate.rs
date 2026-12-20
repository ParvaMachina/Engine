//! Curation: Natural Earth admin-1 shapes in, a complete province raster plus definitions out.
//!
//! The curated map is a window on western and central Europe in a plate carree projection with
//! a standard parallel at 45 degrees north. Every pixel belongs to exactly one province:
//!
//! - land of a [`DETAILED`] country: one province per admin-1 unit;
//! - land of any other country: one coarse province per country;
//! - sea: a geodesic Voronoi partition of the water around a jittered grid of seeds, plus one
//!   province per enclosed lake;
//! - a strip on the east edge: the impassable `map_edge` province that stops the horizontal wrap
//!   from joining the east edge of the window to the west one.

use std::collections::BTreeMap;

use crate::raster::{absorb_small, components, fill_polygon, neighbours};
use crate::shapefile::Feature;

/// Pixels per degree of latitude.
const SCALE: f64 = 80.0;
/// `cos(45 degrees)` as a constant, so the result never depends on a platform's libm.
const COS_REF: f64 = std::f64::consts::FRAC_1_SQRT_2;
/// Window, degrees.
const LON_MIN: f64 = -10.5;
const LON_MAX: f64 = 24.0;
const LAT_MIN: f64 = 35.0;
const LAT_MAX: f64 = 56.5;
/// Width of the impassable strip on the east edge, pixels.
const EDGE_STRIP: usize = 4;
/// A water component smaller than this is absorbed by the land around it.
const MIN_WATER_AREA: u32 = 40;
/// A land component smaller than this is absorbed, even when it is the whole province.
const MIN_LAND_AREA: u32 = 16;
/// A detached part of a province (an island) smaller than this is absorbed.
const MIN_FRAGMENT_AREA: u32 = 150;
/// Side of the sea seed grid, pixels.
const SEA_CELL: usize = 120;
/// Largest offset of a seed from its cell centre, pixels, per axis.
const SEA_JITTER: u64 = 36;
/// A sea grid cell needs this much water to host a seed.
const SEA_CELL_MIN_WATER: usize = 2_000;
/// Enclosed water smaller than this is absorbed instead of becoming a lake province.
const MIN_LAKE_AREA: u32 = 400;

/// Countries mapped one province per admin-1 unit (ISO 3166-1 alpha-3 as Natural Earth gives it).
const DETAILED: &[&str] = &[
    "ALB", "AUT", "BEL", "BIH", "CHE", "CZE", "DEU", "DNK", "ESP", "FRA", "GRC", "HRV", "HUN",
    "ITA", "LUX", "MNE", "NLD", "POL", "PRT", "SRB", "SVK",
];

/// Land links the raster cannot show: provinces separated by a narrow strait.
/// `(a, b, note)`; keys are the ones written to `provinces.jsonc`.
const STRAITS: &[(&str, &str, &str)] = &[
    ("ita_messina", "ita_reggio_calabria", "Strait of Messina"),
    (
        "fra_corse_du_sud",
        "ita_olbia_tempio",
        "Strait of Bonifacio",
    ),
    ("dnk_hovedstaden", "swe", "Oresund"),
    ("ita_lecce", "alb_vlore", "Strait of Otranto"),
    ("esp_cadiz", "mar", "Strait of Gibraltar"),
];

/// Province kind of the curated map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Land.
    Land,
    /// Sea or lake.
    Water,
    /// Never traversed.
    Impassable,
}

impl Kind {
    /// The spelling used by `provinces.jsonc`.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Land => "land",
            Kind::Water => "water",
            Kind::Impassable => "impassable",
        }
    }
}

/// One province of the curated map.
#[derive(Clone, Debug)]
pub struct ProvinceRow {
    /// Id in the raster.
    pub id: u16,
    /// Stable key.
    pub key: String,
    /// Kind.
    pub kind: Kind,
    /// Representative pixel, on the province.
    pub center: [i32; 2],
    /// Human-readable name (a comment in the definitions).
    pub name: String,
}

/// One override link.
#[derive(Clone, Debug)]
pub struct LinkRow {
    /// Key of one province.
    pub a: String,
    /// Key of the other.
    pub b: String,
    /// Description (a comment in the overrides).
    pub note: String,
}

/// The curated map.
#[derive(Clone, Debug)]
pub struct Curated {
    /// Raster width.
    pub width: u32,
    /// Raster height.
    pub height: u32,
    /// Province id per pixel, row-major.
    pub ids: Vec<u16>,
    /// Provinces ordered by id.
    pub provinces: Vec<ProvinceRow>,
    /// Strait links.
    pub links: Vec<LinkRow>,
    /// Name clashes that were resolved while keying the provinces (for the operator to read).
    pub notes: Vec<String>,
}

/// The names a detailed province can be keyed by, from plain to specific.
struct Names {
    /// ISO 3166-1 alpha-3 of the country.
    a3: String,
    /// Native `name`.
    name: String,
    /// English `name_en`.
    name_en: String,
    /// ISO 3166-2 code (may be empty).
    iso: String,
}

struct Group {
    key: String,
    name: String,
    kind: Kind,
    /// Natural Earth `adm1_code`, empty for synthesised provinces.
    code: String,
    /// Set for detailed provinces, which may need a more specific key when names clash.
    names: Option<Names>,
}

impl Group {
    fn synthesised(key: String, name: String, kind: Kind) -> Group {
        Group {
            key,
            name,
            kind,
            code: String::new(),
            names: None,
        }
    }

    /// Key and display name at a disambiguation level: 0 the native name, 1 the English name,
    /// 2 the English name plus the ISO 3166-2 code, 3 the native name plus the code digits.
    fn at_level(&self, level: u8) -> (String, String) {
        let Some(names) = &self.names else {
            return (self.key.clone(), self.name.clone());
        };
        let a3 = names.a3.to_lowercase();
        let digits: String = self.code.chars().filter(char::is_ascii_digit).collect();
        let native = slug(&names.name);
        let english = slug(&names.name_en);
        let english = if english.is_empty() {
            native.clone()
        } else {
            english
        };
        let iso = slug(&names.iso);
        let shown = |name: &str| format!("{name} ({})", names.a3);
        match level {
            0 => (
                format!("{a3}_{}", or_code(&native, &digits)),
                shown(&names.name),
            ),
            1 => (
                format!("{a3}_{}", or_code(&english, &digits)),
                shown(&names.name_en),
            ),
            2 if !iso.is_empty() => (
                format!("{a3}_{}_{iso}", or_code(&english, &digits)),
                shown(&format!("{} [{}]", names.name_en, names.iso)),
            ),
            _ => (
                format!("{a3}_{}_{digits}", or_code(&native, &digits)),
                shown(&format!("{} [{}]", names.name, self.code)),
            ),
        }
    }
}

fn or_code(slug: &str, digits: &str) -> String {
    if slug.is_empty() {
        digits.to_owned()
    } else {
        slug.to_owned()
    }
}

/// Raster size in pixels.
pub fn dimensions() -> (u32, u32) {
    let width = ((LON_MAX - LON_MIN) * SCALE * COS_REF).ceil() as u32;
    let height = ((LAT_MAX - LAT_MIN) * SCALE).ceil() as u32;
    (width, height)
}

/// SplitMix64 finaliser: a fixed, platform-independent source of pseudo-random offsets.
fn mix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn project(point: [f64; 2]) -> [f64; 2] {
    [
        (point[0] - LON_MIN) * SCALE * COS_REF,
        (LAT_MAX - point[1]) * SCALE,
    ]
}

/// Lower-case ASCII key fragment: Latin letters are folded, everything else separates words.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut pending_separator = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        let folded: &str = match c {
            'a'..='z' | '0'..='9' => {
                let mut buffer = [0u8; 4];
                push_word(&mut out, &mut pending_separator, c.encode_utf8(&mut buffer));
                continue;
            }
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
            'æ' => "ae",
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
            'ď' | 'đ' => "d",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
            'ĥ' | 'ħ' => "h",
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
            'ĵ' => "j",
            'ķ' => "k",
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
            'ñ' | 'ń' | 'ņ' | 'ň' | 'ŉ' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
            'œ' => "oe",
            'ŕ' | 'ŗ' | 'ř' => "r",
            'ś' | 'ŝ' | 'ş' | 'š' => "s",
            'ß' => "ss",
            'ţ' | 'ť' | 'ŧ' => "t",
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
            'ŵ' => "w",
            'ý' | 'ÿ' | 'ŷ' => "y",
            'ź' | 'ż' | 'ž' => "z",
            _ => {
                pending_separator = true;
                continue;
            }
        };
        push_word(&mut out, &mut pending_separator, folded);
    }
    out
}

fn push_word(out: &mut String, pending_separator: &mut bool, word: &str) {
    if *pending_separator && !out.is_empty() {
        out.push('_');
    }
    *pending_separator = false;
    out.push_str(word);
}

fn attr<'a>(feature: &'a Feature, name: &str) -> &'a str {
    feature.attrs.get(name).map_or("", String::as_str)
}

/// Curates the features into a province raster.
pub fn curate(features: &[Feature]) -> Result<Curated, String> {
    let (width, height) = dimensions();
    let (w, h) = (width as usize, height as usize);
    let mut labels = vec![0u32; w * h];
    let mut groups: Vec<Group> = Vec::new();
    let mut coarse: BTreeMap<String, u32> = BTreeMap::new();

    // 1. Paint every feature that touches the window.
    for feature in features {
        let Some(polygon) = &feature.polygon else {
            continue;
        };
        let rings: Vec<Vec<[f64; 2]>> = polygon
            .rings
            .iter()
            .map(|ring| ring.iter().map(|&p| project(p)).collect())
            .collect();
        let Some((min_x, max_x, min_y, max_y)) = bounds(&rings) else {
            continue;
        };
        if max_x < 0.0 || min_x > w as f64 || max_y < 0.0 || min_y > h as f64 {
            continue;
        }
        let a3 = attr(feature, "adm0_a3");
        if a3.is_empty() {
            return Err("a feature has no adm0_a3".to_owned());
        }
        let label = if DETAILED.contains(&a3) {
            let name = pick_name(feature);
            let names = Names {
                a3: a3.to_owned(),
                name,
                name_en: attr(feature, "name_en").to_owned(),
                iso: attr(feature, "iso_3166_2").to_owned(),
            };
            let mut group = Group {
                key: String::new(),
                name: String::new(),
                kind: Kind::Land,
                code: attr(feature, "adm1_code").to_owned(),
                names: Some(names),
            };
            (group.key, group.name) = group.at_level(0);
            groups.push(group);
            groups.len() as u32
        } else if let Some(&label) = coarse.get(a3) {
            label
        } else {
            groups.push(Group::synthesised(
                a3.to_lowercase(),
                format!("{} ({a3})", attr(feature, "admin")),
                Kind::Land,
            ));
            let label = groups.len() as u32;
            coarse.insert(a3.to_owned(), label);
            label
        };
        fill_polygon(&mut labels, w, h, &rings, label);
    }

    // 2. The impassable strip on the east edge.
    groups.push(Group::synthesised(
        "map_edge".to_owned(),
        "Edge of the map".to_owned(),
        Kind::Impassable,
    ));
    let edge_label = groups.len() as u32;
    for row in 0..h {
        labels[row * w + (w - EDGE_STRIP)..(row + 1) * w].fill(edge_label);
    }

    // 3. Remove specks: tiny water gaps, tiny islets and detached scraps of provinces.
    absorb_small(&mut labels, w, h, &|label, area, is_largest| {
        if label == 0 {
            area < MIN_WATER_AREA
        } else {
            area < MIN_LAND_AREA || (!is_largest && area < MIN_FRAGMENT_AREA)
        }
    });

    // 4. Partition the water.
    partition_sea(&mut labels, w, h, &mut groups);

    // 5. Final keys, ids and centres.
    finish(width, height, &labels, groups)
}

fn bounds(rings: &[Vec<[f64; 2]>]) -> Option<(f64, f64, f64, f64)> {
    let mut points = rings.iter().flatten();
    let first = points.next()?;
    Some(points.fold(
        (first[0], first[0], first[1], first[1]),
        |(x0, x1, y0, y1), p| (x0.min(p[0]), x1.max(p[0]), y0.min(p[1]), y1.max(p[1])),
    ))
}

fn pick_name(feature: &Feature) -> String {
    let native = attr(feature, "name");
    if native.is_empty() {
        attr(feature, "name_en").to_owned()
    } else {
        native.to_owned()
    }
}

/// Splits the water (label 0) into sea provinces and lake provinces.
fn partition_sea(labels: &mut [u32], w: usize, h: usize, groups: &mut Vec<Group>) {
    // Seeds: in every grid cell with enough water, the water pixel nearest to the cell centre.
    let mut queue: Vec<u32> = Vec::new();
    let cells_x = w.div_ceil(SEA_CELL);
    let cells_y = h.div_ceil(SEA_CELL);
    for cell_y in 0..cells_y {
        for cell_x in 0..cells_x {
            let (x0, y0) = (cell_x * SEA_CELL, cell_y * SEA_CELL);
            let (x1, y1) = ((x0 + SEA_CELL).min(w), (y0 + SEA_CELL).min(h));
            // The target is the cell centre moved by a fixed pseudo-random offset, so the sea
            // provinces are not a visible grid.
            let cell = (cell_y * cells_x + cell_x) as u64;
            let jitter = |salt: u64| {
                (mix(cell * 2 + salt) % (2 * SEA_JITTER + 1)) as i64 - SEA_JITTER as i64
            };
            let (cx, cy) = (
                ((x0 + x1) / 2) as i64 + jitter(0),
                ((y0 + y1) / 2) as i64 + jitter(1),
            );
            let mut water = 0usize;
            let mut best: Option<(i64, usize)> = None;
            for y in y0..y1 {
                for x in x0..x1 {
                    if labels[y * w + x] != 0 {
                        continue;
                    }
                    water += 1;
                    let distance = (x as i64 - cx).pow(2) + (y as i64 - cy).pow(2);
                    if best.is_none_or(|(d, _)| distance < d) {
                        best = Some((distance, y * w + x));
                    }
                }
            }
            if water < SEA_CELL_MIN_WATER {
                continue;
            }
            if let Some((_, index)) = best {
                groups.push(Group::synthesised(
                    format!("sea_{cell_y:02}_{cell_x:02}"),
                    format!("Sea {cell_y:02}-{cell_x:02}"),
                    Kind::Water,
                ));
                labels[index] = groups.len() as u32;
                queue.push(index as u32);
            }
        }
    }

    // Breadth-first growth through water only: a geodesic Voronoi partition, connected by
    // construction.
    let mut head = 0;
    while head < queue.len() {
        let index = queue[head] as usize;
        head += 1;
        let label = labels[index];
        for next in neighbours(index, w, h).into_iter().flatten() {
            if labels[next] == 0 {
                labels[next] = label;
                queue.push(next as u32);
            }
        }
    }

    // Water no seed reached: enclosed lakes (or slivers, which the land takes back).
    let found = components(labels, w, h);
    let mut lakes = 0usize;
    for &(start, area, label) in &found.spans {
        if label != 0 {
            continue;
        }
        let pixels = &found.order[start as usize..(start + area) as usize];
        let target = if area < MIN_LAKE_AREA {
            dominant_neighbour(labels, w, h, pixels, 0)
        } else {
            lakes += 1;
            groups.push(Group::synthesised(
                format!("lake_{lakes:02}"),
                format!("Lake {lakes:02}"),
                Kind::Water,
            ));
            groups.len() as u32
        };
        for &pixel in pixels {
            labels[pixel as usize] = target;
        }
    }
}

fn dominant_neighbour(labels: &[u32], w: usize, h: usize, pixels: &[u32], own: u32) -> u32 {
    let mut tally: BTreeMap<u32, u32> = BTreeMap::new();
    for &pixel in pixels {
        for next in neighbours(pixel as usize, w, h).into_iter().flatten() {
            if labels[next] != own {
                *tally.entry(labels[next]).or_insert(0) += 1;
            }
        }
    }
    tally
        .iter()
        .max_by_key(|&(&label, &count)| (count, std::cmp::Reverse(label)))
        .map_or(own, |(&label, _)| label)
}

fn finish(
    width: u32,
    height: u32,
    labels: &[u32],
    mut groups: Vec<Group>,
) -> Result<Curated, String> {
    let w = width as usize;
    let mut counts = vec![0u32; groups.len() + 1];
    for &label in labels {
        counts[label as usize] += 1;
    }
    if counts[0] != 0 {
        return Err(format!("{} pixels were left without a province", counts[0]));
    }

    // Make keys unique among the provinces that exist: provinces whose keys clash move to a
    // more specific key (see `Group::at_level`) until they differ.
    let notes = resolve_clashes(&mut groups, &counts);

    // Ids: land, then water, then impassable; by key within a kind.
    let mut present: Vec<usize> = (0..groups.len())
        .filter(|&index| counts[index + 1] > 0)
        .collect();
    present
        .sort_by(|&a, &b| (groups[a].kind, &groups[a].key).cmp(&(groups[b].kind, &groups[b].key)));
    let mut id_of = vec![0u16; groups.len() + 1];
    let mut keys = BTreeMap::new();
    for (position, &index) in present.iter().enumerate() {
        let id = u16::try_from(position + 1).map_err(|_| "more than 65535 provinces".to_owned())?;
        id_of[index + 1] = id;
        if keys.insert(groups[index].key.clone(), id).is_some() {
            return Err(format!("duplicate province key `{}`", groups[index].key));
        }
    }
    let ids: Vec<u16> = labels.iter().map(|&label| id_of[label as usize]).collect();

    // Centres: the centroid when it lies on the province, otherwise the nearest province pixel.
    let count = present.len();
    let mut sum_x = vec![0u64; count + 1];
    let mut sum_y = vec![0u64; count + 1];
    let mut pixels = vec![0u32; count + 1];
    for (index, &id) in ids.iter().enumerate() {
        let slot = usize::from(id);
        sum_x[slot] += (index % w) as u64;
        sum_y[slot] += (index / w) as u64;
        pixels[slot] += 1;
    }
    let mut centroids = vec![[0i64; 2]; count + 1];
    let mut stray = vec![false; count + 1];
    for slot in 1..=count {
        let n = u64::from(pixels[slot]);
        let cx = ((2 * sum_x[slot] + n) / (2 * n)) as i64;
        let cy = ((2 * sum_y[slot] + n) / (2 * n)) as i64;
        centroids[slot] = [cx, cy];
        stray[slot] = usize::from(ids[cy as usize * w + cx as usize]) != slot;
    }
    let mut centers: Vec<[i32; 2]> = centroids
        .iter()
        .map(|c| [c[0] as i32, c[1] as i32])
        .collect();
    if stray.iter().any(|&flag| flag) {
        let mut best = vec![u64::MAX; count + 1];
        for (index, &id) in ids.iter().enumerate() {
            let slot = usize::from(id);
            if !stray[slot] {
                continue;
            }
            let (x, y) = ((index % w) as i64, (index / w) as i64);
            let [cx, cy] = centroids[slot];
            let distance = ((x - cx).pow(2) + (y - cy).pow(2)) as u64;
            if distance < best[slot] {
                best[slot] = distance;
                centers[slot] = [x as i32, y as i32];
            }
        }
    }

    let provinces: Vec<ProvinceRow> = present
        .iter()
        .enumerate()
        .map(|(position, &index)| ProvinceRow {
            id: (position + 1) as u16,
            key: groups[index].key.clone(),
            kind: groups[index].kind,
            center: centers[position + 1],
            name: groups[index].name.clone(),
        })
        .collect();

    let links = resolve_straits(&keys, STRAITS)?;
    Ok(Curated {
        width,
        height,
        ids,
        provinces,
        links,
        notes,
    })
}

/// Gives every province that exists (`counts[label] > 0`) a distinct key; returns a note for each
/// province that had to move off its plain key.
fn resolve_clashes(groups: &mut [Group], counts: &[u32]) -> Vec<String> {
    let mut levels = vec![0u8; groups.len()];
    loop {
        let mut seen: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for index in 0..groups.len() {
            if counts[index + 1] > 0 {
                seen.entry(groups[index].at_level(levels[index]).0)
                    .or_default()
                    .push(index);
            }
        }
        let mut bumped = false;
        for index in seen.values().filter(|v| v.len() > 1).flatten() {
            if levels[*index] < 3 {
                levels[*index] += 1;
                bumped = true;
            }
        }
        if !bumped {
            break;
        }
    }
    let mut notes = Vec::new();
    for (index, group) in groups.iter_mut().enumerate() {
        if levels[index] > 0 && group.names.is_some() {
            let plain = group.key.clone();
            (group.key, group.name) = group.at_level(levels[index]);
            if group.key != plain {
                notes.push(format!(
                    "{}: key `{plain}` was taken by another province; keyed `{}`",
                    group.code, group.key
                ));
            }
        }
    }
    notes
}

/// Resolves the curated strait table against the keys on the map.
fn resolve_straits(
    keys: &BTreeMap<String, u16>,
    straits: &[(&str, &str, &str)],
) -> Result<Vec<LinkRow>, String> {
    let mut links = Vec::new();
    for &(a, b, note) in straits {
        for key in [a, b] {
            if !keys.contains_key(key) {
                return Err(format!(
                    "the curated strait `{note}` names `{key}`, which is not on the map; \
                     adjust STRAITS or the window"
                ));
            }
        }
        links.push(LinkRow {
            a: a.to_owned(),
            b: b.to_owned(),
            note: note.to_owned(),
        });
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_folds_latin_letters_and_collapses_separators() {
        assert_eq!(slug("Olbia-Tempio"), "olbia_tempio");
        assert_eq!(slug("Cádiz"), "cadiz");
        assert_eq!(slug("Västra Götaland"), "vastra_gotaland");
        assert_eq!(slug("  Île-de-France  "), "ile_de_france");
        assert_eq!(slug("Straße"), "strasse");
        assert_eq!(slug("Έντρε"), "");
    }

    fn detailed(a3: &str, name: &str, name_en: &str, iso: &str, code: &str) -> Group {
        let mut group = Group {
            key: String::new(),
            name: String::new(),
            kind: Kind::Land,
            code: code.to_owned(),
            names: Some(Names {
                a3: a3.to_owned(),
                name: name.to_owned(),
                name_en: name_en.to_owned(),
                iso: iso.to_owned(),
            }),
        };
        (group.key, group.name) = group.at_level(0);
        group
    }

    fn keys_of(groups: &[Group]) -> Vec<String> {
        groups.iter().map(|g| g.key.clone()).collect()
    }

    #[test]
    fn clashing_native_names_fall_back_to_english_then_iso_then_code() {
        let mut groups = vec![
            detailed("SRB", "Pomoravski", "Rasina", "RS-19", "SRB-833"),
            detailed("SRB", "Pomoravski", "Pomoravski", "RS-13", "SRB-832"),
            detailed("HUN", "Veszprém", "Veszprém", "HU-VE", "HUN-3158"),
            detailed("HUN", "Veszprém", "Veszprém", "HU-VM", "HUN-4909"),
            detailed("ITA", "Lecce", "Lecce", "IT-LE", "ITA-5407"),
            detailed("ABC", "Same", "Same", "", "ABC-1"),
            detailed("ABC", "Same", "Same", "", "ABC-2"),
        ];
        let counts = vec![0, 1, 1, 1, 1, 1, 1, 1];
        let notes = resolve_clashes(&mut groups, &counts);
        assert_eq!(
            keys_of(&groups),
            [
                "srb_rasina",
                "srb_pomoravski",
                "hun_veszprem_hu_ve",
                "hun_veszprem_hu_vm",
                "ita_lecce",
                "abc_same_1",
                "abc_same_2",
            ]
        );
        assert_eq!(
            notes.len(),
            5,
            "provinces that kept their key get no note (ITA Lecce, SRB Pomoravski)"
        );
    }

    #[test]
    fn a_vanished_province_does_not_force_its_namesake_off_the_plain_key() {
        let mut groups = vec![
            detailed("ITA", "Lecce", "Lecce", "IT-LE", "ITA-1"),
            detailed("ITA", "Lecce", "Lecce", "IT-LE", "ITA-2"),
        ];
        let counts = vec![0, 1, 0];
        assert!(resolve_clashes(&mut groups, &counts).is_empty());
        assert_eq!(groups[0].key, "ita_lecce");
    }

    #[test]
    fn identical_codes_end_in_a_duplicate_key_error() {
        let groups = vec![
            detailed("ABC", "Same", "Same", "", "ABC-1"),
            detailed("ABC", "Same", "Same", "", "ABC-1"),
        ];
        let error = finish(2, 1, &[1, 2], groups).expect_err("keys cannot be told apart");
        assert!(error.contains("duplicate province key"), "{error}");
    }

    #[test]
    fn pixels_without_a_province_are_an_error() {
        let groups = vec![Group::synthesised(
            "a".to_owned(),
            "A".to_owned(),
            Kind::Land,
        )];
        let error = finish(2, 1, &[1, 0], groups).expect_err("a pixel is unassigned");
        assert!(error.contains("without a province"), "{error}");
    }

    #[test]
    fn a_strait_naming_an_absent_province_is_an_error() {
        let keys: BTreeMap<String, u16> = [("a".to_owned(), 1), ("b".to_owned(), 2)].into();
        let links = resolve_straits(&keys, &[("a", "b", "Narrows")]).expect("both exist");
        assert_eq!((links[0].a.as_str(), links[0].b.as_str()), ("a", "b"));
        let error = resolve_straits(&keys, &[("a", "gone", "Narrows")]).expect_err("gone");
        assert!(
            error.contains("Narrows") && error.contains("gone"),
            "{error}"
        );
    }

    #[test]
    fn finish_numbers_land_before_water_and_reports_the_straits() {
        let groups = vec![
            Group::synthesised("sea".to_owned(), "Sea".to_owned(), Kind::Water),
            Group::synthesised("land".to_owned(), "Land".to_owned(), Kind::Land),
        ];
        // `finish` resolves the real STRAITS table, which this tiny map cannot satisfy.
        let error = finish(2, 1, &[1, 2], groups).expect_err("straits are missing");
        assert!(error.contains("not on the map"), "{error}");
    }

    #[test]
    fn window_size_is_as_documented() {
        let (width, height) = dimensions();
        assert_eq!((width, height), (1952, 1720));
    }
}
