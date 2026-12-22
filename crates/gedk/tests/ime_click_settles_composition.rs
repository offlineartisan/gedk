//! A pointer press during an IME composition settles the composition before it moves the caret,
//! with a real `TextServerAdvanced` font: the preedit is committed as typed where it shows, the
//! platform IME is asked to drop its copy, and the press then hit-tests the committed text. In
//! text inputs and text areas, also across lines and for a drag that starts while composing.
//!
//! One `PlatformApp` per test binary, so every scenario runs inside the single test below.

use std::cell::RefCell;
use std::rc::Rc;

use gedk::prelude::*;
use gedk::testing::TestApp;
use gedk_platform::{Backend, FontId, Modifiers, PlatformApp, PlatformConfig};

#[test]
fn ime_click_settles_composition() {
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

    for area in [false, true] {
        click_on_the_composition_edge_commits_it_first(&platform, font, area);
        drag_started_while_composing_selects_committed_text(&platform, font, area);
    }
    click_below_a_multiline_composition_hits_its_committed_line(&platform, font);
}

struct Field {
    state: Entity<TextInputState>,
    area: bool,
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let field = if self.area {
            text_area(&self.state)
                .w(px(400.0))
                .h(px(150.0))
                .into_any_element()
        } else {
            text_input(&self.state).w(px(400.0)).into_any_element()
        };
        div().size_full().child(field)
    }
}

fn field(
    platform: &PlatformApp,
    font: FontId,
    text: &str,
    area: bool,
    changes: &Rc<RefCell<Vec<String>>>,
) -> TestApp<Field> {
    let text = text.to_string();
    let changes = Rc::clone(changes);
    let mut h = TestApp::open_window(600.0, 300.0, move |app| {
        let state = app.new_entity(|cx| {
            TextInputState::new(cx)
                .multiline(area)
                .with_text(text)
                .on_change(move |text, _, _| changes.borrow_mut().push(text.to_string()))
        });
        app.new_entity(|_| Field { state, area })
    });
    h.app_mut()
        .attach_text_engine(platform.text_engine(), Some(font));
    h.press_key("tab", Modifiers::empty());
    h.force_draw();
    h
}

fn state(h: &TestApp<Field>) -> &TextInputState {
    h.read_root().state.read(h.app())
}

/// The top left of the IME caret, nudged into its line box.
fn ime_caret(h: &TestApp<Field>) -> (f32, f32) {
    let rect = h.window().ime_state().cursor_rect;
    (rect.origin.x.0, rect.origin.y.0 + 5.0)
}

fn click_on_the_composition_edge_commits_it_first(
    platform: &PlatformApp,
    font: FontId,
    area: bool,
) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let mut h = field(platform, font, "abcd", area, &changes);
    h.press_key("home", Modifiers::empty());
    h.send_ime_preedit("1234567890", 10, 10);
    // The composition shows before "abcd"; click between it and the displayed "a".
    let (x, y) = ime_caret(&h);
    h.click_at(x, y);

    assert_eq!(state(&h).text(), "1234567890abcd", "area={area}");
    assert_eq!(state(&h).preedit(), "", "area={area}");
    assert_eq!(
        state(&h).cursor_byte_offset(),
        10,
        "area={area}: the click lands before the committed \"a\""
    );
    assert!(
        h.window().ime_state().preedit_text.is_empty(),
        "area={area}"
    );
    assert!(
        h.window().ime_reset_pending(),
        "area={area}: the platform IME is told to drop the settled composition"
    );
    assert_eq!(*changes.borrow(), ["1234567890abcd"], "area={area}");

    // A fresh composition starts at the clicked caret.
    h.send_ime_preedit("x", 1, 1);
    h.send_ime_commit("x");
    assert_eq!(state(&h).text(), "1234567890xabcd", "area={area}");
    assert_eq!(state(&h).cursor_byte_offset(), 11, "area={area}");
}

fn drag_started_while_composing_selects_committed_text(
    platform: &PlatformApp,
    font: FontId,
    area: bool,
) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let mut h = field(platform, font, "abcd", area, &changes);
    h.press_key("home", Modifiers::empty());
    h.send_ime_preedit("XY", 2, 2);
    let (x, y) = ime_caret(&h);
    h.press_mouse_at(x, y);
    // Drag well past the end of the line.
    h.move_mouse(x + 300.0, y);
    h.release_mouse_at(x + 300.0, y);

    assert_eq!(state(&h).text(), "XYabcd", "area={area}");
    assert_eq!(state(&h).preedit(), "", "area={area}");
    assert_eq!(
        state(&h).selected_range(),
        2..6,
        "area={area}: the drag selects the committed \"abcd\""
    );
}

fn click_below_a_multiline_composition_hits_its_committed_line(
    platform: &PlatformApp,
    font: FontId,
) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let mut h = field(platform, font, "first\nlast", true, &changes);
    h.press_key("home", Modifiers::CTRL);
    h.send_ime_preedit("INSERT\nLINE\n", 12, 12);
    // The IME caret sits on the third displayed line, before "first".
    let (x, y) = ime_caret(&h);
    h.click_at(x, y);

    assert_eq!(state(&h).text(), "INSERT\nLINE\nfirst\nlast");
    assert_eq!(state(&h).preedit(), "");
    assert_eq!(
        state(&h).cursor_byte_offset(),
        12,
        "the click lands before the committed \"first\""
    );
}
