//! Map modes: what colour each province gets.
//!
//! A mode is a function from a province's facts to a palette colour. The renderer evaluates it
//! for the provinces that changed (or for all of them when the mode changes) and writes the
//! result into the [`Palette`](crate::Palette); nothing else about the frame depends on the mode.
//!
//! M1 has two modes: [`MapMode::Political`] (owner colours) and [`MapMode::Data`] (a value per
//! province on a two-colour ramp).

use std::collections::BTreeMap;

use parva_map::ProvinceKind;

/// Which facts colour the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapMode {
    /// Land is coloured by its owner.
    Political,
    /// Land is coloured by [`ProvinceFacts::value`] on the ramp from `0` to `max`.
    Data {
        /// The value that gets the high end of the ramp (clamped; `0` paints everything low).
        max: u32,
    },
}

/// What the renderer needs to know about a province, supplied by the host from the simulation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProvinceFacts {
    /// Owner key; `0` is "nobody". Two land provinces with different owners are separated by a
    /// country border.
    pub owner: u32,
    /// The scalar shown by [`MapMode::Data`].
    pub value: u32,
}

/// Colours of the non-owner parts of a mode (straight RGBA, 8 bits).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeColors {
    /// Sea and lakes.
    pub water: [u8; 4],
    /// Provinces no movement crosses (ice caps, walls).
    pub impassable: [u8; 4],
    /// Land nobody owns, in the political mode.
    pub unowned: [u8; 4],
    /// Low end of the data ramp.
    pub ramp_low: [u8; 4],
    /// High end of the data ramp.
    pub ramp_high: [u8; 4],
}

impl Default for ModeColors {
    fn default() -> Self {
        Self {
            water: [38, 62, 92, 255],
            impassable: [210, 218, 226, 255],
            unowned: [112, 112, 104, 255],
            ramp_low: [42, 54, 96, 255],
            ramp_high: [240, 208, 96, 255],
        }
    }
}

/// A distinct, stable colour for an owner key: the golden-ratio hue sequence keeps neighbouring
/// keys apart. Hosts can override single owners with [`crate::MapRenderer::set_owner_color`].
pub fn owner_color(owner: u32) -> [u8; 4] {
    const GOLDEN: f64 = 0.618_033_988_749_894_9;
    let hue = (f64::from(owner) * GOLDEN).fract();
    // Alternate the brightness a little so owners that land near each other stay apart.
    let value = if owner.is_multiple_of(2) { 0.86 } else { 0.72 };
    hsv(hue, 0.55, value)
}

fn hsv(hue: f64, saturation: f64, value: f64) -> [u8; 4] {
    let sector = hue * 6.0;
    let index = sector.floor();
    let fraction = sector - index;
    let p = value * (1.0 - saturation);
    let q = value * (1.0 - saturation * fraction);
    let t = value * (1.0 - saturation * (1.0 - fraction));
    let (r, g, b) = match (index as i64).rem_euclid(6) {
        0 => (value, t, p),
        1 => (q, value, p),
        2 => (p, value, t),
        3 => (p, q, value),
        4 => (t, p, value),
        _ => (value, p, q),
    };
    let byte = |v: f64| (v * 255.0 + 0.5) as u8;
    [byte(r), byte(g), byte(b), 255]
}

fn lerp(low: [u8; 4], high: [u8; 4], value: u32, max: u32) -> [u8; 4] {
    if max == 0 {
        return low;
    }
    let t = i64::from(value.min(max));
    let max = i64::from(max);
    // Integer interpolation, truncated toward `a`; the result stays between `a` and `b`.
    let mix = |a: u8, b: u8| {
        let (a, b) = (i64::from(a), i64::from(b));
        (a + (b - a) * t / max) as u8
    };
    [
        mix(low[0], high[0]),
        mix(low[1], high[1]),
        mix(low[2], high[2]),
        mix(low[3], high[3]),
    ]
}

/// The palette colour of one province in `mode`.
pub fn province_color(
    mode: MapMode,
    kind: ProvinceKind,
    facts: ProvinceFacts,
    colors: &ModeColors,
    overrides: &BTreeMap<u32, [u8; 4]>,
) -> [u8; 4] {
    match kind {
        ProvinceKind::Water => colors.water,
        ProvinceKind::Impassable => colors.impassable,
        ProvinceKind::Land => match mode {
            MapMode::Political if facts.owner == 0 => colors.unowned,
            MapMode::Political => overrides
                .get(&facts.owner)
                .copied()
                .unwrap_or_else(|| owner_color(facts.owner)),
            MapMode::Data { max } => lerp(colors.ramp_low, colors.ramp_high, facts.value, max),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_colours_are_stable_and_distinct() {
        assert_eq!(owner_color(7), owner_color(7));
        let colours: Vec<_> = (1..40).map(owner_color).collect();
        for (i, a) in colours.iter().enumerate() {
            for b in &colours[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn ramp_hits_both_ends_and_clamps() {
        let colors = ModeColors::default();
        let at = |value, max| lerp(colors.ramp_low, colors.ramp_high, value, max);
        assert_eq!(at(0, 100), colors.ramp_low);
        assert_eq!(at(100, 100), colors.ramp_high);
        assert_eq!(at(5000, 100), colors.ramp_high);
        assert_eq!(at(7, 0), colors.ramp_low);
        let mid = at(50, 100);
        assert!(mid[0] > colors.ramp_low[0] && mid[0] < colors.ramp_high[0]);
    }

    #[test]
    fn water_ignores_the_mode() {
        let colors = ModeColors::default();
        let facts = ProvinceFacts { owner: 3, value: 9 };
        for mode in [MapMode::Political, MapMode::Data { max: 10 }] {
            assert_eq!(
                province_color(mode, ProvinceKind::Water, facts, &colors, &BTreeMap::new()),
                colors.water
            );
        }
    }
}
