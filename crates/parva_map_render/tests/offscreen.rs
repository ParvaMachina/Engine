//! Offscreen rendering of the `tiny` map (lavapipe in the container).
//!
//! Without a usable adapter the tests skip with a message; `PARVA_REQUIRE_GPU=1` turns a missing
//! adapter into a failure. The label test also needs a system font (`PARVA_REQUIRE_FONTS=1`).
//! `PARVA_DUMP_DIR=<dir>` writes the rendered frames as PNG files.

mod common;

use common::{ALPHA, BETA, CHANNEL, DELTA, GAMMA, ICE, ISLET, NORTH_SEA, tiny_map};
use parva_gfx::capture::{self, Tolerance};
use parva_gfx::wgpu;
use parva_gfx::{
    Batcher2d, GfxError, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Resources,
};
use parva_map::ProvinceId;
use parva_map_render::export::{
    ExportError, ExportRequest, MAX_EXPORT_SIDE, MapRegion, export, export_png,
};
use parva_map_render::{
    BORDER_SHADER, Camera, FrameStats, LabelLayer, LabelLevel, LabelStyle, MAP_SHADER, MapFrame,
    MapLabelStyle, MapLabels, MapMode, MapRenderError, MapRenderer, MapTheme, ProvinceFacts,
    Viewport, debug_color, owner_color,
};
use parva_text::{DEFAULT_ATLAS_SIZE, GlyphAtlas, GlyphPose, TextStyle, TextSystem};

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

/// Every province of the tiny map with a map pixel inside it.
const ALL_PROVINCES: [(ProvinceId, (u32, u32)); 8] = [
    (ALPHA, (0, 1)),
    (BETA, (4, 2)),
    (GAMMA, (8, 4)),
    (DELTA, (10, 2)),
    (NORTH_SEA, (5, 0)),
    (ISLET, (1, 3)),
    (ICE, (5, 5)),
    (CHANNEL, (6, 2)),
];

#[test]
fn debug_mode_gives_every_province_the_colour_of_its_column_value() {
    let Some(gpu) = gpu_or_skip("debug_mode_gives_every_province_a_colour") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let camera = whole_map_camera();
    let (_, political) = scene.render(&gpu, camera, true).expect("political");

    // The host maps a column to numbers: water and ice carry values too; the islet's cell is 0.
    let column = [
        (ALPHA, 3),
        (BETA, 3),
        (GAMMA, 17),
        (DELTA, 2),
        (NORTH_SEA, 5),
        (ISLET, 0),
        (ICE, 1),
        (CHANNEL, 9),
    ];
    let changed = scene.renderer.update_values(column).expect("values");
    assert_eq!(changed, 7, "the islet's value was already 0");
    // Feeding values keeps the owners, so the country borders stay where they were.
    assert_eq!(scene.renderer.facts(BETA).map(|f| f.owner), Some(2));
    scene.renderer.set_mode(MapMode::Debug);
    let (stats, debug) = scene.render(&gpu, camera, true).expect("debug");
    dump("tiny_debug_mode", &debug, WIDTH, HEIGHT);
    assert_eq!(stats.palette_writes, 1, "one palette upload for the switch");
    assert_eq!(stats.style_writes, 0, "borders are not touched by a mode");
    assert!(!stats.rebuilt);

    let zero = scene.renderer.theme().modes.debug_zero;
    let (_, fill_only) = scene.render(&gpu, camera, false).expect("fill only");
    for (id, (mx, my)) in ALL_PROVINCES {
        let value = column.iter().find(|(c, _)| *c == id).expect("value").1;
        let expected = if value == 0 { zero } else { debug_color(value) };
        assert_eq!(scene.renderer.province_color(id), Some(expected), "{id:?}");
        let actual = scene.colour_at(&fill_only, mx, my);
        assert!(
            close(actual, expected, 1),
            "{id:?}: pixel {actual:?}, expected {expected:?}"
        );
        assert_ne!(
            scene.colour_at(&political, mx, my),
            actual,
            "{id:?} still has its political colour"
        );
    }
    // Equal values share a colour (alpha and beta are both 3), different values do not.
    assert_eq!(
        scene.colour_at(&fill_only, 0, 1),
        scene.colour_at(&fill_only, 4, 2)
    );
    assert_ne!(
        scene.colour_at(&fill_only, 8, 4),
        scene.colour_at(&fill_only, 10, 2)
    );

    // Back to political restores the earlier frame exactly.
    scene.renderer.set_mode(MapMode::Political);
    let (_, back) = scene.render(&gpu, camera, true).expect("political again");
    assert_eq!(back, political);
    assert!(matches!(
        scene.renderer.update_values([(ProvinceId(99), 1)]),
        Err(MapRenderError::UnknownProvince(99))
    ));
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn an_export_of_the_whole_map_equals_the_frame_on_screen() {
    let Some(gpu) = gpu_or_skip("an_export_of_the_whole_map_equals_the_frame_on_screen") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let camera = whole_map_camera();
    let (_, on_screen) = scene.render(&gpu, camera, true).expect("frame");

    let request = ExportRequest::whole_map_width(tiny_map().size(), WIDTH);
    assert_eq!((request.width, request.height), (WIDTH, HEIGHT));
    let picture = export(&mut scene.renderer, &gpu, &request).expect("export");
    assert_eq!((picture.width(), picture.height()), (WIDTH, HEIGHT));
    dump("tiny_export", picture.rgba(), WIDTH, HEIGHT);
    assert_eq!(picture.rgba(), &on_screen[..], "export is the screen frame");

    // The mode in force decides the colours.
    scene.renderer.set_mode(MapMode::Data { max: 100 });
    let data = export(&mut scene.renderer, &gpu, &request).expect("data export");
    assert_ne!(data, picture);
    // Without borders only the fill is left.
    let (_, fill_screen) = {
        scene.renderer.set_mode(MapMode::Political);
        scene.render(&gpu, camera, false).expect("fill only")
    };
    let plain =
        export(&mut scene.renderer, &gpu, &request.with_borders(false)).expect("fill export");
    assert_eq!(plain.rgba(), &fill_screen[..]);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn a_larger_export_is_the_same_picture_in_tiles_and_in_one_piece() {
    let Some(gpu) = gpu_or_skip("a_larger_export_is_the_same_picture_in_tiles") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    // 240 x 120 is 20 screen pixels per map pixel; 64-pixel tiles need 4 x 2 tiles, the last
    // ones overlapping.
    let request = ExportRequest::new(240, 120);
    let whole = export(&mut scene.renderer, &gpu, &request).expect("one tile");
    let tiled = export(&mut scene.renderer, &gpu, &request.with_tile_side(64)).expect("tiles");
    dump("tiny_export_large", whole.rgba(), 240, 120);
    assert_eq!((tiled.width(), tiled.height()), (240, 120));

    // The fill joins without a seam: byte for byte.
    let fill_whole = export(&mut scene.renderer, &gpu, &request.with_borders(false)).expect("fill");
    let fill_tiled = export(
        &mut scene.renderer,
        &gpu,
        &request.with_borders(false).with_tile_side(64),
    )
    .expect("fill tiles");
    assert_eq!(fill_whole, fill_tiled);
    // Borders may differ by float rounding of the tile cameras, but not visibly.
    let diff = capture::compare(&whole, &tiled, Tolerance::DEFAULT).expect("compare");
    assert!(
        diff.passed,
        "{} differing, {} hard, max delta {}",
        diff.differing, diff.hard, diff.max_delta
    );
    // Odd sizes and a tile larger than the picture work too.
    let odd = export(
        &mut scene.renderer,
        &gpu,
        &ExportRequest::new(97, 53).with_tile_side(40),
    )
    .expect("odd");
    assert_eq!((odd.width(), odd.height()), (97, 53));
    let small = export(&mut scene.renderer, &gpu, &ExportRequest::new(5, 3)).expect("tiny");
    assert_eq!((small.width(), small.height()), (5, 3));
}

#[test]
fn a_region_export_shows_just_that_part_of_the_map() {
    let Some(gpu) = gpu_or_skip("a_region_export_shows_just_that_part_of_the_map") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    // The left half (map x 0..6, y 0..6 = alpha, beta and the sea strips) at 16 px per map
    // pixel.
    let region = MapRegion {
        x: 0.0,
        y: 0.0,
        width: 6.0,
        height: 6.0,
    };
    let picture = export(
        &mut scene.renderer,
        &gpu,
        &ExportRequest::new(96, 96)
            .with_region(region)
            .with_borders(false),
    )
    .expect("region");
    let at = |mx: u32, my: u32| picture.pixel(mx * 16 + 8, my * 16 + 8).expect("pixel");
    let palette: Vec<(ProvinceId, [u8; 4])> = ALL_PROVINCES
        .iter()
        .map(|&(id, _)| (id, scene.renderer.province_color(id).expect("colour")))
        .collect();
    let colour = |id: ProvinceId| palette.iter().find(|(p, _)| *p == id).expect("known").1;
    assert!(close(at(0, 1), colour(ALPHA), 1));
    assert!(close(at(4, 2), colour(BETA), 1));
    assert!(close(at(5, 0), colour(NORTH_SEA), 1));
    assert!(close(at(5, 5), colour(ICE), 1));
    assert!(close(at(1, 3), colour(ISLET), 1));

    // A region that is not square leaves the rest of the picture to the background.
    let wide = export(
        &mut scene.renderer,
        &gpu,
        &ExportRequest::new(96, 96)
            .with_region(MapRegion {
                x: 0.0,
                y: 0.0,
                width: 12.0,
                height: 3.0,
            })
            .with_borders(false),
    )
    .expect("wide region");
    let background = scene
        .renderer
        .theme()
        .background
        .0
        .map(|v| (v * 255.0 + 0.5) as u8);
    // 12 x 3 map pixels at 8 px each fill 96 x 24, centred: rows 36..60.
    assert!(close(wide.pixel(48, 5).expect("above"), background, 1));
    assert!(close(wide.pixel(48, 90).expect("below"), background, 1));
    assert!(close(
        wide.pixel(4, 36 + 12).expect("alpha"),
        colour(ALPHA),
        1
    ));

    // A region that crosses the seam wraps: x 10..14 shows delta (10, 11) then alpha (0, 1).
    let seam = export(
        &mut scene.renderer,
        &gpu,
        &ExportRequest::new(64, 64)
            .with_region(MapRegion {
                x: 10.0,
                y: 1.0,
                width: 4.0,
                height: 4.0,
            })
            .with_borders(false),
    )
    .expect("seam region");
    assert!(close(seam.pixel(8, 24).expect("delta"), colour(DELTA), 1));
    assert!(close(seam.pixel(56, 24).expect("alpha"), colour(ALPHA), 1));
}

#[test]
fn an_export_is_a_png_of_the_expected_size_and_leaves_the_session_alone() {
    let Some(gpu) = gpu_or_skip("an_export_is_a_png_of_the_expected_size") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    scene.renderer.select(Some(BETA));
    let camera = whole_map_camera();
    let (_, before) = scene.render(&gpu, camera, true).expect("frame");

    let request = ExportRequest::new(192, 96);
    let mut bytes = Vec::new();
    export_png(&mut scene.renderer, &gpu, &request, &mut bytes).expect("png");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let decoded = capture::decode_png(&bytes).expect("decodable");
    assert_eq!((decoded.width(), decoded.height()), (192, 96));
    let direct = export(&mut scene.renderer, &gpu, &request).expect("export");
    assert_eq!(decoded, direct);

    // The selection is not in the picture unless asked for, and is still selected afterwards.
    assert_eq!(scene.renderer.selected(), Some(BETA));
    let beta = scene.renderer.province_color(BETA).expect("colour");
    assert!(close(
        direct.pixel(4 * 16 + 8, 2 * 16 + 8).expect("beta"),
        beta,
        1
    ));
    let highlighted =
        export(&mut scene.renderer, &gpu, &request.with_selection(true)).expect("with selection");
    assert!(!close(
        highlighted.pixel(4 * 16 + 8, 2 * 16 + 8).expect("beta"),
        beta,
        8
    ));
    // The next frame on screen is the one before the exports.
    let (_, after) = scene.render(&gpu, camera, true).expect("frame");
    assert_eq!(before, after);
}

#[test]
fn an_export_that_cannot_be_made_is_an_error_not_a_smaller_picture() {
    let Some(gpu) = gpu_or_skip("an_export_that_cannot_be_made_is_an_error") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let mut try_export = |request: ExportRequest| export(&mut scene.renderer, &gpu, &request);
    assert!(matches!(
        try_export(ExportRequest::new(0, 10)),
        Err(ExportError::ZeroSize { .. })
    ));
    assert!(matches!(
        try_export(ExportRequest::new(MAX_EXPORT_SIDE + 1, 1)),
        Err(ExportError::TooLarge { .. })
    ));
    assert!(matches!(
        try_export(ExportRequest::new(30_000, 30_000)),
        Err(ExportError::TooLarge { .. })
    ));
    let region = |width, height| MapRegion {
        x: 0.0,
        y: 0.0,
        width,
        height,
    };
    for bad in [
        ExportRequest::new(8, 8).with_region(region(0.0, 4.0)),
        ExportRequest::new(8, 8).with_region(region(f64::NAN, 4.0)),
        ExportRequest::new(8, 8).with_region(region(4.0, -1.0)),
        ExportRequest::new(8, 8).with_dpi(0.0),
        ExportRequest::new(8, 8).with_tile_side(4),
    ] {
        assert!(
            matches!(try_export(bad), Err(ExportError::InvalidRequest)),
            "{bad:?}"
        );
    }
    assert_eq!(gpu.uncaptured_error_count(), 0);
}

#[test]
fn a_reloaded_map_shader_draws_the_next_frame_and_a_broken_one_changes_nothing() {
    let Some(gpu) = gpu_or_skip("a_reloaded_map_shader_draws_the_next_frame") else {
        return;
    };
    let mut scene = Scene::new(&gpu);
    let camera = whole_map_camera();
    let (_, before) = scene.render(&gpu, camera, false).expect("frame");

    let original = include_str!("../src/shaders/map.wgsl");
    let swapped = original.replacen("return color;", "return vec4<f32>(color.bgr, color.a);", 1);
    assert_ne!(swapped, original, "the return line moved; update this test");
    scene
        .renderer
        .reload_shader(&gpu, MAP_SHADER, &swapped)
        .expect("reload");
    let (stats, after) = scene
        .render(&gpu, camera, false)
        .expect("frame after reload");
    assert!(
        stats.rebuilt,
        "the GPU state is rebuilt from the CPU copies"
    );
    let owner = owner_color(1);
    assert!(close(
        scene.colour_at(&after, 0, 1),
        [owner[2], owner[1], owner[0], 255],
        1
    ));
    assert_ne!(before, after);

    // Broken text, or text without the entry points: errors, and the last good shader draws.
    for broken in [
        "fn main( { not wgsl".to_owned(),
        swapped.replace("fn fs_fill(", "fn fs_fill_renamed("),
    ] {
        let error = scene
            .renderer
            .reload_shader(&gpu, MAP_SHADER, &broken)
            .expect_err("rejected");
        assert!(
            matches!(&error, MapRenderError::Gfx(GfxError::Shader { .. })),
            "{error:?}"
        );
        let (stats, still) = scene.render(&gpu, camera, false).expect("frame");
        assert!(!stats.rebuilt);
        assert_eq!(still, after);
    }
    assert!(matches!(
        scene.renderer.reload_shader(&gpu, BORDER_SHADER, "garbage"),
        Err(MapRenderError::Gfx(GfxError::Shader { .. }))
    ));
    assert!(matches!(
        scene.renderer.reload_shader(&gpu, "nope", original),
        Err(MapRenderError::Gfx(GfxError::Invalid(_)))
    ));

    // The original text restores the first frame.
    scene
        .renderer
        .reload_shader(&gpu, MAP_SHADER, original)
        .expect("reload the original");
    let (_, restored) = scene.render(&gpu, camera, false).expect("frame");
    assert_eq!(restored, before);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

/// A text system with the system's fonts, or `None` (with a message) on a machine without any.
fn text_or_skip(test: &str) -> Option<TextSystem> {
    let mut text = TextSystem::new();
    if text.fonts.family_count() == 0 {
        assert!(
            !env_is_one("PARVA_REQUIRE_FONTS"),
            "PARVA_REQUIRE_FONTS=1 but no font is installed"
        );
        eprintln!("SKIP {test}: no system fonts");
        return None;
    }
    Some(text)
}

#[test]
fn the_renderer_draws_the_labels_of_the_view_it_draws() {
    let test = "the_renderer_draws_the_labels_of_the_view_it_draws";
    let (Some(gpu), Some(mut text)) = (gpu_or_skip(test), text_or_skip(test)) else {
        return;
    };
    let map = tiny_map();
    let (width, height) = (384u32, 192u32);
    let view = Viewport::new(width, height);
    let mut camera = Camera::new(map.size());
    camera.center_x = 6.0;
    camera.center_y = 3.0;
    camera.scale = 32.0;
    camera.normalize(view);

    let style = MapLabelStyle {
        province_zoom: 1.0e6,
        ..MapLabelStyle::default()
    };
    let mut labels = MapLabels::new(&map, style);
    labels.set_country_name(1, "Abc");
    let axes = parva_map::region_axes(&map, &[ALPHA, BETA, GAMMA, DELTA]).expect("axes");
    labels.set_country_territory(&map, 1, &[ALPHA, BETA, GAMMA, DELTA], &axes);
    let placed = labels.layout(&map, &mut text, &camera, view, 1.0);
    assert!(!placed.labels().is_empty(), "no country name");
    assert!(
        placed
            .labels()
            .iter()
            .all(|l| l.level == LabelLevel::Country && l.text == "Abc")
    );

    let mut renderer =
        MapRenderer::new(map.clone(), MapTheme::default(), FORMAT).expect("renderer");
    let target = OffscreenTarget::new(&gpu, "names", width, height, FORMAT).expect("target");
    let draw = |renderer: &mut MapRenderer, camera: Camera| {
        renderer
            .render(
                &gpu,
                PassTarget::Offscreen(&target),
                &frame(camera, width, height, true),
                None,
            )
            .expect("map");
        target.read_pixels(&gpu).expect("pixels")
    };
    let bare = draw(&mut renderer, camera);
    renderer.set_labels(Some(placed));
    let named = draw(&mut renderer, camera);
    dump("country_name", &named, width, height);
    assert!(differing(&bare, &named) > 100, "the name is not drawn");
    // Drawn again without a new frame of labels, and after other views.
    assert_eq!(draw(&mut renderer, camera), named);

    // Labels laid out for another camera would be out of place: none are drawn.
    let mut moved = camera;
    moved.center_x += 1.0;
    let with_stale = draw(&mut renderer, moved);
    assert_eq!(draw(&mut renderer, camera), named);
    renderer.set_labels(None);
    assert_eq!(draw(&mut renderer, camera), bare);
    assert_eq!(draw(&mut renderer, moved), with_stale);
    assert!(
        gpu.last_uncaptured_error().is_none(),
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

/// The box `[left, top, right, bottom]` of the pixels of `frame` that are not black.
fn lit(pixels: &[u8], width: u32) -> [u32; 4] {
    let mut found = [u32::MAX, u32::MAX, 0, 0];
    for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if pixel[0] > 32 {
            let (x, y) = (i as u32 % width, i as u32 / width);
            found = [
                found[0].min(x),
                found[1].min(y),
                found[2].max(x),
                found[3].max(y),
            ];
        }
    }
    found
}

#[test]
fn a_glyph_turns_and_scales_about_its_anchor() {
    let test = "a_glyph_turns_and_scales_about_its_anchor";
    let (Some(gpu), Some(mut text)) = (gpu_or_skip(test), text_or_skip(test)) else {
        return;
    };
    let size = 64;
    let target = OffscreenTarget::new(&gpu, "glyph", size, size, FORMAT).expect("target");
    let mut resources = Resources::new();
    let mut sharp = GlyphAtlas::new(&gpu, &mut resources, 256).expect("atlas");
    let mut smooth = GlyphAtlas::smooth(&gpu, &mut resources, 256).expect("atlas");
    let mut batcher = Batcher2d::new(&gpu, FORMAT).expect("batcher");
    resources.sync(&gpu).expect("sync");
    let shaped = text
        .shape("I", &TextStyle::system_ui(32.0).bold(), None, 1.0)
        .clone();
    let run = &shaped.runs()[0];
    let white = parva_gfx::Color::rgba(1.0, 1.0, 1.0, 1.0);

    let mut draw = |atlas: &mut GlyphAtlas, scale: f32, angle: f32| {
        batcher.begin(size, size);
        let pose = GlyphPose {
            origin: [32.0, 32.0],
            anchor: 0.0,
            scale,
            angle,
        };
        atlas
            .draw_glyph(
                &gpu,
                &mut resources,
                &mut batcher,
                run,
                run.glyphs[0].id,
                &pose,
                white,
            )
            .expect("glyph");
        batcher.prepare(&gpu, &resources).expect("prepare");
        let mut passes = PassList::new("glyph");
        let list = &batcher;
        passes.pass(
            "glyph",
            PassTarget::Offscreen(&target),
            Some(parva_gfx::Color::rgba(0.0, 0.0, 0.0, 1.0)),
            move |pass| list.draw(pass),
        );
        passes.submit(&gpu, None).expect("submit");
        target.read_pixels(&gpu).expect("pixels")
    };

    // Unscaled, unturned and on whole pixels the smooth atlas is as sharp as the other.
    let plain = draw(&mut sharp, 1.0, 0.0);
    assert_eq!(draw(&mut smooth, 1.0, 0.0), plain);
    let upright = lit(&plain, size);
    let (w, h) = (upright[2] - upright[0], upright[3] - upright[1]);
    assert!(h > 2 * w, "{upright:?}");
    assert!(upright[3] < 32 && upright[0] >= 32, "{upright:?}");

    // A quarter turn clockwise about the pen position: above it goes right of it.
    let turned = draw(&mut smooth, 1.0, std::f32::consts::FRAC_PI_2);
    dump("glyph_turned", &turned, size, size);
    let turned = lit(&turned, size);
    assert!((turned[2] - turned[0]).abs_diff(h) <= 1, "{turned:?}");
    assert!((turned[3] - turned[1]).abs_diff(w) <= 1, "{turned:?}");
    assert!(turned[0] >= 32 && turned[1] >= 32, "{turned:?}");

    let half = lit(&draw(&mut smooth, 0.5, 0.0), size);
    assert!((half[3] - half[1]).abs_diff(h / 2) <= 2, "{half:?}");
}
