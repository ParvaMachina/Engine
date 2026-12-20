//! Logic tests for the retained UI: layout, virtualization, sorting, filtering,
//! tooltip nesting/locking and text editing. GPU-free by design.
//!
//! The prototype is a binary crate, so the GPU-independent modules are
//! compiled straight into this test crate.

#![allow(dead_code)]
#![allow(clippy::disallowed_types)]

#[path = "../src/bench.rs"]
mod bench;
#[path = "../src/layout.rs"]
mod layout;
#[path = "../src/text.rs"]
mod text;
#[path = "../src/tree.rs"]
mod tree;
#[path = "../src/widgets.rs"]
mod widgets;

use taffy::geometry::Rect as TRect;
use taffy::style_helpers::length;
use taffy::{AlignItems, Dimension, Display, FlexDirection, LengthPercentage, Size, Style};

use layout::TextMeasure;
use text::{TextField, TextSystem, tr_key, tr_lower};
use tree::{Color, Rect, TextSpec, Tree, Visual};
use widgets::{Anchor, Key, MAX_TIP_DEPTH, Ui};

// ------------------------------------------------------------- helpers ----

const W: f32 = 1280.0;
const H: f32 = 800.0;

/// Runs a few update/layout rounds so pool sizing and tooltip placement settle.
fn settle(ui: &mut Ui) {
    for _ in 0..3 {
        ui.update(0.0);
        ui.layout();
    }
}

fn new_ui() -> Ui {
    let mut ui = Ui::new(W, H, 1.0);
    settle(&mut ui);
    ui
}

fn move_to(ui: &mut Ui, p: (f32, f32)) {
    ui.pointer_moved(p.0, p.1);
    settle(ui);
}

/// Moves the pointer to a point computed from the current layout.
fn go(ui: &mut Ui, at: impl FnOnce(&Ui) -> (f32, f32)) {
    let p = at(ui);
    move_to(ui, p);
}

/// A point just inside the top-left corner of a rectangle.
fn corner(r: Rect) -> (f32, f32) {
    (r.x + 6.0, r.y + 6.0)
}

fn center(r: Rect) -> (f32, f32) {
    (r.x + r.w * 0.5, r.y + r.h * 0.5)
}

/// Fixed-advance measurer: 8 px per char, 16 px line height.
struct Fake;

impl TextMeasure for Fake {
    fn measure(&mut self, spec: &TextSpec) -> (f32, f32) {
        (spec.text.chars().count() as f32 * 8.0, 16.0)
    }
}

fn spec(text: &str) -> TextSpec {
    TextSpec {
        text: text.to_string(),
        size: 14.0,
        color: Color::rgb(255, 255, 255),
        bold: false,
        wrap: None,
        inset_x: 0.0,
    }
}

fn dim(v: f32) -> Dimension {
    length(v)
}

fn lp(v: f32) -> LengthPercentage {
    length(v)
}

fn row_style() -> Style {
    Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::FLEX_START,
        ..Style::default()
    }
}

// ------------------------------------------------------- layout driver ----

#[test]
fn taffy_layout_places_measured_text_in_a_row() {
    let mut tree = Tree::new(
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            size: Size {
                width: dim(300.0),
                height: dim(100.0),
            },
            align_items: AlignItems::FLEX_START,
            padding: TRect {
                left: lp(10.0),
                right: lp(10.0),
                top: lp(5.0),
                bottom: lp(5.0),
            },
            ..Style::default()
        },
        Visual::default(),
    );
    let root = tree.root();
    let a = tree.add_text(root, Style::default(), Visual::default(), spec("abcd"));
    let b = tree.add_text(root, Style::default(), Visual::default(), spec("xy"));
    layout::compute(&mut tree, 300.0, 100.0, &mut Fake);
    let ra = tree.abs_rect(a);
    let rb = tree.abs_rect(b);
    assert_eq!((ra.x, ra.w, ra.h), (10.0, 32.0, 16.0));
    assert_eq!(rb.x, 42.0, "second text starts where the first ends");
    assert_eq!(ra.y, 5.0);
}

#[test]
fn set_text_marks_layout_dirty_only_when_the_string_changes() {
    let mut tree = Tree::new(row_style(), Visual::default());
    let root = tree.root();
    let t = tree.add_text(root, Style::default(), Visual::default(), spec("ab"));
    layout::compute(&mut tree, 200.0, 100.0, &mut Fake);
    assert_eq!(tree.abs_rect(t).w, 16.0);
    assert!(!tree.set_text(t, "ab"), "same string is a no-op");
    assert!(tree.set_text(t, "abcdef"));
    layout::compute(&mut tree, 200.0, 100.0, &mut Fake);
    assert_eq!(tree.abs_rect(t).w, 48.0);
}

#[test]
fn visit_skips_hidden_subtrees_and_clips_children() {
    let mut tree = Tree::new(
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            size: Size {
                width: dim(200.0),
                height: dim(200.0),
            },
            ..Style::default()
        },
        Visual::default(),
    );
    let root = tree.root();
    let boxed = tree.add_box(
        root,
        Style {
            size: Size {
                width: dim(50.0),
                height: dim(20.0),
            },
            ..Style::default()
        },
        Visual {
            clip: true,
            ..Visual::default()
        },
    );
    let wide = tree.add_text(
        boxed,
        Style {
            size: Size {
                width: dim(400.0),
                height: dim(20.0),
            },
            ..Style::default()
        },
        Visual::default(),
        spec("wide"),
    );
    let hidden = tree.add_box(
        root,
        Style {
            display: Display::None,
            ..Style::default()
        },
        Visual::default(),
    );
    tree.add_box(hidden, Style::default(), Visual::default());
    layout::compute(&mut tree, 200.0, 200.0, &mut Fake);

    let mut seen = Vec::new();
    layout::visit(&tree, &mut |id, rect, clip, _| seen.push((id, rect, clip)));
    assert_eq!(
        seen.len(),
        3,
        "root, box and wide text; hidden subtree skipped"
    );
    let (_, _, clip) = seen.iter().find(|(id, _, _)| *id == wide).copied().unwrap();
    assert_eq!((clip.x, clip.w), (0.0, 50.0), "child clipped to the box");
    assert!(layout::hit_test(&tree, 10.0, 10.0, &|_| true).is_some());
    assert_eq!(
        layout::hit_test(&tree, 150.0, 10.0, &|d| matches!(
            d.content,
            tree::Content::Text(_)
        )),
        None,
        "pointer outside the clip does not hit the wide text"
    );
}

// ------------------------------------------------------ virtual table ----

#[test]
fn virtual_table_creates_nodes_only_for_visible_rows() {
    let mut ui = new_ui();
    let st = ui.stats();
    assert_eq!(st.total_rows, 2000);
    assert!(
        st.pool_rows >= 10 && st.pool_rows < 40,
        "pool is viewport-sized, not 2000: {}",
        st.pool_rows
    );
    assert!(
        st.nodes < 400,
        "whole tree stays small with 2000 rows: {}",
        st.nodes
    );
    let before = st.nodes;
    assert!(ui.painted_nodes() < 400);

    // Scroll far down: the node count does not move, the content does.
    ui.scroll_by(1000.0 * 28.0);
    settle(&mut ui);
    assert_eq!(ui.stats().nodes, before, "scrolling recycles nodes");
    let texts = ui.visible_cell_texts();
    assert_eq!(
        texts[0][0],
        ui.cell_text(1000, 0).unwrap(),
        "first bound row is row 1000"
    );
    assert_eq!(texts[0][1], ui.cell_text(1000, 1).unwrap());
    assert_eq!(texts.len(), ui.stats().pool_rows);
}

#[test]
fn scrolling_clamps_to_the_content_and_binds_the_last_row() {
    let mut ui = new_ui();
    ui.scroll_by(-500.0);
    settle(&mut ui);
    assert_eq!(ui.scroll_y(), 0.0);
    ui.scroll_by(1.0e9);
    settle(&mut ui);
    let last_id = ui.cell_text(ui.view_len() - 1, 0).unwrap();
    let texts = ui.visible_cell_texts();
    assert_eq!(
        texts.last().unwrap()[0],
        last_id,
        "last data row is visible at the end of the scroll range"
    );
}

#[test]
fn rows_are_laid_out_at_fixed_pitch_inside_the_viewport() {
    let mut ui = new_ui();
    ui.scroll_by(28.0 * 3.0 + 10.0);
    settle(&mut ui);
    // Row nodes are consecutive children of the list node: pitch = row height.
    let mut ys = Vec::new();
    layout::visit(&ui.tree, &mut |_, rect, _, data| {
        if data.visual.hover_bg.is_some() && (rect.h - 28.0).abs() < 0.01 && rect.w > 800.0 {
            ys.push(rect.y);
        }
    });
    assert!(ys.len() > 10);
    for pair in ys.windows(2) {
        assert!((pair[1] - pair[0] - 28.0).abs() < 0.01, "pitch {:?}", pair);
    }
}

// ------------------------------------------------------------- sorting ----

#[test]
fn turkish_collation_orders_the_alphabet_correctly() {
    let mut names = vec![
        "Şule", "Sema", "Çağlar", "Cem", "Işık", "İpek", "Ümit", "Ufuk", "Ömer", "Oya", "Ğ", "Gül",
        "Hakan", "Ilgaz",
    ];
    names.sort_by_key(|n| tr_key(n));
    assert_eq!(
        names,
        vec![
            "Cem", "Çağlar", "Gül", "Ğ", "Hakan", "Ilgaz", "Işık", "İpek", "Oya", "Ömer", "Sema",
            "Şule", "Ufuk", "Ümit"
        ]
    );
    assert_eq!(tr_lower("IİıiÇŞ"), "ıiıiçş");
}

#[test]
fn sorting_orders_every_column_and_flips_direction() {
    let mut ui = new_ui();
    // Name column: ascending by Turkish key, then descending on the second click.
    ui.toggle_sort(1);
    settle(&mut ui);
    let n = ui.view_len();
    for i in 0..n - 1 {
        let a = tr_key(&ui.cell_text(i, 1).unwrap());
        let b = tr_key(&ui.cell_text(i + 1, 1).unwrap());
        assert!(a <= b, "row {i}: ascending violated");
    }
    ui.toggle_sort(1);
    settle(&mut ui);
    for i in 0..n - 1 {
        let a = tr_key(&ui.cell_text(i, 1).unwrap());
        let b = tr_key(&ui.cell_text(i + 1, 1).unwrap());
        assert!(a >= b, "row {i}: descending violated");
    }
    // Score column is numeric, not lexicographic.
    ui.toggle_sort(4);
    settle(&mut ui);
    let scores: Vec<u32> = (0..n)
        .map(|i| ui.cell_text(i, 4).unwrap().parse().unwrap())
        .collect();
    assert!(scores.windows(2).all(|w| w[0] <= w[1]));
    assert!(
        scores.last().unwrap() > &99,
        "values above 99 sort after 9, 10, ..."
    );
    // The bound rows follow the sorted view.
    assert_eq!(
        ui.visible_cell_texts()[0][4],
        ui.cell_text(0, 4).unwrap(),
        "visible rows show the head of the sorted view"
    );
}

#[test]
fn clicking_a_header_sorts_through_the_pointer_path() {
    let mut ui = new_ui();
    let p = ui.header_center(4);
    move_to(&mut ui, p);
    ui.pointer_pressed(p.0, p.1);
    settle(&mut ui);
    let first: u32 = ui.cell_text(0, 4).unwrap().parse().unwrap();
    let second: u32 = ui.cell_text(1, 4).unwrap().parse().unwrap();
    assert!(first <= second);
}

// ----------------------------------------------------------- filtering ----

#[test]
fn typing_filters_the_view_with_turkish_case_folding() {
    let mut ui = new_ui();
    let all = ui.view_len();
    ui.focused = true;
    // Capital dotted İ must match lowercase i (and the city İstanbul).
    ui.key_text("İst");
    settle(&mut ui);
    let n = ui.view_len();
    assert!(n > 0 && n < all, "{n} rows of {all}");
    for i in 0..n {
        let hay = tr_lower(&format!(
            "{} {} {}",
            ui.cell_text(i, 1).unwrap(),
            ui.cell_text(i, 2).unwrap(),
            ui.cell_text(i, 3).unwrap()
        ));
        assert!(hay.contains("ist"), "row {i} does not match: {hay}");
    }
    ui.key(Key::SelectAll, false);
    ui.key(Key::Backspace, false);
    settle(&mut ui);
    assert_eq!(ui.view_len(), all, "clearing the field restores every row");
}

#[test]
fn ime_preedit_is_not_filtered_until_it_is_committed() {
    let mut ui = new_ui();
    let all = ui.view_len();
    ui.focused = true;
    ui.ime_preedit("ğ", Some((2, 2)));
    settle(&mut ui);
    assert_eq!(ui.view_len(), all, "composition text does not filter yet");
    assert!(ui.field.is_composing());
    ui.ime_commit("ğ");
    settle(&mut ui);
    assert!(!ui.field.is_composing());
    assert_eq!(ui.field.text(), "ğ");
    assert!(ui.view_len() < all, "committed text filters");
}

#[test]
fn text_field_edits_turkish_text() {
    let mut tx = TextSystem::new();
    let mut f = TextField::new(14.0);
    f.insert(&mut tx, "çğıİöşü");
    assert_eq!(f.text(), "çğıİöşü");
    f.backspace(&mut tx);
    assert_eq!(
        f.text(),
        "çğıİöş",
        "backspace removes one scalar, not one byte"
    );
    f.home(&mut tx, false);
    f.delete(&mut tx);
    assert_eq!(f.text(), "ğıİöş");
    f.select_all(&mut tx);
    f.insert(&mut tx, "Iğdır");
    assert_eq!(f.text(), "Iğdır");

    // IME: preedit shows in the layout but not in the committed text.
    f.set_preedit(&mut tx, "ş", Some((0, 2)));
    assert!(f.is_composing());
    assert_eq!(f.text(), "Iğdır");
    f.commit(&mut tx, "şı");
    assert!(!f.is_composing());
    assert_eq!(f.text(), "Iğdırşı");
    // Cancelling a composition leaves the text untouched.
    f.set_preedit(&mut tx, "x", None);
    f.set_preedit(&mut tx, "", None);
    assert!(!f.is_composing());
    assert_eq!(f.text(), "Iğdırşı");
}

// ------------------------------------------------------------- tooltips ----

#[test]
fn tooltips_nest_three_levels_deep_and_stop_there() {
    let mut ui = new_ui();
    go(&mut ui, |u| u.header_center(1));
    assert_eq!(ui.tip_depth(), 1);
    assert_eq!(ui.tip_anchor(1), Some(Anchor::Header(1)));

    go(&mut ui, |u| u.tip_more_center(1).unwrap());
    assert_eq!(ui.tip_depth(), 2);
    assert_eq!(ui.tip_anchor(2), Some(Anchor::More(1)));

    go(&mut ui, |u| u.tip_more_center(2).unwrap());
    assert_eq!(ui.tip_depth(), MAX_TIP_DEPTH);
    assert_eq!(ui.tip_anchor(3), Some(Anchor::More(2)));
    assert!(
        ui.tip_more_center(3).is_none(),
        "level 3 has no further level"
    );

    // Children are placed next to their parent, overlapping slightly so the
    // pointer never crosses a gap.
    let (l1, l2, l3) = (
        ui.tip_rect(1).unwrap(),
        ui.tip_rect(2).unwrap(),
        ui.tip_rect(3).unwrap(),
    );
    assert!(l2.x < l1.right() && l2.x > l1.x + 100.0);
    assert!(l3.x < l2.right() && l3.x > l2.x + 100.0);

    // Walking back to the first level closes the deeper ones.
    move_to(&mut ui, corner(l1));
    assert_eq!(ui.tip_depth(), 1);
}

#[test]
fn unlocked_tooltips_close_when_the_pointer_leaves() {
    let mut ui = new_ui();
    go(&mut ui, |u| u.header_center(2));
    assert_eq!(ui.tip_depth(), 1);
    move_to(&mut ui, (W * 0.5, H * 0.9));
    assert_eq!(ui.tip_depth(), 0);
    go(&mut ui, |u| u.header_center(2));
    ui.pointer_left();
    settle(&mut ui);
    assert_eq!(
        ui.tip_depth(),
        0,
        "leaving the window closes unlocked tooltips"
    );
}

#[test]
fn clicking_the_third_level_locks_the_whole_chain_and_it_can_be_explored() {
    let mut ui = new_ui();
    go(&mut ui, |u| u.header_center(1));
    go(&mut ui, |u| u.tip_more_center(1).unwrap());
    go(&mut ui, |u| u.tip_more_center(2).unwrap());
    assert_eq!(ui.tip_depth(), 3);
    assert_eq!(ui.tip_locked(), 0);

    let l3 = ui.tip_rect(3).unwrap();
    move_to(&mut ui, center(l3));
    ui.pointer_pressed(center(l3).0, center(l3).1);
    settle(&mut ui);
    assert_eq!(
        ui.tip_locked(),
        3,
        "a click locks the level and every parent"
    );

    // Pointer leaves everything: the locked chain stays open.
    move_to(&mut ui, (W * 0.5, H * 0.9));
    assert_eq!(ui.tip_depth(), 3);
    assert_eq!(ui.tip_locked(), 3);

    // Come back and walk through the third tooltip: it stays, and its rows
    // highlight (hover is tracked on the retained nodes).
    let l3 = ui.tip_rect(3).unwrap();
    let mut hovered_rows = std::collections::BTreeSet::new();
    for step in 0..12 {
        let t = step as f32 / 11.0;
        move_to(&mut ui, (l3.x + l3.w * 0.5, l3.y + l3.h * (0.3 + 0.65 * t)));
        assert_eq!(ui.tip_depth(), 3, "step {step}");
        if let Some(h) = ui.hovered {
            hovered_rows.insert(format!("{h:?}"));
        }
    }
    assert!(
        hovered_rows.len() >= 2,
        "pointer crossed several rows: {hovered_rows:?}"
    );

    // Hovering a parent level while locked keeps the deeper locked levels.
    let l1 = ui.tip_rect(1).unwrap();
    move_to(&mut ui, (l1.x + 6.0, l1.y + 6.0));
    assert_eq!(ui.tip_depth(), 3);

    // Escape closes the deepest level first; clicking outside dismisses the rest.
    ui.key(Key::Escape, false);
    settle(&mut ui);
    assert_eq!(ui.tip_depth(), 2);
    assert_eq!(ui.tip_locked(), 2);
    ui.pointer_pressed(W * 0.5, H * 0.9);
    settle(&mut ui);
    assert_eq!(ui.tip_depth(), 0);
    assert_eq!(ui.tip_locked(), 0);
}

#[test]
fn hovering_another_header_replaces_a_locked_tooltip() {
    let mut ui = new_ui();
    go(&mut ui, |u| u.header_center(1));
    let l1 = ui.tip_rect(1).unwrap();
    ui.pointer_pressed(corner(l1).0, corner(l1).1);
    assert_eq!(ui.tip_locked(), 1);
    go(&mut ui, |u| u.header_center(3));
    assert_eq!(ui.tip_depth(), 1);
    assert_eq!(ui.tip_anchor(1), Some(Anchor::Header(3)));
    assert_eq!(ui.tip_locked(), 0, "the new tooltip starts unlocked");
}

#[test]
fn scrolling_and_hover_do_not_grow_the_tree() {
    let mut ui = new_ui();
    let base = ui.stats().nodes;
    for i in 0..200 {
        ui.scroll_by(if i % 2 == 0 { 97.0 } else { -41.0 });
        ui.pointer_moved(200.0 + i as f32, 300.0);
        settle(&mut ui);
    }
    assert_eq!(ui.stats().nodes, base);
}

#[test]
fn scrollbar_thumb_stays_inside_the_viewport_and_follows_the_scroll() {
    let mut ui = new_ui();
    let (thumb0, view) = ui.thumb_and_viewport();
    assert!(
        thumb0.w > 0.0 && thumb0.h > 0.0,
        "thumb is laid out: {thumb0:?}"
    );
    assert!(thumb0.y >= view.y && thumb0.bottom() <= view.bottom() + 0.5);
    assert!(thumb0.right() <= view.right(), "{thumb0:?} {view:?}");
    ui.scroll_by(1.0e9);
    settle(&mut ui);
    let (thumb1, view) = ui.thumb_and_viewport();
    assert!(thumb1.y > thumb0.y + 100.0, "{thumb0:?} -> {thumb1:?}");
    assert!(thumb1.bottom() <= view.bottom() + 0.5);
}

// -------------------------------------------------------- bench verdict ----

use bench::{Bench, Stages, Verdict};
use std::time::Duration;

/// A finished run: every frame has `cpu_ms` of CPU work, `gpu_ms` of GPU time
/// and waited `acquire_ms` for a drawable.
fn run_of(cpu_ms: f64, gpu_ms: f64, acquire_ms: f64, logical: (f64, f64)) -> Bench {
    let mut b = Bench::new((1920.0, 1080.0), true);
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(logical.0, logical.1);
        let stages = Stages {
            paint: d(cpu_ms),
            acquire: d(acquire_ms),
            ..Stages::default()
        };
        b.record(d(cpu_ms + acquire_ms), stages);
        // GPU clock consistent with the CPU period of the frames.
        b.set_gpu(i, d(gpu_ms), i as f64 * (cpu_ms + acquire_ms) * 1.0e6);
    }
    b
}

/// A finished run where every frame takes `ms` of work (0.1 ms of it GPU).
fn finished_run(ms: f64, logical: (f64, f64)) -> Bench {
    run_of(ms - 0.1, 0.1, 0.0, logical)
}

#[test]
fn work_time_excludes_acquire_and_adds_gpu_time() {
    // The field report: the whole frame period was the drawable wait.
    let b = run_of(0.4, 0.3, 16.0, (1920.0, 1080.0));
    assert_eq!(b.verdict(), Verdict::Pass, "{}", b.report("T", ""));
    let report = b.report("BENCH_RESULT", "");
    let last = report.lines().last().unwrap();
    assert!(last.contains("worst_work_ms=0.700"), "{last}");
    assert!(last.contains("acquire_max_ms=16.000"), "{last}");
    assert!(last.contains("period_max_ms=16.400"), "{last}");
    assert!(last.contains("cpu_work_ms=0.400") && last.contains("gpu_ms=0.300"));
    // CPU and GPU time add up: 6.5 + 1.6 = 8.1 ms is over the 8 ms gate, 6.5 + 1.5 is not.
    assert_eq!(
        run_of(6.5, 1.6, 0.0, (1920.0, 1080.0)).verdict(),
        Verdict::Fail
    );
    assert_eq!(
        run_of(6.5, 1.5, 0.0, (1920.0, 1080.0)).verdict(),
        Verdict::Pass
    );
    // A GPU-heavy frame fails even with an idle CPU.
    assert_eq!(
        run_of(0.2, 8.5, 0.0, (1920.0, 1080.0)).verdict(),
        Verdict::Fail
    );
}

#[test]
fn missing_gpu_time_or_unsupported_timestamps_make_the_run_invalid() {
    // GPU time for a few measured frames never arrived.
    let mut b = Bench::new((1920.0, 1080.0), true);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        b.record(Duration::from_millis(1), Stages::default());
        if i % 100 != 7 {
            b.set_gpu(i, Duration::from_micros(300), i as f64 * 1.0e6);
        }
    }
    assert_eq!(b.verdict(), Verdict::Invalid);
    assert!(b.gpu_missing() > 0);
    assert!(
        b.report("BENCH_RESULT", "")
            .contains("GPU süresi alınamadı")
    );
    // The adapter has no timestamp queries at all.
    let mut b = finished_run(1.0, (1920.0, 1080.0));
    b.validity.gpu_supported = false;
    assert_eq!(b.verdict(), Verdict::Invalid);
    assert!(b.report("BENCH_RESULT", "").contains("TIMESTAMP_QUERY"));
}

#[test]
fn verdict_is_pass_or_fail_only_when_the_conditions_held() {
    assert_eq!(finished_run(1.0, (1920.0, 1080.0)).verdict(), Verdict::Pass);
    assert_eq!(finished_run(9.0, (1920.0, 1080.0)).verdict(), Verdict::Fail);
    // Larger than required is allowed; smaller is not.
    assert_eq!(finished_run(1.0, (2560.0, 1440.0)).verdict(), Verdict::Pass);
    // The field report: a decorated window left 1920x1018.
    assert_eq!(
        finished_run(1.0, (1920.0, 1018.0)).verdict(),
        Verdict::Invalid
    );
    // Invalid wins over a failing time.
    assert_eq!(
        finished_run(9.0, (1512.0, 982.0)).verdict(),
        Verdict::Invalid
    );
}

#[test]
fn skipped_frames_rescales_resizes_and_software_adapters_invalidate() {
    for tweak in 0..4 {
        let mut b = finished_run(1.0, (1920.0, 1080.0));
        match tweak {
            0 => b.validity.skipped = 1,
            1 => b.validity.scale_changes = 1,
            2 => b.validity.resizes = 1,
            _ => b.validity.software_adapter = true,
        }
        assert_eq!(b.verdict(), Verdict::Invalid, "tweak {tweak}");
        let report = b.report("BENCH_RESULT", "");
        let last = report.lines().last().unwrap();
        assert!(last.ends_with("INVALID"), "{last}");
        assert!(report.contains("GEÇERSİZ:"));
    }
    let report = finished_run(1.0, (1920.0, 1080.0)).report("BENCH_RESULT", "");
    let last = report.lines().last().unwrap();
    assert!(last.contains("logical=1920x1080") && last.contains("skipped=0"));
    assert!(last.contains("gpu_missing=0"));
    assert!(last.ends_with("PASS"), "{last}");
    assert!(report.contains("en kötü 5 kare") && report.contains("acquire"));
    assert!(report.contains("iş süresi (kapı)"));
}

#[test]
fn a_run_with_a_changing_window_size_is_invalid() {
    let mut b = Bench::new((1920.0, 1080.0), true);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(if i == 700 { 2000.0 } else { 1920.0 }, 1080.0);
        b.record(Duration::from_millis(1), Stages::default());
        b.set_gpu(i, Duration::from_micros(100), i as f64 * 1.0e6);
    }
    assert_eq!(b.verdict(), Verdict::Invalid);
}

#[test]
fn a_skipped_frame_does_not_run_its_script_twice() {
    let mut ui = new_ui();
    let mut b = Bench::new((1920.0, 1080.0), true);
    assert!(b.step(&mut ui));
    let once = ui.scroll_y();
    assert!(once > 0.0, "frame 0 scrolls");
    assert!(b.step(&mut ui), "retry of the same frame");
    assert_eq!(ui.scroll_y(), once, "script was not applied again");
    b.record(Duration::from_millis(1), Stages::default());
    assert!(b.step(&mut ui));
    assert!(ui.scroll_y() > once, "the next frame runs its own script");
}

#[test]
fn a_cancelled_run_is_invalid_and_reports_without_panicking() {
    // Cancelled early: no samples at all, not even a full cold pass.
    let mut b = Bench::new((1920.0, 1080.0), true);
    b.validity.cancelled = true;
    assert_eq!(b.verdict(), Verdict::Invalid);
    let report = b.report("BENCH_RESULT", "");
    assert!(report.contains("iptal"));
    assert!(report.lines().last().unwrap().ends_with("INVALID"));
    // Cancelled mid-run, even with fast frames.
    let mut b = finished_run(1.0, (1920.0, 1080.0));
    b.validity.cancelled = true;
    assert_eq!(b.verdict(), Verdict::Invalid);
}

/// A run where `spike` is the paint time of frame `at` and every other frame
/// has 1 ms of CPU work and 0.3 ms of GPU time.
fn run_with_spike(at: usize, spike_ms: f64) -> Bench {
    let mut b = Bench::new((1920.0, 1080.0), true);
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        let cpu = if i == at { spike_ms } else { 1.0 };
        let stages = Stages {
            paint: d(cpu),
            ..Stages::default()
        };
        b.record(d(cpu), stages);
        b.set_gpu(i, d(0.3), i as f64 * 1.0e6);
    }
    b
}

#[test]
fn the_gate_covers_the_warm_pass_too() {
    // Cold pass worst 1.3 ms, but one warm-pass frame takes 8.6 ms of work.
    let warm = bench::PASS_FRAMES + 817;
    let b = run_with_spike(warm, 8.3);
    assert_eq!(b.verdict(), Verdict::Fail);
    let report = b.report("BENCH_RESULT", "");
    let last = report.lines().last().unwrap();
    assert!(last.contains("worst_pass=1 worst_frame=817"), "{last}");
    assert!(last.contains("worst_work_ms=8.600"), "{last}");
    assert!(last.contains("gate_ms=8 "), "{last}");
    assert!(report.contains(">8 ms: 1"), "{report}");
    assert!(last.ends_with("FAIL"), "{last}");
    // The same spike in the cold pass fails as well, and a quiet run passes.
    assert_eq!(run_with_spike(300, 8.3).verdict(), Verdict::Fail);
    assert_eq!(run_with_spike(300, 7.0).verdict(), Verdict::Pass);
    // Settle frames of pass 0 stay excluded.
    assert_eq!(run_with_spike(2, 20.0).verdict(), Verdict::Pass);
}

#[test]
fn cpu_work_is_the_period_minus_acquire_not_just_the_stage_sum() {
    // 1 ms in stage timers, but the frame period is 3 ms with 0.5 ms of acquire:
    // 1.5 ms of time outside the stage timers stays in the work time.
    let mut b = Bench::new((1920.0, 1080.0), true);
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        let stages = Stages {
            paint: d(1.0),
            acquire: d(0.5),
            ..Stages::default()
        };
        b.record(d(3.0), stages);
        b.set_gpu(i, d(1.0), i as f64 * 3.0e6);
    }
    // work = (3.0 - 0.5) + 1.0 = 3.5 ms
    assert_eq!(b.verdict(), Verdict::Pass);
    let report = b.report("BENCH_RESULT", "");
    let last = report.lines().last().unwrap();
    assert!(last.contains("worst_work_ms=3.500"), "{last}");
    assert!(last.contains("cpu_work_ms=2.500"), "{last}");
    assert!(report.contains("aşamasız (bilgi)"));
    // Enough more time outside the stages (8 ms period) and the gate is crossed.
    let mut b = Bench::new((1920.0, 1080.0), true);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        let stages = Stages {
            paint: d(1.0),
            acquire: d(0.5),
            ..Stages::default()
        };
        b.record(d(8.0), stages);
        b.set_gpu(i, d(1.0), i as f64 * 8.0e6);
    }
    assert_eq!(b.verdict(), Verdict::Fail);
}

#[test]
fn zero_or_backward_gpu_stamps_are_not_a_zero_millisecond_measurement() {
    use bench::gpu_duration;
    assert_eq!(gpu_duration(0, 5_000, 1.0), None, "query never written");
    assert_eq!(gpu_duration(5_000, 5_000, 1.0), None, "equal stamps");
    assert_eq!(gpu_duration(9_000, 5_000, 1.0), None, "backward stamps");
    assert_eq!(gpu_duration(1_000, 5_000, 0.0), None, "no tick period");
    assert_eq!(gpu_duration(1_000, 5_000, f64::NAN), None);
    assert_eq!(
        gpu_duration(1_000, 3_001_000, 1.0),
        Some(Duration::from_millis(3))
    );
    // Ticks of 41.667 ns (24 MHz) scale accordingly.
    let d = gpu_duration(1_000, 1_000 + 96_000, 1000.0 / 24.0).unwrap();
    assert!((d.as_secs_f64() * 1000.0 - 4.0).abs() < 1e-3);
}

#[test]
fn a_wrong_gpu_tick_scale_invalidates_the_run() {
    // GPU clock advances 40x slower than the CPU frames: ticks misread as 1 ns
    // when they are really ~41.7 ns would look exactly like this.
    let mut b = Bench::new((1920.0, 1080.0), true);
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        b.record(
            d(1.0),
            Stages {
                paint: d(1.0),
                ..Stages::default()
            },
        );
        b.set_gpu(i, d(0.1), i as f64 * 1.0e6 / 40.0);
    }
    assert_eq!(b.verdict(), Verdict::Invalid);
    let report = b.report("BENCH_RESULT", "");
    assert!(report.contains("GPU zaman ölçeği tutarsız"));
    assert!(report.lines().last().unwrap().contains("gpu_scale=0.025"));
    // A consistent clock (ratio 1.0) is fine; so is 10% drift.
    assert!(
        run_of(1.0, 0.1, 0.0, (1920.0, 1080.0))
            .problems()
            .is_empty()
    );
}

// ------------------------------------------------- GPU diagnostics (M4) ----

#[test]
fn stamp_classes_are_told_apart() {
    use bench::{StampClass as C, classify_stamps as c};
    assert_eq!(c(1_000, 5_000, 1.0), C::Ok);
    assert_eq!(c(0, 5_000, 1.0), C::StartZero);
    assert_eq!(c(5_000, 0, 1.0), C::EndZero);
    assert_eq!(c(0, 0, 1.0), C::BothZero);
    assert_eq!(c(5_000, u64::MAX, 1.0), C::ErrorValue);
    assert_eq!(c(u64::MAX, u64::MAX, 1.0), C::ErrorValue);
    assert_eq!(c(7, 7, 1.0), C::Equal);
    assert_eq!(c(9, 7, 1.0), C::Inverted);
    assert_eq!(c(1, 2, 0.0), C::BadPeriod);
    // An error value as the end stamp is not a multi-second GPU time.
    assert_eq!(bench::gpu_duration(5_000, u64::MAX, 1.0), None);
}

/// A run where every frame is `ms` of CPU work; `read` gives the raw stamps
/// `(t0, t1)` of the timestamp readback of frame `i`, or `None` (never read).
fn run_with_reads(read: impl Fn(usize) -> Option<(u64, u64)>) -> Bench {
    let mut b = Bench::new((1920.0, 1080.0), true);
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        b.record(
            d(1.0),
            Stages {
                paint: d(1.0),
                ..Stages::default()
            },
        );
        b.set_submit(
            i,
            bench::SubmitInfo {
                inflight: (i % 3) as u8,
                submit_ns: i as f64 * 1.0e6,
                slot: true,
            },
        );
        if let Some((t0, t1)) = read(i) {
            b.set_read(
                bench::GpuRead {
                    frame: i,
                    slot: i % 16,
                    t0,
                    t1,
                    late: None,
                    ready_after: d(0.5),
                },
                1.0,
            );
        }
    }
    b
}

#[test]
fn missing_gpu_times_are_explained_by_class() {
    // Frames: 0 mod 4 valid, 1 both-zero, 2 error value, 3 never read.
    let b = run_with_reads(|i| match i % 4 {
        0 => Some((i as u64 * 1_000_000 + 10, i as u64 * 1_000_000 + 200_010)),
        1 => Some((0, 0)),
        2 => Some((5, u64::MAX)),
        _ => None,
    });
    assert_eq!(b.verdict(), Verdict::Invalid);
    let report = b.report("BENCH_RESULT", "");
    assert!(report.contains("GPU zaman damgası teşhisi"), "{report}");
    assert!(report.contains("ikisi=0 "), "{report}");
    assert!(report.contains("hata değeri (u64::MAX) "), "{report}");
    assert!(report.contains("okunmadı "), "{report}");
    assert!(report.contains("geçersiz örnek:"), "{report}");
    assert!(report.contains("uçuştaki kare sayısına göre"), "{report}");
    assert!(report.contains("faz bazında geçerli oran"), "{report}");
    // Only a quarter of the frames has a GPU time.
    let missing = b.gpu_missing();
    assert!(
        missing > 2 * bench::PASS_FRAMES * 3 / 4 - 20
            && missing < 2 * bench::PASS_FRAMES * 3 / 4 + 20,
        "{missing}"
    );
}

#[test]
fn overlapping_passes_show_up_as_queueing() {
    // Every frame is submitted 1 ms after the previous one; the GPU pass of
    // frame i starts at i ms + 5 ms but lasts 3 ms: each pass starts while the
    // previous one is still running.
    let b = run_with_reads(|i| {
        let start = i as u64 * 1_000_000 + 5_000_000;
        Some((start, start + 3_000_000))
    });
    let report = b.report("BENCH_RESULT", "");
    assert!(report.contains("> 2 ms"), "{report}");
    // Every measured pass starts before its predecessor (1 ms earlier, 3 ms long) ends.
    let line = report
        .lines()
        .find(|l| l.trim_start().starts_with("> 2 ms"))
        .unwrap();
    assert!(line.contains("çakışma 2995/2995"), "{line}");
    assert_eq!(b.gpu_missing(), 0);
}

#[test]
fn unaccounted_time_is_itemised_and_closes() {
    // period = acquire + stage sum + query + the five gap parts: the residual
    // ("kalan") must be zero.
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    let mut b = Bench::new((1920.0, 1080.0), true);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        let stages = Stages {
            paint: d(0.5),
            submit: d(0.2),
            acquire: d(3.0),
            query: d(0.01),
            ..Stages::default()
        };
        b.record(d(3.7), stages);
        let gap = bench::GapParts {
            tail: d(0.2),
            events: d(0.1),
            about: d(0.05),
            os_loop: d(1.0),
            pre: d(0.04),
        };
        // period = 3.0 + 0.7 + 0.01 + 1.39
        b.set_period(d(5.1));
        b.set_gap(gap);
        b.set_gpu(i, d(0.2), i as f64 * 5.1e6);
    }
    let report = b.report("BENCH_RESULT", "");
    assert!(report.contains("aşamasız süre dökümü"), "{report}");
    let kalan: Vec<&str> = report
        .lines()
        .filter(|l| l.trim_start().starts_with("kalan"))
        .collect();
    assert_eq!(kalan.len(), 2, "{report}");
    for l in kalan {
        assert!(l.contains("0.000 / 0.000 / 0.000"), "{l}");
    }
    assert!(report.contains("döngü/OS 1.000"), "{report}");
    // The gap shows in the work time (conservative), as before: 5.1 - 3.0 + 0.2.
    assert!(
        report
            .lines()
            .last()
            .unwrap()
            .contains("worst_work_ms=2.300")
    );
}

#[test]
fn gpu_sync_wait_is_not_work_and_is_labelled() {
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    let mut b = Bench::new((1920.0, 1080.0), true);
    b.sync_mode = true;
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        let stages = Stages {
            paint: d(1.0),
            sync: d(8.0),
            ..Stages::default()
        };
        b.record(d(9.0), stages);
        b.set_gpu(i, d(0.5), i as f64 * 9.0e6);
    }
    // 9 ms period of which 8 ms was the GPU wait: 1 ms CPU + 0.5 ms GPU. The
    // numbers would pass, but a gpu-sync run is a diagnosis, never a gate result.
    assert_eq!(b.verdict(), Verdict::Diagnostic, "{}", b.report("T", ""));
    let report = b.report("BENCH_RESULT", "");
    let last = report.lines().last().unwrap();
    assert!(
        last.contains("worst_work_ms=1.500")
            && last.contains("mode=gpu_sync")
            && last.ends_with("DIAG"),
        "{last}"
    );
    assert!(!last.ends_with("PASS") && !last.ends_with("FAIL"), "{last}");
    assert!(report.contains("TEŞHİS:"), "{report}");
    let free = run_of(1.0, 0.5, 0.0, (1920.0, 1080.0)).report("BENCH_RESULT", "");
    assert!(free.lines().last().unwrap().contains("mode=free"));
}

#[test]
fn a_late_resolve_rescues_frames_the_in_frame_resolve_missed() {
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    let mut b = Bench::new((1920.0, 1080.0), true);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        b.record(
            d(1.0),
            Stages {
                paint: d(1.0),
                ..Stages::default()
            },
        );
        b.set_submit(i, bench::SubmitInfo::default());
        let start = i as u64 * 1_000_000 + 7;
        // The in-frame resolve read zeros for 3 frames in 4; the late one is always fine.
        let (t0, t1) = if i % 4 == 0 {
            (start, start + 200_000)
        } else {
            (0, 0)
        };
        b.set_read(
            bench::GpuRead {
                frame: i,
                slot: i % 16,
                t0,
                t1,
                late: Some((start, start + 200_000)),
                ready_after: d(0.4),
            },
            1.0,
        );
    }
    assert_eq!(b.gpu_missing(), 0);
    assert_eq!(b.verdict(), Verdict::Pass, "{}", b.report("T", ""));
    let report = b.report("BENCH_RESULT", "");
    assert!(report.contains("kare içi çözümleme"), "{report}");
    assert!(report.contains("ikisi=0 "), "{report}");
    assert!(report.contains("geç çözümlemeden 2"), "{report}");
    // A late resolve that is just as empty rescues nothing.
    let mut c = Bench::new((1920.0, 1080.0), true);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        c.observe_size(1920.0, 1080.0);
        c.record(d(1.0), Stages::default());
        c.set_read(
            bench::GpuRead {
                frame: i,
                slot: i % 16,
                t0: 0,
                t1: 0,
                late: Some((0, 0)),
                ready_after: d(0.4),
            },
            1.0,
        );
    }
    assert_eq!(
        c.gpu_missing(),
        bench::PASSES * bench::PASS_FRAMES - bench::SETTLE_FRAMES
    );
    assert_eq!(c.verdict(), Verdict::Invalid);
}

#[test]
fn gpu_sync_run_never_passes_or_fails_whatever_the_numbers() {
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    for (cpu_ms, gpu_ms) in [(0.2, 0.1), (3.0, 3.0), (6.0, 9.0)] {
        let mut b = Bench::new((1920.0, 1080.0), true);
        b.sync_mode = true;
        for i in 0..bench::PASSES * bench::PASS_FRAMES {
            b.observe_size(1920.0, 1080.0);
            b.record(
                d(cpu_ms),
                Stages {
                    paint: d(cpu_ms),
                    ..Stages::default()
                },
            );
            b.set_gpu(i, d(gpu_ms), i as f64 * cpu_ms * 1.0e6);
        }
        let v = b.verdict();
        assert_eq!(v, Verdict::Diagnostic, "cpu {cpu_ms} gpu {gpu_ms}");
        assert_eq!(v.label(), "DIAG");
        assert!(
            b.report("BENCH_RESULT", "")
                .lines()
                .last()
                .unwrap()
                .ends_with("DIAG"),
            "cpu {cpu_ms} gpu {gpu_ms}"
        );
    }
}

#[test]
fn stale_pair_is_told_from_a_fresh_one() {
    use bench::{StampClass as C, classify_against as c};
    let prev = Some((1_000, 5_000));
    // No earlier use of the slot: nothing to compare with.
    assert_eq!(c(1_000, 5_000, 1.0, None), C::Ok);
    // The slot's previous pair, read back again.
    assert_eq!(c(1_000, 5_000, 1.0, prev), C::Stale);
    // Only the end stamp was rewritten: the pass would have begun before the old one ended.
    assert_eq!(c(1_000, 9_000, 1.0, prev), C::Stale);
    assert_eq!(c(5_000, 9_000, 1.0, prev), C::Stale);
    // A new pass begins after the previous one ended.
    assert_eq!(c(5_001, 9_000, 1.0, prev), C::Ok);
    // Other classes keep their own name.
    assert_eq!(c(0, 0, 1.0, prev), C::BothZero);
    assert_eq!(c(7, 7, 1.0, prev), C::Equal);
}

/// Frame `i` runs on slot `i % 16`; its pass is `[i * 1e6, i * 1e6 + 200_000]` ns.
fn pass_of(i: usize) -> (u64, u64) {
    (i as u64 * 1_000_000 + 7, i as u64 * 1_000_000 + 200_007)
}

fn run_with_slot_reads(read: impl Fn(usize) -> ((u64, u64), Option<(u64, u64)>)) -> Bench {
    let d = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
    let mut b = Bench::new((1920.0, 1080.0), true);
    for i in 0..bench::PASSES * bench::PASS_FRAMES {
        b.observe_size(1920.0, 1080.0);
        b.record(
            d(1.0),
            Stages {
                paint: d(1.0),
                ..Stages::default()
            },
        );
        b.set_submit(i, bench::SubmitInfo::default());
        let ((t0, t1), late) = read(i);
        b.set_read(
            bench::GpuRead {
                frame: i,
                slot: i % 16,
                t0,
                t1,
                late,
                ready_after: d(0.4),
            },
            1.0,
        );
    }
    b
}

#[test]
fn a_stale_late_read_is_not_a_gpu_time() {
    // No pass wrote stamps after the first use of each slot: the in-frame resolve
    // read zeros and the late one read what the slot's previous frame left there.
    let b = run_with_slot_reads(|i| {
        // What the slot still holds is the pass of its first (and last real) use.
        let late = pass_of(i % 16);
        ((0, 0), Some(late))
    });
    // Only the first use of each slot (frames 5..16 are measured) has a time.
    assert_eq!(b.gpu_missing(), bench::PASSES * bench::PASS_FRAMES - 16);
    assert_eq!(b.verdict(), Verdict::Invalid);
    let report = b.report("BENCH_RESULT", "");
    assert!(
        report.contains("bayat (yuvanın önceki kullanımı) "),
        "{report}"
    );
    // The old reading would have said "late resolve valid": it must not claim that.
    assert!(report.contains("geç çözümlemeden 11 kare"), "{report}");
}

#[test]
fn a_stale_in_frame_read_is_not_a_gpu_time_but_a_fresh_late_one_is() {
    // The in-frame resolve returns the previous use's pair; the late one is this frame's.
    let b = run_with_slot_reads(|i| {
        let stale = if i < 16 { (0, 0) } else { pass_of(i - 16) };
        (stale, Some(pass_of(i)))
    });
    assert_eq!(b.gpu_missing(), 0);
    assert_eq!(b.verdict(), Verdict::Pass, "{}", b.report("T", ""));
    let report = b.report("BENCH_RESULT", "");
    assert!(
        report.contains("bayat (yuvanın önceki kullanımı) "),
        "{report}"
    );
    // Every GPU time was the fresh one, so each stays near the pass length (0.2 ms).
    assert!(
        report.lines().last().unwrap().contains("gpu_ms=0.200"),
        "{report}"
    );
}

#[test]
fn a_gpu_pass_that_starts_before_an_earlier_frames_is_invalid() {
    let mut b = run_of(1.0, 0.5, 0.0, (1920.0, 1080.0));
    assert_eq!(b.verdict(), Verdict::Pass);
    assert_eq!(b.gpu_out_of_order(), 0);
    // Frame 500's stamps are really somebody else's: its pass "began" 100 ms early.
    b.set_gpu(500, Duration::from_secs_f64(0.0005), 400.0 * 1.0e6);
    assert_eq!(b.gpu_out_of_order(), 1);
    assert_eq!(b.verdict(), Verdict::Invalid);
    assert!(
        b.problems()
            .iter()
            .any(|p| p.contains("önceki bir karenin gerisinde")),
        "{:?}",
        b.problems()
    );
}
