// One instanced quad pipeline for the whole UI: rounded rectangles (with an
// optional border) and glyphs sampled from an R8 coverage atlas. Instances are
// drawn in paint order in a single draw call, premultiplied-alpha blended.

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
}

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;

struct Instance {
    @location(0) pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) clip: vec4<f32>,
    @location(5) border_color: vec4<f32>,
    // x: corner radius, y: border width, z: kind (0 rect, 1 glyph)
    @location(6) params: vec4<f32>,
}

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) size: vec2<f32>,
    @location(3) @interpolate(flat) color: vec4<f32>,
    @location(4) @interpolate(flat) clip: vec4<f32>,
    @location(5) @interpolate(flat) border_color: vec4<f32>,
    @location(6) @interpolate(flat) params: vec4<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, inst: Instance) -> VertexOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let corner = corners[vertex];
    let px = inst.pos + corner * inst.size;
    let ndc = vec2<f32>(
        px.x / globals.viewport.x * 2.0 - 1.0,
        1.0 - px.y / globals.viewport.y * 2.0,
    );
    var out: VertexOut;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.local = corner * inst.size;
    out.uv = mix(inst.uv.xy, inst.uv.zw, corner);
    out.size = inst.size;
    out.color = inst.color;
    out.clip = inst.clip;
    out.border_color = inst.border_color;
    out.params = inst.params;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let p = in.position.xy;
    if (p.x < in.clip.x || p.y < in.clip.y || p.x > in.clip.z || p.y > in.clip.w) {
        discard;
    }
    if (in.params.z > 0.5) {
        // textureSampleLevel is legal in non-uniform control flow.
        let coverage = textureSampleLevel(atlas, atlas_sampler, in.uv, 0.0).r;
        let a = in.color.a * coverage;
        return vec4<f32>(in.color.rgb * a, a);
    }
    // Rounded box signed distance, in pixels, negative inside.
    let half_size = in.size * 0.5;
    let radius = min(in.params.x, min(half_size.x, half_size.y));
    let q = abs(in.local - half_size) - half_size + vec2<f32>(radius);
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    let cover = clamp(0.5 - d, 0.0, 1.0);
    let fill = vec4<f32>(in.color.rgb * in.color.a, in.color.a);
    let edge = vec4<f32>(in.border_color.rgb * in.border_color.a, in.border_color.a);
    // 1 inside the border band (distance within `border width` of the edge).
    let band = clamp(d + in.params.y + 0.5, 0.0, 1.0) * step(0.001, in.params.y);
    return mix(fill, edge, band) * cover;
}
