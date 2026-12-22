//! Canvas HUD (dock, options/places panel, shortcuts help and minimap),
//! shared by the supervised worker and native fallback.
use super::{
    css::{self, Ty},
    protocol::{
        click, Action, CanvasEditorModel, CanvasHudModel, CanvasPanel, CanvasPlaceKind, Emit,
        MinimapModel,
    },
    theme::DeskPalette,
};
use gedk::prelude::*;

const LABEL: Ty = Ty::mono_ui(12., 1.5);
const SMALL: Ty = Ty::mono_ui(11., 1.5);
const DOCK_W: f32 = 168.;
#[allow(dead_code)]
const DOCK_H: f32 = 38.;
const HUD_GAP: f32 = 6.;
const MAP_W: f32 = 184.;
const MAP_H: f32 = 112.;

pub const SHORTCUTS: &[(&str, &str)] = &[
    ("Select frames", "Drag background"),
    ("Add or toggle", "Shift / Ctrl / Cmd"),
    ("Select all", "Ctrl / Cmd + A"),
    ("Move", "Drag title bar"),
    ("Nudge 8 / 24", "Arrows / Shift"),
    ("Cancel / clear", "Esc"),
    ("Remove", "Del / Backspace"),
    ("Undo", "Ctrl / Cmd + Z"),
    ("Redo", "Ctrl/Cmd + Shift + Z"),
    ("Pan", "Space / middle drag"),
    ("Zoom", "Ctrl / Cmd + scroll"),
    ("Fit all", "0 / Shift + 1"),
    ("Actual size", "1"),
    ("Fit selection", "2"),
    ("Canvas options", "C"),
    ("Minimap", "M"),
    ("Shortcuts", "?"),
    ("New app", "N"),
    ("Import folder", "I"),
];

#[allow(dead_code)]
pub fn hud_size(model: &CanvasHudModel) -> (f32, f32) {
    if let Some(kind) = model.panel {
        let w = (model.vp_w - 24.).min(310.).max(DOCK_W);
        let max_panel_h = (model.vp_h - 70.).max(60.);
        let content_h = match kind {
            CanvasPanel::Help => 20. + 30. + SHORTCUTS.len() as f32 * 24.,
            CanvasPanel::Places => {
                let mut h = 20. + 30. + 3. * 30.;
                if let Some(edit) = &model.editor {
                    h += 5. + 34. + if edit.error.is_some() { 18. } else { 0. } + 30. + 8.;
                } else {
                    h += 2. * (6. + 4. + 30.);
                    if !model.has_selection {
                        h += 18.;
                    }
                    h += (model.sections.len() + model.views.len()) as f32 * 30. + 8.;
                }
                h
            }
        };
        let panel_h = content_h.min(max_panel_h);
        (w, panel_h + HUD_GAP + DOCK_H)
    } else if model.map.is_some() {
        (MAP_W + 2., MAP_H + 2. + HUD_GAP + DOCK_H)
    } else {
        (DOCK_W, DOCK_H)
    }
}

fn alpha(c: Rgba, a: f32) -> Rgba {
    Rgba { a, ..c }
}

fn paint_outline(
    window: &mut Window,
    origin: Point<Pixels>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    c: Rgba,
) {
    let ox = origin.x.0 + x;
    let oy = origin.y.0 + y;
    for (rx, ry, rw, rh) in [
        (ox, oy, w, 1.),
        (ox, oy + h - 1., w, 1.),
        (ox, oy, 1., h),
        (ox + w - 1., oy, 1., h),
    ] {
        window.paint_quad(fill(
            Bounds::new(point(px(rx), px(ry)), size(px(rw.max(0.)), px(rh.max(0.)))),
            c,
        ));
    }
}

fn surface(id: &'static str, p: DeskPalette) -> Div {
    div()
        .id(id)
        .flex()
        .bg(p.surface)
        .border_1()
        .border_color(p.border_strong)
        .rounded(px(7.))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, w, _| w.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, w, _| w.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, w, _| w.stop_propagation())
        .on_mouse_move(|_, w, _| w.stop_propagation())
        .on_scroll_wheel(|_, w, _| w.stop_propagation())
}

fn control(
    id: impl Into<String>,
    name: impl Into<String>,
    enabled: bool,
    p: DeskPalette,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    css::press_enabled(id, name, enabled, handler)
        .flex()
        .flex_shrink_0()
        .h(px(30.))
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .when(enabled, |d| {
            d.hover(move |s| s.bg(p.surface_hover))
                .focus(move |s| s.bg(p.surface_selected))
        })
}

fn render_panel(
    model: &CanvasHudModel,
    kind: CanvasPanel,
    p: DeskPalette,
    scroll: &ScrollHandle,
    editor_input: Option<&Entity<TextInputState>>,
    editor_text: &str,
    editor_focused: bool,
    emit: &Emit,
) -> Div {
    let help = kind == CanvasPanel::Help;
    let w = (model.vp_w - 24.).min(310.).max(DOCK_W);
    let shell = surface("canvas-options", p).w(px(w));
    let mut list = div()
        .id(if help {
            "canvas-key-list"
        } else {
            "canvas-place-list"
        })
        .flex()
        .w_full()
        .max_h(px((model.vp_h - 70.).max(60.)))
        .flex_col()
        .p(px(9.))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .child(css::line(
                    LABEL.bold(),
                    p.ink,
                    if help { "Canvas shortcuts" } else { "Canvas" },
                ))
                .child(
                    control(
                        "canvas-close",
                        "Close canvas panel",
                        true,
                        p,
                        click(emit, Action::CanvasClosePanel),
                    )
                    .w(px(30.))
                    .child(css::line(LABEL, p.ink_dim, "×")),
                ),
        );

    if help {
        for &(label, keys) in SHORTCUTS {
            list = list.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .h(px(24.))
                    .items_center()
                    .justify_between()
                    .pr(px(6.))
                    .child(css::line(SMALL, p.ink_dim, label))
                    .child(css::line(SMALL, p.ink, keys)),
            );
        }
        return shell.child(list);
    }

    for (id, label, active, action) in [
        (
            "grid",
            "Snap to grid",
            model.grid_snap,
            Action::CanvasToggleGrid,
        ),
        (
            "guides",
            "Alignment guides",
            model.guides,
            Action::CanvasToggleGuides,
        ),
        ("map", "Minimap", model.minimap, Action::CanvasToggleMinimap),
    ] {
        list = list.child(
            control(
                format!("canvas-opt-{id}"),
                label,
                true,
                p,
                click(emit, action),
            )
            .justify_between()
            .a11y_checked(active)
            .px(px(4.))
            .child(css::line(LABEL, p.ink, label))
            .child(css::line(
                SMALL.bold(),
                if active { p.accent } else { p.ink_muted },
                if active { "On" } else { "Off" },
            )),
        );
    }

    if let Some(edit) = &model.editor {
        return render_editor(
            shell,
            list,
            edit,
            p,
            editor_input,
            editor_text,
            editor_focused,
            emit,
        );
    }

    for (kind, title, add, names) in [
        (
            CanvasPlaceKind::Section,
            "Sections",
            "New section",
            &model.sections,
        ),
        (
            CanvasPlaceKind::View,
            "Saved views",
            "Save view",
            &model.views,
        ),
    ] {
        let enabled = matches!(kind, CanvasPlaceKind::View) || model.has_selection;
        list = list.child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .mt(px(6.))
                .pt(px(4.))
                .border_t_1()
                .border_color(p.border)
                .child(css::line(LABEL.bold(), p.ink, title))
                .child(
                    control(
                        format!("add-{title}"),
                        add,
                        enabled,
                        p,
                        click(emit, Action::CanvasStartPlace(kind)),
                    )
                    .px(px(5.))
                    .child(css::line(
                        SMALL,
                        if enabled { p.accent } else { p.ink_muted },
                        format!("+ {add}"),
                    )),
                ),
        );
        if !enabled {
            list = list.child(css::line(
                SMALL,
                p.ink_dim,
                "Select frames to make a section.",
            ));
        }
        for (i, name) in names.iter().enumerate() {
            let id = format!("recall-{title}-{i}");
            let recall = control(
                id,
                format!("Go to {name}"),
                true,
                p,
                click(emit, Action::CanvasRecallPlace(kind, i)),
            )
            .flex_1()
            .min_w(px(0.))
            .px(px(4.))
            .a11y_tooltip(name.clone())
            .child(css::ellipsized(LABEL, p.ink, name.clone()));
            let remove = control(
                format!("delete-{title}-{i}"),
                format!("Delete {name}"),
                true,
                p,
                click(emit, Action::CanvasDeletePlace(kind, i)),
            )
            .w(px(30.))
            .child(css::line(LABEL, p.ink_dim, "×"));
            list = list.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .child(recall)
                    .child(remove),
            );
        }
    }
    shell.child(list)
}

#[allow(clippy::too_many_arguments)]
fn render_editor(
    shell: Div,
    mut list: Div,
    edit: &CanvasEditorModel,
    p: DeskPalette,
    editor_input: Option<&Entity<TextInputState>>,
    editor_text: &str,
    editor_focused: bool,
    emit: &Emit,
) -> Div {
    let label = match edit.kind {
        CanvasPlaceKind::Section => "Section name",
        CanvasPlaceKind::View => "View name",
    };
    if let Some(input) = editor_input {
        let mut field = div()
            .relative()
            .flex()
            .items_center()
            .w_full()
            .h(px(32.))
            .bg(p.ground)
            .border_1()
            .border_color(if editor_focused {
                p.accent
            } else {
                p.border_strong
            })
            .child(
                text_input(input)
                    .w_full()
                    .h_full()
                    .px(px(8.))
                    .text_size(px(12.))
                    .text_color(p.ink)
                    .caret_color(p.accent),
            );
        if editor_text.is_empty() {
            field = field.child(div().absolute().left(px(8.)).top(px(7.)).child(css::line(
                LABEL,
                p.ink_muted,
                label,
            )));
        }
        list = list.child(div().mt(px(5.)).flex_shrink_0().child(field));
    }
    if let Some(err) = &edit.error {
        list = list.child(css::line(SMALL, p.error, err.clone()));
    }
    let save_text = editor_text.to_owned();
    let emit_save = emit.clone();
    list = list.child(
        div()
            .flex()
            .flex_shrink_0()
            .justify_between()
            .child(
                control(
                    "canvas-cancel",
                    "Cancel",
                    true,
                    p,
                    click(emit, Action::CanvasCancelPlace),
                )
                .px(px(8.))
                .child(css::line(LABEL, p.ink_dim, "Cancel")),
            )
            .child(
                control(
                    "canvas-save",
                    "Save",
                    !editor_text.trim().is_empty(),
                    p,
                    move |_, win, app| {
                        emit_save(Action::CanvasSavePlace(save_text.clone()), win, app);
                    },
                )
                .px(px(8.))
                .child(css::line(
                    LABEL.bold(),
                    if editor_text.trim().is_empty() {
                        p.ink_muted
                    } else {
                        p.accent
                    },
                    "Save",
                )),
            ),
    );
    shell.child(list)
}

fn render_minimap(map: &MinimapModel, p: DeskPalette, emit: &Emit) -> Div {
    let vp = map.viewport;
    let mut min_x = vp[0];
    let mut min_y = vp[1];
    let mut max_x = vp[0] + vp[2];
    let mut max_y = vp[1] + vp[3];
    for &(r, _) in &map.frames {
        min_x = min_x.min(r[0]);
        min_y = min_y.min(r[1]);
        max_x = max_x.max(r[0] + r[2]);
        max_y = max_y.max(r[1] + r[3]);
    }
    let world_w = (max_x - min_x).max(1.);
    let world_h = (max_y - min_y).max(1.);
    let cx_world = min_x + world_w * 0.5;
    let cy_world = min_y + world_h * 0.5;
    let scale = ((MAP_W - 16.) / world_w).min((MAP_H - 16.) / world_h);
    let ox = MAP_W * 0.5 - cx_world * scale;
    let oy = MAP_H * 0.5 - cy_world * scale;
    let frames = map.frames.clone();
    let canvas_el = canvas(move |bounds, win, _| {
        let project = |r: [f32; 4]| {
            (
                ox + r[0] * scale,
                oy + r[1] * scale,
                (r[2] * scale).max(2.),
                (r[3] * scale).max(2.),
            )
        };
        for &(r, selected) in &frames {
            let (x, y, w, h) = project(r);
            win.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                    size(px(w), px(h)),
                ),
                if selected { p.accent } else { p.ink_muted },
            ));
        }
        let (vx, vy, vw, vh) = project(vp);
        win.paint_quad(fill(
            Bounds::new(
                point(bounds.origin.x + px(vx), bounds.origin.y + px(vy)),
                size(px(vw), px(vh)),
            ),
            alpha(p.accent, 0.13),
        ));
        paint_outline(win, bounds.origin, vx, vy, vw, vh, p.ink);
    })
    .w(px(MAP_W))
    .h(px(MAP_H));

    let emit_pan = emit.clone();
    surface("canvas-map", p).child(
        css::press(
            "map-navigate",
            "Center canvas here",
            move |e: &ClickEvent, win, app| {
                let Some(b) = win.current_dispatch_bounds() else {
                    return;
                };
                let x = (e.position.x.0 - b.origin.x.0 - ox) / scale;
                let y = (e.position.y.0 - b.origin.y.0 - oy) / scale;
                emit_pan(Action::CanvasPanTo { x, y }, win, app);
            },
        )
        .child(canvas_el),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    model: &CanvasHudModel,
    p: DeskPalette,
    scroll: &ScrollHandle,
    editor_input: Option<&Entity<TextInputState>>,
    editor_text: &str,
    editor_focused: bool,
    emit: &Emit,
) -> Div {
    let mut dock = surface("canvas-dock", p).p(px(3.)).items_center();
    for (action, name, label, active) in [
        (
            Action::CanvasToggleTools,
            "Canvas options",
            "Canvas",
            model.panel == Some(CanvasPanel::Places),
        ),
        (
            Action::CanvasToggleMinimap,
            "Toggle minimap",
            "Map",
            model.minimap,
        ),
        (
            Action::CanvasToggleHelp,
            "Canvas shortcuts",
            "?",
            model.panel == Some(CanvasPanel::Help),
        ),
    ] {
        dock = dock.child(
            control(format!("dock-{label}"), name, true, p, click(emit, action))
                .px(px(8.))
                .min_w(px(30.))
                .a11y_selected(active)
                .when(active, |d| d.bg(p.surface_selected))
                .child(css::line(
                    LABEL,
                    if active { p.accent } else { p.ink },
                    label,
                )),
        );
    }

    let mut root = div()
        .size_full()
        .flex()
        .flex_col()
        .items_end()
        .justify_end()
        .gap(px(HUD_GAP));
    if let Some(kind) = model.panel {
        root = root.child(render_panel(
            model,
            kind,
            p,
            scroll,
            editor_input,
            editor_text,
            editor_focused,
            emit,
        ));
    } else if let Some(map) = &model.map {
        root = root.child(render_minimap(map, p, emit));
    }
    root.child(dock)
}
