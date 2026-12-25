//! Pointer, wheel, keys, assistive technology and motion of the wavetable view.

use gedk::platform::{AccessibilityPreferences, Modifiers};
use gedk::prelude::*;
use gedk::testing::TestApp;
use std::rc::Rc;
use std::time::Duration;

struct Osc {
    tables: Rc<[Wavetable]>,
    table: usize,
    position: f32,
    live: Option<f32>,
    gestures: Vec<bool>,
}

impl Render for Osc {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (select, set, gesture) = (cx.entity(), cx.entity(), cx.entity());
        div().p(px(20.)).child(
            wavetable("osc", &self.tables, self.table)
                .label("Osc")
                .position(self.position)
                .live(self.live)
                .on_select(move |i, _, app| {
                    select.update(app, |o, cx| {
                        o.table = i;
                        cx.notify();
                    })
                })
                .on_position(move |p, _, app| {
                    set.update(app, |o, cx| {
                        o.position = p;
                        cx.notify();
                    })
                })
                .on_gesture(move |on, _, app| gesture.update(app, |o, _| o.gestures.push(on)))
                .w(px(300.))
                .h(px(200.)),
        )
    }
}

fn app() -> TestApp<Osc> {
    let mut app = TestApp::open_window(400., 300., |app| {
        app.new_entity(|_| Osc {
            tables: Wavetable::factory().into(),
            table: 0,
            position: 0.,
            live: None,
            gestures: vec![],
        })
    });
    app.draw();
    app
}

fn list_open(app: &TestApp<Osc>) -> bool {
    !app.find_by_role(AccessibilityRole::ListBox).is_empty()
}

fn focus_name(app: &mut TestApp<Osc>) {
    app.press_mouse_at(170., 32.);
    app.release_mouse_at(170., 32.);
    assert!(list_open(app));
}

#[test]
fn header_steps_and_wraps() {
    let mut app = app();
    assert!(app.click_by_name("Previous, Osc"));
    assert_eq!(app.read_root().table, 7);
    assert!(app.click_by_name("Next, Osc"));
    assert_eq!(app.read_root().table, 0);
}

#[test]
fn list_auditions_then_keeps_or_goes_back() {
    let mut app = app();
    focus_name(&mut app);
    let heading = app.find_by_name("Analog").expect("the first heading");
    assert!(heading.bounds.top().0 >= 44., "{:?}", heading.bounds);
    app.press_keys(&["down", "down"], Modifiers::empty());
    assert_eq!(app.read_root().table, 2);
    app.press_key("escape", Modifiers::empty());
    assert_eq!((app.read_root().table, list_open(&app)), (0, false));

    app.press_key("enter", Modifiers::empty());
    assert!(list_open(&app));
    app.press_key("v", Modifiers::empty());
    assert_eq!(
        app.read_root().tables[app.read_root().table].name(),
        "Vowel"
    );
    app.press_key("enter", Modifiers::empty());
    assert_eq!((app.read_root().table, list_open(&app)), (5, false));

    // A click on a row picks it and leaves the keys where they were.
    app.press_key("enter", Modifiers::empty());
    assert!(app.click_by_name("Comb"));
    assert_eq!((app.read_root().table, list_open(&app)), (4, true));
    app.press_key("down", Modifiers::empty());
    assert_eq!(app.read_root().table, 5);
    // A click on the display closes the list.
    app.press_mouse_at(300., 120.);
    app.release_mouse_at(300., 120.);
    assert_eq!((app.read_root().table, list_open(&app)), (5, false));
}

#[test]
fn drag_moves_the_frame_inside_one_gesture() {
    let mut app = app();
    app.press_mouse_at(170., 180.);
    app.move_mouse(170., 140.);
    app.move_mouse(170., 100.);
    let after = app.read_root().position;
    assert!((0.3..0.7).contains(&after), "{after}");
    // The pointer may leave the display.
    app.move_mouse(170., -400.);
    assert_eq!(app.read_root().position, 1.);
    app.release_mouse_at(170., -400.);
    app.move_mouse(170., 200.);
    assert_eq!(app.read_root().position, 1.);
    assert_eq!(app.read_root().gestures, [true, false]);
}

#[test]
fn wheel_and_keys_step_whole_frames() {
    let mut app = app();
    let frame = |app: &TestApp<Osc>| (app.read_root().position * 63.).round() as i32;
    let before = frame(&app);
    app.scroll_at(170., 150., 0., -3.);
    let up = frame(&app) - before;
    assert!(up > 0, "wheel up must raise the frame, got {up}");
    app.press_mouse_at(170., 150.);
    app.release_mouse_at(170., 150.);
    let at = frame(&app);
    app.press_keys(&["up", "right", "down", "pageup"], Modifiers::empty());
    assert_eq!(frame(&app), at + 9);
    app.press_key("end", Modifiers::empty());
    assert_eq!(app.read_root().position, 1.);
    app.press_key("home", Modifiers::empty());
    assert_eq!(app.read_root().position, 0.);
    // The wheel over the header changes the table instead.
    app.scroll_at(170., 32., 0., 1.);
    assert!(app.read_root().table > 0);
    let gestures = &app.read_root().gestures;
    assert!(gestures.chunks(2).all(|pair| pair == [true, false]));
}

#[test]
fn it_only_animates_when_there_is_something_to_show() {
    let mut app = app();
    let pending = |app: &mut TestApp<Osc>| {
        for _ in 0..40 {
            app.window_mut()
                .advance_animation_clock(Duration::from_millis(50));
            app.force_draw();
        }
        app.window_mut().has_pending_animation_frame()
    };
    assert!(pending(&mut app), "sweeps by default");
    app.update_root(|o, cx| {
        o.live = Some(0.5);
        cx.notify();
    });
    assert!(!pending(&mut app), "a steady live position needs no frames");
    app.update_root(|o, cx| {
        o.live = None;
        cx.notify();
    });
    assert!(pending(&mut app));
    app.set_accessibility_preferences(AccessibilityPreferences {
        reduce_motion: Some(true),
        ..Default::default()
    });
    assert!(!pending(&mut app), "reduced motion stops the sweep");
}

#[test]
fn assistive_technology_reads_table_and_frame() {
    let app = app();
    let name = &app.find_by_role(AccessibilityRole::ComboBox)[0];
    assert_eq!(name.name.as_deref(), Some("Osc"));
    assert_eq!(name.value.as_deref(), Some("Basic Shapes"));
    let slider = &app.find_by_role(AccessibilityRole::Slider)[0];
    assert_eq!(slider.name.as_deref(), Some("Osc frame"));
}

#[test]
fn empty_and_single_frame_tables_draw() {
    let mut app = app();
    app.update_root(|o, cx| {
        o.tables = Rc::new([Wavetable::new("One", vec![0.5; 64], 64).unwrap()]);
        o.table = 9;
        cx.notify();
    });
    app.press_mouse_at(170., 150.);
    app.move_mouse(170., 60.);
    app.release_mouse_at(170., 60.);
    assert_eq!(app.read_root().position, 0.);
    app.update_root(|o, cx| {
        o.tables = Rc::new([]);
        cx.notify();
    });
    assert!(app.find_by_name("No wavetables").is_some());
}

#[test]
fn an_impulse_response_is_picked_and_shortened() {
    struct Reverb {
        spaces: Rc<[ImpulseResponse]>,
        space: usize,
        length: f32,
    }
    impl Render for Reverb {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            impulse_response("space", &self.spaces, self.space)
                .label("Space")
                .length(self.length)
                .on_select(cx.value_listener(|v: &mut Self, i, _, cx| {
                    v.space = i;
                    cx.notify();
                }))
                .on_length(cx.value_listener(|v: &mut Self, length, _, cx| {
                    v.length = length;
                    cx.notify();
                }))
        }
    }
    let mut app = TestApp::open_window(300., 200., |app| {
        app.new_entity(|_| Reverb {
            spaces: ImpulseResponse::factory().into(),
            space: 0,
            length: 1.,
        })
    });
    app.draw();
    assert!(app.click_by_name("Next, Space"));
    assert_eq!(app.read_root().space, 1);
    let slider = &app.find_by_role(AccessibilityRole::Slider)[0];
    assert_eq!(slider.name.as_deref(), Some("Space length"));
    app.press_mouse_at(150., 100.);
    app.move_mouse(150., 60.);
    app.release_mouse_at(150., 60.);
    assert!((0.5..0.9).contains(&app.read_root().length));
    app.press_key("home", Modifiers::empty());
    app.press_keys(&["up", "up"], Modifiers::empty());
    assert!((app.read_root().length - 0.02).abs() < 1e-6);
}
