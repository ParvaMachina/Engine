//! Offscreen rendering of the `tiny` map (lavapipe in the container).
//!
//! Without a usable adapter the tests skip with a message; `PARVA_REQUIRE_GPU=1` turns a missing
//! adapter into a failure. The label test also needs a system font (`PARVA_REQUIRE_FONTS=1`).
//! `PARVA_DUMP_DIR=<dir>` writes the rendered frames as PNG files.

mod common;

use common::{ALPHA, BETA, DELTA, GAMMA, ICE, NORTH_SEA, tiny_map};
use parva_gfx::wgpu;
use parva_gfx::{
    Batcher2d, GfxError, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Resources,
};
use parva_map::ProvinceId;
use parva_map_render::{
    Camera, FrameStats, LabelLayer, LabelStyle, MapFrame, MapMode, MapRenderError, MapRenderer,
    MapTheme, ProvinceFacts, Viewport, owner_color,
};
use parva_text::{DEFAULT_ATLAS_SIZE, GlyphAtlas, TextSystem};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// The tiny map at 8 screen pixels per map pixel fills exactly 96 x 48.
const WIDTH: u32 = 96;
const HEIGHT: u32 = 48;
const SCALE: f64 = 8.0;

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

fn gpu_or_skip(test: &str) -> Option<Gpu> {
    match Gpu::new(GpuConfig::default()) {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {error}"
            );
            eprintln!("SKIP {test}: no GPU adapter ({error})");
            None
        }
    }
}

fn dump(name: &str, pixels: &[u8], width: u32, height: u32) {
    let Some(dir) = std::env::var_os("PARVA_DUMP_DIR") else {
        return;
    };
    let path = std::path::Path::new(&dir).join(format!("{name}.png"));
    let file = std::fs::File::create(&path).expect("create dump file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header");
    writer.write_image_data(pixels).expect("png data");
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

fn close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(a, e)| a.abs_diff(e) <= tolerance)
}

/// How many pixels differ between two frames of the same size.
fn differing(a: &[u8], b: &[u8]) -> usize {
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| p != q)
        .count()
}

fn frame(camera: Camera, width: u32, height: u32, draw_borders: bool) -> MapFrame {
    MapFrame {
        camera,
        viewport: (width, height),
        dpi: 1.0,
        draw_borders,
    }
}

/// The camera that shows the whole tiny map in 96 x 48.
fn whole_map_camera() -> Camera {
    let map = tiny_map();
    let mut camera = Camera::new(map.size());
    camera.center_x = 6.0;
    camera.center_y = 3.0;
    camera.scale = SCALE;
    camera.normalize(Viewport::new(WIDTH, HEIGHT));
    camera
}

/// Screen pixel in the middle of map pixel `(x, y)`.
fn centre_of(x: u32, y: u32) -> (u32, u32) {
    (x * SCALE as u32 + 4, y * SCALE as u32 + 4)
}

struct Scene {
    renderer: MapRenderer,
    target: OffscreenTarget,
}

impl Scene {
    fn new(gpu: &Gpu) -> Self {
        let mut renderer =
            MapRenderer::new(tiny_map(), MapTheme::default(), FORMAT).expect("renderer");
        let owners = [(ALPHA, 1), (BETA, 2), (GAMMA, 3), (DELTA, 4)];
        renderer
            .update_provinces(owners.map(|(id, owner)| (id, ProvinceFacts { owner, value: 0 })))
            .expect("owners");
        Self {
            renderer,
            target: OffscreenTarget::new(gpu, "map", WIDTH, HEIGHT, FORMAT).expect("target"),
        }
    }

    fn render(
        &mut self,
        gpu: &Gpu,
        camera: Camera,
        borders: bool,
    ) -> Result<(FrameStats, Vec<u8>), MapRenderError> {
        self.target.ensure(gpu);
        let (stats, _) = self.renderer.render(
            gpu,
            PassTarget::Offscreen(&self.target),
            &frame(camera, WIDTH, HEIGHT, borders),
            None,
        )?;
        let pixels = self.target.read_pixels(gpu)?;
        Ok((stats, pixels))
    }

    fn colour_at(&self, pixels: &[u8], map_x: u32, map_y: u32) -> [u8; 4] {
        let (sx, sy) = centre_of(map_x, map_y);
        pixel(pixels, WIDTH, sx, sy)
    }
}

#[test]
fn tiny_map_is_drawn_with_fill_and_borders() {
    let Some(gpu) = gpu_or_skip("tiny_map_is_drawn_with_fill_and_borders") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let camera = whole_map_camera();
    let (stats, with_borders) = scene.render(&gpu, camera, true).expect("frame");
    let (_, fill_only) = scene.render(&gpu, camera, false).expect("fill only");
    dump("tiny_political", &with_borders, WIDTH, HEIGHT);

    assert!(stats.rebuilt, "the first frame builds the GPU state");
    assert!(stats.segments_drawn > 0 && stats.draw_calls > 0);
    // Every province interior is its palette colour.
    for (id, (mx, my)) in [
        (ALPHA, (0, 1)),
        (BETA, (4, 2)),
        (GAMMA, (8, 4)),
        (DELTA, (10, 2)),
        (NORTH_SEA, (5, 0)),
        (ICE, (5, 5)),
    ] {
        let expected = scene.renderer.province_color(id).expect("colour");
        let actual = scene.colour_at(&fill_only, mx, my);
        assert!(
            close(actual, expected, 1),
            "province {id:?}: {actual:?} vs palette {expected:?}"
        );
        assert_eq!(scene.colour_at(&with_borders, mx, my), actual, "{id:?}");
    }
    let border_pixels = differing(&with_borders, &fill_only);
    assert!(border_pixels > 0, "no border pixel was drawn");
    // The border between alpha (owner 1) and beta (owner 2) at map x = 3 is a country border:
    // it covers the pixel on the line itself.
    assert_ne!(
        pixel(&with_borders, WIDTH, 24, 20),
        pixel(&fill_only, WIDTH, 24, 20)
    );
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn ownership_change_shows_in_the_next_frame_and_touches_only_what_changed() {
    let Some(gpu) = gpu_or_skip("ownership_change_shows_in_the_next_frame") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let camera = whole_map_camera();
    let (_, before) = scene.render(&gpu, camera, true).expect("first frame");
    let (steady, again) = scene.render(&gpu, camera, true).expect("steady frame");
    assert_eq!(before, again);
    assert_eq!(
        (steady.palette_writes, steady.style_writes, steady.rebuilt),
        (0, 0, false),
        "an unchanged frame uploads nothing"
    );

    // Beta (owner 2) changes hands to owner 1, alpha's owner.
    let changed = scene
        .renderer
        .update_province(BETA, ProvinceFacts { owner: 1, value: 0 })
        .expect("update");
    assert!(changed);
    let (stats, after) = scene.render(&gpu, camera, true).expect("next frame");
    dump("tiny_after_ownership_change", &after, WIDTH, HEIGHT);

    // One palette upload (one row) and one style upload, no rebuild.
    assert_eq!(stats.palette_writes, 1);
    assert_eq!(stats.palette_rows, 1);
    assert_eq!(stats.style_writes, 1);
    assert!(!stats.rebuilt);

    // The province's pixels have the new colour in the very next frame...
    let new_colour = owner_color(1);
    let old_colour = owner_color(2);
    for (mx, my) in [(3, 1), (4, 2), (5, 4)] {
        assert!(close(scene.colour_at(&before, mx, my), old_colour, 1));
        assert!(
            close(scene.colour_at(&after, mx, my), new_colour, 1),
            "beta pixel ({mx}, {my}) is {:?}, expected {new_colour:?}",
            scene.colour_at(&after, mx, my)
        );
    }
    // ...the others are untouched...
    for (mx, my) in [(0, 1), (8, 4), (10, 2), (5, 0)] {
        assert_eq!(
            scene.colour_at(&before, mx, my),
            scene.colour_at(&after, mx, my)
        );
    }
    // ...and the alpha-beta border stopped being a country border (it has the same owner now),
    // so its line pixels changed too.
    assert_ne!(pixel(&before, WIDTH, 24, 20), pixel(&after, WIDTH, 24, 20));
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn a_mode_switch_completes_in_one_frame() {
    let Some(gpu) = gpu_or_skip("a_mode_switch_completes_in_one_frame") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let values = [(ALPHA, 0), (BETA, 40), (GAMMA, 100), (DELTA, 250)];
    scene
        .renderer
        .update_provinces(values.map(|(id, value)| {
            (
                id,
                ProvinceFacts {
                    owner: id.0.into(),
                    value,
                },
            )
        }))
        .expect("values");
    let camera = whole_map_camera();
    let (_, political) = scene.render(&gpu, camera, true).expect("political");

    scene.renderer.set_mode(MapMode::Data { max: 100 });
    let (stats, data) = scene.render(&gpu, camera, true).expect("data");
    dump("tiny_data_mode", &data, WIDTH, HEIGHT);
    assert_eq!(
        stats.palette_writes, 1,
        "one palette upload for the whole switch"
    );
    assert_eq!(stats.style_writes, 0, "borders are not touched by a mode");
    assert!(!stats.rebuilt);

    // Every land province is on the ramp in the same frame; water keeps its colour.
    let ramp: Vec<[u8; 4]> = [ALPHA, BETA, GAMMA, DELTA]
        .map(|id| scene.renderer.province_color(id).expect("colour"))
        .to_vec();
    for (id, (mx, my)) in [
        (ALPHA, (0, 1)),
        (BETA, (4, 2)),
        (GAMMA, (8, 4)),
        (DELTA, (10, 2)),
    ] {
        let expected = scene.renderer.province_color(id).expect("colour");
        assert!(close(scene.colour_at(&data, mx, my), expected, 1), "{id:?}");
        assert_ne!(
            scene.colour_at(&data, mx, my),
            scene.colour_at(&political, mx, my),
            "{id:?} still has its owner colour"
        );
    }
    // Values 100 and 250 both clamp to the top of the ramp; 0 is the bottom; 40 is between.
    assert_eq!(ramp[2], ramp[3]);
    assert_eq!(ramp[0], scene.renderer.theme().modes.ramp_low);
    assert_eq!(ramp[2], scene.renderer.theme().modes.ramp_high);
    assert!(ramp[1][0] > ramp[0][0] && ramp[1][0] < ramp[2][0]);
    assert_eq!(
        scene.colour_at(&data, 5, 0),
        scene.colour_at(&political, 5, 0),
        "the sea does not follow the mode"
    );

    // And back, again in one frame.
    scene.renderer.set_mode(MapMode::Political);
    let (back, restored) = scene.render(&gpu, camera, true).expect("political again");
    assert_eq!(back.palette_writes, 1);
    assert_eq!(restored, political);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn selection_highlights_the_province() {
    let Some(gpu) = gpu_or_skip("selection_highlights_the_province") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let camera = whole_map_camera();
    let (_, plain) = scene.render(&gpu, camera, false).expect("plain");
    scene.renderer.select(Some(BETA));
    let (stats, selected) = scene.render(&gpu, camera, false).expect("selected");
    assert_eq!(
        (stats.palette_writes, stats.style_writes),
        (0, 0),
        "selection is a uniform, not an upload"
    );
    let base = scene.colour_at(&plain, 4, 2);
    let expected = base.map(|c| (f32::from(c) * 0.6 + 255.0 * 0.4 + 0.5) as u8);
    assert!(
        close(
            scene.colour_at(&selected, 4, 2),
            [expected[0], expected[1], expected[2], 255],
            2
        ),
        "selected pixel {:?}, expected about {expected:?}",
        scene.colour_at(&selected, 4, 2)
    );
    assert_eq!(
        scene.colour_at(&plain, 8, 4),
        scene.colour_at(&selected, 8, 4)
    );
    scene.renderer.select(None);
    let (_, cleared) = scene.render(&gpu, camera, false).expect("cleared");
    assert_eq!(plain, cleared);
}

#[test]
fn the_map_wraps_across_the_seam() {
    let Some(gpu) = gpu_or_skip("the_map_wraps_across_the_seam") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    // The seam (map x = 0) is in the middle of the screen: delta (x = 10, 11) shows to its left.
    let mut camera = whole_map_camera();
    camera.center_x = 0.0;
    camera.normalize(Viewport::new(WIDTH, HEIGHT));
    let (_, with_borders) = scene.render(&gpu, camera, true).expect("frame");
    let (_, fill_only) = scene.render(&gpu, camera, false).expect("fill only");
    dump("tiny_wrapped", &with_borders, WIDTH, HEIGHT);

    let delta = scene.renderer.province_color(DELTA).expect("delta");
    let alpha = scene.renderer.province_color(ALPHA).expect("alpha");
    let gamma = scene.renderer.province_color(GAMMA).expect("gamma");
    let y = 20;
    assert!(
        close(pixel(&fill_only, WIDTH, 44, y), delta, 1),
        "left of the seam"
    );
    assert!(
        close(pixel(&fill_only, WIDTH, 52, y), alpha, 1),
        "right of the seam"
    );
    assert!(
        close(pixel(&fill_only, WIDTH, 28, y), gamma, 1),
        "three pixels left"
    );
    // The delta/alpha border is on the seam line (screen x = 48) and is drawn there.
    assert_ne!(
        pixel(&with_borders, WIDTH, 48, y),
        pixel(&fill_only, WIDTH, 48, y),
        "the seam border is missing"
    );
    // Moving by exactly one map width gives the same picture.
    let mut shifted = camera;
    shifted.center_x += 12.0;
    let (_, again) = scene.render(&gpu, shifted, true).expect("shifted");
    assert_eq!(with_borders, again);
}

#[test]
fn a_wide_view_draws_several_copies_of_the_map() {
    let Some(gpu) = gpu_or_skip("a_wide_view_draws_several_copies_of_the_map") else {
        return;
    };
    let mut renderer = MapRenderer::new(tiny_map(), MapTheme::default(), FORMAT).expect("renderer");
    renderer
        .update_province(ALPHA, ProvinceFacts { owner: 1, value: 0 })
        .expect("alpha");
    // 2.5 map widths across: the camera sees copies -1, 0 and 1.
    let (width, height) = (240, 48);
    let target = OffscreenTarget::new(&gpu, "wide", width, height, FORMAT).expect("target");
    let mut camera = whole_map_camera();
    camera.normalize(Viewport::new(width, height));
    let render = |renderer: &mut MapRenderer, borders| {
        renderer
            .render(
                &gpu,
                PassTarget::Offscreen(&target),
                &frame(camera, width, height, borders),
                None,
            )
            .expect("render");
        target.read_pixels(&gpu).expect("pixels")
    };
    let with_borders = render(&mut renderer, true);
    let fill_only = render(&mut renderer, false);
    dump("tiny_wide", &with_borders, width, height);
    // The view is [-9, 21] in map pixels: alpha (map x 0..2) shows at screen 72.. and 168..,
    // delta (map x 10..11) at 56.. and 152..; every copy has the same colours.
    let alpha = renderer.province_color(ALPHA).expect("alpha");
    let delta = renderer.province_color(DELTA).expect("delta");
    for x in [76, 172] {
        assert!(
            close(pixel(&fill_only, width, x, 12), alpha, 1),
            "alpha at x = {x}"
        );
    }
    for x in [60, 156] {
        assert!(
            close(pixel(&fill_only, width, x, 12), delta, 1),
            "delta at x = {x}"
        );
    }
    // The seam borders (screen x = 72 and 168) are drawn in both copies.
    for x in [72, 168] {
        assert_ne!(
            pixel(&with_borders, width, x, 20),
            pixel(&fill_only, width, x, 20),
            "no seam border at x = {x}"
        );
    }
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn the_next_frame_draws_after_a_device_loss() {
    let Some(mut gpu) = gpu_or_skip("the_next_frame_draws_after_a_device_loss") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let camera = whole_map_camera();
    let (_, before) = scene.render(&gpu, camera, true).expect("frame");

    gpu.simulate_loss();
    let lost = scene.render(&gpu, camera, true);
    assert!(
        matches!(lost, Err(MapRenderError::Gfx(GfxError::DeviceLost(_)))),
        "a lost device must be an error, not a panic"
    );
    gpu.recover(None).expect("recover");
    // A change made while the device was gone survives the rebuild too.
    scene
        .renderer
        .update_province(GAMMA, ProvinceFacts { owner: 9, value: 0 })
        .expect("update");
    let (stats, after) = scene
        .render(&gpu, camera, true)
        .expect("frame after recovery");
    assert!(stats.rebuilt, "the GPU state is rebuilt for the new device");
    assert_eq!(scene.colour_at(&after, 8, 4)[..3], owner_color(9)[..3]);
    assert_eq!(
        scene.colour_at(&after, 4, 2),
        scene.colour_at(&before, 4, 2)
    );
    assert_eq!(
        scene.colour_at(&after, 0, 1),
        scene.colour_at(&before, 0, 1)
    );
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn unknown_provinces_are_an_error_not_a_panic() {
    let mut renderer = MapRenderer::new(tiny_map(), MapTheme::default(), FORMAT).expect("renderer");
    let result = renderer.update_province(ProvinceId(999), ProvinceFacts::default());
    assert!(matches!(result, Err(MapRenderError::UnknownProvince(999))));
    assert_eq!(renderer.facts(ProvinceId(999)), None);
}

#[test]
fn labels_are_placed_by_zoom_and_drawn_as_glyphs() {
    let test = "labels_are_placed_by_zoom_and_drawn_as_glyphs";
    let Some(gpu) = gpu_or_skip(test) else {
        return;
    };
    let mut text = TextSystem::new();
    if text.fonts.family_count() == 0 {
        assert!(
            !env_is_one("PARVA_REQUIRE_FONTS"),
            "PARVA_REQUIRE_FONTS=1 but no font is installed"
        );
        eprintln!("SKIP {test}: no system fonts");
        return;
    }
    let map = tiny_map();
    let layers = LabelLayer::new(&map, LabelStyle::default());
    let mut camera = Camera::new(map.size());

    // Zoomed out, a province is a few pixels wide: no label fits.
    let small = Viewport::new(96, 48);
    camera.fit(small);
    assert!(
        layers
            .place(&map, &mut text, &camera, small, 1.0)
            .is_empty()
    );

    // Zoomed in (16 px per map pixel) the land provinces that fit are labelled; water and ice
    // are not (no text), and labels never overlap.
    let (width, height) = (192u32, 96u32);
    let big = Viewport::new(width, height);
    camera.center_x = 6.0;
    camera.center_y = 3.0;
    camera.scale = 16.0;
    camera.normalize(big);
    let placed = layers.place(&map, &mut text, &camera, big, 1.0);
    assert!(!placed.is_empty(), "no label at 16x zoom");
    let provinces: Vec<ProvinceId> = placed.iter().map(|l| l.province).collect();
    assert!(provinces.contains(&BETA), "{provinces:?}");
    assert!(!provinces.contains(&NORTH_SEA) && !provinces.contains(&ICE));
    for (i, a) in placed.iter().enumerate() {
        for b in &placed[i + 1..] {
            let apart = a.x + a.width <= b.x
                || b.x + b.width <= a.x
                || a.y + a.height <= b.y
                || b.y + b.height <= a.y;
            assert!(apart, "labels {a:?} and {b:?} overlap");
        }
    }

    // Drawn: the glyph pass changes pixels over the map.
    let mut renderer =
        MapRenderer::new(map.clone(), MapTheme::default(), FORMAT).expect("renderer");
    renderer
        .update_province(BETA, ProvinceFacts { owner: 2, value: 0 })
        .expect("owner");
    let target = OffscreenTarget::new(&gpu, "labels", width, height, FORMAT).expect("target");
    let map_frame = frame(camera, width, height, true);
    renderer
        .render(&gpu, PassTarget::Offscreen(&target), &map_frame, None)
        .expect("map");
    let map_only = target.read_pixels(&gpu).expect("pixels");

    let mut resources = Resources::new();
    let mut atlas = GlyphAtlas::new(&gpu, &mut resources, DEFAULT_ATLAS_SIZE).expect("atlas");
    let mut batcher = Batcher2d::new(&gpu, FORMAT).expect("batcher");
    resources.sync(&gpu).expect("sync");
    batcher.begin(width, height);
    layers
        .draw(
            &placed,
            &gpu,
            &mut resources,
            &mut atlas,
            &mut text,
            1.0,
            &mut batcher,
        )
        .expect("labels");
    assert!(!batcher.instances().is_empty(), "no glyph was queued");
    batcher.prepare(&gpu, &resources).expect("prepare");
    let batcher = &batcher;
    let mut passes = PassList::new("labels");
    passes.pass(
        "labels",
        PassTarget::Offscreen(&target),
        None,
        move |pass| {
            batcher.draw(pass);
        },
    );
    passes.submit(&gpu, None).expect("submit");
    let labelled = target.read_pixels(&gpu).expect("pixels");
    dump("tiny_labels", &labelled, width, height);
    assert!(
        differing(&map_only, &labelled) > 50,
        "labels left no pixels"
    );
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}
