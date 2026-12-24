//! Offscreen rendering tests (lavapipe in the container).
//!
//! Without a usable adapter the tests skip with a message; `PARVA_REQUIRE_GPU=1` turns a missing
//! adapter into a failure. `PARVA_DUMP_DIR=<dir>` writes the rendered scenes as PNG files.

use parva_gfx::capture::{self, Image, Tolerance};
use parva_gfx::wgpu;
use parva_gfx::{
    Batcher2d, Color, GfxError, Gpu, GpuConfig, GpuTimer, MeshVertex, OffscreenTarget, PassList,
    PassTarget, QUAD_SHADER, Rect, Resources, ShaderLibrary, ShaderSource, TextureDesc,
    compile_wgsl,
};

const WIDTH: u32 = 96;
const HEIGHT: u32 = 64;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn gpu_or_skip(test: &str) -> Option<Gpu> {
    match Gpu::new(GpuConfig::default()) {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            assert!(
                std::env::var_os("PARVA_REQUIRE_GPU").is_none_or(|v| v != "1"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {error}"
            );
            eprintln!("SKIP {test}: no GPU adapter ({error})");
            None
        }
    }
}

fn dump(name: &str, pixels: &[u8]) {
    let Some(dir) = std::env::var_os("PARVA_DUMP_DIR") else {
        return;
    };
    let path = std::path::Path::new(&dir).join(format!("{name}.png"));
    let file = std::fs::File::create(&path).expect("create dump file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header");
    writer.write_image_data(pixels).expect("png data");
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * WIDTH + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

fn close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(a, e)| a.abs_diff(e) <= tolerance)
}

#[track_caller]
fn expect_pixel(pixels: &[u8], x: u32, y: u32, expected: [u8; 4], what: &str) {
    let actual = pixel(pixels, x, y);
    assert!(
        close(actual, expected, 2),
        "{what}: pixel ({x}, {y}) is {actual:?}, expected {expected:?}"
    );
}

const BLACK: [u8; 4] = [0, 0, 0, 255];

/// Everything a frame needs; rebuilt state lives in the objects themselves.
struct Scene {
    resources: Resources,
    batcher: Batcher2d,
    target: OffscreenTarget,
    image: parva_gfx::TextureId,
}

impl Scene {
    fn new(gpu: &Gpu) -> Self {
        let mut resources = Resources::new();
        // 2x2 premultiplied image: red, green / blue, white. The CPU copy lets it survive a loss.
        let texels: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255, //
            0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let image = resources
            .create_texture(
                gpu,
                TextureDesc::new("test image", 2, 2, FORMAT).retained(),
                Some(&texels),
            )
            .expect("image texture");
        Self {
            resources,
            batcher: Batcher2d::new(gpu, FORMAT).expect("batcher"),
            target: OffscreenTarget::new(gpu, "scene", WIDTH, HEIGHT, FORMAT).expect("target"),
            image,
        }
    }

    /// Records the known scene.
    fn record(&mut self) {
        let b = &mut self.batcher;
        b.begin(WIDTH, HEIGHT);
        // Opaque red square.
        b.fill_rect(
            Rect::new(8.0, 8.0, 16.0, 16.0),
            Color::rgba(1.0, 0.0, 0.0, 1.0),
        );
        // Half-transparent red over the black clear colour.
        b.fill_rect(
            Rect::new(0.0, 0.0, 4.0, 4.0),
            Color::rgba(1.0, 0.0, 0.0, 0.5),
        );
        // Blue rounded rectangle: the corner is cut away.
        b.rounded_rect(
            Rect::new(32.0, 8.0, 24.0, 24.0),
            8.0,
            Some(Color::rgba(0.0, 0.0, 1.0, 1.0)),
            None,
        );
        // Green border, no fill.
        b.rounded_rect(
            Rect::new(8.0, 36.0, 24.0, 20.0),
            0.0,
            None,
            Some((Color::rgba(0.0, 1.0, 0.0, 1.0), 2.0)),
        );
        // Clipped white square: only x in 72..88 is visible.
        b.push_clip(Rect::new(72.0, 8.0, 16.0, 24.0));
        b.fill_rect(Rect::new(64.0, 8.0, 24.0, 24.0), Color::WHITE);
        b.pop_clip();
        // Image, nearest filtered, one texel per 8x8 block.
        b.image(
            Rect::new(40.0, 36.0, 16.0, 16.0),
            [0.0, 0.0, 1.0, 1.0],
            Color::WHITE,
            self.image,
        );
        // External mesh (the egui path): a magenta rectangle cut by a scissor.
        let magenta = Color::rgba(1.0, 0.0, 1.0, 1.0).premultiplied_unorm8();
        let vertex = |x: f32, y: f32| MeshVertex {
            pos: [x, y],
            uv: [0.0, 0.0],
            color: magenta,
        };
        b.mesh(
            &[
                vertex(64.0, 36.0),
                vertex(92.0, 36.0),
                vertex(92.0, 56.0),
                vertex(64.0, 56.0),
            ],
            &[0, 1, 2, 0, 2, 3],
            None,
            Some(Rect::new(64.0, 36.0, 14.0, 20.0)),
        );
        // Yellow line, 3 px wide.
        b.line(
            [4.0, 60.0],
            [92.0, 60.0],
            3.0,
            Color::rgba(1.0, 1.0, 0.0, 1.0),
        );
    }

    fn render(&mut self, gpu: &Gpu, timer: Option<(&GpuTimer, u64)>) -> Result<Vec<u8>, GfxError> {
        self.resources.sync(gpu)?;
        self.target.ensure(gpu);
        self.record();
        self.batcher.prepare(gpu, &self.resources)?;
        let mut passes = PassList::new("scene");
        let batcher = &self.batcher;
        passes.pass(
            "draw",
            PassTarget::Offscreen(&self.target),
            Some(Color::BLACK),
            |pass| batcher.draw(pass),
        );
        passes.submit(gpu, timer)?;
        self.target.read_pixels(gpu)
    }
}

fn check_scene(pixels: &[u8]) {
    assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
    expect_pixel(pixels, 16, 16, [255, 0, 0, 255], "red square");
    expect_pixel(pixels, 2, 2, [128, 0, 0, 255], "half-transparent red");
    expect_pixel(pixels, 28, 4, BLACK, "background");
    // Rounded rectangle: centre filled, outermost corner cut away.
    expect_pixel(pixels, 44, 20, [0, 0, 255, 255], "rounded rectangle centre");
    expect_pixel(pixels, 32, 8, BLACK, "rounded rectangle cut corner");
    expect_pixel(
        pixels,
        44,
        8,
        [0, 0, 255, 255],
        "rounded rectangle top edge",
    );
    // Border: edge band green, interior untouched.
    expect_pixel(pixels, 9, 46, [0, 255, 0, 255], "border band");
    expect_pixel(pixels, 20, 46, BLACK, "border interior");
    // Clip: left of the clip stays black, inside is white, right of the quad is black.
    expect_pixel(pixels, 68, 16, BLACK, "outside the clip");
    expect_pixel(pixels, 80, 16, [255, 255, 255, 255], "inside the clip");
    expect_pixel(pixels, 90, 16, BLACK, "right of the clipped square");
    // Image texels.
    expect_pixel(pixels, 44, 40, [255, 0, 0, 255], "image top-left texel");
    expect_pixel(pixels, 52, 40, [0, 255, 0, 255], "image top-right texel");
    expect_pixel(pixels, 44, 48, [0, 0, 255, 255], "image bottom-left texel");
    expect_pixel(
        pixels,
        52,
        48,
        [255, 255, 255, 255],
        "image bottom-right texel",
    );
    // Mesh scissor.
    expect_pixel(
        pixels,
        70,
        46,
        [255, 0, 255, 255],
        "mesh inside the scissor",
    );
    expect_pixel(pixels, 85, 46, BLACK, "mesh outside the scissor");
    // Line.
    expect_pixel(pixels, 30, 59, [255, 255, 0, 255], "line upper row");
    expect_pixel(pixels, 30, 60, [255, 255, 0, 255], "line lower row");
    expect_pixel(pixels, 30, 56, BLACK, "above the line");
    expect_pixel(pixels, 30, 63, BLACK, "below the line");
}

#[test]
fn batcher_draws_a_known_scene() {
    let Some(gpu) = gpu_or_skip("batcher_draws_a_known_scene") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let pixels = scene.render(&gpu, None).expect("render");
    dump("scene", &pixels);
    check_scene(&pixels);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn next_frame_draws_after_a_device_loss() {
    let Some(mut gpu) = gpu_or_skip("next_frame_draws_after_a_device_loss") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    // A texture without a CPU copy: it must come back blank and be reported.
    let volatile = scene
        .resources
        .create_texture(
            &gpu,
            TextureDesc::new("volatile", 4, 4, FORMAT),
            Some(&[7; 64]),
        )
        .expect("volatile texture");
    let before = scene.render(&gpu, None).expect("first frame");
    check_scene(&before);
    assert_eq!(gpu.generation(), 0);

    gpu.simulate_loss();
    assert!(gpu.is_lost());
    assert!(gpu.lost_reason().is_some());
    // While the device is lost nothing submits.
    let mut passes = PassList::new("lost");
    passes.pass("p", PassTarget::Offscreen(&scene.target), None, |_| {});
    assert!(matches!(
        passes.submit(&gpu, None),
        Err(GfxError::DeviceLost(_))
    ));
    assert!(matches!(
        scene.render(&gpu, None),
        Err(GfxError::DeviceLost(_))
    ));

    gpu.recover(None).expect("recover");
    assert!(!gpu.is_lost());
    assert_eq!(gpu.generation(), 1);
    let report = scene.resources.sync(&gpu).expect("sync");
    assert!(report.rebuilt);
    assert_eq!(report.textures_lost_content, vec![volatile]);
    assert!(
        scene
            .resources
            .texture(volatile)
            .is_some_and(parva_gfx::TextureEntry::content_lost)
    );

    // The next frame draws the same scene; the retained image came back with its texels.
    let after = scene.render(&gpu, None).expect("frame after recovery");
    dump("scene_after_loss", &after);
    check_scene(&after);
    assert_eq!(after, before, "the frame after recovery is identical");
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn gpu_timer_reports_frame_times() {
    let Some(gpu) = gpu_or_skip("gpu_timer_reports_frame_times") else {
        return;
    };
    let Some(timer) = GpuTimer::new(&gpu) else {
        eprintln!("SKIP gpu_timer_reports_frame_times: adapter has no TIMESTAMP_QUERY");
        return;
    };
    let mut scene = Scene::new(&gpu);
    const FRAMES: u64 = 40;
    for tag in 0..FRAMES {
        scene.render(&gpu, Some((&timer, tag))).expect("frame");
        gpu.poll(false);
        timer.collect(&gpu);
    }
    timer.drain(&gpu);
    let tally = timer.tally();
    let results = timer.take_results();
    assert_eq!(tally.no_slot, 0);
    assert_eq!(tally.map_failed, 0);
    assert!(
        !results.is_empty(),
        "no frame time was measured; classes: {:?}",
        tally.measured
    );
    assert_eq!(results.len(), tally.ok());
    for time in &results {
        assert!(time.ms > 0.0 && time.ms < 1_000.0, "{time:?}");
        assert!(time.ticks.1 > time.ticks.0);
    }
    // Every pair that was read and rejected is accounted for, none was published.
    assert_eq!(
        tally.ok() + tally.rejected(),
        usize::try_from(FRAMES).expect("small")
    );
}

#[test]
fn a_two_pass_frame_is_timed_from_the_first_to_the_last_pass() {
    let Some(gpu) = gpu_or_skip("a_two_pass_frame_is_timed_from_the_first_to_the_last_pass") else {
        return;
    };
    let Some(timer) = GpuTimer::new(&gpu) else {
        eprintln!("SKIP two-pass timing: adapter has no TIMESTAMP_QUERY");
        return;
    };
    let target = OffscreenTarget::new(&gpu, "two pass", 8, 8, FORMAT).expect("target");
    for tag in 0..8 {
        let mut passes = PassList::new("two pass");
        passes.pass(
            "first",
            PassTarget::Offscreen(&target),
            Some(Color::BLACK),
            |_| {},
        );
        passes.pass("second", PassTarget::Offscreen(&target), None, |_| {});
        let submission = passes.submit(&gpu, Some((&timer, tag))).expect("submit");
        assert!(submission.timed);
        assert_eq!(submission.passes, 2);
    }
    timer.drain(&gpu);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
    let tally = timer.tally();
    assert_eq!(tally.ok() + tally.rejected(), 8, "{:?}", tally.measured);
}

/// Regression: a pass between the first and the last writes no stamp unless pass detail is on;
/// it must then carry no timestamp writes at all (wgpu rejects writes with neither index set and
/// drops the command buffer). With pass detail every pass writes its own pair.
#[test]
fn a_three_pass_frame_is_timed_with_and_without_pass_detail() {
    let Some(gpu) = gpu_or_skip("a_three_pass_frame_is_timed_with_and_without_pass_detail") else {
        return;
    };
    let Some(timer) = GpuTimer::new(&gpu) else {
        eprintln!("SKIP three-pass timing: adapter has no TIMESTAMP_QUERY");
        return;
    };
    let target = OffscreenTarget::new(&gpu, "three pass", 8, 8, FORMAT).expect("target");
    const FRAMES: u64 = 8;
    for detail in [false, true] {
        timer.set_pass_detail(detail);
        for frame in 0..FRAMES {
            let mut passes = PassList::new("three pass");
            passes.pass(
                "first",
                PassTarget::Offscreen(&target),
                Some(Color::BLACK),
                |_| {},
            );
            passes.pass("middle", PassTarget::Offscreen(&target), None, |_| {});
            passes.pass("last", PassTarget::Offscreen(&target), None, |_| {});
            let tag = u64::from(detail) * FRAMES + frame;
            let submission = passes.submit(&gpu, Some((&timer, tag))).expect("submit");
            assert!(submission.timed);
            assert_eq!(submission.passes, 3);
            gpu.poll(false);
            timer.collect(&gpu);
        }
        timer.drain(&gpu);
        assert_eq!(
            gpu.uncaptured_error_count(),
            0,
            "pass detail {detail}: {:?}",
            gpu.last_uncaptured_error()
        );
    }
    let tally = timer.tally();
    assert_eq!(
        tally.ok() + tally.rejected(),
        usize::try_from(2 * FRAMES).expect("small"),
        "{:?}",
        tally.measured
    );
    let results = timer.take_results();
    assert!(
        !results.is_empty(),
        "no frame time was measured; classes: {:?}",
        tally.measured
    );
    for time in &results {
        let split = time.passes.iter().filter(|p| p.is_some()).count();
        if time.tag < FRAMES {
            assert_eq!(split, 0, "no detail asked for: {time:?}");
        } else if split > 0 {
            // A split is all or nothing, spans the frame and keeps the pass order.
            assert_eq!(split, 3, "{time:?}");
            let first = time.passes[0].expect("first pass");
            let last = time.passes[2].expect("last pass");
            assert_eq!((first.0, last.1), time.ticks, "{time:?}");
            assert!(time.passes[3].is_none());
        }
    }
    eprintln!(
        "three-pass frames timed: {}, split: {}",
        results.len(),
        results.iter().filter(|t| t.passes[0].is_some()).count()
    );
}

#[test]
fn shader_errors_are_reported_not_panicked() {
    let Some(gpu) = gpu_or_skip("shader_errors_are_reported_not_panicked") else {
        return;
    };
    let broken = compile_wgsl(&gpu, "broken", "fn main( { not wgsl");
    assert!(
        matches!(&broken, Err(GfxError::Shader { label, .. }) if label == "broken"),
        "{:?}",
        broken.as_ref().err()
    );
    assert_eq!(gpu.uncaptured_error_count(), 0);

    let mut library = ShaderLibrary::new();
    library.register(
        "ok",
        ShaderSource::Embedded(
            "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }",
        ),
    );
    library.register("bad", ShaderSource::Embedded("this is not wgsl"));
    assert!(library.module(&gpu, "ok").is_ok());
    assert!(matches!(
        library.module(&gpu, "bad"),
        Err(GfxError::Shader { .. })
    ));
    assert!(matches!(
        library.module(&gpu, "missing"),
        Err(GfxError::Invalid(_))
    ));
}

#[test]
fn resource_handles_go_stale_when_destroyed() {
    let Some(gpu) = gpu_or_skip("resource_handles_go_stale_when_destroyed") else {
        return;
    };
    let mut resources = Resources::new();
    let desc = || TextureDesc::new("t", 2, 2, FORMAT).retained();
    let first = resources
        .create_texture(&gpu, desc(), Some(&[0; 16]))
        .expect("texture");
    assert!(resources.destroy_texture(first));
    assert!(!resources.destroy_texture(first));
    assert!(resources.texture(first).is_none());
    assert!(matches!(
        resources.write_texture(&gpu, first, (0, 0), (1, 1), &[0; 4]),
        Err(GfxError::InvalidHandle)
    ));
    // The slot is reused with a new generation; the old handle stays dead.
    let second = resources
        .create_texture(&gpu, desc(), None)
        .expect("texture");
    assert_ne!(first, second);
    assert!(resources.texture(first).is_none());
    assert!(resources.texture(second).is_some());
    // Partial writes update the CPU copy.
    resources
        .write_texture(&gpu, second, (1, 1), (1, 1), &[9, 8, 7, 6])
        .expect("write");
    let copy = resources
        .texture(second)
        .and_then(parva_gfx::TextureEntry::cpu_copy)
        .expect("cpu copy");
    assert_eq!(&copy[12..16], &[9, 8, 7, 6]);
    assert_eq!(&copy[..12], &[0; 12]);
    // Out-of-range and mis-sized writes are rejected.
    assert!(matches!(
        resources.write_texture(&gpu, second, (1, 1), (2, 2), &[0; 16]),
        Err(GfxError::Invalid(_))
    ));
    assert!(matches!(
        resources.write_texture(&gpu, second, (0, 0), (1, 1), &[0; 3]),
        Err(GfxError::Invalid(_))
    ));
    assert!(matches!(
        resources.create_texture(&gpu, TextureDesc::new("zero", 0, 4, FORMAT), None),
        Err(GfxError::Invalid(_))
    ));
}

#[test]
fn buffers_survive_a_device_loss_when_retained() {
    let Some(mut gpu) = gpu_or_skip("buffers_survive_a_device_loss_when_retained") else {
        return;
    };
    let mut resources = Resources::new();
    let buffer = resources
        .create_buffer(
            &gpu,
            parva_gfx::BufferDesc {
                label: "kept".into(),
                size: 16,
                usage: wgpu::BufferUsages::COPY_SRC,
                retain_cpu_copy: true,
            },
            Some(&[1, 2, 3, 4]),
        )
        .expect("buffer");
    let before = resources.buffer_version(buffer).expect("version");
    gpu.simulate_loss();
    gpu.recover(None).expect("recover");
    let report = resources.sync(&gpu).expect("sync");
    assert!(report.rebuilt && report.buffers_lost_content.is_empty());
    assert_ne!(resources.buffer_version(buffer), Some(before));
    // A second sync in the same generation is free.
    assert!(!resources.sync(&gpu).expect("sync").rebuilt);
}

#[test]
fn bind_group_cache_drops_dead_textures_and_survives_a_crowded_frame() {
    let Some(gpu) =
        gpu_or_skip("bind_group_cache_drops_dead_textures_and_survives_a_crowded_frame")
    else {
        return;
    };
    let mut resources = Resources::new();
    let mut batcher = Batcher2d::new(&gpu, FORMAT).expect("batcher");
    let target = OffscreenTarget::new(&gpu, "cache", 16, 16, FORMAT).expect("target");
    let textures: Vec<_> = (0..70)
        .map(|i| {
            resources
                .create_texture(
                    &gpu,
                    TextureDesc::new("crowd", 1, 1, FORMAT),
                    Some(&[i as u8, 0, 0, 255]),
                )
                .expect("texture")
        })
        .collect();
    let draw = |batcher: &mut Batcher2d, resources: &Resources, ids: &[parva_gfx::TextureId]| {
        batcher.begin(16, 16);
        for (n, id) in ids.iter().enumerate() {
            batcher.image(
                Rect::new((n % 16) as f32, (n / 16) as f32, 1.0, 1.0),
                [0.0, 0.0, 1.0, 1.0],
                Color::WHITE,
                *id,
            );
        }
        batcher.prepare(&gpu, resources).expect("prepare");
        let mut passes = PassList::new("cache");
        let b = &*batcher;
        passes.pass(
            "p",
            PassTarget::Offscreen(&target),
            Some(Color::BLACK),
            |pass| {
                b.draw(pass);
            },
        );
        passes.submit(&gpu, None).expect("submit");
    };
    // More than 64 distinct textures in one frame: nothing is thrown away between frames.
    draw(&mut batcher, &resources, &textures);
    assert_eq!(batcher.cached_bind_groups(), 70);
    draw(&mut batcher, &resources, &textures);
    assert_eq!(batcher.cached_bind_groups(), 70);

    // Destroyed textures lose their bind group at the next prepare, so the GPU can free them.
    for id in &textures[..30] {
        assert!(resources.destroy_texture(*id));
    }
    draw(&mut batcher, &resources, &textures[30..]);
    assert_eq!(batcher.cached_bind_groups(), 40);

    // Textures nothing draws any more are dropped after a few idle frames.
    for _ in 0..10 {
        draw(&mut batcher, &resources, &textures[30..31]);
    }
    assert_eq!(batcher.cached_bind_groups(), 1);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn ensure_built_keeps_the_report_for_the_next_sync() {
    let Some(mut gpu) = gpu_or_skip("ensure_built_keeps_the_report_for_the_next_sync") else {
        return;
    };
    let mut resources = Resources::new();
    let id = resources
        .create_texture(
            &gpu,
            TextureDesc::new("plain", 2, 2, FORMAT),
            Some(&[1; 16]),
        )
        .expect("texture");
    gpu.simulate_loss();
    gpu.recover(None).expect("recover");
    resources.ensure_built(&gpu).expect("ensure_built");
    let report = resources.sync(&gpu).expect("sync");
    assert!(report.rebuilt);
    assert_eq!(report.textures_lost_content, vec![id]);
    assert!(
        !resources.sync(&gpu).expect("sync").rebuilt,
        "the report is delivered once"
    );
}

/// The batcher's own WGSL with the fill colour's red and blue swapped: a red rectangle turns
/// blue and a blue one red, everything else (glyphs, images, meshes) is untouched.
fn swapped_quad_shader() -> String {
    let original = include_str!("../src/shaders/quad.wgsl");
    let swapped = original.replace(
        "let fill = vec4<f32>(in.color.rgb * in.color.a, in.color.a);",
        "let fill = vec4<f32>(in.color.bgr * in.color.a, in.color.a);",
    );
    assert_ne!(swapped, original, "the fill line moved; update this test");
    swapped
}

#[test]
fn a_reloaded_shader_draws_the_next_frame_and_a_broken_one_changes_nothing() {
    let Some(gpu) = gpu_or_skip("a_reloaded_shader_draws_the_next_frame") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let before = scene.render(&gpu, None).expect("first frame");
    check_scene(&before);

    // New text: the very next frame shows it.
    scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, &swapped_quad_shader())
        .expect("reload");
    let swapped = scene.render(&gpu, None).expect("frame after reload");
    expect_pixel(&swapped, 16, 16, [0, 0, 255, 255], "red square is now blue");
    expect_pixel(&swapped, 44, 20, [255, 0, 0, 255], "blue box is now red");
    // Parts the edit does not touch stay put.
    expect_pixel(&swapped, 44, 40, [255, 0, 0, 255], "image texel");
    expect_pixel(&swapped, 30, 59, [255, 255, 0, 255], "line");

    // Text that does not compile: an error, and the last good shader keeps drawing.
    let error = scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, "fn main( { not wgsl")
        .expect_err("broken text");
    assert!(
        matches!(&error, GfxError::Shader { label, .. } if label == QUAD_SHADER),
        "{error:?}"
    );
    assert_eq!(scene.render(&gpu, None).expect("frame"), swapped);

    // Text that compiles but cannot make the pipelines (no `fs_quad`): same.
    let renamed = swapped_quad_shader().replace("fn fs_quad(", "fn fs_quad_renamed(");
    let error = scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, &renamed)
        .expect_err("pipelines cannot be built");
    assert!(matches!(error, GfxError::Shader { .. }), "{error:?}");
    assert_eq!(scene.render(&gpu, None).expect("frame"), swapped);

    // An unknown name is refused without touching anything.
    assert!(matches!(
        scene.batcher.reload_shader(&gpu, "nope", "x"),
        Err(GfxError::Invalid(_))
    ));

    // The original text comes back the same way.
    scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, include_str!("../src/shaders/quad.wgsl"))
        .expect("reload the original");
    assert_eq!(scene.render(&gpu, None).expect("frame"), before);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn a_reloaded_shader_survives_a_device_loss() {
    let Some(mut gpu) = gpu_or_skip("a_reloaded_shader_survives_a_device_loss") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    scene.render(&gpu, None).expect("first frame");
    scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, &swapped_quad_shader())
        .expect("reload");
    gpu.simulate_loss();
    gpu.recover(None).expect("recover");
    scene.resources.sync(&gpu).expect("sync");
    let after = scene.render(&gpu, None).expect("frame after recovery");
    expect_pixel(
        &after,
        16,
        16,
        [0, 0, 255, 255],
        "still the reloaded shader",
    );
}

#[test]
fn the_library_keeps_the_old_module_when_a_reload_fails() {
    let Some(gpu) = gpu_or_skip("the_library_keeps_the_old_module_when_a_reload_fails") else {
        return;
    };
    let vertex = |value: f32| {
        format!(
            "@vertex fn vs() -> @builtin(position) vec4<f32> {{ return vec4<f32>({value:?}); }}"
        )
    };
    let mut library = ShaderLibrary::new();
    library.register(
        "m",
        ShaderSource::Embedded(
            "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }",
        ),
    );
    assert!(library.module(&gpu, "m").is_ok());

    library
        .reload(&gpu, "m", &vertex(1.0))
        .expect("good reload");
    assert!(library.module(&gpu, "m").is_ok());
    assert!(matches!(
        library.reload(&gpu, "m", "garbage"),
        Err(GfxError::Shader { .. })
    ));
    assert!(library.module(&gpu, "m").is_ok(), "the old module stays");
    assert!(matches!(
        library.reload(&gpu, "unknown", &vertex(2.0)),
        Err(GfxError::Invalid(_))
    ));
    // A failing check refuses the reload, too.
    let refused = library.reload_checked(&gpu, "m", &vertex(3.0), |_| {
        Err(GfxError::Invalid("no".to_owned()))
    });
    assert!(matches!(refused, Err(GfxError::Invalid(_))));
    assert!(library.module(&gpu, "m").is_ok());
    assert_eq!(gpu.uncaptured_error_count(), 0);
}

#[test]
fn a_captured_frame_matches_the_read_back_and_round_trips_through_png() {
    let Some(gpu) = gpu_or_skip("a_captured_frame_matches_the_read_back") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let pixels = scene.render(&gpu, None).expect("frame");
    let image = capture::read_texture(&gpu, scene.target.texture()).expect("capture");
    assert_eq!((image.width(), image.height()), (WIDTH, HEIGHT));
    assert_eq!(image.rgba(), &pixels[..]);

    let mut bytes = Vec::new();
    capture::encode_png(&image, &mut bytes).expect("encode");
    let decoded = capture::decode_png(&bytes).expect("decode");
    assert_eq!(decoded, image);
    let diff = capture::compare(&image, &decoded, Tolerance::EXACT).expect("compare");
    assert!(diff.passed && diff.differing == 0);
}

#[test]
fn capture_swizzles_bgra_and_refuses_what_it_cannot_read() {
    let Some(gpu) = gpu_or_skip("capture_swizzles_bgra") else {
        return;
    };
    let make = |format: wgpu::TextureFormat, usage: wgpu::TextureUsages| {
        gpu.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("capture test"),
            size: wgpu::Extent3d {
                width: 5,
                height: 3,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    };
    // A 5-pixel row is 20 bytes, so the GPU copy pads it; the image must come back unpadded.
    let bgra = make(
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let view = bgra.create_view(&wgpu::TextureViewDescriptor::default());
    let mut passes = PassList::new("bgra");
    passes.pass(
        "clear",
        PassTarget::View(&view),
        Some(Color::rgba(1.0, 0.0, 0.0, 1.0)),
        |_| {},
    );
    passes.submit(&gpu, None).expect("submit");
    let image = capture::read_texture(&gpu, &bgra).expect("capture");
    assert_eq!((image.width(), image.height()), (5, 3));
    for (x, y) in [(0, 0), (4, 2), (2, 1)] {
        assert_eq!(image.pixel(x, y), Some([255, 0, 0, 255]), "({x}, {y})");
    }

    let no_copy = make(
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    assert!(matches!(
        capture::read_texture(&gpu, &no_copy),
        Err(GfxError::Invalid(_))
    ));
    let float = make(
        wgpu::TextureFormat::Rgba16Float,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    assert!(matches!(
        capture::read_texture(&gpu, &float),
        Err(GfxError::Invalid(_))
    ));
    assert_eq!(gpu.uncaptured_error_count(), 0);
}

#[test]
fn a_changed_frame_is_caught_by_the_comparator() {
    let Some(gpu) = gpu_or_skip("a_changed_frame_is_caught_by_the_comparator") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let reference: Image = {
        scene.render(&gpu, None).expect("frame");
        capture::read_texture(&gpu, scene.target.texture()).expect("capture")
    };
    scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, &swapped_quad_shader())
        .expect("reload");
    scene.render(&gpu, None).expect("frame");
    let changed = capture::read_texture(&gpu, scene.target.texture()).expect("capture");
    let diff = capture::compare(&reference, &changed, Tolerance::DEFAULT).expect("compare");
    // The red square alone is 16 x 16 pixels, all of them hard.
    assert!(diff.hard >= 256, "{} hard pixels", diff.hard);
    assert!(!diff.passed);
    assert_eq!(diff.diff_image.pixel(16, 16), Some([255, 0, 0, 255]));
}

#[test]
fn a_reload_right_after_a_device_loss_still_refuses_a_text_that_cannot_make_the_pipelines() {
    let Some(mut gpu) = gpu_or_skip("a_reload_right_after_a_device_loss") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    scene.render(&gpu, None).expect("first frame");
    gpu.simulate_loss();
    gpu.recover(None).expect("recover");
    // The batcher still holds the state of the old device: no `prepare` has run since.
    let renamed = swapped_quad_shader().replace("fn fs_mesh(", "fn fs_mesh_renamed(");
    let error = scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, &renamed)
        .expect_err("pipelines cannot be built");
    assert!(matches!(error, GfxError::Shader { .. }), "{error:?}");
    // The refused text was not kept: the next frame draws the original shader.
    scene.resources.sync(&gpu).expect("sync");
    let after = scene.render(&gpu, None).expect("frame after recovery");
    check_scene(&after);
    // A good text in the same window is accepted and kept.
    gpu.simulate_loss();
    gpu.recover(None).expect("recover again");
    scene
        .batcher
        .reload_shader(&gpu, QUAD_SHADER, &swapped_quad_shader())
        .expect("reload");
    scene.resources.sync(&gpu).expect("sync");
    let swapped = scene.render(&gpu, None).expect("frame");
    expect_pixel(&swapped, 16, 16, [0, 0, 255, 255], "reloaded shader");
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn a_reload_binds_a_file_entry_to_the_text() {
    let Some(gpu) = gpu_or_skip("a_reload_binds_a_file_entry_to_the_text") else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("parva_gfx-reload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("m.wgsl");
    let vertex = |value: f32| {
        format!(
            "@vertex fn vs() -> @builtin(position) vec4<f32> {{ return vec4<f32>({value:?}); }}"
        )
    };
    std::fs::write(&path, vertex(0.0)).expect("write");
    let mut library = ShaderLibrary::new();
    library.register("m", ShaderSource::File(path.clone()));
    assert!(library.module(&gpu, "m").is_ok());

    // The text takes over the entry; a file that goes bad afterwards no longer matters...
    library.reload(&gpu, "m", &vertex(1.0)).expect("reload");
    std::fs::write(&path, "not wgsl").expect("write");
    library.invalidate("m");
    assert!(
        library.module(&gpu, "m").is_ok(),
        "built from the reloaded text"
    );
    // ...until the entry is registered from the file again.
    library.register("m", ShaderSource::File(path.clone()));
    assert!(matches!(
        library.module(&gpu, "m"),
        Err(GfxError::Shader { .. })
    ));
    std::fs::remove_dir_all(&dir).expect("clean up");
}
