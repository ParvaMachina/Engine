// Border pass: baked province-pair polylines, one instance per line segment, expanded to a
// screen-space quad with analytic edge coverage. The quad is a four-vertex triangle strip: the
// same two triangles a six-vertex list gives, with a third fewer vertex shader runs. Segments
// live in map space; the draw is repeated per visible wrap copy through `wrap_offset`, which the
// dynamic-offset uniform slot carries.

struct Globals {
    center: vec2<f32>,
    viewport: vec2<f32>,
    map_size: vec2<f32>,
    scale: f32,
    dpi: f32,
    wrap_offset: f32,
    selected: u32,
    province_alpha: f32,
    pad: f32,
    background: vec4<f32>,
    selection: vec4<f32>,
    province_border: vec4<f32>,
    country_border: vec4<f32>,
};

struct Segment {
    p0: vec2<f32>,
    p1: vec2<f32>,
    poly: u32,
    pad: u32,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(3) var<storage, read> segments: array<Segment>;
@group(0) @binding(4) var<storage, read> styles: array<u32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) dist: f32,
    @location(1) @interpolate(flat) half_width: f32,
    @location(2) @interpolate(flat) color: vec4<f32>,
};

@vertex
fn vs_border(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VsOut {
    var out: VsOut;
    out.pos = vec4<f32>(2.0, 2.0, 2.0, 1.0); // outside clip space: the quad is culled
    out.dist = 0.0;
    out.half_width = 0.0;
    out.color = vec4<f32>(0.0);

    let seg = segments[ii];
    let style = styles[seg.poly];

    // Country borders are wider and stay; province borders fade out when zoomed far out.
    var width = 1.0;
    var color = g.province_border;
    color.a = color.a * g.province_alpha;
    if (style == 1u) {
        width = 2.4;
        color = g.country_border;
    }
    if (color.a < 0.01) {
        return out;
    }
    let zoom_boost = clamp(pow(g.scale / g.dpi, 0.35), 0.7, 1.8);
    let half_width = 0.5 * width * zoom_boost * g.dpi;
    let reach = half_width + 0.75; // half width plus the anti-aliasing margin

    let off = vec2<f32>(g.wrap_offset, 0.0);
    let s0 = (seg.p0 + off - g.center) * g.scale + 0.5 * g.viewport;
    let s1 = (seg.p1 + off - g.center) * g.scale + 0.5 * g.viewport;

    let lo = min(s0, s1) - vec2<f32>(reach);
    let hi = max(s0, s1) + vec2<f32>(reach);
    if (hi.x < 0.0 || hi.y < 0.0 || lo.x > g.viewport.x || lo.y > g.viewport.y) {
        return out;
    }

    let d = s1 - s0;
    let len = length(d);
    var dir = vec2<f32>(1.0, 0.0);
    if (len > 1.0e-4) {
        dir = d / len;
    }
    let nrm = vec2<f32>(-dir.y, dir.x);

    // Strip order 0, 1, 2, 3: triangles (0, 1, 2) and (2, 1, 3).
    let corner = vi & 3u;
    let t = f32(corner & 1u);
    let side = f32(corner >> 1u) * 2.0 - 1.0;
    // Ends overshoot only a little: translucent overlaps at joints would show as beads.
    let cap = 0.5 + 0.3 * half_width;
    let screen = mix(s0, s1, t) + dir * (cap * (t * 2.0 - 1.0)) + nrm * (side * reach);

    out.pos = vec4<f32>(
        screen.x / g.viewport.x * 2.0 - 1.0,
        1.0 - screen.y / g.viewport.y * 2.0,
        0.0,
        1.0,
    );
    out.dist = side * reach;
    out.half_width = half_width;
    out.color = color;
    return out;
}

@fragment
fn fs_border(in: VsOut) -> @location(0) vec4<f32> {
    let coverage = clamp(in.half_width + 0.5 - abs(in.dist), 0.0, 1.0);
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}
