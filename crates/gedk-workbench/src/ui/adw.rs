//! Native tooltips, popovers, alerts, toasts, entries and drop-downs.
//! The desk keeps its toolkit layout and takes paint from the active theme.

use std::cell::RefCell;
use std::rc::Rc;
use crate::clock::Instant;
use std::time::Duration;

use gedk::prelude::*;

use super::theme;
use super::css::{self, Align, Flow, Para, Span, Ty};

/// libadwaita's named colours for one colour scheme.
#[derive(Debug, Clone, Copy)]
pub struct Adw {
    pub is_dark: bool,
    /// `--popover-bg-color`, also `--dialog-bg-color`.
    pub popover_bg: Rgba,
    /// `--popover-fg-color` and `--dialog-fg-color`.
    pub fg: Rgba,
    /// The 1px outline of an in-window dialog sheet.
    pub dialog_outline: Rgba,
    /// The shade an open dialog lays over the window.
    pub dimming: Rgba,
    /// `--accent-bg-color`.
    pub accent_bg: Rgba,
    /// `--destructive-color`: the destructive red brought to a lightness that reads on the
    /// scheme's surfaces.
    pub destructive_ink: Rgba,
    /// A destructive response at rest: 15% of the unclamped destructive colour on a sheet.
    pub destructive_fill: Rgba,
}

impl Adw {
    pub fn new(is_dark: bool) -> Self {
        let p = theme::DeskPalette::for_scheme(is_dark);
        Self {
            is_dark: p.is_dark,
            popover_bg: p.surface,
            fg: p.ink,
            dialog_outline: p.border_strong,
            dimming: black().opacity(if p.is_dark { 0.5 } else { 0.14 }),
            accent_bg: p.accent,
            destructive_ink: p.error,
            destructive_fill: p.ground,
        }
    }

    /// `alpha(currentColor, a)` for a widget whose text colour is `--popover-fg-color`.
    pub fn fg_alpha(&self, a: f32) -> Rgba {
        Rgba { a: self.fg.a * a, ..self.fg }
    }
}

/// `alpha(color, a)`.
pub fn alpha(color: Rgba, a: f32) -> Rgba {
    Rgba { a: color.a * a, ..color }
}

// ---------------------------------------------------------------------------------------------
// Tooltips
// ---------------------------------------------------------------------------------------------

/// GTK waits this long after the pointer comes to rest on a widget.
const TOOLTIP_DELAY: Duration = Duration::from_millis(500);
/// After a tooltip was up, the next widget's tooltip follows this quickly ("browse mode"),
/// for as long as the pointer keeps finding tooltips within `BROWSE_WINDOW`.
const TOOLTIP_BROWSE_DELAY: Duration = Duration::from_millis(60);
const BROWSE_WINDOW: Duration = Duration::from_millis(500);
/// `gtk_label_set_max_width_chars(label, 50)` on the tooltip's label.
const TOOLTIP_MAX_CHARS: usize = 50;
/// The window's own type: a tooltip is a child of the window node and inherits it.
const TOOLTIP_TY: Ty = Ty::mono_ui(14.0, 1.5);

/// GTK anchors a tooltip that belongs to a whole web view to the pointer: to a box the size of
/// the cursor with its corner on the hotspot.
const CURSOR_SIZE: f32 = 16.0;

#[derive(Default)]
struct TipState {
    /// Key, text and anchor of the control under the pointer: the control's bounds, or for a
    /// tooltip in a web page the cursor's box where the pointer last moved before it showed.
    hovered: Option<(String, String, Bounds<Pixels>)>,
    /// The tooltip under `hovered` goes under the pointer, and has not been placed yet.
    unplaced: bool,
    /// The delay before the tooltip shows is running.
    pending: bool,
    shown: bool,
    /// A press or a key hides the tooltip until the pointer leaves the control.
    dismissed: bool,
    token: u64,
    timer: Option<Subscription>,
    last_hidden: Option<Instant>,
}

thread_local! {
    static TIP: RefCell<TipState> = RefCell::new(TipState::default());
}

/// Gives `el` a GTK tooltip. `key` names the control; `el` needs an `.id()` so the toolkit
/// tracks its hover state.
pub fn tooltip(el: Div, key: impl Into<String>, text: impl Into<String>) -> Div {
    watch(el, key.into(), text.into(), false)
}

/// The tooltip a web page gave an element with `title`: WebKit hands it to the view's GTK
/// tooltip, which GTK places under the pointer rather than under the element. `el` needs an
/// `.id()`, as for [`tooltip`].
pub fn page_tooltip(el: Div, key: impl Into<String>, text: impl Into<String>) -> Div {
    watch(el, key.into(), text.into(), true)
}

fn watch(el: Div, key: String, text: String, at_pointer: bool) -> Div {
    let leave_key = key.clone();
    el.on_hover(move |hovered, window, _| {
        if hovered {
            return;
        }
        TIP.with(|t| {
            let mut t = t.borrow_mut();
            if t.hovered.as_ref().is_some_and(|(k, _, _)| *k == leave_key) {
                if t.shown {
                    t.last_hidden = Some(Instant::now());
                }
                t.hovered = None;
                t.pending = false;
                t.shown = false;
                t.dismissed = false;
                t.timer = None;
                t.token = t.token.wrapping_add(1);
            }
        });
        window.mark_dirty();
    })
    // The toolkit knows a control's bounds while it delivers a pointer motion to it, not
    // while it reports the hover change, so the first motion over the control is the entry.
    .on_mouse_move(move |ev: &MouseMoveEvent, window, app| {
        let bounds = if at_pointer {
            Bounds { origin: ev.position, size: size(px(CURSOR_SIZE), px(CURSOR_SIZE)) }
        } else {
            let Some(bounds) = window.current_dispatch_bounds() else {
                return;
            };
            bounds
        };
        let mut hid = false;
        let entered = TIP.with(|t| {
            let mut t = t.borrow_mut();
            if t.hovered.as_ref().is_some_and(|(k, _, _)| *k == key) {
                if !at_pointer || t.dismissed {
                    return None;
                }
                // Over a web page a motion takes the tooltip down, and the motion after that
                // starts the delay again: it shows where the pointer then comes to rest.
                if t.shown {
                    t.shown = false;
                    t.timer = None;
                    t.token = t.token.wrapping_add(1);
                    hid = true;
                    return None;
                }
                if t.pending {
                    return None;
                }
                t.token = t.token.wrapping_add(1);
                t.unplaced = true;
                t.pending = true;
                return Some((t.token, TOOLTIP_DELAY));
            }
            t.token = t.token.wrapping_add(1);
            let browsing = t.shown
                || t.last_hidden.is_some_and(|at| at.elapsed() < BROWSE_WINDOW);
            t.hovered = Some((key.clone(), text.clone(), bounds));
            t.unplaced = at_pointer;
            t.pending = true;
            t.shown = false;
            t.dismissed = false;
            Some((t.token, if browsing { TOOLTIP_BROWSE_DELAY } else { TOOLTIP_DELAY }))
        });
        if hid {
            window.mark_dirty();
        }
        let Some((token, delay)) = entered else {
            return;
        };
        let timer = app.after(delay, move |app| {
            let show = TIP.with(|t| {
                let mut t = t.borrow_mut();
                if t.token != token || t.dismissed || t.hovered.is_none() {
                    return false;
                }
                t.pending = false;
                t.shown = true;
                true
            });
            if show {
                app.mark_needs_redraw();
            }
        });
        TIP.with(|t| t.borrow_mut().timer = Some(timer));
    })
}

/// Hides the tooltip that is up, as GTK does on a button press, a key press and a scroll.
/// Returns whether one was showing.
pub fn dismiss_tooltip() -> bool {
    TIP.with(|t| {
        let mut t = t.borrow_mut();
        let was = t.shown;
        if was {
            t.last_hidden = Some(Instant::now());
        }
        t.shown = false;
        t.pending = false;
        t.dismissed = t.hovered.is_some();
        t.timer = None;
        was
    })
}

/// The tooltip that is up, placed in window coordinates: an element for the window's root,
/// which must be `relative` and as large as the viewport.
///
/// `tooltip.background` is `RGB(0 0 6 / 80%)` with white text and 6px 10px of padding, inside
/// a 1px ring of 10% white. GTK centres it under its widget, 4px away, and slides it back
/// into the window.
pub fn tooltip_layer(viewport: Size<Pixels>, pointer: Point<Pixels>) -> Option<Div> {
    let (text, anchor) = TIP.with(|t| {
        let mut t = t.borrow_mut();
        if !t.shown {
            return None;
        }
        // A tooltip under the pointer goes where the pointer is when it first shows, and
        // stays there.
        let place = std::mem::take(&mut t.unplaced);
        let (_, text, bounds) = t.hovered.as_mut()?;
        if place {
            *bounds = Bounds { origin: pointer, size: size(px(CURSOR_SIZE), px(CURSOR_SIZE)) };
        }
        Some((text.clone(), *bounds))
    })?;
    let t = theme::current();
    let [background, foreground] = t.tooltip;
    let advance = TOOLTIP_TY.mono_advance().max(TOOLTIP_TY.px()*0.6);
    let (chars, lines) = wrapped_extent(&text, TOOLTIP_MAX_CHARS);
    let label_w = (chars as f32 * advance).ceil();
    let w = (label_w + 22.0).min(viewport.width.0);
    let centre = anchor.origin.x.0 + anchor.size.width.0 / 2.0;
    let x = (centre - w / 2.0).floor().min(viewport.width.0 - w).max(0.0);
    let below = anchor.origin.y.0 + anchor.size.height.0 + 4.0;
    // Only the choice of side needs the height, so the rounded line box is close enough.
    let h = lines as f32 * TOOLTIP_TY.line_px() + 14.0;
    let bubble = div()
        .absolute()
        .left(px(x))
        .w(px(w))
        .border_1()
        .border_color(t.desk.border_strong)
        .rounded(t.kit.radius_lg)
        .child(
            div()
                .w(px(w - 2.0))
                .bg(background).rounded(t.kit.radius_lg)
                .px(px(10.0))
                .py(px(6.0))
                .child(css::text(TOOLTIP_TY, foreground, text)),
        );
    Some(if below + h <= viewport.height.0 {
        bubble.top(px(below))
    } else {
        bubble.bottom(px(viewport.height.0 - anchor.origin.y.0 + 4.0))
    })
}

/// Greedy line breaking at spaces for a fixed-pitch paragraph, `max` characters to a line:
/// the character count of the longest line, and the number of lines.
fn wrapped_extent(text: &str, max: usize) -> (usize, usize) {
    let (mut longest, mut lines) = (0, 0);
    for para in text.split('\n') {
        let mut len = 0;
        lines += 1;
        for word in para.split(' ') {
            let w = word.chars().count();
            if len > 0 && len + 1 + w > max {
                longest = longest.max(len);
                lines += 1;
                len = w;
            } else {
                len += if len > 0 { 1 + w } else { w };
            }
        }
        longest = longest.max(len);
    }
    (longest, lines)
}

// ---------------------------------------------------------------------------------------------
// Popovers
// ---------------------------------------------------------------------------------------------

/// The arrow of a popover that opens below its button: eleven rows widening by a pixel a
/// side from a two-pixel tip, each row ending in a half-covered pixel, as GTK's shader
/// antialiases a 45° edge. `centre` is the x the arrow points at, `top` the tip's row.
pub fn popover_arrow(centre: f32, top: f32, color: Rgba) -> Vec<Div> {
    let half = alpha(color, 0.5);
    let mut rows = Vec::with_capacity(11);
    for i in 0..11 {
        let reach = (i + 1) as f32;
        rows.push(
            div()
                .absolute()
                .left(px(centre - reach - 1.0))
                .top(px(top + i as f32))
                .h(px(1.0))
                .flex()
                .flex_row()
                .child(div().w(px(1.0)).h(px(1.0)).bg(half))
                .child(div().w(px(reach * 2.0)).h(px(1.0)).bg(color))
                .child(div().w(px(1.0)).h(px(1.0)).bg(half)),
        );
    }
    rows
}

/// One line centred across its box as Pango centres it: half the room, in 1/1024 px.
fn centred_line(ty: Ty, color: Rgba, text: impl Into<String>) -> Div {
    let text = text.into();
    div()
        .w_full()
        .flex()
        .flex_col()
        .a11y_role(AccessibilityRole::StaticText)
        .a11y_name(text.clone())
        .child(
            Para::new(ty, vec![Span::new(ty, text).color(color)])
                .flow(Flow::Line)
                .align(Align::Center),
        )
}

/// A centred, wrapped paragraph: the heading and the body of an alert dialog.
pub fn centred(ty: Ty, color: Rgba, text: impl Into<String>) -> Para {
    Para::new(ty, vec![Span::new(ty, text).color(color)]).flow(Flow::Wrap).align(Align::Center)
}

// ---------------------------------------------------------------------------------------------
// Alert dialogs
// ---------------------------------------------------------------------------------------------

/// The window's own type, which a dialog's labels inherit.
const DIALOG_TY: Ty = Ty::mono_ui(14.0, 1.5);
/// `.title-2 { font-size: 136% }` of 14px. The type layer sets whole-pixel faces, so the
/// 19px face is spread back to the 11.42px pitch.
const TITLE_2: Ty = Ty::mono_ui(19.04, 1.5).bold().tracking(0.024 / 19.04);
/// `.title-4 { font-size: 118% }`, which an alert takes when its heading is too wide: the
/// 17px face drawn back to the 9.91px pitch.
const TITLE_4: Ty = Ty::mono_ui(16.52, 1.5).bold().tracking(-0.288 / 16.52);
/// `.body { line-height: 140% }` is a line pitch of 140% of the font size.
const BODY_PITCH: f32 = 19.6;
/// `dialog.alert .message-area > * { padding-left: 24px; padding-right: 24px }` and
/// `.response-area { padding: 24px }`.
const ALERT_PAD: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Plain,
    Suggested,
    Destructive,
}

pub struct Response {
    pub id: &'static str,
    pub label: &'static str,
    pub appearance: Appearance,
    pub enabled: bool,
    pub on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
}

/// The extra child of an alert: its element, the width it asks for and its height.
pub struct Extra {
    pub element: Div,
    pub width: f32,
    pub height: f32,
    /// A layer over the sheet (an open drop-down list), placed from the extra child's
    /// top-left corner.
    pub overlay: Option<(Div, f32, f32)>,
}

pub struct Alert {
    pub id: &'static str,
    pub heading: String,
    pub body: String,
    pub extra: Option<Extra>,
    pub responses: Vec<Response>,
}

fn wrap_words(text: &str, max: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split(' ') {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > max {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    lines.push(cur);
    lines
}

/// An `AdwAlertDialog` over the window: the shade, and the sheet centred in it.
///
/// The sheet is as wide as its responses or its extra child ask (never under 300px), and
/// its message area stacks 32px of padding, the heading, 10px, the body, 18px, the extra
/// child and 9px; the response area adds 12px, the 48px buttons and 24px.
pub fn alert_dialog(adw: &Adw, viewport: Size<Pixels>, alert: Alert) -> Div {
    let advance = DIALOG_TY.mono_advance();
    let label_w = |s: &str| (s.chars().count() as f32 * advance).ceil();
    let n = alert.responses.len().max(1) as f32;
    // `.response-area > button { padding: 10px 20px }`, all as wide as the widest.
    let button_w = alert.responses.iter().map(|r| label_w(r.label) + 40.0).fold(0.0, f32::max);
    let responses_w = button_w * n + 12.0 * (n - 1.0);
    let content_w = responses_w
        .max(alert.extra.as_ref().map_or(0.0, |e| e.width))
        .max(300.0 - 2.0 * ALERT_PAD);
    let width = content_w + 2.0 * ALERT_PAD;

    let heading_chars = alert.heading.chars().count() as f32;
    let heading_ty = if heading_chars * 19.04 * 0.6 <= content_w { TITLE_2 } else { TITLE_4 };
    let heading_h = heading_ty.line_px();
    let body_lines = wrap_words(&alert.body, (content_w / advance).floor() as usize);
    let body_h = (body_lines.len() as f32 * BODY_PITCH).ceil();
    let (extra_h, extra_gap) = match alert.extra {
        Some(ref e) => (e.height, 18.0),
        None => (0.0, 0.0),
    };
    let extra_top = 32.0 + heading_h + 10.0 + body_h + extra_gap;
    let height = extra_top + extra_h + 9.0 + 12.0 + 48.0 + ALERT_PAD;
    // GTK centres the sheet and rounds a half pixel away from the top-left corner.
    let left = ((viewport.width.0 - width) / 2.0 + 0.5).floor();
    let top = ((viewport.height.0 - height) / 2.0 + 0.5).floor();

    // A line of the body sits where Pango put its baseline: 14.3px under the label's top,
    // then every 19.6px, each rounded down. The line element is the 28px box of the window's
    // 1.5 line height, whose baseline is 18px under its own top.
    let mut body = div().absolute().left(px(ALERT_PAD)).top(px(32.0 + heading_h + 10.0)).w(px(content_w)).h(px(body_h));
    for (i, line) in body_lines.into_iter().enumerate() {
        let baseline = (14.3 + BODY_PITCH * i as f32).floor();
        body = body.child(
            div()
                .absolute()
                .left(px(0.0))
                .top(px(baseline - 18.0))
                .w(px(content_w))
                .child(centred_line(DIALOG_TY, adw.fg, line)),
        );
    }

    let fill_w = (content_w - 12.0 * (n - 1.0)) / n;
    let mut buttons = div()
        .absolute()
        .left(px(ALERT_PAD))
        .top(px(height - ALERT_PAD - 48.0))
        .w(px(content_w))
        .h(px(48.0))
        .flex()
        .flex_row()
        .gap(px(12.0));
    for r in alert.responses {
        let t = theme::current();
        let (bg, hover, active, ink) = match r.appearance {
            Appearance::Plain => (t.button, t.desk.surface_hover, t.desk.surface_selected, adw.fg),
            Appearance::Suggested => (adw.accent_bg, t.kit.accent_hover, t.kit.accent_active, t.kit.text_on_accent),
            Appearance::Destructive => (adw.destructive_fill, t.desk.surface_hover, t.desk.surface_selected, adw.destructive_ink),
        };
        // GTK gives the label a whole-pixel place and drops the half pixel.
        let inset = ((fill_w - label_w(r.label)) / 2.0).floor();
        let b = css::press_enabled(r.id, r.label, r.enabled, r.on_click)
            .rounded(px(t.radius))
            .w(px(fill_w))
            .h(px(48.0))
            .pt(px(10.0))
            .pl(px(inset))
            .bg(bg)
            .text_color(ink)
            .child(css::line_in(DIALOG_TY.bold(), r.label));
        buttons = buttons.child(if r.enabled {
            theme::bevel(b.hover(move |s| s.bg(hover)).active(move |s| s.bg(active)), false)
        } else {
            theme::disabled(b)
        });
    }

    let mut sheet = div()
        .id(alert.id)
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .h(px(height))
        .bg(adw.popover_bg)
        .occlude()
        .a11y_role(AccessibilityRole::Dialog)
        .a11y_name(alert.heading.clone())
        .child(
            div()
                .absolute()
                .left(px(ALERT_PAD))
                .top(px(32.0))
                .w(px(content_w))
                .child(centred_line(heading_ty, adw.fg, alert.heading)),
        )
        .child(body);
    let mut overlay = None;
    if let Some(extra) = alert.extra {
        overlay = extra.overlay;
        sheet = sheet.child(
            div()
                .absolute()
                .left(px(ALERT_PAD))
                .top(px(extra_top))
                .w(px(content_w))
                .h(px(extra_h))
                .child(extra.element),
        );
    }
    sheet = sheet.child(buttons);
    // `floating-sheet > sheet { outline: 1px solid; outline-offset: -1px }`: a ring over the
    // sheet's outermost pixels, which takes no room.
    for (l, t, w, h) in [
        (0.0, 0.0, width, 1.0),
        (0.0, height - 1.0, width, 1.0),
        (0.0, 1.0, 1.0, height - 2.0),
        (width - 1.0, 1.0, 1.0, height - 2.0),
    ] {
        sheet = sheet.child(div().absolute().left(px(l)).top(px(t)).w(px(w)).h(px(h)).bg(adw.dialog_outline));
    }
    if let Some((layer, x, y)) = overlay {
        sheet = sheet.child(layer.absolute().left(px(ALERT_PAD + x)).top(px(extra_top + y)));
    }

    div()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .size_full()
        .bg(adw.dimming)
        .occlude()
        .child(sheet)
}

// ---------------------------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------------------------

/// A one-line entry over its placeholder. `fill`, `border` and `focus` are the entry's own
/// colours; `height` is its outer height.
///
/// The placeholder is a line of the type layer over the empty field; it takes no pointer
/// events, so a press on it lands in the field.
#[allow(clippy::too_many_arguments)]
pub fn entry(
    state: &Entity<TextInputState>,
    empty: bool,
    focused: bool,
    placeholder: &str,
    height: f32,
    pad_x: f32,
    fill: Rgba,
    border: Option<(Rgba, Rgba)>,
    ink: Rgba,
    placeholder_ink: Rgba,
) -> Div {
    let clear = Rgba { a: 0.0, ..ink };
    let t = theme::current();
    let mut field = text_input(state)
        .w_full()
        .h(px(height))
        .px(px(pad_x + if border.is_some() { 1.0 } else { 0.0 }))
        .bg(fill)
        .font_family(css::MONO_UI)
        .text_size(px(DIALOG_TY.px()))
        .selection_color(t.desk.surface_selected)
        .text_color(ink)
        .caret_color(ink)
        .caret_width(1.0)
        .placeholder_color(clear)
        // The toolkit reads a zero radius as "use the default 6px".
        .rounded(px(t.kit.radius_md.0.max(0.01)));
    // The entry's border is drawn here, one pixel in either state: the toolkit's own focus
    // border is two.
    field = field.border_color(clear).focus_border_color(clear);
    let mut el = div().relative().w_full().h(px(height)).child(field);
    if let Some((rest, focus)) = border {
        let color = if focused { focus } else { rest };
        let outline = div().absolute().top_0().left_0().size_full().border_1()
            .border_color(color).rounded(t.kit.radius_md);
        el = el.child(theme::bevel(outline, true));
    }
    let edge = if border.is_some() { 1.0 } else { 0.0 };
    el.when(empty, |d| {
        d.child(
            div()
                .absolute()
                .left(px(pad_x + edge))
                .right(px(pad_x + edge))
                .top(px((height - DIALOG_TY.line_px()) / 2.0))
                .child(css::ellipsized(DIALOG_TY, placeholder_ink, placeholder.to_string())),
        )
    })
}

// ---------------------------------------------------------------------------------------------
// Drop-downs
// ---------------------------------------------------------------------------------------------

pub(super) const ICON_OBJECT_SELECT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="#2e3436" d="M13.753906 4.660156c.175782-.199218.261719-.460937.246094-.726562-.019531-.265625-.140625-.511719-.339844-.6875-.199218-.175782-.460937-.261719-.726562-.246094-.265625.019531-.511719.140625-.6875.339844l-6.296875 7.195312-2.242188-2.242187c-.390625-.390625-1.023437-.390625-1.414062 0C2.105469 8.480469 2 8.734375 2 9s.105469.519531.292969.707031l3 3c.195312.195313.464843.304688.738281.292969.277344-.007812.539062-.132812.722656-.339844zm0 0"/></svg>"##;

/// The button of a `GtkDropDown`, 38px tall: the selected item in bold and the arrow, on 10%
/// of the text colour (15% hovered, 30% while its list is open).
pub fn drop_down_button(
    adw: &Adw,
    id: &'static str,
    name: &'static str,
    selected: &str,
    open: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let t = theme::current();
    css::press(id, name, on_click)
        .w_full()
        .h(px(38.0))
        .px(px(10.0))
        .flex()
        .flex_row()
        .gap(px(6.0))
        .rounded(px(t.radius))
        .bg(if open { t.desk.surface_selected } else { t.button })
        .hover(move |s| s.bg(t.desk.surface_hover))
        .active(move |s| s.bg(t.desk.surface_selected))
        .a11y_expanded(open)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .pt(px(5.0))
                .child(css::ellipsized(DIALOG_TY.bold(), adw.fg, selected.to_string())),
        )
        .child(div().pt(px(11.0)).child(css::icon16(css::ICON_PAN_DOWN, adw.fg)))
}

/// The list a drop-down opens 6px under its button, as wide as the button: 45px rows in the
/// system's sans at 11pt inside 6px of padding, the selected one followed by a check mark.
/// A popover does not take the window's type.
pub fn drop_down_list(
    adw: &Adw,
    id: &'static str,
    width: f32,
    items: &[String],
    selected: usize,
    on_select: Rc<dyn Fn(usize, &mut Window, &mut App)>,
) -> Div {
    // 11pt is 14.67px; the type layer sets the 15px face.
    let row_ty = Ty::sans_ui(44.0 / 3.0, 1.5);
    let hover = theme::current().desk.surface_hover;
    let active = theme::current().desk.surface_selected;
    let mut list = div()
        .id(id)
        .w(px(width))
        .p(px(6.0))
        .flex()
        .flex_col()
        .bg(adw.popover_bg)
        .occlude()
        .a11y_role(AccessibilityRole::ListBox);
    for (i, item) in items.iter().enumerate() {
        let on_select = Rc::clone(&on_select);
        list = list.child(
            css::press(format!("{id}-{i}"), item.clone(), move |_, window, app| on_select(i, window, app))
                .h(px(45.0))
                .pl(px(12.0))
                .flex()
                .flex_row()
                .gap(px(6.0))
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(active))
                .a11y_selected(i == selected)
                .child(div().pt(px(9.0)).child(css::line(row_ty, adw.fg, item.clone())))
                .when(i == selected, |d| {
                    d.child(div().pt(px(14.0)).child(css::icon16(ICON_OBJECT_SELECT, adw.fg)))
                }),
        );
    }
    list
}

// ---------------------------------------------------------------------------------------------
// Toasts
// ---------------------------------------------------------------------------------------------

/// An `AdwToast`: a 46px bar centred 24px above the window's bottom edge, its title in bold
/// and a flat close button. It is as wide as its title asks and never nearer than 12px to
/// the window's sides, where the title ends in an ellipsis.
///
/// `toast { background: #505053; color: white }` in both colour schemes.
pub fn toast(
    viewport: Size<Pixels>,
    title: &str,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let [background, foreground] = theme::current().tooltip;
    let title_w = (title.chars().count() as f32 * DIALOG_TY.mono_advance()).ceil();
    // 6px of padding and the title's 12px margin, the title, 12px, the 34px button, 6px.
    let width = (18.0 + title_w + 12.0 + 34.0 + 6.0).min(viewport.width.0 - 24.0);
    let left = ((viewport.width.0 - width) / 2.0).floor();
    div()
        .id("toast")
        .absolute()
        .left(px(left))
        .top(px(viewport.height.0 - 24.0 - 46.0))
        .w(px(width))
        .h(px(46.0))
        .flex()
        .flex_row()
        .bg(background).rounded(theme::current().kit.radius_lg)
        .occlude()
        .a11y_role(AccessibilityRole::Region)
        .a11y_name(title.to_string())
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .ml(px(18.0))
                .mr(px(12.0))
                .pt(px(9.0))
                .child(css::ellipsized(DIALOG_TY.bold(), foreground, title.to_string())),
        )
        .child(
            // `button.flat`: 7% of the text colour hovered, 16% pressed.
            css::press("toast-close-btn", "Close", on_close)
                .mt(px(6.0))
                .mr(px(6.0))
                .w(px(34.0))
                .h(px(34.0))
                .p(px(9.0))
                .flex_shrink_0()
                .hover(move |s| s.bg(alpha(foreground, 0.07)))
                .active(move |s| s.bg(alpha(foreground, 0.16)))
                .child(css::icon16(css::ICON_WINDOW_CLOSE, foreground)),
        )
}
