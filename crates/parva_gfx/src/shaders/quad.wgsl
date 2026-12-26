// Shaders of the 2D batcher. Two pipelines share this module and one bind group layout:
//
//  * vs_quad / fs_quad: one instanced quad per rectangle. Kind 0 is a (rounded, bordered)
//    rectangle, kind 1 a glyph sampled from an R8 coverage atlas, kind 2 an image sampled from a
//    premultiplied RGBA texture and tinted. Every instance carries its own clip rectangle, so
//    the whole UI is one draw call whatever the clip regions. params.w turns the quad about its
//    centre (glyphs of text set along a curve).
//  * vs_mesh / fs_mesh: indexed triangles with premultiplied vertex colours (lines, egui
//    meshes), multiplied by the bound texture.
//
// All output is premultiplied alpha, blended with PREMULTIPLIED_ALPHA_BLENDING. Positions are
// framebuffer pixels, origin top-left.

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
}

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var tex_sampler: sampler;

fn to_ndc(px: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(
        px.x / globals.viewport.x * 2.0 - 1.0,
        1.0 - px.y / globals.viewport.y * 2.0,
        0.0,
        1.0,
    );
}

struct Instance {
    @location(0) pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) clip: vec4<f32>,
    @location(5) border_color: vec4<f32>,
    // x: corner radius, y: border width, z: kind (0 rect, 1 glyph, 2 image), w: angle in radians,
    // clockwise on screen
    @location(6) params: vec4<f32>,
}

struct QuadOut {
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
fn vs_quad(@builtin(vertex_index) vertex: u32, inst: Instance) -> QuadOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let corner = corners[vertex];
    var out: QuadOut;
    var px = inst.pos + corner * inst.size;
    if (inst.params.w != 0.0) {
        // Positions grow downwards, so this turns clockwise on screen.
        let centre = inst.pos + inst.size * 0.5;
        let offset = px - centre;
        let c = cos(inst.params.w);
        let s = sin(inst.params.w);
        px = centre + vec2<f32>(offset.x * c - offset.y * s, offset.x * s + offset.y * c);
    }
    out.position = to_ndc(px);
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
fn fs_quad(in: QuadOut) -> @location(0) vec4<f32> {
    let p = in.position.xy;
    if (p.x < in.clip.x || p.y < in.clip.y || p.x > in.clip.z || p.y > in.clip.w) {
        discard;
    }
    if (in.params.z > 1.5) {
        // Image: premultiplied texel times the premultiplied tint.
        let texel = textureSampleLevel(tex, tex_sampler, in.uv, 0.0);
        return texel * vec4<f32>(in.color.rgb * in.color.a, in.color.a);
    }
    if (in.params.z > 0.5) {
        // Glyph: coverage in the red channel. textureSampleLevel is legal in non-uniform control flow.
        let coverage = textureSampleLevel(tex, tex_sampler, in.uv, 0.0).r;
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

struct MeshIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
}

struct MeshOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs_mesh(v: MeshIn) -> MeshOut {
    var out: MeshOut;
    out.position = to_ndc(v.pos);
    out.uv = v.uv;
    out.color = v.color;
    return out;
}

@fragment
fn fs_mesh(in: MeshOut) -> @location(0) vec4<f32> {
    return in.color * textureSampleLevel(tex, tex_sampler, in.uv, 0.0);
}
