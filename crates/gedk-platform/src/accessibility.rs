#[cfg(feature = "accessibility")]
use std::cell::RefCell;
#[cfg(feature = "accessibility")]
use std::collections::HashMap;
#[cfg(feature = "accessibility")]
use std::rc::Rc;

#[cfg(feature = "accessibility")]
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};

use crate::error::{PlatformError, Result};
use crate::text::ShapedText;
use crate::types::{AccessibilityActionKind, AccessibilityElementId, Rect, WindowId};

/// Accessibility element role mapped to AccessKit roles.
#[repr(i32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AccessibilityRole {
    Unknown = 0,
    DefaultButton = 1,
    Audio = 2,
    Video = 3,
    StaticText = 4,
    Container = 5,
    Panel = 6,
    Button = 7,
    Link = 8,
    CheckBox = 9,
    RadioButton = 10,
    CheckButton = 11,
    ScrollBar = 12,
    ScrollView = 13,
    Splitter = 14,
    Slider = 15,
    SpinButton = 16,
    ProgressIndicator = 17,
    TextField = 18,
    MultilineTextField = 19,
    ColorPicker = 20,
    Table = 21,
    Cell = 22,
    Row = 23,
    RowGroup = 24,
    RowHeader = 25,
    ColumnHeader = 26,
    Tree = 27,
    TreeItem = 28,
    List = 29,
    ListItem = 30,
    ListBox = 31,
    ListBoxOption = 32,
    TabBar = 33,
    Tab = 34,
    TabPanel = 35,
    MenuBar = 36,
    Menu = 37,
    MenuItem = 38,
    MenuItemCheckBox = 39,
    MenuItemRadio = 40,
    Image = 41,
    Window = 42,
    TitleBar = 43,
    Dialog = 44,
    Tooltip = 45,
    Region = 46,
    TextRun = 47,
    /// AccessKit `RadioGroup`, the named container of a set of [`Self::RadioButton`]s.
    RadioGroup = 48,
    /// AccessKit `ComboBox`, a collapsed control that opens a list of options.
    ComboBox = 49,
}

/// Accessibility element boolean flags.
#[repr(i32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AccessibilityFlag {
    Hidden = 0,
    Multiselectable = 1,
    Required = 2,
    Visited = 3,
    Busy = 4,
    Modal = 5,
    TouchPassthrough = 6,
    ReadOnly = 7,
    Disabled = 8,
    ClipsChildren = 9,
}

/// Result of [`AccessibilityTree::create_text_edit_elements`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEditElements {
    /// Line container element ID (direct child of the text field).
    pub line_id: AccessibilityElementId,
    /// Logical-order `TEXT_RUN` child IDs created from the `ShapedText` buffer.
    pub run_ids: Vec<AccessibilityElementId>,
}

#[cfg(feature = "accessibility")]
pub(crate) struct NoopChangeHandler;

#[cfg(feature = "accessibility")]
impl TreeChangeHandler for NoopChangeHandler {
    fn node_added(&mut self, _node: &NodeRef) {}
    fn node_updated(&mut self, _old_node: &NodeRef, _new_node: &NodeRef) {}
    fn focus_moved(&mut self, _old_node: Option<&NodeRef>, _new_node: Option<&NodeRef>) {}
    fn node_removed(&mut self, _node: &NodeRef) {}
}

#[cfg(feature = "accessibility")]
pub(crate) struct ConsumerTrees {
    trees: HashMap<WindowId, Tree>,
}

#[cfg(feature = "accessibility")]
impl ConsumerTrees {
    pub(crate) fn new() -> Self {
        Self {
            trees: HashMap::new(),
        }
    }

    pub(crate) fn apply_update(&mut self, window_id: WindowId, update: accesskit::TreeUpdate) {
        if let Some(tree) = self.trees.get_mut(&window_id) {
            if update.tree.is_some() {
                *tree = Tree::new(update, true);
            } else {
                tree.update_and_process_changes(update, &mut NoopChangeHandler);
            }
        } else {
            self.trees.insert(window_id, Tree::new(update, true));
        }
    }

    pub(crate) fn get(&self, window_id: WindowId) -> Option<&Tree> {
        self.trees.get(&window_id)
    }

    pub(crate) fn remove(&mut self, window_id: WindowId) {
        self.trees.remove(&window_id);
    }
}

/// Safe per-window handle for mutating and committing the AccessKit-backed accessibility tree.
pub struct AccessibilityTree<'a> {
    pub(crate) app: &'a crate::PlatformApp,
    pub(crate) window_id: WindowId,
    #[cfg(feature = "accessibility")]
    pub(crate) consumer_trees: &'a Rc<RefCell<ConsumerTrees>>,
    pub(crate) _marker: std::marker::PhantomData<&'a ()>,
}

impl<'a> AccessibilityTree<'a> {
    /// Returns the window's root accessibility element ID.
    pub fn root(&self) -> Result<AccessibilityElementId> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            Ok(self.app.a11y_window(self.window_id)?.root)
        }
        #[cfg(not(feature = "accessibility"))]
        {
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Creates a detached element belonging to this window.
    pub fn create_element(&mut self, role: AccessibilityRole) -> Result<AccessibilityElementId> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            Ok(self.app.a11y_window(self.window_id)?.create(role))
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = role;
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Creates a child element attached to `parent` at `insert_pos` (`None` = append).
    pub fn create_sub_element(
        &mut self,
        parent: AccessibilityElementId,
        role: AccessibilityRole,
        insert_pos: Option<i32>,
    ) -> Result<AccessibilityElementId> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .create_sub(parent, role, insert_pos)
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (parent, role, insert_pos);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Frees an element and its subtree.
    pub fn free_element(&mut self, id: AccessibilityElementId) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app.a11y_window(self.window_id)?.free(id)
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = id;
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_role(&mut self, id: AccessibilityElementId, role: AccessibilityRole) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_role(crate::rust_accessibility::role_to_accesskit(role));
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, role);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_name(&mut self, id: AccessibilityElementId, name: &str) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            let node = w.node(id)?;
            if name.trim().is_empty() {
                node.clear_label();
            } else {
                node.set_label(name.trim());
            }
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, name);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_description(&mut self, id: AccessibilityElementId, description: &str) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            let node = w.node(id)?;
            if description.is_empty() {
                node.clear_description();
            } else {
                node.set_description(description);
            }
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, description);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Sets the element's value. An empty `value` publishes an empty value (for example a cleared
    /// text field); use [`Self::clear_value`] to remove the value entirely.
    pub fn set_value(&mut self, id: AccessibilityElementId, value: &str) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_value(value);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, value);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Removes the element's value so assistive technology reports none.
    pub fn clear_value(&mut self, id: AccessibilityElementId) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .clear_value();
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = id;
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_tooltip(&mut self, id: AccessibilityElementId, tooltip: &str) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            let node = w.node(id)?;
            if tooltip.is_empty() {
                node.clear_tooltip();
            } else {
                node.set_tooltip(tooltip);
            }
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, tooltip);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Sets element bounds in **logical window-relative coordinates**.
    /// The accessibility bridge scales logical bounds into physical window pixels exactly once.
    pub fn set_bounds(&mut self, id: AccessibilityElementId, logical_rect: Rect) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_bounds(accesskit::Rect {
                    x0: logical_rect.x as f64,
                    y0: logical_rect.y as f64,
                    x1: (logical_rect.x + logical_rect.width) as f64,
                    y1: (logical_rect.y + logical_rect.height) as f64,
                });
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, logical_rect);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Sets a 2D affine transform (`[xx, xy, yx, yy, tx, ty]`) in logical coordinates.
    pub fn set_transform(&mut self, id: AccessibilityElementId, matrix6: [f32; 6]) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_transform(accesskit::Affine::new(matrix6.map(f64::from)));
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, matrix6);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Replaces the ordered child list of `parent`.
    pub fn set_children(
        &mut self,
        parent: AccessibilityElementId,
        children: &[AccessibilityElementId],
    ) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .set_children(parent, children)
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (parent, children);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Marks the element as a polite live region. Assistive technology announces the text of
    /// the element and its descendants when it changes, without moving focus.
    pub fn set_live(&mut self, id: AccessibilityElementId, live: bool) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            let node = w.node(id)?;
            if live {
                node.set_live(accesskit::Live::Polite);
            } else {
                node.clear_live();
            }
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, live);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_flag(
        &mut self,
        id: AccessibilityElementId,
        flag: AccessibilityFlag,
        value: bool,
    ) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            let node = w.node(id)?;
            macro_rules! flag {
                ($set:ident, $clear:ident) => {
                    if value {
                        node.$set();
                    } else {
                        node.$clear();
                    }
                };
            }
            match flag {
                AccessibilityFlag::Hidden => flag!(set_hidden, clear_hidden),
                AccessibilityFlag::Multiselectable => {
                    flag!(set_multiselectable, clear_multiselectable)
                }
                AccessibilityFlag::Required => flag!(set_required, clear_required),
                AccessibilityFlag::Visited => flag!(set_visited, clear_visited),
                AccessibilityFlag::Busy => flag!(set_busy, clear_busy),
                AccessibilityFlag::Modal => flag!(set_modal, clear_modal),
                AccessibilityFlag::TouchPassthrough => {
                    flag!(set_touch_transparent, clear_touch_transparent)
                }
                AccessibilityFlag::ReadOnly => flag!(set_read_only, clear_read_only),
                AccessibilityFlag::Disabled => flag!(set_disabled, clear_disabled),
                AccessibilityFlag::ClipsChildren => {
                    flag!(set_clips_children, clear_clips_children)
                }
            }
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, flag, value);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_checked(&mut self, id: AccessibilityElementId, checked: bool) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_toggled(if checked {
                    accesskit::Toggled::True
                } else {
                    accesskit::Toggled::False
                });
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, checked);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Sets the AccessKit `selected` state, which tabs and list box options report.
    pub fn set_selected(&mut self, id: AccessibilityElementId, selected: bool) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_selected(selected);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, selected);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_expanded(&mut self, id: AccessibilityElementId, expanded: bool) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_expanded(expanded);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, expanded);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_labelled_by(
        &mut self,
        id: AccessibilityElementId,
        related: &[AccessibilityElementId],
    ) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            w.validate(id)?;
            for &id in related {
                w.validate(id)?;
            }
            w.node(id)?.set_labelled_by(
                related
                    .iter()
                    .map(|id| accesskit::NodeId(id.0))
                    .collect::<Vec<_>>(),
            );
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, related);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_described_by(
        &mut self,
        id: AccessibilityElementId,
        related: &[AccessibilityElementId],
    ) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            w.validate(id)?;
            for &id in related {
                w.validate(id)?;
            }
            w.node(id)?.set_described_by(
                related
                    .iter()
                    .map(|id| accesskit::NodeId(id.0))
                    .collect::<Vec<_>>(),
            );
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, related);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Sets the descendant of `id` that holds the active item while `id` keeps keyboard focus
    /// (WAI-ARIA `aria-activedescendant`); `None` clears it. AccessKit then reports the descendant
    /// as focused, so screen readers announce it as the user moves through it.
    pub fn set_active_descendant(
        &mut self,
        id: AccessibilityElementId,
        descendant: Option<AccessibilityElementId>,
    ) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            w.validate(id)?;
            if let Some(d) = descendant {
                w.validate(d)?;
                w.node(id)?.set_active_descendant(accesskit::NodeId(d.0));
            } else {
                w.node(id)?.clear_active_descendant();
            }
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, descendant);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_numeric_value(&mut self, id: AccessibilityElementId, value: f64) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_numeric_value(value);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, value);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_numeric_range(
        &mut self,
        id: AccessibilityElementId,
        min: f64,
        max: f64,
    ) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let mut w = self.app.a11y_window(self.window_id)?;
            let node = w.node(id)?;
            node.set_min_numeric_value(min);
            node.set_max_numeric_value(max);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, min, max);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_numeric_step(&mut self, id: AccessibilityElementId, step: f64) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .set_numeric_value_step(step);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (id, step);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn set_focus(&mut self, id: AccessibilityElementId) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app.a11y_window(self.window_id)?.focus(id)
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = id;
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn clear_actions(&mut self, id: AccessibilityElementId) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .clear_actions();
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = id;
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    pub fn add_action(
        &mut self,
        id: AccessibilityElementId,
        action: AccessibilityActionKind,
    ) -> Result<()> {
        if let AccessibilityActionKind::Unknown(raw) = action {
            return Err(PlatformError::InvalidArgument(format!(
                "cannot register unknown outbound accessibility action ({raw})"
            )));
        }
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            let action = crate::rust_accessibility::action_to_accesskit(action)?;
            self.app
                .a11y_window(self.window_id)?
                .node(id)?
                .add_action(action);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = id;
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Creates line and logical-order `TEXT_RUN` sub-elements with direction-accurate character
    /// geometry directly from a [`ShapedText`] buffer.
    pub fn create_text_edit_elements(
        &mut self,
        parent: AccessibilityElementId,
        shaped_text: &ShapedText,
        min_height: f32,
        insert_pos: Option<i32>,
        is_last_line: bool,
    ) -> Result<TextEditElements> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app.a11y_window(self.window_id)?.create_text(
                parent,
                shaped_text,
                min_height,
                insert_pos,
                is_last_line,
            )
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (parent, shaped_text, min_height, insert_pos, is_last_line);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Sets logical text selection across line elements created by [`Self::create_text_edit_elements`].
    /// Supports both forward (`anchor <= focus`) and backward (`anchor > focus`) selections.
    pub fn set_text_selection(
        &mut self,
        element: AccessibilityElementId,
        start_line: AccessibilityElementId,
        start_char: i32,
        end_line: AccessibilityElementId,
        end_char: i32,
    ) -> Result<()> {
        self.app.validate_a11y(self.window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app
                .a11y_window(self.window_id)?
                .selection(element, start_line, start_char, end_line, end_char)
        }
        #[cfg(not(feature = "accessibility"))]
        {
            let _ = (element, start_line, start_char, end_line, end_char);
            Err(PlatformError::AccessibilityUnavailable)
        }
    }

    /// Commits pending updates for this window to AT-SPI / UIA / `NSAccessibility` (when active)
    /// and, in `AccessibilityMode::Always`, independently applies them to the in-process
    /// `accesskit_consumer::Tree`.
    ///
    /// When the `accessibility` Cargo feature is disabled, this is a safe `Ok(())` no-op
    /// (still validating `window_id`).
    pub fn commit(&mut self) -> Result<()> {
        self.app.validate_a11y(self.window_id, true)?;
        #[cfg(feature = "accessibility")]
        if self.app.is_accessibility_supported()
            && self.app.accessibility_mode() == crate::AccessibilityMode::Always
            && let Some(update) = self.app.a11y_window(self.window_id)?.consumer_update()
        {
            self.consumer_trees
                .borrow_mut()
                .apply_update(self.window_id, update);
        }
        self.app.flush_native_accessibility();
        Ok(())
    }

    /// Inspects the in-process `accesskit_consumer::Tree` (populated in `AccessibilityMode::Always`).
    #[cfg(feature = "accessibility")]
    pub fn inspect_consumer_tree<R>(&self, f: impl FnOnce(&Tree) -> R) -> Result<R> {
        let trees = self.consumer_trees.borrow();
        let tree = trees.get(self.window_id).ok_or_else(|| {
            PlatformError::AccessibilityError(
                "no in-process consumer tree committed yet (requires AccessibilityMode::Always)"
                    .to_string(),
            )
        })?;
        Ok(f(tree))
    }
}
