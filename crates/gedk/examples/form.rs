//! Accessible form, everyday controls, BiDi text editing, theme tokens, and live platform
//! services example.
//!
//! Demonstrates:
//! - Configurable `WindowOptions::app_id` and RGBA8 window `icon`
//! - System-following `Theme` tokens (light, dark, and high-contrast) from [`ThemeFamily::Default`]
//! - Built-in accessible controls (`button`, `checkbox`, `switch`, `slider`, `radio_group`, `tabs`,
//!   `text_input`, `text_area`, `.tooltip()`, `select`, `menu_button`, `.context_menu()`, `dialog`,
//!   and determinate/indeterminate `progress_indicator`)
//! - Multi-line `text_area` with wrapping, vertical `ScrollHandle`, BiDi shaping, IME, undo/redo,
//!   and `Ctrl+Enter` submission
//! - Reaching live `PlatformServices` both during startup and from click handlers
//!
//! ```sh
//! cargo run -p gedk --example form
//! ```

use gedk::prelude::*;
use gedk_platform::{FileDialogMode, FileDialogOptions};

struct AboutWindow;

impl Render for AboutWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = window.theme(cx.app());
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(20.0))
            .bg(theme.background)
            .text_color(theme.text)
            .child(div().text_size(px(18.0)).child("About gedk"))
            .child(
                "This secondary top-level window was opened directly from gedk::run() via cx.open_window(). Text wraps automatically when the window is narrower than a paragraph.",
            )
            .child(
                button("close-about", "Close Window")
                    .secondary()
                    .on_click(|_, win, app| app.close_window(win.window_id())),
            )
    }
}

const CATEGORIES: &[(&str, &str)] = &[
    ("general", "General"),
    ("bug", "Bug Report"),
    ("feature", "Feature Request"),
    ("archived", "Archived (Unavailable)"),
];

struct FormApp {
    tab: usize,
    name: Entity<TextInputState>,
    notes: Entity<TextInputState>,
    notes_scroll: ScrollHandle,
    wrap_notes: bool,
    category: Option<usize>,
    priority_high: bool,
    reset_dialog_open: bool,
    syncing: bool,
    status: String,
    keep_screen_on: bool,
    notify_sound: bool,
    volume: f64,
    quality: usize,
    tabs_focus: FocusHandle,
    category_focus: FocusHandle,
    copy_focus: FocusHandle,
    open_focus: FocusHandle,
    actions_focus: FocusHandle,
    reset_focus: FocusHandle,
    about_focus: FocusHandle,
    keep_on_focus: FocusHandle,
    sound_focus: FocusHandle,
    sync_focus: FocusHandle,
    slider_focus: FocusHandle,
    radio_focus: [FocusHandle; 2],
}

impl FormApp {
    fn copy_summary(&mut self, cx: &mut Context<Self>) {
        let cat = self
            .category
            .and_then(|idx| CATEGORIES.get(idx))
            .map(|(_, label)| *label)
            .unwrap_or("Uncategorized");
        let summary = format!(
            "[{}] {} — {}",
            cat,
            self.name.read(cx.app()).text(),
            self.notes.read(cx.app()).text()
        );
        cx.set_clipboard(&summary);
        self.status = format!("Copied: {}", cx.clipboard());
        cx.notify();
    }

    fn reset_form(&mut self, cx: &mut Context<Self>) {
        self.name.update(cx, |s, _| s.clear());
        self.notes.update(cx, |s, _| s.clear());
        self.category = Some(0);
        self.priority_high = false;
        self.reset_dialog_open = false;
        self.status = "Form fields reset".into();
        cx.notify();
    }
}

impl Render for FormApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = window.theme(cx.app());
        let prefs = window.accessibility_preferences();
        let appearance = window.appearance();

        let on_tab = cx.value_listener(|this: &mut Self, idx: usize, _, cx| {
            this.tab = idx;
            cx.notify();
        });

        let copy_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            this.copy_summary(cx);
        });

        let open_click = cx.listener(|this: &mut Self, _: &ClickEvent, window, cx| {
            let ent = cx.entity();
            let opts = FileDialogOptions {
                title: "Choose an attachment".into(),
                mode: FileDialogMode::OpenFile,
                ..Default::default()
            };
            match window.show_file_dialog(
                &opts,
                move |res, _w, app| {
                    ent.update(app, |view, cx| {
                        if res.confirmed {
                            view.status = format!("Selected: {:?}", res.paths);
                        } else {
                            view.status = "File dialog cancelled".into();
                        }
                        cx.notify();
                    });
                },
                cx.app(),
            ) {
                Ok(_) => this.status = "Waiting for file dialog…".into(),
                Err(err) => this.status = format!("File dialog unavailable: {err}"),
            }
            cx.notify();
        });

        let reset_open_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            this.reset_dialog_open = true;
            cx.notify();
        });

        let about_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            let opts = ChildWindowOptions {
                title: "About gedk".into(),
                width: 380,
                height: 220,
                ..Default::default()
            };
            cx.open_window(opts, |_w, app| app.new_entity(|_| AboutWindow));
            this.status = "Opened secondary About window".into();
            cx.notify();
        });

        let keep_on_change = cx.value_listener(|this: &mut Self, enabled: bool, _win, cx| {
            this.keep_screen_on = enabled;
            cx.set_keep_screen_on(enabled);
            this.status = format!("Keep screen on: {enabled}");
            cx.notify();
        });

        let sound_change = cx.value_listener(|this: &mut Self, on: bool, _win, cx| {
            this.notify_sound = on;
            this.status = format!("Notification sound: {on}");
            cx.notify();
        });

        let sync_change = cx.value_listener(|this: &mut Self, on: bool, _win, cx| {
            this.syncing = on;
            this.status = if on {
                "Background sync running…".into()
            } else {
                "Background sync idle".into()
            };
            cx.notify();
        });

        let volume_change = cx.value_listener(|this: &mut Self, v: f64, _win, cx| {
            this.volume = v;
            this.status = format!("Volume: {:.0}%", v);
            cx.notify();
        });

        let select_std = cx.handler(|this: &mut Self, _win, cx| {
            this.quality = 0;
            this.status = "Quality: Standard".into();
            cx.notify();
        });
        let select_hi = cx.handler(|this: &mut Self, _win, cx| {
            this.quality = 1;
            this.status = "Quality: Lossless".into();
            cx.notify();
        });

        let ent_cat = cx.entity();
        let on_category = move |idx: usize, _win: &mut Window, app: &mut App| {
            ent_cat.update(app, |this, cx| {
                this.category = Some(idx);
                let label = CATEGORIES.get(idx).map(|(_, l)| *l).unwrap_or("Unknown");
                this.status = format!("Category: {label}");
                cx.notify();
            });
        };

        let ent_copy = cx.entity();
        let ent_wrap = cx.entity();
        let ent_pnorm = cx.entity();
        let ent_phigh = cx.entity();
        let ent_tbug = cx.entity();
        let ent_tfeat = cx.entity();
        let ent_reset_menu = cx.entity();

        let actions_items = vec![
            MenuItem::action("Copy Summary", move |_w, app| {
                ent_copy.update(app, |this, cx| this.copy_summary(cx));
            })
            .shortcut("Ctrl+Shift+C"),
            MenuItem::checkbox("Word Wrap", self.wrap_notes, move |checked, _w, app| {
                ent_wrap.update(app, |this, cx| {
                    this.wrap_notes = checked;
                    this.status = format!("Word wrap: {checked}");
                    cx.notify();
                });
            }),
            MenuItem::separator(),
            MenuItem::radio("Priority: Normal", !self.priority_high, move |_w, app| {
                ent_pnorm.update(app, |this, cx| {
                    this.priority_high = false;
                    this.status = "Priority: Normal".into();
                    cx.notify();
                });
            }),
            MenuItem::radio("Priority: High", self.priority_high, move |_w, app| {
                ent_phigh.update(app, |this, cx| {
                    this.priority_high = true;
                    this.status = "Priority: High".into();
                    cx.notify();
                });
            }),
            MenuItem::separator(),
            MenuItem::submenu(
                "Insert Template",
                [
                    MenuItem::action("Bug Report", move |_w, app| {
                        ent_tbug.update(app, |this, cx| {
                            this.notes.update(cx, |s, _| {
                                s.set_text("Steps to reproduce:\n1. \n\nExpected:\n\nActual:\n");
                            });
                            this.category = Some(1);
                            this.status = "Inserted bug report template".into();
                            cx.notify();
                        });
                    }),
                    MenuItem::action("Feature Request", move |_w, app| {
                        ent_tfeat.update(app, |this, cx| {
                            this.notes.update(cx, |s, _| {
                                s.set_text("Problem statement:\n\nProposed solution:\n");
                            });
                            this.category = Some(2);
                            this.status = "Inserted feature template".into();
                            cx.notify();
                        });
                    }),
                ],
            ),
            MenuItem::action("Archive Entry", |_w, _app| {}).disabled(true),
            MenuItem::separator(),
            MenuItem::action("Reset Form…", move |_w, app| {
                ent_reset_menu.update(app, |this, cx| {
                    this.reset_dialog_open = true;
                    cx.notify();
                });
            }),
        ];

        let ent_ctx_copy = cx.entity();
        let ent_ctx_wrap = cx.entity();
        let ent_ctx_reset = cx.entity();
        let wrap_now = self.wrap_notes;
        let context_items = vec![
            MenuItem::action("Copy Summary", move |_w, app| {
                ent_ctx_copy.update(app, |this, cx| this.copy_summary(cx));
            }),
            MenuItem::checkbox("Word Wrap", wrap_now, move |checked, _w, app| {
                ent_ctx_wrap.update(app, |this, cx| {
                    this.wrap_notes = checked;
                    this.status = format!("Word wrap: {checked}");
                    cx.notify();
                });
            }),
            MenuItem::separator(),
            MenuItem::action("Reset Form…", move |_w, app| {
                ent_ctx_reset.update(app, |this, cx| {
                    this.reset_dialog_open = true;
                    cx.notify();
                });
            }),
        ];

        let mut body = div().flex().flex_col().gap(px(12.0));
        if self.tab == 0 {
            let mut cat_select = select("category-select", self.category)
                .label("Category")
                .placeholder("Select a category…")
                .width(px(240.0))
                .track_focus(&self.category_focus)
                .on_change(on_category);
            for (idx, (val, label)) in CATEGORIES.iter().enumerate() {
                let mut opt = SelectOption::new(*val, *label);
                if idx == 3 {
                    opt = opt.disabled(true);
                }
                cat_select = cat_select.option(opt);
            }

            let filled_steps = [
                !self.name.read(cx.app()).text().is_empty(),
                self.category.is_some(),
                !self.notes.read(cx.app()).text().is_empty(),
            ]
            .into_iter()
            .filter(|b| *b)
            .count() as f64;

            body = body
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(14.0))
                        .items_end()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child("Name (LTR, RTL/Arabic, IME, Ctrl+Z undo):")
                                .child(text_input(&self.name).w(px(300.0))),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child("Category:")
                                .child(cat_select),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child("Notes (multi-line, wraps, Ctrl+Enter submits; right-click for context menu):")
                        .child(
                            text_area(&self.notes)
                                .rows(4)
                                .wrap(self.wrap_notes)
                                .track_scroll(&self.notes_scroll)
                                .w(px(560.0)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(div().text_size(px(12.0)).child("Completion:"))
                        .child(
                            progress_indicator("form-completion")
                                .label("Form completion")
                                .value(filled_steps / 3.0)
                                .width(px(200.0)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(10.0))
                        .child(
                            button("copy-btn", "Copy")
                                .primary()
                                .a11y_name("Copy summary to clipboard")
                                .track_focus(&self.copy_focus)
                                .on_click(copy_click)
                                .tooltip("Copy name, category, and notes to clipboard"),
                        )
                        .child(
                            button("file-btn", "Pick File")
                                .secondary()
                                .a11y_name("Open file dialog")
                                .track_focus(&self.open_focus)
                                .on_click(open_click)
                                .tooltip("Attach a file using the native file dialog"),
                        )
                        .child(
                            menu_button("actions-menu-btn", "Actions")
                                .secondary()
                                .track_focus(&self.actions_focus)
                                .items(actions_items)
                                .tooltip("Templates, word wrap, and priority options"),
                        )
                        .child(
                            button("reset-btn", "Reset…")
                                .ghost()
                                .track_focus(&self.reset_focus)
                                .on_click(reset_open_click)
                                .tooltip("Clear all fields after confirmation"),
                        )
                        .child(
                            button("about-btn", "About…")
                                .ghost()
                                .track_focus(&self.about_focus)
                                .on_click(about_click),
                        ),
                );
        } else {
            body = body
                .child(
                    checkbox("keep-on", "Keep screen awake", self.keep_screen_on)
                        .track_focus(&self.keep_on_focus)
                        .on_change(keep_on_change),
                )
                .child(
                    switch("sound", "Notification sound", self.notify_sound)
                        .track_focus(&self.sound_focus)
                        .on_change(sound_change),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .child(format!("Volume: {:.0}%", self.volume))
                        .child(
                            slider("volume", self.volume, 0.0..=100.0)
                                .step(5.0)
                                .label("Output volume")
                                .track_focus(&self.slider_focus)
                                .on_change(volume_change),
                        )
                        .child(
                            progress_indicator("volume-meter")
                                .label("Output level")
                                .range(0.0..=100.0)
                                .value(self.volume)
                                .width(px(120.0)),
                        ),
                )
                .child(
                    radio_group("quality", "Audio quality")
                        .horizontal()
                        .child(
                            radio("q-std", "Standard", self.quality == 0)
                                .track_focus(&self.radio_focus[0])
                                .on_select(select_std),
                        )
                        .child(
                            radio("q-hi", "Lossless", self.quality == 1)
                                .track_focus(&self.radio_focus[1])
                                .on_select(select_hi),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            switch("sync-toggle", "Background sync", self.syncing)
                                .track_focus(&self.sync_focus)
                                .on_change(sync_change),
                        )
                        .when(self.syncing, |d| {
                            d.child(
                                progress_indicator("sync-progress")
                                    .label("Background sync progress")
                                    .indeterminate()
                                    .width(px(160.0)),
                            )
                        }),
                );
        }

        let ent_cancel = cx.entity();
        let ent_confirm = cx.entity();
        let ent_close = cx.entity();

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(24.0))
            .bg(theme.background)
            .text_color(theme.text)
            .child(
                div()
                    .text_size(px(20.0))
                    .child("gedk Form, Controls & Services"),
            )
            .child(TextElement::new("────────────────────────────────────────").decorative())
            .child(
                tabs("form-tabs", self.tab)
                    .items(["Form", "Preferences"])
                    .track_focus(&self.tabs_focus)
                    .on_change(on_tab),
            )
            .child(body.context_menu("form-context-menu", move |_w, _app| context_items.clone()))
            .child(
                div()
                    .text_color(theme.text_muted)
                    .text_size(px(12.0))
                    .child(format!(
                        "OS appearance: {appearance:?} | high_contrast={:?} reduce_motion={:?}",
                        prefs.high_contrast, prefs.reduce_motion
                    )),
            )
            .child(format!("Status: {}", self.status))
            .child(
                dialog("reset-confirm-dialog", self.reset_dialog_open)
                    .title("Reset form fields?")
                    .description("All text in Name and Notes will be cleared.")
                    .content(div().child("Are you sure you want to clear the current form inputs?"))
                    .action(button("cancel-reset", "Cancel").secondary().on_click(
                        move |_ev, _w, app| {
                            ent_cancel.update(app, |this, cx| {
                                this.reset_dialog_open = false;
                                this.status = "Reset cancelled".into();
                                cx.notify();
                            });
                        },
                    ))
                    .action(button("confirm-reset", "Reset").primary().on_click(
                        move |_ev, _w, app| {
                            ent_confirm.update(app, |this, cx| this.reset_form(cx));
                        },
                    ))
                    .on_close(move |_w, app| {
                        ent_close.update(app, |this, cx| {
                            this.reset_dialog_open = false;
                            this.status = "Reset dismissed".into();
                            cx.notify();
                        });
                    }),
            )
    }
}

fn make_app_icon() -> (u32, u32, Vec<u8>) {
    let size = 32u32;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= 13.0 {
                pixels.extend_from_slice(&[0x3b, 0x82, 0xf6, 0xff]);
            } else {
                pixels.extend_from_slice(&[0x13, 0x17, 0x20, 0x00]);
            }
        }
    }
    (size, size, pixels)
}

fn main() -> gedk::platform::Result<()> {
    let family = ThemeFamily::Default;
    let options = WindowOptions {
        app_id: Some("org.offlineartisan.gedk.form".into()),
        title: "gedk — Form & Platform Services".into(),
        width: 640,
        height: 540,
        icon: Some(make_app_icon()),
        ..Default::default()
    };

    gedk::run(options, move |cx| {
        cx.app.set_theme_family(family);
        // Platform services are already live during startup `build`.
        let startup_appearance = cx.app.appearance();
        let name = cx.app.new_entity(|cx| {
            TextInputState::new(cx)
                .placeholder("Ada Lovelace / مرحبا")
                .a11y_label("Name")
                .max_length(64)
        });
        let notes = cx.app.new_entity(|cx| {
            TextInputState::new_multiline(cx)
                .submit_on_ctrl_enter(true)
                .placeholder("Enter multi-line notes… (Ctrl+Enter to submit)")
                .a11y_label("Notes")
                .with_text("Line 1: gedk wraps long lines cleanly.\nLine 2: Use Up/Down/Home/End/PageUp/PageDown.")
        });

        let root = cx.app.new_entity(|cx| FormApp {
            tab: 0,
            name: name.clone(),
            notes: notes.clone(),
            notes_scroll: ScrollHandle::new(),
            wrap_notes: true,
            category: Some(0),
            priority_high: false,
            reset_dialog_open: false,
            syncing: false,
            status: format!("Ready ({startup_appearance:?})"),
            keep_screen_on: false,
            notify_sound: true,
            volume: 65.0,
            quality: 1,
            tabs_focus: cx.focus_handle().tab_index(0),
            category_focus: cx.focus_handle().tab_index(1),
            copy_focus: cx.focus_handle().tab_index(2),
            open_focus: cx.focus_handle().tab_index(3),
            actions_focus: cx.focus_handle().tab_index(4),
            reset_focus: cx.focus_handle().tab_index(5),
            about_focus: cx.focus_handle().tab_index(6),
            keep_on_focus: cx.focus_handle().tab_index(7),
            sound_focus: cx.focus_handle().tab_index(8),
            sync_focus: cx.focus_handle().tab_index(9),
            slider_focus: cx.focus_handle().tab_index(10),
            radio_focus: [
                cx.focus_handle().tab_index(11),
                cx.focus_handle().tab_index(12),
            ],
        });

        // Wire Ctrl+Enter submission on the Notes field directly into the FormApp status line.
        let root_weak = root.downgrade();
        let name_for_submit = name.clone();
        notes.update(cx.app, |st, _| {
            st.set_on_submit(move |note_text, _win, app| {
                let author = name_for_submit.read(app).text().to_string();
                let preview = note_text.lines().next().unwrap_or("");
                let _ = root_weak.update(app, |view, cx| {
                    view.status = if author.is_empty() {
                        format!("Submitted note: {preview}")
                    } else {
                        format!("Submitted by {author}: {preview}")
                    };
                    cx.notify();
                });
            });
        });
        root
    })
}
