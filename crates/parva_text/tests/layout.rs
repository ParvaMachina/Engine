//! Shaping, measurement and the glyph atlas.
//!
//! The text tests need at least one system font. Without any, they skip with a message;
//! `PARVA_REQUIRE_FONTS=1` turns that into a failure. The atlas tests also need a GPU adapter
//! (`PARVA_REQUIRE_GPU=1` makes a missing one a failure).

use parva_gfx::wgpu;
use parva_gfx::{
    Batcher2d, Color, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Rect, Resources,
};
use parva_text::{
    FamilyChoice, GlyphAtlas, GlyphRasterizer, InlineBox, RichText, ShapedText, SpanStyle,
    TextStyle, TextSystem,
};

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

// ---- rich text ---------------------------------------------------------------------------

const DEJAVU_DIR: &str = "/usr/share/fonts/truetype/dejavu";

/// A text system that sees only DejaVu Sans (regular and bold), when the files are installed.
fn dejavu_only() -> Option<TextSystem> {
    let regular = std::fs::read(format!("{DEJAVU_DIR}/DejaVuSans.ttf")).ok()?;
    let bold = std::fs::read(format!("{DEJAVU_DIR}/DejaVuSans-Bold.ttf")).ok()?;
    let mut system = TextSystem::without_system_fonts();
    system.fonts.register_font(regular).ok()?;
    system.fonts.register_font(bold).ok()?;
    Some(system)
}

/// The system for the rich-text tests: DejaVu only when available (the same fonts on every
/// machine), otherwise the system fonts.
fn rich_system(test: &str) -> Option<(TextSystem, TextStyle)> {
    if let Some(system) = dejavu_only() {
        let style =
            TextStyle::system_ui(16.0).with_family(FamilyChoice::Named("DejaVu Sans".into()));
        return Some((system, style));
    }
    text_or_skip(test).map(|system| (system, style()))
}

fn two_styles() -> RichText {
    RichText::new()
        .plain("Roma ")
        .bold("düştü ve çok güçlü")
        .plain(" İstanbul'a doğru ilerliyor")
}

#[test]
fn a_line_in_two_styles_breaks_correctly() {
    let Some((mut system, style)) = rich_system("a_line_in_two_styles_breaks_correctly") else {
        return;
    };
    let rich = two_styles();
    let natural = system.shape_rich(&rich, &style, None, 1.0).clone();
    assert_eq!(natural.line_count(), 1);
    assert_eq!(natural.missing_glyph_count(), 0);
    assert!(
        natural.runs().len() >= 3,
        "three styled pieces make three runs"
    );
    let plain = system.shape(&rich.text, &style, None, 1.0).clone();
    assert_eq!(natural.glyph_count(), plain.glyph_count());
    assert!(
        natural.width() >= plain.width(),
        "bold is not narrower than regular"
    );

    for fraction in [0.75, 0.5, 0.3] {
        let max_width = (natural.width() * fraction).floor();
        let shaped = system
            .shape_rich(&rich, &style, Some(max_width), 1.0)
            .clone();
        assert!(shaped.line_count() >= 2, "width {max_width} must wrap");
        let lines = shaped.lines();
        assert_eq!(lines[0].text_range.start, 0);
        assert_eq!(lines[lines.len() - 1].text_range.end, rich.text.len());
        for (index, pair) in lines.windows(2).enumerate() {
            assert_eq!(
                pair[0].text_range.end, pair[1].text_range.start,
                "lines are contiguous"
            );
            assert!(
                rich.text[..pair[0].text_range.end].ends_with(' '),
                "line {index} breaks inside a word: {:?}",
                &rich.text[pair[0].text_range.clone()]
            );
        }
        for line in lines {
            assert!(
                line.width <= max_width + 0.5,
                "a line of {} is wider than {max_width}",
                line.width
            );
        }
        assert_eq!(shaped.glyph_count(), plain.glyph_count());
        assert_eq!(shaped.missing_glyph_count(), 0);
    }
}

#[test]
fn bold_and_regular_text_use_their_own_fonts() {
    let Some(mut system) = dejavu_only() else {
        assert!(
            !env_is_one("PARVA_REQUIRE_FONTS"),
            "PARVA_REQUIRE_FONTS=1 but DejaVu Sans is not installed in {DEJAVU_DIR}"
        );
        eprintln!("SKIP bold_and_regular_text_use_their_own_fonts: DejaVu Sans not installed");
        return;
    };
    assert_eq!(system.fonts.family_count(), 1);
    assert!(system.fonts.has_family("DejaVu Sans"));
    let style = TextStyle::system_ui(16.0).with_family(FamilyChoice::Named("DejaVu Sans".into()));
    let shaped = system.shape_rich(&two_styles(), &style, None, 1.0).clone();
    let fonts: Vec<_> = shaped.runs().iter().map(|run| run.font.data.id()).collect();
    assert_eq!(fonts[0], fonts[2], "the regular pieces share a font");
    assert_ne!(fonts[0], fonts[1], "the bold piece is another font");
    // Nothing is discovered on the system: the generic families have no fonts.
    let generic = system
        .shape("abc", &TextStyle::system_ui(16.0), None, 1.0)
        .clone();
    assert!(
        generic.glyph_count() == 0 || generic.missing_glyph_count() == generic.glyph_count(),
        "no system font may be used"
    );
    // The same input shapes to the same glyphs in a second, independent system.
    let mut second = dejavu_only().expect("installed a moment ago");
    let again = second
        .shape_rich(&two_styles(), &style, Some(120.0), 1.0)
        .clone();
    let first = system
        .shape_rich(&two_styles(), &style, Some(120.0), 1.0)
        .clone();
    assert_eq!(first.lines(), again.lines());
    assert_eq!(glyph_signature(&first), glyph_signature(&again));
}

#[test]
fn a_system_without_fonts_stays_empty() {
    let mut system = TextSystem::without_system_fonts();
    assert_eq!(system.fonts.family_count(), 0);
    assert!(system.fonts.register_font(vec![1, 2, 3]).is_err());
    assert_eq!(system.fonts.family_count(), 0);
}

#[test]
fn a_link_across_a_line_break_gets_a_rectangle_per_line() {
    let Some((mut system, style)) =
        rich_system("a_link_across_a_line_break_gets_a_rectangle_per_line")
    else {
        return;
    };
    let rich = RichText::new()
        .plain("Bkz. ")
        .link(
            "kararlılık göstergesi ve ilgili kavramların tam açıklaması",
            7,
        )
        .plain(" sayfasında.");
    let link_range = 5..rich.spans[0].0.end as usize;
    let max_width = 170.0;
    let shaped = system
        .shape_rich(&rich, &style, Some(max_width), 1.0)
        .clone();
    assert!(shaped.line_count() >= 3, "the link must wrap over lines");
    let touched: Vec<_> = shaped
        .lines()
        .iter()
        .filter(|line| {
            line.text_range.start < link_range.end && line.text_range.end > link_range.start
        })
        .collect();
    let rects = shaped.link_rects();
    assert_eq!(rects.len(), touched.len(), "{rects:?}");
    assert!(rects.iter().all(|rect| rect.link == 7));
    for pair in rects.windows(2) {
        assert!(
            pair[1].y > pair[0].y,
            "one rectangle per line, top to bottom"
        );
    }
    for rect in rects {
        assert!(rect.width > 0.0 && rect.height > 0.0);
        assert!(
            rect.x >= 0.0 && rect.x + rect.width <= max_width + 1.0,
            "{rect:?}"
        );
    }
    // The first line starts with plain text, so the left edge is no link; the middle is.
    assert_eq!(shaped.link_at(1.0, 1.0), None);
    let middle = &rects[1];
    assert_eq!(
        shaped.link_at(
            middle.x + middle.width / 2.0,
            middle.y + middle.height / 2.0
        ),
        Some(7)
    );
    assert_eq!(shaped.link_at(-5.0, -5.0), None);
    assert!(shaped.underlines().len() >= rects.len());
    for underline in shaped.underlines() {
        assert!(underline.width > 0.0 && underline.thickness > 0.0);
    }
}

#[test]
fn inline_boxes_sit_in_the_line_like_characters() {
    let Some((mut system, style)) = rich_system("inline_boxes_sit_in_the_line_like_characters")
    else {
        return;
    };
    let rich = RichText::new()
        .plain("Altın ")
        .inline_box(InlineBox {
            id: 9,
            width: 20.0,
            height: 24.0,
        })
        .plain(" 5");
    let shaped = system.shape_rich(&rich, &style, None, 2.0).clone();
    assert_eq!(shaped.missing_glyph_count(), 0);
    let [placed] = shaped.inline_boxes() else {
        panic!("one box expected: {:?}", shaped.inline_boxes());
    };
    assert_eq!(placed.id, 9);
    assert_eq!((placed.width, placed.height), (40.0, 48.0));
    let glyph_xs: Vec<f32> = shaped
        .runs()
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|glyph| glyph.x)
        .collect();
    let before = glyph_xs.iter().filter(|x| **x < placed.x).count();
    let after = glyph_xs
        .iter()
        .filter(|x| **x >= placed.x + placed.width - 0.5)
        .count();
    assert_eq!(before, "Altın ".chars().count());
    assert_eq!(after, " 5".chars().count());
    assert!(shaped.lines()[0].height >= placed.height - 0.5);
}

#[test]
fn spans_that_do_not_fit_the_text_are_ignored() {
    let Some((mut system, style)) = rich_system("spans_that_do_not_fit_the_text_are_ignored")
    else {
        return;
    };
    let bold = SpanStyle {
        weight: Some(700),
        ..SpanStyle::default()
    };
    let rich = RichText {
        text: "İstanbul".to_owned(),
        spans: vec![
            (0..100, bold),                               // past the end
            (std::ops::Range { start: 3, end: 2 }, bold), // reversed
            (4..4, bold),                                 // empty
            (1..5, bold),                                 // starts inside the two-byte `İ`
        ],
        inline: vec![
            (
                0,
                InlineBox {
                    id: 1,
                    width: 5.0,
                    height: 5.0,
                },
            ),
            (
                99,
                InlineBox {
                    id: 2,
                    width: 5.0,
                    height: 5.0,
                },
            ),
        ],
    };
    let shaped = system.shape_rich(&rich, &style, None, 1.0).clone();
    let plain = system.shape("İstanbul", &style, None, 1.0).clone();
    assert_eq!(glyph_signature(&shaped), glyph_signature(&plain));
    assert!(shaped.inline_boxes().is_empty());
    assert!(shaped.link_rects().is_empty());
}

#[test]
fn colours_travel_with_the_runs_and_split_into_layers() {
    let Some((mut system, style)) =
        rich_system("colours_travel_with_the_runs_and_split_into_layers")
    else {
        return;
    };
    let red = parva_gfx::Color::rgba(1.0, 0.0, 0.0, 1.0);
    let rich = RichText::new()
        .plain("normal ")
        .colored("kırmızı", red)
        .plain(" yine normal");
    let shaped = system.shape_rich(&rich, &style, None, 1.0).clone();
    let colours: Vec<_> = shaped.runs().iter().map(|run| run.color).collect();
    assert_eq!(colours, [None, Some(red), None]);
    let layers = shaped.color_layers();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].0, None);
    assert_eq!(layers[1].0, Some(red));
    let total: usize = layers.iter().map(|(_, layer)| layer.glyph_count()).sum();
    assert_eq!(total, shaped.glyph_count());
    for (_, layer) in &layers {
        assert_eq!(layer.size(), shaped.size());
    }
    // A coloured word inside a link keeps both.
    let nested = RichText {
        text: "ab cd ef".to_owned(),
        spans: vec![
            (
                0..8,
                SpanStyle {
                    link: Some(3),
                    ..SpanStyle::default()
                },
            ),
            (
                3..5,
                SpanStyle {
                    color: Some(red),
                    ..SpanStyle::default()
                },
            ),
        ],
        inline: vec![],
    };
    let shaped = system.shape_rich(&nested, &style, None, 1.0).clone();
    assert!(shaped.runs().iter().all(|run| run.link == Some(3)));
    assert_eq!(
        shaped
            .runs()
            .iter()
            .filter(|run| run.color == Some(red))
            .count(),
        1
    );
    assert_eq!(shaped.link_rects().len(), 1);
}

#[test]
fn underlines_sit_below_the_baseline() {
    let Some((mut system, style)) = rich_system("underlines_sit_below_the_baseline") else {
        return;
    };
    let rich = RichText::new().plain("a ").link("bağlantı", 1);
    let shaped = system.shape_rich(&rich, &style, None, 1.0).clone();
    let [underline] = shaped.underlines() else {
        panic!("one underline expected: {:?}", shaped.underlines());
    };
    let line = &shaped.lines()[0];
    assert!(
        underline.y >= line.baseline && underline.y <= line.baseline + style.size,
        "underline at {} for a baseline at {}",
        underline.y,
        line.baseline
    );
    let link = shaped.link_rects()[0];
    assert!((underline.x - link.x).abs() < 1.0 && (underline.width - link.width).abs() < 1.0);
}

#[test]
fn the_cache_keys_rich_text_by_its_spans() {
    let Some((mut system, style)) = rich_system("the_cache_keys_rich_text_by_its_spans") else {
        return;
    };
    let rich = two_styles();
    system.shape_rich(&rich, &style, Some(200.0), 1.0);
    system.shape_rich(&rich, &style, Some(200.0), 1.0);
    assert_eq!(system.stats().shapes, 1);
    assert_eq!(system.stats().hits, 1);
    // Same text, different styling: a new entry, not a hit.
    let plain = RichText::from_text(rich.text.clone());
    system.shape_rich(&plain, &style, Some(200.0), 1.0);
    assert_eq!(system.stats().shapes, 2);
    // The plain entry for the same string is separate from the rich one.
    system.shape(&rich.text, &style, Some(200.0), 1.0);
    assert_eq!(system.stats().shapes, 3);
    assert_eq!(system.cached(), 3);
}

#[test]
fn two_pieces_of_one_link_on_a_line_get_two_rectangles() {
    let Some((mut system, style)) =
        rich_system("two_pieces_of_one_link_on_a_line_get_two_rectangles")
    else {
        return;
    };
    let rich = RichText::new()
        .link("aaa", 1)
        .plain(" orta metin ")
        .link("bbb", 1);
    let shaped = system.shape_rich(&rich, &style, None, 1.0).clone();
    assert_eq!(shaped.line_count(), 1);
    let rects = shaped.link_rects();
    assert_eq!(rects.len(), 2, "{rects:?}");
    assert!(rects[0].x + rects[0].width < rects[1].x, "{rects:?}");
    let gap = (rects[0].x + rects[0].width + rects[1].x) / 2.0;
    let y = rects[0].y + rects[0].height / 2.0;
    assert_eq!(shaped.link_at(rects[0].x + 1.0, y), Some(1));
    assert_eq!(
        shaped.link_at(gap, y),
        None,
        "plain text between is no link"
    );
    assert_eq!(shaped.link_at(rects[1].x + 1.0, y), Some(1));
}

/// Left and right end of the underlines under one link rectangle (a line may hold several runs,
/// each with its own underline).
fn underline_extent(shaped: &ShapedText, rect: parva_text::LinkRect) -> (f32, f32) {
    shaped
        .underlines()
        .iter()
        .filter(|line| line.y >= rect.y && line.y < rect.y + rect.height)
        .fold((f32::MAX, f32::MIN), |(left, right), line| {
            (left.min(line.x), right.max(line.x + line.width))
        })
}

/// The link used by the hanging-whitespace tests: it wraps between its words.
const LONG_LINK: &str = "kararlılık göstergesi ve ilgili kavramların tam açıklaması";

fn sentence_with_long_link() -> RichText {
    RichText::new()
        .plain("Bkz. ")
        .link(LONG_LINK, 7)
        .plain(" sayfasında.")
}

#[test]
fn a_link_ends_where_its_line_ends_not_after_the_hanging_space() {
    let Some((mut system, style)) =
        rich_system("a_link_ends_where_its_line_ends_not_after_the_hanging_space")
    else {
        return;
    };
    // The width that just holds "Bkz. kararlılık göstergesi" in whatever font is in use, so the
    // space after it hangs past the end of the first line.
    let head = RichText::new()
        .plain("Bkz. ")
        .link("kararlılık göstergesi", 7);
    let max_width = system.shape_rich(&head, &style, None, 1.0).width();
    let rich = sentence_with_long_link();
    let shaped = system
        .shape_rich(&rich, &style, Some(max_width), 1.0)
        .clone();
    let line = &shaped.lines()[0];
    assert_eq!(
        &rich.text[line.text_range.clone()],
        "Bkz. kararlılık göstergesi ",
        "the line breaks after the space"
    );
    let rect = shaped.link_rects()[0];
    assert!(
        (rect.x + rect.width - line.width).abs() < 0.01,
        "{rect:?} must end at {}",
        line.width
    );
    let (_, underline_end) = underline_extent(&shaped, rect);
    assert!(
        (underline_end - line.width).abs() < 0.01,
        "the underline ends at {underline_end}, the line at {}",
        line.width
    );
    let y = rect.y + rect.height / 2.0;
    assert_eq!(shaped.link_at(line.width - 1.0, y), Some(7));
    assert_eq!(
        shaped.link_at(line.width + 1.0, y),
        None,
        "the hanging space is not clickable"
    );
}

#[test]
fn links_and_underlines_stay_within_their_line_at_every_width() {
    let Some((mut system, style)) =
        rich_system("links_and_underlines_stay_within_their_line_at_every_width")
    else {
        return;
    };
    let rich = sentence_with_long_link();
    let link_range = 5..5 + LONG_LINK.len();
    for step in 40_u16..=420 {
        let max_width = f32::from(step);
        let shaped = system
            .shape_rich(&rich, &style, Some(max_width), 1.0)
            .clone();
        let widths: Vec<f32> = shaped
            .lines()
            .iter()
            .filter(|line| {
                line.text_range.start < link_range.end && line.text_range.end > link_range.start
            })
            .map(|line| line.width)
            .collect();
        let rects = shaped.link_rects();
        assert_eq!(rects.len(), widths.len(), "width {max_width}: {rects:?}");
        for (rect, width) in rects.iter().zip(widths) {
            assert!(
                rect.x + rect.width <= width + 0.01,
                "width {max_width}: {rect:?} passes the end of its line at {width}"
            );
            let (left, right) = underline_extent(&shaped, *rect);
            assert!(
                (left - rect.x).abs() < 0.01 && (right - rect.x - rect.width).abs() < 0.01,
                "width {max_width}: underline {left}..{right} and {rect:?} differ"
            );
        }
    }
}

#[test]
fn a_right_to_left_link_leaves_out_the_hanging_space_on_the_left() {
    let Some((mut system, style)) =
        rich_system("a_right_to_left_link_leaves_out_the_hanging_space_on_the_left")
    else {
        return;
    };
    // The whole text is one link, so every line's rectangle is exactly the line's content.
    let rich = RichText::new().link("שלום עולם וברוכים הבאים אל המשחק החדש שלנו", 3);
    let mut wrapped = false;
    for step in 40_u16..=320 {
        let max_width = f32::from(step);
        let shaped = system
            .shape_rich(&rich, &style, Some(max_width), 1.0)
            .clone();
        wrapped |= shaped.line_count() > 1;
        assert_eq!(shaped.link_rects().len(), shaped.line_count());
        for (rect, line) in shaped.link_rects().iter().zip(shaped.lines()) {
            assert!(
                (rect.width - line.width).abs() < 0.01,
                "width {max_width}: {rect:?} for a line {} wide",
                line.width
            );
            // Right-to-left text is aligned to the right edge; a word wider than the whole
            // width overflows to the left.
            assert!(
                (rect.x + rect.width - max_width).abs() < 0.01,
                "width {max_width}: {rect:?} does not end at the right edge"
            );
        }
    }
    assert!(wrapped, "the text must wrap at some width");
}

#[test]
fn a_link_made_only_of_hanging_space_has_no_rectangle() {
    let Some((mut system, style)) =
        rich_system("a_link_made_only_of_hanging_space_has_no_rectangle")
    else {
        return;
    };
    let rich = RichText::new()
        .plain("kararlılık")
        .link(" ", 2)
        .plain("göstergesi");
    let unwrapped = system.shape_rich(&rich, &style, None, 1.0).clone();
    assert_eq!(unwrapped.link_rects().len(), 1);
    // Wide enough for the longer of the two words only: the space ends the first line.
    let word = system
        .shape("göstergesi", &style, None, 1.0)
        .width()
        .max(system.shape("kararlılık", &style, None, 1.0).width());
    let shaped = system.shape_rich(&rich, &style, Some(word), 1.0).clone();
    assert_eq!(shaped.line_count(), 2);
    assert!(shaped.link_rects().is_empty(), "{:?}", shaped.link_rects());
    assert!(shaped.underlines().is_empty());
}
