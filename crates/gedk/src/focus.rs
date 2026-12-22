//! `FocusHandle`, `FocusId`, and focus hierarchy tree with Tab traversal.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::App;
use crate::window::Window;

static NEXT_FOCUS_ID: AtomicU64 = AtomicU64::new(1);

/// Unique identifier for a focusable node.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FocusId(pub u64);

impl FocusId {
    pub fn next() -> Self {
        Self(NEXT_FOCUS_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// Clonable handle representing a focusable element or view in the focus hierarchy.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FocusHandle {
    pub id: FocusId,
    pub tab_index: i32,
    pub tab_stop: bool,
}

impl FocusHandle {
    pub fn new() -> Self {
        Self {
            id: FocusId::next(),
            tab_index: 0,
            tab_stop: true,
        }
    }

    pub fn tab_index(mut self, index: i32) -> Self {
        self.tab_index = index;
        self
    }

    pub fn tab_stop(mut self, is_tab_stop: bool) -> Self {
        self.tab_stop = is_tab_stop;
        self
    }

    /// Moves keyboard focus in `window` to this handle, firing blur/focus callbacks.
    pub fn focus(&self, window: &mut Window, app: &mut App) {
        window.focus(self, app);
    }

    /// Returns `true` if this exact handle is currently focused in `window`.
    pub fn is_focused(&self, window: &Window) -> bool {
        window.focused_id() == Some(self.id)
    }

    /// Returns `true` if this handle or any descendant in the current focus hierarchy is focused.
    pub fn contains_focused(&self, window: &Window) -> bool {
        window
            .focus_hierarchy()
            .contains_focused(self.id, window.focused_id())
    }
}

impl Default for FocusHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Live focus hierarchy recorded during each frame's prepaint pass.
#[derive(Debug, Default, Clone)]
pub struct FocusHierarchy {
    parent_by_focus: HashMap<FocusId, Option<FocusId>>,
    tab_stops: Vec<(i32, usize, FocusId)>,
    registered_order: Vec<FocusId>,
}

impl FocusHierarchy {
    pub fn clear(&mut self) {
        self.parent_by_focus.clear();
        self.tab_stops.clear();
        self.registered_order.clear();
    }

    pub fn register(&mut self, handle: &FocusHandle, parent: Option<FocusId>) {
        self.parent_by_focus.insert(handle.id, parent);
        self.registered_order.push(handle.id);
        if handle.tab_stop {
            let order = self.tab_stops.len();
            self.tab_stops.push((handle.tab_index, order, handle.id));
        }
    }

    pub(crate) fn registered_count(&self) -> usize {
        self.registered_order.len()
    }

    pub(crate) fn registered_since(&self, start: usize) -> &[FocusId] {
        self.registered_order.get(start..).unwrap_or(&[])
    }

    /// Keeps only the handles registered at positions `range` in registration order.
    pub(crate) fn retain_registered(&mut self, range: std::ops::Range<usize>) {
        let end = range.end.min(self.registered_order.len());
        let start = range.start.min(end);
        self.registered_order.truncate(end);
        self.registered_order.drain(..start);
        let kept: std::collections::HashSet<FocusId> =
            self.registered_order.iter().copied().collect();
        self.parent_by_focus.retain(|id, _| kept.contains(id));
        self.tab_stops.retain(|(_, _, id)| kept.contains(id));
    }

    /// Returns `true` if `id` is present in this frame's rebuilt focus hierarchy.
    pub fn contains(&self, id: FocusId) -> bool {
        self.parent_by_focus.contains_key(&id)
    }

    /// Returns the ancestor chain from root down to `id` (inclusive).
    pub fn path_to(&self, id: FocusId) -> Vec<FocusId> {
        let mut path = Vec::new();
        let mut cur = Some(id);
        let mut guard = 0;
        while let Some(fid) = cur {
            if guard > 256 {
                break;
            }
            guard += 1;
            path.push(fid);
            cur = self.parent_by_focus.get(&fid).copied().flatten();
        }
        path.reverse();
        path
    }

    pub fn contains_focused(&self, ancestor: FocusId, focused: Option<FocusId>) -> bool {
        let Some(mut cur) = focused else {
            return false;
        };
        let mut guard = 0;
        loop {
            if cur == ancestor {
                return true;
            }
            if guard > 256 {
                return false;
            }
            guard += 1;
            match self.parent_by_focus.get(&cur).copied().flatten() {
                Some(parent) => cur = parent,
                None => return false,
            }
        }
    }

    /// Returns the next (or previous, when `reverse == true`) focusable tab stop.
    pub fn next_tab_stop(&self, current: Option<FocusId>, reverse: bool) -> Option<FocusId> {
        if self.tab_stops.is_empty() {
            return None;
        }
        let mut ordered = self.tab_stops.clone();
        ordered.sort_by_key(|&(tab_idx, order, _)| (tab_idx, order));
        let ids: Vec<FocusId> = ordered.into_iter().map(|(_, _, id)| id).collect();
        match current.and_then(|cur| ids.iter().position(|&id| id == cur)) {
            Some(pos) => {
                if reverse {
                    let prev = if pos == 0 { ids.len() - 1 } else { pos - 1 };
                    Some(ids[prev])
                } else {
                    Some(ids[(pos + 1) % ids.len()])
                }
            }
            // A focused handle that is no tab stop is where navigation starts, as a browser
            // starts from the node a click landed on: the next stop is the first registered after
            // it, the previous the last registered before it.
            None if let Some(at) =
                current.and_then(|cur| self.registered_order.iter().position(|&id| id == cur)) =>
            {
                let index: HashMap<FocusId, usize> = self
                    .registered_order
                    .iter()
                    .enumerate()
                    .map(|(i, &id)| (id, i))
                    .collect();
                let pos = |id: &FocusId| index.get(id).copied().unwrap_or(usize::MAX);
                if reverse {
                    ids.iter()
                        .rev()
                        .find(|id| pos(id) < at)
                        .or(ids.last())
                        .copied()
                } else {
                    ids.iter()
                        .find(|id| pos(id) > at && pos(id) != usize::MAX)
                        .or(ids.first())
                        .copied()
                }
            }
            None => {
                if reverse {
                    ids.last().copied()
                } else {
                    ids.first().copied()
                }
            }
        }
    }
}
