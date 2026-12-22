//! Accessible in-window menus, menu buttons, and context menus:
//! [`menu`], [`menu_button`], [`ContextMenuExt::context_menu`], and [`MenuItem`].
//!
//! Supports regular action items, checkable items (`MenuItemCheckBox`), radio items
//! (`MenuItemRadio`), separators, nested submenus, disabled items, keyboard shortcut labels,
//! arrow-key navigation, incremental typeahead, Escape-to-close with focus restoration,
//! and edge-flipping [`anchored`] + [`deferred`] overlays.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gedk_platform::{AccessibilityRole, Modifiers};

use crate::app::App;
use crate::dispatch::{DispatchPhase, KeyDownEvent, MouseButton, MouseDownEvent};
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::elements::controls::control_focus;
use crate::elements::{AnchorCorner, ButtonVariant, TextElement, anchored, deferred, div};
use crate::focus::{FocusHandle, FocusHierarchy, FocusId};
use crate::geometry::{Bounds, Pixels, Point, Size, point, px};
use crate::hitbox::HitboxBehavior;
use crate::layout::LayoutId;
use crate::scroll::ScrollHandle;
use crate::style::{ParentElement, Styled};
use crate::window::Window;

const TYPEAHEAD_RESET: Duration = Duration::from_millis(700);
const MENU_ROW_HEIGHT: f32 = 30.0;
const MENU_SEPARATOR_HEIGHT: f32 = 9.0;
const MENU_PAD_Y: f32 = 4.0;
const MENU_BORDER: f32 = 1.0;
const MENU_ANCHOR_GAP: f32 = 4.0;
const MENU_EDGE_MARGIN: f32 = 8.0;

pub type MenuActionCallback = Rc<dyn Fn(&mut Window, &mut App)>;
pub type MenuToggleCallback = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub type MenuCloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;
pub type ContextMenuBuilder = Rc<dyn Fn(&mut Window, &mut App) -> Vec<MenuItem>>;

/// Kind of entry inside a [`Menu`], [`MenuButton`], or context menu.
#[derive(Clone)]
pub enum MenuItemKind {
    Action(MenuActionCallback),
    CheckBox {
        checked: bool,
        on_toggle: MenuToggleCallback,
    },
    Radio {
        selected: bool,
        on_select: MenuActionCallback,
    },
    Submenu(Vec<MenuItem>),
    Separator,
}

/// A single item inside a [`Menu`], [`MenuButton`], or `.context_menu(...)`.
#[derive(Clone)]
pub struct MenuItem {
    pub(crate) label: String,
    pub(crate) shortcut: Option<String>,
    pub(crate) disabled: bool,
    pub(crate) kind: MenuItemKind,
}

impl MenuItem {
    /// Creates a standard clickable menu action item (`AccessibilityRole::MenuItem`).
    pub fn action(
        label: impl Into<String>,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            disabled: false,
            kind: MenuItemKind::Action(Rc::new(on_select)),
        }
    }

    /// Creates a checkable menu item (`AccessibilityRole::MenuItemCheckBox`).
    pub fn checkbox(
        label: impl Into<String>,
        checked: bool,
        on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            disabled: false,
            kind: MenuItemKind::CheckBox {
                checked,
                on_toggle: Rc::new(on_toggle),
            },
        }
    }

    /// Creates a radio menu item (`AccessibilityRole::MenuItemRadio`).
    pub fn radio(
        label: impl Into<String>,
        selected: bool,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            disabled: false,
            kind: MenuItemKind::Radio {
                selected,
                on_select: Rc::new(on_select),
            },
        }
    }

    /// Creates a nested submenu item opening `items` on Right arrow, Enter, Space, or hover.
    pub fn submenu(label: impl Into<String>, items: impl IntoIterator<Item = MenuItem>) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            disabled: false,
            kind: MenuItemKind::Submenu(items.into_iter().collect()),
        }
    }

    /// Creates a non-interactive horizontal separator line.
    pub fn separator() -> Self {
        Self {
            label: String::new(),
            shortcut: None,
            disabled: false,
            kind: MenuItemKind::Separator,
        }
    }

    /// Displays right-aligned keyboard shortcut hint text (e.g. `"Ctrl+S"`).
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    /// Disables this menu item (skipped by keyboard navigation and cannot be activated).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    fn is_navigable(&self) -> bool {
        !self.disabled && !matches!(self.kind, MenuItemKind::Separator)
    }
}

struct MenuRuntimeEntry {
    open: bool,
    anchor: Point<Pixels>,
    anchor_bounds: Option<Bounds<Pixels>>,
    last_trigger_bounds: Option<Bounds<Pixels>>,
    focus_handle: FocusHandle,
    restore_focus: Option<FocusId>,
    /// Active highlighted index per open nesting depth (`[root_idx, sub_idx, ...]`).
    active_path: Vec<usize>,
    /// Persistent vertical scroll handles per nesting depth (`0` = root panel, `1+` = submenus).
    scroll_handles: Vec<ScrollHandle>,
    /// Per-depth flag requesting the active item be scrolled into view on the next prepaint.
    reveal_depths: Vec<bool>,
    typeahead: String,
    typeahead_at: Instant,
    /// Close callback of the overlay prepainted for this menu.
    on_close: Option<MenuCloseCallback>,
    /// Modal scope in which this menu was most recently prepainted (`None` outside any modal).
    modal_scope: Option<u64>,
    /// True while this menu is suppressed because it sits outside the topmost active modal.
    modal_suppressed: bool,
    /// True when a controlled `Menu` prepainted with `open(true)` in the current frame.
    controlled_open_this_frame: bool,
}

impl MenuRuntimeEntry {
    fn new() -> Self {
        Self {
            open: false,
            anchor: Point::ZERO,
            anchor_bounds: None,
            last_trigger_bounds: None,
            focus_handle: FocusHandle::new().tab_stop(false),
            restore_focus: None,
            active_path: Vec::new(),
            scroll_handles: Vec::new(),
            reveal_depths: Vec::new(),
            typeahead: String::new(),
            typeahead_at: Instant::now(),
            on_close: None,
            modal_scope: None,
            modal_suppressed: false,
            controlled_open_this_frame: false,
        }
    }

    fn scroll_handle_for_depth(&mut self, depth: usize) -> ScrollHandle {
        while self.scroll_handles.len() <= depth {
            self.scroll_handles.push(ScrollHandle::new());
        }
        self.scroll_handles[depth].clone()
    }

    fn request_reveal(&mut self, depth: usize) {
        if self.reveal_depths.len() <= depth {
            self.reveal_depths.resize(depth + 1, false);
        }
        self.reveal_depths[depth] = true;
    }

    fn take_reveal(&mut self, depth: usize) -> bool {
        self.reveal_depths
            .get_mut(depth)
            .map(std::mem::take)
            .unwrap_or(false)
    }

    fn reset_scroll_from(&mut self, from_depth: usize) {
        for handle in self.scroll_handles.iter().skip(from_depth) {
            handle.scroll_to_top();
        }
        if self.reveal_depths.len() > from_depth {
            self.reveal_depths.truncate(from_depth);
        }
    }
}

#[derive(Default)]
pub(crate) struct MenuWindowState {
    next_key: u64,
    entries: HashMap<u64, MenuRuntimeEntry>,
}

impl MenuWindowState {
    fn alloc_key(&mut self) -> u64 {
        self.next_key = self.next_key.wrapping_add(1);
        if self.next_key == 0 {
            self.next_key = 1;
        }
        self.next_key
    }

    fn entry_mut(&mut self, key: u64) -> &mut MenuRuntimeEntry {
        self.entries
            .entry(key)
            .or_insert_with(MenuRuntimeEntry::new)
    }

    fn is_open(&self, key: u64) -> bool {
        self.entries.get(&key).is_some_and(|e| e.open)
    }

    fn set_trigger_bounds(&mut self, key: u64, bounds: Bounds<Pixels>) {
        self.entry_mut(key).last_trigger_bounds = Some(bounds);
    }

    fn trigger_bounds(&self, key: u64) -> Option<Bounds<Pixels>> {
        self.entries.get(&key).and_then(|e| e.last_trigger_bounds)
    }

    fn open_menu(
        &mut self,
        key: u64,
        anchor: Point<Pixels>,
        anchor_bounds: Option<Bounds<Pixels>>,
        restore_focus: Option<FocusId>,
        initial_index: Option<usize>,
    ) -> FocusHandle {
        // Close any other open menu in the same window so menus never stack awkwardly.
        for (&other_k, other) in &mut self.entries {
            if other_k != key && other.open {
                other.open = false;
                other.active_path.clear();
            }
        }
        let entry = self.entry_mut(key);
        entry.open = true;
        entry.anchor = anchor;
        entry.anchor_bounds = anchor_bounds;
        if let Some(rf) = restore_focus
            && rf != entry.focus_handle.id
        {
            entry.restore_focus = Some(rf);
        }
        entry.active_path.clear();
        entry.reset_scroll_from(0);
        if let Some(idx) = initial_index {
            entry.active_path.push(idx);
            entry.request_reveal(0);
        }
        entry.typeahead.clear();
        entry.focus_handle.clone()
    }

    fn close_menu(&mut self, key: u64) -> Option<FocusId> {
        let entry = self.entries.get_mut(&key)?;
        entry.open = false;
        entry.active_path.clear();
        entry.reset_scroll_from(0);
        entry.typeahead.clear();
        entry.restore_focus.take()
    }

    pub(crate) fn begin_frame(&mut self) {
        for entry in self.entries.values_mut() {
            entry.controlled_open_this_frame = false;
        }
    }

    /// Closes every open menu whose panel's focus registration is not in `focus`, such as a
    /// background menu a modal dialog just made inert.
    pub(crate) fn close_unregistered(&mut self, focus: &FocusHierarchy) -> Vec<InertMenu> {
        let keys: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, e)| e.open && !focus.contains(e.focus_handle.id))
            .map(|(&k, _)| k)
            .collect();
        keys.into_iter()
            .map(|key| {
                let restore_focus = self.close_menu(key);
                let entry = self.entries.get_mut(&key).expect("menu entry");
                entry.modal_suppressed = true;
                InertMenu {
                    focus: entry.focus_handle.id,
                    restore_focus,
                    on_close: entry.on_close.clone(),
                }
            })
            .collect()
    }

    /// Clears modal suppression for menus whose scope is no longer inert under `top_modal`.
    /// Returns `true` when a controlled-open menu was unsuppressed and needs a redraw to reopen.
    pub(crate) fn reconcile_modal_suppression(&mut self, top_modal: Option<u64>) -> bool {
        let mut needs_reopen = false;
        for entry in self.entries.values_mut() {
            if !entry.modal_suppressed {
                continue;
            }
            let still_inert = top_modal.is_some_and(|top| entry.modal_scope != Some(top));
            if !still_inert {
                entry.modal_suppressed = false;
                if entry.controlled_open_this_frame {
                    needs_reopen = true;
                }
            }
        }
        needs_reopen
    }
}

/// A menu closed by [`MenuWindowState::close_unregistered`].
pub(crate) struct InertMenu {
    /// The menu panel's focus.
    pub(crate) focus: FocusId,
    /// The focus the menu would have returned to on close.
    pub(crate) restore_focus: Option<FocusId>,
    pub(crate) on_close: Option<MenuCloseCallback>,
}

fn menu_items_height(items: &[MenuItem]) -> f32 {
    items
        .iter()
        .map(|it| {
            if matches!(it.kind, MenuItemKind::Separator) {
                MENU_SEPARATOR_HEIGHT
            } else {
                MENU_ROW_HEIGHT
            }
        })
        .sum()
}

fn first_navigable(items: &[MenuItem]) -> Option<usize> {
    items.iter().position(MenuItem::is_navigable)
}

fn last_navigable(items: &[MenuItem]) -> Option<usize> {
    items.iter().rposition(MenuItem::is_navigable)
}

fn next_navigable(items: &[MenuItem], cur: Option<usize>, delta: isize) -> Option<usize> {
    let n = items.len();
    if n == 0 {
        return None;
    }
    let start = match cur {
        Some(c) if c < n => c,
        _ => {
            return if delta >= 0 {
                first_navigable(items)
            } else {
                last_navigable(items)
            };
        }
    };
    for step in 1..=n {
        let idx = if delta >= 0 {
            (start + step) % n
        } else {
            (start + n - (step % n)) % n
        };
        if items[idx].is_navigable() {
            return Some(idx);
        }
    }
    None
}

/// Truncates `path` at the first missing, disabled, non-navigable, or non-submenu ancestor so
/// stale indices never survive item removals, disables, or kind changes.
fn reconcile_active_path(root: &[MenuItem], path: &mut Vec<usize>) {
    let mut cur = root;
    let mut valid_len = 0;
    for depth in 0..path.len() {
        let idx = path[depth];
        let Some(item) = cur.get(idx) else {
            break;
        };
        if !item.is_navigable() {
            break;
        }
        valid_len = depth + 1;
        if depth + 1 < path.len() {
            match &item.kind {
                MenuItemKind::Submenu(sub) => cur = sub.as_slice(),
                _ => break,
            }
        }
    }
    path.truncate(valid_len);
}

fn items_at_depth<'a>(
    root: &'a [MenuItem],
    path: &[usize],
    depth: usize,
) -> Option<&'a [MenuItem]> {
    if path.len() < depth {
        return None;
    }
    let mut cur = root;
    for &idx in path.iter().take(depth) {
        let item = cur.get(idx)?;
        if !item.is_navigable() {
            return None;
        }
        match item.kind {
            MenuItemKind::Submenu(ref sub) => cur = sub.as_slice(),
            _ => return None,
        }
    }
    Some(cur)
}

fn close_and_restore(
    menu_state: &Rc<RefCell<MenuWindowState>>,
    menu_key: u64,
    on_close: &Option<MenuCloseCallback>,
    win: &mut Window,
    app: &mut App,
) {
    let restore = menu_state.borrow_mut().close_menu(menu_key);
    if let Some(fid) = restore {
        win.focus_id(fid, app);
    } else {
        win.blur(app);
    }
    if let Some(cb) = on_close {
        cb(win, app);
    }
    win.mark_dirty();
}

#[allow(clippy::too_many_arguments)]
fn activate_item(
    item: &MenuItem,
    depth: usize,
    idx: usize,
    menu_state: &Rc<RefCell<MenuWindowState>>,
    menu_key: u64,
    on_close: &Option<MenuCloseCallback>,
    win: &mut Window,
    app: &mut App,
) {
    if !item.is_navigable() {
        return;
    }
    match &item.kind {
        MenuItemKind::Action(cb) => {
            let cb = Rc::clone(cb);
            close_and_restore(menu_state, menu_key, on_close, win, app);
            cb(win, app);
        }
        MenuItemKind::CheckBox { checked, on_toggle } => {
            let next = !*checked;
            let cb = Rc::clone(on_toggle);
            close_and_restore(menu_state, menu_key, on_close, win, app);
            cb(next, win, app);
        }
        MenuItemKind::Radio { on_select, .. } => {
            let cb = Rc::clone(on_select);
            close_and_restore(menu_state, menu_key, on_close, win, app);
            cb(win, app);
        }
        MenuItemKind::Submenu(sub) => {
            let mut st = menu_state.borrow_mut();
            let entry = st.entry_mut(menu_key);
            entry.active_path.truncate(depth);
            entry.active_path.push(idx);
            entry.reset_scroll_from(depth + 1);
            if let Some(first) = first_navigable(sub) {
                entry.active_path.push(first);
                entry.request_reveal(depth + 1);
            }
            win.mark_dirty();
        }
        MenuItemKind::Separator => {}
    }
}

struct MenuStateToken {
    key: u64,
    state: Rc<RefCell<MenuWindowState>>,
}

impl Drop for MenuStateToken {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.entries.remove(&self.key);
        }
    }
}

fn menu_state_key(window: &mut Window, id: &ElementId) -> u64 {
    let state_rc = window.menu_state();
    window
        .keyed_state(&[id], || {
            let key = state_rc.borrow_mut().alloc_key();
            MenuStateToken {
                key,
                state: Rc::clone(&state_rc),
            }
        })
        .key
}

/// Accessibility key of menu row `(parent_path, idx)`, so the focused root menu panel can name
/// the deepest active item as its active descendant.
fn menu_item_a11y_key(menu_key: u64, parent_path: &[usize], idx: usize) -> u64 {
    let mut h = DefaultHasher::new();
    menu_key.hash(&mut h);
    "menu-item".hash(&mut h);
    parent_path.hash(&mut h);
    idx.hash(&mut h);
    h.finish()
}

/// Builds and prepaints the deferred in-window overlay (dismiss backdrop + root menu + open
/// submenus) for an active menu, returning the element to paint during `Element::paint`.
#[allow(clippy::too_many_arguments)]
fn build_and_prepaint_menu_overlay(
    menu_key: u64,
    label: &str,
    items: &[MenuItem],
    anchor: Point<Pixels>,
    anchor_bounds: Option<Bounds<Pixels>>,
    focus_handle: &FocusHandle,
    on_close: Option<MenuCloseCallback>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let theme = window.theme(cx);
    let vp = window.viewport_size();
    let menu_state = window.menu_state();
    let reconciled_path = {
        let mut st = menu_state.borrow_mut();
        let entry = st.entry_mut(menu_key);
        entry.on_close = on_close.clone();
        reconcile_active_path(items, &mut entry.active_path);
        entry.active_path.clone()
    };
    let active_path = reconciled_path.as_slice();
    let deepest_active_key = active_path
        .split_last()
        .map(|(&idx, parent_path)| menu_item_a11y_key(menu_key, parent_path, idx));

    // Full-viewport transparent dismiss backdrop placed behind the menu panels.
    let state_bd_l = Rc::clone(&menu_state);
    let close_bd_l = on_close.clone();
    let state_bd_r = Rc::clone(&menu_state);
    let close_bd_r = on_close.clone();
    let backdrop = div()
        .id(("menu-backdrop", menu_key))
        .absolute()
        .inset_0()
        .w(vp.width)
        .h(vp.height)
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, win, app| {
            close_and_restore(&state_bd_l, menu_key, &close_bd_l, win, app);
            win.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, move |_, win, app| {
            close_and_restore(&state_bd_r, menu_key, &close_bd_r, win, app);
            win.stop_propagation();
        });

    let mut overlay_children: Vec<AnyElement> = vec![backdrop.into_any_element()];

    // Build root panel and each open nested submenu panel iteratively so every level flips cleanly
    // inside the viewport and paints above its parent.
    let items_rc = Rc::new(items.to_vec());
    let mut level_items: &[MenuItem] = items;
    let mut level_label = label.to_string();
    let mut parent_panel_bounds: Option<Bounds<Pixels>> = None;
    let mut parent_scroll_y: f32 = 0.0;
    let max_levels = active_path.len().max(1);
    let max_vp_h = (vp.height.0 - 2.0 * MENU_EDGE_MARGIN).max(1.0);
    let min_side_h = (MENU_BORDER * 2.0 + MENU_PAD_Y * 2.0 + MENU_ROW_HEIGHT).min(max_vp_h);

    for depth in 0..max_levels {
        if depth > 0 {
            let parent_idx = active_path[depth - 1];
            match level_items.get(parent_idx) {
                Some(MenuItem {
                    label: sub_lbl,
                    disabled: false,
                    kind: MenuItemKind::Submenu(sub_items),
                    ..
                }) => {
                    level_items = sub_items.as_slice();
                    level_label = sub_lbl.clone();
                }
                _ => break,
            }
        }

        let active_at_depth = active_path.get(depth).copied();
        let panel_menu_state = window.menu_state();
        let (scroll_handle, should_reveal) = {
            let mut st = panel_menu_state.borrow_mut();
            let entry = st.entry_mut(menu_key);
            (
                entry.scroll_handle_for_depth(depth),
                entry.take_reveal(depth),
            )
        };

        let natural_h = (MENU_BORDER * 2.0 + MENU_PAD_Y * 2.0 + menu_items_height(level_items))
            .max(MENU_ROW_HEIGHT);
        let (flip_up_root, panel_max_h) = if depth == 0 {
            let (space_below, space_above) = if let Some(ab) = anchor_bounds {
                (
                    vp.height.0
                        - (ab.origin.y.0 + ab.size.height.0 + MENU_ANCHOR_GAP)
                        - MENU_EDGE_MARGIN,
                    ab.origin.y.0 - MENU_ANCHOR_GAP - MENU_EDGE_MARGIN,
                )
            } else {
                (
                    vp.height.0 - anchor.y.0 - MENU_EDGE_MARGIN,
                    anchor.y.0 - MENU_EDGE_MARGIN,
                )
            };
            let flip_up = space_below < natural_h && space_above > space_below;
            let chosen_space = if flip_up { space_above } else { space_below };
            let capped_h = if chosen_space >= min_side_h {
                chosen_space.min(max_vp_h)
            } else {
                max_vp_h
            };
            (flip_up, capped_h)
        } else {
            (false, max_vp_h)
        };

        let mut panel = div()
            .id(("menu-panel", menu_key.wrapping_add(depth as u64 * 31)))
            .flex()
            .flex_col()
            .min_w(px(180.0))
            .max_w(px(320.0))
            .max_h(px(panel_max_h))
            .overflow_y_scroll()
            .track_scroll(&scroll_handle)
            .py(px(MENU_PAD_Y))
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
            .a11y_role(AccessibilityRole::Menu)
            .a11y_name(level_label.clone());

        // Attach focus + capture-phase keyboard navigation onto the root menu panel.
        if depth == 0 {
            if let Some(active_key) = deepest_active_key {
                panel = panel.a11y_active_descendant(active_key);
            }
            let st_key = Rc::clone(&panel_menu_state);
            let items_key = Rc::clone(&items_rc);
            let close_key = on_close.clone();
            panel = panel.track_focus(focus_handle).capture_key_down(
                move |ev: &KeyDownEvent, win, app| {
                    let mods = ev.keystroke.modifiers;
                    let key = ev.keystroke.key.as_str();
                    match key {
                        "down" => {
                            let mut st = st_key.borrow_mut();
                            let entry = st.entry_mut(menu_key);
                            reconcile_active_path(&items_key, &mut entry.active_path);
                            let d = entry.active_path.len().saturating_sub(1);
                            if let Some(slice) = items_at_depth(&items_key, &entry.active_path, d) {
                                let cur = entry.active_path.get(d).copied();
                                if let Some(next) = next_navigable(slice, cur, 1) {
                                    if entry.active_path.len() <= d {
                                        entry.active_path.push(next);
                                    } else {
                                        entry.active_path[d] = next;
                                    }
                                    entry.request_reveal(d);
                                }
                            }
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "up" => {
                            let mut st = st_key.borrow_mut();
                            let entry = st.entry_mut(menu_key);
                            reconcile_active_path(&items_key, &mut entry.active_path);
                            let d = entry.active_path.len().saturating_sub(1);
                            if let Some(slice) = items_at_depth(&items_key, &entry.active_path, d) {
                                let cur = entry.active_path.get(d).copied();
                                if let Some(prev) = next_navigable(slice, cur, -1) {
                                    if entry.active_path.len() <= d {
                                        entry.active_path.push(prev);
                                    } else {
                                        entry.active_path[d] = prev;
                                    }
                                    entry.request_reveal(d);
                                }
                            }
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "home" => {
                            let mut st = st_key.borrow_mut();
                            let entry = st.entry_mut(menu_key);
                            reconcile_active_path(&items_key, &mut entry.active_path);
                            let d = entry.active_path.len().saturating_sub(1);
                            if let Some(slice) = items_at_depth(&items_key, &entry.active_path, d)
                                && let Some(first) = first_navigable(slice)
                            {
                                if entry.active_path.len() <= d {
                                    entry.active_path.push(first);
                                } else {
                                    entry.active_path[d] = first;
                                }
                                entry.request_reveal(d);
                            }
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "end" => {
                            let mut st = st_key.borrow_mut();
                            let entry = st.entry_mut(menu_key);
                            reconcile_active_path(&items_key, &mut entry.active_path);
                            let d = entry.active_path.len().saturating_sub(1);
                            if let Some(slice) = items_at_depth(&items_key, &entry.active_path, d)
                                && let Some(last) = last_navigable(slice)
                            {
                                if entry.active_path.len() <= d {
                                    entry.active_path.push(last);
                                } else {
                                    entry.active_path[d] = last;
                                }
                                entry.request_reveal(d);
                            }
                            win.mark_dirty();
                            win.stop_propagation();
                        }
                        "right" => {
                            let mut st = st_key.borrow_mut();
                            let entry = st.entry_mut(menu_key);
                            reconcile_active_path(&items_key, &mut entry.active_path);
                            let d = entry.active_path.len().saturating_sub(1);
                            if let Some(slice) = items_at_depth(&items_key, &entry.active_path, d)
                                && let Some(&idx) = entry.active_path.get(d)
                                && let Some(item) = slice.get(idx)
                                && item.is_navigable()
                                && let MenuItemKind::Submenu(ref sub) = item.kind
                                && let Some(first) = first_navigable(sub)
                            {
                                let sub_depth = entry.active_path.len();
                                entry.reset_scroll_from(sub_depth);
                                entry.active_path.push(first);
                                entry.request_reveal(sub_depth);
                                win.mark_dirty();
                            }
                            win.stop_propagation();
                        }
                        "left" => {
                            let mut st = st_key.borrow_mut();
                            let entry = st.entry_mut(menu_key);
                            reconcile_active_path(&items_key, &mut entry.active_path);
                            if entry.active_path.len() > 1 {
                                entry.active_path.pop();
                                let new_len = entry.active_path.len();
                                entry.reset_scroll_from(new_len);
                                if let Some(parent_d) = new_len.checked_sub(1) {
                                    entry.request_reveal(parent_d);
                                }
                                win.mark_dirty();
                            }
                            win.stop_propagation();
                        }
                        "enter" | "space" => {
                            let selected_item = {
                                let mut st = st_key.borrow_mut();
                                st.entries.get_mut(&menu_key).and_then(|entry| {
                                    reconcile_active_path(&items_key, &mut entry.active_path);
                                    let d = entry.active_path.len().checked_sub(1)?;
                                    let slice = items_at_depth(&items_key, &entry.active_path, d)?;
                                    let idx = *entry.active_path.get(d)?;
                                    let item = slice.get(idx)?;
                                    item.is_navigable().then(|| (d, idx, item.clone()))
                                })
                            };
                            if let Some((d, idx, item)) = selected_item {
                                activate_item(
                                    &item, d, idx, &st_key, menu_key, &close_key, win, app,
                                );
                            }
                            win.stop_propagation();
                        }
                        "escape" => {
                            let popped_sub = {
                                let mut st = st_key.borrow_mut();
                                let entry = st.entry_mut(menu_key);
                                reconcile_active_path(&items_key, &mut entry.active_path);
                                if entry.active_path.len() > 1 {
                                    entry.active_path.pop();
                                    let new_len = entry.active_path.len();
                                    entry.reset_scroll_from(new_len);
                                    if let Some(parent_d) = new_len.checked_sub(1) {
                                        entry.request_reveal(parent_d);
                                    }
                                    true
                                } else {
                                    false
                                }
                            };
                            if popped_sub {
                                win.mark_dirty();
                            } else {
                                close_and_restore(&st_key, menu_key, &close_key, win, app);
                            }
                            win.stop_propagation();
                        }
                        "tab" | "backtab" => {
                            close_and_restore(&st_key, menu_key, &close_key, win, app);
                            win.stop_propagation();
                        }
                        _ => {
                            // Typeahead matching for printable single characters without modifiers.
                            if !mods.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META)
                                && let Some(ch) = ev
                                    .keystroke
                                    .key_char
                                    .as_deref()
                                    .and_then(|s| s.chars().next())
                                    .or_else(|| {
                                        (key.chars().count() == 1)
                                            .then(|| key.chars().next())
                                            .flatten()
                                    })
                                && !ch.is_control()
                            {
                                let lower_ch = ch.to_lowercase().to_string();
                                let mut st = st_key.borrow_mut();
                                let entry = st.entry_mut(menu_key);
                                let now = Instant::now();
                                if now.duration_since(entry.typeahead_at) > TYPEAHEAD_RESET {
                                    entry.typeahead.clear();
                                }
                                entry.typeahead_at = now;
                                let repeat_same = entry.typeahead == lower_ch;
                                if !repeat_same {
                                    entry.typeahead.push_str(&lower_ch);
                                }
                                let query = entry.typeahead.clone();
                                reconcile_active_path(&items_key, &mut entry.active_path);
                                let d = entry.active_path.len().saturating_sub(1);
                                if let Some(slice) =
                                    items_at_depth(&items_key, &entry.active_path, d)
                                {
                                    let n = slice.len();
                                    let cur = entry.active_path.get(d).copied().unwrap_or(0);
                                    let start_offset = if repeat_same { 1 } else { 0 };
                                    for step in start_offset..(n + start_offset) {
                                        let idx = (cur + step) % n;
                                        if slice[idx].is_navigable()
                                            && slice[idx].label.to_lowercase().starts_with(&query)
                                        {
                                            if entry.active_path.len() <= d {
                                                entry.active_path.push(idx);
                                            } else {
                                                entry.active_path[d] = idx;
                                            }
                                            entry.request_reveal(d);
                                            win.mark_dirty();
                                            break;
                                        }
                                    }
                                }
                                win.stop_propagation();
                            }
                        }
                    }
                },
            );
        }

        // Populate rows for this menu level.
        for (idx, item) in level_items.iter().enumerate() {
            if matches!(item.kind, MenuItemKind::Separator) {
                panel = panel.child(
                    div()
                        .flex_shrink_0()
                        .w_full()
                        .h(px(1.0))
                        .my(px(4.0))
                        .bg(theme.border)
                        .a11y_role(AccessibilityRole::Splitter),
                );
                continue;
            }

            let is_active = active_at_depth == Some(idx);
            let is_submenu = matches!(item.kind, MenuItemKind::Submenu(_));
            let submenu_open =
                is_submenu && !item.disabled && is_active && active_path.len() > depth + 1;

            let (role, checked_opt, prefix_glyph) = match &item.kind {
                MenuItemKind::Action(_) => (AccessibilityRole::MenuItem, None, " "),
                MenuItemKind::CheckBox { checked, .. } => (
                    AccessibilityRole::MenuItemCheckBox,
                    Some(*checked),
                    if *checked { "✓" } else { " " },
                ),
                MenuItemKind::Radio { selected, .. } => (
                    AccessibilityRole::MenuItemRadio,
                    Some(*selected),
                    if *selected { "●" } else { " " },
                ),
                MenuItemKind::Submenu(_) => (AccessibilityRole::MenuItem, None, " "),
                MenuItemKind::Separator => unreachable!(),
            };

            let mut row = div()
                .id((
                    "menu-item",
                    menu_key
                        .wrapping_mul(31)
                        .wrapping_add((depth as u64) << 16)
                        .wrapping_add(idx as u64),
                ))
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .h(px(MENU_ROW_HEIGHT))
                .px(px(10.0))
                .mx(px(4.0))
                .rounded(theme.radius_sm)
                .bg(if is_active && !item.disabled {
                    theme.accent
                } else {
                    crate::color::transparent_black()
                })
                .text_color(if item.disabled {
                    theme.text_disabled
                } else if is_active {
                    theme.text_on_accent
                } else {
                    theme.text
                })
                .a11y_role(role)
                .a11y_key(menu_item_a11y_key(menu_key, &active_path[..depth], idx))
                .a11y_name(item.label.clone())
                .a11y_disabled(item.disabled)
                .a11y_selected(is_active);

            if let Some(checked) = checked_opt {
                row = row.a11y_checked(checked);
            }
            if is_submenu {
                row = row.a11y_expanded(submenu_open);
            }
            if let Some(ref sc) = item.shortcut {
                row = row.a11y_description(sc.clone());
            }

            if item.disabled {
                row = row.opacity(0.55);
            } else {
                let st_hover = Rc::clone(&panel_menu_state);
                let sub_first = match &item.kind {
                    MenuItemKind::Submenu(sub) => first_navigable(sub),
                    _ => None,
                };
                row = row.cursor_pointer().on_hover(move |hovered, win, _| {
                    if hovered {
                        let mut st = st_hover.borrow_mut();
                        let entry = st.entry_mut(menu_key);
                        let changing_item = entry.active_path.get(depth).copied() != Some(idx);
                        let opening_sub =
                            sub_first.is_some() && entry.active_path.len() <= depth + 1;
                        if changing_item || opening_sub {
                            entry.active_path.truncate(depth);
                            entry.active_path.push(idx);
                            entry.reset_scroll_from(depth + 1);
                            if let Some(first) = sub_first {
                                entry.active_path.push(first);
                                entry.request_reveal(depth + 1);
                            }
                            win.mark_dirty();
                        }
                    }
                });

                let item_clone = item.clone();
                let items_click = Rc::clone(&items_rc);
                let st_click = Rc::clone(&panel_menu_state);
                let close_click = on_close.clone();
                row = row.on_click(move |_, win, app| {
                    let valid = {
                        let mut st = st_click.borrow_mut();
                        st.entries.get_mut(&menu_key).is_some_and(|entry| {
                            reconcile_active_path(&items_click, &mut entry.active_path);
                            items_at_depth(&items_click, &entry.active_path, depth)
                                .and_then(|slice| slice.get(idx))
                                .is_some_and(MenuItem::is_navigable)
                        })
                    };
                    if valid {
                        activate_item(
                            &item_clone,
                            depth,
                            idx,
                            &st_click,
                            menu_key,
                            &close_click,
                            win,
                            app,
                        );
                    }
                    win.stop_propagation();
                });
            }

            let left = div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(14.0))
                        .child(TextElement::new(prefix_glyph).decorative()),
                )
                .child(TextElement::new(item.label.clone()).decorative());

            row = row.child(left);

            if let Some(ref sc) = item.shortcut {
                row = row.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(if is_active && !item.disabled {
                            theme.text_on_accent.opacity(0.85)
                        } else {
                            theme.text_muted
                        })
                        .child(TextElement::new(sc.clone()).decorative()),
                );
            } else if is_submenu {
                row = row.child(TextElement::new("▸").decorative());
            }

            panel = panel.child(row);
        }

        // Measure panel dimensions so we can flip at window edges and reveal active items.
        let mut measured_panel = panel.into_any_element();
        let plid = measured_panel.request_layout(window, cx);
        window.compute_sublayout(plid, vp);
        let panel_size = window.layout_bounds(plid, Point::ZERO).size;
        let content_size = window.content_size(plid);
        let max_scroll_y = (content_size.height.0 - panel_size.height.0).max(0.0);
        scroll_handle.update_layout(panel_size, content_size, point(px(0.0), px(max_scroll_y)));
        if should_reveal
            && let Some(idx) = active_at_depth
            && idx < level_items.len()
        {
            let offset_before = menu_items_height(&level_items[..idx]);
            let row_top = if idx == 0 {
                0.0
            } else {
                MENU_PAD_Y + offset_before
            };
            let row_bottom = if idx + 1 == level_items.len() {
                content_size.height.0
            } else {
                MENU_BORDER + MENU_PAD_Y + offset_before + MENU_ROW_HEIGHT + MENU_BORDER
            };
            scroll_handle.scroll_into_view(Bounds::new(
                point(px(0.0), px(row_top)),
                Size::new(px(1.0), px((row_bottom - row_top).max(1.0))),
            ));
        }

        let pw = panel_size.width.0.max(180.0);
        let ph = panel_size.height.0.min(max_vp_h);

        let (corner, pos) = if depth == 0 {
            if let Some(ab) = anchor_bounds {
                let x = ab.origin.x.0.clamp(
                    MENU_EDGE_MARGIN,
                    (vp.width.0 - pw - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN),
                );
                if flip_up_root {
                    (
                        AnchorCorner::BottomLeft,
                        point(px(x), px(ab.origin.y.0 - MENU_ANCHOR_GAP)),
                    )
                } else {
                    (
                        AnchorCorner::TopLeft,
                        point(
                            px(x),
                            px(ab.origin.y.0 + ab.size.height.0 + MENU_ANCHOR_GAP),
                        ),
                    )
                }
            } else {
                let flip_left = anchor.x.0 + pw > vp.width.0 - MENU_EDGE_MARGIN
                    && anchor.x.0 - pw >= MENU_EDGE_MARGIN;
                let c = match (flip_left, flip_up_root) {
                    (false, false) => AnchorCorner::TopLeft,
                    (true, false) => AnchorCorner::TopRight,
                    (false, true) => AnchorCorner::BottomLeft,
                    (true, true) => AnchorCorner::BottomRight,
                };
                (c, anchor)
            }
        } else {
            // Submenu anchored alongside the active parent item row (accounting for parent scroll).
            let parent_b = parent_panel_bounds.unwrap_or_default();
            let parent_idx = active_path[depth - 1];
            let parent_items = items_at_depth(items, active_path, depth - 1).unwrap_or(&[]);
            let row_offset_y =
                menu_items_height(&parent_items[..parent_idx.min(parent_items.len())]);
            let item_top =
                parent_b.origin.y.0 + MENU_BORDER + MENU_PAD_Y + row_offset_y - parent_scroll_y;
            let right_edge = parent_b.origin.x.0 + parent_b.size.width.0 - 2.0;
            let flip_left = right_edge + pw > vp.width.0 - MENU_EDGE_MARGIN
                && parent_b.origin.x.0 - pw >= MENU_EDGE_MARGIN;
            let x = if flip_left {
                parent_b.origin.x.0 - pw + 2.0
            } else {
                right_edge
            };
            let y = item_top.clamp(
                MENU_EDGE_MARGIN,
                (vp.height.0 - ph - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN),
            );
            (AnchorCorner::TopLeft, point(px(x), px(y)))
        };

        // Compute the snapped origin so nested submenus know this panel's screen rect.
        let mut snapped_origin = match corner {
            AnchorCorner::TopLeft => pos,
            AnchorCorner::TopRight => point(pos.x - px(pw), pos.y),
            AnchorCorner::BottomLeft => point(pos.x, pos.y - px(ph)),
            AnchorCorner::BottomRight => point(pos.x - px(pw), pos.y - px(ph)),
        };
        let max_x = (vp.width.0 - pw - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN);
        let max_y = (vp.height.0 - ph - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN);
        snapped_origin.x = px(snapped_origin.x.0.clamp(MENU_EDGE_MARGIN, max_x));
        snapped_origin.y = px(snapped_origin.y.0.clamp(MENU_EDGE_MARGIN, max_y));
        parent_panel_bounds = Some(Bounds::new(snapped_origin, panel_size));
        parent_scroll_y = scroll_handle.offset().y.0;

        let anchored_panel = anchored()
            .position(pos)
            .anchor(corner)
            .snap_to_window_with_margin(px(MENU_EDGE_MARGIN))
            .child(measured_panel);
        overlay_children.push(anchored_panel.into_any_element());

        // Only continue to next depth if a submenu is actually open past `depth`.
        if depth + 1 >= active_path.len() {
            break;
        }
    }

    let container = div()
        .id(("menu-overlay-root", menu_key))
        .absolute()
        .inset_0()
        .w(vp.width)
        .h(vp.height)
        .children(overlay_children);

    let mut deferred_el = deferred(container).with_priority(80).into_any_element();
    let olid = deferred_el.request_layout(window, cx);
    window.compute_sublayout(olid, vp);
    deferred_el.prepaint_with_origin(Point::ZERO, window, cx);
    deferred_el
}

/// Standalone declarative in-window [`Menu`] overlay (`menu()`).
pub struct Menu {
    id: ElementId,
    label: String,
    open: bool,
    anchor: Point<Pixels>,
    anchor_bounds: Option<Bounds<Pixels>>,
    items: Vec<MenuItem>,
    on_close: Option<MenuCloseCallback>,
}

/// Creates a standalone accessible [`Menu`] overlay.
pub fn menu(id: impl Into<ElementId>) -> Menu {
    Menu {
        id: id.into(),
        label: "Menu".to_string(),
        open: false,
        anchor: Point::ZERO,
        anchor_bounds: None,
        items: Vec::new(),
        on_close: None,
    }
}

impl Menu {
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn anchor(mut self, position: Point<Pixels>) -> Self {
        self.anchor = position;
        self
    }

    pub fn anchor_bounds(mut self, bounds: Bounds<Pixels>) -> Self {
        self.anchor_bounds = Some(bounds);
        self
    }

    pub fn item(mut self, item: MenuItem) -> Self {
        self.items.push(item);
        self
    }

    pub fn items(mut self, items: impl IntoIterator<Item = MenuItem>) -> Self {
        self.items.extend(items);
        self
    }

    pub fn on_close(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

pub struct MenuLayoutState {
    key: u64,
}

impl Element for Menu {
    type RequestLayoutState = MenuLayoutState;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, MenuLayoutState) {
        let key = menu_state_key(window, &self.id);
        let style = crate::style::Style {
            position: crate::style::Position::Absolute,
            ..Default::default()
        };
        (window.request_layout(&style, &[]), MenuLayoutState { key })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        req: &mut MenuLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if window.is_inert() {
            return None;
        }
        let key = req.key;
        let state_rc = window.menu_state();
        let modal_scope = window.current_modal_scope_key();
        if !self.open {
            let mut st = state_rc.borrow_mut();
            if let Some(entry) = st.entries.get_mut(&key) {
                entry.modal_scope = modal_scope;
                entry.modal_suppressed = false;
                entry.controlled_open_this_frame = false;
                if entry.open {
                    let _ = st.close_menu(key);
                }
            }
            return None;
        }

        let outside_active_modal = window.is_outside_active_modal();
        {
            let mut st = state_rc.borrow_mut();
            let entry = st.entry_mut(key);
            entry.modal_scope = modal_scope;
            entry.controlled_open_this_frame = true;
            if entry.modal_suppressed || outside_active_modal {
                entry.modal_suppressed = true;
                if entry.open {
                    entry.on_close = self.on_close.clone();
                }
                return None;
            }
        }

        let (focus_handle, newly_opened) = {
            let mut st = state_rc.borrow_mut();
            let was_open = st.is_open(key);
            if !was_open {
                let initial = first_navigable(&self.items);
                let fh = st.open_menu(
                    key,
                    self.anchor,
                    self.anchor_bounds,
                    window.focused_id(),
                    initial,
                );
                (fh, true)
            } else {
                let entry = st.entry_mut(key);
                (entry.focus_handle.clone(), false)
            }
        };

        let overlay = build_and_prepaint_menu_overlay(
            key,
            &self.label,
            &self.items,
            self.anchor,
            self.anchor_bounds,
            &focus_handle,
            self.on_close.clone(),
            window,
            cx,
        );

        if newly_opened {
            window.focus(&focus_handle, cx);
        }

        Some(overlay)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut MenuLayoutState,
        prepaint: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(overlay) = prepaint {
            overlay.paint(window, cx);
        }
    }
}

/// Accessible button that opens an anchored [`Menu`] overlay on click, Enter, Space, Down, or Up.
pub struct MenuButton {
    id: ElementId,
    label: String,
    variant: ButtonVariant,
    focus: Option<FocusHandle>,
    disabled: bool,
    a11y_name: Option<String>,
    items: Vec<MenuItem>,
}

/// Creates a themed, keyboard-accessible [`MenuButton`].
pub fn menu_button(id: impl Into<ElementId>, label: impl Into<String>) -> MenuButton {
    MenuButton {
        id: id.into(),
        label: label.into(),
        variant: ButtonVariant::Secondary,
        focus: None,
        disabled: false,
        a11y_name: None,
        items: Vec::new(),
    }
}

impl MenuButton {
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn primary(mut self) -> Self {
        self.variant = ButtonVariant::Primary;
        self
    }

    pub fn secondary(mut self) -> Self {
        self.variant = ButtonVariant::Secondary;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.variant = ButtonVariant::Ghost;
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

    pub fn a11y_name(mut self, name: impl Into<String>) -> Self {
        self.a11y_name = Some(name.into());
        self
    }

    pub fn item(mut self, item: MenuItem) -> Self {
        self.items.push(item);
        self
    }

    pub fn items(mut self, items: impl IntoIterator<Item = MenuItem>) -> Self {
        self.items.extend(items);
        self
    }
}

pub struct MenuButtonLayoutState {
    trigger: AnyElement,
    key: u64,
}

pub struct MenuButtonPrepaintState {
    overlay: Option<AnyElement>,
}

impl Element for MenuButton {
    type RequestLayoutState = MenuButtonLayoutState;
    type PrepaintState = MenuButtonPrepaintState;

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
        let key = menu_state_key(window, &self.id);
        if self.disabled {
            let _ = window.menu_state().borrow_mut().close_menu(key);
        } else if self.focus.is_none() {
            // Like the built-in controls, keep a Tab stop across frames without `track_focus`.
            self.focus = Some(control_focus(window, &self.id, None));
        }
        let is_open = !self.disabled && window.menu_state().borrow().is_open(key);
        let (bg, hover_bg, active_bg, fg, border_color) = match self.variant {
            ButtonVariant::Primary => (
                theme.accent,
                theme.accent_hover,
                theme.accent_active,
                theme.text_on_accent,
                theme.accent,
            ),
            ButtonVariant::Secondary => (
                theme.surface_elevated,
                theme.surface_hover,
                theme.surface_active,
                theme.text,
                theme.border,
            ),
            ButtonVariant::Ghost => (
                crate::color::transparent_black(),
                theme.surface_hover,
                theme.surface_active,
                theme.text,
                crate::color::transparent_black(),
            ),
            ButtonVariant::Danger => (
                theme.danger,
                theme.danger.opacity(0.88),
                theme.danger.opacity(0.75),
                theme.text_on_accent,
                theme.danger,
            ),
        };

        let a11y_label = self.a11y_name.clone().unwrap_or_else(|| self.label.clone());
        let mut el = div()
            .id(("menu-button-trigger", key))
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .px(px(14.0))
            .py(px(8.0))
            .rounded(theme.radius_md)
            .border_1()
            .border_color(if theme.high_contrast {
                theme.border_strong
            } else {
                border_color
            })
            .bg(bg)
            .text_color(if self.disabled {
                theme.text_disabled
            } else {
                fg
            })
            .whitespace_nowrap()
            .a11y_role(AccessibilityRole::Button)
            .a11y_name(a11y_label)
            .a11y_expanded(is_open)
            .a11y_disabled(self.disabled);

        if self.disabled {
            el = el.opacity(0.55);
        } else {
            let state_rc = window.menu_state();
            let first_idx = first_navigable(&self.items);
            let last_idx = last_navigable(&self.items);
            let btn_focus = self.focus.clone();

            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .focus(move |s| s.border_2().border_color(theme.focus_ring));
            if let Some(ref focus) = self.focus {
                el = el.track_focus(focus);
            }

            let st_click = Rc::clone(&state_rc);
            let bf_click = btn_focus.clone();
            el = el.on_click(move |_, win, app| {
                let was_open = st_click.borrow().is_open(key);
                if was_open {
                    close_and_restore(&st_click, key, &None, win, app);
                } else {
                    let anchor_bounds = win
                        .current_dispatch_bounds()
                        .or_else(|| st_click.borrow().trigger_bounds(key));
                    let anchor = anchor_bounds
                        .map(|b| point(b.origin.x, b.origin.y + b.size.height))
                        .unwrap_or(Point::ZERO);
                    let restore = bf_click.as_ref().map(|f| f.id).or_else(|| win.focused_id());
                    let fh = st_click.borrow_mut().open_menu(
                        key,
                        anchor,
                        anchor_bounds,
                        restore,
                        first_idx,
                    );
                    win.focus(&fh, app);
                    win.mark_dirty();
                }
                win.stop_propagation();
            });

            let st_key = Rc::clone(&state_rc);
            el = el.on_key_down(move |ev: &KeyDownEvent, win, app| {
                let k = ev.keystroke.key.as_str();
                if matches!(k, "down" | "up") {
                    let anchor_bounds = win
                        .current_dispatch_bounds()
                        .or_else(|| st_key.borrow().trigger_bounds(key));
                    let anchor = anchor_bounds
                        .map(|b| point(b.origin.x, b.origin.y + b.size.height))
                        .unwrap_or(Point::ZERO);
                    let restore = btn_focus
                        .as_ref()
                        .map(|f| f.id)
                        .or_else(|| win.focused_id());
                    let init = if k == "up" { last_idx } else { first_idx };
                    let fh =
                        st_key
                            .borrow_mut()
                            .open_menu(key, anchor, anchor_bounds, restore, init);
                    win.focus(&fh, app);
                    win.mark_dirty();
                    win.stop_propagation();
                }
            });
        }

        let mut trigger = el
            .child(TextElement::new(self.label.clone()).decorative())
            .child(TextElement::new("▾").decorative())
            .into_any_element();
        let lid = trigger.request_layout(window, cx);
        (lid, MenuButtonLayoutState { trigger, key })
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
            return MenuButtonPrepaintState { overlay: None };
        }
        let key = req.key;
        let state_rc = window.menu_state();
        let open_info = {
            let mut st = state_rc.borrow_mut();
            let entry = st.entry_mut(key);
            entry.last_trigger_bounds = Some(bounds);
            entry.open.then(|| {
                (
                    entry.focus_handle.clone(),
                    entry.anchor,
                    entry.anchor_bounds.unwrap_or(bounds),
                )
            })
        };
        let overlay = open_info.map(|(fh, anchor, anchor_bounds)| {
            let lbl = self.a11y_name.as_deref().unwrap_or(&self.label);
            build_and_prepaint_menu_overlay(
                key,
                lbl,
                &self.items,
                anchor,
                Some(anchor_bounds),
                &fh,
                None,
                window,
                cx,
            )
        });
        MenuButtonPrepaintState { overlay }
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
        if !window.is_inert() && !self.disabled {
            window
                .menu_state()
                .borrow_mut()
                .set_trigger_bounds(req.key, bounds);
        }
        req.trigger.paint_at(bounds, window, cx);
        if let Some(overlay) = &mut prepaint.overlay {
            overlay.paint(window, cx);
        }
    }
}

/// Extension trait adding `.context_menu(id, build_items)` to any [`IntoElement`].
pub trait ContextMenuExt: IntoElement + Sized {
    /// Attaches an accessible context menu opened by right-click, the `Menu` / `ContextMenu`
    /// key, or `Shift+F10` when this element (or a focusable descendant) has focus.
    fn context_menu(
        self,
        id: impl Into<ElementId>,
        build_items: impl Fn(&mut Window, &mut App) -> Vec<MenuItem> + 'static,
    ) -> ContextMenuElement<Self::Element> {
        ContextMenuElement {
            id: id.into(),
            child: self.into_element(),
            build_items: Rc::new(build_items),
            label: "Context menu".to_string(),
        }
    }
}

impl<E: IntoElement> ContextMenuExt for E {}

/// Element wrapper attaching an accessible context menu to any child [`Element`].
pub struct ContextMenuElement<E: Element> {
    id: ElementId,
    child: E,
    build_items: ContextMenuBuilder,
    label: String,
}

impl<E: Element> ContextMenuElement<E> {
    pub fn menu_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }
}

pub struct ContextMenuLayoutState<L> {
    child: L,
    key: u64,
}

pub struct ContextMenuPrepaintState<P> {
    child_prepaint: P,
    overlay: Option<AnyElement>,
}

impl<E: Element> Element for ContextMenuElement<E> {
    type RequestLayoutState = ContextMenuLayoutState<E::RequestLayoutState>;
    type PrepaintState = ContextMenuPrepaintState<E::PrepaintState>;

    fn id(&self) -> Option<ElementId> {
        self.child.id()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let key = menu_state_key(window, &self.id);
        let (lid, child) = self.child.request_layout(id, window, cx);
        (lid, ContextMenuLayoutState { child, key })
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if window.is_inert() {
            let child_prepaint = self.child.prepaint(id, bounds, &mut req.child, window, cx);
            return ContextMenuPrepaintState {
                child_prepaint,
                overlay: None,
            };
        }

        let key = req.key;
        let dispatch_node = window.push_dispatch_node();
        let hitbox = window.insert_hitbox(
            bounds,
            HitboxBehavior::Normal,
            None,
            Some(dispatch_node),
            Some(key),
        );
        {
            let state_rc = window.menu_state();
            let node = window.dispatch_node_mut(dispatch_node);
            node.element_key = Some(key);
            node.bounds = bounds;
            node.hitbox_id = Some(hitbox);

            // Open on right-click at pointer coordinates.
            let st_rmb = Rc::clone(&state_rc);
            let build_rmb = Rc::clone(&self.build_items);
            node.mouse_down
                .push(Rc::new(move |ev: &MouseDownEvent, phase, win, app| {
                    if phase == DispatchPhase::Bubble && ev.button == MouseButton::Right {
                        let items = build_rmb(win, app);
                        let initial = first_navigable(&items);
                        let restore = win.focused_id();
                        let fh =
                            st_rmb
                                .borrow_mut()
                                .open_menu(key, ev.position, None, restore, initial);
                        win.focus(&fh, app);
                        win.mark_dirty();
                        win.stop_propagation();
                    }
                }));

            // Open on ContextMenu / Menu key or Shift+F10 when this subtree has focus.
            let st_key = Rc::clone(&state_rc);
            let build_key = Rc::clone(&self.build_items);
            node.key_down
                .push(Rc::new(move |ev: &KeyDownEvent, phase, win, app| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let is_ctx_key = ev.keystroke.key == "menu"
                        || (ev.keystroke.key == "f10"
                            && ev.keystroke.modifiers.contains(Modifiers::SHIFT));
                    if is_ctx_key {
                        let items = build_key(win, app);
                        let initial = first_navigable(&items);
                        let restore = win.focused_id();
                        let pos = point(
                            px(bounds.origin.x.0 + bounds.size.width.0 * 0.5),
                            px(bounds.origin.y.0 + bounds.size.height.0 * 0.5),
                        );
                        let fh = st_key
                            .borrow_mut()
                            .open_menu(key, pos, None, restore, initial);
                        win.focus(&fh, app);
                        win.mark_dirty();
                        win.stop_propagation();
                    }
                }));
        }

        let child_prepaint = self.child.prepaint(id, bounds, &mut req.child, window, cx);
        window.pop_dispatch_node();

        let state_rc = window.menu_state();
        let open_info = {
            let st = state_rc.borrow();
            st.entries
                .get(&key)
                .filter(|e| e.open)
                .map(|e| (e.focus_handle.clone(), e.anchor))
        };

        let overlay = open_info.map(|(fh, anchor)| {
            let items = (self.build_items)(window, cx);
            build_and_prepaint_menu_overlay(
                key,
                &self.label,
                &items,
                anchor,
                None,
                &fh,
                None,
                window,
                cx,
            )
        });

        ContextMenuPrepaintState {
            child_prepaint,
            overlay,
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(
            id,
            bounds,
            &mut req.child,
            &mut prepaint.child_prepaint,
            window,
            cx,
        );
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

    struct MenuDemoView {
        btn_focus: FocusHandle,
        area_focus: FocusHandle,
        word_wrap: bool,
        last_action: String,
    }

    impl Render for MenuDemoView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let on_new = cx.handler(|this: &mut Self, _, cx| {
                this.last_action = "New".into();
                cx.notify();
            });
            let on_wrap = cx.value_listener(|this: &mut Self, checked: bool, _, cx| {
                this.word_wrap = checked;
                this.last_action = format!("Wrap={checked}");
                cx.notify();
            });
            let on_svg = cx.handler(|this: &mut Self, _, cx| {
                this.last_action = "Export SVG".into();
                cx.notify();
            });
            let on_paste: Rc<dyn Fn(&mut Window, &mut App)> =
                Rc::new(cx.handler(|this: &mut Self, _, cx| {
                    this.last_action = "Paste".into();
                    cx.notify();
                }));

            let wrap_checked = self.word_wrap;
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .p(px(16.0))
                .child(
                    menu_button("file-btn", "File")
                        .track_focus(&self.btn_focus)
                        .item(MenuItem::action("New", on_new).shortcut("Ctrl+N"))
                        .item(MenuItem::action("Locked", |_, _| {}).disabled(true))
                        .item(MenuItem::separator())
                        .item(MenuItem::checkbox("Word Wrap", wrap_checked, on_wrap))
                        .item(MenuItem::submenu(
                            "Export",
                            [
                                MenuItem::action("PNG", |_, _| {}),
                                MenuItem::action("SVG", on_svg),
                            ],
                        )),
                )
                .child(
                    div()
                        .id("canvas-zone")
                        .w(px(220.0))
                        .h(px(80.0))
                        .track_focus(&self.area_focus)
                        .a11y_role(AccessibilityRole::Region)
                        .a11y_name("Canvas Area")
                        .child("Right-click area")
                        .context_menu("canvas-ctx", move |_, _| {
                            let paste_cb = Rc::clone(&on_paste);
                            vec![
                                MenuItem::action("Copy", |_, _| {}).shortcut("Ctrl+C"),
                                MenuItem::action("Paste", move |win, app| paste_cb(win, app))
                                    .shortcut("Ctrl+V"),
                            ]
                        }),
                )
        }
    }

    #[test]
    fn menu_button_keyboard_arrows_submenu_typeahead_checkable_and_escape_restores_focus() {
        let mut harness = TestApp::open_window(520.0, 320.0, |app| {
            app.new_entity(|cx| MenuDemoView {
                btn_focus: cx.focus_handle().tab_index(0),
                area_focus: cx.focus_handle().tab_index(1),
                word_wrap: false,
                last_action: String::new(),
            })
        });

        let btn = harness.find_by_name("File").expect("menu button");
        assert_eq!(btn.role, AccessibilityRole::Button);
        assert_eq!(btn.expanded, Some(false));

        // Focus menu button and press Down to open menu.
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("File".to_string())
        );

        harness.press_key("down", Modifiers::empty());
        let menus = harness.find_by_role(AccessibilityRole::Menu);
        assert_eq!(menus.len(), 1, "menu overlay should open");
        assert_eq!(harness.find_by_name("File").unwrap().expanded, Some(true));

        // Verify disabled item, shortcut description, and checkbox role/state in a11y tree.
        let new_item = harness.find_by_name("New").unwrap();
        assert_eq!(new_item.role, AccessibilityRole::MenuItem);
        assert_eq!(new_item.description.as_deref(), Some("Ctrl+N"));
        assert_eq!(new_item.selected, Some(true));

        let locked = harness.find_by_name("Locked").unwrap();
        assert!(locked.disabled);

        let wrap_item = harness.find_by_name("Word Wrap").unwrap();
        assert_eq!(wrap_item.role, AccessibilityRole::MenuItemCheckBox);
        assert_eq!(wrap_item.checked, Some(false));

        // Down skips disabled "Locked" and separator, landing directly on "Word Wrap".
        harness.press_key("down", Modifiers::empty());
        assert_eq!(
            harness.find_by_name("Word Wrap").unwrap().selected,
            Some(true)
        );

        // Enter activates checkable item, closes menu, and restores focus to "File" button!
        harness.press_key("enter", Modifiers::empty());
        assert!(harness.read_root().word_wrap);
        assert_eq!(harness.read_root().last_action, "Wrap=true");
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("File".to_string()),
            "focus must return to menu button after item activation"
        );

        // Re-open menu with Enter, typeahead 'e' jumps to "Export", Right opens submenu,
        // Down highlights "SVG", Enter activates "Export SVG"!
        harness.press_key("enter", Modifiers::empty());
        harness.press_key("e", Modifiers::empty());
        assert_eq!(harness.find_by_name("Export").unwrap().selected, Some(true));
        harness.press_key("right", Modifiers::empty());
        assert_eq!(
            harness.find_by_role(AccessibilityRole::Menu).len(),
            2,
            "submenu should open as second Menu"
        );
        assert_eq!(harness.find_by_name("Export").unwrap().expanded, Some(true));
        harness.press_key("down", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().last_action, "Export SVG");
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());

        // Re-open and press Escape: closes menu and restores focus to opener.
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::Menu).len(), 1);
        harness.press_key("escape", Modifiers::empty());
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("File".to_string()),
            "Escape should restore focus to opener"
        );
    }

    #[test]
    fn context_menu_opens_on_right_click_and_context_menu_key() {
        let mut harness = TestApp::open_window(520.0, 320.0, |app| {
            app.new_entity(|cx| MenuDemoView {
                btn_focus: cx.focus_handle().tab_index(0),
                area_focus: cx.focus_handle().tab_index(1),
                word_wrap: false,
                last_action: String::new(),
            })
        });

        // Right-click opens context menu.
        assert!(harness.right_click_by_name("Canvas Area"));
        assert_eq!(harness.find_by_role(AccessibilityRole::Menu).len(), 1);
        harness.assert_has_node(AccessibilityRole::MenuItem, "Copy");
        harness.assert_has_node(AccessibilityRole::MenuItem, "Paste");

        // Escape closes it.
        harness.press_key("escape", Modifiers::empty());
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());

        // Focus Canvas Area and open via Menu / ContextMenu key, then select Paste with typeahead + Enter.
        assert!(harness.click_by_name("Canvas Area"));
        harness.press_key("menu", Modifiers::empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::Menu).len(), 1);
        harness.press_key("p", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().last_action, "Paste");
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Canvas Area".to_string()),
            "closing context menu should restore focus to Canvas Area"
        );
    }

    #[test]
    fn menu_clicking_hovered_submenu_preserves_keyboard_navigation() {
        struct SubmenuClickView {
            activated: String,
        }

        impl Render for SubmenuClickView {
            fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let on_png = cx.handler(|this: &mut Self, _, cx| {
                    this.activated = "PNG".into();
                    cx.notify();
                });
                let on_svg = cx.handler(|this: &mut Self, _, cx| {
                    this.activated = "SVG".into();
                    cx.notify();
                });
                div()
                    .size_full()
                    .p(px(20.0))
                    .child(menu_button("menu", "Menu trigger").item(MenuItem::submenu(
                        "Export",
                        [
                            MenuItem::action("PNG", on_png),
                            MenuItem::action("SVG", on_svg),
                        ],
                    )))
            }
        }

        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| SubmenuClickView {
                activated: String::new(),
            })
        });

        // Open menu and click the "Export" submenu row (which hovers then clicks it).
        assert!(harness.click_by_name("Menu trigger"));
        assert!(harness.click_by_name("Export"));
        assert_eq!(harness.find_by_name("Export").unwrap().expanded, Some(true));
        assert_eq!(harness.find_by_name("PNG").unwrap().selected, Some(true));
        assert_eq!(harness.find_by_name("SVG").unwrap().selected, Some(false));

        // Down must advance inside the submenu to SVG, not get stuck on a duplicated path depth.
        harness.press_key("down", Modifiers::empty());
        assert_eq!(harness.find_by_name("PNG").unwrap().selected, Some(false));
        assert_eq!(harness.find_by_name("SVG").unwrap().selected, Some(true));

        // Clicking "Export" again resets the submenu highlight cleanly to PNG; Down moves to SVG again.
        assert!(harness.click_by_name("Export"));
        assert_eq!(harness.find_by_name("PNG").unwrap().selected, Some(true));
        harness.press_key("down", Modifiers::empty());
        assert_eq!(harness.find_by_name("SVG").unwrap().selected, Some(true));

        // Enter activates SVG and closes the menu.
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().activated, "SVG");
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());
    }

    #[test]
    fn menu_button_keyboard_open_anchors_to_trigger_bounds() {
        struct AnchoredMenuView;

        impl Render for AnchoredMenuView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().p(px(100.0)).child(
                    menu_button("menu", "Menu trigger")
                        .item(MenuItem::action("Do something", |_, _| {})),
                )
            }
        }

        let mut harness =
            TestApp::open_window(500.0, 400.0, |app| app.new_entity(|_| AnchoredMenuView));

        let trigger = harness.find_by_name("Menu trigger").unwrap();
        assert_eq!(trigger.bounds.origin.x, px(100.0));
        assert_eq!(trigger.bounds.origin.y, px(100.0));

        // Measure pointer-anchored menu bounds as the reference.
        assert!(harness.click_by_name("Menu trigger"));
        let pointer_bounds = harness.find_by_role(AccessibilityRole::Menu)[0].bounds;
        assert_eq!(pointer_bounds.origin.x, trigger.bounds.origin.x);
        assert!(
            pointer_bounds.origin.y >= trigger.bounds.origin.y + trigger.bounds.size.height,
            "pointer menu {:?} should anchor below trigger {:?}",
            pointer_bounds,
            trigger.bounds
        );
        harness.press_key("escape", Modifiers::empty());

        // Keyboard Enter, Space, Down, and Up must all anchor identically to pointer click.
        for key in ["enter", "space", "down", "up"] {
            harness.press_key(key, Modifiers::empty());
            let kb_bounds = harness.find_by_role(AccessibilityRole::Menu)[0].bounds;
            assert_eq!(
                kb_bounds, pointer_bounds,
                "keyboard `{key}` menu bounds must match pointer-anchored bounds"
            );
            harness.press_key("escape", Modifiers::empty());
        }
    }

    #[test]
    fn menu_button_removed_while_open_does_not_reopen_on_reinsert() {
        use crate::elements::button;

        struct RemovableMenuView {
            present: bool,
            disabled: bool,
        }

        impl Render for RemovableMenuView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut root = div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(button("other", "Other"));
                if self.present {
                    root = root.child(
                        menu_button("menu", "Menu trigger")
                            .disabled(self.disabled)
                            .item(MenuItem::action("Do something", |_, _| {})),
                    );
                }
                root
            }
        }

        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| RemovableMenuView {
                present: true,
                disabled: false,
            })
        });

        // Open MenuButton via keyboard.
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert!(harness.find_by_name("Do something").is_some());
        assert_eq!(
            harness.find_by_name("Menu trigger").unwrap().expanded,
            Some(true)
        );

        // Remove the open MenuButton for a frame, then reinsert it without activating.
        harness.update_root(|v, cx| {
            v.present = false;
            cx.notify();
        });
        assert!(harness.find_by_name("Do something").is_none());

        harness.update_root(|v, cx| {
            v.present = true;
            cx.notify();
        });
        assert!(
            harness.find_by_name("Do something").is_none(),
            "reinserted MenuButton must start closed"
        );
        assert_eq!(
            harness.find_by_name("Menu trigger").unwrap().expanded,
            Some(false)
        );
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Other".to_string())
        );
        assert_eq!(
            harness.window().menu_state().borrow().entries.len(),
            1,
            "old unmounted MenuButton runtime entry must be dropped"
        );

        // Disabling an open MenuButton must close it so re-enabling does not reopen it.
        assert!(harness.click_by_name("Menu trigger"));
        assert!(harness.find_by_name("Do something").is_some());
        harness.update_root(|v, cx| {
            v.disabled = true;
            cx.notify();
        });
        assert!(harness.find_by_name("Do something").is_none());
        harness.update_root(|v, cx| {
            v.disabled = false;
            cx.notify();
        });
        assert!(
            harness.find_by_name("Do something").is_none(),
            "re-enabling a MenuButton that was disabled while open must not reopen its popup"
        );
        assert_eq!(
            harness.find_by_name("Menu trigger").unwrap().expanded,
            Some(false)
        );
    }

    #[test]
    fn menu_button_same_local_id_under_distinct_parents_keeps_independent_state() {
        struct DuplicateMenuView;

        impl Render for DuplicateMenuView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div().id("first-parent").child(
                            menu_button("menu", "First Menu")
                                .item(MenuItem::action("Alpha", |_, _| {})),
                        ),
                    )
                    .child(
                        div().id("second-parent").child(
                            menu_button("menu", "Second Menu")
                                .item(MenuItem::action("Beta", |_, _| {})),
                        ),
                    )
            }
        }

        let mut harness =
            TestApp::open_window(500.0, 400.0, |app| app.new_entity(|_| DuplicateMenuView));

        assert!(harness.click_by_name("First Menu"));
        assert_eq!(
            harness.find_by_name("First Menu").unwrap().expanded,
            Some(true)
        );
        assert_eq!(
            harness.find_by_name("Second Menu").unwrap().expanded,
            Some(false)
        );
        assert_eq!(harness.find_by_role(AccessibilityRole::Menu).len(), 1);
        assert!(harness.find_by_name("Alpha").is_some());
        assert!(harness.find_by_name("Beta").is_none());
    }

    #[test]
    fn context_menu_removed_while_open_does_not_reopen_on_reinsert() {
        struct RemovableContextView {
            present: bool,
        }

        impl Render for RemovableContextView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut root = div().size_full();
                if self.present {
                    root = root.child(
                        div()
                            .id("zone")
                            .w(px(200.0))
                            .h(px(80.0))
                            .a11y_role(AccessibilityRole::Region)
                            .a11y_name("Target Zone")
                            .context_menu("ctx", |_, _| {
                                vec![MenuItem::action("Inspect", |_, _| {})]
                            }),
                    );
                }
                root
            }
        }

        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| RemovableContextView { present: true })
        });

        assert!(harness.right_click_by_name("Target Zone"));
        assert!(harness.find_by_name("Inspect").is_some());

        harness.update_root(|v, cx| {
            v.present = false;
            cx.notify();
        });
        assert!(harness.find_by_name("Inspect").is_none());

        harness.update_root(|v, cx| {
            v.present = true;
            cx.notify();
        });
        assert!(
            harness.find_by_name("Inspect").is_none(),
            "reinserted context menu target must not reopen without activation"
        );
        assert!(harness.window().menu_state().borrow().entries.is_empty());
    }

    #[test]
    fn controlled_background_menu_behind_modal_settles_preserves_tab_and_reopens_on_modal_close() {
        use std::cell::Cell;

        use crate::elements::{button, dialog};

        struct ControlledMenuModalView {
            modal_open: bool,
            menu_open: bool,
            closes: Rc<Cell<usize>>,
        }

        impl Render for ControlledMenuModalView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let closes = Rc::clone(&self.closes);
                div()
                    .size_full()
                    .child(
                        menu("background")
                            .open(self.menu_open)
                            .item(MenuItem::action("Save", |_, _| {}))
                            .on_close(move |_, _| closes.set(closes.get() + 1)),
                    )
                    .child(
                        dialog("modal", self.modal_open)
                            .title("Modal")
                            .action(button("first", "First"))
                            .action(button("second", "Second")),
                    )
            }
        }

        let closes = Rc::new(Cell::new(0));
        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            app.new_entity(|_| ControlledMenuModalView {
                modal_open: true,
                menu_open: true,
                closes: Rc::clone(&closes),
            })
        });

        assert!(
            closes.get() <= 1,
            "initial modal suppression must fire on_close at most once, got {}",
            closes.get()
        );
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("First")
        );
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());

        // Tab inside the dialog must move focus to "Second" and settle cleanly.
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Second"),
            "background controlled menu must not steal focus from dialog on Tab"
        );
        let closes_after_tab = closes.get();
        assert!(
            closes_after_tab <= 1,
            "on_close must remain bounded (<= 1), got {closes_after_tab}"
        );

        // Idle draws (and forced draws) must settle with dirty=false and no extra on_close calls.
        for _ in 0..20 {
            harness.draw();
        }
        assert!(
            !harness.window().needs_redraw(harness.app()),
            "window must settle with needs_redraw == false while modal suppresses background menu"
        );
        assert_eq!(closes.get(), closes_after_tab);
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Second")
        );
        for _ in 0..5 {
            harness.force_draw();
        }
        assert!(!harness.window().needs_redraw(harness.app()));
        assert_eq!(closes.get(), closes_after_tab);
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Second")
        );

        // Closing the modal lets the still-controlled-open menu reopen once and settle.
        harness.update_root(|v, cx| {
            v.modal_open = false;
            cx.notify();
        });
        // Settle any pending redraws (bounded to a few frames).
        for _ in 0..4 {
            harness.draw();
        }
        assert!(
            !harness.window().needs_redraw(harness.app()),
            "reopened controlled menu must settle without perpetual redraw"
        );
        assert_eq!(
            harness.find_by_role(AccessibilityRole::Menu).len(),
            1,
            "still-controlled-open menu should reopen once the modal closes"
        );
        assert!(harness.find_by_name("Save").is_some());
        assert_eq!(closes.get(), closes_after_tab);

        // Opening the modal again over the now-open menu fires on_close once and settles again.
        harness.update_root(|v, cx| {
            v.modal_open = true;
            cx.notify();
        });
        for _ in 0..10 {
            harness.draw();
        }
        assert!(
            !harness.window().needs_redraw(harness.app()),
            "second modal suppression must also settle"
        );
        assert_eq!(
            closes.get(),
            closes_after_tab + 1,
            "on_close must fire once per open->suppressed transition"
        );
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Second")
        );
    }

    #[test]
    fn disabling_or_removing_open_submenu_reconciles_active_path() {
        #[derive(Clone, Copy)]
        enum SubmenuMode {
            Open,
            Disabled,
            Removed,
            ReplacedWithAction,
        }

        struct DynamicSubmenuView {
            mode: SubmenuMode,
            child_activations: usize,
            survivor_activations: usize,
            replacement_activations: usize,
        }

        impl Render for DynamicSubmenuView {
            fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let on_child = cx.handler(|this: &mut Self, _, cx| {
                    this.child_activations += 1;
                    cx.notify();
                });
                let on_survivor = cx.handler(|this: &mut Self, _, cx| {
                    this.survivor_activations += 1;
                    cx.notify();
                });
                let on_replacement = cx.handler(|this: &mut Self, _, cx| {
                    this.replacement_activations += 1;
                    cx.notify();
                });

                let items = match self.mode {
                    SubmenuMode::Open => vec![
                        MenuItem::action("First", |_, _| {}),
                        MenuItem::submenu("Sub", [MenuItem::action("Child", on_child)]),
                    ],
                    SubmenuMode::Disabled => vec![
                        MenuItem::action("First", |_, _| {}),
                        MenuItem::submenu("Sub", [MenuItem::action("Child", on_child)])
                            .disabled(true),
                    ],
                    SubmenuMode::Removed => vec![MenuItem::action("Survivor", on_survivor)],
                    SubmenuMode::ReplacedWithAction => vec![
                        MenuItem::action("First", |_, _| {}),
                        MenuItem::action("Replacement", on_replacement),
                    ],
                };

                div()
                    .size_full()
                    .child(menu_button("m", "Actions").items(items))
            }
        }

        // Case 1: disabling an open submenu must hide its child, clear expanded/selected, and
        // block Enter/Space from activating the hidden child.
        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            app.new_entity(|_| DynamicSubmenuView {
                mode: SubmenuMode::Open,
                child_activations: 0,
                survivor_activations: 0,
                replacement_activations: 0,
            })
        });
        assert!(harness.click_by_name("Actions"));
        harness.press_key("down", Modifiers::empty());
        harness.press_key("right", Modifiers::empty());
        assert!(harness.find_by_name("Child").is_some());

        harness.update_root(|v, cx| {
            v.mode = SubmenuMode::Disabled;
            cx.notify();
        });
        assert!(harness.find_by_name("Child").is_none());
        let sub = harness.find_by_name("Sub").unwrap();
        assert!(sub.disabled);
        assert_eq!(sub.expanded, Some(false));
        assert_eq!(sub.selected, Some(false));

        harness.press_key("enter", Modifiers::empty());
        harness.press_key("space", Modifiers::empty());
        assert_eq!(
            harness.read_root().child_activations,
            0,
            "Enter/Space must not invoke a hidden child under a disabled submenu"
        );

        // Case 2: removing an open submenu must reconcile active_path so Home + Enter works
        // immediately without pressing Left first.
        harness.update_root(|v, cx| {
            v.mode = SubmenuMode::Open;
            cx.notify();
        });
        harness.press_key("down", Modifiers::empty());
        harness.press_key("down", Modifiers::empty());
        harness.press_key("right", Modifiers::empty());
        assert!(harness.find_by_name("Child").is_some());

        harness.update_root(|v, cx| {
            v.mode = SubmenuMode::Removed;
            cx.notify();
        });
        assert!(harness.find_by_name("Child").is_none());
        assert!(harness.find_by_name("Survivor").is_some());
        harness.press_key("home", Modifiers::empty());
        assert_eq!(
            harness.find_by_name("Survivor").unwrap().selected,
            Some(true)
        );
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(
            harness.read_root().survivor_activations,
            1,
            "Home + Enter must work immediately after removing an open submenu"
        );

        // Case 3: replacing an open submenu with a regular action truncates the child depth so
        // Enter invokes the replacement item cleanly.
        assert!(harness.click_by_name("Actions"));
        harness.update_root(|v, cx| {
            v.mode = SubmenuMode::Open;
            cx.notify();
        });
        harness.press_key("down", Modifiers::empty());
        harness.press_key("right", Modifiers::empty());
        assert!(harness.find_by_name("Child").is_some());

        harness.update_root(|v, cx| {
            v.mode = SubmenuMode::ReplacedWithAction;
            cx.notify();
        });
        assert!(harness.find_by_name("Child").is_none());
        assert_eq!(
            harness.find_by_name("Replacement").unwrap().selected,
            Some(true)
        );
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().child_activations, 0);
        assert_eq!(harness.read_root().replacement_activations, 1);
    }

    #[test]
    fn tall_menu_and_submenu_cap_to_viewport_scroll_and_reveal_active_item() {
        struct TallMenuView {
            anchor_bottom: bool,
        }

        impl Render for TallMenuView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut items: Vec<MenuItem> = (0..29)
                    .map(|i| MenuItem::action(format!("Item {i}"), |_, _| {}))
                    .collect();
                items.push(MenuItem::submenu(
                    "Item 29",
                    (0..25).map(|i| MenuItem::action(format!("Sub {i}"), |_, _| {})),
                ));

                let mut root = div().size_full().flex().flex_col();
                if self.anchor_bottom {
                    root = root.justify_end();
                }
                root.child(menu_button("m", "Many").items(items))
            }
        }

        let mut harness = TestApp::open_window(460.0, 160.0, |app| {
            app.new_entity(|_| TallMenuView {
                anchor_bottom: false,
            })
        });

        // Open menu: panel must fit strictly within the 160px viewport below the trigger.
        assert!(harness.click_by_name("Many"));
        let trigger = harness.find_by_name("Many").unwrap().bounds;
        let panel = harness.find_by_role(AccessibilityRole::Menu)[0].bounds;
        assert!(
            panel.origin.y >= trigger.origin.y + trigger.size.height,
            "panel {panel:?} should open below top trigger {trigger:?}"
        );
        assert!(
            panel.origin.y.0 + panel.size.height.0 <= 160.0,
            "menu panel {panel:?} must stay within the 160px viewport"
        );

        let item0 = harness.find_by_name("Item 0").unwrap().bounds;
        assert!(
            item0.origin.y.0 >= panel.origin.y.0
                && item0.origin.y.0 + item0.size.height.0 <= panel.origin.y.0 + panel.size.height.0,
            "first item {item0:?} must be visible inside panel {panel:?} on open"
        );

        // Mouse wheel scrolls the menu panel vertically.
        let last_before_wheel = harness.find_by_name("Item 29").unwrap().bounds.origin.y.0;
        let wheel_x = panel.origin.x.0 + panel.size.width.0 * 0.5;
        let wheel_y = panel.origin.y.0 + panel.size.height.0 * 0.5;
        harness.scroll_at(wheel_x, wheel_y, 0.0, -5.0);
        let last_after_wheel = harness.find_by_name("Item 29").unwrap().bounds.origin.y.0;
        assert!(
            last_after_wheel < last_before_wheel,
            "wheel scroll must move menu rows upward (before={last_before_wheel}, after={last_after_wheel})"
        );

        // End reveals the last item inside the viewport-bounded panel.
        harness.press_key("end", Modifiers::empty());
        let last_revealed = harness.find_by_name("Item 29").unwrap().bounds;
        assert!(
            last_revealed.origin.y.0 >= panel.origin.y.0
                && last_revealed.origin.y.0 + last_revealed.size.height.0
                    <= panel.origin.y.0 + panel.size.height.0,
            "End must reveal last item {last_revealed:?} inside panel {panel:?}"
        );

        // Opening the tall submenu caps it to the viewport and End reveals its last child.
        harness.press_key("right", Modifiers::empty());
        let menus = harness.find_by_role(AccessibilityRole::Menu);
        assert_eq!(menus.len(), 2);
        let sub_panel = menus[1].bounds;
        assert!(
            sub_panel.origin.y.0 >= 0.0 && sub_panel.origin.y.0 + sub_panel.size.height.0 <= 160.0,
            "submenu panel {sub_panel:?} must stay within the 160px viewport"
        );
        harness.press_key("end", Modifiers::empty());
        let sub_last = harness.find_by_name("Sub 24").unwrap().bounds;
        assert!(
            sub_last.origin.y.0 >= sub_panel.origin.y.0
                && sub_last.origin.y.0 + sub_last.size.height.0
                    <= sub_panel.origin.y.0 + sub_panel.size.height.0,
            "End in submenu must reveal last child {sub_last:?} inside submenu {sub_panel:?}"
        );
        // Wheel scrolling up inside the submenu shifts its rows back down.
        let sub_wheel_x = sub_panel.origin.x.0 + sub_panel.size.width.0 * 0.5;
        let sub_wheel_y = sub_panel.origin.y.0 + sub_panel.size.height.0 * 0.5;
        harness.scroll_at(sub_wheel_x, sub_wheel_y, 0.0, 5.0);
        let sub_last_after_wheel = harness.find_by_name("Sub 24").unwrap().bounds.origin.y.0;
        assert!(
            sub_last_after_wheel > sub_last.origin.y.0,
            "wheel scroll up inside submenu must shift rows down"
        );

        // Close submenu, then Home reveals Item 0 again.
        harness.press_key("left", Modifiers::empty());
        harness.press_key("home", Modifiers::empty());
        let item0_again = harness.find_by_name("Item 0").unwrap().bounds;
        assert!(
            item0_again.origin.y.0 >= panel.origin.y.0
                && item0_again.origin.y.0 + item0_again.size.height.0
                    <= panel.origin.y.0 + panel.size.height.0,
            "Home must scroll back to reveal first item {item0_again:?} inside panel {panel:?}"
        );

        // Close and reopen via Up key: active last item must be revealed immediately on open.
        harness.press_key("escape", Modifiers::empty());
        harness.press_key("up", Modifiers::empty());
        let panel_reopen = harness.find_by_role(AccessibilityRole::Menu)[0].bounds;
        let last_on_open = harness.find_by_name("Item 29").unwrap().bounds;
        assert!(
            last_on_open.origin.y.0 >= panel_reopen.origin.y.0
                && last_on_open.origin.y.0 + last_on_open.size.height.0
                    <= panel_reopen.origin.y.0 + panel_reopen.size.height.0,
            "opening via Up must reveal last item {last_on_open:?} inside panel {panel_reopen:?}"
        );

        // Flip upward when trigger sits at the bottom of the viewport and cap to space above.
        harness.press_key("escape", Modifiers::empty());
        harness.update_root(|v, cx| {
            v.anchor_bottom = true;
            cx.notify();
        });
        assert!(harness.click_by_name("Many"));
        let bottom_trigger = harness.find_by_name("Many").unwrap().bounds;
        let flipped_panel = harness.find_by_role(AccessibilityRole::Menu)[0].bounds;
        assert!(
            flipped_panel.origin.y.0 >= MENU_EDGE_MARGIN,
            "flipped panel {flipped_panel:?} must respect top margin"
        );
        assert!(
            flipped_panel.origin.y.0 + flipped_panel.size.height.0 <= bottom_trigger.origin.y.0,
            "flipped panel {flipped_panel:?} must fit above bottom trigger {bottom_trigger:?}"
        );
    }
}
