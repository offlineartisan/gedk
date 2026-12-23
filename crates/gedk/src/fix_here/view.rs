//! The Fix-Right-Here popup: header, tabs, transcript, changes, thread list and settings.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::app::App;
use crate::color::Rgba;
use crate::dispatch::DropFilesEvent;
use crate::element::{AnyElement, IntoElement};
use crate::elements::{
    ActivityPattern, AnchorCorner, ButtonVariant, Div, SelectOption, TextElement, anchored, button,
    checkbox, deferred, dialog, div, img, radio, radio_group, select, tabs, text_area, text_input,
};
use crate::entity::Entity;
use crate::geometry::{point, px};
use crate::style::{FontWeight, ParentElement, Styled};
use crate::theme::Theme;
use crate::window::Window;
use gedk_platform::AccessibilityRole;

use super::host_actions::RUNTIME_MODES;
use super::markdown::{MarkdownStyle, render_markdown};
use super::transport::relative_age;
use super::upstream::{DiffLineKind, diff_segments};
use super::{
    AgentBackgroundTask, AgentConnection, AgentThreadAction, BuildErrorOrigin, FixHereController,
    FixHereMessageRole, FixHereReloadState, FixHereScope, FixHereTab, FixHereThreadState,
    truncate_chars,
};

const DIALOG_WIDTH: f32 = 720.0;
const STARTERS: &[(&str, &str)] = &[
    (
        "Refine design",
        "Improve the spacing, alignment, typography and contrast here. Keep the current behavior and use the app’s theme.",
    ),
    (
        "Fix behavior",
        "Trace how this control handles input, fix the underlying problem and add a regression test. Expected behavior: ",
    ),
    (
        "Accessibility",
        "Check the accessible name, keyboard navigation, focus indicator and contrast here. Fix any issues you find.",
    ),
    (
        "Explain",
        "Explain how this part of the UI works and where it is implemented. Leave the code unchanged.",
    ),
];
const TRANSCRIPT_HEIGHT: f32 = 250.0;
const PANEL_HEIGHT: f32 = 300.0;
/// Minimum working space for scrollable tabs.
const TAB_MIN_HEIGHT: f32 = 400.0;
/// Characters of an activity entry shown before **Show Full Entry**.
const ACTIVITY_PREVIEW_CHARS: usize = 400;
const MAX_DIFF_LINES: usize = 400;

fn muted_line(theme: &Theme, text: impl Into<String>) -> Div {
    div()
        .w_full()
        .text_size(px(11.0))
        .text_color(theme.text_muted)
        .child(TextElement::new(text).break_words())
}

fn section_title(theme: &Theme, text: impl Into<String>) -> Div {
    div()
        .w_full()
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.text)
        .child(TextElement::new(text))
}

fn card(theme: &Theme) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .rounded(theme.radius_md)
        .bg(theme.surface_elevated)
        .border_1()
        .border_color(theme.border)
}

/// WCAG 2.2 contrast ratio of two opaque colors.
pub(super) fn contrast_ratio(first: Rgba, second: Rgba) -> f64 {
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
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

/// `color` as a text color on `fill`: unchanged when it already reads at 4.5:1 (WCAG 2.2
/// SC 1.4.3), otherwise blended toward the theme's text color until it does. Accent, danger and
/// success are fill colors; as small text on a dark surface they fall short.
pub(super) fn text_tone(theme: &Theme, color: Rgba, fill: Rgba) -> Rgba {
    let mut tone = color;
    for step in 1..=10 {
        if contrast_ratio(tone, fill) >= 4.5 {
            break;
        }
        let mix = step as f32 / 10.0;
        let blend = |from: f32, to: f32| from + (to - from) * mix;
        tone = Rgba {
            r: blend(color.r, theme.text.r),
            g: blend(color.g, theme.text.g),
            b: blend(color.b, theme.text.b),
            a: 1.0,
        };
    }
    tone
}

/// One-line banner above the composer, such as an error or "waiting for your reply".
fn banner(theme: &Theme, color: Rgba, text: impl Into<String>) -> Div {
    div()
        .w_full()
        .px(px(8.0))
        .py(px(5.0))
        .rounded(theme.radius_sm)
        .border_1()
        .border_color(color)
        .bg(theme.surface)
        .text_size(px(11.5))
        .text_color(text_tone(theme, color, theme.surface))
        .child(TextElement::new(text).break_words())
}

impl FixHereController {
    /// Renders the accessible Fix-Right-Here agent chat popup when open (or empty when closed).
    pub fn render_dialog(
        controller: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if !controller.read(cx).open {
            return AnyElement::empty();
        }
        let theme = window.theme(cx);
        let (title, expanded, tab, has_thread, can_stop, status, read_only) = {
            let c = controller.read(cx);
            (
                format!("{} · {}", c.dialog_title, c.config.app_name),
                c.expanded,
                c.tab,
                c.thread_id.is_some(),
                c.thread_id.is_some()
                    && c.status.is_active()
                    && c.has_capability(|caps| caps.interrupt),
                c.status.clone(),
                c.details.read_only,
            )
        };

        let vp = window.viewport_size();
        let wide = expanded && vp.width.0 >= 990.;
        let header = Self::render_header(controller, &theme, cx);
        let ctrl_size = controller.clone();
        let resize = button(
            "fix-here-expand",
            if expanded { "Collapse" } else { "Expand" },
        )
        .ghost()
        .on_click(move |_, _, app| {
            app.update_entity(&ctrl_size, |c, cx| {
                c.expanded = !c.expanded;
                cx.notify();
            });
        });

        let ctrl_tabs = controller.clone();
        let visible_tabs = controller.read(cx).visible_tabs();
        let selected_tab = visible_tabs.iter().position(|t| *t == tab).unwrap_or(0);
        let tab_labels: Vec<&'static str> = visible_tabs.iter().map(|t| t.label()).collect();
        let tab_bar = tabs("fix-here-tabs", selected_tab)
            .items(tab_labels)
            .on_change(move |index, _, app| {
                let picked = visible_tabs.get(index).copied().unwrap_or_default();
                app.update_entity(&ctrl_tabs, |this, cx| this.set_tab(picked, cx));
            });

        let body = match tab {
            FixHereTab::Chat => Self::render_chat_tab(controller, &theme, cx, vp.height.0),
            FixHereTab::Activity => Self::render_activity_tab(controller, &theme, cx),
            FixHereTab::Changes => Self::render_changes_tab(controller, &theme, cx),
            FixHereTab::Threads => Self::render_threads_tab(controller, &theme, cx),
            FixHereTab::Settings => Self::render_settings_tab(controller, &theme, cx),
        };

        let ctrl_close = controller.clone();
        let ctrl_close_btn = controller.clone();
        let mut dlg = dialog("gedk-fix-here-dialog", true)
            .title(title)
            .width(px(if expanded {
                (vp.width.0 - 48.).clamp(DIALOG_WIDTH, 1140.)
            } else {
                DIALOG_WIDTH
            }))
            .on_close(move |win, app| {
                app.update_entity(&ctrl_close, |this, cx| this.close(cx));
                win.mark_dirty();
            });
        let mut context = div().flex().flex_col().gap(px(10.)).child(header);
        if expanded {
            context = context.child(Self::target_details(
                controller,
                &theme,
                cx,
                (vp.width.0 - 104.).clamp(120., 292.),
            ));
        }
        let mut main = div().flex().flex_col().gap(px(10.)).min_w(px(0.));
        if let Some(reload_banner) = Self::render_reload_banner(controller, &theme, cx) {
            main = main.child(reload_banner);
        }
        main = main
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .text_size(px(13.))
                    .child(tab_bar)
                    .child(resize),
            )
            .child(body);
        dlg = if wide {
            dlg.content(
                div()
                    .flex()
                    .w_full()
                    .gap(px(20.))
                    .items_start()
                    .child(context.w(px(316.)).flex_shrink_0())
                    .child(main.flex_1()),
            )
        } else {
            dlg.content(context.w_full())
                .content(main.w_full().flex_shrink_0())
        };

        if let Some(notice) = controller.read(cx).notice.clone() {
            dlg = dlg.content(
                div()
                    .id("fix-here-notice")
                    // Announced when it changes: the outcome of the last action.
                    .a11y_live(true)
                    .w_full()
                    .text_size(px(11.0))
                    .text_color(text_tone(&theme, theme.accent, theme.surface))
                    .child(TextElement::new(notice).break_words()),
            );
        }

        dlg = dlg.action(
            button("fix-here-close-btn", "Close")
                .variant(ButtonVariant::Ghost)
                .on_click(move |_, win, app| {
                    app.update_entity(&ctrl_close_btn, |this, cx| this.close(cx));
                    win.mark_dirty();
                }),
        );

        if has_thread {
            let ctrl_reset = controller.clone();
            dlg = dlg.action(
                button("fix-here-new-thread-btn", "New Thread")
                    .variant(ButtonVariant::Ghost)
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_reset, |this, cx| this.reset_thread(cx));
                    }),
            );
        }
        if can_stop {
            let ctrl_stop = controller.clone();
            dlg = dlg.action(
                button("fix-here-stop-btn", "Stop")
                    .variant(ButtonVariant::Secondary)
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_stop, |this, cx| this.stop_run(cx));
                    }),
            );
        }

        if tab == FixHereTab::Chat {
            let editing_queued = controller.read(cx).editing_queued().is_some();
            let send_label = match (&status, has_thread) {
                _ if editing_queued => "Save Queued Message",
                (FixHereThreadState::WaitingForInput, _) => "Send Answer",
                (state, true) if state.is_active() => "Queue Message",
                (_, true) => "Send Follow-Up",
                (_, false) => "Send to Agent",
            };
            let run_in_progress = matches!(
                status,
                FixHereThreadState::Running | FixHereThreadState::WaitingOnTasks
            );
            let can_steer = has_thread
                && run_in_progress
                && !read_only
                && !editing_queued
                && controller.read(cx).has_capability(|caps| caps.send_modes);
            if editing_queued {
                let ctrl_cancel_edit = controller.clone();
                dlg = dlg.action(
                    button("fix-here-cancel-edit-btn", "Cancel Edit")
                        .variant(ButtonVariant::Ghost)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_cancel_edit, |this, cx| {
                                this.cancel_queued_edit(cx);
                            });
                        }),
                );
            }
            if can_steer {
                let ctrl_restart = controller.clone();
                let ctrl_steer = controller.clone();
                dlg = dlg
                    .action(
                        button("fix-here-restart-btn", "Restart With This")
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_restart, |this, cx| {
                                    this.restart_with_current_input(cx);
                                });
                            }),
                    )
                    .action(
                        button("fix-here-steer-btn", "Steer Now")
                            .variant(ButtonVariant::Secondary)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_steer, |this, cx| {
                                    this.steer_current_input(cx);
                                });
                            }),
                    );
            }
            let ctrl_send = controller.clone();
            dlg = dlg.action(
                button("fix-here-send-btn", send_label)
                    .variant(ButtonVariant::Primary)
                    .disabled(read_only || controller.read(cx).composer.read(cx).text().trim().is_empty())
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_send, |this, cx| this.send_current_input(cx));
                    }),
            );
        }

        dlg.into_any_element()
    }

    /// Renders the non-blocking floating reload toast or restart-confirmation prompt in the
    /// bottom-right corner when the main Fix-Right-Here dialog is closed.
    pub fn render_reload_overlay(
        controller: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let (open, dismissed, idle) = {
            let c = controller.read(cx);
            (
                c.open,
                c.reload_dismissed,
                matches!(c.reload_state, FixHereReloadState::Idle),
            )
        };
        if open || dismissed || idle {
            return AnyElement::empty();
        }
        let theme = window.theme(cx);
        let Some(panel) = Self::render_reload_banner(controller, &theme, cx) else {
            return AnyElement::empty();
        };
        let vp = window.viewport_size();
        let width = (vp.width.0 - 32.0).clamp(240.0, 380.0);
        let pos = point(
            px((vp.width.0 - 16.0).max(16.0)),
            px((vp.height.0 - 16.0).max(16.0)),
        );
        deferred(
            anchored()
                .position(pos)
                .anchor(AnchorCorner::BottomRight)
                .snap_to_window_with_margin(px(12.0))
                .child(panel.w(px(width))),
        )
        .with_priority(40)
        .into_any_element()
    }

    /// Shared status/prompt card for auto-reload progress, live-reload confirmation, restart
    /// prompt, and build failure.
    fn render_reload_banner(controller: &Entity<Self>, theme: &Theme, cx: &App) -> Option<Div> {
        let state = controller.read(cx).reload_state.clone();
        match state {
            FixHereReloadState::Idle => None,
            FixHereReloadState::Reloading { summary } => Some(
                div()
                    .id("fix-here-reload-banner")
                    .a11y_role(AccessibilityRole::Region)
                    .a11y_name("Fix Right Here reload status")
                    .a11y_live(true)
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(theme.radius_md)
                    .bg(theme.surface_elevated)
                    .border_1()
                    .border_color(theme.accent)
                    .text_size(px(12.0))
                    .text_color(text_tone(theme, theme.accent, theme.surface_elevated))
                    .child(TextElement::new(summary).break_words()),
            ),
            FixHereReloadState::Reloaded { summary } => {
                let ctrl_dismiss = controller.clone();
                Some(
                    div()
                        .id("fix-here-reload-banner")
                        .a11y_role(AccessibilityRole::Region)
                        .a11y_name("Fix Right Here applied live")
                        .a11y_live(true)
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(theme.radius_md)
                        .bg(theme.surface_elevated)
                        .border_1()
                        .border_color(theme.success)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_tone(theme, theme.success, theme.surface_elevated))
                                .child(TextElement::new(summary).break_words()),
                        )
                        .child(
                            button("fix-here-reload-dismiss-btn", "Dismiss")
                                .variant(ButtonVariant::Ghost)
                                .on_click(move |_, win, app| {
                                    app.update_entity(&ctrl_dismiss, |this, cx| {
                                        this.dismiss_reload_banner(cx);
                                    });
                                    win.mark_dirty();
                                }),
                        ),
                )
            }
            FixHereReloadState::RestartPrompt { reason, detail, .. } => {
                let ctrl_restart = controller.clone();
                let ctrl_later = controller.clone();
                let mut box_div = div()
                    .id("fix-here-restart-prompt")
                    .a11y_role(AccessibilityRole::Region)
                    .a11y_name("Restart required to apply fix")
                    .a11y_live(true)
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(12.0))
                    .rounded(theme.radius_md)
                    .bg(theme.surface_elevated)
                    .border_1()
                    .border_color(theme.warning)
                    .child(
                        div()
                            .w_full()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text_tone(theme, theme.warning, theme.surface_elevated))
                            .child(TextElement::new("Restart required to apply fix")),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(11.5))
                            .text_color(theme.text)
                            .child(TextElement::new(reason).break_words()),
                    );
                if let Some(detail) = detail {
                    box_div = box_div.child(muted_line(theme, detail));
                }
                Some(
                    box_div.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(6.0))
                            .child(
                                button("fix-here-restart-later-btn", "Later")
                                    .variant(ButtonVariant::Ghost)
                                    .on_click(move |_, win, app| {
                                        app.update_entity(&ctrl_later, |this, cx| {
                                            this.dismiss_reload_banner(cx);
                                        });
                                        win.mark_dirty();
                                    }),
                            )
                            .child(
                                button("fix-here-restart-now-btn", "Restart Now")
                                    .variant(ButtonVariant::Primary)
                                    .on_click(move |_, win, app| {
                                        app.update_entity(&ctrl_restart, |this, cx| {
                                            this.confirm_restart(win, cx);
                                        });
                                    }),
                            ),
                    ),
                )
            }
            FixHereReloadState::Restarting => Some(
                div()
                    .id("fix-here-reload-banner")
                    .a11y_role(AccessibilityRole::Region)
                    .a11y_name("Restarting application")
                    .a11y_live(true)
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(theme.radius_md)
                    .bg(theme.surface_elevated)
                    .border_1()
                    .border_color(theme.accent)
                    .text_size(px(12.0))
                    .text_color(text_tone(theme, theme.accent, theme.surface_elevated))
                    .child(TextElement::new("Restarting app to apply fix…")),
            ),
            FixHereReloadState::Failed {
                message, origin, ..
            } => {
                let ctrl_dismiss = controller.clone();
                let ctrl_retry = controller.clone();
                match origin {
                    BuildErrorOrigin::ExternalDependency { sample_file, .. } => Some(
                        div()
                            .id("fix-here-reload-failed")
                            .a11y_role(AccessibilityRole::Region)
                            .a11y_name("Reload blocked by an external dependency")
                            .a11y_live(true)
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .p(px(12.0))
                            .rounded(theme.radius_md)
                            .bg(theme.surface_elevated)
                            .border_1()
                            .border_color(theme.warning)
                            .child(
                                div()
                                    .w_full()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(text_tone(
                                        theme,
                                        theme.warning,
                                        theme.surface_elevated,
                                    ))
                                    .child(TextElement::new(
                                        "Reload blocked by an external dependency",
                                    )),
                            )
                            .child(muted_line(theme, sample_file.display().to_string()))
                            .child(
                                div()
                                    .w_full()
                                    .text_size(px(11.5))
                                    .text_color(theme.text)
                                    .child(TextElement::new(message).break_words()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_end()
                                    .gap(px(6.0))
                                    .child(
                                        button("fix-here-reload-dismiss-btn", "Dismiss")
                                            .variant(ButtonVariant::Ghost)
                                            .on_click(move |_, win, app| {
                                                app.update_entity(&ctrl_dismiss, |this, cx| {
                                                    this.dismiss_reload_banner(cx);
                                                });
                                                win.mark_dirty();
                                            }),
                                    )
                                    .child(
                                        button("fix-here-reload-retry-btn", "Retry Reload")
                                            .variant(ButtonVariant::Primary)
                                            .on_click(move |_, win, app| {
                                                app.update_entity(&ctrl_retry, |this, cx| {
                                                    this.trigger_reload(cx);
                                                });
                                                win.mark_dirty();
                                            }),
                                    ),
                            ),
                    ),
                    BuildErrorOrigin::TargetCheckout | BuildErrorOrigin::Unknown => {
                        let ctrl_fix = controller.clone();
                        Some(
                            div()
                                .id("fix-here-reload-failed")
                                .a11y_role(AccessibilityRole::Region)
                                .a11y_name("Reload build failed")
                                .a11y_live(true)
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .p(px(12.0))
                                .rounded(theme.radius_md)
                                .bg(theme.surface_elevated)
                                .border_1()
                                .border_color(theme.danger)
                                .child(
                                    div()
                                        .w_full()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(text_tone(
                                            theme,
                                            theme.danger,
                                            theme.surface_elevated,
                                        ))
                                        .child(TextElement::new("Reload build failed")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .text_size(px(11.5))
                                        .text_color(theme.text)
                                        .child(TextElement::new(message).break_words()),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(6.0))
                                        .child(
                                            button("fix-here-reload-dismiss-btn", "Dismiss")
                                                .variant(ButtonVariant::Ghost)
                                                .on_click(move |_, win, app| {
                                                    app.update_entity(&ctrl_dismiss, |this, cx| {
                                                        this.dismiss_reload_banner(cx);
                                                    });
                                                    win.mark_dirty();
                                                }),
                                        )
                                        .child(
                                            button("fix-here-reload-retry-btn", "Retry")
                                                .variant(ButtonVariant::Secondary)
                                                .on_click(move |_, win, app| {
                                                    app.update_entity(&ctrl_retry, |this, cx| {
                                                        this.trigger_reload(cx);
                                                    });
                                                    win.mark_dirty();
                                                }),
                                        )
                                        .child(
                                            button(
                                                "fix-here-send-reload-err-btn",
                                                "Ask Agent to Fix",
                                            )
                                            .variant(ButtonVariant::Primary)
                                            .on_click(
                                                move |_, win, app| {
                                                    app.update_entity(&ctrl_fix, |this, cx| {
                                                        this.send_reload_error_to_agent(win, cx);
                                                    });
                                                },
                                            ),
                                        ),
                                ),
                        )
                    }
                }
            }
        }
    }

    /// Target, status, checkout, scope switch and the active thread's title, model and link.
    fn render_header(controller: &Entity<Self>, theme: &Theme, cx: &App) -> AnyElement {
        let c = controller.read(cx);
        let status_color = match c.status {
            FixHereThreadState::Error(_) => theme.danger,
            FixHereThreadState::Completed => theme.success,
            FixHereThreadState::Sending
            | FixHereThreadState::Running
            | FixHereThreadState::WaitingOnTasks => theme.accent,
            FixHereThreadState::WaitingForInput => theme.warning,
            FixHereThreadState::Idle | FixHereThreadState::Stopped => theme.text_muted,
        };
        // The status is announced when it changes. The timer sits outside the live region, or
        // a screen reader would read it out on every tick.
        let mut badge = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(2.0))
            .rounded(theme.radius_sm)
            .bg(theme.surface)
            .border_1()
            .border_color(status_color)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(text_tone(theme, status_color, theme.surface))
            .when(c.status.is_active(), |badge| {
                badge.child(ActivityPattern::Rays.decoration(px(14.), status_color))
            })
            .child(
                div()
                    .id("fix-here-status")
                    .a11y_busy(c.status.is_active())
                    .a11y_live(true)
                    .child(c.status.badge_label().to_string()),
            );
        if c.status.is_active()
            && let Some(elapsed) = c.run_elapsed_label()
        {
            badge = badge.child(elapsed);
        }

        let mut header = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_size(px(12.))
            .id("fix-here-context-bar")
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text_tone(theme, theme.accent, theme.surface))
                            .child(TextElement::new(c.active_target.short_label()).break_words()),
                    )
                    .child(badge),
            );

        let checkout = match (&c.details.worktree_path, &c.details.branch) {
            (Some(worktree), Some(branch)) => {
                format!("Worktree: {} · branch {branch}", worktree.display())
            }
            (Some(worktree), None) => format!("Worktree: {}", worktree.display()),
            (None, Some(branch)) => format!(
                "Checkout: {} · branch {branch}",
                c.config.target_dir_for(c.scope).display()
            ),
            (None, None) => format!("Checkout: {}", c.config.target_dir_for(c.scope).display()),
        };
        header = header.child(muted_line(theme, checkout));

        if c.config.vendored_gedk.is_some() && (c.developer_scope || c.scope == FixHereScope::Gedk) {
            let ctrl_app_scope = controller.clone();
            let ctrl_ok_scope = controller.clone();
            header = header.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_wrap()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child("Edit in"),
                    )
                    .child(
                        button("fix-here-scope-app", "App")
                            .variant(if c.scope == FixHereScope::App {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Secondary
                            })
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_app_scope, |this, cx| {
                                    this.set_scope(FixHereScope::App, cx);
                                });
                            }),
                    )
                    .child(
                        button("fix-here-scope-ok", "gedk source")
                            .variant(if c.scope == FixHereScope::Gedk {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Secondary
                            })
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_ok_scope, |this, cx| {
                                    this.set_scope(FixHereScope::Gedk, cx);
                                });
                            }),
                    ),
            );
        }

        if let Some(ref tid) = c.thread_id {
            let mut parts: Vec<String> = Vec::new();
            match c.details.title.as_deref() {
                Some(title) => parts.push(truncate_chars(title, 48)),
                None => parts.push(format!("Thread {}", truncate_chars(tid, 16))),
            }
            if let Some(model) = c.model.as_ref() {
                parts.push(model.model.clone());
            }
            if let Some(mode) = c.details.runtime_mode.as_deref() {
                parts.push(mode.to_string());
            }
            if let Some(mode) = c
                .details
                .interaction_mode
                .as_deref()
                .filter(|m| *m != "default")
            {
                parts.push(format!("{mode} mode"));
            }
            let mut thread_row = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .id("fix-here-thread-line")
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(TextElement::new(parts.join(" · ")).break_words()),
                );
            if let Some(url) = c.thread_link.clone() {
                let open_label = format!("Open in {}", c.config.transport.name());
                thread_row = thread_row.child(
                    button("fix-here-open-link", open_label)
                        .variant(ButtonVariant::Ghost)
                        .on_click(move |_, _, app| {
                            app.open_url(&url);
                        }),
                );
            }
            header = header.child(thread_row);
        }
        header.into_any_element()
    }

    fn target_details(controller: &Entity<Self>, theme: &Theme, cx: &App, width: f32) -> Div {
        let c = controller.read(cx);
        let t = &c.active_target;
        let mut panel = card(theme)
            .text_size(px(12.))
            .child(section_title(theme, "Selection"));
        let (w, h) = (t.viewport.width.0, t.viewport.height.0);
        if w > 0. && h > 0. {
            if let Some(path) = &c.target_snapshot {
                let scale = (width / w).min(224. / h);
                let mut picture = div()
                    .relative()
                    .overflow_hidden()
                    .w(px(w * scale))
                    .h(px(h * scale))
                    .child(img(path.clone()).size_full());
                if let Some(b) = t.bounds.filter(|_| t.role.is_some()) {
                    picture = picture.child(
                        div()
                            .absolute()
                            .left(px(b.origin.x.0 * scale))
                            .top(px(b.origin.y.0 * scale))
                            .w(px(b.size.width.0 * scale))
                            .h(px(b.size.height.0 * scale))
                            .border_2()
                            .border_color(theme.accent),
                    );
                } else {
                    picture = picture.child(
                        div()
                            .absolute()
                            .left(px(t.pointer.x.0 * scale - 4.))
                            .top(px(t.pointer.y.0 * scale - 4.))
                            .w(px(8.))
                            .h(px(8.))
                            .bg(theme.accent)
                            .border_1()
                            .border_color(theme.text_on_accent),
                    );
                }
                panel = panel.child(picture);
            }
            panel = panel.child(muted_line(
                theme,
                format!(
                    "Point {:.0}, {:.0}  ·  View {:.0} × {:.0}",
                    t.pointer.x.0, t.pointer.y.0, w, h
                ),
            ));
        }
        if let Some(b) = t.bounds {
            panel = panel.child(muted_line(
                theme,
                format!(
                    "Bounds {:.0} × {:.0} at {:.0}, {:.0}",
                    b.size.width.0, b.size.height.0, b.origin.x.0, b.origin.y.0
                ),
            ));
        }
        if !t.ancestors.is_empty() {
            panel = panel.child(muted_line(theme, {
                let mut path = t.ancestors.clone();
                path.dedup();
                path.join("  /  ")
            }));
        }
        if let Some(desc) = &t.description {
            panel = panel.child(muted_line(theme, truncate_chars(desc, 200)));
        }
        let copy = controller.clone();
        panel.child(
            button("fix-here-copy-target", "Copy UI context")
                .ghost()
                .on_click(move |_, _, app| {
                    let c = copy.read(app);
                    let text = c.active_target.to_context_markdown(
                        &c.config.app_name,
                        c.scope,
                        c.config.target_dir_for(c.scope),
                        c.config.vendored_gedk.as_deref(),
                    );
                    app.set_clipboard(&text);
                    app.update_entity(&copy, |c, cx| {
                        c.notice = Some("Copied UI context.".into());
                        cx.notify();
                    });
                }),
        )
    }

    fn prompt_starters(&self) -> Div {
        let mut starters = div().flex().flex_wrap().gap(px(6.)).text_size(px(12.));
        let options = if self.target_starters.is_empty() {
            STARTERS
        } else {
            self.target_starters
        };
        for (idx, &(label, draft)) in options.iter().enumerate() {
            let composer = self.composer.clone();
            starters = starters.child(
                button(("fix-here-starter", idx), label)
                    .secondary()
                    .on_click(move |_, win, app| {
                        let focus = composer.read(app).focus_handle().clone();
                        app.update_entity(&composer, |input, cx| {
                            let mut text = input.text().to_owned();
                            if !text.trim().is_empty() {
                                text.push('\n');
                            }
                            text.push_str(draft);
                            input.set_text(text);
                            cx.notify();
                        });
                        win.focus(&focus, app);
                        win.mark_dirty();
                    }),
            );
        }
        starters
    }

    fn render_chat_tab(
        controller: &Entity<Self>,
        theme: &Theme,
        cx: &App,
        height: f32,
    ) -> AnyElement {
        let c = controller.read(cx);
        let transport_name = c.config.transport.name().to_string();
        let messages = c.transcript.messages();
        let limit = if c.show_all_messages {
            messages.len()
        } else {
            c.config.max_rendered_messages
        };
        let first_shown = messages.len().saturating_sub(limit);
        let busy = c.status.is_active();

        let mut transcript = div()
            .id("fix-here-transcript")
            .w_full()
            .h(px((height - 530.).clamp(
                120.,
                if c.expanded { 460. } else { TRANSCRIPT_HEIGHT },
            )))
            .overflow_y_scroll()
            .track_scroll(&c.transcript_scroll)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(theme.radius_md)
            .bg(theme.background)
            .border_1()
            .border_color(theme.border);

        let fresh = messages.is_empty() && c.thread_id.is_none() && !c.details.read_only;
        if fresh {
            transcript = div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(8.))
                .child(muted_line(
                    theme,
                    "Start with a suggestion or write your own request.",
                ))
                .child(c.prompt_starters());
        } else if messages.is_empty() {
            transcript = transcript.child(muted_line(theme, "No messages yet."));
        } else {
            if first_shown > 0 {
                let ctrl_more = controller.clone();
                transcript = transcript.child(
                    button(
                        "fix-here-show-earlier",
                        format!("Show {first_shown} earlier messages"),
                    )
                    .variant(ButtonVariant::Ghost)
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_more, |this, cx| this.show_earlier_messages(cx));
                    }),
                );
            }
            let markdown_style = MarkdownStyle {
                text: theme.text,
                muted: theme.text_muted,
                code_background: theme.surface,
                border: theme.border,
                radius: theme.radius_sm,
                text_size: px(12.5),
            };
            for (idx, msg) in messages.iter().enumerate().skip(first_shown) {
                let (speaker, bg, accent) = match msg.role {
                    FixHereMessageRole::User => ("You".to_string(), theme.surface, theme.accent),
                    FixHereMessageRole::Agent => (
                        transport_name.clone(),
                        theme.surface_elevated,
                        theme.success,
                    ),
                    FixHereMessageRole::System => {
                        ("Status".to_string(), theme.surface, theme.text_muted)
                    }
                };
                let speaker = match (msg.pending, busy && c.thread_id.is_some()) {
                    (true, true) => format!("{speaker} · queued"),
                    (true, false) => format!("{speaker} · sending…"),
                    (false, _) => speaker,
                };
                let mut head = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text_tone(theme, accent, bg))
                            .child(TextElement::new(speaker)),
                    );
                if msg.role == FixHereMessageRole::Agent {
                    let ctrl_copy = controller.clone();
                    head = head.child(
                        button(("fix-here-copy-msg", idx), "Copy")
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_copy, |this, cx| {
                                    this.copy_message(idx, cx);
                                });
                            }),
                    );
                }
                let body = if msg.role == FixHereMessageRole::Agent {
                    render_markdown(&msg.text, &markdown_style)
                } else {
                    div()
                        .w_full()
                        .text_size(px(12.5))
                        .text_color(theme.text)
                        .child(TextElement::new(msg.text.clone()).break_words())
                        .into_any_element()
                };
                transcript = transcript.child(
                    div()
                        .id(("fix-here-msg", idx))
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .p(px(8.0))
                        .rounded(theme.radius_sm)
                        .bg(bg)
                        .border_1()
                        .border_color(theme.border)
                        .child(head)
                        .child(body),
                );
            }
        }

        // Questions and the agent host's queue sit at the end of the conversation, so the
        // composer below keeps its place.
        for (ridx, request) in c.pending_requests.iter().enumerate() {
            let mut request_card = card(theme).id(("fix-here-request", ridx));
            let needs_submit =
                request.questions.len() > 1 || request.questions.iter().any(|q| q.multi_select);
            for (qidx, question) in request.questions.iter().enumerate() {
                let heading = if question.header.is_empty() || question.header == question.question
                {
                    question.question.clone()
                } else {
                    format!("{}: {}", question.header, question.question)
                };
                request_card = request_card.child(section_title(theme, heading.clone()));
                let picks = c.question_picks(&request.request_id, &question.id);
                let option_id = |oidx: usize| ridx * 10_000 + qidx * 100 + oidx;
                let pick = |label: &str| {
                    let ctrl_pick = controller.clone();
                    let (request_id, question_id, label) = (
                        request.request_id.clone(),
                        question.id.clone(),
                        label.to_string(),
                    );
                    move |app: &mut App| {
                        app.update_entity(&ctrl_pick, |this, cx| {
                            this.pick_answer(&request_id, &question_id, &label, cx);
                        });
                    }
                };
                if !needs_submit {
                    // One single-choice question: each choice answers at once.
                    let mut options = div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0));
                    for (oidx, option) in question.options.iter().enumerate() {
                        let pick = pick(&option.label);
                        options = options.child(
                            button(("fix-here-answer", option_id(oidx)), option.label.clone())
                                .variant(ButtonVariant::Secondary)
                                .on_click(move |_, _, app| pick(app)),
                        );
                    }
                    request_card = request_card.child(options);
                } else if question.multi_select {
                    // A named panel, so a screen reader says the question with each checkbox.
                    let mut options = div()
                        .id(("fix-here-answers", ridx * 100 + qidx))
                        .a11y_role(AccessibilityRole::Panel)
                        .a11y_name(heading.clone())
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(12.0));
                    for (oidx, option) in question.options.iter().enumerate() {
                        let pick = pick(&option.label);
                        options = options.child(
                            checkbox(
                                ("fix-here-answer", option_id(oidx)),
                                option.label.clone(),
                                picks.contains(&option.label),
                            )
                            .on_change(move |_, _, app| pick(app)),
                        );
                    }
                    request_card = request_card.child(options);
                } else {
                    let mut options =
                        radio_group(("fix-here-answers", ridx * 100 + qidx), heading.clone())
                            .horizontal();
                    for (oidx, option) in question.options.iter().enumerate() {
                        let pick = pick(&option.label);
                        options = options.child(
                            radio(
                                ("fix-here-answer", option_id(oidx)),
                                option.label.clone(),
                                picks.contains(&option.label),
                            )
                            .on_select(move |_, app| pick(app)),
                        );
                    }
                    request_card = request_card.child(options);
                }
                let described = question
                    .options
                    .iter()
                    .filter(|o| !o.description.is_empty())
                    .map(|o| format!("{}: {}", o.label, o.description))
                    .collect::<Vec<_>>()
                    .join(" · ");
                if !described.is_empty() {
                    request_card = request_card.child(muted_line(theme, described));
                }
                if question.multi_select {
                    request_card = request_card.child(muted_line(theme, "Pick one or more."));
                }
            }
            if needs_submit {
                let ctrl_submit = controller.clone();
                let request_id = request.request_id.clone();
                request_card = request_card.child(
                    div().flex().flex_row().child(
                        button(("fix-here-submit-answers", ridx), "Submit Answers")
                            .variant(ButtonVariant::Primary)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_submit, |this, cx| {
                                    this.submit_answers(&request_id, cx);
                                });
                            }),
                    ),
                );
            }
            request_card = request_card.child(muted_line(
                theme,
                "For another answer, type it below and press Send Answer.",
            ));
            transcript = transcript.child(request_card);
        }
        // Permissions the agent asks for. Each choice answers at once.
        for (aidx, approval) in c.pending_approvals.iter().enumerate() {
            let heading = format!("Permission needed: {}", approval.title);
            // A named panel, so a screen reader says what each choice answers.
            let mut approval_card = card(theme)
                .id(("fix-here-approval", aidx))
                .a11y_role(AccessibilityRole::Panel)
                .a11y_name(heading.clone())
                .border_color(theme.warning)
                .child(section_title(theme, heading));
            if !approval.prompt.is_empty() {
                approval_card = approval_card.child(
                    div()
                        .w_full()
                        .p(px(6.0))
                        .rounded(theme.radius_sm)
                        .bg(theme.background)
                        .text_size(px(11.5))
                        .text_color(theme.text)
                        .child(TextElement::new(approval.prompt.clone()).break_words()),
                );
            }
            if let Some(reason) = &approval.reason {
                approval_card =
                    approval_card.child(muted_line(theme, format!("The agent's reason: {reason}")));
            }
            if let Some(blocked) = &approval.blocked {
                transcript = transcript.child(approval_card.child(muted_line(theme, blocked)));
                continue;
            }
            // One note field: it goes with a denial of the first request.
            if aidx == 0 && approval.accepts_feedback {
                approval_card = approval_card.child(
                    text_input(&c.approval_feedback)
                        .w_full()
                        .p(px(6.0))
                        .rounded(theme.radius_sm)
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .text_size(px(12.0)),
                );
            }
            let mut options = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            for (oidx, option) in approval.options.iter().enumerate() {
                let ctrl_answer = controller.clone();
                let (request_id, decision) = (approval.request_id.clone(), option.decision.clone());
                let variant = if option.decision == "accept" {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Secondary
                };
                options = options.child(
                    button(
                        ("fix-here-approval-option", aidx * 100 + oidx),
                        option.label.clone(),
                    )
                    .variant(variant)
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_answer, |this, cx| {
                            this.respond_to_approval(&request_id, &decision, cx);
                        });
                    }),
                );
            }
            approval_card = approval_card.child(options);
            let warnings = approval
                .options
                .iter()
                .filter_map(|o| o.warning.as_ref().map(|w| format!("{}: {w}", o.label)))
                .collect::<Vec<_>>()
                .join(" · ");
            if !warnings.is_empty() {
                approval_card = approval_card.child(muted_line(theme, warnings));
            }
            transcript = transcript.child(approval_card);
        }
        if !c.host_queue.is_empty() {
            let mut queue_card = card(theme)
                .id("fix-here-host-queue")
                .child(section_title(theme, "Queued for later turns"));
            for (idx, queued) in c.host_queue.iter().enumerate() {
                let ctrl_cancel = controller.clone();
                let ctrl_promote = controller.clone();
                let ctrl_edit = controller.clone();
                let (cancel_id, promote_id, edit_id) = (
                    queued.run_id.clone(),
                    queued.run_id.clone(),
                    queued.run_id.clone(),
                );
                let editing = c.editing_queued.as_deref() == Some(queued.run_id.as_str());
                let mut row = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().min_w(px(160.0)).child(muted_line(
                        theme,
                        format!(
                            "{}. {}{}",
                            idx + 1,
                            truncate_chars(&queued.text, 120),
                            if editing { " (editing below)" } else { "" }
                        ),
                    )));
                row = row.child(
                    button(("fix-here-queue-edit", idx), "Edit")
                        .a11y_name(format!("Edit message {}", idx + 1))
                        .variant(ButtonVariant::Ghost)
                        .disabled(c.editing_queued.is_some())
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_edit, |this, cx| {
                                this.begin_queued_edit(&edit_id, cx);
                            });
                        }),
                );
                for (up, label, name, shown) in [
                    (true, "Up", "Move Up", idx > 0),
                    (false, "Down", "Move Down", idx + 1 < c.host_queue.len()),
                ] {
                    if !shown {
                        continue;
                    }
                    let ctrl_move = controller.clone();
                    let move_id = queued.run_id.clone();
                    row = row.child(
                        button(
                            (
                                if up {
                                    "fix-here-queue-up"
                                } else {
                                    "fix-here-queue-down"
                                },
                                idx,
                            ),
                            label,
                        )
                        .a11y_name(format!("{name}: message {}", idx + 1))
                        .variant(ButtonVariant::Ghost)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_move, |this, cx| {
                                this.move_queued_message(&move_id, up, cx);
                            });
                        }),
                    );
                }
                if busy {
                    row = row.child(
                        button(("fix-here-queue-steer", idx), "Steer Now")
                            .a11y_name(format!("Steer Now: message {}", idx + 1))
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_promote, |this, cx| {
                                    this.steer_with_queued_message(&promote_id, cx);
                                });
                            }),
                    );
                }
                row = row.child(
                    button(("fix-here-queue-cancel", idx), "Cancel")
                        .a11y_name(format!("Cancel message {}", idx + 1))
                        .variant(ButtonVariant::Ghost)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_cancel, |this, cx| {
                                this.cancel_queued_message(&cancel_id, cx);
                            });
                        }),
                );
                queue_card = queue_card.child(row);
            }
            transcript = transcript.child(queue_card);
        }

        let ctrl_drop = controller.clone();
        let mut column = div()
            .id("fix-here-chat")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_drop_files(move |ev: &DropFilesEvent, _, app| {
                let paths = ev.paths.clone();
                app.update_entity(&ctrl_drop, |this, cx| this.attach_files(paths, cx));
            })
            .child(transcript);

        if let FixHereThreadState::Error(ref err) = c.status {
            column = column.child(banner(theme, theme.danger, err.clone()));
        }
        // With the questions listed, a wait that lists none is on something else: a permission
        // approval, which the agent host takes only in its own window.
        let waits_on_approval = c.status == FixHereThreadState::WaitingForInput
            && c.has_capability(|caps| caps.questions)
            && c.pending_requests.is_empty()
            && c.details.pending_request_count > 0;
        if !c.pending_approvals.is_empty() {
            column = column.child(banner(
                theme,
                theme.warning,
                "The agent is waiting for your permission. Answer it above.",
            ));
        } else if waits_on_approval {
            let where_to = match c.operator() {
                AgentConnection::Disconnected => {
                    format!("Answer it in {transport_name}, or turn on approvals here in Settings.")
                }
                AgentConnection::Connected => {
                    format!("It is not listed here yet. {transport_name} shows it too.")
                }
                AgentConnection::NotNeeded => {
                    format!("{transport_name} takes approvals in its own window.")
                }
            };
            column = column.child(banner(
                theme,
                theme.warning,
                format!("The agent is waiting for a permission approval. {where_to}"),
            ));
            if let Some(url) = c.thread_link.clone() {
                column = column.child(
                    div().flex().flex_row().child(
                        button(
                            "fix-here-open-approval",
                            format!("Approve in {transport_name}"),
                        )
                        .variant(ButtonVariant::Primary)
                        .on_click(move |_, _, app| {
                            app.open_url(&url);
                        }),
                    ),
                );
            }
        } else if c.status == FixHereThreadState::WaitingForInput {
            let waiting = match c.details.pending_request_count {
                0 | 1 => {
                    "The agent is waiting for your reply. Your next message answers it.".to_string()
                }
                n => format!(
                    "The agent is waiting on {n} requests. Your next message answers the first."
                ),
            };
            column = column.child(banner(theme, theme.warning, waiting));
        }
        if c.details.read_only {
            let mut row = div()
                .id("fix-here-read-only")
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().child(muted_line(
                    theme,
                    "A subagent's thread. You can read it; its parent takes the messages.",
                )));
            if c.details.parent_thread_id.is_some() {
                let ctrl_parent = controller.clone();
                row = row.child(
                    button("fix-here-parent-thread-btn", "Back to Parent Thread")
                        .variant(ButtonVariant::Secondary)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_parent, |this, cx| {
                                this.open_parent_thread(cx);
                            });
                        }),
                );
            }
            column = column.child(row);
        }
        if !c.details.background_tasks.is_empty() {
            let name_of = |task: &AgentBackgroundTask| {
                if task.description.is_empty() {
                    task.kind.clone()
                } else {
                    format!("{} ({})", task.description, task.kind)
                }
            };
            let tasks = c
                .details
                .background_tasks
                .iter()
                .map(name_of)
                .collect::<Vec<_>>()
                .join(", ");
            let mut row = div()
                .id("fix-here-background-tasks")
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(muted_line(theme, format!("Background tasks: {tasks}")));
            // A task that runs in its own thread can be opened and read here.
            for (idx, task) in c.details.background_tasks.iter().enumerate() {
                let Some(child) = task.child_thread_id.clone() else {
                    continue;
                };
                let ctrl_child = controller.clone();
                let label = if task.description.is_empty() {
                    format!("View {} {}", task.kind, idx + 1)
                } else {
                    format!("View: {}", truncate_chars(&task.description, 40))
                };
                row = row.child(
                    button(("fix-here-task-view", idx), label)
                        .variant(ButtonVariant::Ghost)
                        .on_click(move |_, _, app| {
                            let child = child.clone();
                            app.update_entity(&ctrl_child, |this, cx| {
                                this.attach_thread(child, cx);
                            });
                        }),
                );
            }
            column = column.child(row);
        }
        if busy && c.thread_id.is_some() {
            let hint = if c.has_capability(|caps| caps.queue_while_busy) {
                "The agent is working. A message you send now runs as its next turn."
            } else {
                "The agent is working. A message you send now goes out when it finishes."
            };
            column = column.child(muted_line(theme, hint));
            if !c.has_capability(|caps| caps.interrupt) {
                if c.connection() == AgentConnection::Disconnected {
                    column = column.child(muted_line(
                        theme,
                        format!(
                            "To stop this run from here, connect to {transport_name} in Settings."
                        ),
                    ));
                } else if c.thread_link.is_some() {
                    column = column.child(muted_line(
                        theme,
                        format!("To stop this run, open the thread in {transport_name}."),
                    ));
                }
            }
        }

        // Keep shortcuts available on subsequent selections without taking
        // transcript space in the compact dialog.
        if c.expanded && !fresh && !c.details.read_only && c.editing_queued.is_none() {
            column = column.child(c.prompt_starters());
        }

        // Attachments: chips with a remove button, then the pick and copy actions.
        let ctrl_pick = controller.clone();
        let ctrl_copy_all = controller.clone();
        let mut tools = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (idx, path) in c.attachments.iter().enumerate() {
            let ctrl_remove = controller.clone();
            let name = if c.target_snapshot.as_ref() == Some(path) {
                "preview".to_string()
            } else {
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string())
            };
            tools = tools.child(
                button(
                    ("fix-here-attachment", idx),
                    format!("Remove {}", truncate_chars(&name, 28)),
                )
                .variant(ButtonVariant::Secondary)
                .on_click(move |_, _, app| {
                    app.update_entity(&ctrl_remove, |this, cx| this.remove_attachment(idx, cx));
                }),
            );
        }
        tools = tools.child(
            button("fix-here-attach-btn", "Attach Files…")
                .variant(ButtonVariant::Ghost)
                .on_click(move |_, win, app| {
                    app.update_entity(&ctrl_pick, |this, cx| this.pick_attachments(win, cx));
                }),
        );
        if !messages.is_empty() {
            tools = tools.child(
                button("fix-here-copy-transcript", "Copy Transcript")
                    .variant(ButtonVariant::Ghost)
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_copy_all, |this, cx| this.copy_transcript(cx));
                    }),
            );
        }
        if c.thread_id.is_some()
            && !c.details.read_only
            && c.editing_queued.is_none()
            && c.has_capability(|caps| caps.send_modes)
        {
            let ctrl_fresh = controller.clone();
            tools = tools.child(
                checkbox(
                    "fix-here-fresh-context",
                    "Clear the agent's context before the next message",
                    c.fresh_context,
                )
                .on_change(move |checked, _, app| {
                    app.update_entity(&ctrl_fresh, |this, cx| {
                        this.set_fresh_context(checked, cx);
                    });
                }),
            );
        }
        column = column.child(tools.text_size(px(12.)));

        column
            .child(
                text_area(&c.composer)
                    .rows(match (c.expanded, fresh, c.target_snapshot.is_some()) {
                        (true, true, true) => ((height - 420.) / 16.).clamp(7., 18.) as usize,
                        (true, _, _) => 7,
                        (_, true, _) => 5,
                        _ => 3,
                    })
                    .w_full()
                    .p(px(8.0))
                    .rounded(theme.radius_md)
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .text_color(theme.text)
                    .text_size(px(13.0)),
            )
            .into_any_element()
    }

    /// The thread's activity log: messages, tool calls and notices, oldest first.
    fn render_activity_tab(controller: &Entity<Self>, theme: &Theme, cx: &App) -> AnyElement {
        let c = controller.read(cx);
        let mut panel = div()
            .id("fix-here-activity-panel")
            .w_full()
            .h(px(PANEL_HEIGHT + 60.0))
            .overflow_y_scroll()
            .track_scroll(&c.activity_scroll)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(10.0))
            .rounded(theme.radius_md)
            .bg(theme.background)
            .border_1()
            .border_color(theme.border);
        // Checkpoints mark saved file states and carry no text worth a row.
        let shown: Vec<_> = c
            .activity
            .iter()
            .filter(|item| item.kind != "checkpoint")
            .collect();
        if c.activity_earlier.is_some() {
            let ctrl_earlier = controller.clone();
            panel = panel.child(
                div().flex().flex_row().child(
                    button("fix-here-activity-earlier", "Show Earlier Activity")
                        .variant(ButtonVariant::Ghost)
                        .disabled(c.activity_loading)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_earlier, |this, cx| {
                                this.load_earlier_activity(cx);
                            });
                        }),
                ),
            );
        }
        if shown.is_empty() {
            panel = panel.child(muted_line(
                theme,
                if c.thread_id.is_some() {
                    "Nothing has happened in this thread yet."
                } else {
                    "Start a thread to see what the agent does."
                },
            ));
        }
        for item in shown {
            let kind = match item.kind.as_str() {
                "assistant_message" => "Agent".to_string(),
                "user_message" => "You".to_string(),
                "system_notice" => "Notice".to_string(),
                other => other.replace('_', " "),
            };
            let head = match item.status.as_str() {
                "" | "completed" => kind,
                status => format!("{kind} · {}", status.replace('_', " ")),
            };
            let full = c.full_activity_text(item.position);
            let body = match (&item.title, full.unwrap_or(&item.text).trim()) {
                (Some(title), "") => title.clone(),
                (Some(title), text) => format!("{title}\n{text}"),
                (None, text) => text.to_string(),
            };
            let long = item.truncated || body.chars().count() > ACTIVITY_PREVIEW_CHARS;
            let shown_body = match full {
                Some(_) => body,
                None => truncate_chars(&body, ACTIVITY_PREVIEW_CHARS),
            };
            let mut entry = div()
                .id(("fix-here-activity", item.position as usize))
                .w_full()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(text_tone(theme, theme.accent, theme.background))
                        .child(TextElement::new(head.clone())),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(px(11.5))
                        .text_color(theme.text)
                        .child(TextElement::new(shown_body).break_words()),
                );
            if long {
                let ctrl_entry = controller.clone();
                let position = item.position;
                let open = full.is_some();
                let what = item.title.clone().unwrap_or(head);
                let label = if open { "Show Less" } else { "Show Full Entry" };
                entry = entry.child(
                    div().flex().flex_row().child(
                        button(("fix-here-activity-full", position as usize), label)
                            .variant(ButtonVariant::Ghost)
                            .a11y_name(format!("{label}: {}", truncate_chars(&what, 60)))
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_entry, |this, cx| {
                                    if open {
                                        this.show_less_of_activity_entry(position, cx);
                                    } else {
                                        this.show_full_activity_entry(position, cx);
                                    }
                                });
                            }),
                    ),
                );
            }
            panel = panel.child(entry);
        }
        div()
            .id("fix-here-activity")
            .w_full()
            .min_h(px(TAB_MIN_HEIGHT))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(muted_line(
                theme,
                format!("The latest {} entries, oldest first.", c.activity.len()),
            ))
            .child(panel)
            .into_any_element()
    }

    /// What changed in the checkout since the thread started.
    fn render_changes_tab(controller: &Entity<Self>, theme: &Theme, cx: &App) -> AnyElement {
        let c = controller.read(cx);
        let ctrl_refresh = controller.clone();
        let mut column = div()
            .id("fix-here-changes")
            .w_full()
            .min_h(px(TAB_MIN_HEIGHT))
            .flex()
            .flex_col()
            .gap(px(8.0));

        let summary = match (&c.patch_preview, c.patch_loading) {
            (_, true) => "Reading your changes…".to_string(),
            (Some(preview), false) if preview.has_changes() => format!(
                "{} file(s) changed, +{} / -{} lines in {}",
                preview.files_changed,
                preview.insertions,
                preview.deletions,
                preview.repo_dir.display()
            ),
            (Some(preview), false) => {
                format!("No changes in {}", preview.repo_dir.display())
            }
            (None, false) => format!("Changes in {}", c.changes_dir().display()),
        };
        let mut top_actions = div().flex().flex_row().items_center().gap(px(6.0)).child(
            button("fix-here-diff-btn", "Refresh Changes")
                .variant(ButtonVariant::Secondary)
                .disabled(c.patch_loading)
                .on_click(move |_, _, app| {
                    app.update_entity(&ctrl_refresh, |this, cx| {
                        this.inspect_local_fix_diff(cx);
                    });
                }),
        );
        if c.has_reloader() {
            let ctrl_reload = controller.clone();
            top_actions = top_actions.child(
                button("fix-here-apply-reload-btn", "Apply Changes")
                    .variant(ButtonVariant::Primary)
                    .disabled(c.reload_state.is_busy())
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_reload, |this, cx| {
                            this.trigger_reload(cx);
                        });
                    }),
            );
        }
        column = column.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .id("fix-here-changes-summary")
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .text_color(theme.text)
                        .child(TextElement::new(summary).break_words()),
                )
                .child(top_actions),
        );

        if let Some(preview) = c.patch_preview.as_ref().filter(|p| p.has_changes()) {
            let mut diff_view = div()
                .id("fix-here-diff")
                .w_full()
                .h(px(190.0))
                .overflow_y_scroll()
                .track_scroll(&c.changes_scroll)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(8.0))
                .rounded(theme.radius_md)
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
                .font_family("monospace")
                .text_size(px(11.0));
            if !preview.status_summary.trim().is_empty() {
                diff_view = diff_view.child(
                    div().w_full().pb(px(4.0)).text_color(theme.text).child(
                        TextElement::new(preview.status_summary.trim_end().to_string())
                            .break_words(),
                    ),
                );
            }
            let (segments, hidden) = diff_segments(&preview.diff, MAX_DIFF_LINES);
            for (kind, text) in segments {
                let color = match kind {
                    DiffLineKind::File => theme.text,
                    DiffLineKind::Hunk => theme.accent,
                    DiffLineKind::Added => theme.success,
                    DiffLineKind::Removed => theme.danger,
                    DiffLineKind::Context => theme.text_muted,
                };
                let mut segment =
                    div()
                        .w_full()
                        .text_color(text_tone(theme, color, theme.background));
                if kind == DiffLineKind::File {
                    segment = segment.pt(px(4.0)).font_weight(FontWeight::SEMIBOLD);
                }
                diff_view = diff_view.child(segment.child(TextElement::new(text).break_words()));
            }
            if hidden > 0 {
                diff_view = diff_view.child(muted_line(
                    theme,
                    format!("… {hidden} more lines. Open the checkout to see the rest."),
                ));
            }
            column = column.child(diff_view);
        }

        if let Some(ref err) = c.patch_error {
            column = column.child(
                div()
                    .text_size(px(11.0))
                    .text_color(text_tone(theme, theme.danger, theme.background))
                    .child(TextElement::new(err.clone()).break_words()),
            );
        }

        column.into_any_element()
    }

    /// The project's threads. Picking one continues it here.
    fn render_threads_tab(controller: &Entity<Self>, theme: &Theme, cx: &App) -> AnyElement {
        let c = controller.read(cx);
        let ctrl_refresh = controller.clone();
        let supported = c.capabilities.is_none_or(|caps| caps.list_threads);
        let heading = if c.threads_loading {
            "Loading threads…".to_string()
        } else {
            format!("Threads in {}", c.config.target_dir_for(c.scope).display())
        };
        let mut column = div()
            .id("fix-here-threads")
            .w_full()
            .min_h(px(TAB_MIN_HEIGHT))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .text_color(theme.text)
                            .child(TextElement::new(heading).break_words()),
                    )
                    .child(
                        button("fix-here-threads-refresh", "Refresh Threads")
                            .variant(ButtonVariant::Secondary)
                            .disabled(c.threads_loading || !supported)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_refresh, |this, cx| {
                                    this.refresh_threads(cx);
                                });
                            }),
                    ),
            );

        if !supported {
            return column
                .child(muted_line(
                    theme,
                    format!("{} can't list threads.", c.config.transport.name()),
                ))
                .into_any_element();
        }
        if let Some(ref err) = c.threads_error {
            column = column.child(banner(theme, theme.danger, err.clone()));
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut list = div()
            .id("fix-here-thread-list")
            .w_full()
            .h(px(PANEL_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&c.threads_scroll)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(8.0))
            .rounded(theme.radius_md)
            .bg(theme.background)
            .border_1()
            .border_color(theme.border);
        if c.threads.is_empty() && !c.threads_loading && c.threads_error.is_none() {
            list = list.child(muted_line(
                theme,
                "No threads in this project yet. Send a message in Chat to start one.",
            ));
        }
        for (idx, thread) in c.threads.iter().enumerate() {
            let is_current = c.thread_id.as_deref() == Some(thread.thread_id.as_str());
            let mut meta: Vec<String> = Vec::new();
            if is_current {
                meta.push("open here".to_string());
            }
            if thread.waiting_for_input {
                meta.push("needs your reply".to_string());
            } else if !thread.status.is_empty() {
                meta.push(thread.status.clone());
            }
            if thread.background_task_count > 0 {
                meta.push(format!("{} background", thread.background_task_count));
            }
            if let Some(model) = thread.model.as_ref() {
                meta.push(model.model.clone());
            }
            if let Some(age) = thread
                .updated_at
                .as_deref()
                .and_then(|at| relative_age(at, now))
            {
                meta.push(age);
            }
            let ctrl_open = controller.clone();
            let thread_id = thread.thread_id.clone();
            list = list.child(
                div()
                    .id(("fix-here-thread-row", idx))
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        button(("fix-here-thread", idx), truncate_chars(&thread.title, 46))
                            .variant(if is_current {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_open, |this, cx| {
                                    this.attach_thread(thread_id.clone(), cx);
                                });
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(TextElement::new(meta.join(" · "))),
                    ),
            );
        }
        column.child(list).into_any_element()
    }

    /// Model and options, the worktree switch for a new thread, and the thread's details.
    fn render_settings_tab(controller: &Entity<Self>, theme: &Theme, cx: &App) -> AnyElement {
        let c = controller.read(cx);
        let has_thread = c.thread_id.is_some();
        let can_configure = c.capabilities.is_none_or(|caps| caps.configure_model);
        let mut column = div()
            .id("fix-here-settings")
            .w_full()
            .min_h(px(TAB_MIN_HEIGHT))
            .flex()
            .flex_col()
            .gap(px(8.0));

        if c.config.vendored_gedk.is_some() {
            let ctrl = controller.clone();
            column = column.child(card(theme).child(section_title(theme,"Developer"))
                .child(checkbox("fix-here-developer-scope","Show GEDK source editing",c.developer_scope)
                    .on_change(move |enabled,_,app| {
                        ctrl.update(app,|this,cx| {
                            this.developer_scope = enabled;
                            cx.notify();
                        });
                    })));
        }
        if c.has_reloader() {
            let ctrl_auto = controller.clone();
            let auto_reload = c.auto_reload();
            column = column.child(
                card(theme)
                    .child(section_title(theme, "Live reload"))
                    .child(
                        checkbox(
                            "fix-here-auto-reload-cb",
                            "Apply fixes automatically when the agent finishes",
                            auto_reload,
                        )
                        .on_change(move |checked, _, app| {
                                app.update_entity(&ctrl_auto, |this, cx| {
                                    this.set_auto_reload(checked, cx);
                                });
                            }),
                    )
                    .child(muted_line(
                        theme,
                        "UI changes reload live without restarting. Changes to the host binary or gedk rebuild in the background and ask before restarting.",
                    )),
            );
        }

        // Connection: what the transport can do once the user approves it.
        let connection = c.connection();
        if connection != AgentConnection::NotNeeded {
            let transport_name = c.config.transport.name().to_string();
            let mut connection_card =
                card(theme).child(section_title(theme, format!("{transport_name} connection")));
            let mut actions = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            if c.connecting {
                let ctrl_cancel = controller.clone();
                connection_card = connection_card.child(muted_line(
                    theme,
                    format!(
                        "Approve this app in {transport_name}. The page opened in your browser."
                    ),
                ));
                if let Some(url) = c.connect_url.clone() {
                    actions = actions.child(
                        button("fix-here-connect-copy", "Copy Approval Link")
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, app| app.set_clipboard(&url)),
                    );
                }
                actions = actions.child(
                    button("fix-here-connect-cancel", "Cancel Connecting")
                        .variant(ButtonVariant::Secondary)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_cancel, |this, cx| this.cancel_connect(cx));
                        }),
                );
            } else if connection == AgentConnection::Connected {
                let ctrl_disconnect = controller.clone();
                connection_card = connection_card.child(muted_line(
                    theme,
                    "Connected. Stop, rename, archive, uploads, question choices, the queue and the activity log are on.",
                ));
                actions = actions.child(
                    button("fix-here-disconnect", "Disconnect")
                        .variant(ButtonVariant::Ghost)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_disconnect, |this, cx| {
                                this.disconnect_transport(cx);
                            });
                        }),
                );
            } else {
                let ctrl_connect = controller.clone();
                connection_card = connection_card.child(muted_line(
                    theme,
                    format!(
                        "Chat works now. Connect to stop a run, rename or archive the thread, upload attachments, answer questions by their choices, manage queued messages and read the activity log. You approve it once in {transport_name}."
                    ),
                ));
                actions = actions.child(
                    button("fix-here-connect", format!("Connect to {transport_name}"))
                        .variant(ButtonVariant::Primary)
                        .on_click(move |_, _, app| {
                            app.update_entity(&ctrl_connect, |this, cx| {
                                this.connect_transport(cx);
                            });
                        }),
                );
            }
            column = column.child(connection_card.child(actions));
        }

        // Approvals and modes: a session of its own, opened only when the user asks.
        let operator = c.operator();
        if operator != AgentConnection::NotNeeded {
            let transport_name = c.config.transport.name().to_string();
            let mut operator_card = card(theme).child(section_title(theme, "Approvals and modes"));
            let ctrl_operator = controller.clone();
            let action = if operator == AgentConnection::Connected {
                let until = c
                    .operator_expiry
                    .as_deref()
                    .and_then(|iso| iso.get(..16))
                    .map(|minute| {
                        format!(" It ends by itself at {} UTC.", minute.replace('T', " "))
                    })
                    .unwrap_or_default();
                operator_card = operator_card.child(muted_line(
                    theme,
                    format!(
                        "On. Permission approvals are answered in the chat, and Permissions below changes the running thread.{until}"
                    ),
                ));
                button("fix-here-operator-stop", "Stop Answering Approvals Here")
                    .variant(ButtonVariant::Ghost)
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_operator, |this, cx| {
                            this.stop_allowing_approvals(cx);
                        });
                    })
            } else {
                operator_card = operator_card.child(muted_line(
                    theme,
                    format!(
                        "Off. Turn it on to answer permission approvals here and to change the permission or plan mode of a running thread. It opens a {transport_name} session for this app that can read your threads and send them commands. The session ends by itself, or when you turn this off."
                    ),
                ));
                button("fix-here-operator-allow", "Answer Approvals Here")
                    .variant(ButtonVariant::Secondary)
                    .on_click(move |_, _, app| {
                        app.update_entity(&ctrl_operator, |this, cx| {
                            this.allow_approvals(cx);
                        });
                    })
            };
            let mut actions = div().flex().flex_row().items_center().gap(px(6.0));
            if c.operator_busy {
                actions = actions.child(muted_line(theme, "Working…"));
            } else {
                actions = actions.child(action);
            }
            column = column.child(operator_card.child(actions));
        }

        // Model
        let mut model_card = card(theme).child(section_title(theme, "Model"));
        let choices = c.model_choices();
        let shown = c.model_choice.as_ref().or(c.model.as_ref());
        let selected = shown.and_then(|m| choices.iter().position(|choice| choice.same_model(m)));
        if !can_configure && has_thread {
            let current = c
                .model
                .as_ref()
                .map(|m| m.label())
                .unwrap_or_else(|| "not reported".to_string());
            model_card = model_card.child(muted_line(
                theme,
                format!(
                    "{current}. {} can't change a thread's model.",
                    c.config.transport.name()
                ),
            ));
        } else if choices.is_empty() {
            model_card = model_card.child(muted_line(
                theme,
                "The project's default model is used. Models appear here once the project has threads.",
            ));
        } else {
            let ctrl_model = controller.clone();
            let picker_choices = choices.clone();
            let mut picker = select("fix-here-model", selected)
                .label("Model")
                .placeholder("Project default")
                .width(px(360.0))
                .disabled(c.model_busy)
                .on_change(move |index, _, app| {
                    if let Some(choice) = picker_choices.get(index).cloned() {
                        app.update_entity(&ctrl_model, |this, cx| this.choose_model(choice, cx));
                    }
                });
            for choice in &choices {
                picker = picker.option(SelectOption::new(
                    format!("{}/{}", choice.provider, choice.model),
                    choice.label(),
                ));
            }
            let ctrl_apply = controller.clone();
            // With the catalog, name the options this model takes instead of two examples.
            let options_hint = shown
                .and_then(|choice| c.model_offer(choice))
                .filter(|offer| !offer.options.is_empty())
                .map(|offer| {
                    let listed = offer
                        .options
                        .iter()
                        .map(|option| {
                            let values = option.values.join(" | ");
                            match option.default.as_deref() {
                                Some(default) => {
                                    format!("{}={values} (default {default})", option.id)
                                }
                                None => format!("{}={values}", option.id),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    format!("Options, as id=value pairs. This model takes: {listed}")
                })
                .unwrap_or_else(|| {
                    "Options, as id=value pairs (Claude: effort=high; Codex: reasoningEffort=high):"
                        .to_string()
                });
            model_card = model_card
                .child(picker)
                .child(muted_line(theme, options_hint))
                .child(
                    text_input(&c.options_input)
                        .w_full()
                        .p(px(6.0))
                        .rounded(theme.radius_sm)
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .text_size(px(12.0)),
                );
            if has_thread {
                model_card = model_card.child(
                    div().flex().flex_row().child(
                        button("fix-here-apply-model", "Change Model")
                            .variant(ButtonVariant::Secondary)
                            .disabled(c.model_busy)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_apply, |this, cx| {
                                    this.apply_model_choice(cx);
                                });
                            }),
                    ),
                );
            } else {
                model_card = model_card.child(muted_line(
                    theme,
                    "The model and options apply when the thread starts.",
                ));
            }
        }
        column = column.child(model_card);

        // Worktree (new threads only)
        if !has_thread && c.capabilities.is_none_or(|caps| caps.worktrees) {
            let ctrl_worktree = controller.clone();
            column = column.child(
                card(theme)
                    .child(section_title(theme, "Worktree"))
                    .child(
                        checkbox(
                            "fix-here-worktree",
                            "Run the next thread in a new git worktree",
                            c.use_worktree,
                        )
                        .on_change(move |checked, _, app| {
                            app.update_entity(&ctrl_worktree, |this, cx| {
                                this.set_use_worktree(checked, cx);
                            });
                        }),
                    )
                    .child(muted_line(
                        theme,
                        "The agent edits a copy based on your current branch. Your checkout stays as it is.",
                    )),
            );
        }

        // Permission and plan mode (new threads only)
        if !has_thread && c.has_capability(|caps| caps.start_modes) {
            let ctrl_mode = controller.clone();
            let ctrl_plan = controller.clone();
            let selected_mode = c
                .runtime_mode_choice
                .as_deref()
                .and_then(|mode| RUNTIME_MODES.iter().position(|(id, _)| *id == mode));
            let mut mode_picker = select("fix-here-runtime-mode", selected_mode)
                .label("Permissions")
                .placeholder("Project default")
                .width(px(360.0))
                .on_change(move |index, _, app| {
                    let mode = RUNTIME_MODES.get(index).map(|(id, _)| id.to_string());
                    app.update_entity(&ctrl_mode, |this, cx| {
                        this.set_runtime_mode_choice(mode, cx);
                    });
                });
            for (id, label) in RUNTIME_MODES {
                mode_picker = mode_picker.option(SelectOption::new(id, label));
            }
            column = column.child(
                card(theme)
                    .child(section_title(theme, "Permissions"))
                    .child(mode_picker)
                    .child(
                        checkbox(
                            "fix-here-plan-mode",
                            "Start in plan mode: the agent proposes a plan before it edits",
                            c.plan_mode,
                        )
                        .on_change(move |checked, _, app| {
                            app.update_entity(&ctrl_plan, |this, cx| {
                                this.set_plan_mode(checked, cx);
                            });
                        }),
                    )
                    .child(muted_line(
                        theme,
                        "Both apply when the thread starts and stay for its lifetime.",
                    )),
            );
        }

        // Permission and plan mode of the running thread
        if has_thread && !c.details.read_only && c.has_capability(|caps| caps.change_modes) {
            let ctrl_mode = controller.clone();
            let ctrl_plan = controller.clone();
            let selected_mode = c
                .details
                .runtime_mode
                .as_deref()
                .and_then(|mode| RUNTIME_MODES.iter().position(|(id, _)| *id == mode));
            let mut mode_picker = select("fix-here-thread-runtime-mode", selected_mode)
                .label("Permissions")
                .placeholder("Not reported")
                .width(px(360.0))
                .on_change(move |index, _, app| {
                    if let Some((mode, _)) = RUNTIME_MODES.get(index) {
                        app.update_entity(&ctrl_mode, |this, cx| {
                            this.set_thread_runtime_mode(mode, cx);
                        });
                    }
                });
            for (id, label) in RUNTIME_MODES {
                mode_picker = mode_picker.option(SelectOption::new(id, label));
            }
            column = column.child(
                card(theme)
                    .child(section_title(theme, "Permissions"))
                    .child(mode_picker)
                    .child(
                        checkbox(
                            "fix-here-thread-plan-mode",
                            "Plan mode: the agent proposes a plan before it edits",
                            c.details.interaction_mode.as_deref() == Some("plan"),
                        )
                        .on_change(move |checked, _, app| {
                            app.update_entity(&ctrl_plan, |this, cx| {
                                this.set_thread_plan_mode(checked, cx);
                            });
                        }),
                    )
                    .child(muted_line(theme, "Both change this thread now.")),
            );
        }

        // Title, archive and settle
        if has_thread
            && (c.has_capability(|caps| caps.rename) || c.has_capability(|caps| caps.organize))
        {
            let mut manage_card = card(theme).child(section_title(theme, "Manage thread"));
            if c.has_capability(|caps| caps.rename) {
                let ctrl_rename = controller.clone();
                let ctrl_regenerate = controller.clone();
                manage_card = manage_card
                    .child(
                        text_input(&c.title_input)
                            .w_full()
                            .p(px(6.0))
                            .rounded(theme.radius_sm)
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .text_color(theme.text)
                            .text_size(px(12.0)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                button("fix-here-rename", "Rename Thread")
                                    .variant(ButtonVariant::Secondary)
                                    .on_click(move |_, _, app| {
                                        app.update_entity(&ctrl_rename, |this, cx| {
                                            this.rename_thread(cx);
                                        });
                                    }),
                            )
                            .child(
                                button("fix-here-regenerate-title", "Regenerate Title")
                                    .variant(ButtonVariant::Ghost)
                                    .on_click(move |_, _, app| {
                                        app.update_entity(&ctrl_regenerate, |this, cx| {
                                            this.regenerate_title(cx);
                                        });
                                    }),
                            ),
                    );
            }
            if c.has_capability(|caps| caps.organize) {
                let ctrl_archive = controller.clone();
                let ctrl_settle = controller.clone();
                let (archive_label, archive_action) = if c.details.archived {
                    ("Unarchive Thread", AgentThreadAction::Unarchive)
                } else {
                    ("Archive Thread", AgentThreadAction::Archive)
                };
                let (settle_label, settle_action) = if c.details.settled {
                    ("Mark as Not Done", AgentThreadAction::Unsettle)
                } else {
                    ("Mark as Done", AgentThreadAction::Settle)
                };
                let pin = if c.details.pinned {
                    ("Unpin Thread", AgentThreadAction::Unpin)
                } else {
                    ("Pin Thread", AgentThreadAction::Pin)
                };
                let hour = std::time::Duration::from_secs(3_600);
                let mut more: Vec<(&str, &str, AgentThreadAction)> =
                    vec![("fix-here-pin", pin.0, pin.1)];
                if c.details.snoozed {
                    more.push((
                        "fix-here-unsnooze",
                        "Wake Thread",
                        AgentThreadAction::Unsnooze,
                    ));
                } else {
                    more.push((
                        "fix-here-snooze-hour",
                        "Snooze 1 Hour",
                        AgentThreadAction::Snooze(hour),
                    ));
                    more.push((
                        "fix-here-snooze-day",
                        "Snooze 1 Day",
                        AgentThreadAction::Snooze(hour * 24),
                    ));
                }
                more.push((
                    "fix-here-mark-unread",
                    "Mark as Unread",
                    AgentThreadAction::MarkUnread,
                ));
                let mut organize_row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(
                        button("fix-here-settle", settle_label)
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_settle, |this, cx| {
                                    this.organize_thread(settle_action, cx);
                                });
                            }),
                    )
                    .child(
                        button("fix-here-archive", archive_label)
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, app| {
                                app.update_entity(&ctrl_archive, |this, cx| {
                                    this.organize_thread(archive_action, cx);
                                });
                            }),
                    );
                for (id, label, action) in more {
                    let ctrl_more = controller.clone();
                    organize_row = organize_row.child(
                        button(id, label).variant(ButtonVariant::Ghost).on_click(
                            move |_, _, app| {
                                app.update_entity(&ctrl_more, |this, cx| {
                                    this.organize_thread(action, cx);
                                });
                            },
                        ),
                    );
                }
                manage_card = manage_card.child(organize_row);
            }
            column = column.child(manage_card);
        }

        // Thread details
        if let Some(ref tid) = c.thread_id {
            let details = &c.details;
            let mut rows: Vec<(String, String)> = vec![("Thread".to_string(), tid.clone())];
            if let Some(title) = details.title.clone() {
                rows.push(("Title".to_string(), title));
            }
            if let Some(model) = c.model.as_ref() {
                let options = model.options_text();
                rows.push((
                    "Model".to_string(),
                    if options.is_empty() {
                        model.label()
                    } else {
                        format!("{} ({options})", model.label())
                    },
                ));
            }
            if let Some(mode) = details.runtime_mode.clone() {
                rows.push(("Permissions".to_string(), mode));
            }
            if let Some(mode) = details.interaction_mode.clone() {
                rows.push(("Mode".to_string(), mode));
            }
            if let Some(branch) = details.branch.clone() {
                rows.push(("Branch".to_string(), branch));
            }
            if let Some(worktree) = details.worktree_path.as_ref() {
                rows.push(("Worktree".to_string(), worktree.display().to_string()));
            }
            let plural = |n: usize, one: &str, many: &str| {
                format!("{n} {}", if n == 1 { one } else { many })
            };
            rows.push((
                "Activity".to_string(),
                format!(
                    "{}, {}",
                    plural(details.run_count, "run", "runs"),
                    plural(details.item_count, "item", "items")
                ),
            ));
            if let Some(pr) = details.pull_request.clone() {
                rows.push(("Pull request".to_string(), pr));
            }
            let mut state: Vec<String> = Vec::new();
            if details.settled {
                state.push("done".to_string());
            }
            if details.archived {
                state.push("archived".to_string());
            }
            if details.pinned {
                state.push("pinned".to_string());
            }
            if details.snoozed {
                state.push(match details.snoozed_until.as_deref() {
                    Some(until) => format!("snoozed until {until}"),
                    None => "snoozed".to_string(),
                });
            }
            if !state.is_empty() {
                rows.push(("State".to_string(), state.join(", ")));
            }
            let mut details_card = card(theme).child(section_title(theme, "Thread"));
            for (label, value) in rows {
                details_card = details_card.child(muted_line(theme, format!("{label}: {value}")));
            }
            if let Some(url) = details
                .pull_request
                .clone()
                .filter(|pr| pr.starts_with("http"))
            {
                details_card = details_card.child(
                    div().flex().flex_row().child(
                        button("fix-here-open-pr", "Open Pull Request")
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, app| app.open_url(&url)),
                    ),
                );
            }
            column = column.child(details_card);
        }
        column.into_any_element()
    }
}
