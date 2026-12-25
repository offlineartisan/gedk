//! Top strip & system metrics presentation, shared by the supervised worker and native fallback.
use super::{
    css::{self, Ty},
    protocol::{click, Action, Emit, MetricsSnapshot, StripMenu, StripModel, StripTone},
    theme::DeskPalette,
};
use gedk::{prelude::*, AnyElement};
use std::{cell::Cell, rc::Rc};

pub const STRIP_H: f32 = 40.0;
pub const RUN_W: f32 = 304.0;
pub const RUN_H: f32 = 28.0;
const LABEL: Ty = Ty::mono_ui(12., 1.5);
/// The most room the names of an app and its view take.
const APP_NAME_W: f32 = 180.;
const VIEW_NAME_W: f32 = 160.;

/// Returns the app and view names the strip has room for. Below these widths the controls need
/// all of it, and the chat names both anyway.
fn names(model: &StripModel) -> (&str, Option<&str>) {
    let needs = if model.has_selected && model.single_row {
        1280.
    } else {
        900.
    };
    if model.width < needs {
        return ("Apps", None);
    }
    (
        model.app_name.as_deref().unwrap_or("Apps"),
        model.editing.as_deref(),
    )
}

/// Returns how much wider the names make the strip than a button that just says "Apps".
#[allow(dead_code)]
pub fn names_width(model: &StripModel) -> f32 {
    let wide = |s: &str| s.chars().count() as f32 * LABEL.mono_advance();
    let (app, view) = names(model);
    (wide(app).min(APP_NAME_W) - wide("Apps")).max(0.)
        + view.map_or(0., |v| wide(v).min(VIEW_NAME_W) + 24.)
}

const CHAT_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill-rule="evenodd" d="M1 1h14v1H1zM1 14h14v1H1zM1 2h1v12H1zM14 2h1v12h-1zM3 3h3v10H3z"/></svg>"#;
const TOOLS_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill-rule="evenodd" d="M1 1h14v1H1zM1 14h14v1H1zM1 2h1v12H1zM14 2h1v12h-1zM10 3h3v10h-3z"/></svg>"#;

fn menu_click(emit: &Emit, menu: StripMenu) -> impl Fn(&ClickEvent, &mut Window, &mut App) {
    let emit = emit.clone();
    move |_, window, app| {
        let (left, top, right, bottom) = window
            .current_dispatch_bounds()
            .map(|b| {
                (
                    b.origin.x.0,
                    b.origin.y.0,
                    b.origin.x.0 + b.size.width.0,
                    b.origin.y.0 + b.size.height.0,
                )
            })
            .unwrap_or((0., 0., 0., STRIP_H));
        emit(
            Action::StripMenu {
                menu,
                left,
                top,
                right,
                bottom,
            },
            window,
            app,
        );
    }
}

fn panel_toggle(left: bool, open: bool, p: DeskPalette, emit: &Emit) -> Div {
    let (id, name, icon, tip, action) = if left {
        (
            "workbench-chat-toggle",
            "Chat",
            CHAT_ICON,
            "Show or hide chat (N to focus)",
            Action::StripToggleChat,
        )
    } else {
        (
            "workbench-tools-toggle",
            "Tools",
            TOOLS_ICON,
            "Show or hide Problems, Log and Inspect",
            Action::StripToggleTools,
        )
    };
    let color = if open { p.accent } else { p.ink_dim };
    css::press(id, name, click(emit, action))
        .a11y_expanded(open)
        .a11y_tooltip(tip)
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(7.))
        .h(px(28.))
        .px(px(7.))
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.bg(p.surface_hover))
        .child(css::icon16(icon, color))
        .child(css::line(LABEL.bold(), color, name))
}

fn render_metrics(m: MetricsSnapshot, p: DeskPalette) -> Div {
    let mut row = div()
        .id("workbench-metrics")
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(16.))
        .a11y_tooltip("System CPU, busiest GPU, RAM in use and Workbench frames per second");
    for (label, value) in [
        ("CPU", m.cpu),
        ("GPU", m.gpu),
        ("RAM", m.ram),
        ("FPS", m.fps),
    ] {
        let text = match value {
            None => "—".to_owned(),
            Some(n) if label == "FPS" => n.to_string(),
            Some(n) => format!("{n}%"),
        };
        row = row.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(css::line(LABEL, p.ink_dim, label))
                .child(
                    div()
                        .w(px(32.))
                        .flex()
                        .justify_end()
                        .child(css::line(LABEL, p.ink, text)),
                ),
        );
    }
    row
}

pub fn render(
    model: &StripModel,
    p: DeskPalette,
    emit: &Emit,
    run_slot: Option<AnyElement>,
    run_slot_cell: Option<Rc<Cell<Option<(f32, f32)>>>>,
) -> Div {
    let menu = model.menu;
    let (app_name, view_name) = names(model);
    let chat_btn = panel_toggle(true, model.chat_open, p, emit);
    let tools_btn = panel_toggle(false, model.tools_open, p, emit)
        .when(!model.tools_open && model.errors > 0, |d| {
            d.child(div().bg(p.error).rounded(px(7.)).px(px(5.)).child(css::line(LABEL.bold(),p.ground,model.errors.to_string())))
        });

    let actions_btn = css::press(
        "workbench-actions-picker",
        "Actions",
        menu_click(emit, StripMenu::Actions),
    )
    .a11y_expanded(menu == Some(StripMenu::Actions))
    .a11y_tooltip("Sandbox, BEAM, and export actions")
    .flex()
    .flex_row()
    .items_center()
    .gap(px(4.0))
    .h(px(28.0))
    .px(px(8.0))
    .when(menu == Some(StripMenu::Actions), |d| {
        d.bg(p.surface_selected)
    })
    .hover(move |s| s.bg(p.surface_hover))
    .focus(move |s| s.bg(p.surface_hover))
    .child(css::line(LABEL.bold(), p.ink, "Actions"))
    .child(css::icon16(css::ICON_PAN_DOWN, p.ink_dim));

    let apps_btn = css::press(
        "workbench-apps-picker",
        "Apps",
        menu_click(emit, StripMenu::Apps),
    )
    .a11y_expanded(menu == Some(StripMenu::Apps))
    .a11y_tooltip("Switch to an app or put one back on the canvas")
    .flex()
    .flex_row()
    .items_center()
    .gap(px(4.0))
    .h(px(28.0))
    .px(px(8.0))
    .when(menu == Some(StripMenu::Apps), |d| d.bg(p.surface_selected))
    .hover(move |s| s.bg(p.surface_hover))
    .focus(move |s| s.bg(p.surface_hover))
    .child(
        div()
            .max_w(px(APP_NAME_W))
            .child(css::ellipsized(LABEL.bold(), p.ink, app_name)),
    )
    .child(css::icon16(css::ICON_PAN_DOWN, p.ink_dim));

    let mut strip = div()
        .id("workbench-strip")
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .w_full()
        .h(px(STRIP_H))
        .px(px(8.0))
        .gap(px(6.0))
        .bg(p.ground)
        .border_b_1()
        .border_color(p.border)
        .child(chat_btn)
        .child(actions_btn)
        .child(apps_btn)
        .when_some(view_name.map(str::to_owned), |d, view| {
            d.child(css::line(LABEL, p.ink_muted, "/").flex_shrink_0())
                .child(
                    div()
                        .max_w(px(VIEW_NAME_W))
                        .flex_shrink_0()
                        .child(css::ellipsized(LABEL.bold(), p.accent, view)),
                )
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .px(px(6.0))
                .a11y_live(true)
                .when_some(model.status.clone(), |d, (s, tone)| {
                    let color = match tone {
                        StripTone::Calm => p.ink_dim,
                        StripTone::Warn => p.warn,
                        StripTone::Error => p.error,
                    };
                    d.child(css::ellipsized(LABEL, color, s))
                }),
        );

    if let Some(m) = model.metrics {
        strip = strip
            .child(render_metrics(m, p))
            .child(div().flex_1().min_w(px(0.)));
    }

    let mut second_row = None;
    if model.has_selected {
        let preset_btn = css::press(
            "workbench-preset-picker",
            "Choose preview size",
            menu_click(emit, StripMenu::Preset),
        )
        .a11y_expanded(menu == Some(StripMenu::Preset))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .h(px(28.0))
        .px(px(8.0))
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.bg(p.surface_hover))
        .child(css::line(LABEL, p.ink, model.preset_label.clone()))
        .child(css::icon16(css::ICON_PAN_DOWN, p.ink_dim));

        let scale_btn = css::press(
            "workbench-scale-picker",
            "Choose preview scale",
            menu_click(emit, StripMenu::Scale),
        )
        .a11y_expanded(menu == Some(StripMenu::Scale))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .h(px(28.0))
        .px(px(8.0))
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.bg(p.surface_hover))
        .child(css::line(LABEL, p.ink, model.scale_label.clone()))
        .child(css::icon16(css::ICON_PAN_DOWN, p.ink_dim));

        let run_el: AnyElement = match run_slot {
            Some(el) => el,
            None => {
                let emit_slot = emit.clone();
                canvas(move |bounds, window, app| {
                    let pos = (bounds.origin.x.0.round(), bounds.origin.y.0.round());
                    if let Some(cell) = &run_slot_cell {
                        if cell.get() != Some(pos) {
                            cell.set(Some(pos));
                            emit_slot(Action::StripRunSlot { x: pos.0, y: pos.1 }, window, app);
                        }
                    }
                })
                .w(px(RUN_W))
                .h(px(RUN_H))
                .flex_shrink_0()
                .into_any_element()
            }
        };

        let controls = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(px(6.0))
            .child(preset_btn)
            .child(scale_btn)
            .child(run_el);

        if !model.single_row {
            second_row = Some(
                controls
                    .w_full()
                    .h(px(STRIP_H))
                    .px(px(8.0))
                    .bg(p.ground)
                    .border_b_1()
                    .border_color(p.border),
            );
        } else {
            strip = strip.child(controls);
        }
    }

    let import_btn = css::press(
        "workbench-import-folder",
        "Import folder",
        menu_click(emit, StripMenu::Import),
    )
    .a11y_expanded(menu == Some(StripMenu::Import))
    .a11y_tooltip("Import a Cargo project folder (I)")
    .flex_shrink_0()
    .h(px(28.0))
    .px(px(8.0))
    .pt(px(5.0))
    .when(menu == Some(StripMenu::Import), |d| {
        d.bg(p.surface_selected)
    })
    .hover(move |s| s.bg(p.surface_hover))
    .focus(move |s| s.bg(p.surface_hover))
    .child(css::line(LABEL, p.ink_dim, "Import folder"));

    let zoom_btn = css::press(
        "workbench-zoom-picker",
        "Zoom",
        menu_click(emit, StripMenu::Zoom),
    )
    .a11y_expanded(menu == Some(StripMenu::Zoom))
    .a11y_tooltip("Canvas zoom (0 Fit all, 1 100%)")
    .flex()
    .flex_row()
    .items_center()
    .gap(px(4.0))
    .h(px(28.0))
    .px(px(8.0))
    .when(menu == Some(StripMenu::Zoom), |d| d.bg(p.surface_selected))
    .hover(move |s| s.bg(p.surface_hover))
    .focus(move |s| s.bg(p.surface_hover))
    .child(css::line(LABEL, p.ink, model.zoom_pct.clone()))
    .child(css::icon16(css::ICON_PAN_DOWN, p.ink_dim));

    let strip = strip.child(import_btn).child(zoom_btn).child(tools_btn);

    if let Some(controls) = second_row {
        div()
            .flex()
            .flex_col()
            .w_full()
            .flex_shrink_0()
            .child(strip)
            .child(controls)
    } else {
        strip
    }
}
