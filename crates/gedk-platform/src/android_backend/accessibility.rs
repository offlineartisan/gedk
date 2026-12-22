//! Android `AccessibilityNodeProvider` virtual view tree bridge.
//!
//! Pure-Rust representation of the Android `AccessibilityNodeProvider` virtual tree that maps
//! [`accesskit::TreeUpdate`] snapshots to Android virtual view IDs, widget class names, screen
//! bounds, accessibility actions, and routes TalkBack / Switch Access actions back into
//! [`accesskit::ActionRequest`]s on the UI thread.

#[cfg(feature = "accessibility")]
use accesskit::{Action, ActionData, ActionRequest, NodeId, Role, TreeUpdate};
use std::collections::{HashMap, HashSet};

/// Sentinel virtual view ID representing the host `View` root in Android's
/// `AccessibilityNodeProvider` API (`View.NO_ID` / `AccessibilityNodeProvider.HOST_VIEW_ID`).
pub const HOST_VIEW_ID: i32 = -1;

/// Standard Android `AccessibilityNodeInfo` action bitmasks.
pub const ACTION_FOCUS: i32 = 1;
pub const ACTION_CLEAR_FOCUS: i32 = 2;
pub const ACTION_CLICK: i32 = 16;
pub const ACTION_ACCESSIBILITY_FOCUS: i32 = 64;
pub const ACTION_CLEAR_ACCESSIBILITY_FOCUS: i32 = 128;
pub const ACTION_SCROLL_FORWARD: i32 = 4096;
pub const ACTION_SCROLL_BACKWARD: i32 = 8192;
pub const ACTION_SET_TEXT: i32 = 2_097_152;

/// Android `AccessibilityNodeInfo` focus query kinds.
pub const FOCUS_INPUT: i32 = 1;
pub const FOCUS_ACCESSIBILITY: i32 = 2;

/// Snapshot of a single virtual node returned by
/// `AccessibilityNodeProvider.createAccessibilityNodeInfo(virtualViewId)`.
#[derive(Debug, Clone, PartialEq)]
pub struct AndroidVirtualNode {
    pub virtual_view_id: i32,
    pub accesskit_id: u64,
    pub parent_id: i32,
    pub children: Vec<i32>,
    pub class_name: &'static str,
    pub text: Option<String>,
    pub content_description: Option<String>,
    /// Screen-space bounds `(left, top, right, bottom)` in physical pixels.
    pub bounds_px: (i32, i32, i32, i32),
    pub focusable: bool,
    pub focused: bool,
    pub accessibility_focused: bool,
    pub clickable: bool,
    pub checkable: bool,
    pub checked: bool,
    pub editable: bool,
    pub enabled: bool,
    pub actions_mask: i32,
}

/// Stateful pure-Rust mirror backing Android's `AccessibilityNodeProvider`.
#[derive(Debug, Default)]
pub struct AndroidAccessibilityProvider {
    root_id: Option<u64>,
    focus_id: Option<u64>,
    accessibility_focus_id: Option<u64>,
    id_to_virtual: HashMap<u64, i32>,
    virtual_to_id: HashMap<i32, u64>,
    next_virtual_id: i32,
    nodes: HashMap<i32, AndroidVirtualNode>,
}

#[allow(dead_code)]
impl AndroidAccessibilityProvider {
    pub fn new() -> Self {
        Self {
            next_virtual_id: 1,
            ..Default::default()
        }
    }

    fn alloc_virtual_id(&mut self, node_id: u64) -> i32 {
        if let Some(&vid) = self.id_to_virtual.get(&node_id) {
            return vid;
        }
        let vid = self.next_virtual_id;
        self.next_virtual_id = self.next_virtual_id.saturating_add(1).max(1);
        self.id_to_virtual.insert(node_id, vid);
        self.virtual_to_id.insert(vid, node_id);
        vid
    }

    #[cfg(feature = "accessibility")]
    pub fn apply_update(&mut self, update: &TreeUpdate) {
        if let Some(tree) = &update.tree {
            self.root_id = Some(tree.root.0);
        }
        self.focus_id = Some(update.focus.0);

        for (id, node) in &update.nodes {
            let vid = self.alloc_virtual_id(id.0);
            let child_vids: Vec<i32> = node
                .children()
                .iter()
                .map(|c| self.alloc_virtual_id(c.0))
                .collect();
            let role = node.role();
            let class_name = role_to_android_class(role);
            let editable = matches!(
                role,
                Role::TextInput | Role::MultilineTextInput | Role::SearchInput
            );
            let checkable = node.toggled().is_some()
                || matches!(role, Role::CheckBox | Role::RadioButton | Role::Switch);
            let checked = node
                .toggled()
                .is_some_and(|t| t == accesskit::Toggled::True);
            let clickable = node.supports_action(Action::Click)
                || matches!(
                    role,
                    Role::Button | Role::Link | Role::CheckBox | Role::RadioButton | Role::Switch
                );
            let focusable = node.supports_action(Action::Focus) || clickable || editable;
            let enabled = !node.is_disabled();

            let mut actions_mask = ACTION_ACCESSIBILITY_FOCUS | ACTION_CLEAR_ACCESSIBILITY_FOCUS;
            if focusable {
                actions_mask |= ACTION_FOCUS | ACTION_CLEAR_FOCUS;
            }
            if clickable {
                actions_mask |= ACTION_CLICK;
            }
            if editable {
                actions_mask |= ACTION_SET_TEXT;
            }
            if node.supports_action(Action::ScrollDown) || node.supports_action(Action::ScrollRight)
            {
                actions_mask |= ACTION_SCROLL_FORWARD;
            }
            if node.supports_action(Action::ScrollUp) || node.supports_action(Action::ScrollLeft) {
                actions_mask |= ACTION_SCROLL_BACKWARD;
            }

            // `WindowTree::native_update()` already delivers AccessKit bounds in physical pixels.
            let bounds_px = node.bounds().map_or((0, 0, 0, 0), |b| {
                (
                    b.x0.round() as i32,
                    b.y0.round() as i32,
                    b.x1.round() as i32,
                    b.y1.round() as i32,
                )
            });
            let value = node.value().map(str::to_string);
            let label = node.label().map(str::to_string);
            let (text, content_description) = if editable {
                (value, label)
            } else {
                (label.clone(), label)
            };

            let entry = AndroidVirtualNode {
                virtual_view_id: vid,
                accesskit_id: id.0,
                parent_id: HOST_VIEW_ID,
                children: child_vids,
                class_name,
                text,
                content_description,
                bounds_px,
                focusable,
                focused: self.focus_id == Some(id.0),
                accessibility_focused: self.accessibility_focus_id == Some(id.0),
                clickable,
                checkable,
                checked,
                editable,
                enabled,
                actions_mask,
            };
            self.nodes.insert(vid, entry);
        }

        // Prune nodes no longer reachable from `root_id` so deleted subtrees do not leak or
        // remain addressable via `create_node_info`/`find_nodes_by_text`/`perform_action`.
        if let Some(root_ak) = self.root_id
            && let Some(&root_vid) = self.id_to_virtual.get(&root_ak)
        {
            let mut reachable = HashSet::new();
            let mut stack = vec![root_vid];
            while let Some(vid) = stack.pop() {
                if !reachable.insert(vid) {
                    continue;
                }
                if let Some(n) = self.nodes.get(&vid) {
                    for &child in &n.children {
                        stack.push(child);
                    }
                }
            }
            self.nodes.retain(|vid, _| reachable.contains(vid));
            self.virtual_to_id.retain(|vid, _| reachable.contains(vid));
            self.id_to_virtual.retain(|_, vid| reachable.contains(vid));
            if let Some(af) = self.accessibility_focus_id
                && !self.id_to_virtual.contains_key(&af)
            {
                self.accessibility_focus_id = None;
            }
        }

        // Recompute parent links and focused flags across all live nodes.
        for node in self.nodes.values_mut() {
            node.parent_id = HOST_VIEW_ID;
        }
        let parent_edges: Vec<(i32, i32)> = self
            .nodes
            .values()
            .flat_map(|parent| {
                parent
                    .children
                    .iter()
                    .copied()
                    .map(move |child| (child, parent.virtual_view_id))
            })
            .collect();
        for (child, parent) in parent_edges {
            if let Some(node) = self.nodes.get_mut(&child) {
                node.parent_id = parent;
            }
        }
        let focus_id = self.focus_id;
        let a11y_focus = self.accessibility_focus_id;
        for node in self.nodes.values_mut() {
            node.focused = focus_id == Some(node.accesskit_id);
            node.accessibility_focused = a11y_focus == Some(node.accesskit_id);
        }
    }

    /// Implements `AccessibilityNodeProvider.createAccessibilityNodeInfo(virtualViewId)`.
    pub fn create_node_info(&self, virtual_view_id: i32) -> Option<&AndroidVirtualNode> {
        if virtual_view_id == HOST_VIEW_ID {
            let root = self.root_id?;
            let vid = *self.id_to_virtual.get(&root)?;
            self.nodes.get(&vid)
        } else {
            self.nodes.get(&virtual_view_id)
        }
    }

    /// Implements `AccessibilityNodeProvider.findAccessibilityNodeInfosByText(text, virtualViewId)`.
    pub fn find_nodes_by_text(&self, query: &str) -> Vec<&AndroidVirtualNode> {
        let needle = query.to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<&AndroidVirtualNode> = self
            .nodes
            .values()
            .filter(|n| {
                n.text
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains(&needle))
                    || n.content_description
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(&needle))
            })
            .collect();
        found.sort_by_key(|n| n.virtual_view_id);
        found
    }

    /// Implements `AccessibilityNodeProvider.findFocus(focusType)`.
    pub fn find_focus(&self, focus_type: i32) -> Option<&AndroidVirtualNode> {
        let target = match focus_type {
            FOCUS_INPUT => self.focus_id?,
            FOCUS_ACCESSIBILITY => self.accessibility_focus_id?,
            _ => return None,
        };
        let vid = *self.id_to_virtual.get(&target)?;
        self.nodes.get(&vid)
    }

    /// Implements `AccessibilityNodeProvider.performAction(virtualViewId, action, arguments)`.
    /// Returns an `accesskit::ActionRequest` to dispatch onto the UI thread when handled.
    #[cfg(feature = "accessibility")]
    pub fn perform_action(
        &mut self,
        virtual_view_id: i32,
        action: i32,
        arg_text: Option<String>,
    ) -> Option<ActionRequest> {
        let target_raw = if virtual_view_id == HOST_VIEW_ID {
            self.root_id?
        } else {
            *self.virtual_to_id.get(&virtual_view_id)?
        };
        let target = NodeId(target_raw);

        match action {
            ACTION_ACCESSIBILITY_FOCUS => {
                self.accessibility_focus_id = Some(target_raw);
                for node in self.nodes.values_mut() {
                    node.accessibility_focused = node.accesskit_id == target_raw;
                }
                Some(ActionRequest {
                    action: Action::Focus,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: target,
                    data: None,
                })
            }
            ACTION_CLEAR_ACCESSIBILITY_FOCUS => {
                if self.accessibility_focus_id == Some(target_raw) {
                    self.accessibility_focus_id = None;
                    for node in self.nodes.values_mut() {
                        node.accessibility_focused = false;
                    }
                }
                Some(ActionRequest {
                    action: Action::Blur,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: target,
                    data: None,
                })
            }
            ACTION_CLICK => Some(ActionRequest {
                action: Action::Click,
                target_tree: accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            }),
            ACTION_FOCUS => Some(ActionRequest {
                action: Action::Focus,
                target_tree: accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            }),
            ACTION_CLEAR_FOCUS => Some(ActionRequest {
                action: Action::Blur,
                target_tree: accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            }),
            ACTION_SCROLL_FORWARD => Some(ActionRequest {
                action: Action::ScrollDown,
                target_tree: accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            }),
            ACTION_SCROLL_BACKWARD => Some(ActionRequest {
                action: Action::ScrollUp,
                target_tree: accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            }),
            ACTION_SET_TEXT => Some(ActionRequest {
                action: Action::SetValue,
                target_tree: accesskit::TreeId::ROOT,
                target_node: target,
                data: arg_text.map(|s| ActionData::Value(s.into_boxed_str())),
            }),
            _ => None,
        }
    }
}

#[cfg(feature = "accessibility")]
fn role_to_android_class(role: Role) -> &'static str {
    match role {
        Role::Button | Role::DefaultButton => "android.widget.Button",
        Role::CheckBox => "android.widget.CheckBox",
        Role::RadioButton => "android.widget.RadioButton",
        Role::Switch => "android.widget.Switch",
        Role::TextInput | Role::MultilineTextInput | Role::SearchInput => "android.widget.EditText",
        Role::Slider => "android.widget.SeekBar",
        Role::ProgressIndicator => "android.widget.ProgressBar",
        Role::Image => "android.widget.ImageView",
        Role::ScrollView => "android.widget.ScrollView",
        Role::List => "android.widget.ListView",
        Role::Label | Role::Heading | Role::Paragraph => "android.widget.TextView",
        _ => "android.view.View",
    }
}

#[cfg(all(test, feature = "accessibility"))]
mod tests {
    use super::*;
    use accesskit::{Node, Rect, TreeInfo};

    #[test]
    fn android_node_provider_maps_tree_and_performs_actions() {
        let mut provider = AndroidAccessibilityProvider::new();
        let mut root = Node::new(Role::Window);
        root.set_label("Demo");
        root.set_children(vec![NodeId(2), NodeId(3)]);

        let mut btn = Node::new(Role::Button);
        btn.set_label("Save");
        btn.add_action(Action::Click);
        // `WindowTree::native_update()` supplies physical-pixel bounds directly.
        btn.set_bounds(Rect::new(20.0, 40.0, 180.0, 120.0));

        let mut input = Node::new(Role::TextInput);
        input.set_label("Name");
        input.set_value("Ada");
        input.add_action(Action::Focus);

        let update = TreeUpdate {
            nodes: vec![(NodeId(1), root), (NodeId(2), btn), (NodeId(3), input)],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: accesskit::TreeId::ROOT,
            focus: NodeId(3),
        };
        provider.apply_update(&update);

        let root_info = provider.create_node_info(HOST_VIEW_ID).expect("root info");
        assert_eq!(root_info.children.len(), 2);
        let save_matches = provider.find_nodes_by_text("save");
        assert_eq!(save_matches.len(), 1);
        let save = save_matches[0];
        assert_eq!(save.class_name, "android.widget.Button");
        assert_eq!(save.bounds_px, (20, 40, 180, 120));
        assert!(save.clickable);

        let focused = provider.find_focus(FOCUS_INPUT).expect("input focus");
        assert_eq!(focused.class_name, "android.widget.EditText");
        assert_eq!(focused.text.as_deref(), Some("Ada"));

        let save_vid = save.virtual_view_id;
        let input_vid = focused.virtual_view_id;
        let click = provider
            .perform_action(save_vid, ACTION_CLICK, None)
            .expect("click action");
        assert_eq!(click.action, Action::Click);
        assert_eq!(click.target_node, NodeId(2));

        let set_text = provider
            .perform_action(input_vid, ACTION_SET_TEXT, Some("Grace".to_string()))
            .expect("set text action");
        assert_eq!(set_text.action, Action::SetValue);
        assert_eq!(set_text.target_node, NodeId(3));

        // Detaching NodeId(2) must prune it from nodes/maps and reject further lookups/actions.
        let mut updated_root = Node::new(Role::Window);
        updated_root.set_label("Demo");
        updated_root.set_children(vec![NodeId(3)]);
        provider.apply_update(&TreeUpdate {
            nodes: vec![(NodeId(1), updated_root)],
            tree: None,
            tree_id: accesskit::TreeId::ROOT,
            focus: NodeId(3),
        });
        assert!(provider.create_node_info(save_vid).is_none());
        assert!(provider.find_nodes_by_text("save").is_empty());
        assert!(
            provider
                .perform_action(save_vid, ACTION_CLICK, None)
                .is_none()
        );
    }
}
