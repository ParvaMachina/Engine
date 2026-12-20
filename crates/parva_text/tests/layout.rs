//! Shaping, measurement and the glyph atlas.
//!
//! The text tests need at least one system font. Without any, they skip with a message;
//! `PARVA_REQUIRE_FONTS=1` turns that into a failure. The atlas tests also need a GPU adapter
//! (`PARVA_REQUIRE_GPU=1` makes a missing one a failure).

use parva_gfx::wgpu;
use parva_gfx::{
    Batcher2d, Color, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Rect, Resources,
};
use parva_text::{FamilyChoice, GlyphAtlas, GlyphRasterizer, ShapedText, TextStyle, TextSystem};

const TURKISH_LOWER: &str = "ç ğ ı i ö ş ü";
const TURKISH_UPPER: &str = "Ç Ğ I İ Ö Ş Ü";
const SENTENCE: &str = "Çağrı Öztürk'ün İstanbul'daki güzel şehri, ışıl ışıl yanan sokakları.";

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

fn text_or_skip(test: &str) -> Option<TextSystem> {
    let mut system = TextSystem::new();
    if system.fonts.family_count() > 0 {
        return Some(system);
    }
    assert!(
        !env_is_one("PARVA_REQUIRE_FONTS"),
        "PARVA_REQUIRE_FONTS=1 but no font is installed"
    );
    eprintln!("SKIP {test}: no system fonts");
    None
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

fn style() -> TextStyle {
    TextStyle::system_ui(16.0)
}

fn glyph_signature(text: &ShapedText) -> Vec<(u32, u32, u32)> {
    text.runs()
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|g| (g.id, g.x.to_bits(), g.y.to_bits()))
        .collect()
}

#[test]
fn turkish_text_shapes_without_missing_glyphs() {
    let Some(mut system) = text_or_skip("turkish_text_shapes_without_missing_glyphs") else {
        return;
    };
    for sample in [TURKISH_LOWER, TURKISH_UPPER, SENTENCE, "İI ıi Iı"] {
        let shaped = system.shape(sample, &style(), None, 1.0);
        assert_eq!(
            shaped.missing_glyph_count(),
            0,
            "missing glyphs in {sample:?}"
        );
        let visible = sample.chars().filter(|c| !c.is_whitespace()).count();
        assert!(
            shaped.glyph_count() >= visible,
            "{sample:?}: {} glyphs for {visible} visible characters",
            shaped.glyph_count()
        );
        let (width, height) = shaped.size();
        assert!(width > 0.0 && height > 0.0, "{sample:?} has no size");
        assert_eq!(shaped.line_count(), 1);
    }
}

#[test]
fn missing_glyph_detection_is_not_vacuous() {
    let Some(mut system) = text_or_skip("missing_glyph_detection_is_not_vacuous") else {
        return;
    };
    // A noncharacter no font draws.
    let shaped = system.shape("a\u{10FFFF}b", &style(), None, 1.0);
    assert!(shaped.missing_glyph_count() >= 1);
}

#[test]
fn measurement_and_line_breaks_are_stable() {
    let Some(mut first) = text_or_skip("measurement_and_line_breaks_are_stable") else {
        return;
    };
    let mut second = TextSystem::new();
    for width in [None, Some(400.0), Some(160.0), Some(90.0)] {
        let a = first.shape(SENTENCE, &style(), width, 1.0).clone();
        let b = second.shape(SENTENCE, &style(), width, 1.0).clone();
        let again = first.shape(SENTENCE, &style(), width, 1.0).clone();
        assert_eq!(a.size(), b.size(), "width {width:?}");
        assert_eq!(a.size(), again.size());
        assert_eq!(a.lines(), b.lines(), "width {width:?}");
        assert_eq!(glyph_signature(&a), glyph_signature(&b));
        assert_eq!(glyph_signature(&a), glyph_signature(&again));
    }
}

#[test]
fn wrapping_respects_the_width_and_covers_the_text() {
    let Some(mut system) = text_or_skip("wrapping_respects_the_width_and_covers_the_text") else {
        return;
    };
    let single = system.shape(SENTENCE, &style(), None, 1.0).clone();
    assert_eq!(single.line_count(), 1);
    let natural = single.width();

    let mut previous_lines = 1;
    for fraction in [0.75, 0.5, 0.3] {
        let max_width = (natural * fraction).floor();
        let shaped = system
            .shape(SENTENCE, &style(), Some(max_width), 1.0)
            .clone();
        assert!(
            shaped.line_count() > 1,
            "width {max_width} should wrap {natural} wide text"
        );
        assert!(
            shaped.line_count() >= previous_lines,
            "narrower text must not use fewer lines"
        );
        previous_lines = shaped.line_count();
        for line in shaped.lines() {
            assert!(
                line.width <= max_width + 1.0,
                "line {:?} is {} wide, limit {max_width}",
                line.text_range,
                line.width
            );
        }
        // The lines tile the source text without gaps or overlaps.
        let mut end = 0;
        for line in shaped.lines() {
            assert_eq!(line.text_range.start, end);
            end = line.text_range.end;
        }
        assert_eq!(end, SENTENCE.len());
        assert!(shaped.height() > single.height());
    }
    // Room to spare: one line again.
    let roomy = system
        .shape(SENTENCE, &style(), Some(natural + 40.0), 1.0)
        .clone();
    assert_eq!(roomy.line_count(), 1);
}

#[test]
fn hard_line_breaks_make_lines() {
    let Some(mut system) = text_or_skip("hard_line_breaks_make_lines") else {
        return;
    };
    let shaped = system.shape("Ağa\nÖğrenci\nŞehir", &style(), None, 1.0);
    assert_eq!(shaped.line_count(), 3);
    assert_eq!(shaped.missing_glyph_count(), 0);
}

#[test]
fn scale_factor_scales_the_physical_size() {
    let Some(mut system) = text_or_skip("scale_factor_scales_the_physical_size") else {
        return;
    };
    let one = system.shape(SENTENCE, &style(), None, 1.0).clone();
    let two = system.shape(SENTENCE, &style(), None, 2.0).clone();
    let ratio = two.width() / one.width();
    assert!((1.9..=2.1).contains(&ratio), "width ratio {ratio}");
    // Heights are not exactly proportional: the shaper quantizes line metrics (ascent, descent)
    // to whole device pixels at the scale it shapes for, and the layout height is rounded up.
    // Each of those rounds is under one pixel, so per line the doubled 1x height and the 2x
    // height differ by a few pixels at most (a system font whose 1x line is 18 px comes out at 38
    // px at 2x, a ratio of 2.11). Compare the heights with that allowance instead of as a ratio,
    // which would be wrong for any font whose metrics are not a multiple of one pixel.
    let slack = 4.0 * one.line_count() as f32;
    let drift = (two.height() - 2.0 * one.height()).abs();
    assert!(
        drift <= slack,
        "height at 2x is {} for {} at 1x ({} line(s)): off by {drift}, allowed {slack}",
        two.height(),
        one.height(),
        one.line_count()
    );
    assert_eq!(one.line_count(), two.line_count());
    assert!((two.scale() - 2.0).abs() < f32::EPSILON);
    // Bold is a different shape, not the same layout.
    let bold = system.shape(SENTENCE, &style().bold(), None, 1.0).clone();
    assert_ne!(glyph_signature(&one), glyph_signature(&bold));
}

#[test]
fn the_cache_answers_repeated_requests() {
    let Some(mut system) = text_or_skip("the_cache_answers_repeated_requests") else {
        return;
    };
    system.begin_frame();
    let first = system.measure(SENTENCE, &style(), Some(200.0), 1.0);
    let second = system.measure(SENTENCE, &style(), Some(200.0), 1.0);
    assert_eq!(first, second);
    assert_eq!(system.stats().shapes, 1);
    assert_eq!(system.stats().hits, 1);
    // Every input is part of the key.
    system.measure(SENTENCE, &style(), Some(201.0), 1.0);
    system.measure(SENTENCE, &style(), Some(200.0), 2.0);
    system.measure(SENTENCE, &style().bold(), Some(200.0), 1.0);
    system.measure("başka", &style(), Some(200.0), 1.0);
    assert_eq!(system.stats().shapes, 5);
    assert_eq!(system.cached(), 5);
}

#[test]
fn a_nan_sized_style_is_cached_and_shapes() {
    let Some(mut system) = text_or_skip("a_nan_sized_style_is_cached_and_shapes") else {
        return;
    };
    let mut nan = style();
    nan.size = f32::NAN;
    let first = system.measure("Şehir", &nan, None, 1.0);
    let second = system.measure("Şehir", &nan, None, 1.0);
    assert_eq!(first, second);
    assert!(first.0 > 0.0 && first.1 > 0.0);
    assert_eq!(system.stats().shapes, 1, "the second request is a hit");
    assert_eq!(system.cached(), 1);
    // A non-positive size falls back to the same default as NaN.
    let mut zero = style();
    zero.size = 0.0;
    assert_eq!(system.measure("Şehir", &zero, None, 1.0), first);
}

#[test]
fn an_unknown_family_still_shapes_through_fallback() {
    let Some(mut system) = text_or_skip("an_unknown_family_still_shapes_through_fallback") else {
        return;
    };
    assert!(!system.fonts.has_family("No Such Family 12345"));
    let style = style().with_family(FamilyChoice::Named("No Such Family 12345".to_owned()));
    let shaped = system.shape(TURKISH_LOWER, &style, None, 1.0);
    assert_eq!(shaped.missing_glyph_count(), 0);
}

#[test]
fn registering_garbage_as_a_font_fails() {
    let mut fonts = parva_text::FontSystem::new();
    assert!(fonts.register_font(vec![1, 2, 3, 4]).is_err());
}

#[test]
fn turkish_glyphs_rasterise_to_visible_bitmaps() {
    let Some(mut system) = text_or_skip("turkish_glyphs_rasterise_to_visible_bitmaps") else {
        return;
    };
    let shaped = system.shape("çğıİöşü ", &style(), None, 1.0).clone();
    let mut rasterizer = GlyphRasterizer::new();
    let mut drawn = 0;
    let mut blank = 0;
    for run in shaped.runs() {
        for glyph in &run.glyphs {
            match rasterizer.rasterize(run, glyph.id) {
                Some(bitmap) => {
                    assert_eq!(
                        bitmap.coverage.len(),
                        (bitmap.width * bitmap.height) as usize
                    );
                    assert!(bitmap.coverage.iter().any(|c| *c > 0), "empty bitmap");
                    drawn += 1;
                }
                None => blank += 1,
            }
        }
    }
    assert_eq!(drawn, 7, "one bitmap per letter");
    assert_eq!(blank, 1, "the trailing space has no outline");
}

const WIDTH: u32 = 256;
const HEIGHT: u32 = 48;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

struct Frame {
    resources: Resources,
    batcher: Batcher2d,
    target: OffscreenTarget,
    atlas: GlyphAtlas,
}

impl Frame {
    fn new(gpu: &Gpu, atlas_size: u32) -> Self {
        let mut resources = Resources::new();
        let atlas = GlyphAtlas::new(gpu, &mut resources, atlas_size).expect("atlas");
        Self {
            resources,
            batcher: Batcher2d::new(gpu, FORMAT).expect("batcher"),
            target: OffscreenTarget::new(gpu, "text", WIDTH, HEIGHT, FORMAT).expect("target"),
            atlas,
        }
    }

    fn render(&mut self, gpu: &Gpu, text: &ShapedText, clip: Option<Rect>) -> Vec<u8> {
        self.resources.sync(gpu).expect("sync");
        self.target.ensure(gpu);
        self.batcher.begin(WIDTH, HEIGHT);
        if let Some(clip) = clip {
            self.batcher.push_clip(clip);
        }
        self.atlas
            .draw_text(
                gpu,
                &mut self.resources,
                &mut self.batcher,
                text,
                (8.0, 8.0),
                Color::WHITE,
            )
            .expect("draw_text");
        self.batcher.prepare(gpu, &self.resources).expect("prepare");
        let batcher = &self.batcher;
        let mut passes = PassList::new("text");
        passes.pass(
            "text",
            PassTarget::Offscreen(&self.target),
            Some(Color::BLACK),
            |pass| batcher.draw(pass),
        );
        passes.submit(gpu, None).expect("submit");
        self.target.read_pixels(gpu).expect("pixels")
    }
}

/// Writes the frame as PNG when `PARVA_DUMP_DIR` is set.
fn dump(name: &str, pixels: &[u8]) {
    let Some(dir) = std::env::var_os("PARVA_DUMP_DIR") else {
        return;
    };
    let path = std::path::Path::new(&dir).join(format!("{name}.png"));
    let file = std::fs::File::create(path).expect("create dump file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header");
    writer.write_image_data(pixels).expect("png data");
}

fn lit_pixels(pixels: &[u8]) -> Vec<(u32, u32)> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, p)| p[0] > 0)
        .map(|(i, _)| (i as u32 % WIDTH, i as u32 / WIDTH))
        .collect()
}

#[test]
fn the_atlas_draws_turkish_text_and_survives_a_device_loss() {
    let Some(mut system) = text_or_skip("the_atlas_draws_turkish_text_and_survives_a_device_loss")
    else {
        return;
    };
    let Some(mut gpu) = gpu_or_skip("the_atlas_draws_turkish_text_and_survives_a_device_loss")
    else {
        return;
    };
    let shaped = system.shape("Çağrı İşöğü", &style(), None, 1.0).clone();
    let mut frame = Frame::new(&gpu, 256);

    let first = frame.render(&gpu, &shaped, None);
    dump("text", &first);
    let lit = lit_pixels(&first);
    assert!(lit.len() > 40, "only {} lit pixels", lit.len());
    // Everything lit lies inside the text block (origin 8,8 plus a pixel of slack).
    let (w, h) = shaped.size();
    for (x, y) in &lit {
        assert!(
            (*x as f32) >= 7.0 && (*x as f32) <= 8.0 + w + 1.0,
            "lit pixel x {x} outside the text block"
        );
        assert!(
            (*y as f32) >= 7.0 && (*y as f32) <= 8.0 + h + 1.0,
            "lit pixel y {y} outside the text block"
        );
    }
    let rasterized = frame.atlas.stats().glyphs_rasterized;
    // Ç a ğ r ı İ ş ö ü: nine distinct letters (ğ twice, the space has no outline).
    assert_eq!(rasterized, 9, "one rasterisation per distinct letter");

    // The same text again comes from the cache and draws identically.
    let second = frame.render(&gpu, &shaped, None);
    assert_eq!(second, first);
    assert_eq!(frame.atlas.stats().glyphs_rasterized, rasterized);

    // A clip cuts the text: pixels right of it stay black.
    let clipped = frame.render(
        &gpu,
        &shaped,
        Some(Rect::new(0.0, 0.0, 40.0, HEIGHT as f32)),
    );
    let clipped_lit = lit_pixels(&clipped);
    assert!(!clipped_lit.is_empty() && clipped_lit.len() < lit.len());
    assert!(clipped_lit.iter().all(|(x, _)| *x < 40));

    // After a device loss the atlas refills and draws the same pixels.
    gpu.simulate_loss();
    gpu.recover(None).expect("recover");
    let recovered = frame.render(&gpu, &shaped, None);
    assert_eq!(recovered, first, "text after recovery differs");
    assert_eq!(
        frame.atlas.stats().glyphs_rasterized,
        2 * rasterized,
        "the atlas was refilled after the loss"
    );
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn a_full_atlas_resets_instead_of_failing() {
    let Some(mut system) = text_or_skip("a_full_atlas_resets_instead_of_failing") else {
        return;
    };
    let Some(gpu) = gpu_or_skip("a_full_atlas_resets_instead_of_failing") else {
        return;
    };
    // 48 x 48 texels hold only a handful of 16 px glyphs.
    let mut frame = Frame::new(&gpu, 48);
    let text = system
        .shape("ABCDEFGHIJKLMNOPQRSTUVWXYZ", &style(), None, 1.0)
        .clone();
    let pixels = frame.render(&gpu, &text, None);
    assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
    assert!(frame.atlas.stats().resets >= 1);
    // Glyphs larger than the atlas are skipped, not fatal.
    let huge = system
        .shape("Ş", &TextStyle::system_ui(200.0), None, 1.0)
        .clone();
    frame.render(&gpu, &huge, None);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn the_atlas_keeps_the_sync_report_for_the_frame_sync() {
    let Some(mut system) = text_or_skip("the_atlas_keeps_the_sync_report_for_the_frame_sync")
    else {
        return;
    };
    let Some(mut gpu) = gpu_or_skip("the_atlas_keeps_the_sync_report_for_the_frame_sync") else {
        return;
    };
    let shaped = system.shape("Çağrı", &style(), None, 1.0).clone();
    let mut frame = Frame::new(&gpu, 256);
    let first = frame.render(&gpu, &shaped, None);
    let rasterized = frame.atlas.stats().glyphs_rasterized;

    gpu.simulate_loss();
    gpu.recover(None).expect("recover");
    // The UI is built (draw_text) before the frame's Resources::sync, in this order.
    frame.batcher.begin(WIDTH, HEIGHT);
    frame
        .atlas
        .draw_text(
            &gpu,
            &mut frame.resources,
            &mut frame.batcher,
            &shaped,
            (8.0, 8.0),
            Color::WHITE,
        )
        .expect("draw_text after recovery");
    let report = frame.resources.sync(&gpu).expect("sync");
    assert!(
        report.rebuilt,
        "the atlas must not swallow the rebuild report"
    );
    assert!(
        report
            .textures_lost_content
            .contains(&frame.atlas.texture())
    );
    assert!(
        frame.atlas.stats().glyphs_rasterized > rasterized,
        "the atlas refilled its recreated texture"
    );
    // And the frame that follows draws the same pixels as before the loss.
    assert_eq!(frame.render(&gpu, &shaped, None), first);
}
