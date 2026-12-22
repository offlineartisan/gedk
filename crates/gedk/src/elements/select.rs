//! Accessible combobox-style dropdown select control (`select`, `Select`, `SelectOption`).
//!
//! Follows the WAI-ARIA Select-Only Combobox pattern:
//! - Trigger exposes `AccessibilityRole::ComboBox` with current value and `expanded` state.
//! - Popup listbox renders via [`anchored`] + [`deferred`] (flipping above when near the bottom
//!   window edge) and exposes `AccessibilityRole::ListBox` + `AccessibilityRole::ListBoxOption`
//!   children with `selected` and `disabled` states.
//! - Keyboard focus stays on the trigger while the listbox is open. The highlighted option is the
//!   combobox's active descendant (`aria-activedescendant`) and the one marked `selected`, so
//!   screen readers announce each option as the arrow keys reach it.
//! - Full keyboard operation: `Enter` / `Space` / `Alt+Down` / `Down` / `Up` / `Home` / `End` to
//!   open, `Up` / `Down` / `Home` / `End` / `PageUp` / `PageDown` and incremental typeahead to
//!   navigate options, `Enter` / `Space` / `Alt+Up` / `Tab` to commit, `Escape` to cancel.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gedk_platform::{AccessibilityRole, Modifiers};

use crate::app::App;
use crate::dispatch::{KeyDownEvent, MouseButton};
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::elements::controls::control_focus;
use crate::elements::{AnchorCorner, TextElement, anchored, deferred, div};
use crate::focus::FocusHandle;
use crate::geometry::{Bounds, Pixels, Point, Size, point, px};
use crate::layout::LayoutId;
use crate::scroll::ScrollHandle;
use crate::style::{ParentElement, Styled};
use crate::window::Window;

const TYPEAHEAD_RESET: Duration = Duration::from_millis(700);
const OPTION_ROW_HEIGHT: f32 = 30.0;
const LISTBOX_MAX_HEIGHT: f32 = 240.0;
const LISTBOX_PAD_Y: f32 = 4.0;
const LISTBOX_BORDER: f32 = 1.0;
const EDGE_MARGIN: f32 = 8.0;
/// Gap between the trigger and the listbox.
const ANCHOR_GAP: f32 = 4.0;

pub type SelectChangeHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// One selectable option inside a [`Select`] dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    pub disabled: bool,
}

impl SelectOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl From<&str> for SelectOption {
    fn from(s: &str) -> Self {
        Self::new(s, s)
    }
}

impl From<String> for SelectOption {
    fn from(s: String) -> Self {
        Self {
            value: s.clone(),
            label: s,
            disabled: false,
        }
    }
}

struct SelectRuntimeEntry {
    open: bool,
    highlighted: Option<usize>,
    reveal_highlighted: bool,
    scroll_handle: ScrollHandle,
    typeahead: String,
    typeahead_at: Instant,
}

impl Default for SelectRuntimeEntry {
    fn default() -> Self {
        Self {
            open: false,
            highlighted: None,
            reveal_highlighted: false,
            scroll_handle: ScrollHandle::new(),
            typeahead: String::new(),
            typeahead_at: Instant::now(),
        }
    }
}

#[derive(Default)]
pub(crate) struct SelectWindowState {
    next_key: u64,
    entries: HashMap<u64, SelectRuntimeEntry>,
}

impl SelectWindowState {
    fn alloc_key(&mut self) -> u64 {
        self.next_key = self.next_key.wrapping_add(1);
        if self.next_key == 0 {
            self.next_key = 1;
        }
        self.next_key
    }

    fn entry_mut(&mut self, key: u64) -> &mut SelectRuntimeEntry {
        self.entries.entry(key).or_default()
    }

    fn is_open(&self, key: u64) -> bool {
        self.entries.get(&key).is_some_and(|e| e.open)
    }

    fn highlighted(&self, key: u64) -> Option<usize> {
        self.entries.get(&key).and_then(|e| e.highlighted)
    }

    fn open(&mut self, key: u64, highlight: Option<usize>) {
        for (&other_k, other) in &mut self.entries {
            if other_k != key && other.open {
                other.open = false;
                other.reveal_highlighted = false;
            }
        }
        let e = self.entry_mut(key);
        e.open = true;
        e.highlighted = highlight;
        e.reveal_highlighted = true;
        e.typeahead.clear();
    }

    fn close(&mut self, key: u64) {
        if let Some(e) = self.entries.get_mut(&key) {
            e.open = false;
            e.reveal_highlighted = false;
            e.scroll_handle.scroll_to_top();
            e.typeahead.clear();
        }
    }

    fn set_highlighted(&mut self, key: u64, highlight: Option<usize>, reveal: bool) {
        let e = self.entry_mut(key);
        e.highlighted = highlight;
        if reveal {
            e.reveal_highlighted = true;
        }
    }

    fn reconcile(&mut self, key: u64, options: &[SelectOption], selected: Option<usize>) {
        if let Some(e) = self.entries.get_mut(&key) {
            if e.open {
                let next = reconcile_highlight(options, e.highlighted, selected);
                if next != e.highlighted {
                    e.highlighted = next;
                    e.reveal_highlighted = true;
                }
            } else {
                e.highlighted = e
                    .highlighted
                    .filter(|&i| options.get(i).is_some_and(|o| !o.disabled));
            }
        }
    }
}

struct SelectStateToken {
    key: u64,
    state: Rc<RefCell<SelectWindowState>>,
}

impl Drop for SelectStateToken {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.entries.remove(&self.key);
        }
    }
}

fn select_state_key(window: &mut Window, id: &ElementId) -> u64 {
    let state_rc = window.select_state();
    window
        .keyed_state(&[id], || {
            let key = state_rc.borrow_mut().alloc_key();
            SelectStateToken {
                key,
                state: Rc::clone(&state_rc),
            }
        })
        .key
}

/// Accessibility key of option `idx`, so the trigger can name it as its active descendant.
fn select_option_a11y_key(key: u64, idx: usize) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    "select-option".hash(&mut h);
    idx.hash(&mut h);
    h.finish()
}

fn first_enabled(options: &[SelectOption]) -> Option<usize> {
    options.iter().position(|o| !o.disabled)
}

fn last_enabled(options: &[SelectOption]) -> Option<usize> {
    options.iter().rposition(|o| !o.disabled)
}

fn reconcile_highlight(
    options: &[SelectOption],
    current: Option<usize>,
    selected: Option<usize>,
) -> Option<usize> {
    if let Some(idx) = current
        && options.get(idx).is_some_and(|o| !o.disabled)
    {
        return Some(idx);
    }
    selected
        .filter(|&i| options.get(i).is_some_and(|o| !o.disabled))
        .or_else(|| first_enabled(options))
}

fn step_enabled(options: &[SelectOption], current: Option<usize>, delta: isize) -> Option<usize> {
    if options.is_empty() {
        return None;
    }
    let Some(cur) = current.filter(|&i| i < options.len()) else {
        return if delta >= 0 {
            first_enabled(options)
        } else {
            last_enabled(options)
        };
    };
    if delta > 0 {
        let mut remaining = delta as usize;
        let mut last_valid = (!options[cur].disabled).then_some(cur);
        for (i, opt) in options.iter().enumerate().skip(cur + 1) {
            if !opt.disabled {
                last_valid = Some(i);
                remaining -= 1;
                if remaining == 0 {
                    return Some(i);
                }
            }
        }
        last_valid.or_else(|| last_enabled(options))
    } else if delta < 0 {
        let mut remaining = (-delta) as usize;
        let mut last_valid = (!options[cur].disabled).then_some(cur);
        for i in (0..cur).rev() {
            if !options[i].disabled {
                last_valid = Some(i);
                remaining -= 1;
                if remaining == 0 {
                    return Some(i);
                }
            }
        }
        last_valid.or_else(|| first_enabled(options))
    } else {
        (!options[cur].disabled)
            .then_some(cur)
            .or_else(|| first_enabled(options))
    }
}

fn find_typeahead_match(
    options: &[SelectOption],
    cur: Option<usize>,
    query: &str,
    repeat_same: bool,
) -> Option<usize> {
    let n = options.len();
    if n == 0 || query.is_empty() {
        return None;
    }
    let base = cur.filter(|&i| i < n).unwrap_or(0);
    let start_offset = if repeat_same { 1 } else { 0 };
    for step in start_offset..(n + start_offset) {
        let idx = (base + step) % n;
        if !options[idx].disabled && options[idx].label.to_lowercase().starts_with(query) {
            return Some(idx);
        }
    }
    None
}

/// Accessible combobox-style dropdown [`Select`] control.
pub struct Select {
    id: ElementId,
    selected: Option<usize>,
    options: Vec<SelectOption>,
    label: Option<String>,
    placeholder: String,
    width: Pixels,
    focus: Option<FocusHandle>,
    disabled: bool,
    on_change: Option<SelectChangeHandler>,
}

/// Creates a themed, keyboard- and screen-reader-accessible [`Select`] combobox control.
pub fn select(id: impl Into<ElementId>, selected: Option<usize>) -> Select {
    Select {
        id: id.into(),
        selected,
        options: Vec::new(),
        label: None,
        placeholder: "Select…".to_string(),
        width: px(220.0),
        focus: None,
        disabled: false,
        on_change: None,
    }
}

impl Select {
    pub fn option(mut self, option: impl Into<SelectOption>) -> Self {
        self.options.push(option.into());
        self
    }

    pub fn options(mut self, options: impl IntoIterator<Item = impl Into<SelectOption>>) -> Self {
        self.options.extend(options.into_iter().map(Into::into));
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

pub struct SelectLayoutState {
    trigger: AnyElement,
    key: u64,
}

pub struct SelectPrepaintState {
    overlay: Option<AnyElement>,
}

impl Element for Select {
    type RequestLayoutState = SelectLayoutState;
    type PrepaintState = SelectPrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let theme = window.theme(cx);
        let key = select_state_key(window, &self.id);
        if self.disabled {
            window.select_state().borrow_mut().close(key);
        } else if self.focus.is_none() {
            // Like the built-in controls, keep a Tab stop across frames without `track_focus`.
            self.focus = Some(control_focus(window, &self.id, None));
        }
        let selected = self.selected.filter(|&i| i < self.options.len());
        window
            .select_state()
            .borrow_mut()
            .reconcile(key, &self.options, selected);
        let is_open = !self.disabled && window.select_state().borrow().is_open(key);
        let active_option = is_open
            .then(|| window.select_state().borrow().highlighted(key))
            .flatten()
            .filter(|&i| self.options.get(i).is_some_and(|o| !o.disabled));
        let selected_label = selected
            .and_then(|i| self.options.get(i))
            .map(|o| o.label.clone());
        let display_text = selected_label
            .clone()
            .unwrap_or_else(|| self.placeholder.clone());
        let a11y_label = self.label.clone().unwrap_or_else(|| "Select".to_string());

        let mut trigger = div()
            .id(("select-trigger", key))
            .w(self.width)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(8.0))
            .rounded(theme.radius_md)
            .border_1()
            .border_color(if is_open {
                theme.focus_ring
            } else if theme.high_contrast {
                theme.border_strong
            } else {
                theme.border
            })
            .bg(theme.input_background)
            .text_color(if self.disabled {
                theme.text_disabled
            } else if selected_label.is_some() {
                theme.text
            } else {
                theme.text_muted
            })
            .whitespace_nowrap()
            .a11y_role(AccessibilityRole::ComboBox)
            .a11y_name(a11y_label)
            .a11y_value(display_text.clone())
            .a11y_expanded(is_open)
            .a11y_disabled(self.disabled);
        if let Some(idx) = active_option {
            trigger = trigger.a11y_active_descendant(select_option_a11y_key(key, idx));
        }

        if self.disabled {
            trigger = trigger.opacity(0.55);
        } else {
            let state_rc = window.select_state();
            let options_rc = Rc::new(self.options.clone());
            let on_change = self.on_change.clone();

            trigger = trigger
                .cursor_pointer()
                .hover(move |s| s.bg(theme.surface_hover.opacity(0.4)))
                .focus(move |s| s.border_2().border_color(theme.focus_ring));

            if let Some(ref focus) = self.focus {
                trigger = trigger.track_focus(focus);
            }

            let st_blur = Rc::clone(&state_rc);
            trigger = trigger.on_blur(move |win, _| {
                if st_blur.borrow().is_open(key) {
                    st_blur.borrow_mut().close(key);
                    win.mark_dirty();
                }
            });

            let st_click = Rc::clone(&state_rc);
            let opts_click = Rc::clone(&options_rc);
            trigger = trigger.on_click(move |_, win, _| {
                let open = st_click.borrow().is_open(key);
                if open {
                    st_click.borrow_mut().close(key);
                } else {
                    let init = selected
                        .filter(|&i| opts_click.get(i).is_some_and(|o| !o.disabled))
                        .or_else(|| first_enabled(&opts_click));
                    st_click.borrow_mut().open(key, init);
                }
                win.mark_dirty();
                win.stop_propagation();
            });

            // Capture-phase keyboard handling per WAI-ARIA Select-Only Combobox APG.
            let st_key = Rc::clone(&state_rc);
            let opts_key = Rc::clone(&options_rc);
            let cb_key = on_change.clone();
            trigger = trigger.capture_key_down(move |ev: &KeyDownEvent, win, app| {
                let mods = ev.keystroke.modifiers;
                let alt = mods.contains(Modifiers::ALT);
                let k = ev.keystroke.key.as_str();
                let open = st_key.borrow().is_open(key);

                if !open {
                    match k {
                        "enter" | "space" => {
                            let init = selected
                                .filter(|&i| opts_key.get(i).is_some_and(|o| !o.disabled))
                                .or_else(|| first_enabled(&opts_key));
                            st_key.borrow_mut().open(key, init);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "down" => {
                            let init = selected
                                .filter(|&i| opts_key.get(i).is_some_and(|o| !o.disabled))
                                .or_else(|| first_enabled(&opts_key));
                            st_key.borrow_mut().open(key, init);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "up" => {
                            let init = selected
                                .filter(|&i| opts_key.get(i).is_some_and(|o| !o.disabled))
                                .or_else(|| last_enabled(&opts_key));
                            st_key.borrow_mut().open(key, init);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "home" => {
                            let init = first_enabled(&opts_key);
                            st_key.borrow_mut().open(key, init);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "end" => {
                            let init = last_enabled(&opts_key);
                            st_key.borrow_mut().open(key, init);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        _ => {
                            // Typeahead while closed: match option and open/highlight (or commit).
                            if !mods.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META)
                                && let Some(ch) = ev
                                    .keystroke
                                    .key_char
                                    .as_deref()
                                    .and_then(|s| s.chars().next())
                                    .or_else(|| {
                                        (k.chars().count() == 1).then(|| k.chars().next()).flatten()
                                    })
                                && !ch.is_control()
                            {
                                let lower_ch = ch.to_lowercase().to_string();
                                let matched = {
                                    let mut st = st_key.borrow_mut();
                                    let entry = st.entry_mut(key);
                                    let now = Instant::now();
                                    if now.duration_since(entry.typeahead_at) > TYPEAHEAD_RESET {
                                        entry.typeahead.clear();
                                    }
                                    entry.typeahead_at = now;
                                    let repeat_same = entry.typeahead == lower_ch;
                                    if !repeat_same {
                                        entry.typeahead.push_str(&lower_ch);
                                    }
                                    let q = entry.typeahead.clone();
                                    let m =
                                        find_typeahead_match(&opts_key, selected, &q, repeat_same);
                                    if let Some(idx) = m {
                                        entry.highlighted = Some(idx);
                                    }
                                    m
                                };
                                if let Some(idx) = matched {
                                    if let Some(ref cb) = cb_key {
                                        cb(idx, win, app);
                                    }
                                    win.mark_dirty();
                                    win.stop_propagation();
                                }
                            }
                        }
                    }
                } else {
                    match k {
                        "down" => {
                            let cur = st_key.borrow().highlighted(key).or(selected);
                            let next = step_enabled(&opts_key, cur, 1);
                            st_key.borrow_mut().set_highlighted(key, next, true);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "up" if alt => {
                            let chosen = st_key.borrow().highlighted(key);
                            st_key.borrow_mut().close(key);
                            if let Some(idx) = chosen
                                && opts_key.get(idx).is_some_and(|o| !o.disabled)
                                && let Some(ref cb) = cb_key
                            {
                                cb(idx, win, app);
                            }
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "up" => {
                            let cur = st_key.borrow().highlighted(key).or(selected);
                            let prev = step_enabled(&opts_key, cur, -1);
                            st_key.borrow_mut().set_highlighted(key, prev, true);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "home" => {
                            let first = first_enabled(&opts_key);
                            st_key.borrow_mut().set_highlighted(key, first, true);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "end" => {
                            let last = last_enabled(&opts_key);
                            st_key.borrow_mut().set_highlighted(key, last, true);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "pageup" => {
                            let cur = st_key.borrow().highlighted(key).or(selected);
                            let prev = step_enabled(&opts_key, cur, -5);
                            st_key.borrow_mut().set_highlighted(key, prev, true);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "pagedown" => {
                            let cur = st_key.borrow().highlighted(key).or(selected);
                            let next = step_enabled(&opts_key, cur, 5);
                            st_key.borrow_mut().set_highlighted(key, next, true);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "enter" | "space" => {
                            let chosen = st_key.borrow().highlighted(key);
                            st_key.borrow_mut().close(key);
                            if let Some(idx) = chosen
                                && opts_key.get(idx).is_some_and(|o| !o.disabled)
                                && let Some(ref cb) = cb_key
                            {
                                cb(idx, win, app);
                            }
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "escape" => {
                            st_key.borrow_mut().close(key);
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "tab" | "backtab"
                            if !mods
                                .intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META) =>
                        {
                            // WAI-ARIA select-only combobox: commit the enabled highlighted
                            // option (if it differs), close, and let focus traversal continue.
                            let chosen = st_key.borrow().highlighted(key);
                            st_key.borrow_mut().close(key);
                            if let Some(idx) = chosen
                                && selected != Some(idx)
                                && opts_key.get(idx).is_some_and(|o| !o.disabled)
                                && let Some(ref cb) = cb_key
                            {
                                cb(idx, win, app);
                            }
                            win.mark_dirty();
                        }
                        _ => {
                            if !mods.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META)
                                && let Some(ch) = ev
                                    .keystroke
                                    .key_char
                                    .as_deref()
                                    .and_then(|s| s.chars().next())
                                    .or_else(|| {
                                        (k.chars().count() == 1).then(|| k.chars().next()).flatten()
                                    })
                                && !ch.is_control()
                            {
                                let lower_ch = ch.to_lowercase().to_string();
                                let mut st = st_key.borrow_mut();
                                let entry = st.entry_mut(key);
                                let now = Instant::now();
                                if now.duration_since(entry.typeahead_at) > TYPEAHEAD_RESET {
                                    entry.typeahead.clear();
                                }
                                entry.typeahead_at = now;
                                let repeat_same = entry.typeahead == lower_ch;
                                if !repeat_same {
                                    entry.typeahead.push_str(&lower_ch);
                                }
                                let q = entry.typeahead.clone();
                                if let Some(idx) = find_typeahead_match(
                                    &opts_key,
                                    entry.highlighted,
                                    &q,
                                    repeat_same,
                                ) {
                                    entry.highlighted = Some(idx);
                                    entry.reveal_highlighted = true;
                                    win.mark_dirty();
                                }
                                win.stop_propagation();
                            }
                        }
                    }
                }
            });
        }

        let mut trigger_el = trigger
            .child(TextElement::new(display_text).decorative())
            .child(TextElement::new(if is_open { "▴" } else { "▾" }).decorative())
            .into_any_element();
        let lid = trigger_el.request_layout(window, cx);
        (
            lid,
            SelectLayoutState {
                trigger: trigger_el,
                key,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        req.trigger.prepaint_at(bounds, window, cx);
        if window.is_inert() || self.disabled {
            return SelectPrepaintState { overlay: None };
        }
        let key = req.key;
        let state_rc = window.select_state();
        let (highlighted, scroll_handle, should_reveal) = {
            let mut st = state_rc.borrow_mut();
            let Some(entry) = st.entries.get_mut(&key).filter(|e| e.open) else {
                return SelectPrepaintState { overlay: None };
            };
            let reveal = std::mem::take(&mut entry.reveal_highlighted);
            (entry.highlighted, entry.scroll_handle.clone(), reveal)
        };

        let theme = window.theme(cx);
        let vp = window.viewport_size();
        let selected = self.selected.filter(|&i| i < self.options.len());
        let listbox_label = self.label.clone().unwrap_or_else(|| "Options".to_string());

        // Open below the trigger unless the list fits better above it, then cap the list to the
        // space on that side so every option stays reachable by scrolling inside the window.
        let natural_h = (self.options.len() as f32 * OPTION_ROW_HEIGHT
            + 2.0 * (LISTBOX_PAD_Y + LISTBOX_BORDER))
            .min(LISTBOX_MAX_HEIGHT);
        let space_below =
            vp.height.0 - (bounds.origin.y.0 + bounds.size.height.0) - ANCHOR_GAP - EDGE_MARGIN;
        let space_above = bounds.origin.y.0 - ANCHOR_GAP - EDGE_MARGIN;
        let flip_up = space_below < natural_h && space_above > space_below;
        let min_h = (OPTION_ROW_HEIGHT + 2.0 * (LISTBOX_PAD_Y + LISTBOX_BORDER)).min(natural_h);
        let max_h = natural_h
            .min(if flip_up { space_above } else { space_below })
            .max(min_h);

        let mut listbox = div()
            .id(("select-listbox", key))
            .w(px(bounds.size.width.0.max(self.width.0)))
            .max_h(px(max_h))
            .overflow_y_scroll()
            .track_scroll(&scroll_handle)
            .flex()
            .flex_col()
            .py(px(LISTBOX_PAD_Y))
            .rounded(theme.radius_md)
            .bg(theme.surface)
            .border_1()
            .border_color(if theme.high_contrast {
                theme.border_strong
            } else {
                theme.border
            })
            .shadow_lg()
            .occlude()
            .a11y_role(AccessibilityRole::ListBox)
            .a11y_name(listbox_label);

        // The popup is a sibling of the trigger. A press must keep focus on the trigger
        // or a focusable ancestor can blur it and dismiss the list before mouse-up.
        if let Some(focus) = &self.focus {
            listbox = listbox.pointer_focus(focus);
        }

        // The highlighted option is the selected one while the listbox is open (WAI-ARIA
        // select-only combobox); the committed choice keeps its check mark.
        let a11y_selected = highlighted
            .filter(|&i| self.options.get(i).is_some_and(|o| !o.disabled))
            .or(selected);
        for (idx, opt) in self.options.iter().enumerate() {
            let is_selected = selected == Some(idx);
            let is_highlighted = highlighted == Some(idx);
            let mut row = div()
                .id(("select-opt", key.wrapping_mul(31).wrapping_add(idx as u64)))
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .h(px(OPTION_ROW_HEIGHT))
                .px(px(10.0))
                .mx(px(4.0))
                .rounded(theme.radius_sm)
                .bg(if is_highlighted && !opt.disabled {
                    theme.accent
                } else if is_selected && !opt.disabled {
                    theme.surface_elevated
                } else {
                    crate::color::transparent_black()
                })
                .text_color(if opt.disabled {
                    theme.text_disabled
                } else if is_highlighted {
                    theme.text_on_accent
                } else {
                    theme.text
                })
                .a11y_role(AccessibilityRole::ListBoxOption)
                .a11y_key(select_option_a11y_key(key, idx))
                .a11y_name(opt.label.clone())
                .a11y_selected(a11y_selected == Some(idx))
                .a11y_disabled(opt.disabled);

            if opt.disabled {
                row = row.opacity(0.55);
            } else {
                let st_hover = Rc::clone(&state_rc);
                row = row.cursor_pointer().on_hover(move |hovered, win, _| {
                    if hovered {
                        st_hover.borrow_mut().entry_mut(key).highlighted = Some(idx);
                        win.mark_dirty();
                    }
                });

                let st_click = Rc::clone(&state_rc);
                let cb_click = self.on_change.clone();
                let focus_restore = self.focus.clone();
                row = row.on_click(move |_, win, app| {
                    st_click.borrow_mut().close(key);
                    if let Some(ref cb) = cb_click {
                        cb(idx, win, app);
                    }
                    if let Some(ref fh) = focus_restore {
                        win.focus(fh, app);
                    }
                    win.mark_dirty();
                    win.stop_propagation();
                });
            }

            row = row.child(TextElement::new(opt.label.clone()).decorative());
            if is_selected {
                row = row.child(TextElement::new("✓").decorative());
            }
            listbox = listbox.child(row);
        }

        // Measure the listbox so the highlighted option can be scrolled into its clipped height.
        let mut measured_list = listbox.into_any_element();
        let mlid = measured_list.request_layout(window, cx);
        window.compute_sublayout(mlid, vp);
        let list_size = window.layout_bounds(mlid, Point::ZERO).size;
        let content_size = window.content_size(mlid);
        if should_reveal && let Some(idx) = highlighted {
            let max_y = (content_size.height.0 - list_size.height.0).max(0.0);
            scroll_handle.update_layout(list_size, content_size, point(px(0.0), px(max_y)));
            let row_top = if idx == 0 {
                0.0
            } else {
                LISTBOX_BORDER + idx as f32 * OPTION_ROW_HEIGHT
            };
            let row_bottom = LISTBOX_BORDER
                + LISTBOX_PAD_Y
                + (idx + 1) as f32 * OPTION_ROW_HEIGHT
                + LISTBOX_PAD_Y
                + LISTBOX_BORDER;
            scroll_handle.scroll_into_view(Bounds::new(
                point(px(0.0), px(row_top)),
                Size::new(px(1.0), px((row_bottom - row_top).max(1.0))),
            ));
        }
        let lw = list_size.width.0.max(bounds.size.width.0);
        let x = bounds.origin.x.0.clamp(
            EDGE_MARGIN,
            (vp.width.0 - lw - EDGE_MARGIN).max(EDGE_MARGIN),
        );
        let (corner, anchor_pos) = if flip_up {
            (
                AnchorCorner::BottomLeft,
                point(px(x), px(bounds.origin.y.0 - ANCHOR_GAP)),
            )
        } else {
            (
                AnchorCorner::TopLeft,
                point(
                    px(x),
                    px(bounds.origin.y.0 + bounds.size.height.0 + ANCHOR_GAP),
                ),
            )
        };

        let st_bd = Rc::clone(&state_rc);
        let backdrop = div()
            .id(("select-backdrop", key))
            .absolute()
            .inset_0()
            .w(vp.width)
            .h(vp.height)
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, win, _| {
                st_bd.borrow_mut().close(key);
                win.mark_dirty();
                win.stop_propagation();
            });

        let anchored_list = anchored()
            .position(anchor_pos)
            .anchor(corner)
            .snap_to_window_with_margin(px(EDGE_MARGIN))
            .child(measured_list);

        let container = div()
            .id(("select-overlay", key))
            .absolute()
            .inset_0()
            .w(vp.width)
            .h(vp.height)
            .child(backdrop)
            .child(anchored_list);

        let mut deferred_el = deferred(container).with_priority(80).into_any_element();
        let olid = deferred_el.request_layout(window, cx);
        window.compute_sublayout(olid, vp);
        deferred_el.prepaint_with_origin(Point::ZERO, window, cx);

        SelectPrepaintState {
            overlay: Some(deferred_el),
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        req.trigger.paint_at(bounds, window, cx);
        if let Some(overlay) = &mut prepaint.overlay {
            overlay.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gedk_platform::{AccessibilityRole, Modifiers};

    use super::*;
    use crate::app::Context;
    use crate::element::Render;
    use crate::elements::div;
    use crate::focus::FocusHandle;
    use crate::testing::TestApp;

    struct SelectView {
        selected: Option<usize>,
        disabled: bool,
        focus: FocusHandle,
    }

    impl Render for SelectView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let on_change = cx.value_listener(|this: &mut Self, idx: usize, _, cx| {
                this.selected = Some(idx);
                cx.notify();
            });
            div().size_full().p(px(16.0)).child(
                select("fruit", self.selected)
                    .label("Favorite fruit")
                    .placeholder("Choose fruit")
                    .option("Apple")
                    .option(SelectOption::new("banana", "Banana").disabled(true))
                    .option("Cherry")
                    .option("Date")
                    .track_focus(&self.focus)
                    .disabled(self.disabled)
                    .on_change(on_change),
            )
        }
    }

    #[test]
    fn select_combobox_keyboard_arrows_home_end_typeahead_and_a11y_tree() {
        let mut harness = TestApp::open_window(420.0, 280.0, |app| {
            app.new_entity(|cx| SelectView {
                selected: Some(0),
                disabled: false,
                focus: cx.focus_handle().tab_index(0),
            })
        });

        let combo = harness.find_by_name("Favorite fruit").expect("combobox");
        assert_eq!(combo.role, AccessibilityRole::ComboBox);
        assert_eq!(combo.value.as_deref(), Some("Apple"));
        assert_eq!(combo.expanded, Some(false));
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());

        // Focus combobox and open via Alt+Down.
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("down", Modifiers::ALT);
        assert_eq!(
            harness.find_by_name("Favorite fruit").unwrap().expanded,
            Some(true)
        );
        let listboxes = harness.find_by_role(AccessibilityRole::ListBox);
        assert_eq!(listboxes.len(), 1);
        let opts = harness.find_by_role(AccessibilityRole::ListBoxOption);
        assert_eq!(opts.len(), 4);
        assert_eq!(opts[0].selected, Some(true));
        assert_eq!(opts[1].selected, Some(false));
        assert!(opts[1].disabled);

        // Down skips disabled "Banana" -> lands on "Cherry" (index 2); Enter commits!
        harness.press_key("down", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(2));
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(
            harness
                .find_by_name("Favorite fruit")
                .unwrap()
                .value
                .as_deref(),
            Some("Cherry")
        );

        // Open with Space, press End -> "Date", Escape cancels without changing selection.
        harness.press_key("space", Modifiers::empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::ListBox).len(), 1);
        harness.press_key("end", Modifiers::empty());
        harness.press_key("escape", Modifiers::empty());
        assert_eq!(
            harness.read_root().selected,
            Some(2),
            "Escape should cancel without changing selection"
        );

        // Open with Enter, use typeahead 'd' to highlight "Date", press Enter to select.
        harness.press_key("enter", Modifiers::empty());
        harness.press_key("d", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(3));

        // Open with Home -> highlights "Apple" (index 0); click selects option too.
        harness.press_key("home", Modifiers::empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::ListBox).len(), 1);
        assert!(harness.click_by_name("Apple"));
        assert_eq!(harness.read_root().selected, Some(0));

        // Disabled state prevents opening and marks ComboBox disabled.
        harness.update_root(|v, cx| {
            v.disabled = true;
            cx.notify();
        });
        let combo = harness.find_by_name("Favorite fruit").unwrap();
        assert!(combo.disabled);
        assert!(harness.click_by_name("Favorite fruit"));
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
    }

    #[test]
    fn select_reconciles_highlighted_index_when_options_shrink() {
        struct DynamicSelectView {
            selected: Option<usize>,
            options: Vec<SelectOption>,
        }

        impl Render for DynamicSelectView {
            fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let on_change = cx.value_listener(|this: &mut Self, idx: usize, _, cx| {
                    this.selected = Some(idx);
                    cx.notify();
                });
                div().size_full().child(
                    select("select", self.selected)
                        .label("Choice")
                        .placeholder("Empty")
                        .options(self.options.clone())
                        .on_change(on_change),
                )
            }
        }

        let mut harness = TestApp::open_window(420.0, 320.0, |app| {
            app.new_entity(|_| DynamicSelectView {
                selected: Some(0),
                options: (0..20)
                    .map(|i| SelectOption::from(format!("Option {i}")))
                    .collect(),
            })
        });

        // Open and jump highlight to the last option (index 19).
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        harness.press_key("end", Modifiers::empty());
        assert_eq!(
            harness.find_by_role(AccessibilityRole::ListBoxOption).len(),
            20
        );

        // Shrink options from 20 -> 2 while open and press Down + Enter.
        harness.update_root(|v, cx| {
            v.options = (0..2)
                .map(|i| SelectOption::from(format!("Option {i}")))
                .collect();
            cx.notify();
        });
        assert_eq!(
            harness.find_by_role(AccessibilityRole::ListBoxOption).len(),
            2
        );
        harness.press_key("down", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(1));
        assert_eq!(
            harness.find_by_name("Choice").unwrap().value.as_deref(),
            Some("Option 1")
        );

        // Bounds-check helper directly against stale out-of-range indices.
        let two = [SelectOption::from("A"), SelectOption::from("B")];
        assert_eq!(step_enabled(&two, Some(19), 1), Some(0));
        assert_eq!(step_enabled(&two, Some(19), -1), Some(1));
        assert_eq!(step_enabled(&two, Some(19), 0), Some(0));

        // Open again, shrink to empty options: navigation and Enter must not panic,
        // and combobox value falls back to placeholder.
        harness.press_key("enter", Modifiers::empty());
        harness.update_root(|v, cx| {
            v.options.clear();
            cx.notify();
        });
        harness.press_key("down", Modifiers::empty());
        harness.press_key("up", Modifiers::empty());
        harness.press_key("end", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(
            harness.find_by_name("Choice").unwrap().value.as_deref(),
            Some("Empty")
        );
    }

    #[test]
    fn select_same_local_id_under_distinct_parents_keeps_independent_state() {
        struct DuplicateIdView;

        impl Render for DuplicateIdView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("first-parent")
                            .child(select("choice", Some(0)).label("First").options(["A", "B"])),
                    )
                    .child(
                        div().id("second-parent").child(
                            select("choice", Some(0))
                                .label("Second")
                                .options(["C", "D"]),
                        ),
                    )
                    .child(
                        div().child(select("choice", Some(0)).label("Third").options(["E", "F"])),
                    )
                    .child(
                        div().child(
                            select("choice", Some(0))
                                .label("Fourth")
                                .options(["G", "H"]),
                        ),
                    )
            }
        }

        let mut harness =
            TestApp::open_window(500.0, 400.0, |app| app.new_entity(|_| DuplicateIdView));

        // Open First via keyboard; Second/Third/Fourth must remain closed and only one listbox appears.
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.find_by_name("First").unwrap().expanded, Some(true));
        assert_eq!(
            harness.find_by_name("Second").unwrap().expanded,
            Some(false)
        );
        assert_eq!(harness.find_by_name("Third").unwrap().expanded, Some(false));
        assert_eq!(
            harness.find_by_name("Fourth").unwrap().expanded,
            Some(false)
        );
        assert_eq!(harness.find_by_role(AccessibilityRole::ListBox).len(), 1);
        assert!(harness.find_by_name("A").is_some());
        assert!(harness.find_by_name("C").is_none());

        // Close First, Tab to Second, open Second: only Second is expanded.
        harness.press_key("escape", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.find_by_name("First").unwrap().expanded, Some(false));
        assert_eq!(harness.find_by_name("Second").unwrap().expanded, Some(true));
        assert_eq!(harness.find_by_role(AccessibilityRole::ListBox).len(), 1);
        assert!(harness.find_by_name("C").is_some());
        assert!(harness.find_by_name("A").is_none());

        // Close Second, Tab to Third (anonymous sibling with same local id): only Third expands.
        harness.press_key("escape", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.find_by_name("Third").unwrap().expanded, Some(true));
        assert_eq!(
            harness.find_by_name("Fourth").unwrap().expanded,
            Some(false)
        );
        assert_eq!(harness.find_by_role(AccessibilityRole::ListBox).len(), 1);
        assert!(harness.find_by_name("E").is_some());
        assert!(harness.find_by_name("G").is_none());
    }

    #[test]
    fn select_removed_while_open_does_not_reopen_on_reinsert() {
        use crate::elements::button;

        struct RemovableSelectView {
            present: bool,
        }

        impl Render for RemovableSelectView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut root = div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(button("other", "Other"));
                if self.present {
                    root = root.child(
                        select("choice", Some(0))
                            .label("Choice")
                            .options(["Apple", "Banana"]),
                    );
                }
                root
            }
        }

        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| RemovableSelectView { present: true })
        });

        // Focus "Other" and open Select via pointer click (so Select isn't focused and blur won't fire on removal).
        harness.press_key("tab", Modifiers::empty());
        assert!(harness.click_by_name("Choice"));
        assert_eq!(harness.find_by_name("Choice").unwrap().expanded, Some(true));
        assert_eq!(harness.find_by_role(AccessibilityRole::ListBox).len(), 1);

        // Remove for one frame, then reinsert without activating.
        harness.update_root(|v, cx| {
            v.present = false;
            cx.notify();
        });
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());

        harness.update_root(|v, cx| {
            v.present = true;
            cx.notify();
        });
        assert_eq!(
            harness.find_by_name("Choice").unwrap().expanded,
            Some(false)
        );
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert!(
            harness.window().select_state().borrow().entries.is_empty(),
            "evicted Select runtime entry must be cleaned up"
        );
    }

    #[test]
    fn select_keyboard_navigation_and_open_scroll_highlighted_option_into_view() {
        struct LongSelectView {
            selected: Option<usize>,
        }

        impl Render for LongSelectView {
            fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let on_change = cx.value_listener(|this: &mut Self, idx: usize, _, cx| {
                    this.selected = Some(idx);
                    cx.notify();
                });
                div().size_full().child(
                    select("select", self.selected)
                        .label("Choice")
                        .options((0..20).map(|i| format!("Option {i}")))
                        .on_change(on_change),
                )
            }
        }

        let assert_option_visible = |harness: &TestApp<LongSelectView>, label: &str| {
            let list = harness.find_by_role(AccessibilityRole::ListBox)[0].clone();
            let opt = harness
                .find_by_name(label)
                .unwrap_or_else(|| panic!("option {label} missing"));
            let list_top = list.bounds.origin.y.0;
            let list_bottom = list_top + list.bounds.size.height.0;
            let opt_top = opt.bounds.origin.y.0;
            let opt_bottom = opt_top + opt.bounds.size.height.0;
            assert!(
                opt_top >= list_top && opt_bottom <= list_bottom,
                "{label} bounds {:?} must lie within listbox vertical bounds [{list_top}, {list_bottom}]",
                opt.bounds
            );
            let r = opt.bounds.to_rect();
            let painted_quad = harness
                .window()
                .scene()
                .quads()
                .iter()
                .find(|q| q.bounds == r)
                .unwrap_or_else(|| panic!("expected painted highlight quad for {label}"));
            assert!(
                painted_quad.bounds.y >= painted_quad.content_mask.bounds.y
                    && painted_quad.bounds.y + painted_quad.bounds.height
                        <= painted_quad.content_mask.bounds.y
                            + painted_quad.content_mask.bounds.height,
                "{label} highlight quad {:?} must be unclipped within {:?}",
                painted_quad.bounds,
                painted_quad.content_mask.bounds
            );
        };

        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| LongSelectView { selected: Some(0) })
        });

        // Open and press End: Option 19 must be scrolled into view inside the listbox.
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        harness.press_key("end", Modifiers::empty());
        assert_option_visible(&harness, "Option 19");

        // Press Home: Option 0 must scroll back into view.
        harness.press_key("home", Modifiers::empty());
        assert_option_visible(&harness, "Option 0");

        // PageDown twice (0 -> 5 -> 10): Option 10 must be scrolled into view.
        harness.press_key("pagedown", Modifiers::empty());
        harness.press_key("pagedown", Modifiers::empty());
        assert_option_visible(&harness, "Option 10");

        // Commit Option 19, reopen with Enter: Option 19 must be scrolled into view on open.
        harness.press_key("end", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(19));
        harness.press_key("enter", Modifiers::empty());
        assert_option_visible(&harness, "Option 19");
    }

    #[test]
    fn select_listbox_fits_short_window_and_reveals_last_option() {
        struct ShortWindowView {
            at_bottom: bool,
        }

        impl Render for ShortWindowView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut root = div().size_full().flex().flex_col();
                if self.at_bottom {
                    root = root.justify_end();
                }
                root.child(
                    select("choices", Some(0))
                        .label("Choices")
                        .options((0..30).map(|i| format!("Option {i}"))),
                )
            }
        }

        const WINDOW_H: f32 = 160.0;

        /// Asserts the listbox lies inside the window and `label` is visible and painted unclipped
        /// inside it; returns the listbox bounds.
        fn assert_listbox_reveals(
            harness: &TestApp<ShortWindowView>,
            label: &str,
        ) -> Bounds<Pixels> {
            let list = harness.find_by_role(AccessibilityRole::ListBox)[0].bounds;
            let list_top = list.origin.y.0;
            let list_bottom = list_top + list.size.height.0;
            assert!(
                list_top >= 0.0 && list_bottom <= WINDOW_H,
                "listbox {list:?} must fit the {WINDOW_H}px window"
            );
            let opt = harness
                .find_by_name(label)
                .unwrap_or_else(|| panic!("option {label} missing"))
                .bounds;
            let opt_top = opt.origin.y.0;
            let opt_bottom = opt_top + opt.size.height.0;
            assert!(
                opt_top >= list_top && opt_bottom <= list_bottom,
                "{label} {opt:?} must lie inside listbox {list:?}"
            );
            let quad = harness
                .window()
                .scene()
                .quads()
                .iter()
                .find(|q| q.bounds == opt.to_rect())
                .unwrap_or_else(|| panic!("expected painted highlight quad for {label}"));
            assert!(
                quad.bounds.y >= quad.content_mask.bounds.y
                    && quad.bounds.y + quad.bounds.height
                        <= quad.content_mask.bounds.y + quad.content_mask.bounds.height,
                "{label} quad {:?} must be unclipped within {:?}",
                quad.bounds,
                quad.content_mask.bounds
            );
            list
        }

        // Trigger at the top: the list opens below and shrinks to the space left under it.
        let mut harness = TestApp::open_window(400.0, WINDOW_H, |app| {
            app.new_entity(|_| ShortWindowView { at_bottom: false })
        });
        let trigger = harness.find_by_name("Choices").unwrap().bounds;
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        let list = assert_listbox_reveals(&harness, "Option 0");
        assert!(list.origin.y.0 >= trigger.origin.y.0 + trigger.size.height.0);
        assert!(list.size.height.0 < LISTBOX_MAX_HEIGHT);
        harness.press_key("end", Modifiers::empty());
        assert_listbox_reveals(&harness, "Option 29");
        harness.press_key("home", Modifiers::empty());
        assert_listbox_reveals(&harness, "Option 0");

        // Trigger at the bottom: the list flips above and shrinks to the space over it.
        let mut harness = TestApp::open_window(400.0, WINDOW_H, |app| {
            app.new_entity(|_| ShortWindowView { at_bottom: true })
        });
        let trigger = harness.find_by_name("Choices").unwrap().bounds;
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        let list = assert_listbox_reveals(&harness, "Option 0");
        assert!(list.origin.y.0 + list.size.height.0 <= trigger.origin.y.0);
        harness.press_key("end", Modifiers::empty());
        assert_listbox_reveals(&harness, "Option 29");
    }

    #[test]
    fn select_tab_and_shift_tab_commit_highlighted_option_and_traverse_focus() {
        use crate::elements::button;

        struct TabSelectView {
            selected: Option<usize>,
            options: Vec<SelectOption>,
            changes: Vec<usize>,
        }

        impl Render for TabSelectView {
            fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let on_change = cx.value_listener(|this: &mut Self, idx: usize, _, cx| {
                    this.selected = Some(idx);
                    this.changes.push(idx);
                    cx.notify();
                });
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(button("before", "Before"))
                    .child(
                        select("animal", self.selected)
                            .label("Animal")
                            .options(self.options.clone())
                            .on_change(on_change),
                    )
                    .child(button("after", "After"))
            }
        }

        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| TabSelectView {
                selected: Some(0),
                options: vec![
                    SelectOption::from("Cat"),
                    SelectOption::from("Dog"),
                    SelectOption::from("Fox"),
                ],
                changes: Vec::new(),
            })
        });

        // Focus Select, open, highlight Dog (index 1), and press Tab: commits Dog once, closes
        // listbox, and moves focus to "After".
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Animal")
        );
        harness.press_key("space", Modifiers::empty());
        harness.press_key("down", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(1));
        assert_eq!(harness.read_root().changes, vec![1]);
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("After")
        );

        // Shift+Tab back to Select, open, highlight Fox (index 2), and press Shift+Tab: commits
        // Fox once, closes listbox, and moves focus to "Before".
        harness.press_key("tab", Modifiers::SHIFT);
        harness.press_key("space", Modifiers::empty());
        harness.press_key("down", Modifiers::empty());
        harness.press_key("tab", Modifiers::SHIFT);
        assert_eq!(harness.read_root().selected, Some(2));
        assert_eq!(harness.read_root().changes, vec![1, 2]);
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Before")
        );

        // Backtab behaves identically to Shift+Tab.
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("space", Modifiers::empty());
        harness.press_key("home", Modifiers::empty());
        harness.press_key("backtab", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(0));
        assert_eq!(harness.read_root().changes, vec![1, 2, 0]);
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Before")
        );

        // Tab when the highlighted option already matches `selected` closes and moves focus
        // without firing `on_change` redundantly.
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("space", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(0));
        assert_eq!(harness.read_root().changes, vec![1, 2, 0]);
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("After")
        );

        // Starting from `selected: None`, opening highlights the first enabled option; Tab commits
        // it once and traverses focus.
        harness.update_root(|v, cx| {
            v.selected = None;
            cx.notify();
        });
        harness.press_key("tab", Modifiers::SHIFT);
        harness.press_key("space", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(harness.read_root().selected, Some(0));
        assert_eq!(harness.read_root().changes, vec![1, 2, 0, 0]);
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("After")
        );

        // When no option is enabled, Tab closes and moves focus without firing `on_change`.
        harness.update_root(|v, cx| {
            v.selected = None;
            v.options = vec![
                SelectOption::new("cat", "Cat").disabled(true),
                SelectOption::new("dog", "Dog").disabled(true),
            ];
            cx.notify();
        });
        harness.press_key("tab", Modifiers::SHIFT);
        harness.press_key("space", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(harness.read_root().selected, None);
        assert_eq!(harness.read_root().changes, vec![1, 2, 0, 0]);
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("After")
        );
    }
}
