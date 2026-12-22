//! Taffy-backed flexbox and CSS grid layout engine with custom leaf measurement (for text).

use taffy::TraversePartialTree as _;
use taffy::prelude::{AvailableSpace, NodeId, Size as TaffySize, TaffyTree};

use crate::elements::text::TextMeasure;
use crate::geometry::{Bounds, Pixels, Point, Size};
use crate::style::Style;

/// Opaque layout node identifier returned by [`TaffyLayoutEngine::request_layout`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct LayoutId(pub(crate) NodeId);

pub type MeasureFn = Box<dyn FnMut(Size<Option<Pixels>>, Size<AvailableSpace>) -> Size<Pixels>>;

enum LeafMeasure {
    Fixed(f32, f32),
    Custom(MeasureFn),
    Text(TextMeasure),
}

/// Per-frame Taffy layout tree supporting flexbox, CSS grid, and custom-measured leaf nodes.
///
/// Pools `TaffyTree` nodes across frames so each node's internal `Vec<NodeId>` children
/// storage is reused instead of being freed and reallocated every frame.
pub struct TaffyLayoutEngine {
    tree: TaffyTree<LeafMeasure>,
    scratch_children: Vec<NodeId>,
    pool: Vec<NodeId>,
    pool_has_children: Vec<bool>,
    pool_has_context: Vec<bool>,
    cursor: usize,
}

impl Default for TaffyLayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TaffyLayoutEngine {
    pub fn new() -> Self {
        Self {
            tree: TaffyTree::new(),
            scratch_children: Vec::new(),
            pool: Vec::new(),
            pool_has_children: Vec::new(),
            pool_has_context: Vec::new(),
            cursor: 0,
        }
    }

    pub fn clear(&mut self) {
        self.cursor = 0;
    }

    fn acquire_node(
        &mut self,
        taffy_style: taffy::prelude::Style,
        children: &[LayoutId],
        context: Option<LeafMeasure>,
    ) -> NodeId {
        let idx = self.cursor;
        self.cursor += 1;
        if idx < self.pool.len() {
            let mut node = self.pool[idx];
            // A node with no children takes taffy's leaf path, which never clears the list of
            // out-of-flow boxes the node positioned while it was a containing block. The
            // rounding pass would follow that stale list and round whatever elements now hold
            // those nodes a second time, from this node's origin. Such a node is replaced.
            if children.is_empty()
                && !self
                    .tree
                    .hoisted_children(node)
                    .map_or(true, |h| h.is_empty())
            {
                let _ = self.tree.remove(node);
                node = self
                    .tree
                    .new_leaf(taffy::prelude::Style::default())
                    .expect("taffy new_leaf");
                self.pool[idx] = node;
                self.pool_has_children[idx] = false;
                self.pool_has_context[idx] = false;
            }
            if self.tree.style(node).expect("taffy style") != &taffy_style {
                self.tree
                    .set_style(node, taffy_style)
                    .expect("taffy set_style");
            }
            if !children.is_empty() {
                self.scratch_children.clear();
                self.scratch_children.extend(children.iter().map(|c| c.0));
                if !self
                    .tree
                    .child_ids(node)
                    .eq(self.scratch_children.iter().copied())
                {
                    self.tree
                        .set_children(node, &self.scratch_children)
                        .expect("taffy set_children");
                }
                self.pool_has_children[idx] = true;
            } else if self.pool_has_children[idx] {
                self.tree
                    .set_children(node, &[])
                    .expect("taffy set_children");
                self.pool_has_children[idx] = false;
            }
            match context {
                Some(LeafMeasure::Fixed(w, h)) => {
                    let unchanged = matches!(
                        self.tree.get_node_context(node),
                        Some(LeafMeasure::Fixed(pw, ph))
                            if pw.to_bits() == w.to_bits() && ph.to_bits() == h.to_bits()
                    );
                    if !unchanged {
                        self.tree
                            .set_node_context(node, Some(LeafMeasure::Fixed(w, h)))
                            .expect("taffy set_node_context");
                    }
                    self.pool_has_context[idx] = true;
                }
                Some(LeafMeasure::Text(measure)) => {
                    let unchanged = matches!(
                        self.tree.get_node_context(node),
                        Some(LeafMeasure::Text(previous)) if previous.matches(&measure)
                    );
                    if !unchanged {
                        self.tree
                            .set_node_context(node, Some(LeafMeasure::Text(measure)))
                            .expect("taffy set_node_context");
                    }
                    self.pool_has_context[idx] = true;
                }
                Some(custom) => {
                    self.pool_has_context[idx] = true;
                    self.tree
                        .set_node_context(node, Some(custom))
                        .expect("taffy set_node_context");
                }
                None => {
                    if self.pool_has_context[idx] {
                        self.pool_has_context[idx] = false;
                        self.tree
                            .set_node_context(node, None)
                            .expect("taffy set_node_context");
                    }
                }
            }
            node
        } else {
            let has_ctx = context.is_some();
            let has_kids = !children.is_empty();
            let node = if let Some(ctx) = context {
                self.tree
                    .new_leaf_with_context(taffy_style, ctx)
                    .expect("taffy new_leaf_with_context")
            } else if has_kids {
                self.scratch_children.clear();
                self.scratch_children.extend(children.iter().map(|c| c.0));
                self.tree
                    .new_with_children(taffy_style, &self.scratch_children)
                    .expect("taffy new_with_children")
            } else {
                self.tree.new_leaf(taffy_style).expect("taffy new_leaf")
            };
            self.pool.push(node);
            self.pool_has_children.push(has_kids);
            self.pool_has_context.push(has_ctx);
            node
        }
    }

    pub fn request_layout(&mut self, style: &Style, children: &[LayoutId]) -> LayoutId {
        LayoutId(self.acquire_node(style.to_taffy_style(), children, None))
    }

    pub fn request_fixed_layout(&mut self, style: &Style, width: f32, height: f32) -> LayoutId {
        LayoutId(self.acquire_node(
            style.to_taffy_style(),
            &[],
            Some(LeafMeasure::Fixed(width, height)),
        ))
    }

    pub fn request_measured_layout(
        &mut self,
        style: &Style,
        measure: impl FnMut(Size<Option<Pixels>>, Size<AvailableSpace>) -> Size<Pixels> + 'static,
    ) -> LayoutId {
        LayoutId(self.acquire_node(
            style.to_taffy_style(),
            &[],
            Some(LeafMeasure::Custom(Box::new(measure))),
        ))
    }

    pub(crate) fn request_text_layout(&mut self, style: &Style, measure: TextMeasure) -> LayoutId {
        LayoutId(self.acquire_node(
            style.to_taffy_style(),
            &[],
            Some(LeafMeasure::Text(measure)),
        ))
    }

    pub fn compute_layout(&mut self, root: LayoutId, available: Size<Pixels>) {
        // Detach root if it was a child in a previous frame, and detach any unused
        // tail nodes from previous frames so their closures/children aren't retained.
        if let Some(parent) = self.tree.parent(root.0) {
            let _ = self.tree.remove_child(parent, root.0);
        }
        for idx in self.cursor..self.pool.len() {
            let node = self.pool[idx];
            if self.pool_has_children[idx] {
                let _ = self.tree.set_children(node, &[]);
                self.pool_has_children[idx] = false;
            }
            if self.pool_has_context[idx] {
                let _ = self.tree.set_node_context(node, None);
                self.pool_has_context[idx] = false;
            }
        }
        let avail = TaffySize {
            width: AvailableSpace::Definite(available.width.0),
            height: AvailableSpace::Definite(available.height.0),
        };
        self.tree
            .compute_layout_with_measure(root.0, avail, |inputs, _node_id, node_context, style| {
                taffy::compute_leaf_layout(
                    inputs,
                    style,
                    |_, _| 0.0,
                    |known_dimensions, available_space| match node_context {
                        Some(LeafMeasure::Fixed(w, h)) => TaffySize {
                            width: known_dimensions.width.unwrap_or(*w),
                            height: known_dimensions.height.unwrap_or(*h),
                        },
                        Some(LeafMeasure::Text(measure)) => {
                            let measured = measure.measure(
                                Size::new(
                                    known_dimensions.width.map(Pixels),
                                    known_dimensions.height.map(Pixels),
                                ),
                                Size::new(available_space.width, available_space.height),
                            );
                            TaffySize {
                                width: measured.width.0,
                                height: measured.height.0,
                            }
                        }
                        Some(LeafMeasure::Custom(measure)) => {
                            let known_px = Size::new(
                                known_dimensions.width.map(Pixels),
                                known_dimensions.height.map(Pixels),
                            );
                            let avail_px = Size::new(available_space.width, available_space.height);
                            let measured = measure(known_px, avail_px);
                            TaffySize {
                                width: measured.width.0,
                                height: measured.height.0,
                            }
                        }
                        None => TaffySize::ZERO,
                    },
                )
            })
            .expect("taffy compute_layout");
    }

    /// Returns the absolute window-space bounds of `id`, given its parent's computed origin.
    pub fn layout_bounds(&self, id: LayoutId, parent_origin: Point<Pixels>) -> Bounds<Pixels> {
        let layout = self.tree.layout(id.0).expect("taffy layout");
        Bounds::new(
            Point::new(
                Pixels(parent_origin.x.0 + layout.location.x),
                Pixels(parent_origin.y.0 + layout.location.y),
            ),
            Size::new(Pixels(layout.size.width), Pixels(layout.size.height)),
        )
    }

    /// How far the unrounded position of `id` within its parent lies from the rounded one the
    /// bounds carry. Summed down the tree it gives an element's offset from its rounded origin
    /// to where a browser, which keeps fractional positions, would place it.
    pub fn rounding_residual(&self, id: LayoutId) -> Point<Pixels> {
        let rounded = self.tree.layout(id.0).expect("taffy layout").location;
        let unrounded = self.tree.unrounded_layout(id.0).location;
        Point::new(
            Pixels(unrounded.x - rounded.x),
            Pixels(unrounded.y - rounded.y),
        )
    }

    /// Returns the computed scrollable content size of `id`.
    pub fn content_size(&self, id: LayoutId) -> Size<Pixels> {
        let layout = self.tree.layout(id.0).expect("taffy layout");
        let ov = layout.scrollable_overflow_rect;
        Size::new(
            Pixels(ov.right().max(layout.size.width)),
            Pixels(ov.bottom().max(layout.size.height)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::px;
    use crate::style::{StyleRefinement, Styled};

    #[test]
    fn flexbox_and_grid_layout_compute_expected_bounds() {
        let mut engine = TaffyLayoutEngine::new();
        let child_style = Style::from_refinement(&StyleRefinement::default().h(px(40.0)).flex_1());
        let c1 = engine.request_layout(&child_style, &[]);
        let c2 = engine.request_layout(&child_style, &[]);

        let row_style = Style::from_refinement(
            &StyleRefinement::default()
                .flex()
                .flex_row()
                .w(px(220.0))
                .h(px(60.0))
                .p(px(10.0))
                .gap(px(20.0)),
        );
        let root = engine.request_layout(&row_style, &[c1, c2]);
        engine.compute_layout(root, Size::new(px(400.0), px(300.0)));

        let rb = engine.layout_bounds(root, Point::ZERO);
        let b1 = engine.layout_bounds(c1, rb.origin);
        let b2 = engine.layout_bounds(c2, rb.origin);
        assert_eq!(rb.size, Size::new(px(220.0), px(60.0)));
        // Available inner width = 220 - 20(padding) - 20(gap) = 180 -> 90 each!
        assert_eq!(b1, Bounds::from_xywh(10.0, 10.0, 90.0, 40.0));
        assert_eq!(b2, Bounds::from_xywh(120.0, 10.0, 90.0, 40.0));
    }

    #[test]
    fn pooled_nodes_handle_identical_frames_resizes_and_structural_changes() {
        let mut engine = TaffyLayoutEngine::new();
        let leaf_style = Style::from_refinement(&StyleRefinement::default().h(px(20.0)));
        let col_style = Style::from_refinement(
            &StyleRefinement::default()
                .flex()
                .flex_col()
                .w(px(200.0))
                .h(px(100.0)),
        );

        // Frame 1: 2 fixed leaves under a column.
        let a = engine.request_fixed_layout(&leaf_style, 50.0, 20.0);
        let b = engine.request_fixed_layout(&leaf_style, 80.0, 20.0);
        let root1 = engine.request_layout(&col_style, &[a, b]);
        engine.compute_layout(root1, Size::new(px(200.0), px(100.0)));
        assert_eq!(
            engine.layout_bounds(b, Point::ZERO),
            Bounds::from_xywh(0.0, 20.0, 200.0, 20.0)
        );

        // Frame 2: identical tree hits Taffy's warm cache with exact bounds.
        engine.clear();
        let a2 = engine.request_fixed_layout(&leaf_style, 50.0, 20.0);
        let b2 = engine.request_fixed_layout(&leaf_style, 80.0, 20.0);
        let root2 = engine.request_layout(&col_style, &[a2, b2]);
        engine.compute_layout(root2, Size::new(px(200.0), px(100.0)));
        assert_eq!(
            engine.layout_bounds(b2, Point::ZERO),
            Bounds::from_xywh(0.0, 20.0, 200.0, 20.0)
        );

        // Frame 3: shrink tree to 1 custom-measured leaf as root (reusing node 0).
        engine.clear();
        let single_style = Style::from_refinement(&StyleRefinement::default());
        let root3 =
            engine.request_measured_layout(&single_style, |_, _| Size::new(px(77.0), px(33.0)));
        engine.compute_layout(root3, Size::new(px(300.0), px(300.0)));
        assert_eq!(
            engine.layout_bounds(root3, Point::ZERO),
            Bounds::from_xywh(0.0, 0.0, 77.0, 33.0)
        );
    }
}
