//! Painting: the recorded draw list is virtual too (CPU only), and an offscreen render through
//! the real batcher shows the panel (GPU; skips without an adapter, `PARVA_REQUIRE_GPU=1` makes
//! that an error). Text pixels additionally need a system font (`PARVA_REQUIRE_FONTS=1`).

mod common;

use common::{Fake, People, settle};
use parva_gfx::wgpu;
use parva_gfx::{
    Color, DrawList, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Resources,
};
use parva_text::{ShapedText, TextSystem};
use parva_ui::style::{flex_column, pal};
use parva_ui::taffy::Style;
use parva_ui::{
    GlyphSink, Label, LabelSpec, Panel, PanelSpec, TableColumn, TableSpec, Ui, UiRenderer, paint,
};

#[derive(Default)]
struct Recorder {
    texts: usize,
}

impl GlyphSink for Recorder {
    fn text(&mut self, _: &mut DrawList, _: &ShapedText, _: (f32, f32), _: Color) {
        self.texts += 1;
    }
}

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

#[test]
fn painting_a_large_table_records_only_the_visible_cells() {
    let data = People::new(2000);
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let root = ui.root();
    let id = ui.add_table(
        root,
        Style {
            flex_grow: 1.0,
            ..flex_column()
        },
        &TableSpec::new(vec![
            TableColumn::new("Id", 90.0),
            TableColumn::new("Name", 210.0),
            TableColumn::new("Group", 120.0),
            TableColumn::new("Score", 90.0),
        ]),
    );
    settle(&mut ui, |ui| ui.update_table(id, &data));

    let mut text = TextSystem::new();
    let mut recorder = Recorder::default();
    let mut list = DrawList::new();
    list.begin(800, 600);
    paint(
        ui.tree(),
        &ui.paint_state(),
        &mut text,
        &mut recorder,
        &mut list,
    );
    // 4 header cells and at most (pool rows x 4) cells; never anything near 2000 x 4.
    let table = ui.table(id).expect("table");
    assert!(recorder.texts <= 4 + table.pool_rows() * 4);
    assert!(recorder.texts >= 4 + 20 * 4, "{} texts", recorder.texts);
    assert!(
        list.instances().len() < 200,
        "{} quads",
        list.instances().len()
    );
}

#[test]
fn an_offscreen_render_shows_the_panel_and_its_text() {
    let Ok(gpu) = Gpu::new(GpuConfig::default()) else {
        assert!(
            !env_is_one("PARVA_REQUIRE_GPU"),
            "PARVA_REQUIRE_GPU=1 but no adapter is available"
        );
        eprintln!("SKIP an_offscreen_render_shows_the_panel_and_its_text: no GPU adapter");
        return;
    };
    let mut text = TextSystem::new();
    let has_fonts = text.fonts.family_count() > 0;
    assert!(
        has_fonts || !env_is_one("PARVA_REQUIRE_FONTS"),
        "PARVA_REQUIRE_FONTS=1 but no font is installed"
    );

    const W: u32 = 240;
    const H: u32 = 120;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut ui = Ui::new(W as f32, H as f32, 1.0);
    let root = ui.root();
    let panel = Panel::build(
        ui.tree_mut(),
        root,
        &PanelSpec::new(Style {
            size: parva_ui::taffy::Size {
                width: parva_ui::style::px(160.0),
                height: parva_ui::style::px(80.0),
            },
            ..flex_column()
        })
        .titled("Province"),
        1.0,
    );
    Label::build(
        ui.tree_mut(),
        panel.body(),
        &LabelSpec::new("Owner: Rome"),
        1.0,
    );
    // Layout with the real measurer when fonts exist, the fake otherwise.
    if has_fonts {
        ui.layout(&mut text);
    } else {
        ui.layout(&mut Fake);
    }

    let mut resources = Resources::new();
    let mut renderer = UiRenderer::new(&gpu, &mut resources, format).expect("renderer");
    let target = OffscreenTarget::new(&gpu, "ui", W, H, format).expect("target");
    resources.sync(&gpu).expect("sync");
    renderer
        .prepare(&gpu, &mut resources, &ui, &mut text)
        .expect("prepare");
    let mut passes = PassList::new("ui");
    passes.pass(
        "ui",
        PassTarget::Offscreen(&target),
        Some(Color::BLACK),
        |pass| {
            renderer.draw(pass);
        },
    );
    passes.submit(&gpu, None).expect("submit");
    let pixels = target.read_pixels(&gpu).expect("pixels");

    let at = |x: u32, y: u32| {
        let i = ((y * W + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    let expected = |c: Color| c.0.map(|v| (v * 255.0).round() as u8);
    // Outside the panel: the clear colour. Inside, away from text: the panel fill.
    assert_eq!(at(200, 100), [0, 0, 0, 255]);
    let panel_fill = expected(pal::PANEL);
    let got = at(150, 70);
    assert!(
        got.iter().zip(panel_fill).all(|(a, e)| a.abs_diff(e) <= 2),
        "panel fill {got:?}, expected {panel_fill:?}"
    );
    // The border band is the border colour.
    let border = expected(pal::BORDER);
    let got = at(80, 0);
    assert!(
        got.iter().zip(border).all(|(a, e)| a.abs_diff(e) <= 4),
        "border {got:?}, expected {border:?}"
    );
    if has_fonts {
        // Glyphs light up pixels inside the panel that are neither fill nor border.
        let lit = (11..79_u32)
            .flat_map(|y| (11..149_u32).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let p = at(x, y);
                p.iter().zip(panel_fill).any(|(a, e)| a.abs_diff(e) > 40)
            })
            .count();
        assert!(lit > 40, "only {lit} text pixels");
    }
}

#[test]
fn the_renderer_reloads_its_quad_shader_or_refuses_and_keeps_the_old_one() {
    let Ok(gpu) = Gpu::new(GpuConfig::default()) else {
        assert!(
            !env_is_one("PARVA_REQUIRE_GPU"),
            "PARVA_REQUIRE_GPU=1 but no adapter is available"
        );
        eprintln!("SKIP the_renderer_reloads_its_quad_shader: no GPU adapter");
        return;
    };
    let mut resources = Resources::new();
    let mut renderer =
        UiRenderer::new(&gpu, &mut resources, wgpu::TextureFormat::Rgba8Unorm).expect("renderer");
    let original = include_str!("../../parva_gfx/src/shaders/quad.wgsl");
    renderer
        .reload_shader(&gpu, parva_gfx::QUAD_SHADER, original)
        .expect("the original text reloads");
    assert!(matches!(
        renderer.reload_shader(&gpu, parva_gfx::QUAD_SHADER, "fn main( { not wgsl"),
        Err(parva_ui::UiError::Gfx(_))
    ));
    assert!(
        renderer.reload_shader(&gpu, "nope", original).is_err(),
        "an unknown shader name is refused"
    );
    renderer
        .reload_shader(&gpu, parva_gfx::QUAD_SHADER, original)
        .expect("the old shader still works");
}
