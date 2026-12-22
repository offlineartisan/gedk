//! `text_input` and `text_area` publish what they hold as accessible text: a screen reader
//! reads it back by character, word and line, hears what is typed and follows the caret.
//! Checked on the `accesskit_consumer` tree the platform bridges serve, with a real font.
//!
//! One `PlatformApp` per test binary, so every scenario runs inside the single test below.

use gedk::platform::{
    AccessibilityMode, Backend, Event, Modifiers, PlatformApp, PlatformConfig, WindowId, accesskit,
    key_name_to_keycode,
};
use gedk::prelude::*;

struct Fields {
    title: Entity<TextInputState>,
    message: Entity<TextInputState>,
    secret: Entity<TextInputState>,
    search: Entity<TextInputState>,
    notes: Entity<TextInputState>,
}

impl Render for Fields {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .child(text_input(&self.title).w(px(300.0)))
            .child(text_area(&self.message).w(px(300.0)).h(px(120.0)))
            .child(text_input(&self.secret).w(px(300.0)))
            .child(text_input(&self.search).w(px(300.0)))
            .child(text_area(&self.notes).w(px(300.0)).h(px(60.0)))
    }
}

/// What assistive technology reads from one text field.
#[derive(Debug, PartialEq)]
struct TextSnap {
    /// The whole text, or `None` when the field offers no text ranges.
    text: Option<String>,
    /// The selected text; empty when there is only a caret.
    selected: String,
    /// Caret position as a character index into the whole text.
    caret: Option<usize>,
    /// Number of lines the text is laid out on.
    lines: usize,
}

fn read_field(platform: &mut PlatformApp, role: accesskit::Role, label: &str) -> TextSnap {
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let mut stack = vec![tree.state().root()];
            while let Some(node) = stack.pop() {
                if node.role() == role && node.label().as_deref() == Some(label) {
                    if !node.supports_text_ranges() {
                        return TextSnap {
                            text: None,
                            selected: String::new(),
                            caret: None,
                            lines: 0,
                        };
                    }
                    let document = node.document_range();
                    let mut lines = 0;
                    let mut line_start = document.start();
                    loop {
                        lines += 1;
                        let next = line_start.forward_to_line_end();
                        if next.is_document_end() {
                            break;
                        }
                        line_start = next;
                    }
                    return TextSnap {
                        text: Some(document.text()),
                        selected: node
                            .text_selection()
                            .map(|range| range.text())
                            .unwrap_or_default(),
                        caret: node
                            .text_selection_focus()
                            .map(|position| position.to_global_usv_index()),
                        lines,
                    };
                }
                stack.extend(node.children());
            }
            panic!("no {role:?} named {label:?}");
        })
        .unwrap()
}

fn key(window: &mut Window, app: &mut App, name: &str, modifiers: Modifiers) {
    let keycode = key_name_to_keycode(name).expect("valid key name");
    for pressed in [true, false] {
        window.handle_event(
            &Event::Key {
                window_id: WindowId::PRIMARY,
                keycode,
                physical_keycode: keycode,
                pressed,
                echo: false,
                modifiers,
            },
            app,
        );
    }
}

fn type_text(window: &mut Window, app: &mut App, text: &str) {
    window.handle_event(
        &Event::TextInput {
            window_id: WindowId::PRIMARY,
            text: text.to_string(),
        },
        app,
    );
}

#[test]
fn text_fields_publish_their_text_caret_and_selection() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "Text Fields".to_string(),
        ..Default::default()
    })
    .unwrap();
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

    let mut app = App::new();
    app.attach_text_engine(platform.text_engine(), Some(font));
    let title = app.new_entity(|cx| {
        TextInputState::new(cx)
            .a11y_label("Title")
            .with_text("Hello world")
    });
    let message = app.new_entity(|cx| {
        TextInputState::new_multiline(cx)
            .a11y_label("Message")
            .with_text("First line\nSecond")
    });
    let secret = app.new_entity(|cx| {
        TextInputState::new(cx)
            .a11y_label("Secret")
            .with_text("hunter2")
            .masked(true)
    });
    let search = app.new_entity(|cx| {
        TextInputState::new(cx)
            .a11y_label("Search")
            .placeholder("Find a file")
    });
    let notes = app.new_entity(|cx| {
        TextInputState::new_multiline(cx)
            .a11y_label("Notes")
            .placeholder("Anything else?")
    });
    let search_focus = search.read(&app).focus_handle().clone();
    let notes_focus = notes.read(&app).focus_handle().clone();
    let title_focus = title.read(&app).focus_handle().clone();
    let message_focus = message.read(&app).focus_handle().clone();
    let root = app.new_entity(|_| Fields {
        title: title.clone(),
        message: message.clone(),
        secret,
        search,
        notes,
    });
    let mut window = Window::new(WindowId::PRIMARY, size(px(800.0), px(600.0)), 1.0);
    let frame = |window: &mut Window, app: &mut App, platform: &mut PlatformApp| {
        window.draw(&root, app);
        window.sync_accessibility(platform).unwrap();
    };

    // The text is there to read before anything is typed, with the caret where editing starts.
    frame(&mut window, &mut app, &mut platform);
    let single = read_field(&mut platform, accesskit::Role::TextInput, "Title");
    assert_eq!(single.text.as_deref(), Some("Hello world"));
    assert_eq!((single.caret, single.lines), (Some(11), 1));
    assert_eq!(single.selected, "");
    let area = read_field(
        &mut platform,
        accesskit::Role::MultilineTextInput,
        "Message",
    );
    assert_eq!(area.text.as_deref(), Some("First line\nSecond"));
    assert_eq!(area.lines, 2, "a hard break starts a new line");
    assert_eq!(area.caret, Some(17));

    // A masked field keeps what it holds to itself.
    let masked = read_field(&mut platform, accesskit::Role::TextInput, "Secret");
    assert_eq!(masked.text, None);

    // A placeholder is a hint. The field under it offers its own, empty text, and the first
    // character typed is text like any other.
    let empty = TextSnap {
        text: Some(String::new()),
        selected: String::new(),
        caret: Some(0),
        lines: 1,
    };
    assert_eq!(
        read_field(&mut platform, accesskit::Role::TextInput, "Search"),
        empty
    );
    assert_eq!(
        read_field(&mut platform, accesskit::Role::MultilineTextInput, "Notes"),
        empty
    );
    window.focus(&search_focus, &mut app);
    frame(&mut window, &mut app, &mut platform);
    type_text(&mut window, &mut app, "a");
    window.focus(&notes_focus, &mut app);
    frame(&mut window, &mut app, &mut platform);
    type_text(&mut window, &mut app, "b");
    frame(&mut window, &mut app, &mut platform);
    let search = read_field(&mut platform, accesskit::Role::TextInput, "Search");
    assert_eq!((search.text.as_deref(), search.caret), (Some("a"), Some(1)));
    let notes = read_field(&mut platform, accesskit::Role::MultilineTextInput, "Notes");
    assert_eq!((notes.text.as_deref(), notes.caret), (Some("b"), Some(1)));

    // Typing changes the text and moves the caret with it.
    window.focus(&title_focus, &mut app);
    frame(&mut window, &mut app, &mut platform);
    type_text(&mut window, &mut app, "!");
    frame(&mut window, &mut app, &mut platform);
    let single = read_field(&mut platform, accesskit::Role::TextInput, "Title");
    assert_eq!(single.text.as_deref(), Some("Hello world!"));
    assert_eq!(single.caret, Some(12));

    // Moving the caret alone is reported, and so is a selection, whichever way it was made.
    key(&mut window, &mut app, "home", Modifiers::empty());
    frame(&mut window, &mut app, &mut platform);
    let single = read_field(&mut platform, accesskit::Role::TextInput, "Title");
    assert_eq!((single.caret, single.selected.as_str()), (Some(0), ""));
    for _ in 0..5 {
        key(&mut window, &mut app, "right", Modifiers::SHIFT);
    }
    frame(&mut window, &mut app, &mut platform);
    let single = read_field(&mut platform, accesskit::Role::TextInput, "Title");
    assert_eq!((single.caret, single.selected.as_str()), (Some(5), "Hello"));

    // Emptied, the field still offers its (empty) text, so the next character is announced.
    key(&mut window, &mut app, "a", Modifiers::CTRL);
    key(&mut window, &mut app, "backspace", Modifiers::empty());
    frame(&mut window, &mut app, &mut platform);
    let single = read_field(&mut platform, accesskit::Role::TextInput, "Title");
    assert_eq!(single.text.as_deref(), Some(""));
    assert_eq!(single.caret, Some(0));

    // A text area: a selection made backwards across the line break keeps its direction.
    window.focus(&message_focus, &mut app);
    frame(&mut window, &mut app, &mut platform);
    for _ in 0..8 {
        key(&mut window, &mut app, "left", Modifiers::SHIFT);
    }
    frame(&mut window, &mut app, &mut platform);
    let area = read_field(
        &mut platform,
        accesskit::Role::MultilineTextInput,
        "Message",
    );
    assert_eq!(area.selected, "e\nSecond");
    assert_eq!(area.caret, Some(9), "the caret is the end that moved");

    // A new line shows up as a line, and a long one wraps into more.
    key(&mut window, &mut app, "end", Modifiers::CTRL);
    key(&mut window, &mut app, "enter", Modifiers::empty());
    type_text(
        &mut window,
        &mut app,
        "a third line that is long enough to wrap inside three hundred pixels of width",
    );
    frame(&mut window, &mut app, &mut platform);
    let area = read_field(
        &mut platform,
        accesskit::Role::MultilineTextInput,
        "Message",
    );
    assert_eq!(
        area.text.as_deref(),
        Some(
            "First line\nSecond\na third line that is long enough to wrap inside three \
             hundred pixels of width"
        )
    );
    assert!(area.lines >= 4, "lines: {}", area.lines);
    assert_eq!(area.caret, area.text.map(|text| text.chars().count()));
}
