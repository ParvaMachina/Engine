//! Small value types shared by the 2D API: rectangles and colours (all in framebuffer pixels).

/// An axis-aligned rectangle in pixels; the origin is the top-left corner and y grows downwards.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width (never negative for a valid rectangle).
    pub w: f32,
    /// Height (never negative for a valid rectangle).
    pub h: f32,
}

impl Rect {
    /// Rectangle from its top-left corner and size.
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Right edge (`x + w`).
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge (`y + h`).
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Whether the rectangle covers no area (or is not finite).
    pub fn is_empty(&self) -> bool {
        !(self.w > 0.0 && self.h > 0.0) || !self.x.is_finite() || !self.y.is_finite()
    }

    /// Overlap of two rectangles; empty (zero size) when they do not overlap.
    pub fn intersect(&self, other: &Rect) -> Rect {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Rect::new(x0, y0, x1 - x0, y1 - y0)
        } else {
            Rect::new(x0, y0, 0.0, 0.0)
        }
    }

    /// Whether the point lies inside (left/top inclusive, right/bottom exclusive).
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
}

/// A straight-alpha RGBA colour with components in `0.0..=1.0`, written to the framebuffer as
/// is: no colour-space conversion happens (blending is done in the target's own space).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color(pub [f32; 4]);

impl Color {
    /// Fully transparent black.
    pub const TRANSPARENT: Color = Color([0.0; 4]);
    /// Opaque black.
    pub const BLACK: Color = Color([0.0, 0.0, 0.0, 1.0]);
    /// Opaque white.
    pub const WHITE: Color = Color([1.0; 4]);

    /// Colour from straight-alpha components.
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self([r, g, b, a])
    }

    /// Colour from 8-bit straight-alpha components.
    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        let c = |v: u8| f32::from(v) / 255.0;
        Self([c(r), c(g), c(b), c(a)])
    }

    /// Alpha component.
    pub fn alpha(&self) -> f32 {
        self.0[3]
    }

    /// The same colour with its alpha multiplied by `factor`.
    pub fn with_alpha_scaled(self, factor: f32) -> Self {
        Self([self.0[0], self.0[1], self.0[2], self.0[3] * factor])
    }

    /// Premultiplied-alpha components.
    pub fn premultiplied(&self) -> [f32; 4] {
        let [r, g, b, a] = self.0;
        [r * a, g * a, b * a, a]
    }

    /// Premultiplied-alpha components quantised to 8 bits (vertex colours of meshes).
    pub fn premultiplied_unorm8(&self) -> [u8; 4] {
        // Truncation is intended: the value is clamped to 0..=255 first.
        self.premultiplied()
            .map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
    }

    /// As a wgpu clear colour.
    pub fn to_wgpu(&self) -> wgpu::Color {
        wgpu::Color {
            r: f64::from(self.0[0]),
            g: f64::from(self.0[1]),
            b: f64::from(self.0[2]),
            a: f64::from(self.0[3]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersection_of_overlapping_and_disjoint_rects() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        let b = Rect::new(5.0, 6.0, 10.0, 10.0);
        assert_eq!(a.intersect(&b), Rect::new(5.0, 6.0, 5.0, 4.0));
        assert!(a.intersect(&Rect::new(20.0, 0.0, 5.0, 5.0)).is_empty());
        assert!(Rect::new(0.0, 0.0, 0.0, 4.0).is_empty());
    }

    #[test]
    fn premultiplied_colour_is_quantised_and_clamped() {
        let c = Color::rgba(1.0, 0.5, 2.0, 0.5);
        assert_eq!(c.premultiplied_unorm8(), [128, 64, 255, 128]);
    }
}
