//! iOS `UIAccessibility` container & element bridge.
//!
//! Pure-Rust representation mapping [`accesskit::TreeUpdate`] snapshots onto `UIAccessibilityTraits`,
//! labels, values, logical point frames, hit-testing, and VoiceOver actions (`accessibilityActivate`,
//! `accessibilityIncrement`, `accessibilityDecrement`, `accessibilityScroll`), compiled and tested
//! cross-platform on Linux and bridged into `UIView` / `UIAccessibilityElement` on iOS.

#[cfg(feature = "accessibility")]
use accesskit::{Action, ActionRequest, NodeId, Role, TreeUpdate};
use std::collections::HashMap;

use crate::types::Rect;

/// Standard `UIAccessibilityTraits` bitflags (matches Apple UIKit `UIAccessibilityConstants.h`).
pub const UI_ACCESSIBILITY_TRAIT_NONE: u64 = 0;
pub const UI_ACCESSIBILITY_TRAIT_BUTTON: u64 = 1 << 0;
pub const UI_ACCESSIBILITY_TRAIT_LINK: u64 = 1 << 1;
pub const UI_ACCESSIBILITY_TRAIT_IMAGE: u64 = 1 << 2;
pub const UI_ACCESSIBILITY_TRAIT_SELECTED: u64 = 1 << 3;
pub const UI_ACCESSIBILITY_TRAIT_STATIC_TEXT: u64 = 1 << 6;
pub const UI_ACCESSIBILITY_TRAIT_NOT_ENABLED: u64 = 1 << 8;
pub const UI_ACCESSIBILITY_TRAIT_ADJUSTABLE: u64 = 1 << 12;
pub const UI_ACCESSIBILITY_TRAIT_HEADER: u64 = 1 << 16;

/// Snapshot of one `UIAccessibilityElement` exposed to VoiceOver on iOS.
#[derive(Debug, Clone, PartialEq)]
pub struct IosAccessibilityElementData {
    pub node_id: u64,
    pub label: Option<String>,
    pub value: Option<String>,
    pub hint: Option<String>,
    pub frame_points: Rect,
    pub traits: u64,
    pub is_accessibility_element: bool,
    pub children: Vec<u64>,
}

/// Stateful pure-Rust mirror backing iOS `UIAccessibilityContainer`.
#[derive(Debug)]
pub struct IosAccessibilityBridge {
    root_id: Option<u64>,
    focus_id: Option<u64>,
    scale_factor: f32,
    bounds_px: HashMap<u64, Rect>,
    elements: HashMap<u64, IosAccessibilityElementData>,
    ordered_elements: Vec<u64>,
}

impl Default for IosAccessibilityBridge {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl IosAccessibilityBridge {
    pub fn new() -> Self {
        Self {
            root_id: None,
            focus_id: None,
            scale_factor: 1.0,
            bounds_px: HashMap::new(),
            elements: HashMap::new(),
            ordered_elements: Vec::new(),
        }
    }

    /// Updates the display scale factor used to convert physical-pixel `TreeUpdate` bounds into
    /// UIKit logical points (`frame_points`).
    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        if (self.scale_factor - scale).abs() <= 0.0001 {
            return;
        }
        self.scale_factor = scale;
        let inv = 1.0 / scale;
        for (id, el) in &mut self.elements {
            if let Some(&px) = self.bounds_px.get(id) {
                el.frame_points =
                    Rect::new(px.x * inv, px.y * inv, px.width * inv, px.height * inv);
            }
        }
    }

    #[cfg(feature = "accessibility")]
    pub fn apply_update(&mut self, update: &TreeUpdate) {
        if let Some(tree) = &update.tree {
            self.root_id = Some(tree.root.0);
        }
        self.focus_id = Some(update.focus.0);
        let inv_scale = 1.0 / self.scale_factor.max(0.5);

        for (id, node) in &update.nodes {
            let role = node.role();
            let mut traits = role_to_ui_traits(role);
            if node.is_disabled() {
                traits |= UI_ACCESSIBILITY_TRAIT_NOT_ENABLED;
            }
            if node
                .toggled()
                .is_some_and(|t| t == accesskit::Toggled::True)
                || node.is_selected().unwrap_or(false)
            {
                traits |= UI_ACCESSIBILITY_TRAIT_SELECTED;
            }
            let px_rect = node.bounds().map_or(Rect::default(), |b| {
                Rect::new(
                    b.x0 as f32,
                    b.y0 as f32,
                    (b.x1 - b.x0).max(0.0) as f32,
                    (b.y1 - b.y0).max(0.0) as f32,
                )
            });
            self.bounds_px.insert(id.0, px_rect);
            // Convert physical-pixel bounds from `WindowTree::native_update()` into logical points.
            let frame_points = Rect::new(
                px_rect.x * inv_scale,
                px_rect.y * inv_scale,
                px_rect.width * inv_scale,
                px_rect.height * inv_scale,
            );
            let children: Vec<u64> = node.children().iter().map(|c| c.0).collect();
            let is_leaf_interactive = children.is_empty()
                || matches!(
                    role,
                    Role::Button
                        | Role::DefaultButton
                        | Role::Link
                        | Role::CheckBox
                        | Role::RadioButton
                        | Role::Switch
                        | Role::TextInput
                        | Role::MultilineTextInput
                        | Role::SearchInput
                        | Role::Slider
                );
            let data = IosAccessibilityElementData {
                node_id: id.0,
                label: node.label().map(str::to_string),
                value: node.value().map(str::to_string),
                hint: node.description().map(str::to_string),
                frame_points,
                traits,
                is_accessibility_element: is_leaf_interactive && role != Role::Window,
                children,
            };
            self.elements.insert(id.0, data);
        }

        self.rebuild_flattened_order();
    }

    fn rebuild_flattened_order(&mut self) {
        self.ordered_elements.clear();
        let Some(root) = self.root_id else {
            return;
        };
        let mut stack = vec![root];
        let mut visited = std::collections::HashSet::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            if let Some(el) = self.elements.get(&id) {
                if el.is_accessibility_element {
                    self.ordered_elements.push(id);
                }
                for &child in el.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
        // Prune detached nodes so removed subtrees do not leak or accept VoiceOver actions.
        self.elements.retain(|id, _| visited.contains(id));
        self.bounds_px.retain(|id, _| visited.contains(id));
        if let Some(f) = self.focus_id
            && !visited.contains(&f)
        {
            self.focus_id = None;
        }
    }

    pub fn accessibility_element_count(&self) -> usize {
        self.ordered_elements.len()
    }

    pub fn accessibility_element_at(&self, index: usize) -> Option<&IosAccessibilityElementData> {
        let id = *self.ordered_elements.get(index)?;
        self.elements.get(&id)
    }

    pub fn focused_element(&self) -> Option<&IosAccessibilityElementData> {
        self.elements.get(&self.focus_id?)
    }

    pub fn hit_test_point(&self, x: f32, y: f32) -> Option<&IosAccessibilityElementData> {
        self.ordered_elements
            .iter()
            .rev()
            .filter_map(|id| self.elements.get(id))
            .find(|el| el.frame_points.contains(x, y))
    }

    #[cfg(feature = "accessibility")]
    pub fn perform_activate(&self, node_id: u64) -> Option<ActionRequest> {
        self.elements.get(&node_id)?;
        Some(ActionRequest {
            action: Action::Click,
            target_tree: accesskit::TreeId::ROOT,
            target_node: NodeId(node_id),
            data: None,
        })
    }

    #[cfg(feature = "accessibility")]
    pub fn perform_increment(&self, node_id: u64) -> Option<ActionRequest> {
        self.elements.get(&node_id)?;
        Some(ActionRequest {
            action: Action::Increment,
            target_tree: accesskit::TreeId::ROOT,
            target_node: NodeId(node_id),
            data: None,
        })
    }

    #[cfg(feature = "accessibility")]
    pub fn perform_decrement(&self, node_id: u64) -> Option<ActionRequest> {
        self.elements.get(&node_id)?;
        Some(ActionRequest {
            action: Action::Decrement,
            target_tree: accesskit::TreeId::ROOT,
            target_node: NodeId(node_id),
            data: None,
        })
    }
}

#[cfg(feature = "accessibility")]
fn role_to_ui_traits(role: Role) -> u64 {
    match role {
        Role::Button | Role::DefaultButton => UI_ACCESSIBILITY_TRAIT_BUTTON,
        Role::Link => UI_ACCESSIBILITY_TRAIT_LINK,
        Role::Image => UI_ACCESSIBILITY_TRAIT_IMAGE,
        Role::Heading => UI_ACCESSIBILITY_TRAIT_HEADER | UI_ACCESSIBILITY_TRAIT_STATIC_TEXT,
        Role::Label | Role::Paragraph => UI_ACCESSIBILITY_TRAIT_STATIC_TEXT,
        Role::Slider => UI_ACCESSIBILITY_TRAIT_ADJUSTABLE,
        Role::CheckBox | Role::RadioButton | Role::Switch => UI_ACCESSIBILITY_TRAIT_BUTTON,
        _ => UI_ACCESSIBILITY_TRAIT_NONE,
    }
}

#[cfg(all(test, feature = "accessibility"))]
mod tests {
    use super::*;
    use accesskit::{Node, Rect as AkRect, TreeInfo};

    #[test]
    fn ios_uiaccessibility_bridge_flattens_elements_and_dispatches_actions() {
        let mut bridge = IosAccessibilityBridge::new();
        bridge.set_scale_factor(3.0);
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(10), NodeId(20)]);

        // `WindowTree::native_update()` delivers physical pixels (3x Retina).
        let mut heading = Node::new(Role::Heading);
        heading.set_label("Settings");
        heading.set_bounds(AkRect::new(0.0, 0.0, 960.0, 132.0));

        let mut slider = Node::new(Role::Slider);
        slider.set_label("Volume");
        slider.set_value("50%");
        slider.set_bounds(AkRect::new(48.0, 180.0, 900.0, 300.0));

        let update = TreeUpdate {
            nodes: vec![
                (NodeId(1), root),
                (NodeId(10), heading),
                (NodeId(20), slider),
            ],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: accesskit::TreeId::ROOT,
            focus: NodeId(20),
        };
        bridge.apply_update(&update);

        assert_eq!(bridge.accessibility_element_count(), 2);
        let first = bridge.accessibility_element_at(0).unwrap();
        assert_eq!(first.label.as_deref(), Some("Settings"));
        assert_eq!(first.frame_points, Rect::new(0.0, 0.0, 320.0, 44.0));
        assert_ne!(first.traits & UI_ACCESSIBILITY_TRAIT_HEADER, 0);

        // Logical-point hit test at (100, 80) matches slider frame (16..300, 60..100).
        let hit = bridge.hit_test_point(100.0, 80.0).unwrap();
        assert_eq!(hit.node_id, 20);
        assert_eq!(hit.frame_points, Rect::new(16.0, 60.0, 284.0, 40.0));
        assert_ne!(hit.traits & UI_ACCESSIBILITY_TRAIT_ADJUSTABLE, 0);

        let inc = bridge.perform_increment(20).unwrap();
        assert_eq!(inc.action, Action::Increment);
        assert_eq!(inc.target_node, NodeId(20));

        // Detaching NodeId(20) must prune it so hit-testing and actions fail.
        let mut updated_root = Node::new(Role::Window);
        updated_root.set_children(vec![NodeId(10)]);
        bridge.apply_update(&TreeUpdate {
            nodes: vec![(NodeId(1), updated_root)],
            tree: None,
            tree_id: accesskit::TreeId::ROOT,
            focus: NodeId(10),
        });
        assert_eq!(bridge.accessibility_element_count(), 1);
        assert!(bridge.hit_test_point(100.0, 80.0).is_none());
        assert!(bridge.perform_increment(20).is_none());
    }
}
