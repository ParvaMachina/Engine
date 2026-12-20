//! Procedural province map: no asset files, everything derives from one seed.
//!
//! The generator jitters one seed point per grid cell, warps the sampling
//! position with integer value noise (so borders wobble instead of following the
//! grid) and assigns every pixel to the nearest seed. The raster wraps
//! horizontally. Randomness comes from `parva_det::rng::rng_u64`, so the result
//! is a pure function of the parameters on every platform.
//!
//! Also holds the CPU-side game state the renderer visualises: province owners,
//! a per-province value, the palette for each map mode, and CPU picking.

use parva_det::rng::rng_u64;

/// Full-size map width in pixels.
pub const MAP_WIDTH: u32 = 8192;
/// Full-size map height in pixels.
pub const MAP_HEIGHT: u32 = 4096;
/// Full-size map grid columns (100 x 50 = 5000 provinces).
pub const GRID_COLS: u32 = 100;
/// Full-size map grid rows.
pub const GRID_ROWS: u32 = 50;
/// Number of countries that own provinces in the full-size map.
pub const COUNTRY_COUNT: u16 = 140;
/// The palette texture is `PALETTE_SIDE` x `PALETTE_SIDE`, one texel per province id.
pub const PALETTE_SIDE: u32 = 256;

const STREAM_SEED_X: u64 = 1;
const STREAM_SEED_Y: u64 = 2;
const STREAM_WARP_COARSE: u64 = 3;
const STREAM_WARP_FINE: u64 = 4;
const STREAM_COUNTRY: u64 = 5;
const STREAM_VALUE: u64 = 6;
const STREAM_COLOR: u64 = 7;
const STREAM_SHADE: u64 = 8;
const STREAM_CHANGE: u64 = 9;

/// Generator parameters.
#[derive(Clone, Copy, Debug)]
pub struct MapParams {
    /// Seed for every random draw.
    pub seed: u64,
    /// Raster width in pixels (a multiple of 256 so the noise lattice tiles).
    pub width: u32,
    /// Raster height in pixels.
    pub height: u32,
    /// Grid columns; `cols * rows` is the province count (at most 65 535).
    pub cols: u32,
    /// Grid rows.
    pub rows: u32,
    /// Number of countries.
    pub countries: u16,
}

impl MapParams {
    /// The 8192 x 4096, 5000-province map used by the benchmark.
    pub fn full(seed: u64) -> Self {
        Self {
            seed,
            width: MAP_WIDTH,
            height: MAP_HEIGHT,
            cols: GRID_COLS,
            rows: GRID_ROWS,
            countries: COUNTRY_COUNT,
        }
    }

    /// Number of provinces (ids are `1..=province_count`).
    pub fn province_count(&self) -> u32 {
        self.cols * self.rows
    }
}

/// Province id per pixel; id 0 means "no province" and never occurs in generated maps.
pub struct IdRaster {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row-major ids.
    pub ids: Vec<u16>,
}

impl IdRaster {
    /// Id at a pixel; `x` wraps horizontally, `y` must be inside the raster.
    pub fn id_at(&self, x: i64, y: i64) -> u16 {
        let x = x.rem_euclid(i64::from(self.width)) as usize;
        self.ids[y as usize * self.width as usize + x]
    }

    /// CPU picking: the province under a point in map space (raster pixels).
    ///
    /// `x` wraps horizontally; a point above or below the map picks nothing.
    pub fn pick(&self, x: f64, y: f64) -> Option<u16> {
        if !(0.0..f64::from(self.height)).contains(&y) || !x.is_finite() {
            return None;
        }
        let id = self.id_at(x.floor() as i64, y.floor() as i64);
        (id != 0).then_some(id)
    }
}

/// Map modes: each is a different function from province state to a palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapMode {
    /// Provinces coloured by owning country.
    Political,
    /// Provinces coloured by a per-province value on a colour ramp.
    Development,
}

impl MapMode {
    /// Short name for titles and logs.
    pub fn name(self) -> &'static str {
        match self {
            MapMode::Political => "political",
            MapMode::Development => "development",
        }
    }

    /// The other mode.
    pub fn toggled(self) -> Self {
        match self {
            MapMode::Political => MapMode::Development,
            MapMode::Development => MapMode::Political,
        }
    }
}

/// CPU copy of the palette texture (`PALETTE_SIDE` x `PALETTE_SIDE`, RGBA8) with
/// dirty-row tracking, so the renderer uploads only the rows that changed.
pub struct Palette {
    /// Row-major texels; texel `id` sits at `(id % 256, id / 256)`.
    pub texels: Vec<[u8; 4]>,
    dirty: Option<(u32, u32)>,
}

impl Palette {
    /// A fully dirty, all-zero palette.
    pub fn new() -> Self {
        Self {
            texels: vec![[0; 4]; (PALETTE_SIDE * PALETTE_SIDE) as usize],
            dirty: Some((0, PALETTE_SIDE - 1)),
        }
    }

    /// Set one province colour and mark its texture row dirty.
    pub fn set(&mut self, id: u16, color: [u8; 4]) {
        self.texels[usize::from(id)] = color;
        let row = u32::from(id) / PALETTE_SIDE;
        self.dirty = Some(match self.dirty {
            Some((lo, hi)) => (lo.min(row), hi.max(row)),
            None => (row, row),
        });
    }

    /// Inclusive range of rows changed since the last call, if any.
    pub fn take_dirty_rows(&mut self) -> Option<(u32, u32)> {
        self.dirty.take()
    }

    /// Texels of rows `lo..=hi`.
    pub fn rows(&self, lo: u32, hi: u32) -> &[[u8; 4]] {
        let side = PALETTE_SIDE as usize;
        &self.texels[lo as usize * side..(hi as usize + 1) * side]
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::new()
    }
}

/// Generated map plus mutable game state.
pub struct MapState {
    /// Province id raster.
    pub raster: IdRaster,
    /// Number of provinces; ids are `1..=province_count`.
    pub province_count: u32,
    /// Owning country per province id (index 0 unused), countries are `1..=country_count`.
    pub owner: Vec<u16>,
    /// Smooth per-province value for the development mode.
    pub value: Vec<u8>,
    seed: u64,
}

impl MapState {
    /// Generate the raster and the initial ownership from `params`.
    pub fn generate(params: &MapParams) -> Self {
        assert!(params.province_count() <= u32::from(u16::MAX));
        assert!(params.width.is_multiple_of(256) && params.height > 0);
        assert!(params.cols >= 2 && params.rows >= 2 && params.countries >= 1);
        let seeds = province_seeds(params);
        let ids = rasterize(params, &seeds);
        let n = params.province_count() as usize;

        let country_seeds: Vec<usize> = (0..params.countries)
            .map(|c| (rng_u64(params.seed, STREAM_COUNTRY, u64::from(c)) % n as u64) as usize)
            .collect();
        let mut owner = vec![0u16; n + 1];
        let mut value = vec![0u8; n + 1];
        for p in 0..n {
            let mut best = (i64::MAX, 0u16);
            for (c, &cs) in country_seeds.iter().enumerate() {
                let d = wrapped_dist2(seeds[p], seeds[cs], params.width as i32);
                if d < best.0 {
                    best = (d, c as u16 + 1);
                }
            }
            owner[p + 1] = best.1;
            let (nx, _) = noise2(
                params.seed,
                STREAM_VALUE,
                seeds[p][0],
                seeds[p][1],
                8,
                params.width as i32,
            );
            value[p + 1] = ((nx + 32768) >> 8).clamp(0, 255) as u8;
        }

        Self {
            raster: IdRaster {
                width: params.width,
                height: params.height,
                ids,
            },
            province_count: n as u32,
            owner,
            value,
            seed: params.seed,
        }
    }

    /// Number of provinces that own at least one pixel.
    pub fn present_province_count(&self) -> u32 {
        let mut seen = vec![false; self.province_count as usize + 1];
        for &id in &self.raster.ids {
            seen[usize::from(id)] = true;
        }
        seen[1..].iter().filter(|&&s| s).count() as u32
    }

    /// Colour of one province in a map mode.
    pub fn province_color(&self, mode: MapMode, id: u16) -> [u8; 4] {
        if id == 0 {
            return [10, 12, 18, 255];
        }
        match mode {
            MapMode::Political => {
                let country = u64::from(self.owner[usize::from(id)]);
                let hue = (rng_u64(self.seed, STREAM_COLOR, country) % 3600) as f32 / 3600.0;
                let sat =
                    0.38 + (rng_u64(self.seed, STREAM_COLOR + 100, country) % 40) as f32 / 100.0;
                let shade =
                    0.86 + (rng_u64(self.seed, STREAM_SHADE, u64::from(id)) % 100) as f32 / 700.0;
                let rgb = hsv_to_rgb(hue, sat, shade);
                [rgb[0], rgb[1], rgb[2], 255]
            }
            MapMode::Development => {
                let rgb = ramp(f32::from(self.value[usize::from(id)]) / 255.0);
                [rgb[0], rgb[1], rgb[2], 255]
            }
        }
    }

    /// Rewrite every province colour for `mode`: a map-mode switch is exactly this.
    pub fn fill_palette(&self, mode: MapMode, palette: &mut Palette) {
        for id in 0..=self.province_count as u16 {
            palette.set(id, self.province_color(mode, id));
        }
    }

    /// Hand `count` border provinces to a neighbouring country.
    ///
    /// `neighbor(province, r)` returns a province adjacent to `province`, chosen
    /// by the random word `r`. Returns the provinces whose owner actually changed.
    pub fn change_owners(
        &mut self,
        count: usize,
        tick: u64,
        mut neighbor: impl FnMut(u16, u64) -> Option<u16>,
    ) -> Vec<u16> {
        let n = u64::from(self.province_count);
        let mut changed = Vec::with_capacity(count);
        let mut attempt = 0u64;
        while changed.len() < count && attempt < count as u64 * 60 {
            let counter = (tick << 24) | attempt;
            attempt += 1;
            let p = (rng_u64(self.seed, STREAM_CHANGE, counter) % n) as u16 + 1;
            if changed.contains(&p) {
                continue;
            }
            let r = rng_u64(self.seed, STREAM_CHANGE + 100, counter);
            if let Some(q) = neighbor(p, r) {
                let new_owner = self.owner[usize::from(q)];
                if new_owner != self.owner[usize::from(p)] {
                    self.owner[usize::from(p)] = new_owner;
                    changed.push(p);
                }
            }
        }
        changed
    }
}

fn province_seeds(params: &MapParams) -> Vec<[i32; 2]> {
    let (w, h) = (u64::from(params.width), u64::from(params.height));
    let (cols, rows) = (u64::from(params.cols), u64::from(params.rows));
    let mut seeds = Vec::with_capacity((cols * rows) as usize);
    for cy in 0..rows {
        for cx in 0..cols {
            let (x0, x1) = (cx * w / cols, (cx + 1) * w / cols);
            let (y0, y1) = (cy * h / rows, (cy + 1) * h / rows);
            let (cw, ch) = (x1 - x0, y1 - y0);
            let index = cy * cols + cx;
            // Keep seeds in the middle 60% of their cell so a 3 x 3 cell search is exact.
            let jx = rng_u64(params.seed, STREAM_SEED_X, index) % (cw * 3 / 5).max(1);
            let jy = rng_u64(params.seed, STREAM_SEED_Y, index) % (ch * 3 / 5).max(1);
            seeds.push([(x0 + cw / 5 + jx) as i32, (y0 + ch / 5 + jy) as i32]);
        }
    }
    seeds
}

fn rasterize(params: &MapParams, seeds: &[[i32; 2]]) -> Vec<u16> {
    let (w, h) = (params.width as usize, params.height as usize);
    let mut ids = vec![0u16; w * h];
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16);
    let rows_per_band = h.div_ceil(threads);
    std::thread::scope(|scope| {
        for (band_index, band) in ids.chunks_mut(rows_per_band * w).enumerate() {
            scope.spawn(move || {
                let y_start = band_index * rows_per_band;
                for (row_in_band, row) in band.chunks_mut(w).enumerate() {
                    let y = (y_start + row_in_band) as i32;
                    for (x, out) in row.iter_mut().enumerate() {
                        *out = province_at(params, seeds, x as i32, y);
                    }
                }
            });
        }
    });
    ids
}

fn province_at(params: &MapParams, seeds: &[[i32; 2]], x: i32, y: i32) -> u16 {
    let (w, h) = (params.width as i32, params.height as i32);
    let (cols, rows) = (params.cols as i32, params.rows as i32);

    let (cx0, cy0) = noise2(params.seed, STREAM_WARP_COARSE, x, y, 6, w);
    let (cx1, cy1) = noise2(params.seed, STREAM_WARP_FINE, x, y, 4, w);
    let wx = (x + (cx0 * 22 + cx1 * 7) / 32768).rem_euclid(w);
    let wy = (y + (cy0 * 22 + cy1 * 7) / 32768).clamp(0, h - 1);

    let cell_x = wx * cols / w;
    let cell_y = wy * rows / h;
    let mut best = (i64::MAX, 0usize);
    for oy in -1..=1 {
        let ry = cell_y + oy;
        if ry < 0 || ry >= rows {
            continue;
        }
        for ox in -1..=1 {
            let rx = (cell_x + ox).rem_euclid(cols);
            let index = (ry * cols + rx) as usize;
            let d = wrapped_dist2([wx, wy], seeds[index], w);
            if d < best.0 {
                best = (d, index);
            }
        }
    }
    best.1 as u16 + 1
}

fn wrapped_dist2(a: [i32; 2], b: [i32; 2], width: i32) -> i64 {
    let mut dx = a[0] - b[0];
    if dx > width / 2 {
        dx -= width;
    } else if dx < -width / 2 {
        dx += width;
    }
    let dy = a[1] - b[1];
    i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy)
}

/// Integer 2-channel value noise, tiling horizontally, each channel in `-32768..=32767`.
fn noise2(seed: u64, stream: u64, x: i32, y: i32, shift: u32, width: i32) -> (i32, i32) {
    let size = 1i32 << shift;
    let cells_x = (width >> shift).max(1);
    let (ix, iy) = (x >> shift, y >> shift);
    let fx = ((x & (size - 1)) << 8) >> shift;
    let fy = ((y & (size - 1)) << 8) >> shift;
    let (sx, sy) = (smooth(fx), smooth(fy));
    let corner = |dx: i32, dy: i32| lattice(seed, stream, (ix + dx).rem_euclid(cells_x), iy + dy);
    let (c00, c10, c01, c11) = (corner(0, 0), corner(1, 0), corner(0, 1), corner(1, 1));
    let mix = |a: i32, b: i32, t: i32| a + (((b - a) * t) >> 8);
    let channel = |f: fn((i32, i32)) -> i32| {
        let top = mix(f(c00), f(c10), sx);
        let bottom = mix(f(c01), f(c11), sx);
        mix(top, bottom, sy)
    };
    (channel(|c| c.0), channel(|c| c.1))
}

fn lattice(seed: u64, stream: u64, ix: i32, iy: i32) -> (i32, i32) {
    let r = rng_u64(seed, stream, ((iy as u32 as u64) << 32) | ix as u32 as u64);
    (
        ((r >> 16) & 0xffff) as i32 - 32768,
        (r >> 48) as i32 - 32768,
    )
}

/// Smoothstep on `0..=255`, result in `0..=256`.
fn smooth(t: i32) -> i32 {
    (t * t * (768 - 2 * t)) >> 16
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h6 = h.fract() * 6.0;
    let sector = h6.floor();
    let f = h6 - sector;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match sector as u32 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8]
}

/// Five-stop colour ramp for the development mode, `t` in `0..=1`.
fn ramp(t: f32) -> [u8; 3] {
    const STOPS: [[f32; 3]; 5] = [
        [32.0, 48.0, 112.0],
        [40.0, 120.0, 150.0],
        [96.0, 170.0, 110.0],
        [230.0, 200.0, 80.0],
        [220.0, 90.0, 60.0],
    ];
    let scaled = t.clamp(0.0, 1.0) * 4.0;
    let i = (scaled as usize).min(3);
    let f = scaled - i as f32;
    let mut out = [0u8; 3];
    for (c, o) in out.iter_mut().enumerate() {
        *o = (STOPS[i][c] + (STOPS[i + 1][c] - STOPS[i][c]) * f) as u8;
    }
    out
}
