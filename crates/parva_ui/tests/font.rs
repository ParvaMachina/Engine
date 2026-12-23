//! The family of the interface text ([`TextSystem::set_ui_family`]): what the UI is measured and
//! painted in. The test reads the DejaVu files of the development container; without them it
//! skips, and `PARVA_REQUIRE_FONTS=1` makes that an error.

use parva_gfx::{Color, DrawList};
use parva_text::{FamilyChoice, RichText, ShapedText, TextSystem};
use parva_ui::taffy::{AlignSelf, NodeId, Style};
use parva_ui::{GlyphSink, RichSpec, TextSpec, Ui, Visual, paint};

const DEJAVU_DIR: &str = "/usr/share/fonts/truetype/dejavu";
/// A family that is not the system UI font of any platform.
const FAMILY: &str = "DejaVu Serif";
const TEXT: &str = "Illinois will winnow the millet 0123456789";

/// Records whether each drawn run uses the font file it is compared with.
struct Faces<'a> {
    file: &'a [u8],
    runs: Vec<bool>,
}

impl GlyphSink for Faces<'_> {
    fn text(&mut self, _: &mut DrawList, text: &ShapedText, _: (f32, f32), _: Color) {
        self.runs.extend(
            text.runs()
                .iter()
                .map(|run| run.font.data.data() == self.file),
        );
    }
}

/// What a plain and a rich label of [`TEXT`] come to: their widths, and whether every painted run
/// is set in the font `file`.
fn measured_and_painted(text: &mut TextSystem, file: &[u8]) -> ([f32; 2], Vec<bool>) {
    let mut ui = Ui::new(1280.0, 200.0, 1.0);
    let root = ui.root();
    let tree = ui.tree_mut();
    // As wide as their text, so that the widths are what was measured.
    let fitted = Style {
        align_self: Some(AlignSelf::FLEX_START),
        ..Style::default()
    };
    let plain: NodeId = tree.add_text(
        root,
        fitted.clone(),
        Visual::default(),
        TextSpec::new(TEXT, 16.0, Color::WHITE),
    );
    let rich = tree.add_rich(
        root,
        fitted.clone(),
        Visual::default(),
        RichSpec {
            rich: RichText::new().plain(TEXT),
            links: Vec::new(),
            icons: Vec::new(),
            size: 16.0,
            color: Color::WHITE,
            bold: false,
            wrap: None,
            inset_x: 0.0,
            link_color: Color::WHITE,
        },
    );
    ui.layout(text);
    let widths = [ui.rect(plain).w, ui.rect(rich).w];
    let mut faces = Faces {
        file,
        runs: Vec::new(),
    };
    let mut list = DrawList::new();
    list.begin(1280, 200);
    paint(ui.tree(), &ui.paint_state(), text, &mut faces, &mut list);
    (widths, faces.runs)
}

#[test]
fn the_interface_is_measured_and_painted_in_the_configured_family() {
    let read = |name: &str| std::fs::read(format!("{DEJAVU_DIR}/{name}")).ok();
    let Some(serif) = read("DejaVuSerif.ttf") else {
        assert!(
            std::env::var_os("PARVA_REQUIRE_FONTS").is_none_or(|value| value != "1"),
            "PARVA_REQUIRE_FONTS=1 but DejaVu Serif is not installed in {DEJAVU_DIR}"
        );
        eprintln!("SKIP: DejaVu Serif is not installed");
        return;
    };

    // The system fonts, as a game has them, plus the game's own file.
    let mut text = TextSystem::new();
    text.fonts
        .register_font(serif.clone())
        .expect("the serif font registers");
    assert_eq!(text.ui_family(), &FamilyChoice::SystemUi, "the default");
    let (system_widths, system_runs) = measured_and_painted(&mut text, &serif);
    assert!(
        system_runs.iter().all(|serif| !serif),
        "the system UI font is another family: {system_runs:?}"
    );

    assert!(text.set_ui_family(FAMILY));
    assert_eq!(text.ui_family(), &FamilyChoice::Named(FAMILY.to_owned()));
    let (widths, runs) = measured_and_painted(&mut text, &serif);
    assert!(
        !runs.is_empty() && runs.iter().all(|serif| *serif),
        "plain and rich text are painted in the family: {runs:?}"
    );
    for (serif, system) in widths.iter().zip(system_widths) {
        assert!(
            (serif - system).abs() > 1.0,
            "measured in the family: {widths:?} against {system_widths:?}"
        );
    }

    // A family no font has: the system UI font, as without the setting.
    assert!(!text.set_ui_family("No Such Family"));
    assert_eq!(text.ui_family(), &FamilyChoice::SystemUi);
    let (fallback_widths, fallback_runs) = measured_and_painted(&mut text, &serif);
    assert_eq!(fallback_widths, system_widths);
    assert_eq!(fallback_runs, system_runs);
}
