//! Editing bidirectional text with a real `TextServerAdvanced` font: Left and Right follow the
//! shaped visual order through runs of both directions, and the caret of a right-to-left IME
//! composition sits at the composition cursor, in text inputs and text areas. Carets paint
//! over the full line, also where a run boundary splits them. A composition started over a
//! selection shows in place of the selected text, exactly where its commit lands.
//!
//! One `PlatformApp` per test binary, so every scenario runs inside the single test below.

use gedk::prelude::*;
use gedk::testing::TestApp;
use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    Backend, FontId, Modifiers, MonochromeSource, PlatformApp, PlatformConfig, TextDirection,
    TextEngine,
};

/// "שלום abc": four two-byte Hebrew letters (bytes 0..8), a space (8), then "abc" (9..12).
const HEBREW_THEN_LATIN: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD} abc";

#[test]
fn bidi_text_editing() {
    let Some(font_path) = find_noto_font(NotoFont::Hebrew).expect("font lookup") else {
        eprintln!("skipping: Noto Sans Hebrew not installed");
        return;
    };
    let platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        ..Default::default()
    })
    .expect("headless PlatformApp");
    let engine = |p: &PlatformApp| {
        let mut engine = p.text_engine();
        let font = engine.load_font_file(&font_path).expect("load font");
        (engine, font)
    };

    let (e, f) = engine(&platform);
    arrows_move_visually_through_mixed_runs_in_a_text_input(e, f);
    let (e, f) = engine(&platform);
    arrows_stay_logical_in_single_direction_text(e, f);
    let (e, f) = engine(&platform);
    arrows_move_visually_per_line_in_a_text_area(e, f);
    let (e, f) = engine(&platform);
    ime_caret_follows_the_composition_cursor_in_a_text_input(e, f);
    let (e, f) = engine(&platform);
    ime_caret_follows_the_composition_cursor_in_a_text_area(e, f);
    let (e, f) = engine(&platform);
    ime_composition_replaces_the_selection_in_a_text_input(e, f);
    let (e, f) = engine(&platform);
    ime_composition_replaces_the_selection_in_a_text_area(e, f);
    let (e, f) = engine(&platform);
    split_caret_paints_full_height_in_a_text_input(e, f);
    let (e, f) = engine(&platform);
    split_caret_paints_full_height_in_a_text_area(e, f);
    let (e, f) = engine(&platform);
    selection_collapse_follows_visual_edges_in_a_text_input(e, f);
    let (e, f) = engine(&platform);
    selection_collapse_in_rtl_with_embedded_ltr(e, f);
    let (e, f) = engine(&platform);
    selection_collapse_follows_visual_edges_in_a_text_area(e, f);
    let (e, f) = engine(&platform);
    selection_collapse_on_wrapped_second_line_in_a_text_area(e, f);
}

struct InputView {
    input: Entity<TextInputState>,
}

impl Render for InputView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p(px(16.0))
            .child(text_input(&self.input).w(px(300.0)))
    }
}

struct AreaView {
    area: Entity<TextInputState>,
}

impl Render for AreaView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p(px(16.0))
            .child(text_area(&self.area).w(px(360.0)).h(px(120.0)))
    }
}

fn input_harness(
    engine: TextEngine,
    font: FontId,
    text: &str,
    direction: TextDirection,
) -> TestApp<InputView> {
    let text = text.to_string();
    let mut harness = TestApp::open_window(400.0, 120.0, move |app| {
        let input =
            app.new_entity(|cx| TextInputState::new(cx).with_text(text).direction(direction));
        app.new_entity(|_| InputView { input })
    });
    harness.app_mut().attach_text_engine(engine, Some(font));
    harness.force_draw();
    harness.press_key("tab", Modifiers::empty());
    harness
}

fn input_cursor(h: &TestApp<InputView>) -> usize {
    h.read_root().input.read(h.app()).cursor_byte_offset()
}

/// Presses `key` once per expected offset and returns the offsets the caret visits.
fn walk<V: 'static + Render>(
    h: &mut TestApp<V>,
    key: &str,
    steps: usize,
    cursor: impl Fn(&TestApp<V>) -> usize,
) -> Vec<usize> {
    (0..steps)
        .map(|_| {
            h.press_key(key, Modifiers::empty());
            cursor(h)
        })
        .collect()
}

fn arrows_move_visually_through_mixed_runs_in_a_text_input(engine: TextEngine, font: FontId) {
    // Right to left, "שלום abc" shows as `abc םולש`: the Latin run sits at the left end.
    let mut h = input_harness(engine, font, HEBREW_THEN_LATIN, TextDirection::Rtl);

    // End puts the caret after `c`, right of "abc". Left walks through "abc" to the left edge
    // of the field and stays there.
    h.press_key("end", Modifiers::empty());
    assert_eq!(input_cursor(&h), 12);
    assert_eq!(walk(&mut h, "left", 4, input_cursor), [11, 10, 9, 9]);

    // Right walks back through "abc", across the space into the Hebrew run, to the right edge.
    assert_eq!(
        walk(&mut h, "right", 9, input_cursor),
        [10, 11, 12, 8, 6, 4, 2, 0, 0]
    );

    // From the right edge, Left crosses the Hebrew word and the space, then enters "abc" from
    // its right side.
    assert_eq!(
        walk(&mut h, "left", 8, input_cursor),
        [2, 4, 6, 8, 9, 11, 10, 9]
    );

    // Shift extends the selection along the same visual path.
    h.press_key("end", Modifiers::empty());
    h.press_key("left", Modifiers::SHIFT);
    h.press_key("left", Modifiers::SHIFT);
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "bc");

    // Word steps stop at the visual edges of words.
    h.press_key("home", Modifiers::empty());
    h.press_key("left", Modifiers::CTRL);
    assert_eq!(input_cursor(&h), 8, "left edge of the Hebrew word");
    h.press_key("left", Modifiers::CTRL);
    assert_eq!(input_cursor(&h), 9, "left edge of abc");
    h.press_key("right", Modifiers::CTRL);
    assert_eq!(input_cursor(&h), 12, "right edge of abc");
    h.press_key("right", Modifiers::CTRL);
    assert_eq!(input_cursor(&h), 0, "right edge of the Hebrew word");
}

fn arrows_stay_logical_in_single_direction_text(engine: TextEngine, font: FontId) {
    let mut h = input_harness(
        engine,
        font,
        "\u{05E9}\u{05DC}\u{05D5}\u{05DD}",
        TextDirection::Rtl,
    );
    h.press_key("home", Modifiers::empty());
    assert_eq!(walk(&mut h, "left", 5, input_cursor), [2, 4, 6, 8, 8]);
    assert_eq!(walk(&mut h, "right", 2, input_cursor), [6, 4]);
}

fn arrows_move_visually_per_line_in_a_text_area(engine: TextEngine, font: FontId) {
    // Left to right, "ab שלום cd" shows as `ab םולש cd`; "xyz" follows on its own line.
    // Bytes: "ab " 0..3, the Hebrew word 3..11, " cd" 11..14, newline 14, "xyz" 15..18.
    let mut h = TestApp::open_window(400.0, 160.0, |app| {
        let area = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .with_text("ab \u{05E9}\u{05DC}\u{05D5}\u{05DD} cd\nxyz")
                .direction(TextDirection::Ltr)
        });
        app.new_entity(|_| AreaView { area })
    });
    h.app_mut().attach_text_engine(engine, Some(font));
    h.force_draw();
    h.press_key("tab", Modifiers::empty());
    let cursor = |h: &TestApp<AreaView>| h.read_root().area.read(h.app()).cursor_byte_offset();

    h.press_key("up", Modifiers::empty());
    h.press_key("home", Modifiers::empty());
    assert_eq!(cursor(&h), 0);
    // Right crosses "ab ", enters the Hebrew word at its left edge (its logical end), walks it
    // right to left in logical terms, leaves through the space, and moves on to the next line.
    assert_eq!(
        walk(&mut h, "right", 11, cursor),
        [1, 2, 3, 9, 7, 5, 3, 12, 13, 14, 15]
    );
    // Left from the start of "xyz" returns to the right edge of the first line, then back
    // through it.
    assert_eq!(walk(&mut h, "left", 5, cursor), [14, 13, 12, 11, 5]);
}

/// Composes "שלום" with the IME cursor at character `cursor` and returns the IME caret's x.
fn compose<V: 'static + Render>(h: &mut TestApp<V>, cursor: i32) -> f32 {
    h.send_ime_preedit("\u{05E9}\u{05DC}\u{05D5}\u{05DD}", cursor, cursor);
    h.window().ime_state().cursor_rect.origin.x.0
}

fn ime_caret_follows_the_composition_cursor_in_a_text_input(engine: TextEngine, font: FontId) {
    // Right to left, the composition's logical start is its right edge.
    let mut h = input_harness(engine, font, "", TextDirection::Rtl);
    let (start, middle, end) = (compose(&mut h, 0), compose(&mut h, 2), compose(&mut h, 4));
    assert!(
        start > middle && middle > end,
        "text input IME caret x at 0, 2, 4: {start}, {middle}, {end}"
    );
}

fn ime_caret_follows_the_composition_cursor_in_a_text_area(engine: TextEngine, font: FontId) {
    let mut h = TestApp::open_window(400.0, 160.0, |app| {
        let area =
            app.new_entity(|cx| TextInputState::new_multiline(cx).direction(TextDirection::Rtl));
        app.new_entity(|_| AreaView { area })
    });
    h.app_mut().attach_text_engine(engine, Some(font));
    h.force_draw();
    h.press_key("tab", Modifiers::empty());
    let (start, middle, end) = (compose(&mut h, 0), compose(&mut h, 2), compose(&mut h, 4));
    assert!(
        start > middle && middle > end,
        "text area IME caret x at 0, 2, 4: {start}, {middle}, {end}"
    );
}

/// The painted glyph sprites as `(glyph, x, y)`, in paint order.
fn glyph_sprites<V: 'static + Render>(h: &TestApp<V>) -> Vec<(i32, f32, f32)> {
    h.window()
        .scene()
        .monochrome_sprites()
        .iter()
        .filter_map(|s| match s.source {
            MonochromeSource::Glyph { glyph_index, .. } => {
                Some((glyph_index, s.bounds.x, s.bounds.y))
            }
            _ => None,
        })
        .collect()
}

/// Composes "שלום" over the current selection, cancels, composes again and commits. The
/// composition paints exactly what the commit paints, with the IME caret where the commit puts
/// the caret, and the cancel restores the selection and its glyphs.
fn compose_over_selection_then_commit<V: 'static + Render>(
    h: &mut TestApp<V>,
    selected: impl Fn(&TestApp<V>) -> std::ops::Range<usize>,
) {
    const WORD: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
    let selection = selected(h);
    assert!(!selection.is_empty());
    let before = glyph_sprites(h);

    h.send_ime_preedit(WORD, 4, 4);
    let composing = glyph_sprites(h);
    let composing_caret = h.window().ime_state().cursor_rect.origin;

    h.send_ime_preedit("", 0, 0);
    assert_eq!(
        selected(h),
        selection,
        "a cancelled composition keeps the selection"
    );
    assert_eq!(
        glyph_sprites(h),
        before,
        "a cancelled composition restores the text"
    );

    h.send_ime_preedit(WORD, 4, 4);
    h.send_ime_commit(WORD);
    assert_eq!(
        glyph_sprites(h),
        composing,
        "the composition shows the text its commit produces"
    );
    assert_eq!(h.window().ime_state().cursor_rect.origin, composing_caret);
}

fn ime_composition_replaces_the_selection_in_a_text_input(engine: TextEngine, font: FontId) {
    // Right to left, "שלום abc" shows as `abc םולש`; select "abc" from its right edge.
    let mut h = input_harness(engine, font, HEBREW_THEN_LATIN, TextDirection::Rtl);
    h.press_key("end", Modifiers::empty());
    for _ in 0..3 {
        h.press_key("left", Modifiers::SHIFT);
    }
    let selected = |h: &TestApp<InputView>| h.read_root().input.read(h.app()).selected_range();
    assert_eq!(selected(&h), 9..12);
    compose_over_selection_then_commit(&mut h, selected);
    assert_eq!(
        h.read_root().input.read(h.app()).text(),
        "\u{05E9}\u{05DC}\u{05D5}\u{05DD} \u{05E9}\u{05DC}\u{05D5}\u{05DD}"
    );
}

fn ime_composition_replaces_the_selection_in_a_text_area(engine: TextEngine, font: FontId) {
    // The selection spans both lines, so the composition collapses them into one.
    let mut h = TestApp::open_window(400.0, 160.0, |app| {
        let area = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .with_text("ab \u{05E9}\u{05DC}\u{05D5}\u{05DD} cd\nxyz")
                .direction(TextDirection::Ltr)
        });
        app.new_entity(|_| AreaView { area })
    });
    h.app_mut().attach_text_engine(engine, Some(font));
    h.force_draw();
    h.press_key("tab", Modifiers::empty());
    // Select from after "ab " to the end of the second line.
    h.press_key("home", Modifiers::CTRL);
    for _ in 0..3 {
        h.press_key("right", Modifiers::empty());
    }
    h.press_key("end", Modifiers::CTRL | Modifiers::SHIFT);
    let selected = |h: &TestApp<AreaView>| h.read_root().area.read(h.app()).selected_range();
    assert_eq!(selected(&h), 3..18);
    compose_over_selection_then_commit(&mut h, selected);
    assert_eq!(
        h.read_root().area.read(h.app()).text(),
        "ab \u{05E9}\u{05DC}\u{05D5}\u{05DD}"
    );
}

/// "abc שלום": "abc" (bytes 0..3), a space (3), then four two-byte Hebrew letters (4..12).
/// Left to right it shows as `abc םולש`, so offset 4 sits both after the space, at the left edge
/// of the Hebrew run, and before `ש`, at its right edge.
const LATIN_THEN_HEBREW: &str = "abc \u{05E9}\u{05DC}\u{05D5}\u{05DD}";

const CARET_RED: u32 = 0xff0000;

struct RedCaretInput {
    input: Entity<TextInputState>,
}

impl Render for RedCaretInput {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().p(px(16.0)).child(
            text_input(&self.input)
                .w(px(300.0))
                .caret_color(rgb(CARET_RED)),
        )
    }
}

struct RedCaretArea {
    area: Entity<TextInputState>,
}

impl Render for RedCaretArea {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().p(px(16.0)).child(
            text_area(&self.area)
                .w(px(360.0))
                .h(px(120.0))
                .caret_color(rgb(CARET_RED)),
        )
    }
}

/// Painted caret quads `(x, y, width, height)`: the opaque primary caret and the translucent
/// marker for the other half of a split caret.
#[derive(Debug)]
struct CaretQuads {
    primary: Vec<(f32, f32, f32, f32)>,
    secondary: Vec<(f32, f32, f32, f32)>,
}

fn caret_quads<V: 'static + Render>(h: &TestApp<V>) -> CaretQuads {
    let mut quads = CaretQuads {
        primary: Vec::new(),
        secondary: Vec::new(),
    };
    for q in h.window().scene().quads() {
        let [r, g, b, a] = q.background;
        if r < 0.9 || g > 0.1 || b > 0.1 || a <= 0.0 {
            continue;
        }
        let rect = (q.bounds.x, q.bounds.y, q.bounds.width, q.bounds.height);
        if a > 0.99 {
            quads.primary.push(rect);
        } else {
            quads.secondary.push(rect);
        }
    }
    quads
}

/// Rows and columns of opaque caret-red pixels in the frame, rendered through the offscreen GL
/// renderer, or `None` without a GL context.
#[cfg(target_os = "linux")]
fn rendered_caret_pixels<V: 'static + Render>(
    h: &TestApp<V>,
    width: u32,
    height: u32,
) -> Option<(Vec<usize>, Vec<usize>)> {
    let mut gl = gedk_renderer::OffscreenGlRenderer::new().ok()?;
    let engine = h.app().text_engine().expect("text engine");
    let pixels = gl
        .render_scene_with_text_to_rgba(
            h.window().scene(),
            engine,
            width,
            height,
            1.0,
            [1.0, 1.0, 1.0, 1.0],
        )
        .expect("offscreen render");
    let mut rows = std::collections::BTreeSet::new();
    let mut cols = std::collections::BTreeSet::new();
    for (i, p) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if p[0] > 200 && p[1] < 60 && p[2] < 60 {
            rows.insert(i / width as usize);
            cols.insert(i % width as usize);
        }
    }
    Some((rows.into_iter().collect(), cols.into_iter().collect()))
}

/// A painted caret quad `(x, y, width, height)`.
type Quad = (f32, f32, f32, f32);

/// Walks the caret from Home with Right and checks every painted caret against the one at the
/// end of the line, where the text server's caret already spans the line. Returns the x of the
/// caret before the space and the `(primary, marker)` quads at each visit of offset 4, where
/// the caret splits.
fn walk_and_check_caret_heights<V: 'static + Render>(
    h: &mut TestApp<V>,
    cursor: impl Fn(&TestApp<V>) -> usize,
) -> (f32, Vec<(Quad, Quad)>) {
    h.press_key("end", Modifiers::empty());
    h.force_draw();
    let end = caret_quads(h);
    assert_eq!(end.primary.len(), 1, "one caret at the end: {end:?}");
    let (_, line_y, _, line_h) = end.primary[0];
    assert!(line_h > 12.0, "end-of-line caret spans the line: {end:?}");

    h.press_key("home", Modifiers::empty());
    let mut splits = Vec::new();
    let mut before_space_x = None;
    // Stops: 0, 1, 2, 3, 4 (after the space), 10, 8, 6, 4 (before `ש`).
    for _ in 0..9 {
        h.force_draw();
        let at = cursor(h);
        let quads = caret_quads(h);
        assert_eq!(quads.primary.len(), 1, "one caret at {at}: {quads:?}");
        let (x, y, _, height) = quads.primary[0];
        assert_eq!(
            (y, height),
            (line_y, line_h),
            "caret at offset {at} spans the line: {quads:?}"
        );
        if at == 3 {
            before_space_x = Some(x);
        }
        if at == 4 {
            assert_eq!(quads.secondary.len(), 1, "split caret marker: {quads:?}");
            splits.push((quads.primary[0], quads.secondary[0]));
        } else {
            assert!(quads.secondary.is_empty(), "no split at {at}: {quads:?}");
        }
        h.press_key("right", Modifiers::empty());
    }
    (
        before_space_x.expect("Right stops before the space"),
        splits,
    )
}

/// Right reaches offset 4 twice: first across the space, at the left edge of the Hebrew run,
/// then across the Hebrew word, at its right edge before `ש`. The primary caret follows the
/// side it came from, and the marker shows the other half.
fn check_split_visits(before_space_x: f32, splits: &[(Quad, Quad)]) {
    let [
        (after_space, after_space_marker),
        (before_shin, before_shin_marker),
    ] = splits
    else {
        panic!("Right visits offset 4 twice: {splits:?}");
    };
    assert!(
        after_space.0 > before_space_x && after_space.0 < after_space_marker.0,
        "caret after the space sits left of its marker: before space {before_space_x}, \
         {after_space:?}, marker {after_space_marker:?}"
    );
    assert!(
        (before_shin.0 - after_space_marker.0).abs() <= 2.0
            && (before_shin_marker.0 - after_space.0).abs() <= 2.0,
        "the halves swap: {splits:?}"
    );
    assert!(
        after_space_marker.3 < after_space.3,
        "the marker is the half-height half: {splits:?}"
    );
}

fn split_caret_paints_full_height_in_a_text_input(engine: TextEngine, font: FontId) {
    let mut h = TestApp::open_window(400.0, 120.0, |app| {
        let input = app.new_entity(|cx| {
            TextInputState::new(cx)
                .with_text(LATIN_THEN_HEBREW)
                .direction(TextDirection::Ltr)
        });
        app.new_entity(|_| RedCaretInput { input })
    });
    h.app_mut().attach_text_engine(engine, Some(font));
    h.force_draw();
    h.press_key("tab", Modifiers::empty());
    let cursor =
        |h: &TestApp<RedCaretInput>| h.read_root().input.read(h.app()).cursor_byte_offset();

    let (before_space_x, splits) = walk_and_check_caret_heights(&mut h, cursor);
    check_split_visits(before_space_x, &splits);

    // The rendered frame shows the caret after the space over the whole line.
    h.press_key("home", Modifiers::empty());
    for _ in 0..4 {
        h.press_key("right", Modifiers::empty());
    }
    h.force_draw();
    assert_eq!(cursor(&h), 4);
    #[cfg(target_os = "linux")]
    if let Some((rows, cols)) = rendered_caret_pixels(&h, 400, 120) {
        let (x, y, _, height) = splits[0].0;
        assert_eq!(rows.len() as f32, height, "rendered caret rows: {rows:?}");
        assert_eq!(
            rows.first().copied(),
            Some(y as usize),
            "rendered caret top"
        );
        assert!(
            cols.iter().all(|&c| (c as f32 - x).abs() <= 2.0),
            "rendered caret columns {cols:?} at x {x}"
        );
    }
}

fn split_caret_paints_full_height_in_a_text_area(engine: TextEngine, font: FontId) {
    let mut h = TestApp::open_window(400.0, 160.0, |app| {
        let area = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .with_text(LATIN_THEN_HEBREW)
                .direction(TextDirection::Ltr)
        });
        app.new_entity(|_| RedCaretArea { area })
    });
    h.app_mut().attach_text_engine(engine, Some(font));
    h.force_draw();
    h.press_key("tab", Modifiers::empty());
    let cursor = |h: &TestApp<RedCaretArea>| h.read_root().area.read(h.app()).cursor_byte_offset();

    let (before_space_x, splits) = walk_and_check_caret_heights(&mut h, cursor);
    check_split_visits(before_space_x, &splits);
}

/// "ab שלום cd": "ab " (0..3), four two-byte Hebrew letters (3..11), " cd" (11..14).
const MIXED_LTR: &str = "ab \u{05E9}\u{05DC}\u{05D5}\u{05DD} cd";

fn caret_origin<V: 'static + Render>(h: &mut TestApp<V>) -> (f32, f32) {
    h.force_draw();
    let origin = h.window().ime_state().cursor_rect.origin;
    (origin.x.0, origin.y.0)
}

fn selection_collapse_follows_visual_edges_in_a_text_input(engine: TextEngine, font: FontId) {
    // 1. LTR field with embedded RTL run: "ab שלום cd" shows as `ab םולש cd`.
    let mut h = input_harness(engine, font, MIXED_LTR, TextDirection::Ltr);
    h.press_key("home", Modifiers::CTRL);
    for _ in 0..4 {
        h.press_key("right", Modifiers::empty());
    }
    assert_eq!(input_cursor(&h), 9);
    let (vav_left_x, _) = caret_origin(&mut h);

    // Shift+Right crosses 'ו' (7..9) visually rightwards to byte 7.
    h.press_key("right", Modifiers::SHIFT);
    assert_eq!(input_cursor(&h), 7);
    assert_eq!(
        h.read_root().input.read(h.app()).selected_text(),
        "\u{05D5}"
    );
    let (vav_right_x, _) = caret_origin(&mut h);
    assert!(
        vav_right_x > vav_left_x,
        "visual right edge of 'ו' ({vav_right_x}) must sit right of its left edge ({vav_left_x})"
    );

    // Collapsing with Right keeps the caret at the selection's visual right edge (byte 7).
    h.press_key("right", Modifiers::empty());
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "");
    assert_eq!(input_cursor(&h), 7, "Right collapses to visual right edge");
    let (after_right_x, _) = caret_origin(&mut h);
    assert!(
        (after_right_x - vav_right_x).abs() <= 0.5,
        "Right collapse x ({after_right_x}) must stay at visual right edge ({vav_right_x})"
    );
    // Next Right continues rightwards across 'ל' to byte 5.
    h.press_key("right", Modifiers::empty());
    assert_eq!(input_cursor(&h), 5);

    // Re-select 'ו' and collapse with Left: caret must move to its visual left edge (byte 9).
    h.press_key("home", Modifiers::CTRL);
    for _ in 0..4 {
        h.press_key("right", Modifiers::empty());
    }
    h.press_key("right", Modifiers::SHIFT);
    assert_eq!(
        h.read_root().input.read(h.app()).selected_text(),
        "\u{05D5}"
    );
    h.press_key("left", Modifiers::empty());
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "");
    assert_eq!(input_cursor(&h), 9, "Left collapses to visual left edge");
    let (after_left_x, _) = caret_origin(&mut h);
    assert!(
        (after_left_x - vav_left_x).abs() <= 0.5,
        "Left collapse x ({after_left_x}) must land at visual left edge ({vav_left_x})"
    );

    // 2. Run-boundary affinity: selecting "ab " (0..3) and collapsing with Right keeps the caret
    // at the left edge of the Hebrew run (upstream at byte 3), not at the far right of "שלום".
    h.press_key("home", Modifiers::CTRL);
    for _ in 0..3 {
        h.press_key("right", Modifiers::SHIFT);
    }
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "ab ");
    let (before_hebrew_x, _) = caret_origin(&mut h);
    h.press_key("right", Modifiers::empty());
    assert_eq!(input_cursor(&h), 3);
    let (collapsed_boundary_x, _) = caret_origin(&mut h);
    assert!(
        (collapsed_boundary_x - before_hebrew_x).abs() <= 0.5 && collapsed_boundary_x < vav_left_x,
        "Right collapse of 'ab ' must keep upstream affinity at run boundary: \
         got {collapsed_boundary_x}, expected {before_hebrew_x} (< {vav_left_x})"
    );
    // Next Right steps into 'ם' to byte 9.
    h.press_key("right", Modifiers::empty());
    assert_eq!(input_cursor(&h), 9);

    // 3. From byte 3 (upstream, after "ab "), Shift+Right crosses 'ם' to byte 9, selecting
    // "שלו" (3..9) whose visual highlight spans [vav_left_x, hebrew_right_x]. Verify both Left
    // (byte 9, x == vav_left_x) and Right (byte 3, downstream, x > vav_right_x).
    h.press_key("home", Modifiers::CTRL);
    for _ in 0..3 {
        h.press_key("right", Modifiers::empty());
    }
    h.press_key("right", Modifiers::SHIFT);
    assert_eq!(
        h.read_root().input.read(h.app()).selected_text(),
        "\u{05E9}\u{05DC}\u{05D5}"
    );
    h.press_key("right", Modifiers::empty());
    assert_eq!(input_cursor(&h), 3, "Right collapses 'שלו' to byte 3");
    let (hebrew_right_x, _) = caret_origin(&mut h);
    assert!(
        hebrew_right_x > vav_right_x,
        "Right collapse x ({hebrew_right_x}) must sit at Hebrew right edge (> {vav_right_x})"
    );
    // Next Right steps across the space after "שלום" to byte 12 (before 'c').
    h.press_key("right", Modifiers::empty());
    assert_eq!(input_cursor(&h), 12);

    h.press_key("home", Modifiers::CTRL);
    for _ in 0..3 {
        h.press_key("right", Modifiers::empty());
    }
    h.press_key("right", Modifiers::SHIFT);
    h.press_key("left", Modifiers::empty());
    assert_eq!(input_cursor(&h), 9, "Left collapses 'שלו' to byte 9");
    let (hebrew_left_x, _) = caret_origin(&mut h);
    assert!(
        (hebrew_left_x - vav_left_x).abs() <= 0.5,
        "Left collapse x ({hebrew_left_x}) must sit at visual left edge ({vav_left_x})"
    );
}

fn selection_collapse_in_rtl_with_embedded_ltr(engine: TextEngine, font: FontId) {
    // RTL field "שלום abc" shows as `abc םולש`: "abc" (9..12) sits at the left end running LTR.
    let mut h = input_harness(engine, font, HEBREW_THEN_LATIN, TextDirection::Rtl);
    h.press_key("end", Modifiers::empty());
    assert_eq!(input_cursor(&h), 12);
    let (abc_right_x, _) = caret_origin(&mut h);

    h.press_key("left", Modifiers::SHIFT);
    h.press_key("left", Modifiers::SHIFT);
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "bc");
    assert_eq!(input_cursor(&h), 10);
    let (b_left_x, _) = caret_origin(&mut h);
    assert!(
        b_left_x < abc_right_x,
        "left of 'b' ({b_left_x}) must sit left of right of 'c' ({abc_right_x})"
    );

    // Left collapses to visual left edge of "bc" (byte 10), not logical end (byte 12).
    h.press_key("left", Modifiers::empty());
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "");
    assert_eq!(
        input_cursor(&h),
        10,
        "Left collapses embedded LTR 'bc' to visual left edge (byte 10)"
    );
    let (after_left_x, _) = caret_origin(&mut h);
    assert!(
        (after_left_x - b_left_x).abs() <= 0.5,
        "Left collapse x ({after_left_x}) must match left of 'b' ({b_left_x})"
    );

    // Right collapses to visual right edge of "bc" (byte 12), not logical start (byte 10).
    h.press_key("end", Modifiers::empty());
    h.press_key("left", Modifiers::SHIFT);
    h.press_key("left", Modifiers::SHIFT);
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "bc");
    h.press_key("right", Modifiers::empty());
    assert_eq!(h.read_root().input.read(h.app()).selected_text(), "");
    assert_eq!(
        input_cursor(&h),
        12,
        "Right collapses embedded LTR 'bc' to visual right edge (byte 12)"
    );
    let (after_right_x, _) = caret_origin(&mut h);
    assert!(
        (after_right_x - abc_right_x).abs() <= 0.5,
        "Right collapse x ({after_right_x}) must match right of 'c' ({abc_right_x})"
    );

    // Selecting inside the RTL Hebrew run "שלום" (2..6 = "לו"): Left goes to byte 6 (smaller x),
    // Right goes to byte 2 (larger x).
    h.press_key("home", Modifiers::empty());
    h.press_key("left", Modifiers::empty());
    assert_eq!(input_cursor(&h), 2);
    let (lamed_right_x, _) = caret_origin(&mut h);
    h.press_key("left", Modifiers::SHIFT);
    h.press_key("left", Modifiers::SHIFT);
    assert_eq!(
        h.read_root().input.read(h.app()).selected_text(),
        "\u{05DC}\u{05D5}"
    );
    let (vav_left_x, _) = caret_origin(&mut h);
    assert!(vav_left_x < lamed_right_x);

    h.press_key("right", Modifiers::empty());
    assert_eq!(input_cursor(&h), 2, "Right collapses 'לו' to byte 2");
    assert!((caret_origin(&mut h).0 - lamed_right_x).abs() <= 0.5);

    h.press_key("left", Modifiers::SHIFT);
    h.press_key("left", Modifiers::SHIFT);
    h.press_key("left", Modifiers::empty());
    assert_eq!(input_cursor(&h), 6, "Left collapses 'לו' to byte 6");
    assert!((caret_origin(&mut h).0 - vav_left_x).abs() <= 0.5);
}

fn selection_collapse_follows_visual_edges_in_a_text_area(engine: TextEngine, font: FontId) {
    struct NarrowAreaView {
        area: Entity<TextInputState>,
    }
    impl Render for NarrowAreaView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p(px(16.0))
                .child(text_area(&self.area).w(px(120.0)).h(px(180.0)))
        }
    }

    // Narrow 120px TextArea wraps "ab שלום cd abcdefghij" across visual lines.
    let mut h = TestApp::open_window(400.0, 240.0, |app| {
        let area = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .with_text("ab \u{05E9}\u{05DC}\u{05D5}\u{05DD} cd abcdefghij")
                .direction(TextDirection::Ltr)
        });
        app.new_entity(|_| NarrowAreaView { area })
    });
    h.app_mut().attach_text_engine(engine, Some(font));
    h.force_draw();
    h.press_key("tab", Modifiers::empty());
    let cursor =
        |h: &TestApp<NarrowAreaView>| h.read_root().area.read(h.app()).cursor_byte_offset();
    let selected =
        |h: &TestApp<NarrowAreaView>| h.read_root().area.read(h.app()).selected_text().to_owned();

    // Confirm soft wrapping occurred on line 0.
    h.press_key("home", Modifiers::CTRL);
    h.press_key("end", Modifiers::empty());
    let text_len = h.read_root().area.read(h.app()).text().len();
    assert!(
        cursor(&h) < text_len,
        "text area should wrap before end of text ({} < {text_len})",
        cursor(&h)
    );

    // Repro on wrapped line 0: Ctrl+Home, Right×4, Shift+Right selects "ו" (7..9).
    h.press_key("home", Modifiers::CTRL);
    for _ in 0..4 {
        h.press_key("right", Modifiers::empty());
    }
    assert_eq!(cursor(&h), 9);
    let (vav_left_x, line0_y) = caret_origin(&mut h);

    h.press_key("right", Modifiers::SHIFT);
    assert_eq!(cursor(&h), 7);
    assert_eq!(selected(&h), "\u{05D5}");
    let (vav_right_x, vav_y) = caret_origin(&mut h);
    assert_eq!(vav_y, line0_y);
    assert!(vav_right_x > vav_left_x);

    // Right collapses to visual right edge (byte 7).
    h.press_key("right", Modifiers::empty());
    assert_eq!(selected(&h), "");
    assert_eq!(
        cursor(&h),
        7,
        "TextArea Right collapses to visual right edge"
    );
    let (after_right_x, after_right_y) = caret_origin(&mut h);
    assert_eq!(after_right_y, line0_y);
    assert!(
        (after_right_x - vav_right_x).abs() <= 0.5,
        "TextArea Right collapse x ({after_right_x}) must match visual right edge ({vav_right_x})"
    );

    // Re-select "ו" and collapse with Left: lands on visual left edge (byte 9).
    h.press_key("home", Modifiers::CTRL);
    for _ in 0..4 {
        h.press_key("right", Modifiers::empty());
    }
    h.press_key("right", Modifiers::SHIFT);
    assert_eq!(selected(&h), "\u{05D5}");
    h.press_key("left", Modifiers::empty());
    assert_eq!(selected(&h), "");
    assert_eq!(cursor(&h), 9, "TextArea Left collapses to visual left edge");
    let (after_left_x, after_left_y) = caret_origin(&mut h);
    assert_eq!(after_left_y, line0_y);
    assert!(
        (after_left_x - vav_left_x).abs() <= 0.5,
        "TextArea Left collapse x ({after_left_x}) must match visual left edge ({vav_left_x})"
    );

    // Selection ending at the soft-wrap boundary (entire line 0): Right keeps the caret on line 0.
    h.press_key("home", Modifiers::CTRL);
    h.press_key("end", Modifiers::SHIFT);
    let line0_end = cursor(&h);
    let (line0_end_x, _) = caret_origin(&mut h);
    h.press_key("right", Modifiers::empty());
    assert_eq!(cursor(&h), line0_end);
    let (collapsed_end_x, collapsed_end_y) = caret_origin(&mut h);
    assert_eq!(collapsed_end_y, line0_y);
    assert!((collapsed_end_x - line0_end_x).abs() <= 0.5);

    // Multi-line selection spanning into wrapped line 1: Left collapses to line 0, Right to line 1.
    h.press_key("home", Modifiers::CTRL);
    h.press_key("down", Modifiers::SHIFT);
    h.press_key("right", Modifiers::SHIFT);
    assert!(!selected(&h).is_empty());
    let (_, line1_y) = caret_origin(&mut h);
    assert!(
        line1_y > line0_y,
        "selection must extend onto wrapped line 1"
    );
    let end_cursor = cursor(&h);

    h.press_key("left", Modifiers::empty());
    assert_eq!(
        cursor(&h),
        0,
        "Left collapses multi-line selection to earlier line"
    );
    assert_eq!(caret_origin(&mut h).1, line0_y);

    h.press_key("down", Modifiers::SHIFT);
    h.press_key("right", Modifiers::SHIFT);
    assert_eq!(cursor(&h), end_cursor);
    h.press_key("right", Modifiers::empty());
    assert_eq!(
        cursor(&h),
        end_cursor,
        "Right collapses multi-line selection to later line"
    );
    assert_eq!(caret_origin(&mut h).1, line1_y);
}

fn selection_collapse_on_wrapped_second_line_in_a_text_area(engine: TextEngine, font: FontId) {
    struct NarrowAreaView {
        area: Entity<TextInputState>,
    }
    impl Render for NarrowAreaView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p(px(16.0))
                .child(text_area(&self.area).w(px(120.0)).h(px(180.0)))
        }
    }

    // "abcdefghijklm " (14 bytes) fills line 0; "ab שלום cd" wraps onto visual line 1.
    let mut h = TestApp::open_window(400.0, 240.0, |app| {
        let area = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .with_text("abcdefghijklm ab \u{05E9}\u{05DC}\u{05D5}\u{05DD} cd")
                .direction(TextDirection::Ltr)
        });
        app.new_entity(|_| NarrowAreaView { area })
    });
    h.app_mut().attach_text_engine(engine, Some(font));
    h.force_draw();
    h.press_key("tab", Modifiers::empty());
    let cursor =
        |h: &TestApp<NarrowAreaView>| h.read_root().area.read(h.app()).cursor_byte_offset();
    let selected =
        |h: &TestApp<NarrowAreaView>| h.read_root().area.read(h.app()).selected_text().to_owned();

    h.press_key("home", Modifiers::CTRL);
    let (_, line0_y) = caret_origin(&mut h);
    h.press_key("down", Modifiers::empty());
    h.press_key("home", Modifiers::empty());
    let (_, line1_y) = caret_origin(&mut h);
    assert!(line1_y > line0_y, "mixed run must wrap onto line 1");
    assert_eq!(cursor(&h), 14, "line 1 starts at 'ab שלום cd'");

    for _ in 0..4 {
        h.press_key("right", Modifiers::empty());
    }
    assert_eq!(cursor(&h), 23);
    let (vav_left_x, _) = caret_origin(&mut h);

    h.press_key("right", Modifiers::SHIFT);
    assert_eq!(cursor(&h), 21);
    assert_eq!(selected(&h), "\u{05D5}");
    let (vav_right_x, _) = caret_origin(&mut h);
    assert!(vav_right_x > vav_left_x);

    h.press_key("right", Modifiers::empty());
    assert_eq!(
        cursor(&h),
        21,
        "Right collapses to visual right edge on line 1"
    );
    let (after_right_x, after_right_y) = caret_origin(&mut h);
    assert_eq!(after_right_y, line1_y);
    assert!((after_right_x - vav_right_x).abs() <= 0.5);

    h.press_key("home", Modifiers::empty());
    for _ in 0..4 {
        h.press_key("right", Modifiers::empty());
    }
    h.press_key("right", Modifiers::SHIFT);
    h.press_key("left", Modifiers::empty());
    assert_eq!(
        cursor(&h),
        23,
        "Left collapses to visual left edge on line 1"
    );
    let (after_left_x, after_left_y) = caret_origin(&mut h);
    assert_eq!(after_left_y, line1_y);
    assert!((after_left_x - vav_left_x).abs() <= 0.5);
}
