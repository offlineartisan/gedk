//! showcase exercising all four layers of `gedk-platform` + `gedk`:
//! 1. Platform layer: displays, appearance, clipboard, cursor shapes, window controls, system fonts.
//! 2. 2D Scene GPU renderer: rounded/bordered quads, drop shadows, clip masks, solid & wavy
//!    underlines, monochrome atlas sprites, polychrome RGBA images, and shaped text.
//! 3. Retained Entity/View model & Taffy flexbox + CSS grid layout with `Styled`/`div()`.
//! 4. Focus hierarchy, hitboxes, capture/bubble mouse/drag/scroll, keybindings/actions,
//!    interactive hover/active/focus styles, and AccessKit accessibility sync.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use gedk::prelude::*;
use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    AccessibilityMode, AccessibilityRole, Appearance, Backend, ImageId, PlatformApp,
    PlatformConfig, PlatformEvent, SpriteId, WindowId,
};
use gedk::renderer::Renderer2D;

actions!(
    showcase,
    [Increment, Decrement, ToggleTheme, CopyStatus, Reset]
);

struct CounterChanged(i32);

struct CounterModel {
    value: i32,
}

impl EventEmitter<CounterChanged> for CounterModel {}

struct StatusBadge {
    label: String,
    accent: Rgba,
}

impl RenderOnce for StatusBadge {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .bg(self.accent.opacity(0.22))
            .border_1()
            .border_color(self.accent)
            .text_size(px(12.0))
            .text_color(white())
            .child(self.label)
    }
}

struct ShowcaseView {
    counter: Entity<CounterModel>,
    notes: Entity<TextInputState>,
    step_idx: usize,
    pulse_enabled: bool,
    reset_dialog_open: bool,
    dark_mode: bool,
    last_event: String,
    display_summary: String,
    clipboard_note: String,
    focus_root: FocusHandle,
    focus_inc: FocusHandle,
    focus_dec: FocusHandle,
    focus_select: FocusHandle,
    focus_menu: FocusHandle,
    focus_reset: FocusHandle,
    icon_star: Option<SpriteId>,
    preview_img: Option<ImageId>,
    _subs: Vec<Subscription>,
}

const STEP_OPTIONS: &[(&str, &str, i32)] = &[
    ("1", "Step ×1", 1),
    ("2", "Step ×2", 2),
    ("5", "Step ×5", 5),
];

impl ShowcaseView {
    fn step_delta(&self) -> i32 {
        STEP_OPTIONS.get(self.step_idx).map_or(1, |(_, _, d)| *d)
    }

    fn new(
        cx: &mut Context<Self>,
        dark_mode: bool,
        display_summary: String,
        icon_star: Option<SpriteId>,
        preview_img: Option<ImageId>,
    ) -> Self {
        let counter = cx.new_entity(|_| CounterModel { value: 1 });
        let notes = cx.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .a11y_label("Scratchpad notes")
                .placeholder("Type wrapped notes…")
                .with_text("Multi-line text_area with word wrap, selection, and undo.")
                .tab_index(6)
        });
        let obs = cx.observe(&counter, |this: &mut Self, c, cx| {
            let v = c.read(cx.app()).value;
            this.last_event = format!("Observed counter = {v}");
            cx.notify();
        });
        let sub = cx.subscribe(&counter, |this: &mut Self, _, ev: &CounterChanged, cx| {
            this.last_event = format!("Emitted CounterChanged({})", ev.0);
            cx.notify();
        });
        Self {
            counter,
            notes,
            step_idx: 0,
            pulse_enabled: false,
            reset_dialog_open: false,
            dark_mode,
            last_event: "Ready (press +, -, Ctrl+T, Ctrl+K Ctrl+R)".to_string(),
            display_summary,
            clipboard_note: String::new(),
            focus_root: cx.focus_handle().tab_stop(false),
            focus_inc: cx.focus_handle().tab_index(1),
            focus_dec: cx.focus_handle().tab_index(2),
            focus_select: cx.focus_handle().tab_index(3),
            focus_menu: cx.focus_handle().tab_index(4),
            focus_reset: cx.focus_handle().tab_index(5),
            icon_star,
            preview_img,
            _subs: vec![obs, sub],
        }
    }
}

struct CounterButton {
    id: &'static str,
    label: &'static str,
    accessible_name: &'static str,
    fills: [u32; 3],
}

const INCREMENT_BUTTON: CounterButton = CounterButton {
    id: "btn-inc",
    label: "Increment",
    accessible_name: "Increment Counter",
    fills: [0x2453A5, 0x2E64BC, 0x1A4085],
};

const DECREMENT_BUTTON: CounterButton = CounterButton {
    id: "btn-dec",
    label: "Decrement",
    accessible_name: "Decrement Counter",
    fills: [0x4A5568, 0x5F6B80, 0x2D3748],
};

impl CounterButton {
    fn render(
        &self,
        focus: &FocusHandle,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Div {
        let [normal, hover, active] = self.fills.map(rgb);
        div()
            .id(self.id)
            .flex()
            .items_center()
            .justify_center()
            .px(px(14.0))
            .py(px(8.0))
            .rounded_md()
            .bg(normal)
            .text_color(COUNTER_TEXT)
            .cursor_pointer()
            .track_focus(focus)
            .key_context(self.id)
            .hover(|s| s.bg(hover))
            .active(|s| s.bg(active))
            .focus(|s| s.border_2().border_color(white()))
            .on_click(on_click)
            .a11y_role(AccessibilityRole::Button)
            .a11y_name(self.accessible_name)
            .child(self.label)
    }
}

const COUNTER_TEXT: Rgba = Rgba::new(1.0, 1.0, 1.0, 1.0);

fn bind_showcase_keys(app: &mut App) {
    app.bind_keys([
        KeyBinding::new("enter", Increment, Some(INCREMENT_BUTTON.id)),
        KeyBinding::new("space", Increment, Some(INCREMENT_BUTTON.id)),
        KeyBinding::new("enter", Decrement, Some(DECREMENT_BUTTON.id)),
        KeyBinding::new("space", Decrement, Some(DECREMENT_BUTTON.id)),
        KeyBinding::new("ctrl-up", Increment, Some("Showcase")),
        KeyBinding::new("ctrl-down", Decrement, Some("Showcase")),
        KeyBinding::new("ctrl-t", ToggleTheme, Some("Showcase")),
        KeyBinding::new("ctrl-c", CopyStatus, Some("Showcase")),
        KeyBinding::new("ctrl-k ctrl-r", Reset, Some("Showcase")),
    ]);
}

impl Render for ShowcaseView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = if self.dark_mode {
            rgb(0x13161F)
        } else {
            rgb(0xF1F4F9)
        };
        let surface = if self.dark_mode {
            rgb(0x1E2331)
        } else {
            rgb(0xFFFFFF)
        };
        let border = if self.dark_mode {
            rgb(0x31394F)
        } else {
            rgb(0xCFD6E4)
        };
        let fg = if self.dark_mode {
            rgb(0xE8EEF9)
        } else {
            rgb(0x1A202C)
        };
        let accent = rgb(0x4F8EF7);
        let warn = rgb(0xF56565);
        let success = rgb(0x38B2AC);
        let count = self.counter.read(cx.app()).value;

        let inc_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            let delta = this.step_delta();
            let counter = this.counter.clone();
            counter.update(cx, |c, cx| {
                c.value += delta;
                let v = c.value;
                cx.notify();
                cx.emit(CounterChanged(v));
            });
        });

        let dec_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            let delta = this.step_delta();
            let counter = this.counter.clone();
            counter.update(cx, |c, cx| {
                c.value -= delta;
                let v = c.value;
                cx.notify();
                cx.emit(CounterChanged(v));
            });
        });

        let on_inc = cx.listener(|this: &mut Self, _: &Increment, _win, cx| {
            let delta = this.step_delta();
            let counter = this.counter.clone();
            counter.update(cx, |c, cx| {
                c.value += delta;
                let v = c.value;
                cx.notify();
                cx.emit(CounterChanged(v));
            });
        });

        let on_dec = cx.listener(|this: &mut Self, _: &Decrement, _win, cx| {
            let delta = this.step_delta();
            let counter = this.counter.clone();
            counter.update(cx, |c, cx| {
                c.value -= delta;
                let v = c.value;
                cx.notify();
                cx.emit(CounterChanged(v));
            });
        });

        let on_theme = cx.listener(|this: &mut Self, _: &ToggleTheme, _win, cx| {
            this.dark_mode = !this.dark_mode;
            this.last_event = format!("Theme -> {}", if this.dark_mode { "Dark" } else { "Light" });
            cx.notify();
        });

        let on_reset = cx.listener(|this: &mut Self, _: &Reset, _win, cx| {
            let counter = this.counter.clone();
            counter.update(cx, |c, cx| {
                c.value = 0;
                cx.notify();
                cx.emit(CounterChanged(0));
            });
        });

        let ent_step = cx.entity();
        let ent_theme = cx.entity();
        let ent_pulse = cx.entity();
        let ent_open_reset = cx.entity();
        let ent_ctx_inc = cx.entity();
        let ent_ctx_theme = cx.entity();
        let ent_ctx_reset = cx.entity();
        let ent_cancel = cx.entity();
        let ent_confirm = cx.entity();
        let ent_close = cx.entity();

        let reset_btn_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            this.reset_dialog_open = true;
            cx.notify();
        });

        let mut step_select = select("step-select", Some(self.step_idx))
            .label("Counter step")
            .width(px(140.0))
            .track_focus(&self.focus_select)
            .on_change(move |idx, _w, app| {
                ent_step.update(app, |this, cx| {
                    this.step_idx = idx;
                    this.last_event = format!("Step set to ×{}", this.step_delta());
                    cx.notify();
                });
            });
        for (val, label, _) in STEP_OPTIONS {
            step_select = step_select.option(SelectOption::new(*val, *label));
        }

        let menu_items = vec![
            MenuItem::action("Toggle Theme", move |_w, app| {
                ent_theme.update(app, |this, cx| {
                    this.dark_mode = !this.dark_mode;
                    this.last_event =
                        format!("Theme -> {}", if this.dark_mode { "Dark" } else { "Light" });
                    cx.notify();
                });
            })
            .shortcut("Ctrl+T"),
            MenuItem::checkbox("Activity Pulse", self.pulse_enabled, move |on, _w, app| {
                ent_pulse.update(app, |this, cx| {
                    this.pulse_enabled = on;
                    cx.notify();
                });
            }),
            MenuItem::separator(),
            MenuItem::action("Reset Counter…", move |_w, app| {
                ent_open_reset.update(app, |this, cx| {
                    this.reset_dialog_open = true;
                    cx.notify();
                });
            })
            .shortcut("Ctrl+K Ctrl+R"),
        ];

        let ctx_items = vec![
            MenuItem::action("Increment Counter", move |_w, app| {
                ent_ctx_inc.update(app, |this, cx| {
                    let delta = this.step_delta();
                    let counter = this.counter.clone();
                    counter.update(cx, |c, cx| {
                        c.value += delta;
                        let v = c.value;
                        cx.notify();
                        cx.emit(CounterChanged(v));
                    });
                });
            }),
            MenuItem::action("Toggle Theme", move |_w, app| {
                ent_ctx_theme.update(app, |this, cx| {
                    this.dark_mode = !this.dark_mode;
                    cx.notify();
                });
            }),
            MenuItem::separator(),
            MenuItem::action("Reset Counter…", move |_w, app| {
                ent_ctx_reset.update(app, |this, cx| {
                    this.reset_dialog_open = true;
                    cx.notify();
                });
            }),
        ];

        div()
            .id("showcase-root")
            .flex()
            .flex_col()
            .size_full()
            .p(px(20.0))
            .gap(px(16.0))
            .bg(bg)
            .text_color(fg)
            .key_context("Showcase")
            .track_focus(&self.focus_root)
            .on_action::<Increment>(on_inc)
            .on_action::<Decrement>(on_dec)
            .on_action::<ToggleTheme>(on_theme)
            .on_action::<Reset>(on_reset)
            // Header bar (Flex row)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .p(px(14.0))
                    .rounded_lg()
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .shadow_md()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .when_some(self.icon_star, |d, sp| {
                                d.child(icon(sp).size(px(20.0)).color(accent))
                            })
                            .child(
                                div()
                                    .text_size(px(18.0))
                                    .child(TextElement::new("gedk Showcase").accessible()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(Component::new(StatusBadge {
                                label: format!("Count: {count}"),
                                accent,
                            }))
                            .child(Component::new(StatusBadge {
                                label: if self.dark_mode {
                                    "Dark".to_string()
                                } else {
                                    "Light".to_string()
                                },
                                accent: success,
                            })),
                    ),
            )
            // Main 3-column CSS Grid dashboard
            .child(
                div()
                    .grid()
                    .grid_cols(3)
                    .gap(px(14.0))
                    .flex_1()
                    // Card 1: Interactive controls & Focus/Hover/Active styles
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .p(px(16.0))
                            .rounded_lg()
                            .bg(surface)
                            .border_1()
                            .border_color(border)
                            .shadow_md()
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .underline()
                                    .child("Interactive Controls"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(10.0))
                                    .child(
                                        INCREMENT_BUTTON
                                            .render(&self.focus_inc, inc_click)
                                            .tooltip("Increase counter (Ctrl+Up)"),
                                    )
                                    .child(
                                        DECREMENT_BUTTON
                                            .render(&self.focus_dec, dec_click)
                                            .tooltip("Decrease counter (Ctrl+Down)"),
                                    ),
                            )
                            .child(
                                progress_indicator("counter-progress")
                                    .label("Counter progress")
                                    .range(0.0..=10.0)
                                    .value(count.clamp(0, 10) as f64)
                                    .width(px(220.0)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(step_select)
                                    .child(
                                        menu_button("showcase-actions", "Actions")
                                            .secondary()
                                            .track_focus(&self.focus_menu)
                                            .items(menu_items),
                                    ),
                            )
                            .child(
                                button("reset-dialog-btn", "Reset…")
                                    .ghost()
                                    .track_focus(&self.focus_reset)
                                    .on_click(reset_btn_click)
                                    .tooltip("Open modal confirmation dialog"),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .underline_wavy(warn)
                                    .child("Wavy diagnostic underline"),
                            )
                            .child(div().text_size(px(12.0)).child(self.last_event.clone())),
                    )
                    // Card 2: Clipped overflow, Polychrome RGBA image & Multi-line TextArea
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(16.0))
                            .rounded_lg()
                            .bg(surface)
                            .border_1()
                            .border_color(border)
                            .shadow_md()
                            .child(div().text_size(px(15.0)).child("Sprite & Multi-line Notes"))
                            .child(
                                div()
                                    .id("clip-box")
                                    .flex()
                                    .flex_col()
                                    .h(px(100.0))
                                    .p(px(8.0))
                                    .rounded_md()
                                    .bg(bg)
                                    .border_1()
                                    .border_color(accent)
                                    .overflow_hidden()
                                    .when_some(self.preview_img, |d, image_id| {
                                        d.child(img(image_id).w(px(180.0)).h(px(80.0)).rounded_md())
                                    }),
                            )
                            .child(text_area(&self.notes).rows(3).w_full()),
                    )
                    // Card 3: Platform telemetry summary & context menu
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .p(px(16.0))
                            .rounded_lg()
                            .bg(surface)
                            .border_1()
                            .border_color(border)
                            .shadow_md()
                            .child(div().text_size(px(15.0)).child("Platform & Accessibility"))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .child(self.display_summary.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .child("Right-click this card for a context menu."),
                            )
                            .when(self.pulse_enabled, |d| {
                                d.child(
                                    progress_indicator("telemetry-pulse")
                                        .label("Telemetry pulse")
                                        .indeterminate()
                                        .width(px(180.0)),
                                )
                            })
                            .when(!self.clipboard_note.is_empty(), |d| {
                                d.child(
                                    div().text_size(px(12.0)).child(self.clipboard_note.clone()),
                                )
                            })
                            .context_menu("showcase-card-ctx", move |_w, _app| ctx_items.clone()),
                    ),
            )
            .child(
                dialog("showcase-reset-dialog", self.reset_dialog_open)
                    .title("Reset counter?")
                    .description("Sets the showcase counter back to 0.")
                    .content(div().child("Confirm resetting the counter to zero?"))
                    .action(
                        button("showcase-cancel-reset", "Cancel")
                            .secondary()
                            .on_click(move |_ev, _w, app| {
                                ent_cancel.update(app, |this, cx| {
                                    this.reset_dialog_open = false;
                                    cx.notify();
                                });
                            }),
                    )
                    .action(
                        button("showcase-confirm-reset", "Reset")
                            .primary()
                            .on_click(move |_ev, _w, app| {
                                ent_confirm.update(app, |this, cx| {
                                    this.reset_dialog_open = false;
                                    let counter = this.counter.clone();
                                    counter.update(cx, |c, cx| {
                                        c.value = 0;
                                        cx.notify();
                                        cx.emit(CounterChanged(0));
                                    });
                                    cx.notify();
                                });
                            }),
                    )
                    .on_close(move |_w, app| {
                        ent_close.update(app, |this, cx| {
                            this.reset_dialog_open = false;
                            cx.notify();
                        });
                    }),
            )
    }
}

fn make_star_icon_alpha(size: u32) -> Vec<u8> {
    let mut out = vec![0u8; (size * size) as usize];
    let c = (size as f32 - 1.0) * 0.5;
    let r = size as f32 * 0.42;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let d = (dx * dx + dy * dy).sqrt();
            if d <= r {
                out[(y * size + x) as usize] = 255;
            }
        }
    }
    out
}

fn make_gradient_rgba(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255) / width.max(1)) as u8;
            let g = ((y * 255) / height.max(1)) as u8;
            let b = 210u8;
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    out
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("showcase failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut backend = Backend::Auto;
    let mut accessibility = AccessibilityMode::Auto;
    let mut smoke_frames: Option<u32> = None;
    let mut dump_frame: Option<PathBuf> = None;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--backend" => {
                let v = args.next().ok_or("missing --backend value")?;
                backend = match v.as_str() {
                    "auto" => Backend::Auto,
                    "wayland" => Backend::Wayland,
                    "x11" => Backend::X11,
                    "freebsd" | "framebuffer" | "fb" => Backend::FreeBsd,
                    "macos" => Backend::MacOS,
                    "windows" => Backend::Windows,
                    "headless" => Backend::Headless,
                    other => return Err(format!("unknown backend: {other}").into()),
                };
            }
            "--accessibility" => {
                let v = args.next().ok_or("missing --accessibility value")?;
                accessibility = match v.as_str() {
                    "auto" => AccessibilityMode::Auto,
                    "always" => AccessibilityMode::Always,
                    "disabled" => AccessibilityMode::Disabled,
                    other => return Err(format!("unknown accessibility mode: {other}").into()),
                };
            }
            "--smoke-frames" => {
                let v = args.next().ok_or("missing --smoke-frames value")?;
                smoke_frames = Some(v.parse()?);
            }
            "--dump-frame" => {
                let v = args.next().ok_or("missing --dump-frame value")?;
                dump_frame = Some(PathBuf::from(v));
            }
            other => return Err(format!("unknown arg: {other}").into()),
        }
    }

    let mut platform = PlatformApp::new(PlatformConfig {
        backend,
        accessibility_mode: accessibility,
        title: "gedk Showcase".to_string(),
        width: 960,
        height: 600,
        resizable: true,
        ..Default::default()
    })?;
    let _ = platform.set_window_min_size(WindowId::PRIMARY, 480, 320);

    let displays = platform.displays()?;
    let display_summary = format!(
        "Displays: {} | Backend: {:?}",
        displays.len(),
        platform.active_backend()
    );
    let dark_mode = platform.appearance()? != Appearance::Light;

    let mut text_engine = platform.text_engine();
    let default_font = find_noto_font(NotoFont::Latin)
        .ok()
        .flatten()
        .and_then(|path| text_engine.load_font_file(path).ok())
        .or_else(|| {
            text_engine
                .system_font_path("sans-serif", 400, 100, false)
                .ok()
                .flatten()
                .and_then(|path| text_engine.load_font_file(path).ok())
        })
        .or_else(|| {
            #[cfg(feature = "bundled-fonts")]
            {
                gedk::bundled_fonts::load_into_engine(&mut text_engine)
                    .ok()
                    .map(|ids| ids.sans)
            }
            #[cfg(not(feature = "bundled-fonts"))]
            {
                None
            }
        });

    let mut renderer = if platform.active_backend() != Backend::Headless {
        Some(Renderer2D::new(&platform)?)
    } else {
        None
    };

    let icon_star = if let Some(r) = renderer.as_mut() {
        Some(r.register_monochrome_sprite(24, 24, &make_star_icon_alpha(24))?)
    } else {
        None
    };
    let preview_img = if let Some(r) = renderer.as_mut() {
        Some(r.register_rgba_image(180, 80, &make_gradient_rgba(180, 80))?)
    } else {
        None
    };

    let mut app = App::new();
    app.attach_text_engine(text_engine, default_font);
    bind_showcase_keys(&mut app);

    let root_view = app
        .new_entity(|cx| ShowcaseView::new(cx, dark_mode, display_summary, icon_star, preview_img));

    let metrics = platform.window_metrics(WindowId::PRIMARY)?;
    let mut ui_window = Window::new(
        WindowId::PRIMARY,
        Size::new(
            px(metrics.logical_size.0 as f32),
            px(metrics.logical_size.1 as f32),
        ),
        metrics.scale_factor,
    );

    let max_frames = smoke_frames.unwrap_or(u32::MAX);
    let mut frame_idx = 0u32;
    let mut running = true;

    while running && frame_idx < max_frames {
        let frame_start = Instant::now();
        for ev in platform.poll_platform_events()? {
            if matches!(
                ev,
                PlatformEvent::WindowCloseRequested {
                    window_id: WindowId::PRIMARY
                }
            ) {
                running = false;
            }
            ui_window.handle_platform_event(&ev, &mut app);
        }

        let did_redraw = ui_window.draw_if_needed(&root_view, &mut app);
        if did_redraw {
            let _ = ui_window.sync_platform_state(&platform);
            ui_window.sync_accessibility(&mut platform)?;
        }

        if let Some(r) = renderer.as_mut() {
            let should_dump = dump_frame.is_some() && frame_idx + 1 == max_frames;
            if should_dump {
                let pixels =
                    ui_window.render_and_readback(r, &mut platform, [0.07, 0.08, 0.12, 1.0])?;
                let phys = platform.physical_size(WindowId::PRIMARY)?;
                if let Some(path) = &dump_frame {
                    Renderer2D::save_rgba_png(path, phys.0, phys.1, &pixels)?;
                }
            } else if did_redraw || smoke_frames.is_some() {
                ui_window.render_to_renderer(r, &mut platform, [0.07, 0.08, 0.12, 1.0])?;
            }
        }
        frame_idx += 1;

        if running && smoke_frames.is_none() {
            let min_cadence = if did_redraw {
                Duration::from_millis(4)
            } else {
                Duration::from_millis(8)
            };
            let elapsed = frame_start.elapsed();
            if elapsed < min_cadence {
                std::thread::sleep(min_cadence - elapsed);
            }
        }
    }

    Ok(())
}

#[cfg(all(test, feature = "accessibility"))]
mod accessibility_audit {
    use super::*;
    use gedk_platform::{
        AccessibilityActionKind, AccessibilityElementId, KeyLocation, Modifiers, accesskit,
        key_name_to_keycode,
    };

    fn send_key(window: &mut Window, app: &mut App, key: &str, modifiers: Modifiers) {
        for pressed in [true, false] {
            window.handle_platform_event(
                &PlatformEvent::Key {
                    window_id: WindowId::PRIMARY,
                    keycode: key_name_to_keycode(key).unwrap(),
                    physical_keycode: 0,
                    unicode: None,
                    location: KeyLocation::Unspecified,
                    pressed,
                    echo: false,
                    modifiers,
                },
                app,
            );
        }
    }

    fn contrast_ratio(first: Rgba, second: Rgba) -> f64 {
        fn luminance(color: Rgba) -> f64 {
            let linear = |channel: f32| {
                let channel = f64::from(channel);
                if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        }

        let first = luminance(first);
        let second = luminance(second);
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    #[test]
    fn wcag_22_counter_button_text_contrast() {
        for button in [INCREMENT_BUTTON, DECREMENT_BUTTON] {
            for (state, fill) in ["normal", "hover", "active"].into_iter().zip(button.fills) {
                let ratio = contrast_ratio(COUNTER_TEXT, rgb(fill));
                assert!(
                    ratio >= 4.5,
                    "WCAG 2.2 SC 1.4.3: {} {state} text contrast is {ratio:.2}:1, expected at least 4.5:1",
                    button.label
                );
            }
        }
    }

    #[test]
    fn wcag_22_counter_keyboard_focus_and_semantics() {
        let mut platform = PlatformApp::new(PlatformConfig {
            backend: Backend::Headless,
            accessibility_mode: AccessibilityMode::Always,
            ..Default::default()
        })
        .unwrap();
        let mut app = App::new();
        bind_showcase_keys(&mut app);
        let root = app.new_entity(|cx| ShowcaseView::new(cx, true, String::new(), None, None));
        let mut window = Window::new(WindowId::PRIMARY, size(px(960.0), px(600.0)), 1.0);
        window.draw(&root, &mut app);

        send_key(&mut window, &mut app, "tab", Modifiers::empty());
        for (button, keyboard_count, accessible_count, key) in [
            (INCREMENT_BUTTON, 2, 3, "enter"),
            (DECREMENT_BUTTON, 2, 1, "space"),
        ] {
            window.draw(&root, &mut app);
            window.sync_accessibility(&mut platform).unwrap();
            let id = platform
                .accessibility_tree(WindowId::PRIMARY)
                .inspect_consumer_tree(|tree| {
                    let focused = tree.state().focus().expect("expected an accessible focus target");
                    assert_eq!(
                        focused.data().label(),
                        Some(button.accessible_name),
                        "WCAG 2.2 SC 2.4.3 and 4.1.2: keyboard focus should reach the named button in order"
                    );
                    assert!(
                        button.accessible_name.to_lowercase().contains(&button.label.to_lowercase()),
                        "WCAG 2.2 SC 2.5.3: accessible name should include the visible label"
                    );
                    assert_eq!(focused.role(), accesskit::Role::Button);
                    assert!(focused.data().supports_action(accesskit::Action::Click));
                    focused.locate().0.0
                })
                .unwrap();

            let fill = rgb(button.fills[0]);
            let indicator = window
                .scene()
                .quads()
                .iter()
                .find(|quad| {
                    quad.background == fill.to_array()
                        && quad
                            .border_widths
                            .to_array()
                            .iter()
                            .all(|&width| width > 0.0)
                })
                .expect("WCAG 2.2 SC 2.4.7: focused button should paint a border");
            let color = Rgba::from(indicator.border_color);
            assert_eq!(
                color.a, 1.0,
                "focus border must be opaque for the contrast check"
            );
            for fill in button.fills {
                let ratio = contrast_ratio(color, rgb(fill));
                assert!(
                    ratio >= 3.0,
                    "WCAG 2.2 SC 1.4.11: {} focus border against button fill is {ratio:.2}:1, expected at least 3:1",
                    button.label
                );
            }

            send_key(&mut window, &mut app, key, Modifiers::empty());
            let counter = &root.read(&app).counter;
            assert_eq!(
                counter.read(&app).value,
                keyboard_count,
                "WCAG 2.2 SC 2.1.1: {key} should activate {}",
                button.label
            );
            window.handle_platform_event(
                &PlatformEvent::AccessibilityAction {
                    window_id: WindowId::PRIMARY,
                    target: AccessibilityElementId(id),
                    action: AccessibilityActionKind::Click,
                    data: None,
                },
                &mut app,
            );
            let counter = &root.read(&app).counter;
            assert_eq!(
                counter.read(&app).value,
                accessible_count,
                "WCAG 2.2 SC 4.1.2: accessibility activation should update the counter"
            );
            send_key(&mut window, &mut app, "tab", Modifiers::empty());
        }
        send_key(&mut window, &mut app, "tab", Modifiers::SHIFT);
        assert!(root.read(&app).focus_dec.is_focused(&window));
    }
}
