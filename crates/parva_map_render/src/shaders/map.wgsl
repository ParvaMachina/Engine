// Fill pass: province-id raster + palette texture. Every fragment finds its position in map
// space and looks the colour up, so a map mode is nothing but a palette rewrite and a 3D surface
// would only change how a fragment finds its map position (ADR-013).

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

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var id_tex: texture_2d<u32>;
@group(0) @binding(2) var palette_tex: texture_2d<f32>;

@vertex
fn vs_fill(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    // One oversized triangle covering the viewport.
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_fill(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let map_px = g.center + (frag.xy - 0.5 * g.viewport) / g.scale;
    if (map_px.y < 0.0 || map_px.y >= g.map_size.y) {
        return g.background;
    }
    // Horizontal wrap: the world is a cylinder.
    let w = g.map_size.x;
    let x = map_px.x - w * floor(map_px.x / w);
    let xi = min(i32(x), i32(w) - 1);
    let yi = i32(map_px.y);
    let id = textureLoad(id_tex, vec2<i32>(xi, yi), 0).r;
    var color = textureLoad(palette_tex, vec2<i32>(i32(id & 255u), i32(id >> 8u)), 0);
    if (id != 0u && id == g.selected) {
        color = vec4<f32>(mix(color.rgb, g.selection.rgb, g.selection.a), color.a);
    }
    return color;
}
