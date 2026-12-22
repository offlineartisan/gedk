//! Comprehensive headless end-to-end test for Layers 3 & 4 (`gedk`):
//! - Retained Entity/View state store, WeakEntity, observe/subscribe/emit/notify, Global
//! - Per-window revision-based redraw invalidation (`draw_if_needed`) across multiple windows
//! - 3-phase Element/Render/RenderOnce lifecycle & Taffy Flexbox + CSS Grid layout
//! - Selective hitboxes (non-interactive divs excluded), ordered hit-stack scroll passthrough
//!   behind `block_mouse_except_scroll` / non-scrolling overlays, capture+bubble for mouse/click/drop/drop-files
//! - Hover/active/focus interactive state styles reflected in emitted Scene quads
//! - In-app drag-and-drop (`on_drag` -> `capture_drop`/`on_drop`) & OS `FilesDropped` with native drop coords
//! - FocusHandle hierarchy (`contains_focused`), Tab/Shift-Tab traversal, `on_focus`/`on_blur`
//! - KeyContext + KeyBinding single-stroke & multi-stroke chord matching -> typed Action dispatch
//! - Key unicode & KeyLocation propagation, IME preedit & commit tracking
//! - Hierarchical, diffed, stable-ID AccessKit sync, focus restoration on removal, and inbound Click action

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gedk::prelude::*;
use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityActionData, AccessibilityActionKind, AccessibilityMode, AccessibilityRole,
    Backend, CursorShape, KeyLocation, Modifiers, POINTER_BUTTON_LEFT, POINTER_BUTTON_RIGHT,
    PlatformApp, PlatformConfig, PlatformEvent, WindowId, key_name_to_keycode,
};

actions!(e2e, [Increment, ResetChord]);

#[derive(Clone)]
struct DragItem(String);

struct GlobalFlag(bool);
impl Global for GlobalFlag {}

struct ModelChanged(i32);
struct Model {
    count: i32,
}
impl EventEmitter<ModelChanged> for Model {}

struct ChipBadge(&'static str);
impl RenderOnce for ChipBadge {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded_full()
            .bg(rgb(0x2B6CB0))
            .child(self.0)
    }
}

struct RootView {
    model: Entity<Model>,
    observed: usize,
    emitted: Vec<i32>,
    render_count: Rc<Cell<usize>>,
    log: Rc<RefCell<Vec<String>>>,
    dropped_item: Option<String>,
    dropped_files: Vec<PathBuf>,
    dropped_files_pos: Option<Point<Pixels>>,
    last_key_info: Option<(Option<String>, KeyLocation)>,
    show_action_button: bool,
    drop_zone_checked: Option<bool>,
    notify_during_render: bool,
    hovered: bool,
    focus_root: FocusHandle,
    focus_btn: FocusHandle,
    focus_second: FocusHandle,
    _subs: Vec<Subscription>,
}

struct AltRootView {
    render_count: Rc<Cell<usize>>,
}

impl Render for AltRootView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.render_count.set(self.render_count.get() + 1);
        div().id("alt-root").size_full().bg(rgb(0x222233))
    }
}

impl RootView {
    fn new(
        cx: &mut Context<Self>,
        log: Rc<RefCell<Vec<String>>>,
        render_count: Rc<Cell<usize>>,
    ) -> Self {
        let model = cx.new_entity(|_| Model { count: 0 });
        let s1 = cx.observe(&model, |this: &mut Self, _, cx| {
            this.observed += 1;
            cx.notify();
        });
        let s2 = cx.subscribe(&model, |this: &mut Self, _, ev: &ModelChanged, cx| {
            this.emitted.push(ev.0);
            cx.notify();
        });
        Self {
            model,
            observed: 0,
            emitted: Vec::new(),
            render_count,
            log,
            dropped_item: None,
            dropped_files: Vec::new(),
            dropped_files_pos: None,
            last_key_info: None,
            show_action_button: true,
            drop_zone_checked: Some(true),
            notify_during_render: false,
            hovered: false,
            focus_root: cx.focus_handle().tab_stop(false),
            focus_btn: cx.focus_handle().tab_index(1),
            focus_second: cx.focus_handle().tab_index(2),
            _subs: vec![s1, s2],
        }
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_count.set(self.render_count.get() + 1);
        if self.notify_during_render {
            self.notify_during_render = false;
            cx.notify();
        }
        let log_cap = Rc::clone(&self.log);
        let log_bub = Rc::clone(&self.log);
        let log_child = Rc::clone(&self.log);
        let log_cap_click = Rc::clone(&self.log);
        let log_cap_files = Rc::clone(&self.log);
        let log_cap_scroll_root = Rc::clone(&self.log);
        let log_cap_scroll_overlay = Rc::clone(&self.log);
        let log_drag_start = Rc::clone(&self.log);
        let log_self_drop = Rc::clone(&self.log);
        let log_focus = Rc::clone(&self.log);
        let log_blur = Rc::clone(&self.log);

        let on_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            this.log.borrow_mut().push("btn:click".to_string());
            let m = this.model.clone();
            m.update(cx, |m, cx| {
                m.count += 1;
                let c = m.count;
                cx.notify();
                cx.emit(ModelChanged(c));
            });
        });

        let on_hover = cx.listener(|this: &mut Self, hovered: &bool, _win, cx| {
            this.hovered = *hovered;
            this.log.borrow_mut().push(format!("btn:hover:{hovered}"));
            cx.notify();
        });

        let on_inc = cx.listener(|this: &mut Self, _: &Increment, _win, cx| {
            this.log.borrow_mut().push("action:increment".to_string());
            let m = this.model.clone();
            m.update(cx, |m, cx| {
                m.count += 10;
                let c = m.count;
                cx.notify();
                cx.emit(ModelChanged(c));
            });
        });

        let on_reset = cx.listener(|this: &mut Self, _: &ResetChord, _win, cx| {
            this.log.borrow_mut().push("action:reset_chord".to_string());
            let m = this.model.clone();
            m.update(cx, |m, cx| {
                m.count = 0;
                cx.notify();
                cx.emit(ModelChanged(0));
            });
        });

        let on_drop = cx.listener(|this: &mut Self, item: &DragItem, _win, cx| {
            this.dropped_item = Some(item.0.clone());
            this.log.borrow_mut().push(format!("drop:{}", item.0));
            cx.notify();
        });

        let on_drop_files = cx.listener(|this: &mut Self, ev: &DropFilesEvent, _win, cx| {
            this.dropped_files = ev.paths.clone();
            this.dropped_files_pos = Some(ev.position);
            this.log.borrow_mut().push("zone:drop_files".to_string());
            cx.notify();
        });

        let on_key_down = cx.listener(|this: &mut Self, ev: &KeyDownEvent, _win, _cx| {
            this.last_key_info = Some((ev.keystroke.key_char.clone(), ev.location));
        });

        div()
            .id("root")
            .flex()
            .flex_col()
            .size_full()
            .p(px(10.0))
            .gap(px(10.0))
            .bg(rgb(0x101018))
            .key_context("Workspace Editor")
            .track_focus(&self.focus_root)
            .capture_mouse_down(MouseButton::Left, move |_, _, _| {
                log_cap.borrow_mut().push("root:capture_down".to_string());
            })
            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                log_bub.borrow_mut().push("root:bubble_down".to_string());
            })
            .capture_click(move |_, _, _| {
                log_cap_click
                    .borrow_mut()
                    .push("root:capture_click".to_string());
            })
            .capture_drop_files(move |_, _, _| {
                log_cap_files
                    .borrow_mut()
                    .push("root:capture_drop_files".to_string());
            })
            .capture_scroll_wheel(move |_, _, _| {
                log_cap_scroll_root
                    .borrow_mut()
                    .push("root:capture_scroll".to_string());
            })
            .on_key_down(on_key_down)
            .on_action::<Increment>(on_inc)
            .on_action::<ResetChord>(on_reset)
            // Row 1: Semantic Region containing Action button (x=10..130, y=10..50) + Drop zone (x=140..260, y=10..50)
            .child(
                div()
                    .id("controls-region")
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .h(px(40.0))
                    .a11y_role(AccessibilityRole::Region)
                    .a11y_name("Controls Region")
                    .when(self.show_action_button, |parent| {
                        parent.child(
                            div()
                                .id("action-btn")
                                .w(px(120.0))
                                .h(px(40.0))
                                .bg(rgb(0x204080))
                                .rounded_md()
                                .cursor_pointer()
                                .track_focus(&self.focus_btn)
                                .hover(|s| s.bg(rgb(0x3090F0)))
                                .active(|s| s.bg(rgb(0xF05020)))
                                .focus(|s| s.border_2().border_color(rgb(0xFFFFFF)))
                                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                    log_child.borrow_mut().push("btn:bubble_down".to_string());
                                })
                                .on_click(on_click)
                                .on_hover(move |h, win, app| on_hover(&h, win, app))
                                .on_focus(move |_, _| {
                                    log_focus.borrow_mut().push("btn:focus".to_string());
                                })
                                .on_blur(move |_, _| {
                                    log_blur.borrow_mut().push("btn:blur".to_string());
                                })
                                .on_drag(DragItem("card-42".to_string()), move |_, _, _, _| {
                                    log_drag_start
                                        .borrow_mut()
                                        .push("btn:drag_start".to_string());
                                })
                                .on_drop::<DragItem>(move |item, _, _| {
                                    log_self_drop
                                        .borrow_mut()
                                        .push(format!("btn:self_drop:{}", item.0));
                                })
                                .a11y_role(AccessibilityRole::Button)
                                .a11y_name("Action Button")
                                .child(TextElement::new("Click Me").accessible()),
                        )
                    })
                    .child(
                        div()
                            .id("drop-zone")
                            .w(px(120.0))
                            .h(px(40.0))
                            .bg(rgb(0x223322))
                            .track_focus(&self.focus_second)
                            .on_drop::<DragItem>(on_drop)
                            .on_drop_files(on_drop_files)
                            .a11y_role(AccessibilityRole::Region)
                            .a11y_name("Drop Zone")
                            .when_some(self.drop_zone_checked, |d, checked| d.a11y_checked(checked))
                            .child(Component::new(ChipBadge("Drop Here"))),
                    ),
            )
            // Row 2: 2-column CSS Grid (non-interactive decorative cells at y=60..140)
            .child(
                div()
                    .id("grid-box")
                    .grid()
                    .grid_cols(2)
                    .gap(px(10.0))
                    .w(px(250.0))
                    .h(px(80.0))
                    .child(div().id("grid-a").bg(rgb(0x334455)))
                    .child(div().id("grid-b").bg(rgb(0x554433))),
            )
            // Row 3: Scrollable clipped container (y=150..230) behind an overlapping front overlay
            // with `block_mouse_except_scroll()` + a capture-only scroll observer, nested inside
            // an outer scrollable container to verify observation vs consumption and clamping (S7)!
            .child(
                div()
                    .id("scroll-outer")
                    .flex()
                    .flex_col()
                    .relative()
                    .overflow_scroll()
                    .w(px(200.0))
                    .h(px(80.0))
                    .child(
                        div()
                            .id("scroll-box")
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .w(px(200.0))
                            .h(px(80.0))
                            .overflow_scroll()
                            .bg(rgb(0x1A1A24))
                            .child(div().h(px(200.0)).flex_shrink_0().bg(rgb(0x2A2A3A))),
                    )
                    .child(
                        div()
                            .id("scroll-overlay")
                            .absolute()
                            .top(px(0.0))
                            .left(px(0.0))
                            .w(px(200.0))
                            .h(px(80.0))
                            .block_mouse_except_scroll()
                            .capture_scroll_wheel(move |_, _, _| {
                                log_cap_scroll_overlay
                                    .borrow_mut()
                                    .push("overlay:capture_scroll".to_string());
                            }),
                    )
                    .child(div().h(px(200.0)).flex_shrink_0()),
            )
    }
}

#[test]
fn ui_end_to_end_layout_events_focus_keymap_actions_and_a11y() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "ui-e2e".to_string(),
        width: 600,
        height: 400,
        resizable: true,
        ..Default::default()
    })
    .expect("create headless platform");

    let mut app = App::new();
    app.attach_text_engine(platform.text_engine(), None);
    app.set_global(GlobalFlag(true));
    assert!(app.global::<GlobalFlag>().0);
    app.bind_keys([
        KeyBinding::new("ctrl-i", Increment, Some("Editor")),
        KeyBinding::new("ctrl-k ctrl-r", ResetChord, Some("Workspace")),
    ]);

    let log = Rc::new(RefCell::new(Vec::new()));
    let render_count = Rc::new(Cell::new(0usize));
    let root = app.new_entity(|cx| RootView::new(cx, Rc::clone(&log), Rc::clone(&render_count)));

    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(600.0), px(400.0)), 1.0);
    let mut second_window = Window::new(WindowId(2), Size::new(px(400.0), px(300.0)), 1.0);

    // 0. S5: Per-window revision invalidation: initial draw renders once; idle frame skips render;
    //    notify() independently invalidates BOTH windows!
    assert!(window.draw_if_needed(&root, &mut app));
    assert_eq!(render_count.get(), 1);
    assert!(!window.draw_if_needed(&root, &mut app));
    assert_eq!(render_count.get(), 1);
    assert!(second_window.draw_if_needed(&root, &mut app));
    assert_eq!(render_count.get(), 2);
    assert!(!second_window.draw_if_needed(&root, &mut app));

    root.update(&mut app, |_, cx| cx.notify());
    assert!(window.needs_redraw(&app));
    assert!(second_window.needs_redraw(&app));
    assert!(window.draw_if_needed(&root, &mut app));
    assert!(!window.needs_redraw(&app));
    // Drawing window 1 must NOT steal window 2's invalidation!
    assert!(second_window.needs_redraw(&app));
    assert!(second_window.draw_if_needed(&root, &mut app));

    // 1. Verify Taffy CSS Grid computed two 120px columns (250 - 10 gap = 240 / 2 = 120)
    //    AND S7: non-interactive grid cells are NOT registered as hitboxes!
    let grid_quads: Vec<_> = window
        .scene()
        .quads()
        .iter()
        .filter(|q| (q.bounds.y - 60.0).abs() < 1.0 && (q.bounds.width - 120.0).abs() < 1.0)
        .collect();
    assert_eq!(grid_quads.len(), 2, "expected 2 equal 120px CSS grid cells");
    let grid_hitboxes: Vec<_> = window
        .hitboxes()
        .iter()
        .filter(|h| (h.bounds.origin.y.0 - 60.0).abs() < 1.0)
        .collect();
    assert_eq!(
        grid_hitboxes.len(),
        0,
        "non-interactive grid divs must stay out of the hit stack"
    );

    // 2. Hover over action button at (60, 30): verify hover callback, cursor shape, and hover background color!
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 60.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(root.read(&app).hovered);
    assert_eq!(window.resolved_cursor(), CursorShape::PointingHand);
    assert!(window.draw_if_needed(&root, &mut app));
    let hovered_quad = window
        .scene()
        .quads()
        .iter()
        .find(|q| {
            (q.bounds.x - 10.0).abs() < 1.0
                && (q.bounds.y - 10.0).abs() < 1.0
                && (q.bounds.width - 120.0).abs() < 1.0
        })
        .expect("action button quad");
    assert_eq!(hovered_quad.background, rgb(0x3090F0).to_array());

    // 3. Click on action button: verify capture -> bubble ordering (including capture_click!), focus hierarchy, active style, and model observe/emit!
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(root.read(&app).focus_btn.is_focused(&window));
    assert!(root.read(&app).focus_root.contains_focused(&window));

    assert!(window.draw_if_needed(&root, &mut app));
    let active_quad = window
        .scene()
        .quads()
        .iter()
        .find(|q| {
            (q.bounds.x - 10.0).abs() < 1.0
                && (q.bounds.y - 10.0).abs() < 1.0
                && (q.bounds.width - 120.0).abs() < 1.0
        })
        .expect("active button quad");
    assert_eq!(active_quad.background, rgb(0xF05020).to_array());

    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    let entries = log.borrow().clone();
    assert_eq!(
        entries,
        vec![
            "btn:focus",
            "root:capture_down",
            "btn:bubble_down",
            "root:bubble_down",
            "root:capture_click",
            "btn:click",
        ]
    );
    assert_eq!(root.read(&app).model.clone().read(&app).count, 1);
    assert_eq!(root.read(&app).observed, 1);
    assert_eq!(root.read(&app).emitted, vec![1]);

    // 4. Key unicode + location propagation + Keymap single-stroke & multi-stroke chord matching
    window.handle_platform_event(
        &PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: key_name_to_keycode("x").unwrap(),
            physical_keycode: 88,
            unicode: Some('X'),
            location: KeyLocation::Right,
            pressed: true,
            echo: false,
            modifiers: Modifiers::SHIFT,
        },
        &mut app,
    );
    assert_eq!(
        root.read(&app).last_key_info,
        Some((Some("X".to_string()), KeyLocation::Right))
    );

    window.handle_platform_event(
        &PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: key_name_to_keycode("i").unwrap(),
            physical_keycode: 0,
            unicode: None,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers: Modifiers::CTRL,
        },
        &mut app,
    );
    assert_eq!(root.read(&app).model.clone().read(&app).count, 11);

    // Chord stroke 1: ctrl-k (pending)
    window.handle_platform_event(
        &PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: key_name_to_keycode("k").unwrap(),
            physical_keycode: 0,
            unicode: None,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers: Modifiers::CTRL,
        },
        &mut app,
    );
    assert_eq!(root.read(&app).model.clone().read(&app).count, 11);
    // Chord stroke 2: ctrl-r (matches ResetChord!)
    window.handle_platform_event(
        &PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: key_name_to_keycode("r").unwrap(),
            physical_keycode: 0,
            unicode: None,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers: Modifiers::CTRL,
        },
        &mut app,
    );
    assert_eq!(root.read(&app).model.clone().read(&app).count, 0);

    // 5. Tab focus traversal moves focus from action-btn -> drop-zone (and fires btn:blur)
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: key_name_to_keycode("tab").unwrap(),
            physical_keycode: 0,
            unicode: None,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(root.read(&app).focus_second.is_focused(&window));
    assert!(log.borrow().contains(&"btn:blur".to_string()));

    // Stationary click on action-btn must NOT invoke on_drag start callback!
    assert!(
        !log.borrow().contains(&"btn:drag_start".to_string()),
        "stationary click must not invoke drag_start callback, got {:?}",
        *log.borrow()
    );

    // 6. In-app drag-and-drop: mouse down on action-btn (60, 30), drag to drop-zone (190, 30), release!
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(
        !log.borrow().contains(&"btn:drag_start".to_string()),
        "mouse press alone must not invoke drag_start before threshold"
    );
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 190.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(
        log.borrow().contains(&"btn:drag_start".to_string()),
        "moving past threshold must invoke drag_start"
    );
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 190.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(root.read(&app).dropped_item.as_deref(), Some("card-42"));

    // 6b. Same-target drag-and-drop: press on action-btn (60, 30), drag past threshold to (90, 30),
    //     return to (60, 30), and release -> fires drag_start + self_drop and SUPPRESSES click!
    let count_before_same_target_drag = root.read(&app).model.clone().read(&app).count;
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 90.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 60.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(log.borrow().contains(&"btn:drag_start".to_string()));
    assert!(log.borrow().contains(&"btn:self_drop:card-42".to_string()));
    assert!(
        !log.borrow().contains(&"btn:click".to_string()),
        "completed same-target drag must suppress click dispatch, got {:?}",
        *log.borrow()
    );
    assert_eq!(
        root.read(&app).model.clone().read(&app).count,
        count_before_same_target_drag
    );

    // 6c. S10: Right-button press/release while a left-button drag is active must NOT terminate
    //     or prematurely dispatch the left drag; the drag completes only on the matching left release.
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 90.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(log.borrow().contains(&"btn:drag_start".to_string()));
    // Press and release right button over the button while left drag is still active.
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_RIGHT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_RIGHT,
            pressed: false,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(
        !log.borrow().contains(&"btn:self_drop:card-42".to_string()),
        "right-button release must not prematurely finish a left-button drag, got {:?}",
        *log.borrow()
    );
    assert!(
        window.active_drag().is_some(),
        "left-button active_drag must remain attached after right-button release"
    );
    // Now release the owning left button -> drop fires and click is suppressed.
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(log.borrow().contains(&"btn:self_drop:card-42".to_string()));
    assert!(!log.borrow().contains(&"btn:click".to_string()));

    // 6d. S10: Focus loss clears pending_drag and pressed styling so a later move does not activate
    //     an orphaned drag, and also clears an active_drag so a later release does not drop.
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::WindowFocusChanged {
            window_id: WindowId::PRIMARY,
            focused: false,
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 190.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(
        !log.borrow().contains(&"btn:drag_start".to_string()),
        "focus loss must clear pending_drag so later motion does not start a stale drag"
    );
    assert!(window.active_drag().is_none());

    // Start an active drag, lose focus, then release left -> no drop and no active_drag left.
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 90.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(window.active_drag().is_some());
    window.handle_platform_event(
        &PlatformEvent::WindowFocusChanged {
            window_id: WindowId::PRIMARY,
            focused: false,
        },
        &mut app,
    );
    assert!(
        window.active_drag().is_none(),
        "focus loss must clear active_drag"
    );
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 60.0,
            y: 30.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!(!log.borrow().contains(&"btn:self_drop:card-42".to_string()));
    assert!(!log.borrow().contains(&"btn:click".to_string()));

    // 7. S7: OS FilesDropped with explicit drop coordinates targets drop-zone (190, 30) EVEN WHEN
    //    the last ordinary mouse position was elsewhere (60, 30), walking Capture -> Bubble!
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 60.0,
            y: 30.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::FilesDropped {
            window_id: WindowId::PRIMARY,
            paths: vec![PathBuf::from("/tmp/hello.txt")],
            position: Some((190.0, 30.0)),
        },
        &mut app,
    );
    assert_eq!(
        root.read(&app).dropped_files,
        vec![PathBuf::from("/tmp/hello.txt")]
    );
    assert_eq!(
        root.read(&app).dropped_files_pos,
        Some(Point::new(px(190.0), px(30.0)))
    );
    assert_eq!(
        *log.borrow(),
        vec!["root:capture_drop_files", "zone:drop_files"]
    );

    // 8. S7: Scrollable container behind an overlapping `block_mouse_except_scroll()` overlay WITH
    //    a capture-only scroll observer still receives scroll events; shared ancestor capture runs
    //    at most ONCE per event; and when inner `scroll-box` clamps at its limit, scroll is not
    //    falsely consumed and flows to `scroll-outer`!
    log.borrow_mut().clear();
    window.handle_platform_event(
        &PlatformEvent::PointerScrollPrecise {
            window_id: WindowId::PRIMARY,
            delta_x: 0.0,
            delta_y: -30.0,
            x: 60.0,
            y: 180.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    let scroll_hbs: Vec<_> = window
        .hitboxes()
        .iter()
        .filter(|h| {
            h.behavior == HitboxBehavior::Normal
                && (h.bounds.origin.y.0 - 150.0).abs() < 1.0
                && (h.bounds.size.height.0 - 80.0).abs() < 1.0
        })
        .collect();
    assert_eq!(
        scroll_hbs.len(),
        2,
        "expected scroll-outer and scroll-box hitboxes"
    );
    let outer_scroll_key = scroll_hbs[0].element_key.unwrap();
    let inner_scroll_key = scroll_hbs[1].element_key.unwrap();
    assert!((window.scroll_offset(inner_scroll_key).y.0 - 30.0).abs() < 0.1);
    assert!(
        window.scroll_offset(outer_scroll_key).y.0.abs() < 0.1,
        "outer scroll container must not scroll while inner scroll-box consumed the delta"
    );
    assert_eq!(
        *log.borrow(),
        vec!["root:capture_scroll", "overlay:capture_scroll"],
        "shared ancestor root capture must fire once and overlay capture observer must not block inner scroll"
    );

    // Scroll inner scroll-box to its bottom limit (max_y = 120.0), then scroll further:
    // clamped inner scroll-box returns false (unconsumed) so scroll-outer now scrolls!
    window.set_scroll_offset(inner_scroll_key, Point::new(px(0.0), px(120.0)));
    window.handle_platform_event(
        &PlatformEvent::PointerScrollPrecise {
            window_id: WindowId::PRIMARY,
            delta_x: 0.0,
            delta_y: -25.0,
            x: 60.0,
            y: 180.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert!((window.scroll_offset(inner_scroll_key).y.0 - 120.0).abs() < 0.1);
    assert!(
        (window.scroll_offset(outer_scroll_key).y.0 - 25.0).abs() < 0.1,
        "clamped inner scroll-box must not consume scroll; outer container must receive it"
    );

    // 9. IME preedit & commit
    window.handle_platform_event(
        &PlatformEvent::ImePreedit {
            window_id: WindowId::PRIMARY,
            text: "kanji".to_string(),
            cursor_start: 0,
            cursor_end: 5,
        },
        &mut app,
    );
    assert_eq!(window.ime_state().preedit_text, "kanji");
    window.handle_platform_event(
        &PlatformEvent::ImeCommit {
            window_id: WindowId::PRIMARY,
            text: "漢字".to_string(),
        },
        &mut app,
    );
    assert!(window.ime_state().preedit_text.is_empty());
    assert_eq!(window.ime_state().last_commit.as_deref(), Some("漢字"));

    // 10. S6: Hierarchical AccessKit tree, stable IDs across redraws, inbound Click using pre-redraw ID,
    //     and explicit focus restoration when the focused button disappears!
    let focus_btn = root.read(&app).focus_btn.clone();
    window.focus(&focus_btn, &mut app);
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();

    let btn_node_id = platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let root_node = state.root();
            // Root must contain Controls Region, which nests Action Button -> StaticText("Click Me")!
            let region = root_node
                .children()
                .find(|c| c.data().label() == Some("Controls Region"))
                .expect("Controls Region must be child of window root");
            let btn = region
                .children()
                .find(|c| c.data().label() == Some("Action Button"))
                .expect("Action Button must be nested under Controls Region");
            assert_eq!(btn.role(), gedk_platform::accesskit::Role::Button);
            let label_child = btn
                .children()
                .find(|c| c.data().label() == Some("Click Me"))
                .expect("StaticText must be nested under Action Button");
            assert_eq!(
                label_child.role(),
                gedk_platform::accesskit::Role::Label
            );
            btn.locate().0.0
        })
        .unwrap();

    // Redraw & re-sync WITHOUT changing the button -> its AccessibilityElementId MUST stay identical!
    window.mark_dirty();
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();
    let btn_node_id_after = platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let region = state
                .root()
                .children()
                .find(|c| c.data().label() == Some("Controls Region"))
                .unwrap();
            let btn = region
                .children()
                .find(|c| c.data().label() == Some("Action Button"))
                .unwrap();
            btn.locate().0.0
        })
        .unwrap();
    assert_eq!(
        btn_node_id, btn_node_id_after,
        "surviving accessibility node must keep its stable ID across redraws"
    );

    // Action targeting the pre-redraw ID still dispatches cleanly!
    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: gedk_platform::AccessibilityElementId(btn_node_id),
            action: AccessibilityActionKind::Click,
            data: None,
        },
        &mut app,
    );
    assert_eq!(root.read(&app).model.clone().read(&app).count, 1);

    // Hide the currently focused Action Button AND clear Drop Zone's optional `a11y_checked`
    // (`Some(true) -> None`) -> sync must retire removed button, recreate ONLY Drop Zone so stale
    // checked state does not linger (keeping Controls Region's stable ID), and reconcile BOTH
    // Window::focused_id() AND AccessKit focus onto Drop Zone!
    let controls_region_id_before = platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let region = state
                .root()
                .children()
                .find(|c| c.data().label() == Some("Controls Region"))
                .unwrap();
            let dz = region
                .children()
                .find(|c| c.data().label() == Some("Drop Zone"))
                .unwrap();
            assert_eq!(
                dz.data().toggled(),
                Some(gedk_platform::accesskit::Toggled::True),
                "Drop Zone should initially expose toggled=True"
            );
            region.locate().0.0
        })
        .unwrap();

    root.update(&mut app, |r, cx| {
        r.show_action_button = false;
        r.drop_zone_checked = None;
        cx.notify();
    });
    assert!(window.draw_if_needed(&root, &mut app));
    assert_eq!(
        window.focused_id(),
        Some(root.read(&app).focus_second.id),
        "Window keyboard focus must reconcile to surviving tab stop when focused control disappears"
    );
    window.sync_accessibility(&mut platform).unwrap();
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let region = state
                .root()
                .children()
                .find(|c| c.data().label() == Some("Controls Region"))
                .unwrap();
            assert_eq!(
                region.locate().0.0,
                controls_region_id_before,
                "unrelated Controls Region must keep its stable ID when Drop Zone recreates to clear checked"
            );
            let focused = state
                .focus()
                .expect("focus must be restored when focused node disappears");
            assert_ne!(focused.locate().0.0, btn_node_id);
            assert_eq!(focused.data().label(), Some("Drop Zone"));
            assert_eq!(
                focused.data().toggled(),
                None,
                "Some -> None checked transition must clear native toggled state"
            );
        })
        .unwrap();

    // Blurring window focus falls AccessKit focus cleanly back to the window root.
    window.blur(&mut app);
    assert!(window.draw_if_needed(&root, &mut app));
    assert_eq!(window.focused_id(), None);
    window.sync_accessibility(&mut platform).unwrap();
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            assert_eq!(
                state.focus().map(|n| n.id()),
                Some(state.root().id()),
                "AccessKit focus must fall back to window root when no keyboard focus target exists"
            );
        })
        .unwrap();

    // 11. S5: Invalidation raised DURING render() is preserved for the next frame, and swapping
    //     between two already-created root entities at the same App revision forces a redraw!
    let alt_renders = Rc::new(Cell::new(0usize));
    let alt_root = app.new_entity(|_| AltRootView {
        render_count: Rc::clone(&alt_renders),
    });
    root.update(&mut app, |r, cx| {
        r.notify_during_render = true;
        cx.notify();
    });
    assert!(window.draw_if_needed(&root, &mut app));
    assert!(
        window.needs_redraw(&app),
        "cx.notify() raised inside render() must NOT be swallowed as consumed"
    );
    assert!(window.draw_if_needed(&root, &mut app));
    assert!(!window.needs_redraw(&app));
    assert!(!window.draw_if_needed(&root, &mut app));

    // Swap to alt_root WITHOUT advancing app.state_revision(): draw_if_needed must still redraw!
    let rev_before_swap = app.state_revision();
    assert!(window.draw_if_needed(&alt_root, &mut app));
    assert_eq!(app.state_revision(), rev_before_swap);
    assert_eq!(alt_renders.get(), 1);
    assert!(!window.draw_if_needed(&alt_root, &mut app));
    assert_eq!(alt_renders.get(), 1);
    // Swap back to original root at the same revision -> redraws again!
    assert!(window.draw_if_needed(&root, &mut app));

    // 12. Real TextServerAdvanced shaping for Window::paint_text & TextElement::truncate(),
    //     plus real synced AccessKit numeric slider actions via Context::value_listener / handler.
    let latin_bytes = load_noto_font_bytes(NotoFont::Latin).expect("read noto latin font");
    let font_id = app
        .text_engine_mut()
        .expect("attached text engine")
        .load_font_bytes(&latin_bytes)
        .expect("load noto latin font");
    app.set_default_font(font_id);

    struct ShapedAndNumericView {
        value: f64,
        canvas_text_width: Rc<Cell<f32>>,
    }

    impl Render for ShapedAndNumericView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let canvas_w = Rc::clone(&self.canvas_text_width);
            div()
                .id("shaped-numeric-root")
                .size_full()
                .flex_col()
                .child(
                    canvas(move |bounds, win, app| {
                        let ts = gedk::TextStyle {
                            color: rgb(0xAABBCC),
                            font_size: px(14.0),
                            font_family: None,
                            underline: None,
                            ..Default::default()
                        };
                        let w = win.paint_text(
                            point(px(bounds.origin.x.0 + 4.0), px(bounds.origin.y.0 + 4.0)),
                            "Tempo 128.0",
                            &ts,
                            app,
                        );
                        canvas_w.set(w);
                    })
                    .w(px(200.0))
                    .h(px(28.0)),
                )
                .child(
                    div()
                        .w(px(48.0))
                        .flex_row()
                        .text_color(rgb(0x11EE22))
                        .child(
                            TextElement::new("SuperLongTrackNameForShapedTruncation").truncate(),
                        ),
                )
                .child(
                    div()
                        .w(px(48.0))
                        .flex_row()
                        .text_color(rgb(0xEE2211))
                        .child(TextElement::new("SuperLongTrackNameForShapedTruncation")),
                )
                .child(
                    div()
                        .id("gain-slider")
                        .w(px(120.0))
                        .h(px(24.0))
                        .a11y_role(AccessibilityRole::Slider)
                        .a11y_name("Gain")
                        .a11y_numeric(self.value, 0.0, 100.0, 5.0)
                        .on_a11y_set_numeric_value(cx.value_listener(|this, v: f64, _, cx| {
                            this.value = v;
                            cx.notify();
                        }))
                        .on_a11y_increment(cx.handler(|this, _, cx| {
                            this.value += 5.0;
                            cx.notify();
                        }))
                        .on_a11y_decrement(cx.handler(|this, _, cx| {
                            this.value -= 5.0;
                            cx.notify();
                        })),
                )
        }
    }

    let canvas_text_width = Rc::new(Cell::new(0.0f32));
    let shaped_view = app.new_entity(|_| ShapedAndNumericView {
        value: 50.0,
        canvas_text_width: Rc::clone(&canvas_text_width),
    });
    window.draw(&shaped_view, &mut app);

    assert!(
        canvas_text_width.get() > 20.0,
        "paint_text with loaded font should return positive shaped advance width, got {}",
        canvas_text_width.get()
    );
    let canvas_glyphs = window
        .scene()
        .monochrome_sprites()
        .iter()
        .filter(|g| g.color == rgb(0xAABBCC).to_array())
        .count();
    assert!(
        canvas_glyphs >= 8,
        "paint_text should emit real shaped glyphs into Scene, got {canvas_glyphs}"
    );

    let trunc_glyphs: Vec<_> = window
        .scene()
        .monochrome_sprites()
        .iter()
        .filter(|g| g.color == rgb(0x11EE22).to_array())
        .collect();
    assert!(
        !trunc_glyphs.is_empty(),
        "truncated text should emit shaped glyphs"
    );
    assert!(
        trunc_glyphs
            .iter()
            .all(|g| (g.content_mask.bounds.width - 48.0).abs() < 0.5),
        "truncated text glyphs must be clipped to the 48px container width"
    );

    let untrunc_glyphs: Vec<_> = window
        .scene()
        .monochrome_sprites()
        .iter()
        .filter(|g| g.color == rgb(0xEE2211).to_array())
        .collect();
    assert!(
        !untrunc_glyphs.is_empty(),
        "untruncated text should emit shaped glyphs"
    );
    assert!(
        untrunc_glyphs
            .iter()
            .all(|g| g.content_mask.bounds.width > 100.0),
        "untruncated text glyphs must keep the enclosing viewport clip mask"
    );

    window.sync_accessibility(&mut platform).unwrap();
    let slider_node_id = platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let slider = state
                .root()
                .children()
                .find(|c| c.data().label() == Some("Gain"))
                .expect("Gain slider node must be synced into AccessKit");
            assert_eq!(slider.role(), gedk_platform::accesskit::Role::Slider);
            assert!(
                slider
                    .data()
                    .supports_action(gedk_platform::accesskit::Action::SetValue)
            );
            assert!(
                slider
                    .data()
                    .supports_action(gedk_platform::accesskit::Action::Increment)
            );
            assert!(
                slider
                    .data()
                    .supports_action(gedk_platform::accesskit::Action::Decrement)
            );
            slider.locate().0.0
        })
        .unwrap();

    let slider_target = gedk_platform::AccessibilityElementId(slider_node_id);
    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: slider_target,
            action: AccessibilityActionKind::SetValue,
            data: Some(AccessibilityActionData::NumericValue(72.5)),
        },
        &mut app,
    );
    assert_eq!(shaped_view.read(&app).value, 72.5);

    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: slider_target,
            action: AccessibilityActionKind::SetValue,
            data: Some(AccessibilityActionData::NumericValue(f64::NAN)),
        },
        &mut app,
    );
    assert_eq!(shaped_view.read(&app).value, 72.5);

    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: slider_target,
            action: AccessibilityActionKind::SetValue,
            data: Some(AccessibilityActionData::Value(" 81.25 ".to_string())),
        },
        &mut app,
    );
    assert_eq!(shaped_view.read(&app).value, 81.25);

    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: slider_target,
            action: AccessibilityActionKind::SetValue,
            data: Some(AccessibilityActionData::Value("nope".to_string())),
        },
        &mut app,
    );
    assert_eq!(shaped_view.read(&app).value, 81.25);

    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: slider_target,
            action: AccessibilityActionKind::Increment,
            data: None,
        },
        &mut app,
    );
    assert_eq!(shaped_view.read(&app).value, 86.25);

    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: slider_target,
            action: AccessibilityActionKind::Decrement,
            data: None,
        },
        &mut app,
    );
    assert_eq!(shaped_view.read(&app).value, 81.25);

    // The cache must preserve the exact scene (including fractional font-size clamps),
    // invalidate on attach_text_engine, and never serve glyphs for a freed font.
    window.draw(&shaped_view, &mut app);
    let cached_mono = window.scene().monochrome_sprites().to_vec();
    let cached_poly = window.scene().polychrome_sprites().to_vec();
    let cached_width = canvas_text_width.get();
    assert!(!cached_mono.is_empty() || !cached_poly.is_empty());
    app.set_shaped_text_cache_capacity(0);
    window.draw(&shaped_view, &mut app);
    assert_eq!(cached_mono, window.scene().monochrome_sprites());
    assert_eq!(cached_poly, window.scene().polychrome_sprites());
    assert_eq!(cached_width, canvas_text_width.get());

    // Fractional font sizes sharing a rounded size_px (9.5 and 10.0 -> 10px) must retain
    // exact unrounded clamps for both TextElement layout/paint and Window::paint_text.
    struct FractionalFontView {
        font_size: f32,
        canvas_width: Rc<Cell<f32>>,
    }
    impl Render for FractionalFontView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let font_size = self.font_size;
            let canvas_width = Rc::clone(&self.canvas_width);
            div()
                .id("fractional-font-root")
                .size_full()
                .flex_col()
                .child(
                    div()
                        .text_size(px(font_size))
                        .text_color(rgb(0xEEEEEE))
                        .child(TextElement::new("Bar 12.1")),
                )
                .child(
                    canvas(move |bounds, win, app| {
                        let ts = gedk::TextStyle {
                            color: rgb(0xCCCCCC),
                            font_size: px(font_size),
                            font_family: None,
                            underline: None,
                            ..Default::default()
                        };
                        let w = win.paint_text(bounds.origin, "Bar 12.1", &ts, app);
                        canvas_width.set(w);
                    })
                    .w(px(160.0))
                    .h(px(24.0)),
                )
        }
    }
    let frac_canvas_w = Rc::new(Cell::new(0.0f32));
    let frac_view = app.new_entity(|_| FractionalFontView {
        font_size: 10.0,
        canvas_width: Rc::clone(&frac_canvas_w),
    });
    app.set_shaped_text_cache_capacity(4096);
    // Warm cache at 10.0px (rounds to 10), then draw at 9.5px (also rounds to 10).
    window.draw(&frac_view, &mut app);
    frac_view.update(&mut app, |v, cx| {
        v.font_size = 9.5;
        cx.notify();
    });
    window.draw(&frac_view, &mut app);
    let frac_cached_mono = window.scene().monochrome_sprites().to_vec();
    let frac_cached_poly = window.scene().polychrome_sprites().to_vec();
    let frac_cached_w = frac_canvas_w.get();
    assert!(!frac_cached_mono.is_empty() || !frac_cached_poly.is_empty());
    app.set_shaped_text_cache_capacity(0);
    window.draw(&frac_view, &mut app);
    assert_eq!(frac_cached_mono, window.scene().monochrome_sprites());
    assert_eq!(frac_cached_poly, window.scene().polychrome_sprites());
    assert_eq!(frac_cached_w, frac_canvas_w.get());

    // Over-capacity incremental eviction and engine reattachment invalidation.
    app.set_shaped_text_cache_capacity(2);
    let style_14 = gedk::TextStyle {
        color: rgb(0xFFFFFF),
        font_size: px(14.0),
        font_family: None,
        underline: None,
        ..Default::default()
    };
    let w_hot = window.paint_text(point(px(0.0), px(0.0)), "Hot Label", &style_14, &mut app);
    let _ = window.paint_text(point(px(0.0), px(0.0)), "Temp 1", &style_14, &mut app);
    let _ = window.paint_text(point(px(0.0), px(0.0)), "Temp 2", &style_14, &mut app);
    assert_eq!(
        window.paint_text(point(px(0.0), px(0.0)), "Hot Label", &style_14, &mut app),
        w_hot
    );

    // Reattaching a text engine clears stale cached entries while keeping capacity usable.
    app.set_shaped_text_cache_capacity(4096);
    window.draw(&shaped_view, &mut app);
    assert!(!window.scene().monochrome_sprites().is_empty());
    app.attach_text_engine(platform.text_engine(), None);
    window.draw(&shaped_view, &mut app);
    assert!(window.scene().monochrome_sprites().is_empty());
    assert!(window.scene().polychrome_sprites().is_empty());

    // Reattach with a live default font and a secondary font, then free only the default font.
    app.attach_text_engine(platform.text_engine(), Some(font_id));
    let live_font_id = app
        .text_engine_mut()
        .expect("attached text engine")
        .load_font_bytes(&latin_bytes)
        .expect("load secondary noto latin font");
    app.register_font_family("secondary-live", live_font_id);
    window.draw(&shaped_view, &mut app);
    assert!(!window.scene().monochrome_sprites().is_empty());

    let engine = app.text_engine_mut().expect("attached text engine");
    engine.free_font(font_id).expect("free the shaped font");
    window.draw(&shaped_view, &mut app);
    assert!(window.scene().monochrome_sprites().is_empty());
    assert!(window.scene().polychrome_sprites().is_empty());
    let expected_fallback_w = "Tempo 128.0".chars().count() as f32 * 14.0 * 0.58;
    assert!((canvas_text_width.get() - expected_fallback_w).abs() < 1e-4);

    // Unrelated live font must continue shaping cleanly after freeing the first font.
    let secondary_style = gedk::TextStyle {
        color: rgb(0xFFFFFF),
        font_size: px(14.0),
        font_family: Some("secondary-live".into()),
        underline: None,
        ..Default::default()
    };
    window.scene_mut().clear();
    let secondary_w = window.paint_text(
        point(px(0.0), px(0.0)),
        "Still Alive",
        &secondary_style,
        &mut app,
    );
    assert!(secondary_w > 20.0);
    assert!(!window.scene().monochrome_sprites().is_empty());

    // App::load_font_bytes deduplicates identical live font bytes across family registrations.
    let dedup_a = app
        .load_font_bytes("dedup-a", &latin_bytes)
        .expect("load dedup-a");
    let dedup_b = app
        .load_font_bytes("dedup-b", &latin_bytes)
        .expect("load dedup-b");
    assert_eq!(dedup_a, dedup_b);
    assert_eq!(app.resolve_font(Some("dedup-a")), Some(dedup_a));
    assert_eq!(app.resolve_font(Some("dedup-b")), Some(dedup_a));
}

#[test]
fn anonymous_child_replacement_does_not_receive_click() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        PanelA,
        PanelB,
        Hidden,
    }

    struct ReplaceView {
        mode: Mode,
        a_clicks: Rc<Cell<usize>>,
        b_clicks: Rc<Cell<usize>>,
    }

    impl Render for ReplaceView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let a_clicks = Rc::clone(&self.a_clicks);
            let b_clicks = Rc::clone(&self.b_clicks);
            div().id("replace-root").size_full().child(match self.mode {
                Mode::PanelA => div()
                    .id("panel-a")
                    .w(px(120.0))
                    .h(px(40.0))
                    .child(div().size_full().on_click(move |_, _, _| {
                        a_clicks.set(a_clicks.get() + 1);
                    }))
                    .into_any_element(),
                Mode::PanelB => div()
                    .id("panel-b")
                    .w(px(120.0))
                    .h(px(40.0))
                    .child(div().size_full().on_click(move |_, _, _| {
                        b_clicks.set(b_clicks.get() + 1);
                    }))
                    .into_any_element(),
                Mode::Hidden => div()
                    .id("panel-empty")
                    .w(px(120.0))
                    .h(px(40.0))
                    .into_any_element(),
            })
        }
    }

    let mut app = App::new();
    let a_clicks = Rc::new(Cell::new(0usize));
    let b_clicks = Rc::new(Cell::new(0usize));
    let view = app.new_entity(|_| ReplaceView {
        mode: Mode::PanelA,
        a_clicks: Rc::clone(&a_clicks),
        b_clicks: Rc::clone(&b_clicks),
    });
    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(200.0)), 1.0);
    window.draw(&view, &mut app);

    // 1. Control: press -> redraw same tree -> release on panel-a's anonymous child fires 1 click.
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.draw(&view, &mut app);
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(a_clicks.get(), 1);
    assert_eq!(b_clicks.get(), 0);

    // 2. Replacement: press on panel-a's anonymous child, replace with panel-b's anonymous child
    //    at the exact same position during redraw, then release -> replacement must get 0 clicks!
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    view.update(&mut app, |v, cx| {
        v.mode = Mode::PanelB;
        cx.notify();
    });
    window.draw(&view, &mut app);
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(
        b_clicks.get(),
        0,
        "replacement anonymous child under a different named container must not receive click"
    );

    // 3. Disappearance cancellation: press on panel-b's child, hide it on redraw, then restore
    //    it on another redraw before release -> press ownership was cancelled when it disappeared.
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    view.update(&mut app, |v, cx| {
        v.mode = Mode::Hidden;
        cx.notify();
    });
    window.draw(&view, &mut app);
    view.update(&mut app, |v, cx| {
        v.mode = Mode::PanelB;
        cx.notify();
    });
    window.draw(&view, &mut app);
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(
        b_clicks.get(),
        0,
        "press ownership must be cancelled when the originating element disappears"
    );
}

#[test]
fn chord_mismatch_retains_new_chord_prefix() {
    actions!(chord_restart, [FirstChord, SecondChord]);

    struct ChordView {
        focus: FocusHandle,
        first_count: Rc<Cell<usize>>,
        second_count: Rc<Cell<usize>>,
    }

    impl Render for ChordView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let first = Rc::clone(&self.first_count);
            let second = Rc::clone(&self.second_count);
            div()
                .id("chord-root")
                .size_full()
                .key_context("ChordScope")
                .track_focus(&self.focus)
                .on_action::<FirstChord>(move |_, _, _| {
                    first.set(first.get() + 1);
                })
                .on_action::<SecondChord>(move |_, _, _| {
                    second.set(second.get() + 1);
                })
        }
    }

    let mut app = App::new();
    app.bind_keys([
        KeyBinding::new("ctrl-k ctrl-r", FirstChord, Some("ChordScope")),
        KeyBinding::new("ctrl-x ctrl-y", SecondChord, Some("ChordScope")),
    ]);
    let focus = app.focus_handle();
    let first_count = Rc::new(Cell::new(0usize));
    let second_count = Rc::new(Cell::new(0usize));
    let view = app.new_entity(|_| ChordView {
        focus: focus.clone(),
        first_count: Rc::clone(&first_count),
        second_count: Rc::clone(&second_count),
    });

    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(200.0), px(100.0)), 1.0);
    window.draw(&view, &mut app);
    window.focus(&focus, &mut app);

    let send_ctrl = |win: &mut Window, app: &mut App, key: &str| {
        win.handle_platform_event(
            &PlatformEvent::Key {
                window_id: WindowId::PRIMARY,
                keycode: key_name_to_keycode(key).unwrap(),
                physical_keycode: 0,
                unicode: None,
                location: KeyLocation::Unspecified,
                pressed: true,
                echo: false,
                modifiers: Modifiers::CTRL,
            },
            app,
        );
    };

    // Control: Ctrl-X Ctrl-Y alone dispatches SecondChord.
    send_ctrl(&mut window, &mut app, "x");
    send_ctrl(&mut window, &mut app, "y");
    assert_eq!(second_count.get(), 1);
    assert_eq!(first_count.get(), 0);

    // Restart: Ctrl-K (prefix 1) -> Ctrl-X (mismatch, starts prefix 2) -> Ctrl-Y (completes prefix 2).
    send_ctrl(&mut window, &mut app, "k");
    send_ctrl(&mut window, &mut app, "x");
    send_ctrl(&mut window, &mut app, "y");
    assert_eq!(
        second_count.get(),
        2,
        "Ctrl-K Ctrl-X Ctrl-Y must retain Ctrl-X as the new chord prefix and dispatch SecondChord"
    );
    assert_eq!(first_count.get(), 0);
}

#[test]
fn pending_chord_cleared_on_window_focus_loss() {
    actions!(chord_focus_loss, [SaveChord]);

    struct FocusChordView {
        focus: FocusHandle,
        saves: Rc<Cell<usize>>,
    }

    impl Render for FocusChordView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let saves = Rc::clone(&self.saves);
            div()
                .id("focus-chord-root")
                .size_full()
                .key_context("Editor")
                .track_focus(&self.focus)
                .on_action::<SaveChord>(move |_, _, _| {
                    saves.set(saves.get() + 1);
                })
        }
    }

    let mut app = App::new();
    app.bind_keys([KeyBinding::new("ctrl-k ctrl-s", SaveChord, Some("Editor"))]);
    let focus = app.focus_handle();
    let saves = Rc::new(Cell::new(0usize));
    let view = app.new_entity(|_| FocusChordView {
        focus: focus.clone(),
        saves: Rc::clone(&saves),
    });

    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(200.0), px(100.0)), 1.0);
    window.draw(&view, &mut app);
    window.focus(&focus, &mut app);

    let send_ctrl = |win: &mut Window, app: &mut App, key: &str| {
        win.handle_platform_event(
            &PlatformEvent::Key {
                window_id: WindowId::PRIMARY,
                keycode: key_name_to_keycode(key).unwrap(),
                physical_keycode: 0,
                unicode: None,
                location: KeyLocation::Unspecified,
                pressed: true,
                echo: false,
                modifiers: Modifiers::CTRL,
            },
            app,
        );
    };

    // Uninterrupted control: Ctrl-K Ctrl-S dispatches SaveChord once.
    send_ctrl(&mut window, &mut app, "k");
    send_ctrl(&mut window, &mut app, "s");
    assert_eq!(saves.get(), 1);

    // Interrupted by window focus loss: Ctrl-K -> blur -> focus -> Ctrl-S must NOT dispatch.
    send_ctrl(&mut window, &mut app, "k");
    window.handle_platform_event(
        &PlatformEvent::WindowFocusChanged {
            window_id: WindowId::PRIMARY,
            focused: false,
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::WindowFocusChanged {
            window_id: WindowId::PRIMARY,
            focused: true,
        },
        &mut app,
    );
    send_ctrl(&mut window, &mut app, "s");
    assert_eq!(
        saves.get(),
        1,
        "pending keyboard chord must be cleared on WindowFocusChanged(false)"
    );
}

#[test]
fn keyed_same_parent_sibling_shift_and_pending_drag_reconciliation() {
    struct SiblingListView {
        show_first: bool,
        first_draggable: bool,
        first_clicks: Rc<Cell<usize>>,
        second_clicks: Rc<Cell<usize>>,
        first_drags: Rc<Cell<usize>>,
        second_drags: Rc<Cell<usize>>,
    }

    impl Render for SiblingListView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let first_clicks = Rc::clone(&self.first_clicks);
            let second_clicks = Rc::clone(&self.second_clicks);
            let first_drags = Rc::clone(&self.first_drags);
            let second_drags = Rc::clone(&self.second_drags);
            let first_draggable = self.first_draggable;

            div()
                .id("shared-parent")
                .flex()
                .flex_col()
                .size_full()
                .when(self.show_first, |parent| {
                    let mut first =
                        div()
                            .id("sibling-1")
                            .w(px(120.0))
                            .h(px(40.0))
                            .on_click(move |_, _, _| {
                                first_clicks.set(first_clicks.get() + 1);
                            });
                    if first_draggable {
                        first = first.on_drag(DragItem("first".to_string()), move |_, _, _, _| {
                            first_drags.set(first_drags.get() + 1);
                        });
                    }
                    parent.child(first)
                })
                .child(
                    div()
                        .id("sibling-2")
                        .w(px(120.0))
                        .h(px(40.0))
                        .on_click(move |_, _, _| {
                            second_clicks.set(second_clicks.get() + 1);
                        })
                        .on_drag(DragItem("second".to_string()), move |_, _, _, _| {
                            second_drags.set(second_drags.get() + 1);
                        }),
                )
        }
    }

    let mut app = App::new();
    let first_clicks = Rc::new(Cell::new(0usize));
    let second_clicks = Rc::new(Cell::new(0usize));
    let first_drags = Rc::new(Cell::new(0usize));
    let second_drags = Rc::new(Cell::new(0usize));
    let view = app.new_entity(|_| SiblingListView {
        show_first: true,
        first_draggable: true,
        first_clicks: Rc::clone(&first_clicks),
        second_clicks: Rc::clone(&second_clicks),
        first_drags: Rc::clone(&first_drags),
        second_drags: Rc::clone(&second_drags),
    });
    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(200.0)), 1.0);
    window.draw(&view, &mut app);

    // 1. Stable-ID redraw control: press sibling-1, redraw with sibling-1 still present, release -> 1 click.
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.draw(&view, &mut app);
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(first_clicks.get(), 1);
    assert_eq!(second_clicks.get(), 0);

    // 2. Same-parent sibling shift: press sibling-1 at (40, 20), remove sibling-1 during redraw
    //    so sibling-2 shifts into slot 0 at (40, 20), then move past drag threshold and release ->
    //    neither sibling-1's stale pending drag nor sibling-2's click/drag may fire!
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    view.update(&mut app, |v, cx| {
        v.show_first = false;
        cx.notify();
    });
    window.draw(&view, &mut app);
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 60.0,
            y: 20.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(
        first_drags.get(),
        0,
        "removed sibling-1 must not fire stale pending drag"
    );
    assert_eq!(
        second_drags.get(),
        0,
        "shifted sibling-2 must not inherit sibling-1's pending drag"
    );
    assert_eq!(
        second_clicks.get(),
        0,
        "shifted sibling-2 must not inherit sibling-1's press"
    );
    assert!(window.active_drag().is_none());

    // 3. Pending-drag removal on redraw: restore sibling-1, press it, then remove its on_drag
    //    handler on redraw before crossing the drag threshold -> pending drag is cancelled!
    view.update(&mut app, |v, cx| {
        v.show_first = true;
        v.first_draggable = true;
        cx.notify();
    });
    window.draw(&view, &mut app);
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    view.update(&mut app, |v, cx| {
        v.first_draggable = false;
        cx.notify();
    });
    window.draw(&view, &mut app);
    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 60.0,
            y: 20.0,
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(
        first_drags.get(),
        0,
        "removing on_drag during redraw must cancel pending_drag instead of running the old callback"
    );
    assert!(window.active_drag().is_none());
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 40.0,
            y: 20.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
}

#[test]
fn programmatic_focus_and_blur_invoke_callbacks() {
    struct FocusView {
        first: FocusHandle,
        second: FocusHandle,
        first_focus: Rc<Cell<u32>>,
        first_blur: Rc<Cell<u32>>,
        second_focus: Rc<Cell<u32>>,
        second_blur: Rc<Cell<u32>>,
    }

    impl Render for FocusView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let ff = Rc::clone(&self.first_focus);
            let fb = Rc::clone(&self.first_blur);
            let sf = Rc::clone(&self.second_focus);
            let sb = Rc::clone(&self.second_blur);
            div().w_full().h_full().flex_col().children([
                div()
                    .id("first")
                    .w(px(100.0))
                    .h(px(40.0))
                    .track_focus(&self.first)
                    .on_focus(move |_, _| ff.set(ff.get() + 1))
                    .on_blur(move |_, _| fb.set(fb.get() + 1)),
                div()
                    .id("second")
                    .w(px(100.0))
                    .h(px(40.0))
                    .track_focus(&self.second)
                    .on_focus(move |_, _| sf.set(sf.get() + 1))
                    .on_blur(move |_, _| sb.set(sb.get() + 1)),
            ])
        }
    }

    let mut app = App::new();
    let first = FocusHandle::new().tab_index(1);
    let second = FocusHandle::new().tab_index(2);
    let first_focus = Rc::new(Cell::new(0));
    let first_blur = Rc::new(Cell::new(0));
    let second_focus = Rc::new(Cell::new(0));
    let second_blur = Rc::new(Cell::new(0));

    let view = app.new_entity(|_| FocusView {
        first: first.clone(),
        second: second.clone(),
        first_focus: Rc::clone(&first_focus),
        first_blur: Rc::clone(&first_blur),
        second_focus: Rc::clone(&second_focus),
        second_blur: Rc::clone(&second_blur),
    });

    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(200.0), px(120.0)), 1.0);
    window.draw(&view, &mut app);

    // Programmatic FocusHandle::focus fires on_focus.
    first.focus(&mut window, &mut app);
    assert_eq!(window.focused_id(), Some(first.id));
    assert_eq!(first_focus.get(), 1);
    assert_eq!(first_blur.get(), 0);

    // Switching focus programmatically fires old on_blur and new on_focus.
    window.focus(&second, &mut app);
    assert_eq!(window.focused_id(), Some(second.id));
    assert_eq!(first_blur.get(), 1);
    assert_eq!(second_focus.get(), 1);
    assert_eq!(second_blur.get(), 0);

    // Programmatic blur fires on_blur.
    window.blur(&mut app);
    assert_eq!(window.focused_id(), None);
    assert_eq!(second_blur.get(), 1);

    // Tab traversal uses the exact same notification path.
    window.focus_next(&mut app);
    assert_eq!(window.focused_id(), Some(first.id));
    assert_eq!(first_focus.get(), 2);
}

#[test]
fn vanished_focused_element_delivers_on_blur_and_surviving_target_receives_on_focus() {
    struct VanishFocusView {
        show_first: bool,
        first: FocusHandle,
        second: FocusHandle,
        first_blur: Rc<Cell<u32>>,
        second_focus: Rc<Cell<u32>>,
    }

    impl Render for VanishFocusView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let fb = Rc::clone(&self.first_blur);
            let sf = Rc::clone(&self.second_focus);
            let mut root = div().w_full().h_full().flex_col();
            if self.show_first {
                root = root.child(
                    div()
                        .id("vanishing")
                        .w(px(100.0))
                        .h(px(40.0))
                        .track_focus(&self.first)
                        .on_blur(move |_, _| fb.set(fb.get() + 1)),
                );
            }
            root.child(
                div()
                    .id("survivor")
                    .w(px(100.0))
                    .h(px(40.0))
                    .track_focus(&self.second)
                    .on_focus(move |_, _| sf.set(sf.get() + 1)),
            )
        }
    }

    let mut app = App::new();
    let first = FocusHandle::new().tab_index(1);
    let second = FocusHandle::new().tab_index(2);
    let first_blur = Rc::new(Cell::new(0));
    let second_focus = Rc::new(Cell::new(0));
    let view = app.new_entity(|_| VanishFocusView {
        show_first: true,
        first: first.clone(),
        second: second.clone(),
        first_blur: Rc::clone(&first_blur),
        second_focus: Rc::clone(&second_focus),
    });

    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(200.0), px(120.0)), 1.0);
    window.draw(&view, &mut app);
    first.focus(&mut window, &mut app);
    assert_eq!(window.focused_id(), Some(first.id));
    assert_eq!(first_blur.get(), 0);
    assert_eq!(second_focus.get(), 0);

    // Remove the focused element and redraw: reconciliation must deliver the removed
    // element's snapshotted `on_blur` AND the surviving tab stop's `on_focus`.
    view.update(&mut app, |v, cx| {
        v.show_first = false;
        cx.notify();
    });
    window.draw(&view, &mut app);
    assert_eq!(window.focused_id(), Some(second.id));
    assert_eq!(
        first_blur.get(),
        1,
        "vanished focused control must still receive on_blur during focus reconciliation"
    );
    assert_eq!(
        second_focus.get(),
        1,
        "surviving focus target must receive on_focus during focus reconciliation"
    );
}

#[test]
fn legacy_event_adapter_normalizes_scaled_pointer_positions() {
    struct ScaledView {
        clicks: Rc<Cell<u32>>,
    }

    impl Render for ScaledView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = Rc::clone(&self.clicks);
            div().w_full().h_full().flex_col().p(px(80.0)).child(
                div()
                    .id("scaled-btn")
                    .w(px(80.0))
                    .h(px(80.0))
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            )
        }
    }

    let mut app = App::new();
    let clicks = Rc::new(Cell::new(0));
    let view = app.new_entity(|_| ScaledView {
        clicks: Rc::clone(&clicks),
    });

    // At scale 1.5, logical (113, 113) sits inside the button at (80..160, 80..160),
    // while legacy Event carries physical (169.5, 169.5).
    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(300.0)), 1.5);
    window.draw(&view, &mut app);

    window.handle_event(
        &gedk_platform::Event::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 169.5,
            y: 169.5,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_event(
        &gedk_platform::Event::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 169.5,
            y: 169.5,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_event(
        &gedk_platform::Event::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 169.5,
            y: 169.5,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(
        clicks.get(),
        1,
        "legacy Event at physical (169.5, 169.5) must normalize by 1.5x to hit logical (113, 113)"
    );
}

#[test]
fn horizontal_overflow_scroll_direction_for_wheel_pan_and_legacy_event() {
    struct HorizontalScrollView;

    impl Render for HorizontalScrollView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w_full().h_full().child(
                div()
                    .id("hscroll")
                    .w(px(120.0))
                    .h(px(120.0))
                    .overflow_scroll()
                    .child(div().w(px(400.0)).h(px(400.0)).flex_shrink_0()),
            )
        }
    }

    let mut app = App::new();
    let view = app.new_entity(|_| HorizontalScrollView);
    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(200.0), px(200.0)), 1.5);
    window.draw(&view, &mut app);

    let key = window
        .hit_test(Point::new(px(60.0), px(60.0)))
        .entries
        .iter()
        .find_map(|e| e.element_key)
        .expect("hscroll element key");
    assert_eq!(window.scroll_offset(key), Point::new(px(0.0), px(0.0)));

    // 1. PlatformEvent::PointerScroll rightward (negative delta_x) increases x offset;
    //    leftward (positive delta_x) decreases it back to 0.
    window.handle_platform_event(
        &PlatformEvent::PointerScroll {
            window_id: WindowId::PRIMARY,
            delta_x: -1.0,
            delta_y: 0.0,
            x: 60.0,
            y: 60.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(window.scroll_offset(key).x, px(24.0));

    window.handle_platform_event(
        &PlatformEvent::PointerScroll {
            window_id: WindowId::PRIMARY,
            delta_x: 1.0,
            delta_y: 0.0,
            x: 60.0,
            y: 60.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(window.scroll_offset(key).x, px(0.0));

    // 2. PlatformEvent::PointerScrollPrecise rightward (-15) increases x offset by 15;
    //    leftward (+15) returns it to 0.
    window.handle_platform_event(
        &PlatformEvent::PointerScrollPrecise {
            window_id: WindowId::PRIMARY,
            delta_x: -15.0,
            delta_y: 0.0,
            x: 60.0,
            y: 60.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(window.scroll_offset(key).x, px(15.0));

    window.handle_platform_event(
        &PlatformEvent::PointerScrollPrecise {
            window_id: WindowId::PRIMARY,
            delta_x: 15.0,
            delta_y: 0.0,
            x: 60.0,
            y: 60.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(window.scroll_offset(key).x, px(0.0));

    // 3. Legacy Event::PointerScroll preserves WHEEL_RIGHT = +factor / WHEEL_LEFT = -factor
    //    and Window::handle_event aligns delta_x & normalizes physical (90, 90) -> logical (60, 60).
    window.handle_event(
        &gedk_platform::Event::PointerScroll {
            window_id: WindowId::PRIMARY,
            delta_x: 1.0,
            delta_y: 0.0,
            x: 90.0,
            y: 90.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(window.scroll_offset(key).x, px(24.0));

    window.handle_event(
        &gedk_platform::Event::PointerScroll {
            window_id: WindowId::PRIMARY,
            delta_x: -1.0,
            delta_y: 0.0,
            x: 90.0,
            y: 90.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(window.scroll_offset(key).x, px(0.0));
}

#[test]
fn per_axis_overflow_mask_preserves_unclipped_axis_for_paint_and_hit_testing() {
    struct AxisClipView {
        clicks: Rc<Cell<usize>>,
    }

    impl Render for AxisClipView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = Rc::clone(&self.clicks);
            div()
                .id("axis-root")
                .size_full()
                .flex_col()
                .child(
                    div()
                        .id("x-hidden-box")
                        .w(px(100.0))
                        .h(px(40.0))
                        .flex_shrink_0()
                        .overflow_x_hidden()
                        .child(
                            div()
                                .id("tall-wide-child")
                                .w(px(180.0))
                                .h(px(90.0))
                                .flex_shrink_0()
                                .bg(rgb(0x336699))
                                .on_click(move |_, _, _| {
                                    clicks.set(clicks.get() + 1);
                                }),
                        ),
                )
                .child(
                    canvas(|bounds, win, _| {
                        win.scene_mut().insert_quad(
                            gedk_platform::Rect::new(
                                bounds.origin.x.0,
                                bounds.origin.y.0,
                                180.0,
                                90.0,
                            ),
                            rgb(0x996633).to_array(),
                            [0.0; 4],
                            gedk_platform::Corners::ZERO,
                            gedk_platform::Edges::ZERO,
                        );
                    })
                    .w(px(100.0))
                    .h(px(40.0))
                    .mt(px(60.0))
                    .flex_shrink_0()
                    .overflow_y_hidden(),
                )
        }
    }

    let clicks = Rc::new(Cell::new(0usize));
    let mut app = App::new();
    let view = app.new_entity(|_| AxisClipView {
        clicks: Rc::clone(&clicks),
    });
    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(240.0)), 1.0);
    window.draw(&view, &mut app);

    // 1. Div with overflow_x_hidden(): clips X to 100px, leaves Y unclipped (viewport 240px >= 90px)!
    let child_quad = window
        .scene()
        .quads()
        .iter()
        .find(|q| q.background == rgb(0x336699).to_array())
        .expect("child quad");
    assert_eq!(child_quad.bounds.height, 90.0);
    assert_eq!(child_quad.content_mask.bounds.width, 100.0);
    assert!(
        child_quad.content_mask.bounds.height >= 90.0,
        "overflow_x_hidden() must not vertically clip a 90px child to 40px, got mask height {}",
        child_quad.content_mask.bounds.height
    );

    // Visible vertical overflow (x=50, y=70) MUST be hit-testable and clickable.
    assert!(
        !window
            .hit_test(Point::new(px(50.0), px(70.0)))
            .entries
            .is_empty(),
        "visible vertical overflow under overflow_x_hidden() must remain hit-testable"
    );
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 50.0,
            y: 70.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: false,
            x: 50.0,
            y: 70.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(clicks.get(), 1);

    // Hidden horizontal overflow (x=140, y=20) MUST NOT be hit-testable.
    assert!(
        window
            .hit_test(Point::new(px(140.0), px(20.0)))
            .entries
            .is_empty(),
        "horizontally clipped overflow under overflow_x_hidden() must not be hit-testable"
    );

    // 2. Canvas with overflow_y_hidden(): clips Y to 40px, leaves X unclipped (viewport 300px >= 180px)!
    let canvas_quad = window
        .scene()
        .quads()
        .iter()
        .find(|q| q.background == rgb(0x996633).to_array())
        .expect("canvas quad");
    assert_eq!(canvas_quad.content_mask.bounds.height, 40.0);
    assert!(
        canvas_quad.content_mask.bounds.width >= 180.0,
        "overflow_y_hidden() on Canvas must not horizontally clip width, got mask width {}",
        canvas_quad.content_mask.bounds.width
    );
}
