//! Floating multi-selection toolbar presentation, shared by the supervised worker and native fallback.
use super::{
    css::{self, Ty},
    protocol::{click, Action, ArrangeKind, Emit, SelectionModel},
    theme::DeskPalette,
};
use gedk::prelude::*;

const SMALL: Ty = Ty::mono_ui(11., 1.5);

pub const ACTIONS: [(ArrangeKind, &str); 9] = [
    (ArrangeKind::Left, "Align left"),
    (ArrangeKind::Center, "Align horizontal centers"),
    (ArrangeKind::Right, "Align right"),
    (ArrangeKind::Top, "Align top"),
    (ArrangeKind::Middle, "Align vertical centers"),
    (ArrangeKind::Bottom, "Align bottom"),
    (ArrangeKind::Horizontal, "Distribute horizontally"),
    (ArrangeKind::Vertical, "Distribute vertically"),
    (ArrangeKind::Grid, "Tidy into grid"),
];

pub fn toolbar_size(narrow: bool) -> (f32, f32) {
    if narrow {
        (284., 68.)
    } else {
        (450., 38.)
    }
}

/// Draw the same two frames against the indicated axis for all six alignments.
pub fn symbol(action: ArrangeKind, ink: Rgba) -> impl IntoElement {
    use ArrangeKind::*;
    canvas(move |bounds, win, _| {
        let transpose = matches!(action, Top | Middle | Bottom | Vertical);
        let mut rect = |x: f32, y: f32, w: f32, h: f32| {
            let (x, y, w, h) = if transpose {
                (y, x, h, w)
            } else {
                (x, y, w, h)
            };
            win.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                    size(px(w), px(h)),
                ),
                ink,
            ));
        };
        match action {
            Grid => {
                for x in [1., 9.] {
                    for y in [1., 9.] {
                        rect(x, y, 6., 6.);
                    }
                }
            }
            Horizontal | Vertical => {
                rect(1., 1., 1., 14.);
                rect(5., 3., 2., 10.);
                rect(9., 5., 2., 6.);
                rect(14., 1., 1., 14.);
            }
            _ => {
                let (axis, a, b) = match action {
                    Left | Top => (1., 3., 3.),
                    Right | Bottom => (14., 2., 6.),
                    _ => (7., 2., 4.),
                };
                rect(axis, 0., 1., 16.);
                rect(a, 3., 11., 4.);
                rect(b, 9., 7., 4.);
            }
        }
    })
    .w(px(16.))
    .h(px(16.))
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

fn icons(count: usize, p: DeskPalette, emit: &Emit) -> Div {
    let mut row = div().flex().items_center().flex_shrink_0();
    for &(action, name) in &ACTIONS {
        let key = format!("bar-{action:?}");
        let enabled = count >= action.minimum();
        let tip = if enabled {
            name.to_owned()
        } else {
            format!("{name} (select 3 or more)")
        };
        let b = control(
            key,
            name,
            enabled,
            p,
            click(emit, Action::SelectionArrange(action)),
        )
        .w(px(30.))
        .a11y_tooltip(tip)
        .child(symbol(action, if enabled { p.ink } else { p.ink_muted }));
        row = row.child(b);
    }
    row
}

pub fn render(model: &SelectionModel, p: DeskPalette, emit: &Emit) -> Div {
    let (width, _) = toolbar_size(model.narrow);
    let count = model.count;
    let caption = if count < 100 {
        format!("{count} selected")
    } else {
        format!("{count} frames")
    };
    let info = css::line(SMALL.bold(), p.accent, caption).px(px(4.));
    let buttons = div()
        .flex()
        .items_center()
        .child(
            control(
                "selection-fit",
                "Fit selection",
                true,
                p,
                click(emit, Action::SelectionFit),
            )
            .px(px(7.))
            .child(css::line(SMALL, p.ink, "Fit")),
        )
        .child(
            control(
                "selection-remove",
                format!("Take {count} frames off the canvas"),
                true,
                p,
                click(emit, Action::SelectionRemove),
            )
            .px(px(6.))
            .child(css::line(SMALL, p.error, "Remove")),
        );

    let row = div()
        .id("selection-toolbar")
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
        .p(px(3.))
        .w(px(width))
        .items_center()
        .justify_between()
        .a11y_role(AccessibilityRole::Region)
        .a11y_name("Selection tools");

    if model.narrow {
        row.flex_col().child(icons(count, p, emit)).child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(info)
                .child(buttons),
        )
    } else {
        row.child(info).child(icons(count, p, emit)).child(buttons)
    }
}
