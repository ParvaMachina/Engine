//! The names on the map: countries from afar, provinces up close (ADR-013).
//!
//! [`MapLabels`] holds the texts and, for every country, the label axes of its territory
//! ([`parva_map::region_axes`], computed by the caller, off the frame loop). Each view is laid
//! out into a [`LabelFrame`] of glyphs on the screen, which
//! [`MapRenderer::set_labels`](crate::MapRenderer::set_labels) draws.
//!
//! A country name follows one gentle curve fitted to the axis of each of its large pieces, its
//! size and letter spacing chosen from the length of the curve and the room around it. It is set
//! straight instead when the piece is compact, when the curve does not stay inside it or bends
//! too sharply for the name, when a letter would read upside down, and when the script is a
//! joined one, which must not be pulled apart. A straight name stays on a level stretch of its
//! country's land, reaching a little over water and never onto another's land. Where two names
//! would meet, the larger piece keeps its own.
//!
//! All of it is presentation: floats are fine and nothing here reaches the simulation.

use std::collections::BTreeMap;

use parva_gfx::Color;
use parva_map::{BakedMap, ProvinceId, ProvinceKind, RegionAxis};
use parva_text::{GlyphPose, GlyphRun, TextStyle, TextSystem};

use crate::camera::{Camera, Viewport};
use crate::labels::{LabelFrame, LabelLayer, LabelStyle, ShownLabel};

/// Logical size names are shaped at once; every other size is a multiple of this shaping.
const SHAPING_SIZE: f32 = 64.0;
/// Smallest size a name is rasterised at; the other sizes are this times powers of `sqrt(2)`.
const SMALLEST_RASTER: f32 = 8.0;
/// Largest number of `sqrt(2)` steps (256 px).
const RASTER_STEPS: i32 = 10;
/// Samples along a fitted curve.
const SPINE_SAMPLES: usize = 64;
/// Axis ends with less room than this fraction of the largest are not fitted.
const TRIM: f64 = 0.35;
/// The ends of an axis must be farther apart than this many times its largest room (2.25
/// times its thickness) for the piece to have a direction.
const COMPACT: f64 = 4.5;
/// The shares of an axis, in twentieths, tried for a curve before the name is set straight.
const WINDOWS: [usize; 4] = [20, 17, 14, 11];
/// Largest turn between two neighbouring letters, radians.
const MAX_STEP_TURN: f32 = 0.3;
/// Largest turn over a whole name, radians.
const MAX_TOTAL_TURN: f32 = 1.75;
/// Largest lean of a letter from level, radians: a little past upright, which a name that
/// reads bottom up leans to. Past this a letter reads upside down.
const MAX_TILT: f32 = 1.8;
/// A straight name may go to the row of an axis point with at least this fraction of the largest
/// room, when that row is longer than the widest point's by more than `ROW_GAIN`.
const ROW_ROOM: f64 = 0.7;
const ROW_GAIN: f64 = 1.2;
/// The stretch of a straight name is clear this fraction of the room above and below its
/// middle too: about half the height of the largest letters the room allows.
const ROW_HALF: f64 = 0.3;
/// How much longer than its stretch a straight name at the smallest size may be.
const SLACK: f32 = 1.05;
/// A piece is named when it is at least this fraction (one over) of the largest one.
const PIECE_SHARE: u64 = 2;
/// How much smaller a name that meets another is tried next.
const SHRINK: f32 = 0.75;
/// The middle of a line of capitals lies this far above the baseline, in ems.
const MIDDLE: f32 = 0.36;

/// How country names look.
#[derive(Clone, Debug)]
pub struct CountryLabelStyle {
    /// Font family and weight; the size is chosen per country.
    pub text: TextStyle,
    /// Text colour.
    pub color: Color,
    /// Outline colour drawn under the text.
    pub halo: Color,
    /// Smallest size, logical pixels; a name that would have to be smaller is left out.
    pub min_size: f32,
    /// Largest size, logical pixels.
    pub max_size: f32,
}

impl Default for CountryLabelStyle {
    fn default() -> Self {
        Self {
            text: TextStyle::system_ui(12.0).bold(),
            color: Color::rgba(1.0, 1.0, 1.0, 0.95),
            halo: Color::rgba(0.0, 0.0, 0.0, 0.5),
            min_size: 10.0,
            max_size: 40.0,
        }
    }
}

/// How the names of a map look and when which are shown.
#[derive(Clone, Debug)]
pub struct MapLabelStyle {
    /// Province names (up close).
    pub province: LabelStyle,
    /// Country names (from afar).
    pub country: CountryLabelStyle,
    /// Province names replace country names once the side of a typical land province (the
    /// square root of the median area) is this many logical pixels on the screen.
    pub province_zoom: f32,
}

impl Default for MapLabelStyle {
    fn default() -> Self {
        Self {
            province: LabelStyle::default(),
            country: CountryLabelStyle::default(),
            province_zoom: 56.0,
        }
    }
}

/// Which names a view shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelLevel {
    /// The names of the countries.
    Country,
    /// The names of the provinces.
    Province,
}

/// The names of a map and the shapes they follow. See the [module documentation](self).
#[derive(Clone, Debug)]
pub struct MapLabels {
    style: MapLabelStyle,
    provinces: LabelLayer,
    /// Side of the median land province, map pixels.
    typical_side: f64,
    countries: BTreeMap<u32, Country>,
    revision: u64,
}

#[derive(Clone, Debug, Default)]
struct Country {
    name: String,
    /// The shaped name; shaped by the first view that needs it.
    shaped: Option<LabelName>,
    /// Largest area first.
    pieces: Vec<Piece>,
}

impl MapLabels {
    /// Province names are the province keys until [`MapLabels::set_province_text`] gives them
    /// others; there are no countries yet.
    pub fn new(map: &BakedMap, style: MapLabelStyle) -> Self {
        let mut areas: Vec<u32> = map
            .graph()
            .provinces()
            .iter()
            .filter(|province| province.kind == ProvinceKind::Land)
            .map(|province| province.pixel_count)
            .collect();
        areas.sort_unstable();
        let median = areas.get(areas.len() / 2).copied().unwrap_or(1);
        Self {
            provinces: LabelLayer::new(map, style.province.clone()),
            style,
            typical_side: f64::from(median.max(1)).sqrt(),
            countries: BTreeMap::new(),
            revision: 0,
        }
    }

    /// Names the country `key` (any number the caller tells its countries apart by).
    pub fn set_country_name(&mut self, key: u32, name: &str) {
        let country = self.countries.entry(key).or_default();
        if country.name != name {
            name.clone_into(&mut country.name);
            country.shaped = None;
            self.revision += 1;
        }
    }

    /// Gives the country `key` its territory: the provinces it holds and their label axes, as
    /// [`parva_map::region_axes`] returns them.
    pub fn set_country_territory(
        &mut self,
        map: &BakedMap,
        key: u32,
        provinces: &[ProvinceId],
        axes: &[RegionAxis],
    ) {
        // By raster id; 0 is under no province.
        let all = map.graph().provinces();
        let last = all.iter().map(|province| province.id.0).max().unwrap_or(0);
        let mut grounds = vec![Ground::Water; usize::from(last) + 1];
        for province in all {
            if province.kind != ProvinceKind::Water {
                grounds[usize::from(province.id.0)] = Ground::Foreign;
            }
        }
        for id in provinces {
            if let Some(ground) = grounds.get_mut(usize::from(id.0)) {
                *ground = Ground::Own;
            }
        }
        let raster = map.raster();
        let width = raster.size().width;
        let ground = |x: i64, y: i64| {
            let x = u32::try_from(x.rem_euclid(i64::from(width))).unwrap_or(0);
            u32::try_from(y)
                .ok()
                .and_then(|y| raster.id_at(x, y))
                .and_then(|id| grounds.get(usize::from(id)))
                .copied()
                .unwrap_or(Ground::Water)
        };
        let largest = axes.iter().map(|axis| u64::from(axis.area)).max();
        let pieces = axes
            .iter()
            .filter(|axis| Some(u64::from(axis.area) * PIECE_SHARE) >= largest)
            .filter_map(|axis| Piece::new(axis, width, &ground))
            .collect();
        self.countries.entry(key).or_default().pieces = pieces;
        self.revision += 1;
    }

    /// Forgets the country `key`.
    pub fn remove_country(&mut self, key: u32) {
        if self.countries.remove(&key).is_some() {
            self.revision += 1;
        }
    }

    /// Sets (or with `None` removes) the name of a province; returns whether it exists.
    pub fn set_province_text(
        &mut self,
        map: &BakedMap,
        id: ProvinceId,
        text: Option<String>,
    ) -> bool {
        self.revision += 1;
        self.provinces.set_text(map, id, text)
    }

    /// Changes whenever a text or a shape does: a [`LabelFrame`] made at another revision is
    /// out of date.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Which names this view shows.
    pub fn level(&self, camera: &Camera, dpi: f32) -> LabelLevel {
        let side = self.typical_side * camera.scale / f64::from(dpi);
        if side >= f64::from(self.style.province_zoom) {
            LabelLevel::Province
        } else {
            LabelLevel::Country
        }
    }

    /// The glyphs of this view. `dpi` is the display scale factor.
    pub fn layout(
        &mut self,
        map: &BakedMap,
        text: &mut TextSystem,
        camera: &Camera,
        viewport: Viewport,
        dpi: f32,
    ) -> LabelFrame {
        profiling::scope!("MapLabels::layout");
        let mut frame = LabelFrame::new(*camera, viewport);
        match self.level(camera, dpi) {
            LabelLevel::Province => self.layout_provinces(&mut frame, map, text, viewport, dpi),
            LabelLevel::Country => self.layout_countries(&mut frame, text, viewport, dpi),
        }
        frame
    }

    fn layout_provinces(
        &self,
        frame: &mut LabelFrame,
        map: &BakedMap,
        text: &mut TextSystem,
        viewport: Viewport,
        dpi: f32,
    ) {
        let camera = frame.camera();
        let style = &self.style.province;
        let halo = dpi.max(1.0);
        let offsets = [(-halo, 0.0), (halo, 0.0), (0.0, -halo), (0.0, halo)];
        for label in self.provinces.place(map, text, &camera, viewport, dpi) {
            let Some(content) = self.provinces.text_of(label.index) else {
                continue;
            };
            let shaped = text.shape(content, &style.text, None, dpi);
            for run in shaped.runs() {
                let face = frame.face(run, run.font_size);
                for glyph in &run.glyphs {
                    // Whole pixels, as sharp as text that is drawn in one piece.
                    let pose = GlyphPose {
                        origin: [(label.x + glyph.x).round(), (label.y + glyph.y).round()],
                        anchor: 0.0,
                        scale: 1.0,
                        angle: 0.0,
                    };
                    frame.glyph(face, glyph.id, pose, style.color);
                    frame.halo(face, glyph.id, pose, &offsets, style.halo);
                }
            }
            frame.shown(ShownLabel {
                text: content.to_owned(),
                level: LabelLevel::Province,
                curved: false,
                size: style.text.size * dpi,
                bounds: [
                    label.x,
                    label.y,
                    label.x + label.width,
                    label.y + label.height,
                ],
            });
        }
    }

    fn layout_countries(
        &mut self,
        frame: &mut LabelFrame,
        text: &mut TextSystem,
        viewport: Viewport,
        dpi: f32,
    ) {
        let camera = frame.camera();
        let style = &self.style.country;
        for country in self.countries.values_mut() {
            if country.shaped.is_none() && !country.name.is_empty() {
                country.shaped = Some(LabelName::shape(text, &country.name, &style.text));
            }
        }
        let mut candidates: Vec<(&Country, &Piece)> = self
            .countries
            .values()
            .flat_map(|country| country.pieces.iter().map(move |piece| (country, piece)))
            .collect();
        // Stable: equal areas keep the order of the country keys.
        candidates.sort_by_key(|(_, piece)| std::cmp::Reverse(piece.area));

        let sizes = Sizes {
            min: style.min_size * dpi,
            max: style.max_size * dpi,
        };
        let padding = self.style.province.padding * dpi;
        let map_w = camera.map_width();
        let mut taken: Vec<Circle> = Vec::new();
        for (country, piece) in candidates {
            let Some(name) = country.shaped.as_ref().filter(|n| !n.glyphs.is_empty()) else {
                continue;
            };
            for k in camera.visible_copies(viewport, (piece.bounds[0], piece.bounds[2])) {
                let view = View {
                    scale: camera.scale,
                    x: viewport.width / 2.0
                        + (f64::from(k) * map_w - camera.center_x) * camera.scale,
                    y: viewport.height / 2.0 - camera.center_y * camera.scale,
                };
                let Some((set, circles)) = fit_between(piece, name, view, sizes, &taken, padding)
                else {
                    continue;
                };
                let bounds = bounds_of(&circles);
                let outside = bounds[2] <= 0.0
                    || bounds[3] <= 0.0
                    || f64::from(bounds[0]) >= viewport.width
                    || f64::from(bounds[1]) >= viewport.height;
                if outside {
                    continue;
                }
                taken.extend(circles);
                set.push(frame, name, style, dpi);
                frame.shown(ShownLabel {
                    text: country.name.clone(),
                    level: LabelLevel::Country,
                    curved: set.curved,
                    size: set.size,
                    bounds,
                });
            }
        }
    }
}

/// The name of `piece` set so that it meets none of the circles `taken` by larger ones, tried
/// smaller down to the smallest size, with the circles it takes itself.
fn fit_between(
    piece: &Piece,
    name: &LabelName,
    view: View,
    sizes: Sizes,
    taken: &[Circle],
    padding: f32,
) -> Option<(Set, Vec<Circle>)> {
    let mut max = sizes.max;
    loop {
        let set = piece.set(name, view, Sizes { max, ..sizes })?;
        let circles: Vec<Circle> = set.circles(name).collect();
        if !circles
            .iter()
            .any(|a| taken.iter().any(|b| a.meets(b, padding)))
        {
            return Some((set, circles));
        }
        if set.size <= sizes.min {
            return None;
        }
        max = (set.size * SHRINK).max(sizes.min);
    }
}

// ---------------------------------------------------------------------------------------------
// A shaped name
// ---------------------------------------------------------------------------------------------

/// A name shaped once, in ems, ready to be set at any size along any curve.
#[derive(Clone, Debug, Default)]
struct LabelName {
    /// The fonts of the glyphs (their glyph lists are empty).
    faces: Vec<GlyphRun>,
    /// Left to right.
    glyphs: Vec<NameGlyph>,
    width: f32,
    /// Written in a script whose letters join, which is never pulled apart.
    joined: bool,
}

#[derive(Clone, Copy, Debug)]
struct NameGlyph {
    face: usize,
    id: u32,
    /// Pen position from the left edge of the name.
    x: f32,
    /// Below the baseline.
    y: f32,
    advance: f32,
}

impl LabelName {
    fn shape(text: &mut TextSystem, name: &str, style: &TextStyle) -> LabelName {
        let style = TextStyle {
            size: SHAPING_SIZE,
            ..style.clone()
        };
        let shaped = text.shape(name, &style, None, 1.0);
        let em = 1.0 / SHAPING_SIZE;
        let baseline = shaped.lines().first().map_or(0.0, |line| line.baseline);
        let mut faces = Vec::new();
        let mut glyphs = Vec::new();
        for run in shaped.runs() {
            for glyph in &run.glyphs {
                glyphs.push(NameGlyph {
                    face: faces.len(),
                    id: glyph.id,
                    x: glyph.x * em,
                    y: (glyph.y - baseline) * em,
                    advance: 0.0,
                });
            }
            faces.push(GlyphRun {
                font: run.font.clone(),
                font_size: run.font_size,
                coords: run.coords.clone(),
                glyphs: Vec::new(),
                color: None,
                link: None,
            });
        }
        glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
        let width = shaped.width() * em;
        for i in 0..glyphs.len() {
            let next = glyphs.get(i + 1).map_or(width, |glyph| glyph.x);
            glyphs[i].advance = (next - glyphs[i].x).max(0.0);
        }
        LabelName {
            faces,
            glyphs,
            width,
            joined: name.chars().any(is_joined),
        }
    }
}

/// Whether a character belongs to a script whose letters join: by a cursive stroke (Arabic,
/// Syriac, N'Ko, Mongolian, Adlam, Rohingya) or by a shared headline (Devanagari, Bengali,
/// Gurmukhi).
fn is_joined(c: char) -> bool {
    matches!(u32::from(c),
        0x0600..=0x074F
        | 0x0750..=0x077F
        | 0x07C0..=0x07FF
        | 0x0840..=0x085F
        | 0x08A0..=0x0A7F
        | 0x1800..=0x18AF
        | 0xA840..=0xA87F
        | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF
        | 0x10D00..=0x10D3F
        | 0x1E900..=0x1E95F)
}

// ---------------------------------------------------------------------------------------------
// The shape a name follows
// ---------------------------------------------------------------------------------------------

/// One named piece of a territory, in map pixels.
#[derive(Clone, Debug)]
struct Piece {
    area: u32,
    /// The curve along the piece; `None` for a compact one.
    spine: Option<Spine>,
    /// Where a straight name goes.
    row: Row,
    /// Roughly what the piece covers: `[left, top, right, bottom]`.
    bounds: [f64; 4],
}

/// What a pixel of the map is to the country being named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ground {
    /// Its own land.
    Own,
    /// Water, or nothing at all.
    Water,
    /// Land of another, or of nobody.
    Foreign,
}

/// A level stretch for a straight name, at the height of one of the axis points.
#[derive(Clone, Copy, Debug)]
struct Row {
    /// Where a name is centred when it fits to both sides.
    through: [f64; 2],
    /// The room at the axis point.
    room: f64,
    /// `[left, right]`.
    ends: [f64; 2],
}

impl Row {
    fn length(&self) -> f64 {
        self.ends[1] - self.ends[0]
    }
}

/// A curve as points with their distance along it.
#[derive(Clone, Debug)]
struct Spine {
    points: Vec<[f64; 2]>,
    along: Vec<f64>,
    /// The room most of the curve has on either side.
    room: f64,
}

impl Spine {
    fn length(&self) -> f64 {
        self.along.last().copied().unwrap_or(0.0)
    }

    /// The point and the direction at `distance` along the curve.
    fn at(&self, distance: f64) -> ([f64; 2], f32) {
        let last = self.points.len() - 1;
        let i = self
            .along
            .partition_point(|&along| along < distance)
            .clamp(1, last);
        let (a, b) = (self.points[i - 1], self.points[i]);
        let span = self.along[i] - self.along[i - 1];
        let t = if span > 0.0 {
            (distance - self.along[i - 1]) / span
        } else {
            0.0
        };
        let point = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        // The direction over the neighbouring samples too, so it changes smoothly.
        let (from, to) = (
            self.points[i.saturating_sub(2)],
            self.points[(i + 1).min(last)],
        );
        (point, (to[1] - from[1]).atan2(to[0] - from[0]) as f32)
    }
}

impl Piece {
    /// The piece along `axis`, on a map `width` pixels around whose pixels are `ground`.
    fn new(axis: &RegionAxis, width: u32, ground: &impl Fn(i64, i64) -> Ground) -> Option<Piece> {
        let points: Vec<([f64; 2], f64)> = axis
            .points
            .iter()
            .map(|p| {
                (
                    [
                        f64::from(p.position[0]) + 0.5,
                        f64::from(p.position[1]) + 0.5,
                    ],
                    f64::from(p.clearance),
                )
            })
            .collect();
        let room = points.iter().map(|(_, room)| *room).fold(0.0, f64::max);
        // The widest point nearest to the middle of the axis.
        let middle = points.len() / 2;
        let widest = points
            .iter()
            .enumerate()
            .filter(|(_, (_, r))| *r >= room)
            .min_by_key(|(i, _)| i.abs_diff(middle))
            .map(|(_, (point, _))| *point)?;
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for ([x, y], r) in &points {
            bounds = [
                bounds[0].min(x - r),
                bounds[1].min(y - r),
                bounds[2].max(x + r),
                bounds[3].max(y + r),
            ];
        }
        let (first, last) = (points.first()?.0, points.last()?.0);
        let apart = (last[0] - first[0]).hypot(last[1] - first[1]);
        let spine = (apart > COMPACT * room)
            .then(|| longest_fit(&points, room))
            .flatten();
        let row = |through: [f64; 2], room: f64| Row {
            through,
            room,
            ends: stretch(ground, width, through, room),
        };
        let at_widest = row(widest, room);
        // A much longer row elsewhere along the thick part takes the name to its middle.
        let off = |row: &Row| (row.through[1] - widest[1]).abs();
        let row = points
            .iter()
            .filter(|(_, r)| *r >= ROW_ROOM * room)
            .map(|&(point, r)| row(point, r))
            .max_by(|a, b| {
                let longer = a.length().total_cmp(&b.length());
                longer.then_with(|| off(b).total_cmp(&off(a)))
            })
            .filter(|best| best.length() > ROW_GAIN * at_widest.length())
            .map(|best| Row {
                through: [(best.ends[0] + best.ends[1]) / 2.0, best.through[1]],
                ..best
            })
            .unwrap_or(at_widest);
        Some(Piece {
            area: axis.area,
            spine,
            row,
            bounds,
        })
    }

    /// The name set for this view: along the curve where that works, straight otherwise, and
    /// not at all where it would be too small to read.
    fn set(&self, name: &LabelName, view: View, sizes: Sizes) -> Option<Set> {
        self.spine
            .as_ref()
            .filter(|_| !name.joined)
            .and_then(|spine| curved(spine, name, view, sizes))
            .or_else(|| self.straight(name, view, sizes))
    }

    fn straight(&self, name: &LabelName, view: View, sizes: Sizes) -> Option<Set> {
        let wide = (self.row.length() * view.scale) as f32;
        let high = ((self.bounds[3] - self.bounds[1]) * view.scale) as f32;
        // Left out rather than laid over another's land.
        if sizes.min * name.width > wide * SLACK || sizes.min > high {
            return None;
        }
        let room = (self.row.room * view.scale) as f32;
        let size = (room * 0.9)
            .min(wide * 0.9 / name.width)
            .clamp(sizes.min, sizes.max);
        let spacing = spacing(name, size, (wide * 0.6).min(room * 2.0), 0.25);
        let total = size * name.width + spacing * gaps(name) as f32;
        let [x, y] = view.screen(self.row.through);
        // Centred on the row's point, moved along the stretch where the name would leave it on
        // one side; a name longer than the stretch sticks out evenly.
        let [from, to] = self
            .row
            .ends
            .map(|end| view.screen([end, self.row.through[1]])[0]);
        let centre = if total < to - from {
            x.clamp(from + total / 2.0, to - total / 2.0)
        } else {
            (from + to) / 2.0
        };
        let left = centre - total / 2.0;
        let mut gap = 0;
        let glyphs = name
            .glyphs
            .iter()
            .map(|glyph| {
                let middle = left + (glyph.x + glyph.advance / 2.0) * size + spacing * gap as f32;
                gap += usize::from(glyph.advance > 0.0);
                SetGlyph {
                    middle: [middle, y],
                    angle: 0.0,
                }
            })
            .collect();
        Some(Set {
            size,
            curved: false,
            glyphs,
        })
    }
}

/// Glyphs that letter spacing goes between: all that advance but the last.
fn gaps(name: &LabelName) -> usize {
    name.glyphs
        .iter()
        .filter(|glyph| glyph.advance > 0.0)
        .count()
        .saturating_sub(1)
}

/// Extra room between letters that spreads a name over `length`, at most `most` ems.
fn spacing(name: &LabelName, size: f32, length: f32, most: f32) -> f32 {
    let gaps = gaps(name);
    if name.joined || gaps == 0 {
        return 0.0;
    }
    ((length - size * name.width) / gaps as f32).clamp(0.0, most * size)
}

fn curved(spine: &Spine, name: &LabelName, view: View, sizes: Sizes) -> Option<Set> {
    let length = (spine.length() * view.scale) as f32;
    let room = (spine.room * view.scale) as f32;
    let size = (room * 1.3).min(length * 0.85 / name.width).min(sizes.max);
    if size < sizes.min {
        return None;
    }
    let spacing = spacing(name, size, length * 0.7, 0.45);
    let total = size * name.width + spacing * gaps(name) as f32;
    let start = (length - total) / 2.0;
    let mut gap = 0;
    let mut turn: Option<(f32, f32, f32)> = None;
    let mut glyphs = Vec::with_capacity(name.glyphs.len());
    for glyph in &name.glyphs {
        let distance = start + (glyph.x + glyph.advance / 2.0) * size + spacing * gap as f32;
        gap += usize::from(glyph.advance > 0.0);
        let (point, angle) = spine.at(f64::from(distance) / view.scale);
        let (previous, low, high) = turn.unwrap_or((angle, angle, angle));
        // The nearest way round from the letter before.
        let step = (angle - previous + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
            - std::f32::consts::PI;
        let angle = previous + step;
        let (low, high) = (low.min(angle), high.max(angle));
        if step.abs() > MAX_STEP_TURN || high - low > MAX_TOTAL_TURN || angle.abs() > MAX_TILT {
            return None;
        }
        turn = Some((angle, low, high));
        glyphs.push(SetGlyph {
            middle: view.screen(point),
            angle,
        });
    }
    Some(Set {
        size,
        curved: true,
        glyphs,
    })
}

/// The stretch `[left, right]` through `through` where a straight name has room: its own land
/// and, for at most `room` pixels at a time, water, never another's land, both along the row of
/// the point and along those [`ROW_HALF`] of the room above and below it. Empty when one of the
/// three rows starts on another's land.
fn stretch(
    ground: &impl Fn(i64, i64) -> Ground,
    width: u32,
    [x, y]: [f64; 2],
    room: f64,
) -> [f64; 2] {
    let column = x.floor() as i64;
    let gap = room.ceil() as i64;
    // Half of the way around the map to either side at most.
    let reach = i64::from(width / 2);
    let mut ends = [i64::MIN, i64::MAX];
    for row in [y - ROW_HALF * room, y, y + ROW_HALF * room] {
        let row = row.floor() as i64;
        if ground(column, row) == Ground::Foreign {
            return [x, x];
        }
        let last_towards = |step: i64| {
            let (mut last, mut water) = (column, 0);
            for i in 1..=reach {
                let at = column + step * i;
                match ground(at, row) {
                    Ground::Own => water = 0,
                    Ground::Water if water < gap => water += 1,
                    Ground::Water | Ground::Foreign => break,
                }
                last = at;
            }
            last
        };
        ends = [ends[0].max(last_towards(-1)), ends[1].min(last_towards(1))];
    }
    [ends[0] as f64, (ends[1] + 1) as f64]
}

/// The curve along the longest stretch of the thick part of an axis that has one: all of it,
/// or a shorter stretch, the middle one first, of a piece that turns too much (the leg of a
/// boot). `None` when no long stretch has a curve.
fn longest_fit(points: &[([f64; 2], f64)], room: f64) -> Option<Spine> {
    let thick = |(_, r): &([f64; 2], f64)| *r >= TRIM * room;
    let from = points.iter().position(thick)?;
    let to = points.iter().rposition(thick)?;
    let points = &points[from..=to];
    WINDOWS.iter().find_map(|share| {
        let length = points.len() * share / 20;
        let spare = points.len() - length;
        [spare / 2, 0, spare]
            .iter()
            .find_map(|&start| fit(&points[start..start + length], room))
    })
}

/// Fits `v = a u² + b u + c` to a stretch of an axis, `u` running from one end to the other in
/// the direction the name reads. `None` when there is no such curve inside the piece.
fn fit(points: &[([f64; 2], f64)], room: f64) -> Option<Spine> {
    let (first, last) = (points.first()?.0, points.last()?.0);
    let (mut dx, mut dy) = (last[0] - first[0], last[1] - first[1]);
    let length = dx.hypot(dy);
    // Too short against its room to say which way it goes.
    if length <= 2.0 * room {
        return None;
    }
    // Never upside down: left to right, and bottom to top when it is nearly upright.
    let upright = dx.abs() <= 0.2 * length;
    if (!upright && dx < 0.0) || (upright && dy > 0.0) {
        (dx, dy) = (-dx, -dy);
    }
    let along = [dx / length, dy / length];
    let across = [-along[1], along[0]];
    let weight: f64 = points.iter().map(|(_, r)| r).sum();
    let mean = points.iter().fold([0.0, 0.0], |m, (p, r)| {
        [m[0] + p[0] * r / weight, m[1] + p[1] * r / weight]
    });
    // `u` in units of the length, which keeps the equations well conditioned.
    let local: Vec<(f64, f64, f64)> = points
        .iter()
        .map(|(p, r)| {
            let d = [p[0] - mean[0], p[1] - mean[1]];
            (
                (d[0] * along[0] + d[1] * along[1]) / length,
                d[0] * across[0] + d[1] * across[1],
                *r,
            )
        })
        .collect();
    let [a, b, c] = least_squares(&local);
    let curve = |u: f64| (a * u + b) * u + c;
    if local
        .iter()
        .any(|&(u, v, r)| (v - curve(u)).abs() > r.max(TRIM * room))
    {
        return None;
    }
    let low = local.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let high = local.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    // Past the outermost points by half their room, which is still inside the piece.
    let end_room = |end: f64| {
        local
            .iter()
            .find(|p| p.0 == end)
            .map_or(0.0, |p| p.2 / 2.0 / length)
    };
    let (low, high) = (low - end_room(low), high + end_room(high));
    let mut spine = Spine {
        points: Vec::with_capacity(SPINE_SAMPLES + 1),
        along: Vec::with_capacity(SPINE_SAMPLES + 1),
        room: 0.0,
    };
    let mut travelled = 0.0;
    for i in 0..=SPINE_SAMPLES {
        let u = low + (high - low) * i as f64 / SPINE_SAMPLES as f64;
        let (x, v) = (u * length, curve(u));
        let point = [
            mean[0] + along[0] * x + across[0] * v,
            mean[1] + along[1] * x + across[1] * v,
        ];
        if let Some(previous) = spine.points.last() {
            travelled += (point[0] - previous[0]).hypot(point[1] - previous[1]);
        }
        spine.points.push(point);
        spine.along.push(travelled);
    }
    let mut rooms: Vec<f64> = points.iter().map(|(_, r)| *r).collect();
    rooms.sort_by(f64::total_cmp);
    spine.room = rooms[rooms.len() * 3 / 10];
    Some(spine)
}

/// The coefficients `[a, b, c]` of the weighted least squares parabola through `(u, v, weight)`;
/// a straight line when the points do not determine a parabola.
fn least_squares(points: &[(f64, f64, f64)]) -> [f64; 3] {
    let mut power = [0.0f64; 5];
    let mut right = [0.0f64; 3];
    for &(u, v, w) in points {
        let mut p = w;
        for (i, sum) in power.iter_mut().enumerate() {
            *sum += p;
            if i < 3 {
                right[i] += p * v;
            }
            p *= u;
        }
    }
    let [s0, s1, s2, s3, s4] = power;
    let det = |m: [[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let whole = [[s4, s3, s2], [s3, s2, s1], [s2, s1, s0]];
    let wanted = [right[2], right[1], right[0]];
    let d = det(whole);
    if points.len() >= 3 && d.abs() > 1e-9 * s0 * s2 * s4 {
        std::array::from_fn(|column| {
            let mut m = whole;
            for (row, value) in m.iter_mut().zip(wanted) {
                row[column] = value;
            }
            det(m) / d
        })
    } else {
        let d = s2 * s0 - s1 * s1;
        if d.abs() > 0.0 {
            [
                0.0,
                (right[1] * s0 - right[0] * s1) / d,
                (right[0] * s2 - right[1] * s1) / d,
            ]
        } else {
            [0.0; 3]
        }
    }
}

// ---------------------------------------------------------------------------------------------
// A name on the screen
// ---------------------------------------------------------------------------------------------

/// Map pixels to screen pixels, for one wrap copy of the map.
#[derive(Clone, Copy, Debug)]
struct View {
    scale: f64,
    x: f64,
    y: f64,
}

impl View {
    fn screen(&self, [x, y]: [f64; 2]) -> [f32; 2] {
        [
            (self.x + x * self.scale) as f32,
            (self.y + y * self.scale) as f32,
        ]
    }
}

/// The range of sizes, physical pixels.
#[derive(Clone, Copy, Debug)]
struct Sizes {
    min: f32,
    max: f32,
}

/// Where the glyphs of one name go.
#[derive(Debug)]
struct Set {
    size: f32,
    curved: bool,
    /// One for every glyph of the name.
    glyphs: Vec<SetGlyph>,
}

#[derive(Clone, Copy, Debug)]
struct SetGlyph {
    /// The middle of the glyph's advance, halfway up the capitals.
    middle: [f32; 2],
    angle: f32,
}

#[derive(Clone, Copy, Debug)]
struct Circle {
    x: f32,
    y: f32,
    radius: f32,
}

impl Circle {
    fn meets(&self, other: &Circle, padding: f32) -> bool {
        let reach = self.radius + other.radius + padding;
        (self.x - other.x).powi(2) + (self.y - other.y).powi(2) < reach * reach
    }
}

fn bounds_of(circles: &[Circle]) -> [f32; 4] {
    circles.iter().fold(
        [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ],
        |b, c| {
            [
                b[0].min(c.x - c.radius),
                b[1].min(c.y - c.radius),
                b[2].max(c.x + c.radius),
                b[3].max(c.y + c.radius),
            ]
        },
    )
}

/// The size a glyph of `size` pixels is rasterised at: the next of the `sqrt(2)` steps, so
/// that it is only ever scaled down, by less than one step.
fn raster_size(size: f32) -> f32 {
    (0..=RASTER_STEPS)
        .map(|step| SMALLEST_RASTER * std::f32::consts::SQRT_2.powi(step))
        .find(|&raster| raster >= size - 0.01)
        .unwrap_or(SMALLEST_RASTER * std::f32::consts::SQRT_2.powi(RASTER_STEPS))
}

impl Set {
    /// What the name covers, one circle for every letter.
    fn circles<'a>(&'a self, name: &'a LabelName) -> impl Iterator<Item = Circle> + 'a {
        self.glyphs
            .iter()
            .zip(&name.glyphs)
            .map(|(set, glyph)| Circle {
                x: set.middle[0],
                y: set.middle[1],
                radius: (glyph.advance * self.size).max(self.size * 0.7) / 2.0,
            })
    }

    fn push(&self, frame: &mut LabelFrame, name: &LabelName, style: &CountryLabelStyle, dpi: f32) {
        let raster = raster_size(self.size);
        let halo = (self.size / 18.0).max(dpi);
        let diagonal = halo * std::f32::consts::FRAC_1_SQRT_2;
        let offsets = [
            (-halo, 0.0),
            (halo, 0.0),
            (0.0, -halo),
            (0.0, halo),
            (-diagonal, -diagonal),
            (diagonal, -diagonal),
            (-diagonal, diagonal),
            (diagonal, diagonal),
        ];
        let faces: Vec<usize> = name
            .faces
            .iter()
            .map(|face| frame.face(face, raster))
            .collect();
        for (set, glyph) in self.glyphs.iter().zip(&name.glyphs) {
            let (sin, cos) = set.angle.sin_cos();
            // From the middle of the line down to the baseline, across the direction of
            // reading.
            let down = (MIDDLE + glyph.y) * self.size;
            let pose = GlyphPose {
                origin: [set.middle[0] - sin * down, set.middle[1] + cos * down],
                anchor: glyph.advance / 2.0 * raster,
                scale: self.size / raster,
                angle: set.angle,
            };
            frame.glyph(faces[glyph.face], glyph.id, pose, style.color);
            frame.halo(faces[glyph.face], glyph.id, pose, &offsets, style.halo);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An axis through `points` with the same room everywhere.
    fn axis(points: impl IntoIterator<Item = [i32; 2]>, room: u32) -> RegionAxis {
        RegionAxis {
            points: points
                .into_iter()
                .map(|position| parva_map::AxisPoint {
                    position,
                    clearance: room,
                })
                .collect(),
            area: 1000,
            step: 1,
        }
    }

    /// A piece whose land is what the discs of its axis cover, with another's all around.
    fn piece_of(axis: &RegionAxis) -> Piece {
        let ground = |x: i64, y: i64| {
            let inside = axis.points.iter().any(|p| {
                let dx = (x - i64::from(p.position[0])) as f64;
                let dy = (y - i64::from(p.position[1])) as f64;
                dx.hypot(dy) < f64::from(p.clearance)
            });
            if inside { Ground::Own } else { Ground::Foreign }
        };
        Piece::new(axis, WORLD, &ground).expect("a piece")
    }

    const WORLD: u32 = 100_000;

    /// A name of `letters` glyphs, each 0.6 em wide.
    fn name(letters: usize, joined: bool) -> LabelName {
        LabelName {
            faces: Vec::new(),
            glyphs: (0..letters)
                .map(|i| NameGlyph {
                    face: 0,
                    id: 1,
                    x: i as f32 * 0.6,
                    y: 0.0,
                    advance: 0.6,
                })
                .collect(),
            width: letters as f32 * 0.6,
            joined,
        }
    }

    const VIEW: View = View {
        scale: 2.0,
        x: 0.0,
        y: 0.0,
    };
    const SIZES: Sizes = Sizes {
        min: 10.0,
        max: 40.0,
    };

    /// A quarter of a circle of radius 200, from its left end up to its top.
    fn arc(reversed: bool) -> RegionAxis {
        let mut points: Vec<[i32; 2]> = (0..=30)
            .map(|i| {
                let a = std::f64::consts::PI * (1.0 + f64::from(i) / 60.0);
                [
                    (300.0 + 200.0 * a.cos()).round() as i32,
                    (300.0 + 200.0 * a.sin()).round() as i32,
                ]
            })
            .collect();
        if reversed {
            points.reverse();
        }
        axis(points, 20)
    }

    #[test]
    fn a_long_bent_piece_carries_its_name_along_the_curve() {
        for reversed in [false, true] {
            let piece = piece_of(&arc(reversed));
            let set = piece.set(&name(8, false), VIEW, SIZES).expect("it fits");
            assert!(set.curved);
            assert!(set.size >= SIZES.min && set.size <= SIZES.max);
            // Left to right, rising and then levelling off: never upside down.
            for pair in set.glyphs.windows(2) {
                assert!(pair[1].middle[0] > pair[0].middle[0], "{:?}", set.glyphs);
                assert!(pair[1].angle > pair[0].angle, "{:?}", set.glyphs);
                assert!(pair[1].angle - pair[0].angle <= MAX_STEP_TURN);
            }
            assert!(set.glyphs.iter().all(|g| g.angle.abs() < 1.6));
            // On the circle the axis follows.
            for glyph in &set.glyphs {
                let radius = (glyph.middle[0] - 600.0).hypot(glyph.middle[1] - 600.0);
                assert!((radius - 400.0).abs() < 20.0, "{radius}");
            }
        }
    }

    #[test]
    fn an_upright_piece_reads_from_the_bottom_up() {
        let piece = piece_of(&axis((0..=20).map(|i| [50, i * 10]), 15));
        let set = piece.set(&name(6, false), VIEW, SIZES).expect("it fits");
        assert!(set.curved);
        for pair in set.glyphs.windows(2) {
            assert!(pair[1].middle[1] < pair[0].middle[1]);
        }
        let up = -std::f32::consts::FRAC_PI_2;
        assert!(set.glyphs.iter().all(|g| (g.angle - up).abs() < 1e-3));
    }

    #[test]
    fn compact_sharp_and_joined_names_are_straight() {
        let flat = |set: &Set| !set.curved && set.glyphs.iter().all(|g| g.angle == 0.0);
        // A diagonal no longer than the piece is wide says nothing about a direction.
        let compact = piece_of(&axis((0..=8).map(|i| [i * 10, i * 10]), 60));
        assert!(flat(
            &compact.set(&name(6, false), VIEW, SIZES).expect("fits")
        ));
        // A zigzag has no gentle curve anywhere.
        let zigzag = (0..=60).map(|i: i32| [i * 10, 60 * ((i / 6) % 2)]);
        let zigzag = piece_of(&axis(zigzag, 8));
        let set = zigzag.set(&name(8, false), VIEW, SIZES).expect("fits");
        assert!(flat(&set), "{set:?}");
        // Letters that join stay together.
        let long = piece_of(&arc(false));
        let joined = long.set(&name(8, true), VIEW, SIZES).expect("fits");
        assert!(flat(&joined));
        for pair in joined.glyphs.windows(2) {
            let advance = pair[1].middle[0] - pair[0].middle[0];
            assert!((advance - 0.6 * joined.size).abs() < 1e-3, "no spacing");
        }
    }

    #[test]
    fn a_piece_with_a_right_angle_is_named_along_one_leg() {
        let corner = (0..=40)
            .map(|i| [i * 10, 0])
            .chain((1..=20).map(|i| [400, i * 10]));
        let piece = piece_of(&axis(corner, 12));
        let set = piece.set(&name(8, false), VIEW, SIZES).expect("fits");
        assert!(set.curved, "{set:?}");
        for glyph in &set.glyphs {
            // Within the room of the long leg, in screen pixels.
            assert!(glyph.middle[1] < 2.0 * 13.0, "{set:?}");
            assert!(glyph.angle.abs() < 0.2, "{set:?}");
        }
    }

    /// An arc of radius 200 around (300, 300) over `span` degrees from `from`, clockwise on the
    /// screen from the right.
    fn crescent(from: i32, span: i32) -> RegionAxis {
        let points = (0..=span / 2).map(|i| {
            let a = f64::from(from + i * 2).to_radians();
            [
                (300.0 + 200.0 * a.cos()).round() as i32,
                (300.0 + 200.0 * a.sin()).round() as i32,
            ]
        });
        axis(points, 20)
    }

    #[test]
    fn no_letter_reads_upside_down() {
        for from in (0..360).step_by(15) {
            for span in [60, 90, 130, 170] {
                let piece = piece_of(&crescent(from, span));
                let set = piece.set(&name(8, false), VIEW, SIZES).expect("fits");
                assert!(
                    set.glyphs.iter().all(|g| g.angle.abs() <= MAX_TILT),
                    "{span} degrees from {from}: {set:?}"
                );
            }
        }
        // Open to the right or to the left and read bottom up, both ends would hang over.
        for from in [100, 280] {
            let piece = piece_of(&crescent(from, 160));
            let set = piece.set(&name(8, false), VIEW, SIZES).expect("fits");
            assert!(!set.curved, "from {from}: {set:?}");
        }
    }

    /// Own land in the columns 0 to 100 around row 0, water to the left of it and another's
    /// land to the right.
    fn coast(x: i64, _: i64) -> Ground {
        match x {
            ..0 => Ground::Water,
            0..=100 => Ground::Own,
            _ => Ground::Foreign,
        }
    }

    #[test]
    fn a_straight_name_reaches_over_water_but_not_onto_anothers_land() {
        // The widest point is near the border.
        let piece = Piece::new(&axis([[90, 0]], 20), WORLD, &coast).expect("a piece");
        assert_eq!(piece.row.ends, [-20.0, 101.0]);
        let set = piece.set(&name(12, true), VIEW, SIZES).expect("fits");
        let half = 0.3 * set.size;
        let [from, to] = piece.row.ends.map(|end| VIEW.screen([end, 0.0])[0]);
        for glyph in &set.glyphs {
            assert!(glyph.middle[0] - half >= from - 0.01, "{set:?}");
            assert!(glyph.middle[0] + half <= to + 0.01, "{set:?}");
        }
        // A name the land has no room for is left out.
        assert!(piece.set(&name(60, true), VIEW, SIZES).is_none());
    }

    #[test]
    fn the_stretch_is_clear_above_and_below_the_name_too() {
        // Another's land reaches in from the right just above the middle row, and water that
        // is wider than the room cuts the piece off to the left.
        let ground = |x: i64, y: i64| match (x, y) {
            (..-50, _) => Ground::Own,
            (-50..-30, _) => Ground::Water,
            (40.., ..0) => Ground::Foreign,
            _ => Ground::Own,
        };
        assert_eq!(stretch(&ground, WORLD, [0.5, 0.5], 10.0), [-40.0, 40.0]);
    }

    #[test]
    fn a_straight_name_goes_to_a_much_longer_row() {
        // An L: the widest point is up the leg, the foot below it is long.
        let leg = (0..=4).map(|i| [0, i * 20]);
        let foot = (1..=10).map(|i| [i * 20, 80]);
        let mut axis = axis(leg.chain(foot), 10);
        axis.points[0].clearance = 12;
        let ground = |x: i64, y: i64| {
            let leg = (-12..=12).contains(&x) && (-12..=90).contains(&y);
            let foot = (-12..=200).contains(&x) && (70..=90).contains(&y);
            if leg || foot {
                Ground::Own
            } else {
                Ground::Foreign
            }
        };
        let piece = Piece::new(&axis, WORLD, &ground).expect("a piece");
        assert_eq!(piece.row.ends, [-12.0, 201.0]);
        assert_eq!(piece.row.through, [94.5, 80.5]);
    }

    #[test]
    fn a_name_that_meets_another_is_tried_at_the_smallest_size_too() {
        let piece = piece_of(&axis([[0, 0]], 40));
        let name = name(5, false);
        // In the way of the middle letter at any size above 11.4.
        let [x, y] = VIEW.screen(piece.row.through);
        let taken = [Circle {
            x,
            y: y + 5.0,
            radius: 1.0,
        }];
        let (set, _) = fit_between(&piece, &name, VIEW, SIZES, &taken, 0.0).expect("it fits");
        assert_eq!(set.size, SIZES.min);
    }

    #[test]
    fn a_name_that_would_be_unreadably_small_is_left_out() {
        let piece = piece_of(&axis((0..=8).map(|i| [i, 0]), 3));
        assert!(piece.set(&name(12, false), VIEW, SIZES).is_none());
        // Zoomed in it has the room.
        let close = View {
            scale: 12.0,
            ..VIEW
        };
        assert!(piece.set(&name(12, false), close, SIZES).is_some());
    }

    #[test]
    fn joined_scripts_are_told_apart() {
        for joined in ["مصر", "भारत", "বাংলা"] {
            assert!(joined.chars().any(is_joined), "{joined}");
        }
        for apart in ["Italy", "İtalya", "Ελλάδα", "Россия", "ישראל", "中国"] {
            assert!(!apart.chars().any(is_joined), "{apart}");
        }
    }

    #[test]
    fn raster_sizes_step_by_the_square_root_of_two() {
        assert_eq!(raster_size(5.0), 8.0);
        assert_eq!(raster_size(8.0), 8.0);
        assert!((raster_size(12.0) - 16.0).abs() < 1e-3);
        for size in [9.0f32, 14.0, 23.0, 40.0, 100.0] {
            let raster = raster_size(size);
            assert!(raster >= size - 0.01 && raster < size * 1.4143, "{size}");
        }
        assert!((raster_size(10_000.0) - 256.0).abs() < 0.01);
    }
}
