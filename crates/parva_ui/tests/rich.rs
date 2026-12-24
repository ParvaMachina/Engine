//! Rich text: markup turned into styled spans, links that open concept tooltips, fire actions
//! or report themselves, and the real shaped text with colours, icons and link rectangles.

mod common;

use common::world::{Resolver, World, l10n};
use common::{Fake, click, move_to, settle};
use parva_gfx::wgpu;
use parva_gfx::{
    Color, DrawList, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Resources,
};
use parva_l10n::markup;
use parva_text::TextSystem;
use parva_ui::style::pal;
use parva_ui::{
    ActionId, ConceptSource, DefEvent, DefSource, GlyphSink, RichSpec, Scope, Theme,
    TooltipContent, Ui, UiContext, UiEvent, UiRenderer, paint,
};

fn theme() -> Theme {
    let mut theme = Theme::default();
    theme.set_color("bad", Color::rgba(0.9, 0.2, 0.2, 1.0));
    theme.set_color("gold", Color::rgba(1.0, 0.8, 0.0, 1.0));
    theme.set_icon("gold", "gold");
    theme
}

#[test]
fn markup_becomes_styled_spans_with_resolved_tokens() {
    let theme = theme();
    let marked = markup::parse(
        "[b]Rome[/b] fell [c=bad]-1[/c] [c=nope]x[/c] [icon=gold][icon=lead] \
         [link=concept.stability]stability[/link] and [link=concept.stability]again[/link]",
    )
    .expect("valid markup");
    let spec = RichSpec::from_marked(&marked, &theme, 14.0, pal::TEXT);
    assert_eq!(spec.text(), marked.text);

    let styles: Vec<_> = spec.rich.spans.iter().map(|(_, style)| *style).collect();
    assert_eq!(styles[0].weight, Some(700));
    assert_eq!(styles[1].color, theme.color("bad"));
    assert_eq!(
        styles[2].color, None,
        "an unknown token keeps the text colour"
    );
    // Both links share one number: they are the same target.
    assert_eq!(spec.links, ["concept.stability"]);
    assert_eq!(styles[3].link, Some(0));
    assert_eq!(styles[4].link, Some(0));
    assert!(styles[3].underline);
    assert_eq!(styles[3].color, theme.color("accent"));
    // Icons: the known one has its colour, the unknown one none; both are as tall as the text.
    assert_eq!(spec.icons[0], ("gold".to_owned(), theme.color("gold")));
    assert_eq!(spec.icons[1], ("lead".to_owned(), None));
    assert_eq!(spec.rich.inline.len(), 2);
    assert!(
        spec.rich
            .inline
            .iter()
            .all(|(_, b)| b.width == 14.0 && b.height == 14.0)
    );
    for (index, _) in &spec.rich.inline {
        assert_eq!(
            spec.text()
                .as_bytes()
                .get(*index as usize..*index as usize + 3),
            Some(markup::ICON_CHAR.to_string().as_bytes())
        );
    }
}

struct Concepts;

impl ConceptSource for Concepts {
    fn concept(&self, key: &str) -> Option<TooltipContent> {
        (key == "concept.stability")
            .then(|| TooltipContent::titled("Stability").with_body("How calm the realm is."))
    }
}

const LINKS: &str = r#"{ "screens": { "main": { "kind": "list", "children": [
    { "kind": "rich_label", "id": "text",
      "text": "Read [link=concept.stability]stability[/link] or [link=action:open_map]the map[/link] or [link=wiki.other]other[/link]." }
] } } }"#;

/// A point in the middle of the character `index` of the label (the fake measurer: 8 px each).
fn char_point(ui: &Ui, id: &str, index: usize) -> (f32, f32) {
    let node = ui.node_by_id(id).expect("label");
    let rect = ui.rect(node);
    (rect.x + index as f32 * 8.0 + 4.0, rect.y + 8.0)
}

fn links_ui() -> Ui {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    ui.register_action("open_map", ActionId(9));
    ui.reload_definition(
        &[DefSource {
            file: "links.json",
            text: LINKS,
        }],
        &Resolver::default(),
    )
    .expect("loads");
    settle(&mut ui, |_| {});
    ui
}

#[test]
fn a_concept_link_opens_its_tooltip_while_the_pointer_is_on_it() {
    let mut ui = links_ui();
    ui.set_concepts(Some(Box::new(Concepts)));
    // "Read stability or the map or other." — `stability` is characters 5..14.
    let at = char_point(&ui, "text", 7);
    move_to(&mut ui, at);
    settle(&mut ui, |_| {});
    assert!(ui.paint_state().link.is_some());
    assert_eq!(ui.tooltips().depth(), 1);
    assert_eq!(
        ui.tooltips().content(1).map(|c| c.title.as_str()),
        Some("Stability")
    );

    // The same link on the next move keeps the same tooltip (it does not flicker).
    let at = char_point(&ui, "text", 9);
    move_to(&mut ui, at);
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 1);

    // Off the link, the unlocked tooltip closes; over a link with no concept nothing opens.
    let plain = char_point(&ui, "text", 2);
    move_to(&mut ui, plain);
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 0);
    assert!(ui.paint_state().link.is_none());
    let other = char_point(&ui, "text", 30);
    move_to(&mut ui, other);
    settle(&mut ui, |_| {});
    assert!(ui.paint_state().link.is_some());
    assert_eq!(ui.tooltips().depth(), 0);
}

#[test]
fn clicking_links_fires_actions_or_reports_the_target() {
    let mut ui = links_ui();
    // `the map` is characters 18..25, `other` 29..34.
    let at = char_point(&ui, "text", 20);
    click(&mut ui, at);
    assert_eq!(ui.drain_events(), vec![UiEvent::Action(ActionId(9))]);
    let at = char_point(&ui, "text", 31);
    click(&mut ui, at);
    assert_eq!(
        ui.drain_def_events(),
        vec![DefEvent::LinkActivated {
            target: "wiki.other".to_owned()
        }]
    );
    // The plain text between links is not a link.
    let at = char_point(&ui, "text", 16);
    click(&mut ui, at);
    assert!(ui.drain_events().is_empty() && ui.drain_def_events().is_empty());
}

#[test]
fn a_press_on_a_link_released_elsewhere_is_not_a_click() {
    let mut ui = links_ui();
    let on_link = char_point(&ui, "text", 20);
    let off = char_point(&ui, "text", 16);
    move_to(&mut ui, on_link);
    assert!(
        common::button(&mut ui, on_link, true),
        "the link takes the press"
    );
    move_to(&mut ui, off);
    common::button(&mut ui, off, false);
    assert!(ui.drain_events().is_empty() && ui.drain_def_events().is_empty());
}

#[test]
fn a_localised_rich_label_styles_the_translators_tags_and_not_the_parameters() {
    let text = r#"{ "screens": { "main": { "kind": "list", "children": [
        { "kind": "rich_label", "id": "hello", "text": { "key": "greeting", "args": { "name": "province.name" } } }
    ] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let resolver = Resolver::default();
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text,
        }],
        &resolver,
    )
    .expect("loads");
    let mut world = World::default();
    world.write(common::world::COL_NAME, 3, 7);
    let loc = l10n(false);
    let scope = Scope::new().with("province", 3);
    let cx = UiContext {
        snapshot: &world,
        resolver: &resolver,
        l10n: &loc,
        scope: &scope,
    };
    ui.update_definition(&cx);
    let node = ui.node_by_id("hello").expect("label");
    let spec = ui.tree().rich(node).expect("rich");
    assert_eq!(spec.text(), "Hello P7");
    assert_eq!(spec.rich.spans.len(), 1);
    let (range, style) = &spec.rich.spans[0];
    assert_eq!(&spec.text()[range.start as usize..range.end as usize], "P7");
    assert_eq!(style.weight, Some(700));
}

#[test]
fn an_icon_of_the_theme_is_a_swatch_node_and_an_unknown_icon_is_an_error() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let good = r##"{ "theme": { "colors": { "gold": "#ffd700" }, "icons": { "gold": "gold" } },
        "screens": { "main": { "kind": "list", "children": [
          { "kind": "icon", "id": "coin", "props": { "name": "gold", "size": 20 } } ] } } }"##;
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text: good,
        }],
        &Resolver::default(),
    )
    .expect("loads");
    settle(&mut ui, |_| {});
    let coin = ui.node_by_id("coin").expect("icon");
    assert_eq!((ui.rect(coin).w, ui.rect(coin).h), (20.0, 20.0));
    assert_eq!(
        ui.tree().data(coin).expect("data").visual.bg,
        Some(Color::from_rgba8(255, 215, 0, 255))
    );

    let bad = good.replace("\"name\": \"gold\"", "\"name\": \"silver\"");
    let errors = ui
        .reload_definition(
            &[DefSource {
                file: "a.json",
                text: &bad,
            }],
            &Resolver::default(),
        )
        .expect_err("unknown icon");
    assert!(errors[0].message.contains("silver"), "{}", errors[0]);
    let bad_color = good.replace("#ffd700", "gold");
    let errors = ui
        .reload_definition(
            &[DefSource {
                file: "a.json",
                text: &bad_color,
            }],
            &Resolver::default(),
        )
        .expect_err("bad colour");
    assert_eq!(errors[0].line, 1);
    assert!(errors[0].message.contains("not a colour"));
}

#[derive(Default)]
struct Recorder {
    calls: Vec<Option<[f32; 4]>>,
}

impl GlyphSink for Recorder {
    fn text(&mut self, _: &mut DrawList, _: &parva_text::ShapedText, _: (f32, f32), color: Color) {
        self.calls.push(Some(color.0));
    }
}

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

const SHAPED: &str = r##"{ "theme": { "colors": { "bad": "#ff2020", "gold": "#ffd700" }, "icons": { "gold": "gold" } },
  "screens": { "main": { "kind": "list", "style": { "padding": 8, "width": 360 }, "children": [
    { "kind": "rich_label", "id": "text", "style": { "text_size": 24 },
      "text": "Alarm [c=bad]HOT[/c] [icon=gold] [link=concept.hot]link[/link] end" } ] } } }"##;

#[test]
fn real_shaping_gives_link_rectangles_colour_layers_and_icon_boxes() {
    let mut text = TextSystem::new();
    let has_fonts = text.fonts.family_count() > 0;
    assert!(
        has_fonts || !env_is_one("PARVA_REQUIRE_FONTS"),
        "PARVA_REQUIRE_FONTS=1 but no font is installed"
    );
    if !has_fonts {
        eprintln!("SKIP real_shaping_gives_link_rectangles_colour_layers_and_icon_boxes: no fonts");
        return;
    }
    let mut ui = Ui::new(400.0, 120.0, 1.0);
    ui.reload_definition(
        &[DefSource {
            file: "s.json",
            text: SHAPED,
        }],
        &Resolver::default(),
    )
    .expect("loads");
    ui.set_concepts(Some(Box::new(Concepts)));
    ui.layout(&mut text);
    let node = ui.node_by_id("text").expect("label");
    let rect = ui.rect(node);
    assert!(rect.w > 100.0 && rect.h >= 24.0, "{rect:?}");

    // Walk the label's width: part of it is a link, most of it is not.
    let mut hovered = 0;
    let mut total = 0;
    let y = rect.y + rect.h * 0.5;
    let mut x = rect.x;
    while x < rect.x + rect.w {
        move_to(&mut ui, (x, y));
        total += 1;
        hovered += usize::from(ui.paint_state().link.is_some());
        x += 2.0;
    }
    assert!(hovered > 3, "the link is reachable ({hovered} of {total})");
    assert!(hovered < total / 2, "and only it ({hovered} of {total})");

    // Painting: the glyphs are drawn in layers, one colour at a time.
    let mut recorder = Recorder::default();
    let mut list = DrawList::new();
    list.begin(400, 120);
    paint(
        ui.tree(),
        &ui.paint_state(),
        &mut text,
        &mut recorder,
        &mut list,
    );
    let colours: std::collections::BTreeSet<[u32; 4]> = recorder
        .calls
        .iter()
        .flatten()
        .map(|c| c.map(f32::to_bits))
        .collect();
    assert!(
        colours.len() >= 3,
        "text, red and link colours: {colours:?}"
    );
    // The underline of the link and the icon box are quads of their own.
    assert!(
        list.instances().len() >= 2,
        "{} quads",
        list.instances().len()
    );
}

#[test]
fn an_offscreen_render_shows_the_colours_the_icon_and_the_underline() {
    let Ok(gpu) = Gpu::new(GpuConfig::default()) else {
        assert!(
            !env_is_one("PARVA_REQUIRE_GPU"),
            "PARVA_REQUIRE_GPU=1 but no adapter is available"
        );
        eprintln!("SKIP an_offscreen_render_shows_the_colours_the_icon_and_the_underline: no GPU");
        return;
    };
    let mut text = TextSystem::new();
    let has_fonts = text.fonts.family_count() > 0;
    assert!(
        has_fonts || !env_is_one("PARVA_REQUIRE_FONTS"),
        "PARVA_REQUIRE_FONTS=1 but no font is installed"
    );
    const W: u32 = 400;
    const H: u32 = 80;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut ui = Ui::new(W as f32, H as f32, 1.0);
    ui.reload_definition(
        &[DefSource {
            file: "s.json",
            text: SHAPED,
        }],
        &Resolver::default(),
    )
    .expect("loads");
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

    let count = |want: [u8; 3], tolerance: u8| {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| {
                p[..3]
                    .iter()
                    .zip(want)
                    .all(|(a, e)| a.abs_diff(e) <= tolerance)
            })
            .count()
    };
    // The icon is a 24 x 24 swatch of the theme's gold, whether or not fonts exist.
    assert!(
        count([255, 215, 0], 2) >= 400,
        "gold icon: {}",
        count([255, 215, 0], 2)
    );
    if has_fonts {
        assert!(
            count([255, 32, 32], 40) > 30,
            "red text: {}",
            count([255, 32, 32], 40)
        );
        let accent = parva_ui::style::pal::ACCENT
            .0
            .map(|v| (v * 255.0).round() as u8);
        assert!(
            count([accent[0], accent[1], accent[2]], 6) > 20,
            "link text and underline"
        );
    }
}
