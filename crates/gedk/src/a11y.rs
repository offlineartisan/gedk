//! Hierarchical, diffed, stable-ID AccessKit accessibility tree integration for `gedk`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gedk_platform::{
    AccessibilityActionData, AccessibilityActionKind, AccessibilityElementId, AccessibilityFlag,
    AccessibilityRole, PlatformApp, Rect, Result, ShapedText, WindowId,
};

use crate::app::App;
use crate::elements::text::EditableLineGeometry;
use crate::focus::FocusId;
use crate::geometry::{Bounds, Pixels, Point};
use crate::window::Window;

pub type A11yClickHandler = Rc<dyn Fn(&mut Window, &mut App)>;
pub type A11yValueHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type A11yNumericValueHandler = Rc<dyn Fn(f64, &mut Window, &mut App)>;
pub type A11yStepHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// One shaped line of an [`A11yTextLayout`].
pub(crate) enum A11yTextLine {
    /// A slice shaped for the accessibility tree alone.
    Owned(ShapedText),
    /// The shaping the line also paints from.
    Painted(Rc<EditableLineGeometry>),
}

impl A11yTextLine {
    fn shaped(&self) -> &ShapedText {
        match self {
            Self::Owned(shaped) => shaped,
            Self::Painted(geometry) => geometry.shaped(),
        }
    }
}

/// The shaped lines of an editable field's text, top to bottom.
///
/// Elements keep one allocation for as long as the text and its wrapping are unchanged;
/// [`AccessibilitySyncState`] republishes the text runs only when the allocation changes.
pub struct A11yTextLayout {
    pub(crate) lines: Vec<A11yTextLine>,
    /// Height of one line in logical pixels.
    pub(crate) line_height: f32,
    /// Physical pixels per logical pixel in the shaped lines.
    pub(crate) raster_scale: f32,
}

/// The text of an editable field, published as line and text-run children of its node so
/// assistive technology reads it by character, word and line and follows the caret.
#[derive(Clone)]
pub struct A11yTextSpec {
    pub layout: Rc<A11yTextLayout>,
    /// Window position of the first line's top-left corner, in logical pixels.
    pub origin: Point<Pixels>,
    /// Selection anchor: a line index and a codepoint offset into the whole text.
    pub anchor: (usize, i32),
    /// The caret, in the same terms as `anchor`. Equal to it when nothing is selected.
    pub focus: (usize, i32),
}

/// The text runs published for one node.
struct SyncedA11yText {
    layout: Rc<A11yTextLayout>,
    lines: Vec<AccessibilityElementId>,
    origin: Point<Pixels>,
    selection: ((usize, i32), (usize, i32)),
}

/// Semantic accessibility specification emitted by an element during prepaint.
#[derive(Clone)]
pub struct AccessibilityNodeSpec {
    /// Stable semantic identity derived from element identity during prepaint.
    pub key: u64,
    /// Optional semantic parent key (nested under the window root when `None`).
    pub parent_key: Option<u64>,
    pub role: AccessibilityRole,
    pub name: Option<String>,
    pub description: Option<String>,
    pub value: Option<String>,
    pub tooltip: Option<String>,
    pub bounds: Bounds<Pixels>,
    pub focus_id: Option<FocusId>,
    pub disabled: bool,
    pub hidden: bool,
    pub modal: bool,
    pub busy: bool,
    /// A polite live region: assistive technology announces its text when it changes.
    pub live: bool,
    pub read_only: bool,
    pub checked: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub numeric_value: Option<(f64, f64, f64, f64)>, // (value, min, max, step)
    pub labelled_by: Vec<u64>,
    pub described_by: Vec<u64>,
    /// Key of the descendant holding the active item while this node keeps keyboard focus
    /// (WAI-ARIA `aria-activedescendant`), such as the highlighted option of an open combobox.
    pub active_descendant: Option<u64>,
    /// The field's text as shaped lines, for a text field that can supply them.
    pub text: Option<A11yTextSpec>,
    pub on_click: Option<A11yClickHandler>,
    pub on_set_value: Option<A11yValueHandler>,
    pub on_set_numeric_value: Option<A11yNumericValueHandler>,
    pub on_increment: Option<A11yStepHandler>,
    pub on_decrement: Option<A11yStepHandler>,
}

#[derive(Clone, PartialEq)]
struct A11yPropsSnapshot {
    role: AccessibilityRole,
    bounds: Rect,
    name: Option<String>,
    description: Option<String>,
    value: Option<String>,
    tooltip: Option<String>,
    disabled: bool,
    hidden: bool,
    modal: bool,
    busy: bool,
    live: bool,
    read_only: bool,
    checked: Option<bool>,
    selected: Option<bool>,
    expanded: Option<bool>,
    numeric_value: Option<(f64, f64, f64, f64)>,
    has_click: bool,
    has_focus: bool,
    has_set_value: bool,
    has_increment: bool,
    has_decrement: bool,
}

/// Value published for `spec`.
///
/// AccessKit names `Label` nodes (gedk's `StaticText`) from their value, not their name,
/// so a static-text node with only a name would reach screen readers unnamed. Publish the name as
/// the value in that case.
#[inline]
fn effective_value(spec: &AccessibilityNodeSpec) -> Option<&str> {
    match (&spec.value, spec.role) {
        (None, AccessibilityRole::StaticText) => spec.name.as_deref(),
        (value, _) => value.as_deref(),
    }
}

impl A11yPropsSnapshot {
    fn from_spec(spec: &AccessibilityNodeSpec) -> Self {
        Self {
            role: spec.role,
            bounds: spec.bounds.to_rect(),
            name: spec.name.clone(),
            description: spec.description.clone(),
            value: effective_value(spec).map(str::to_owned),
            tooltip: spec.tooltip.clone(),
            disabled: spec.disabled,
            hidden: spec.hidden,
            modal: spec.modal,
            busy: spec.busy,
            live: spec.live,
            read_only: spec.read_only,
            checked: spec.checked,
            selected: spec.selected,
            expanded: spec.expanded,
            numeric_value: spec.numeric_value,
            has_click: !spec.disabled && spec.on_click.is_some(),
            has_focus: !spec.disabled && spec.focus_id.is_some(),
            has_set_value: !spec.disabled
                && (spec.on_set_value.is_some() || spec.on_set_numeric_value.is_some()),
            has_increment: !spec.disabled && spec.on_increment.is_some(),
            has_decrement: !spec.disabled && spec.on_decrement.is_some(),
        }
    }

    fn needs_recreate(&self, spec: &AccessibilityNodeSpec) -> bool {
        self.checked.is_some() && spec.checked.is_none()
            || self.selected.is_some() && spec.selected.is_none()
            || self.expanded.is_some() && spec.expanded.is_none()
            || self.numeric_value.is_some() && spec.numeric_value.is_none()
    }

    fn update_from_spec(&mut self, spec: &AccessibilityNodeSpec) {
        if self.name != spec.name {
            self.name.clone_from(&spec.name);
        }
        if self.description != spec.description {
            self.description.clone_from(&spec.description);
        }
        if self.tooltip != spec.tooltip {
            self.tooltip.clone_from(&spec.tooltip);
        }
        let value = effective_value(spec);
        if self.value.as_deref() != value {
            match value {
                Some(value) => value.clone_into(self.value.get_or_insert_with(String::new)),
                None => self.value = None,
            }
        }
        self.bounds = spec.bounds.to_rect();
        self.role = spec.role;
        self.disabled = spec.disabled;
        self.hidden = spec.hidden;
        self.modal = spec.modal;
        self.busy = spec.busy;
        self.live = spec.live;
        self.read_only = spec.read_only;
        self.checked = spec.checked;
        self.selected = spec.selected;
        self.expanded = spec.expanded;
        self.numeric_value = spec.numeric_value;
        self.has_click = !spec.disabled && spec.on_click.is_some();
        self.has_focus = !spec.disabled && spec.focus_id.is_some();
        self.has_set_value =
            !spec.disabled && (spec.on_set_value.is_some() || spec.on_set_numeric_value.is_some());
        self.has_increment = !spec.disabled && spec.on_increment.is_some();
        self.has_decrement = !spec.disabled && spec.on_decrement.is_some();
    }

    #[inline]
    fn matches_spec(&self, spec: &AccessibilityNodeSpec) -> bool {
        self.role == spec.role
            && self.bounds == spec.bounds.to_rect()
            && self.name == spec.name
            && self.description == spec.description
            && self.value.as_deref() == effective_value(spec)
            && self.tooltip == spec.tooltip
            && self.disabled == spec.disabled
            && self.hidden == spec.hidden
            && self.modal == spec.modal
            && self.busy == spec.busy
            && self.live == spec.live
            && self.read_only == spec.read_only
            && self.checked == spec.checked
            && self.selected == spec.selected
            && self.expanded == spec.expanded
            && self.numeric_value == spec.numeric_value
            && self.has_click == (!spec.disabled && spec.on_click.is_some())
            && self.has_focus == (!spec.disabled && spec.focus_id.is_some())
            && self.has_set_value
                == (!spec.disabled
                    && (spec.on_set_value.is_some() || spec.on_set_numeric_value.is_some()))
            && self.has_increment == (!spec.disabled && spec.on_increment.is_some())
            && self.has_decrement == (!spec.disabled && spec.on_decrement.is_some())
    }
}

struct SyncedA11yNode {
    key: u64,
    handlers: BoundA11yHandlers,
    element_id: AccessibilityElementId,
    props: A11yPropsSnapshot,
    children: Vec<AccessibilityElementId>,
    labelled_by: Vec<AccessibilityElementId>,
    described_by: Vec<AccessibilityElementId>,
    active_descendant: Option<AccessibilityElementId>,
    text: Option<SyncedA11yText>,
}

/// Only semantic topology, independent of properties and callback identity.
struct A11yTopology {
    slot: usize,
    key: u64,
    parent: Option<u64>,
    labelled_by: Vec<u64>,
    described_by: Vec<u64>,
    active_descendant: Option<u64>,
    first: bool,
}

impl A11yTopology {
    fn matches(&self, spec: &AccessibilityNodeSpec) -> bool {
        self.key == spec.key
            && self.parent == spec.parent_key
            && self.labelled_by == spec.labelled_by
            && self.described_by == spec.described_by
            && self.active_descendant == spec.active_descendant
    }
}

/// Incrementally synchronizes hierarchical [`AccessibilityNodeSpec`]s into
/// `gedk_platform::AccessibilityTree`, preserving stable [`AccessibilityElementId`]s
/// across redraws, diffing property and child updates, retiring only removed nodes,
/// and restoring focus cleanly when a focused node disappears.
#[derive(Default)]
pub struct AccessibilitySyncState {
    initialized: bool,
    topology: Vec<A11yTopology>,
    topology_valid: bool,
    last_window_bounds: Option<Rect>,
    last_window_name: Option<String>,
    root_children: Vec<AccessibilityElementId>,
    last_focused_element: Option<AccessibilityElementId>,
    nodes: Vec<SyncedA11yNode>,
    key_to_slot: HashMap<u64, usize>,
    elem_to_slot: HashMap<AccessibilityElementId, usize>,
    scratch_live_keys: HashSet<u64>,
    scratch_key_to_elem: HashMap<u64, AccessibilityElementId>,
    scratch_root_children: Vec<AccessibilityElementId>,
    scratch_children_by_key: HashMap<u64, Vec<AccessibilityElementId>>,
    scratch_removed_keys: Vec<u64>,
}

#[derive(Clone)]
struct BoundA11yHandlers {
    disabled: bool,
    focus_id: Option<FocusId>,
    on_click: Option<A11yClickHandler>,
    on_set_value: Option<A11yValueHandler>,
    on_set_numeric_value: Option<A11yNumericValueHandler>,
    on_increment: Option<A11yStepHandler>,
    on_decrement: Option<A11yStepHandler>,
}

impl BoundA11yHandlers {
    fn from_spec(spec: &AccessibilityNodeSpec) -> Self {
        Self {
            disabled: spec.disabled,
            focus_id: spec.focus_id,
            on_click: spec.on_click.clone(),
            on_set_value: spec.on_set_value.clone(),
            on_set_numeric_value: spec.on_set_numeric_value.clone(),
            on_increment: spec.on_increment.clone(),
            on_decrement: spec.on_decrement.clone(),
        }
    }

    fn update_from_spec(&mut self, spec: &AccessibilityNodeSpec) {
        self.disabled = spec.disabled;
        self.focus_id = spec.focus_id;
        self.on_click.clone_from(&spec.on_click);
        self.on_set_value.clone_from(&spec.on_set_value);
        self.on_set_numeric_value
            .clone_from(&spec.on_set_numeric_value);
        self.on_increment.clone_from(&spec.on_increment);
        self.on_decrement.clone_from(&spec.on_decrement);
    }
}

impl AccessibilitySyncState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes `checked` as AccessKit `selected` on a tab (the state screen readers announce
    /// for the active tab) and as `toggled` on every other role.
    fn sync_checked(
        tree: &mut gedk_platform::AccessibilityTree<'_>,
        elem: AccessibilityElementId,
        role: AccessibilityRole,
        checked: bool,
    ) -> Result<()> {
        if role == AccessibilityRole::Tab {
            tree.set_selected(elem, checked)
        } else {
            tree.set_checked(elem, checked)
        }
    }

    fn sync_node_actions(
        tree: &mut gedk_platform::AccessibilityTree<'_>,
        elem: AccessibilityElementId,
        spec: &AccessibilityNodeSpec,
    ) -> Result<()> {
        tree.clear_actions(elem)?;
        if !spec.disabled && spec.on_click.is_some() {
            tree.add_action(elem, AccessibilityActionKind::Click)?;
        }
        if !spec.disabled && spec.focus_id.is_some() {
            tree.add_action(elem, AccessibilityActionKind::Focus)?;
        }
        if !spec.disabled && (spec.on_set_value.is_some() || spec.on_set_numeric_value.is_some()) {
            tree.add_action(elem, AccessibilityActionKind::SetValue)?;
        }
        if !spec.disabled && spec.on_increment.is_some() {
            tree.add_action(elem, AccessibilityActionKind::Increment)?;
        }
        if !spec.disabled && spec.on_decrement.is_some() {
            tree.add_action(elem, AccessibilityActionKind::Decrement)?;
        }
        Ok(())
    }

    fn update_node_props(
        tree: &mut gedk_platform::AccessibilityTree<'_>,
        existing: &mut SyncedA11yNode,
        spec: &AccessibilityNodeSpec,
    ) -> Result<bool> {
        if existing.props.matches_spec(spec) {
            return Ok(false);
        }
        let mut dirty = false;
        let has_click = !spec.disabled && spec.on_click.is_some();
        let has_focus = !spec.disabled && spec.focus_id.is_some();
        let has_set_value =
            !spec.disabled && (spec.on_set_value.is_some() || spec.on_set_numeric_value.is_some());
        let has_increment = !spec.disabled && spec.on_increment.is_some();
        let has_decrement = !spec.disabled && spec.on_decrement.is_some();
        let elem = existing.element_id;
        let prev = &existing.props;
        if prev.role != spec.role {
            tree.set_role(elem, spec.role)?;
            dirty = true;
        }
        if prev.bounds != spec.bounds.to_rect() {
            tree.set_bounds(elem, spec.bounds.to_rect())?;
            dirty = true;
        }
        if prev.name != spec.name {
            tree.set_name(elem, spec.name.as_deref().unwrap_or(""))?;
            dirty = true;
        }
        if prev.description != spec.description {
            tree.set_description(elem, spec.description.as_deref().unwrap_or(""))?;
            dirty = true;
        }
        if prev.value.as_deref() != effective_value(spec) {
            match effective_value(spec) {
                Some(val) => tree.set_value(elem, val)?,
                None => tree.clear_value(elem)?,
            }
            dirty = true;
        }
        if prev.tooltip != spec.tooltip {
            tree.set_tooltip(elem, spec.tooltip.as_deref().unwrap_or(""))?;
            dirty = true;
        }
        if prev.disabled != spec.disabled {
            tree.set_flag(elem, AccessibilityFlag::Disabled, spec.disabled)?;
            dirty = true;
        }
        if prev.hidden != spec.hidden {
            tree.set_flag(elem, AccessibilityFlag::Hidden, spec.hidden)?;
            dirty = true;
        }
        if prev.modal != spec.modal {
            tree.set_flag(elem, AccessibilityFlag::Modal, spec.modal)?;
            dirty = true;
        }
        if prev.busy != spec.busy {
            tree.set_flag(elem, AccessibilityFlag::Busy, spec.busy)?;
            dirty = true;
        }
        if prev.live != spec.live {
            tree.set_live(elem, spec.live)?;
            dirty = true;
        }
        if prev.read_only != spec.read_only {
            tree.set_flag(elem, AccessibilityFlag::ReadOnly, spec.read_only)?;
            dirty = true;
        }
        if (prev.checked != spec.checked || prev.role != spec.role)
            && let Some(checked) = spec.checked
        {
            Self::sync_checked(tree, elem, spec.role, checked)?;
            dirty = true;
        }
        if prev.selected != spec.selected
            && let Some(selected) = spec.selected
        {
            tree.set_selected(elem, selected)?;
            dirty = true;
        }
        if prev.expanded != spec.expanded
            && let Some(expanded) = spec.expanded
        {
            tree.set_expanded(elem, expanded)?;
            dirty = true;
        }
        if prev.numeric_value != spec.numeric_value
            && let Some((val, min, max, step)) = spec.numeric_value
        {
            tree.set_numeric_range(elem, min, max)?;
            tree.set_numeric_step(elem, step)?;
            tree.set_numeric_value(elem, val)?;
            dirty = true;
        }
        if prev.has_click != has_click
            || prev.has_focus != has_focus
            || prev.has_set_value != has_set_value
            || prev.has_increment != has_increment
            || prev.has_decrement != has_decrement
        {
            Self::sync_node_actions(tree, elem, spec)?;
            dirty = true;
        }
        existing.props.update_from_spec(spec);
        Ok(dirty)
    }

    /// Publishes `spec.text` as line and text-run children of the node, replacing the runs only
    /// when the shaped layout changed and otherwise moving the lines or the selection.
    fn sync_text(
        tree: &mut gedk_platform::AccessibilityTree<'_>,
        node: &mut SyncedA11yNode,
        spec: &AccessibilityNodeSpec,
    ) -> Result<bool> {
        let Some(text) = &spec.text else {
            let Some(old) = node.text.take() else {
                return Ok(false);
            };
            for line in old.lines {
                let _ = tree.free_element(line);
            }
            return Ok(true);
        };
        let layout = &text.layout;
        let rebuild = node
            .text
            .as_ref()
            .is_none_or(|synced| !Rc::ptr_eq(&synced.layout, layout));
        if rebuild {
            if let Some(old) = node.text.take() {
                for line in old.lines {
                    let _ = tree.free_element(line);
                }
            }
            let mut lines = Vec::with_capacity(layout.lines.len());
            for (index, line) in layout.lines.iter().enumerate() {
                match tree.create_text_edit_elements(
                    node.element_id,
                    line.shaped(),
                    layout.line_height * layout.raster_scale,
                    None,
                    index + 1 == layout.lines.len(),
                ) {
                    Ok(created) => lines.push(created.line_id),
                    Err(err) => {
                        // Leave no half-published text behind; the next sync starts over.
                        for line in lines {
                            let _ = tree.free_element(line);
                        }
                        return Err(err);
                    }
                }
            }
            node.text = Some(SyncedA11yText {
                layout: Rc::clone(layout),
                lines,
                origin: text.origin,
                selection: (text.anchor, text.focus),
            });
        }
        let Some(synced) = node.text.as_mut() else {
            return Ok(rebuild);
        };
        let mut dirty = rebuild;
        if rebuild || synced.origin != text.origin {
            // Lines are shaped in physical pixels from their own top-left corner.
            let inv = 1.0 / layout.raster_scale.max(f32::MIN_POSITIVE);
            for (index, &line) in synced.lines.iter().enumerate() {
                let y = text.origin.y.0 + index as f32 * layout.line_height;
                tree.set_transform(line, [inv, 0.0, 0.0, inv, text.origin.x.0, y])?;
            }
            synced.origin = text.origin;
            dirty = true;
        }
        if rebuild || synced.selection != (text.anchor, text.focus) {
            if let (Some(&anchor), Some(&focus)) = (
                synced.lines.get(text.anchor.0),
                synced.lines.get(text.focus.0),
            ) {
                tree.set_text_selection(
                    node.element_id,
                    anchor,
                    text.anchor.1,
                    focus,
                    text.focus.1,
                )?;
            }
            synced.selection = (text.anchor, text.focus);
            dirty = true;
        }
        Ok(dirty)
    }

    fn insert_node(&mut self, node: SyncedA11yNode) -> usize {
        let slot = self.nodes.len();
        self.key_to_slot.insert(node.key, slot);
        self.elem_to_slot.insert(node.element_id, slot);
        self.nodes.push(node);
        slot
    }

    fn remove_node(&mut self, slot: usize) -> SyncedA11yNode {
        let old = self.nodes.swap_remove(slot);
        self.key_to_slot.remove(&old.key);
        self.elem_to_slot.remove(&old.element_id);
        if let Some(moved) = self.nodes.get(slot) {
            self.key_to_slot.insert(moved.key, slot);
            self.elem_to_slot.insert(moved.element_id, slot);
        }
        old
    }

    #[cfg(test)]
    pub(crate) fn bind_specs_for_test(
        &mut self,
        specs: &[AccessibilityNodeSpec],
    ) -> Vec<(u64, AccessibilityElementId)> {
        self.nodes.clear();
        self.key_to_slot.clear();
        self.elem_to_slot.clear();
        self.topology_valid = false;
        let mut bound = Vec::with_capacity(specs.len());
        for (idx, spec) in specs.iter().enumerate() {
            let elem = AccessibilityElementId(idx as u64 + 1000);
            self.insert_node(SyncedA11yNode {
                key: spec.key,
                element_id: elem,
                props: A11yPropsSnapshot::from_spec(spec),
                handlers: BoundA11yHandlers::from_spec(spec),
                children: Vec::new(),
                labelled_by: Vec::new(),
                described_by: Vec::new(),
                active_descendant: None,
                text: None,
            });
            bound.push((spec.key, elem));
        }
        bound
    }

    /// Returns the currently synced [`AccessibilityElementId`] for a semantic key, if present.
    pub fn element_id_for_key(&self, key: u64) -> Option<AccessibilityElementId> {
        self.key_to_slot
            .get(&key)
            .map(|&slot| self.nodes[slot].element_id)
    }

    /// Commits `specs` incrementally into `platform.accessibility_tree(window_id)` and refreshes
    /// the inbound action dispatch table. No-op when `platform.is_accessibility_supported()` is false.
    pub fn sync(
        &mut self,
        platform: &mut PlatformApp,
        window_id: WindowId,
        window_bounds: Bounds<Pixels>,
        focused_id: Option<FocusId>,
        specs: &[AccessibilityNodeSpec],
    ) -> Result<()> {
        if !platform.is_accessibility_supported() {
            return Ok(());
        }

        let window_name = platform.window_title_ref(window_id).and_then(|name| {
            (!name.is_empty() && self.last_window_name.as_deref() != Some(&*name))
                .then(|| name.to_string())
        });
        let mut tree = platform.accessibility_tree(window_id);
        let root = tree.root()?;
        let win_rect = window_bounds.to_rect();
        let mut dirty = !self.initialized;

        if !self.initialized {
            tree.set_role(root, AccessibilityRole::Window)?;
            self.initialized = true;
        }
        if self.last_window_bounds != Some(win_rect) {
            tree.set_bounds(root, win_rect)?;
            self.last_window_bounds = Some(win_rect);
            dirty = true;
        }
        // Name the root after the window title, as native toolkits do; without this AccessKit
        // reports the default placeholder name "Window" for every window.
        if let Some(name) = window_name
            && self.last_window_name.as_ref() != Some(&name)
        {
            tree.set_name(root, &name)?;
            self.last_window_name = Some(name);
            dirty = true;
        }

        // Phase 1: Ensure every live key has a stable AccessibilityElementId and diff properties.
        // Nodes whose optional native properties (`checked` or `numeric_value`) transition
        // `Some -> None` are recreated individually so stale native attributes cannot linger.
        // Stable topology needs neither scratch mappings nor relationship traversal. Still
        // inspect every property's value and refresh callbacks on every sync.
        let stable_topology = self.topology_valid
            && self.topology.len() == specs.len()
            && self.topology.iter().zip(specs).all(|(prev, spec)| {
                prev.matches(spec) && !self.nodes[prev.slot].props.needs_recreate(spec)
            });
        // Any error requires rebuilding topology on the next attempt.
        self.topology_valid = false;
        if !stable_topology {
            self.scratch_live_keys.clear();
            self.scratch_key_to_elem.clear();
        }
        let mut focused_element: Option<AccessibilityElementId> = None;

        for (index, spec) in specs.iter().enumerate() {
            if stable_topology {
                if !self.topology[index].first {
                    continue;
                }
            } else if !self.scratch_live_keys.insert(spec.key) {
                continue;
            }

            let mut slot = if stable_topology {
                Some(self.topology[index].slot)
            } else {
                self.key_to_slot.get(&spec.key).copied()
            };
            if let Some(index) = slot
                && self.nodes[index].props.needs_recreate(spec)
            {
                let old = self.remove_node(index);
                if self.last_focused_element == Some(old.element_id) {
                    self.last_focused_element = None;
                }
                // Detach surviving children before AccessKit recursively frees the old node.
                if !old.children.is_empty() {
                    let _ = tree.set_children(old.element_id, &[]);
                }
                let _ = tree.free_element(old.element_id);
                slot = None;
            }
            let slot = if let Some(slot) = slot {
                dirty |= Self::update_node_props(&mut tree, &mut self.nodes[slot], spec)?;
                self.nodes[slot].handlers.update_from_spec(spec);
                slot
            } else {
                let next_props = A11yPropsSnapshot::from_spec(spec);
                let elem = tree.create_element(next_props.role)?;
                tree.set_bounds(elem, next_props.bounds)?;
                if let Some(name) = &next_props.name {
                    tree.set_name(elem, name)?;
                }
                if let Some(desc) = &next_props.description {
                    tree.set_description(elem, desc)?;
                }
                if let Some(val) = next_props.value.as_deref() {
                    tree.set_value(elem, val)?;
                }
                if let Some(tip) = &next_props.tooltip {
                    tree.set_tooltip(elem, tip)?;
                }
                if next_props.disabled {
                    tree.set_flag(elem, AccessibilityFlag::Disabled, true)?;
                }
                if next_props.hidden {
                    tree.set_flag(elem, AccessibilityFlag::Hidden, true)?;
                }
                if next_props.modal {
                    tree.set_flag(elem, AccessibilityFlag::Modal, true)?;
                }
                if next_props.busy {
                    tree.set_flag(elem, AccessibilityFlag::Busy, true)?;
                }
                if next_props.live {
                    tree.set_live(elem, true)?;
                }
                if next_props.read_only {
                    tree.set_flag(elem, AccessibilityFlag::ReadOnly, true)?;
                }
                if let Some(checked) = next_props.checked {
                    Self::sync_checked(&mut tree, elem, next_props.role, checked)?;
                }
                if let Some(selected) = next_props.selected {
                    tree.set_selected(elem, selected)?;
                }
                if let Some(expanded) = next_props.expanded {
                    tree.set_expanded(elem, expanded)?;
                }
                if let Some((val, min, max, step)) = next_props.numeric_value {
                    tree.set_numeric_range(elem, min, max)?;
                    tree.set_numeric_step(elem, step)?;
                    tree.set_numeric_value(elem, val)?;
                }
                Self::sync_node_actions(&mut tree, elem, spec)?;
                dirty = true;
                self.insert_node(SyncedA11yNode {
                    key: spec.key,
                    element_id: elem,
                    props: next_props,
                    handlers: BoundA11yHandlers::from_spec(spec),
                    children: Vec::new(),
                    labelled_by: Vec::new(),
                    described_by: Vec::new(),
                    active_descendant: None,
                    text: None,
                })
            };
            dirty |= Self::sync_text(&mut tree, &mut self.nodes[slot], spec)?;
            let elem = self.nodes[slot].element_id;
            if !stable_topology {
                self.scratch_key_to_elem.insert(spec.key, elem);
            }
            if spec.focus_id.is_some() && spec.focus_id == focused_id {
                focused_element = Some(elem);
            }
        }

        if !stable_topology {
            // Phase 2: Build hierarchical children lists per semantic parent and diff them.
            self.scratch_root_children.clear();
            for v in self.scratch_children_by_key.values_mut() {
                v.clear();
            }

            for spec in specs {
                let Some(&elem) = self.scratch_key_to_elem.get(&spec.key) else {
                    continue;
                };
                if let Some(parent_key) = spec.parent_key
                    && parent_key != spec.key
                    && self.scratch_key_to_elem.contains_key(&parent_key)
                {
                    self.scratch_children_by_key
                        .entry(parent_key)
                        .or_default()
                        .push(elem);
                } else {
                    self.scratch_root_children.push(elem);
                }
            }

            for node in &mut self.nodes {
                let key = node.key;
                if !self.scratch_live_keys.contains(&key) {
                    continue;
                }
                let desired: &[AccessibilityElementId] = self
                    .scratch_children_by_key
                    .get(&key)
                    .map_or(&[], Vec::as_slice);
                if node.children.as_slice() != desired {
                    tree.set_children(node.element_id, desired)?;
                    node.children.clear();
                    node.children.extend_from_slice(desired);
                    dirty = true;
                }
            }

            if self.root_children != self.scratch_root_children {
                tree.set_children(root, &self.scratch_root_children)?;
                self.root_children.clear();
                self.root_children
                    .extend_from_slice(&self.scratch_root_children);
                dirty = true;
            }

            // Phase 2b: Sync labelled_by, described_by and active_descendant relations once all live
            // elements exist.
            for spec in specs {
                let Some(&slot) = self.key_to_slot.get(&spec.key) else {
                    continue;
                };
                let node = &mut self.nodes[slot];
                let desired_labelled: Vec<AccessibilityElementId> = spec
                    .labelled_by
                    .iter()
                    .filter_map(|k| self.scratch_key_to_elem.get(k).copied())
                    .collect();
                if node.labelled_by != desired_labelled {
                    tree.set_labelled_by(node.element_id, &desired_labelled)?;
                    node.labelled_by = desired_labelled;
                    dirty = true;
                }
                let desired_described: Vec<AccessibilityElementId> = spec
                    .described_by
                    .iter()
                    .filter_map(|k| self.scratch_key_to_elem.get(k).copied())
                    .collect();
                if node.described_by != desired_described {
                    tree.set_described_by(node.element_id, &desired_described)?;
                    node.described_by = desired_described;
                    dirty = true;
                }
                let desired_active = spec
                    .active_descendant
                    .and_then(|k| self.scratch_key_to_elem.get(&k).copied());
                if node.active_descendant != desired_active {
                    tree.set_active_descendant(node.element_id, desired_active)?;
                    node.active_descendant = desired_active;
                    dirty = true;
                }
            }

            // Phase 3: Retire removed nodes only.
            self.scratch_removed_keys.clear();
            self.scratch_removed_keys.extend(
                self.nodes
                    .iter()
                    .map(|node| node.key)
                    .filter(|k| !self.scratch_live_keys.contains(k)),
            );
            for index in 0..self.scratch_removed_keys.len() {
                let key = self.scratch_removed_keys[index];
                if let Some(&slot) = self.key_to_slot.get(&key) {
                    let old = self.remove_node(slot);
                    if self.last_focused_element == Some(old.element_id) {
                        self.last_focused_element = None;
                    }
                    if !old.children.is_empty() {
                        let _ = tree.set_children(old.element_id, &[]);
                    }
                    let _ = tree.free_element(old.element_id);
                    dirty = true;
                }
            }
        }

        // Phase 4: Project the window's reconciled keyboard focus directly into AccessKit,
        // falling back to the window root when there is no surviving mapped keyboard focus target.
        let desired_focus = focused_element.unwrap_or(root);
        if self.last_focused_element != Some(desired_focus) {
            tree.set_focus(desired_focus)?;
            self.last_focused_element = Some(desired_focus);
            dirty = true;
        }

        if dirty {
            tree.commit()?;
        }
        if !stable_topology {
            self.topology.clear();
            self.scratch_live_keys.clear();
            self.topology.extend(specs.iter().map(|spec| A11yTopology {
                slot: self.key_to_slot[&spec.key],
                key: spec.key,
                parent: spec.parent_key,
                labelled_by: spec.labelled_by.clone(),
                described_by: spec.described_by.clone(),
                active_descendant: spec.active_descendant,
                first: self.scratch_live_keys.insert(spec.key),
            }));
        }
        self.topology_valid = true;
        Ok(())
    }

    /// Dispatches an inbound `Event::AccessibilityAction` to the matching element handler.
    pub fn handle_action(
        &self,
        target: AccessibilityElementId,
        action: AccessibilityActionKind,
        data: Option<&AccessibilityActionData>,
        window: &mut Window,
        app: &mut App,
    ) -> bool {
        let Some(&slot) = self.elem_to_slot.get(&target) else {
            return false;
        };
        let entry = self.nodes[slot].handlers.clone();
        if entry.disabled {
            return false;
        }
        match action {
            AccessibilityActionKind::Click => {
                if let Some(cb) = entry.on_click {
                    cb(window, app);
                    return true;
                }
                false
            }
            AccessibilityActionKind::Focus => {
                if let Some(fid) = entry.focus_id {
                    window.focus_id(fid, app);
                    return true;
                }
                false
            }
            AccessibilityActionKind::SetValue => match data {
                Some(AccessibilityActionData::NumericValue(val)) => {
                    if !val.is_finite() {
                        return false;
                    }
                    if let Some(cb) = entry.on_set_numeric_value {
                        cb(*val, window, app);
                        return true;
                    }
                    if let Some(cb) = entry.on_set_value {
                        cb(&val.to_string(), window, app);
                        return true;
                    }
                    false
                }
                Some(AccessibilityActionData::Value(val)) => {
                    if let Some(cb) = entry.on_set_value {
                        cb(val, window, app);
                        return true;
                    }
                    if let Some(cb) = entry.on_set_numeric_value
                        && let Ok(parsed) = val.trim().parse::<f64>()
                        && parsed.is_finite()
                    {
                        cb(parsed, window, app);
                        return true;
                    }
                    false
                }
                _ => false,
            },
            AccessibilityActionKind::Increment => {
                if let Some(cb) = entry.on_increment {
                    cb(window, app);
                    return true;
                }
                false
            }
            AccessibilityActionKind::Decrement => {
                if let Some(cb) = entry.on_decrement {
                    cb(window, app);
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}
