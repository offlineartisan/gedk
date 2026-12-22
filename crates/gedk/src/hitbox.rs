//! Hitboxes and front-to-back pointer hit-testing with `ContentMask` clipping and
//! event-specific occlusion.

use gedk_platform::{ContentMask, CursorShape};

use crate::dispatch::DispatchNodeId;
use crate::geometry::{Bounds, Pixels, Point};

/// Unique identifier for a hitbox registered during a frame's prepaint pass.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct HitboxId(pub u64);

/// Controls how a [`Hitbox`] occludes hitboxes painted behind it.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum HitboxBehavior {
    /// Transparent to elements behind it; both this hitbox and behind hitboxes are hit.
    #[default]
    Normal,
    /// Blocks all mouse events (including hover & scroll) from reaching hitboxes behind it.
    BlockMouse,
    /// Blocks clicks/hover behind it while still allowing scroll wheel events to pass through.
    BlockMouseExceptScroll,
}

/// Interactive region recorded during `prepaint`.
#[derive(Debug, Clone)]
pub struct Hitbox {
    pub id: HitboxId,
    pub bounds: Bounds<Pixels>,
    pub content_mask: ContentMask,
    pub behavior: HitboxBehavior,
    pub cursor_style: Option<CursorShape>,
    pub dispatch_node: Option<DispatchNodeId>,
    pub element_key: Option<u64>,
}

impl Hitbox {
    pub fn contains(&self, point: Point<Pixels>) -> bool {
        let mask_bounds = Bounds::from_rect(self.content_mask.bounds);
        self.bounds.contains(point) && mask_bounds.contains(point)
    }
}

/// Single hit entry in front-to-back order returned inside [`HitTest`].
#[derive(Debug, Copy, Clone)]
pub struct HitTestEntry {
    pub id: HitboxId,
    pub behavior: HitboxBehavior,
    pub dispatch_node: Option<DispatchNodeId>,
    pub element_key: Option<u64>,
}

impl From<&Hitbox> for HitTestEntry {
    fn from(hitbox: &Hitbox) -> Self {
        Self {
            id: hitbox.id,
            behavior: hitbox.behavior,
            dispatch_node: hitbox.dispatch_node,
            element_key: hitbox.element_key,
        }
    }
}

/// Result of hit-testing a point against a frame's registered hitboxes (front-to-back).
#[derive(Debug, Default, Clone)]
pub struct HitTest {
    /// Matching hitbox IDs ordered front-to-back (topmost first).
    pub ids: Vec<HitboxId>,
    /// Detailed hit stack ordered front-to-back for event dispatch and occlusion resolution.
    pub entries: Vec<HitTestEntry>,
    /// Dispatch node of the topmost hit element.
    pub top_dispatch_node: Option<DispatchNodeId>,
    /// Resolved cursor shape from the topmost hovered hitbox specifying one.
    pub cursor_style: Option<CursorShape>,
}

impl HitTest {
    pub fn contains(&self, id: HitboxId) -> bool {
        self.ids.contains(&id)
    }
}

/// Runs front-to-back hit-testing at `point` across `hitboxes` (which are stored in back-to-front paint order).
pub fn hit_test(hitboxes: &[Hitbox], point: Point<Pixels>, for_scroll: bool) -> HitTest {
    let mut out = HitTest::default();
    for hb in hitboxes.iter().rev() {
        if !hb.contains(point) {
            continue;
        }
        out.ids.push(hb.id);
        out.entries.push(hb.into());
        if out.top_dispatch_node.is_none() {
            out.top_dispatch_node = hb.dispatch_node;
        }
        if out.cursor_style.is_none() && hb.cursor_style.is_some() {
            out.cursor_style = hb.cursor_style;
        }
        match hb.behavior {
            HitboxBehavior::BlockMouse => break,
            HitboxBehavior::BlockMouseExceptScroll if !for_scroll => break,
            _ => {}
        }
    }
    out
}
