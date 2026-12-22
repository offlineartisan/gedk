//! Tools presentation, shared by the supervised worker and native fallback.
use super::{
    css::{self, Ty},
    protocol::{click, Action, Emit, RailTab, Tools},
    theme::DeskPalette,
};
use gedk::{prelude::*, AnyElement};
use std::rc::Rc;

const ROW_H: f32 = 18.;
const TEXT: Ty = Ty::mono_ui(12., 1.5);
const SMALL: Ty = Ty::mono_ui(11., 1.5);

fn tab_button(
    tab: RailTab,
    current: RailTab,
    count: Option<usize>,
    p: DeskPalette,
    emit: &Emit,
) -> Div {
    let active = tab == current;
    let label = match count {
        Some(n) if n > 0 => format!("{} {n}", tab.label()),
        _ => tab.label().to_owned(),
    };
    css::press(
        format!("workbench-rail-{}", tab.label().to_lowercase()),
        tab.label(),
        click(emit, Action::Tab(tab)),
    )
    .a11y_role(AccessibilityRole::Tab)
    .a11y_selected(active)
    .h(px(32.0))
    .px(px(10.0))
    .pt(px(7.0))
    .flex_shrink_0()
    .text_color(if active { p.ink } else { p.ink_dim })
    .when(active, |d| d.border_b_1().border_color(p.accent))
    .hover(move |s| s.text_color(p.ink))
    .focus(move |s| s.bg(p.surface_hover))
    .child(css::line_in(TEXT.bold(), label))
}

fn small_button(
    id: String,
    name: String,
    label: &'static str,
    p: DeskPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    css::press(id, name, on_click)
        .border_1()
        .border_color(p.border_strong)
        .px(px(8.0))
        .py(px(2.0))
        .flex_shrink_0()
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.border_color(p.accent))
        .child(css::line(SMALL, p.accent, label))
}

fn render_problems(model: &Tools, p: DeskPalette, emit: &Emit) -> Div {
    let errors = model.errors;
    let warnings = model.count - errors;
    let mut list = div().flex().flex_col().w_full();
    if model.count == 0 {
        let copy = if model.last_ok.is_none() {
            "Problems from the next build show here."
        } else if model.last_ok == Some(false) {
            "The build failed before the compiler said why. The Log has cargo's output."
        } else {
            "No problems in the last build."
        };
        return list.child(div().p(px(12.0)).child(css::text(TEXT, p.ink_dim, copy)));
    }
    let summary = match (errors, warnings) {
        (e, 0) => format!("{e} {}", if e == 1 { "error" } else { "errors" }),
        (0, w) => format!("{w} {}", if w == 1 { "warning" } else { "warnings" }),
        (e, w) => format!(
            "{e} {} · {w} {}",
            if e == 1 { "error" } else { "errors" },
            if w == 1 { "warning" } else { "warnings" }
        ),
    };
    let mut header = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .child(css::ellipsized(TEXT, p.ink_dim, summary)),
        );
    if errors > 0 {
        header = header.child(small_button(
            "workbench-ask-build".into(),
            "Ask an agent to fix the build".into(),
            "Ask agent",
            p,
            click(emit, Action::AskBuild),
        ));
    }
    list = list.child(header);
    let hidden = model.count - model.problems.len();
    for d in &model.problems {
        let i = d.index;
        let is_selected = model.selected == Some(i);
        let (mark, tone) = if d.error {
            ("✕", p.error)
        } else {
            ("!", p.warn)
        };
        let name = d.name.clone();
        let row = css::press(
            format!("workbench-problem-{i}"),
            name,
            click(emit, Action::Select(i)),
        )
        .a11y_role(AccessibilityRole::ListItem)
        .a11y_selected(is_selected)
        .flex()
        .flex_row()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(4.0))
        .when(is_selected, |r| r.bg(p.surface_selected))
        .hover(move |s| s.bg(p.surface_hover))
        .child(
            div()
                .w(px(10.0))
                .flex_shrink_0()
                .child(css::line(TEXT, tone, mark)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .child(css::text(TEXT, p.ink, d.message.clone()))
                .when_some(d.location.clone(), |c, loc| {
                    c.child(css::ellipsized(SMALL, p.ink_muted, loc))
                }),
        );
        list = list.child(row);
        if let Some(rendered) = &d.detail {
            let has_file = d.location.is_some();
            let mut actions = div().flex().flex_row().gap(px(8.0)).pb(px(8.0));
            if has_file {
                actions = actions.child(small_button(
                    format!("workbench-problem-open-{i}"),
                    format!("Open {}", d.location.as_deref().unwrap_or_default()),
                    "Open",
                    p,
                    click(emit, Action::Open(i)),
                ));
            }
            actions = actions.child(small_button(
                format!("workbench-problem-ask-{i}"),
                "Ask an agent about this problem".into(),
                "Ask agent",
                p,
                click(emit, Action::Ask(i)),
            ));
            // Compiler output is laid out in columns (the gutter, the carets under a span), so
            // its lines keep their width and scroll sideways rather than wrap.
            let width = rendered.lines().map(|l| l.chars().count()).max().unwrap_or(0) as f32 * 7.;
            let mut text = div().font_features(FontFeatures(std::sync::Arc::new(vec![("liga".into(),0),("calt".into(),0),("clig".into(),0)]))).flex().flex_col().flex_shrink_0().w(px(width)).pb(px(12.0));
            for line in rendered.lines() {
                text = text.child(css::line(SMALL, p.ink_dim, line.to_owned()));
            }
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .px(px(12.0))
                    .pb(px(10.0))
                    .bg(p.surface)
                    .child(actions)
                    .child(
                        div()
                            .id(format!("workbench-problem-text-{i}"))
                            .w_full().min_w(px(0.)).overflow_x_scroll()
                            .child(text),
                    ),
            );
        }
    }
    if hidden > 0 {
        list = list.child(div().px(px(12.0)).py(px(6.0)).child(css::text(
            SMALL,
            p.ink_muted,
            format!("{hidden} more problems. Fixing the first ones often clears them."),
        )));
    }
    list
}

fn render_log(model: &Tools, p: DeskPalette, scroll: &ScrollHandle) -> AnyElement {
    let rows = Rc::clone(&model.log);
    if rows.is_empty() {
        return div()
            .px(px(12.0))
            .py(px(8.0))
            .child(css::text(
                TEXT,
                p.ink_dim,
                "The module's output shows here.",
            ))
            .into_any_element();
    }
    uniform_list("workbench-log", rows.len(), move |range, _, _| {
        range
            .map(|i| {
                let (rule, text) = &rows[i];
                let color = if *rule { p.ink_muted } else { p.ink };
                div()
                    .h(px(ROW_H))
                    .px(px(12.0))
                    .child(css::clipped(SMALL, color, text.clone()))
            })
            .collect()
    })
    .item_height(px(ROW_H))
    .track_scroll(scroll)
    .flex_1()
    .min_h(px(0.0))
    .into_any_element()
}

fn render_inspect(model: &Tools, p: DeskPalette, scroll: &ScrollHandle, emit: &Emit) -> AnyElement {
    let mut list = div().id("workbench-inspect").flex_1().min_h(px(0.)).overflow_y_scroll().track_scroll(scroll).flex().flex_col();
    for (i,(label,value)) in model.inspect.iter().enumerate() {
        let detail = model.detail.as_ref().filter(|(l,_)|l == label);
        let row = css::press(format!("inspect-{i}"),format!("Inspect {label}"),click(emit,Action::InspectRow(i)))
            .flex().flex_row().flex_shrink_0().px(px(10.)).py(px(4.)).gap(px(6.))
            .a11y_expanded(detail.is_some()).a11y_tooltip(value.clone())
            .hover(move |s|s.bg(p.surface_hover))
            .child(div().w(px(122.)).flex_shrink_0().child(css::ellipsized(SMALL,p.ink_muted,label.clone())))
            .child(div().flex_1().min_w(px(0.)).child(css::ellipsized(SMALL,p.ink,value.clone())));
        list = list.child(row);
        if let Some((_,full)) = detail {
            list=list.child(div().flex().flex_col().flex_shrink_0().gap(px(6.)).p(px(10.)).bg(p.surface)
                .child(css::text(SMALL,p.ink,full.clone()))
                .child(small_button(format!("copy-inspect-{i}"),format!("Copy {label}"),"Copy value",p,click(emit,Action::CopyInspect(i)))));
        }
    }
    list.into_any_element()
}

/// Draws the rail.
pub(super) fn render(model: &Tools, p: DeskPalette, scroll: &ScrollHandle, emit: &Emit) -> Div {
    let current = model.tab;
    let problem_count = model.count;
    let tabs = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .px(px(4.0))
        .border_b_1()
        .border_color(p.border)
        .a11y_role(AccessibilityRole::TabBar)
        .child(tab_button(
            RailTab::Problems,
            current,
            Some(problem_count),
            p,
            emit,
        ))
        .child(tab_button(RailTab::Log, current, None, p, emit))
        .child(tab_button(RailTab::Inspect, current, None, p, emit));
    let body = match current {
        RailTab::Problems => div()
            .id("workbench-problems")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(scroll)
            .child(render_problems(model, p, emit))
            .into_any_element(),
        RailTab::Log => render_log(model, p, scroll),
        RailTab::Inspect => render_inspect(model, p, scroll,emit),
    };
    div()
        .id("workbench-rail")
        .size_full()
        .flex()
        .flex_col()
        .bg(p.ground)
        .border_l_1()
        .border_color(p.border)
        .a11y_role(AccessibilityRole::Region)
        .a11y_name("Build details")
        .child(tabs)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .a11y_role(AccessibilityRole::TabPanel)
                .a11y_name(current.label())
                .child(body),
        )
}

pub(super) fn scroll_key(scroll: &ScrollHandle, key: &str) -> bool {
    let page = (scroll.viewport_size().height.0 * 0.875).max(80.0);
    let delta = match key {
        "pageup" => -page,
        "pagedown" => page,
        "up" => -48.,
        "down" => 48.,
        "home" => {
            scroll.scroll_to_top();
            return true;
        }
        "end" => {
            scroll.scroll_to_bottom();
            return true;
        }
        _ => return false,
    };
    scroll.scroll_by(point(px(0.), px(delta)));
    true
}
