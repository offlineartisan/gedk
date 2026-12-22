//! Wrapping geometry with a real `TextServerAdvanced` font: measurement agrees with painting,
//! breaks follow UAX #14, and no line splits a grapheme cluster, for static text and text areas.
//!
//! One `PlatformApp` per test binary, so every scenario runs inside the single test below.

use std::collections::HashMap;

use gedk::prelude::*;
use gedk::testing::TestApp;
use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    AccessibilityRole, Backend, FontId, Modifiers, MonochromeSource, PlatformApp, PlatformConfig,
    TextDirection, TextEngine, WindowId,
};

const FONT_SIZE: u32 = 14;

struct Harness {
    app: App,
    window: Window,
    advances: HashMap<i32, f32>,
    line_height: f32,
}

/// One painted row of glyphs: `(left, right, glyph_index)` per sprite.
type Row = Vec<(f32, f32, i32)>;

impl Harness {
    /// Draws `text` inside a `width`-wide column and returns the text node bounds and painted rows.
    fn draw(&mut self, text: TextElement, width: f32) -> (Bounds<Pixels>, Vec<Row>) {
        self.window.draw_element(
            div().w(px(width)).child(text).into_any_element(),
            &mut self.app,
        );
        let bounds = self
            .window
            .accessibility_specs()
            .iter()
            .find(|s| s.role == AccessibilityRole::StaticText)
            .expect("text node")
            .bounds;
        let mut rows: Vec<(f32, Row)> = Vec::new();
        for sprite in self.window.scene().monochrome_sprites() {
            let MonochromeSource::Glyph { glyph_index, .. } = sprite.source else {
                continue;
            };
            let left = sprite.bounds.x - bounds.origin.x.0;
            let right = left + self.advances.get(&glyph_index).copied().unwrap_or(0.0);
            let y = sprite.bounds.y;
            match rows.iter_mut().find(|(row_y, _)| (row_y - y).abs() < 0.5) {
                Some((_, row)) => row.push((left, right, glyph_index)),
                None => rows.push((y, vec![(left, right, glyph_index)])),
            }
        }
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        (bounds, rows.into_iter().map(|(_, row)| row).collect())
    }

    fn lines(&self, bounds: Bounds<Pixels>) -> f32 {
        bounds.size.height.0 / self.line_height
    }

    fn record_advances(&mut self, engine: &TextEngine, font: FontId, s: &str) {
        let shaped = engine
            .shape_text(s, font, FONT_SIZE, TextDirection::Auto, None, None)
            .expect("shape");
        for g in shaped.glyphs().expect("glyphs") {
            self.advances.insert(g.glyph_index, g.advance);
        }
    }
}

fn assert_rows_fit(rows: &[Row], width: f32, what: &str) {
    for (i, row) in rows.iter().enumerate() {
        let right = row.iter().map(|g| g.1).fold(0.0f32, f32::max);
        assert!(
            right <= width + 0.5,
            "{what}: row {i} paints to {right}px, past the {width}px column: {rows:?}"
        );
    }
}

#[test]
fn wrapping_measures_what_it_paints() {
    let Some(font_path) = find_noto_font(NotoFont::Latin).expect("font lookup") else {
        eprintln!("skipping: Noto Sans not installed");
        return;
    };
    let platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        ..Default::default()
    })
    .expect("headless PlatformApp");
    let mut engine = platform.text_engine();
    let font = engine.load_font_file(&font_path).expect("load font");

    let samples = [
        "W",
        "😀abcd",
        "W\u{301}WW",
        "aa\u{a0}aa aa",
        "你好世界",
        "WWWW",
        "a\r\nb",
    ];
    let mut harness = Harness {
        app: App::new(),
        window: Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(400.0)), 1.0),
        advances: HashMap::new(),
        line_height: 0.0,
    };
    for s in samples {
        harness.record_advances(&engine, font, s);
    }
    harness.app.attach_text_engine(engine, Some(font));

    let (single, _) = harness.draw(TextElement::new("W"), 300.0);
    harness.line_height = single.size.height.0;
    assert!(
        harness.line_height > 10.0,
        "line height {}",
        harness.line_height
    );

    // Glyph offsets are UTF-32 indices: the astral emoji must not shift later advances.
    let (bounds, rows) = harness.draw(TextElement::new("😀abcd").break_words(), 24.0);
    assert_rows_fit(&rows, 24.0, "😀abcd break_words");
    assert!(
        harness.lines(bounds) >= rows.len() as f32 - 0.01,
        "😀abcd: measured {bounds:?} for {} painted rows",
        rows.len()
    );

    // Explicit newlines measure with real advances, not an approximation.
    let w_glyph = rows_glyph(&mut harness, "W");
    let w4: f32 = 4.0 * harness.advances[&w_glyph];
    let (bounds, rows) = harness.draw(TextElement::new("WWWW\nWWWW"), 40.0);
    assert_eq!(rows.len(), 2, "WWWW\\nWWWW rows: {rows:?}");
    assert!(
        (bounds.size.width.0 - w4).abs() < 1.0,
        "WWWW\\nWWWW measured {}px, paints {w4}px",
        bounds.size.width.0
    );
    assert!((harness.lines(bounds) - 2.0).abs() < 0.01, "{bounds:?}");
    let (bounds, _) = harness.draw(TextElement::new("WWWW\nWWWW"), 300.0);
    assert!(
        (bounds.size.width.0 - w4).abs() < 1.0,
        "unconstrained WWWW\\nWWWW measured {}px, paints {w4}px",
        bounds.size.width.0
    );

    // break_words keeps the combining accent with its base: three clusters, three lines.
    let (bounds, rows) = harness.draw(TextElement::new("W\u{301}WW").break_words(), 7.0);
    assert_eq!(rows.len(), 3, "W\\u{{301}}WW rows: {rows:?}");
    assert!((harness.lines(bounds) - 3.0).abs() < 0.01, "{bounds:?}");

    // UAX #14: ideographs break between characters.
    let cjk = "你好世界你好世界你好世界你好世界";
    let (bounds, rows) = harness.draw(TextElement::new(cjk), 60.0);
    assert!(rows.len() > 1, "CJK did not wrap: {rows:?}");
    assert_rows_fit(&rows, 60.0, "CJK");
    assert!(bounds.size.width.0 <= 60.5, "CJK measured {bounds:?}");
    // The fallback CJK face has a taller line than the Latin one, so compare per-row height.
    let per_row = bounds.size.height.0 / rows.len() as f32;
    assert!(
        per_row >= harness.line_height - 0.01 && per_row <= harness.line_height * 1.25,
        "CJK measured {bounds:?} for {} rows",
        rows.len()
    );

    // UAX #14: no break at a no-break space, and the space itself is kept.
    let (bounds, rows) = harness.draw(TextElement::new("aa\u{a0}aa aa"), 25.0);
    assert_eq!(rows.len(), 2, "NBSP rows: {rows:?}");
    let a = rows_glyph(&mut harness, "a");
    assert_eq!(
        rows[0].iter().filter(|g| g.2 == a).count(),
        4,
        "NBSP split its word: {rows:?}"
    );
    assert!((harness.lines(bounds) - 2.0).abs() < 0.01, "{bounds:?}");

    // CRLF is one mandatory break.
    let (bounds, rows) = harness.draw(TextElement::new("a\r\nb"), 300.0);
    assert_eq!(rows.len(), 2, "CRLF rows: {rows:?}");
    assert!((harness.lines(bounds) - 2.0).abs() < 0.01, "{bounds:?}");

    // Word wrapping still prefers spaces and trims the space at the break.
    let (bounds, rows) = harness.draw(TextElement::new("WWWW WWWW"), 60.0);
    assert_eq!(rows.len(), 2, "space wrap rows: {rows:?}");
    assert_rows_fit(&rows, w4, "space wrap");
    assert!((harness.lines(bounds) - 2.0).abs() < 0.01, "{bounds:?}");

    let mut engine = platform.text_engine();
    let font = engine.load_font_file(&font_path).expect("load font");
    text_area_wraps_and_hit_tests_on_its_painted_lines(engine, font);

    let mut engine = platform.text_engine();
    let font = engine.load_font_file(&font_path).expect("load font");
    unwrapped_text_area_scrolls_horizontally_to_the_caret(engine, font);
}

struct AreaView {
    area: Entity<TextInputState>,
    width: f32,
}

impl Render for AreaView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(text_area(&self.area).w(px(self.width)).h(px(150.0)))
    }
}

/// Painted glyph rows of a [`TestApp`] frame: `(top_y, left_x per glyph)`, top to bottom.
fn painted_rows(harness: &TestApp<AreaView>) -> Vec<(f32, Vec<f32>)> {
    let mut rows: Vec<(f32, Vec<f32>)> = Vec::new();
    for sprite in harness.window().scene().monochrome_sprites() {
        if !matches!(sprite.source, MonochromeSource::Glyph { .. }) {
            continue;
        }
        let (x, y) = (sprite.bounds.x, sprite.bounds.y);
        match rows.iter_mut().find(|(row_y, _)| (row_y - y).abs() < 0.5) {
            Some((_, row)) => row.push(x),
            None => rows.push((y, vec![x])),
        }
    }
    for (_, row) in &mut rows {
        row.sort_by(f32::total_cmp);
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows
}

/// A text area wraps on the same breaks it paints, and carets, clicks and vertical moves on a
/// later wrapped line address that line's own characters.
fn text_area_wraps_and_hit_tests_on_its_painted_lines(engine: TextEngine, font: FontId) {
    let mut harness = TestApp::open_window(400.0, 200.0, |app| {
        let area = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .a11y_label("Notes")
                .with_text("WWWW WWWW\nab")
        });
        app.new_entity(|_| AreaView { area, width: 380.0 })
    });
    harness.app_mut().attach_text_engine(engine, Some(font));
    harness.force_draw();
    let cursor = |h: &TestApp<AreaView>| h.read_root().area.read(h.app()).cursor_byte_offset();

    // Unconstrained: one row per paragraph.
    let rows = painted_rows(&harness);
    assert_eq!(rows.len(), 2, "wide text area rows: {rows:?}");
    let w_advance = rows[0].1[1] - rows[0].1[0];
    assert!(w_advance > 5.0, "W advance {w_advance}: {rows:?}");

    // Room for four and a half Ws: "WWWW " / "WWWW" / "ab". The content box is the width less
    // 10px padding each side and the 10px scrollbar gutter.
    harness.update_root(|v, cx| {
        v.width = 4.5 * w_advance + 30.0;
        cx.notify();
    });
    let rows = painted_rows(&harness);
    assert_eq!(rows.len(), 3, "wrapped text area rows: {rows:?}");
    // The first row keeps its trailing space, which may paint as an empty glyph.
    assert!(matches!(rows[0].1.len(), 4 | 5), "first row: {rows:?}");
    assert_eq!(rows[1].1.len(), 4, "second row: {rows:?}");
    let (row1_y, row1_x) = (&rows[1].0, &rows[1].1);
    assert!(
        (row1_x[0] - rows[0].1[0]).abs() < 0.5,
        "the second row starts at the left edge: {rows:?}"
    );

    // Clicking just inside the third W of the second row puts the caret before it: byte 7.
    harness.click_at(row1_x[2] + 0.25 * w_advance, row1_y + 4.0);
    assert_eq!(cursor(&harness), 7, "click on the second wrapped row");
    // Up keeps the caret's x, so it lands before the third W of the first row.
    harness.press_key("up", Modifiers::empty());
    assert_eq!(cursor(&harness), 2, "Up from the second wrapped row");
    harness.press_key("down", Modifiers::empty());
    assert_eq!(cursor(&harness), 7, "Down back to the second wrapped row");
    harness.press_key("end", Modifiers::empty());
    assert_eq!(cursor(&harness), 9, "End of the second wrapped row");
    harness.press_key("home", Modifiers::empty());
    assert_eq!(cursor(&harness), 5, "Home of the second wrapped row");
}

struct UnwrappedView {
    area: Entity<TextInputState>,
    scroll: ScrollHandle,
}

impl Render for UnwrappedView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            text_area(&self.area)
                .w(px(200.0))
                .h(px(80.0))
                .wrap(false)
                .track_scroll(&self.scroll),
        )
    }
}

/// Left edges of the painted glyphs on the first row, sorted.
fn first_row_glyph_lefts(harness: &TestApp<UnwrappedView>) -> Vec<f32> {
    let mut rows: Vec<(f32, Vec<f32>)> = Vec::new();
    for sprite in harness.window().scene().monochrome_sprites() {
        if !matches!(sprite.source, MonochromeSource::Glyph { .. }) {
            continue;
        }
        let (x, y) = (sprite.bounds.x, sprite.bounds.y);
        match rows.iter_mut().find(|(row_y, _)| (row_y - y).abs() < 0.5) {
            Some((_, row)) => row.push(x),
            None => rows.push((y, vec![x])),
        }
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut row = rows
        .into_iter()
        .next()
        .map(|(_, row)| row)
        .unwrap_or_default();
    row.sort_by(f32::total_cmp);
    row
}

/// An unwrapped text area scrolls horizontally so the caret stays visible after keyboard moves
/// and typing, and painting, the IME caret and clicks all use the same scrolled origin.
fn unwrapped_text_area_scrolls_horizontally_to_the_caret(engine: TextEngine, font: FontId) {
    let mut harness = TestApp::open_window(600.0, 400.0, |app| {
        let area = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .a11y_label("Code")
                .with_text("a".repeat(100))
        });
        app.new_entity(|_| UnwrappedView {
            area,
            scroll: ScrollHandle::new(),
        })
    });
    harness.app_mut().attach_text_engine(engine, Some(font));
    harness.force_draw();
    let cursor = |h: &TestApp<UnwrappedView>| h.read_root().area.read(h.app()).cursor_byte_offset();
    let scroll = harness.read_root().scroll.clone();
    let area = harness.find_by_name("Code").expect("text area").bounds;
    // The content box is the area less 10px padding each side and the 10px scrollbar gutter.
    let content_left = area.origin.x.0 + 10.0;
    let content_right = area.origin.x.0 + area.size.width.0 - 20.0;

    let lefts = first_row_glyph_lefts(&harness);
    let advance = lefts[1] - lefts[0];
    assert!(advance > 3.0, "glyph advance {advance}: {lefts:?}");
    assert!(
        scroll.max_offset().x.0 > 90.0 * advance - area.size.width.0,
        "max horizontal offset {:?} for 100 glyphs of {advance}px",
        scroll.max_offset()
    );

    // End reveals the caret at the end of the line.
    harness.press_key("tab", Modifiers::empty());
    harness.press_key("end", Modifiers::empty());
    assert_eq!(cursor(&harness), 100);
    let offset_x = scroll.offset().x.0;
    assert!(offset_x > 0.0, "End did not scroll: {:?}", scroll.offset());
    let caret_x = harness.window().ime_state().cursor_rect.origin.x.0;
    assert!(
        caret_x >= content_left && caret_x + 2.0 <= content_right + 0.5,
        "IME caret at x={caret_x} outside the content box {content_left}..{content_right}"
    );

    // Glyphs paint shifted by the same offset, and the last one sits just before the caret.
    let lefts = first_row_glyph_lefts(&harness);
    let last = *lefts.last().expect("painted glyphs");
    assert!(
        (caret_x - (last + advance)).abs() < 1.0,
        "caret x={caret_x} does not follow the last glyph at {last} (+{advance})"
    );
    assert!(
        lefts[0] < content_left - 50.0 * advance,
        "first glyph at {} is not scrolled out to the left",
        lefts[0]
    );

    // A click on a painted glyph hits that glyph, not the unscrolled one under the pointer.
    harness.click_at(last + 0.25 * advance, area.origin.y.0 + 20.0);
    assert_eq!(cursor(&harness), 99, "click on the last painted glyph");
    assert!((scroll.offset().x.0 - offset_x).abs() < 0.5);

    // Home scrolls back to the start.
    harness.press_key("home", Modifiers::empty());
    assert_eq!(scroll.offset().x.0, 0.0);
    let caret_x = harness.window().ime_state().cursor_rect.origin.x.0;
    assert!(
        (caret_x - content_left).abs() < 0.5,
        "Home caret at {caret_x}"
    );

    // Typing past the right edge keeps the caret in view.
    harness.type_text(&"b".repeat(40));
    assert_eq!(cursor(&harness), 40);
    assert!(scroll.offset().x.0 > 0.0, "typing did not scroll");
    let caret_x = harness.window().ime_state().cursor_rect.origin.x.0;
    assert!(
        caret_x >= content_left && caret_x + 2.0 <= content_right + 0.5,
        "caret at x={caret_x} after typing, outside {content_left}..{content_right}"
    );

    // A horizontal wheel scrolls the unwrapped content back toward the start (positive deltas
    // translate content rightward, as for every scrollable element).
    let before = scroll.offset().x.0;
    harness.scroll_at(area.origin.x.0 + 50.0, area.origin.y.0 + 20.0, 1.0, 0.0);
    assert!(
        scroll.offset().x.0 < before,
        "horizontal wheel left the offset at {:?} (was {before})",
        scroll.offset()
    );
}

/// The glyph index the font maps a single character to.
fn rows_glyph(harness: &mut Harness, ch: &str) -> i32 {
    let (_, rows) = harness.draw(TextElement::new(ch.to_string()), 300.0);
    rows[0][0].2
}
