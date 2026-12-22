//! A masked text area places its caret, selection, IME composition and hit tests on the bullets
//! it shows, with a real `TextServerAdvanced` font. Each bullet takes three UTF-8 bytes, so
//! committed offsets must be mapped to it: every geometry check below compares the masked area
//! with an unmasked area showing the same bullets.
//!
//! One `PlatformApp` per test binary, so every scenario runs inside the single test below.

use gedk::prelude::*;
use gedk::testing::TestApp;
use gedk_platform::{Backend, FontId, Modifiers, PlatformApp, PlatformConfig};

/// Six characters of one, two and three UTF-8 bytes, so byte and character offsets differ.
const SECRET: &str = "a\u{e9}\u{6f22}def";
const BULLETS: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

#[test]
fn masked_text_area_geometry() {
    let platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        ..Default::default()
    })
    .expect("headless PlatformApp");
    let Some(path) = platform
        .text_engine()
        .system_font_path("sans-serif", 400, 100, false)
        .expect("font lookup")
    else {
        eprintln!("skipping: no system sans-serif font");
        return;
    };
    let font = platform
        .text_engine()
        .load_font_file(path)
        .expect("load font");

    let mut masked = area(&platform, font, SECRET, true);
    let mut shown = area(&platform, font, BULLETS, false);

    assert_eq!(
        ime_caret(&masked),
        ime_caret(&shown),
        "the caret at the end"
    );
    for h in [&mut masked, &mut shown] {
        h.press_key("left", Modifiers::empty());
    }
    assert_eq!(cursor(&masked), 8, "Left steps back over \"f\"");
    assert_eq!(
        ime_caret(&masked),
        ime_caret(&shown),
        "the caret after Left"
    );

    for h in [&mut masked, &mut shown] {
        h.press_key("left", Modifiers::SHIFT);
        h.press_key("left", Modifiers::SHIFT);
    }
    assert_eq!(state(&masked).selected_range(), 6..8, "\"de\" is selected");
    let selection = selection_quads(&masked);
    assert!(!selection.is_empty(), "the selection paints");
    assert_eq!(selection, selection_quads(&shown), "the selection spans");

    // A composition over the selection replaces it where it shows. The masked area shows each
    // preedit character as a bullet too.
    masked.send_ime_preedit("\u{e9}\u{6f22}", 1, 1);
    shown.send_ime_preedit("\u{2022}\u{2022}", 1, 1);
    assert_eq!(
        ime_caret(&masked),
        ime_caret(&shown),
        "the composition caret over a selection"
    );
    let underline = underlines(&masked);
    assert!(!underline.is_empty(), "the composition is underlined");
    assert_eq!(underline, underlines(&shown), "the composition underline");
    for h in [&mut masked, &mut shown] {
        h.send_ime_preedit("", 0, 0);
        h.press_key("home", Modifiers::empty());
    }
    masked.send_ime_preedit("x\u{e9}\u{6f22}", 2, 2);
    shown.send_ime_preedit("\u{2022}\u{2022}\u{2022}", 2, 2);
    assert_eq!(
        ime_caret(&masked),
        ime_caret(&shown),
        "the composition caret inside the preedit"
    );
    for h in [&mut masked, &mut shown] {
        h.send_ime_preedit("", 0, 0);
    }

    // A click lands on the committed character under the clicked bullet.
    for _ in 0..3 {
        shown.press_key("right", Modifiers::empty());
    }
    let (x, y) = ime_caret(&shown);
    masked.click_at(x, y + 5.0);
    assert_eq!(cursor(&masked), 6, "the click lands before \"d\"");
    assert_eq!(ime_caret(&masked), (x, y));

    // End reaches the end of the committed text.
    masked.press_key("end", Modifiers::empty());
    assert_eq!(cursor(&masked), SECRET.len());
}

struct AreaView {
    state: Entity<TextInputState>,
}

impl Render for AreaView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            text_area(&self.state)
                .w(px(400.0))
                .h(px(150.0))
                .selection_color(rgba(0x00ff00ff)),
        )
    }
}

fn area(platform: &PlatformApp, font: FontId, text: &str, masked: bool) -> TestApp<AreaView> {
    let text = text.to_string();
    let mut h = TestApp::open_window(600.0, 300.0, move |app| {
        let state = app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .with_text(text)
                .masked(masked)
        });
        app.new_entity(|_| AreaView { state })
    });
    h.app_mut()
        .attach_text_engine(platform.text_engine(), Some(font));
    h.press_key("tab", Modifiers::empty());
    h.force_draw();
    h
}

fn state(h: &TestApp<AreaView>) -> &TextInputState {
    h.read_root().state.read(h.app())
}

fn cursor(h: &TestApp<AreaView>) -> usize {
    state(h).cursor_byte_offset()
}

fn ime_caret(h: &TestApp<AreaView>) -> (f32, f32) {
    let rect = h.window().ime_state().cursor_rect;
    (rect.origin.x.0, rect.origin.y.0)
}

/// The painted selection rectangles, in the area's opaque green selection color.
fn selection_quads(h: &TestApp<AreaView>) -> Vec<(f32, f32, f32, f32)> {
    h.window()
        .scene()
        .quads()
        .iter()
        .filter(|q| {
            let [r, g, b, a] = q.background;
            r < 0.1 && g > 0.9 && b < 0.1 && a > 0.99
        })
        .map(|q| (q.bounds.x, q.bounds.y, q.bounds.width, q.bounds.height))
        .collect()
}

/// The painted underlines, which here mark only the IME composition.
fn underlines(h: &TestApp<AreaView>) -> Vec<(f32, f32, f32, f32)> {
    h.window()
        .scene()
        .underlines()
        .iter()
        .map(|u| (u.bounds.x, u.bounds.y, u.bounds.width, u.bounds.height))
        .collect()
}
