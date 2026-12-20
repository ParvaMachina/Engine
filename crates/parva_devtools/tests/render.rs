//! egui through `parva_gfx`: a frame of egui is drawn into an offscreen target (lavapipe in the
//! container).
//!
//! Without a usable adapter the test skips with a message; `PARVA_REQUIRE_GPU=1` turns that into a
//! failure. The text needs a system font (`PARVA_REQUIRE_FONTS=1` makes a missing font a failure).

use std::path::PathBuf;
use std::sync::Arc;

use parva_devtools::EguiRenderer;
use parva_gfx::wgpu;
use parva_gfx::{Color, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Resources};

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

fn font() -> Option<Vec<u8>> {
    let candidates = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
    ];
    candidates
        .iter()
        .find_map(|path| std::fs::read(PathBuf::from(path)).ok())
}

const WIDTH: u32 = 160;
const HEIGHT: u32 = 96;

fn run_frame(
    ctx: &egui::Context,
    renderer: &mut EguiRenderer,
    gpu: &Gpu,
    resources: &mut Resources,
    target: &OffscreenTarget,
    time: f64,
    ui: impl FnMut(&mut egui::Ui),
) -> bool {
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(WIDTH as f32, HEIGHT as f32),
        )),
        time: Some(time),
        ..egui::RawInput::default()
    };
    let full = ctx.run_ui(raw, ui);
    let primitives = ctx.tessellate(full.shapes, full.pixels_per_point);
    let mut textures = full.textures_delta;
    renderer
        .update_textures(gpu, resources, &textures)
        .expect("the textures upload");
    textures.clear();
    resources.sync(gpu).expect("a sync");
    let drawn = renderer
        .prepare(
            gpu,
            resources,
            &primitives,
            full.pixels_per_point,
            (WIDTH, HEIGHT),
        )
        .expect("the meshes upload");
    let mut passes = PassList::new("egui test");
    let renderer: &EguiRenderer = renderer;
    passes.pass(
        "egui",
        PassTarget::Offscreen(target),
        Some(Color::rgba(0.0, 0.0, 0.0, 1.0)),
        move |pass| renderer.draw(pass),
    );
    passes.submit(gpu, None).expect("a submit");
    drawn
}

#[test]
fn an_egui_frame_is_drawn_through_the_batcher() {
    let gpu = match Gpu::new(GpuConfig::default()) {
        Ok(gpu) => gpu,
        Err(error) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {error}"
            );
            eprintln!("SKIP: no GPU adapter ({error})");
            return;
        }
    };
    let Some(font) = font() else {
        assert!(
            !env_is_one("PARVA_REQUIRE_FONTS"),
            "PARVA_REQUIRE_FONTS=1 but no font was found"
        );
        eprintln!("SKIP: no system font");
        return;
    };

    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        "test".to_owned(),
        Arc::new(egui::FontData::from_owned(font)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("test".to_owned());
    }
    ctx.set_fonts(fonts);

    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = OffscreenTarget::new(&gpu, "egui test", WIDTH, HEIGHT, format).expect("a target");
    let mut renderer = EguiRenderer::new(&gpu, format).expect("a renderer");
    let mut resources = Resources::new();

    let mut hello = |ui: &mut egui::Ui| {
        egui::Window::new("probe").show(ui.ctx(), |ui| {
            ui.label("Tick 42");
            let _ = ui.button("Apply");
        });
    };
    // egui lays a window out over two passes; draw a few frames the way a loop would.
    let mut drawn = false;
    for frame in 0..4 {
        drawn = run_frame(
            &ctx,
            &mut renderer,
            &gpu,
            &mut resources,
            &target,
            f64::from(frame) * 0.016,
            &mut hello,
        );
    }
    assert!(drawn, "egui produced something to draw by the fourth frame");
    gpu.poll(true);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
    assert!(renderer.texture_count() >= 1, "the font atlas is a texture");
    assert!(renderer.meshes() >= 1);

    let pixels = target.read_pixels(&gpu).expect("a read-back");
    assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
    // The window and its text are not the clear colour: many pixels carry colour, and the text
    // is lighter than the window body, so there are at least a few distinct levels of grey.
    let lit = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[..3].iter().any(|&channel| channel > 8))
        .count();
    assert!(lit > 1_500, "only {lit} lit pixels");
    let mut levels: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| pixel[0])
        .collect();
    levels.sort_unstable();
    levels.dedup();
    assert!(levels.len() >= 4, "only {} levels", levels.len());
}
