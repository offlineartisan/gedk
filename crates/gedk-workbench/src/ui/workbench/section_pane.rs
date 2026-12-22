//! Building blocks for a native window that shows sandboxed GEDK section workers.
//!
//! Each section is a [`Core`] whose worker draws offscreen. The host shows the worker's
//! frames as an image inside a native element. Use this module to wire such an element:
//!
//! - [`SectionPane`] pairs a section's [`Core`] with the focus handle of its element.
//! - [`forward_pointer`] and [`forward_keys`] send the element's input to the worker in
//!   section coordinates.
//! - [`a11y_proxies`] mirrors the worker's accessibility tree inside the element, so
//!   assistive technology can read and press the worker's controls.
//!
//! The Workbench window and the `section_shell` example use it. Layout, the Node Bus and
//! the section protocol stay with the host.
use super::preview;
use crate::workbench::{
    wire::{kind, A11yNode, WireEvent},
    Core,
};
use gedk::prelude::*;
use std::{collections::HashMap, rc::Rc};

/// A section worker and the focus handle of the element that shows it.
pub struct SectionPane {
    pub core: Core,
    pub focus: FocusHandle,
    scroll: f32,
}

/// Picks the pane that an input listener on the host entity `T` forwards to. Returns
/// `None` when the pane has gone, and the listener then does nothing.
pub type PaneLens<T> = Rc<dyn for<'a> Fn(&'a mut T) -> Option<&'a mut SectionPane>>;

impl SectionPane {
    pub fn new(core: Core, focus: FocusHandle) -> Self {
        Self {
            core,
            focus,
            scroll: 0.,
        }
    }

    /// Sends a left-button press or release at `(x, y)` in section coordinates. A held
    /// button keeps a reloaded worker from taking over in the middle of a gesture.
    pub fn button(&mut self, (x, y): (f32, f32), pressed: bool, modifiers: u32) {
        self.core.input(WireEvent {
            kind: kind::BUTTON,
            code: 1,
            x,
            y,
            pressed,
            modifiers,
            ..Default::default()
        });
        self.core.pointer_held(pressed);
    }

    /// Moves the pointer to `at` and clicks there: what an accessibility Click on a
    /// mirrored control does.
    pub fn click(&mut self, at: (f32, f32)) {
        self.core.input(WireEvent {
            kind: kind::MOVE,
            x: at.0,
            y: at.1,
            ..Default::default()
        });
        self.button(at, true, 0);
        self.button(at, false, 0);
    }

    /// Tells the worker whether its element holds focus. Call it while rendering.
    pub fn sync_focus(&mut self, window: &Window) {
        self.core.set_focus(self.focus.is_focused(window));
    }
}

/// Returns `p` relative to the element whose listener is running.
pub fn local(window: &Window, p: Point<Pixels>) -> (f32, f32) {
    let origin = window
        .current_dispatch_bounds()
        .map(|b| b.origin)
        .unwrap_or_default();
    ((p.x - origin.x).0, (p.y - origin.y).0)
}

/// Forwards left-button, move, hover and scroll input on `el` to the pane. A press
/// focuses the pane and captures the pointer until release. Presses, releases and scrolls
/// stop propagating. Moves stop only when `stop_moves` is set, for a pane that floats
/// over other content.
pub fn forward_pointer<T: 'static>(
    el: Div,
    cx: &Context<T>,
    lens: PaneLens<T>,
    stop_moves: bool,
) -> Div {
    let (down, up, moved, hover, scroll) =
        (lens.clone(), lens.clone(), lens.clone(), lens.clone(), lens);
    el.on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, e: &MouseDownEvent, win, cx| {
            let pos = local(win, e.position);
            let Some(pane) = down(this) else { return };
            pane.focus.focus(win, cx.app_mut());
            let cancel = down.clone();
            win.capture_pointer_with_on_cancel(cx.handler(move |this, _, _| {
                if let Some(pane) = cancel(this) {
                    pane.button((-1., -1.), false, 0);
                }
            }));
            pane.button(pos, true, preview::map_modifiers(e.modifiers));
            win.stop_propagation();
        }),
    )
    .on_mouse_up(
        MouseButton::Left,
        cx.listener(move |this, e: &MouseUpEvent, win, _| {
            if let Some(pane) = up(this) {
                let mods = preview::map_modifiers(e.modifiers);
                pane.button(local(win, e.position), false, mods);
            }
            win.stop_propagation();
        }),
    )
    .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, win, _| {
        let (x, y) = local(win, e.position);
        if let Some(pane) = moved(this) {
            pane.core.input(WireEvent {
                kind: kind::MOVE,
                x,
                y,
                modifiers: preview::map_modifiers(e.modifiers),
                ..Default::default()
            });
        }
        if stop_moves {
            win.stop_propagation();
        }
    }))
    .on_hover(cx.value_listener(move |this, over: bool, _, _| {
        if let Some(pane) = hover(this) {
            pane.core.input(WireEvent {
                kind: if over { kind::ENTER } else { kind::EXIT },
                ..Default::default()
            });
        }
    }))
    .on_scroll_wheel(cx.listener(move |this, e: &ScrollWheelEvent, win, _| {
        let (x, y) = local(win, e.position);
        if let Some(pane) = scroll(this) {
            let lines = preview::scroll_lines(&mut pane.scroll, &e.delta, px(18.));
            if lines != 0 {
                pane.core.input(WireEvent {
                    kind: kind::SCROLL,
                    x,
                    y,
                    code: lines as u32,
                    modifiers: preview::map_modifiers(e.modifiers),
                    ..Default::default()
                });
            }
        }
        win.stop_propagation();
    }))
}

/// Decides whether the host keeps a key press from the worker. Returns `true` to keep it.
pub type KeyIntercept<T> = Rc<dyn Fn(&mut T, &KeyDownEvent, &mut Window, &mut Context<T>) -> bool>;

/// Forwards key presses, releases and typed text on `el` to the pane. Tab stays with the
/// host so focus can leave the pane. `intercept`, when given, sees each other press first
/// and can keep it. Forwarded presses and text stop propagating.
pub fn forward_keys<T: 'static>(
    el: Div,
    cx: &Context<T>,
    lens: PaneLens<T>,
    intercept: Option<KeyIntercept<T>>,
) -> Div {
    let (down, up, text) = (lens.clone(), lens.clone(), lens);
    el.on_key_down(cx.listener(move |this, e: &KeyDownEvent, win, cx| {
        if e.keystroke.key == "tab" || intercept.as_ref().is_some_and(|f| f(this, e, win, cx)) {
            return;
        }
        if let (Some(pane), Some(key)) = (down(this), preview::map_key(&e.keystroke, true)) {
            pane.core.input(key);
            win.stop_propagation();
        }
    }))
    .on_key_up(cx.listener(move |this, e: &KeyUpEvent, _, _| {
        if let (Some(pane), Some(key)) = (up(this), preview::map_key(&e.keystroke, false)) {
            pane.core.input(key);
        }
    }))
    .on_text_input(cx.listener(move |this, e: &TextInputEvent, win, _| {
        if let Some(pane) = text(this) {
            for ev in preview::map_text(&e.text) {
                pane.core.input(ev);
            }
            win.stop_propagation();
        }
    }))
}

/// Presses a mirrored control at its center, in section coordinates.
pub type A11yClick = Rc<dyn Fn(&mut App, (f32, f32))>;

/// Mirrors a worker's accessibility tree inside its pane. Add the returned proxies as
/// children of a `relative()` pane element, and expose the returned key as the pane's
/// active descendant. The proxies paint nothing and take no pointer input. A Click from
/// assistive technology calls `click` with the control's center. `scope` keeps the proxy
/// keys of different panes apart.
pub fn a11y_proxies(scope: &str, tree: &[A11yNode], click: A11yClick) -> (Vec<Div>, Option<u64>) {
    use std::hash::{Hash, Hasher};
    let key_of = |key: &str| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (scope, key).hash(&mut h);
        h.finish()
    };
    let index: HashMap<&str, usize> = tree
        .iter()
        .enumerate()
        .map(|(i, n)| (n.key.as_str(), i))
        .collect();
    let mut children = vec![Vec::new(); tree.len()];
    let mut roots = Vec::new();
    for (i, n) in tree.iter().enumerate() {
        // Parents precede children in tree order, which also rules out cycles.
        match n.parent.as_deref().and_then(|p| index.get(p)) {
            Some(&p) if p < i => children[p].push(i),
            _ => roots.push(i),
        }
    }
    fn build(
        i: usize,
        origin: (f32, f32),
        tree: &[A11yNode],
        children: &[Vec<usize>],
        key_of: &dyn Fn(&str) -> u64,
        click: &A11yClick,
    ) -> Div {
        let n = &tree[i];
        let [x, y, w, h] = n.bounds;
        let mut d = div()
            .absolute()
            .left(px(x - origin.0))
            .top(px(y - origin.1))
            .w(px(w.max(0.)))
            .h(px(h.max(0.)))
            .a11y_role(super::agent::role_named(&n.role))
            .a11y_key(key_of(&n.key))
            .a11y_disabled(n.disabled)
            .a11y_live(n.live)
            .a11y_read_only(n.read_only);
        for (text, set) in [
            (&n.name, Div::a11y_name as fn(Div, String) -> Div),
            (&n.description, Div::a11y_description),
            (&n.value, Div::a11y_value),
        ] {
            if let Some(text) = text {
                d = set(d, text.clone());
            }
        }
        for (flag, set) in [
            (n.checked, Div::a11y_checked as fn(Div, bool) -> Div),
            (n.selected, Div::a11y_selected),
            (n.expanded, Div::a11y_expanded),
        ] {
            if let Some(flag) = flag {
                d = set(d, flag);
            }
        }
        if n.clickable && !n.disabled {
            let center = (x + w * 0.5, y + h * 0.5);
            let click = click.clone();
            d = d.on_a11y_click(move |_, app| click(app, center));
        }
        d.children(
            children[i]
                .iter()
                .map(|&c| build(c, (x, y), tree, children, key_of, click)),
        )
    }
    let proxies = roots
        .into_iter()
        .map(|i| build(i, (0., 0.), tree, &children, &key_of, &click))
        .collect();
    let focused = tree.iter().find(|n| n.focused).map(|n| key_of(&n.key));
    (proxies, focused)
}
