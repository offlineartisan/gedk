//! Retained AccessKit tree state and incremental update tracking.
//!
//! Nodes and dirty sets stay on the UI thread. Native adapters receive owned updates;
//! their callbacks enqueue owned requests and wake the UI instead of borrowing this tree.
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::*;
use accesskit::{
    Action, ActionData, ActionRequest, Node, NodeId, Role, TextPosition, TextSelection, TreeId,
    TreeInfo, TreeUpdate,
};

use crate::AccessibilityElementId as Id;

#[derive(Default)]
struct UpdateState {
    full: bool,
    dirty: BTreeSet<Id>,
    detached: BTreeSet<Id>,
    focus: Option<Id>,
}
/// Same update protocol as a native AccessKit adapter, with explicit activation for tests.
#[derive(Default)]
pub(crate) struct RecordingAdapter {
    pub active: bool,
    updates: UpdateState,
}
struct Element {
    node: Node,
    parent: Option<Id>,
    attached: bool,
    line: bool,
    offsets: Vec<i32>,
}

pub(crate) struct Bridge {
    pub windows: BTreeMap<WindowId, WindowTree>,
    ids: Rc<Cell<u64>>,
}
impl Bridge {
    pub fn new() -> Self {
        Self {
            windows: BTreeMap::new(),
            ids: Rc::new(Cell::new(1)),
        }
    }
    pub fn create(&mut self, id: WindowId) {
        let ids = Rc::clone(&self.ids);
        self.windows
            .entry(id)
            .or_insert_with(|| WindowTree::new(ids));
    }
}

pub(crate) struct WindowTree {
    pub root: Id,
    nodes: BTreeMap<Id, Element>,
    ids: Rc<Cell<u64>>,
    focus: Id,
    scale: f32,
    consumer: UpdateState,
    pub adapter: RecordingAdapter,
    native: UpdateState,
    pub native_active: bool,
    pub actions: Vec<PlatformEvent>,
}
impl WindowTree {
    fn new(ids: Rc<Cell<u64>>) -> Self {
        let root = Id(ids.get());
        ids.set(root.0 + 1);
        let mut node = Node::new(Role::Window);
        node.set_label("Window");
        Self {
            root,
            focus: root,
            ids,
            scale: 1.,
            nodes: BTreeMap::from([(
                root,
                Element {
                    node,
                    parent: None,
                    attached: true,
                    line: false,
                    offsets: Vec::new(),
                },
            )]),
            consumer: UpdateState {
                full: true,
                ..Default::default()
            },
            adapter: RecordingAdapter {
                active: false,
                updates: UpdateState {
                    full: true,
                    ..Default::default()
                },
            },
            native: UpdateState {
                full: true,
                ..Default::default()
            },
            native_active: false,
            actions: Vec::new(),
        }
    }
    pub fn validate(&self, id: Id) -> Result<()> {
        if self.nodes.contains_key(&id) {
            Ok(())
        } else {
            Err(PlatformError::InvalidAccessibilityElement(id))
        }
    }
    pub fn node(&mut self, id: Id) -> Result<&mut Node> {
        self.validate(id)?;
        self.dirty(id);
        Ok(&mut self.nodes.get_mut(&id).unwrap().node)
    }
    fn dirty(&mut self, id: Id) {
        let attached = self.nodes[&id].attached;
        for state in [
            &mut self.consumer,
            &mut self.adapter.updates,
            &mut self.native,
        ] {
            if attached {
                state.detached.remove(&id);
                state.dirty.insert(id);
            } else {
                state.dirty.remove(&id);
                state.detached.insert(id);
            }
        }
    }
    fn attach_subtree(&mut self, id: Id, attached: bool) {
        let children = self.nodes[&id].node.children().to_vec();
        self.nodes.get_mut(&id).unwrap().attached = attached;
        self.dirty(id);
        for child in children {
            self.attach_subtree(Id(child.0), attached);
        }
    }
    pub fn set_scale(&mut self, scale: f32) {
        if (self.scale - scale).abs() > 1e-4 {
            self.scale = scale;
            for id in self.nodes.keys().copied().collect::<Vec<_>>() {
                self.dirty(id);
            }
        }
    }
    pub fn create(&mut self, role: AccessibilityRole) -> Id {
        let id = Id(self.ids.get());
        self.ids.set(id.0 + 1);
        self.nodes.insert(
            id,
            Element {
                node: Node::new(role_to_accesskit(role)),
                parent: None,
                attached: false,
                line: false,
                offsets: Vec::new(),
            },
        );
        self.dirty(id);
        id
    }
    pub fn create_sub(
        &mut self,
        parent: Id,
        role: AccessibilityRole,
        position: Option<i32>,
    ) -> Result<Id> {
        self.validate(parent)?;
        let id = self.create(role);
        let mut children: Vec<_> = self.nodes[&parent]
            .node
            .children()
            .iter()
            .map(|id| Id(id.0))
            .collect();
        let pos = position
            .filter(|p| *p >= 0)
            .map_or(children.len(), |p| (p as usize).min(children.len()));
        children.insert(pos, id);
        self.set_children(parent, &children)?;
        Ok(id)
    }
    pub fn set_children(&mut self, parent: Id, children: &[Id]) -> Result<()> {
        self.validate(parent)?;
        for &id in children {
            self.validate(id)?;
        }
        // Reject cycles before changing any relationships.
        for &child in children {
            let mut cursor = Some(parent);
            while let Some(id) = cursor {
                if id == child {
                    return Err(PlatformError::InvalidArgument(
                        "accessibility child cycle".into(),
                    ));
                }
                cursor = self.nodes[&id].parent;
            }
        }
        let old = self.nodes[&parent].node.children().to_vec();
        for child in old {
            let child = Id(child.0);
            if !children.contains(&child) {
                self.nodes.get_mut(&child).unwrap().parent = None;
                self.attach_subtree(child, false);
            }
        }
        let attached = self.nodes[&parent].attached;
        for &child in children {
            let old_parent = self.nodes[&child].parent;
            if old_parent != Some(parent) {
                if let Some(old_parent) = old_parent {
                    let siblings = self.nodes[&old_parent]
                        .node
                        .children()
                        .iter()
                        .copied()
                        .filter(|id| id.0 != child.0)
                        .collect::<Vec<_>>();
                    self.node(old_parent)?.set_children(siblings);
                }
                self.nodes.get_mut(&child).unwrap().parent = Some(parent);
                self.attach_subtree(child, attached);
            }
        }
        self.node(parent)?
            .set_children(children.iter().map(|id| NodeId(id.0)).collect::<Vec<_>>());
        Ok(())
    }
    pub fn free(&mut self, id: Id) -> Result<()> {
        self.validate(id)?;
        if let Some(parent) = self.nodes[&id].parent {
            let children: Vec<_> = self.nodes[&parent]
                .node
                .children()
                .iter()
                .map(|n| Id(n.0))
                .filter(|n| *n != id)
                .collect();
            self.set_children(parent, &children)?;
        }
        self.free_subtree(id);
        let cleared: Vec<Id> = self
            .nodes
            .iter()
            .filter_map(|(&node_id, element)| {
                let sel = element.node.text_selection()?;
                let anchor_gone = !self.nodes.contains_key(&Id(sel.anchor.node.0));
                let focus_gone = !self.nodes.contains_key(&Id(sel.focus.node.0));
                (anchor_gone || focus_gone).then_some(node_id)
            })
            .collect();
        for node_id in cleared {
            if let Some(element) = self.nodes.get_mut(&node_id) {
                element.node.clear_text_selection();
            }
            self.dirty(node_id);
        }
        Ok(())
    }
    fn free_subtree(&mut self, id: Id) {
        if let Some(element) = self.nodes.remove(&id) {
            for child in element.node.children() {
                self.free_subtree(Id(child.0));
            }
            self.consumer.dirty.remove(&id);
            self.adapter.updates.dirty.remove(&id);
            self.native.dirty.remove(&id);
            self.consumer.detached.remove(&id);
            self.adapter.updates.detached.remove(&id);
            self.native.detached.remove(&id);
            if self.focus == id {
                self.focus = self.root;
            }
        }
    }
    pub fn focus(&mut self, id: Id) -> Result<()> {
        self.validate(id)?;
        self.focus = id;
        self.dirty(id);
        Ok(())
    }
    pub fn activate(&mut self, active: bool) {
        self.adapter.active = active;
        if active {
            self.adapter.updates.full = true;
        }
    }
    fn build_update(
        nodes: &BTreeMap<Id, Element>,
        root: Id,
        focus: Id,
        scale: f32,
        state: &mut UpdateState,
    ) -> Option<TreeUpdate> {
        let focus = if nodes.get(&focus).is_some_and(|e| e.attached) {
            focus
        } else {
            root
        };
        if !state.full && state.dirty.is_empty() && state.focus == Some(focus) {
            return None;
        }
        let full = state.full;
        state.full = false;
        let ids = if full {
            fn walk(nodes: &BTreeMap<Id, Element>, id: Id, out: &mut Vec<Id>) {
                if let Some(element) = nodes.get(&id) {
                    out.push(id);
                    for child in element.node.children() {
                        walk(nodes, Id(child.0), out);
                    }
                }
            }
            let mut ids = Vec::new();
            walk(nodes, root, &mut ids);
            state.dirty.clear();
            ids
        } else {
            std::mem::take(&mut state.dirty).into_iter().collect()
        };
        state.focus = Some(focus);
        Some(TreeUpdate {
            nodes: ids
                .into_iter()
                .filter_map(|id| {
                    nodes
                        .get(&id)
                        .filter(|e| e.attached)
                        .map(|e| (NodeId(id.0), Self::scaled_node(&e.node, nodes, scale)))
                })
                .collect(),
            tree: full.then(|| TreeInfo::new(NodeId(root.0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(focus.0),
        })
    }
    fn scaled_node(node: &Node, nodes: &BTreeMap<Id, Element>, factor: f32) -> Node {
        let mut node = node.clone();
        let scale = factor as f64;
        if let Some(r) = node.bounds() {
            node.set_bounds(accesskit::Rect {
                x0: r.x0 * scale,
                y0: r.y0 * scale,
                x1: r.x1 * scale,
                y1: r.y1 * scale,
            });
        }
        if let Some(t) = node.transform() {
            let mut a = t.as_coeffs();
            a[4] *= scale;
            a[5] *= scale;
            node.set_transform(accesskit::Affine::new(a));
        }
        let positions: Vec<_> = node
            .character_positions()
            .unwrap_or_default()
            .iter()
            .map(|v| v * factor)
            .collect();
        if !positions.is_empty() {
            node.set_character_positions(positions);
        }
        let widths: Vec<_> = node
            .character_widths()
            .unwrap_or_default()
            .iter()
            .map(|v| v * factor)
            .collect();
        if !widths.is_empty() {
            node.set_character_widths(widths);
        }
        let valid = |id: &&NodeId| nodes.contains_key(&Id(id.0));
        node.set_labelled_by(
            node.labelled_by()
                .iter()
                .filter(valid)
                .copied()
                .collect::<Vec<_>>(),
        );
        node.set_described_by(
            node.described_by()
                .iter()
                .filter(valid)
                .copied()
                .collect::<Vec<_>>(),
        );
        if node
            .active_descendant()
            .is_some_and(|id| !nodes.contains_key(&Id(id.0)))
        {
            node.clear_active_descendant();
        }
        node
    }
    pub fn native_activate(&mut self, full: bool) {
        self.native_active = true;
        self.native.full |= full;
    }
    pub fn native_deactivate(&mut self) {
        self.native_active = false;
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub fn native_initial_update(&mut self) -> TreeUpdate {
        self.native_activate(true);
        self.native_update()
            .expect("activation publishes a full tree")
    }
    pub fn native_update(&mut self) -> Option<TreeUpdate> {
        if !self.native_active {
            return None;
        }
        Self::build_update(
            &self.nodes,
            self.root,
            self.focus,
            self.scale,
            &mut self.native,
        )
    }
    pub fn consumer_update(&mut self) -> Option<TreeUpdate> {
        Self::build_update(
            &self.nodes,
            self.root,
            self.focus,
            self.scale,
            &mut self.consumer,
        )
    }
    pub fn adapter_update(&mut self) -> Option<TreeUpdate> {
        if !self.adapter.active {
            return None;
        }
        Self::build_update(
            &self.nodes,
            self.root,
            self.focus,
            self.scale,
            &mut self.adapter.updates,
        )
    }
    pub fn selection(
        &mut self,
        target: Id,
        start: Id,
        start_char: i32,
        end: Id,
        end_char: i32,
    ) -> Result<()> {
        self.validate(target)?;
        let anchor = self.resolve_line(target, start, start_char)?;
        let focus = self.resolve_line(target, end, end_char)?;
        self.node(target)?
            .set_text_selection(TextSelection { anchor, focus });
        Ok(())
    }
    fn resolve_line(&self, target: Id, line: Id, offset: i32) -> Result<TextPosition> {
        self.validate(line)?;
        let e = &self.nodes[&line];
        if e.line
            && e.parent == Some(target)
            && self.nodes[&target]
                .node
                .children()
                .contains(&NodeId(line.0))
        {
            let mut fallback = None;
            for child in e.node.children() {
                let e = &self.nodes[&Id(child.0)];
                if let (Some(&first), Some(&last)) = (e.offsets.first(), e.offsets.last()) {
                    let index = e
                        .offsets
                        .partition_point(|p| *p <= offset)
                        .saturating_sub(1);
                    let position = TextPosition {
                        node: *child,
                        character_index: index,
                    };
                    if offset >= first && offset <= last {
                        return Ok(position);
                    }
                    fallback = Some(TextPosition {
                        node: *child,
                        character_index: if offset < first {
                            0
                        } else {
                            e.offsets.len() - 1
                        },
                    });
                }
            }
            if let Some(position) = fallback {
                return Ok(position);
            }
        }
        Err(PlatformError::InvalidAccessibilityElement(line))
    }
    fn logical_position(&self, position: TextPosition) -> (Id, i32) {
        let id = Id(position.node.0);
        if let Some(e) = self.nodes.get(&id)
            && let Some(offset) = e.offsets.get(
                position
                    .character_index
                    .min(e.offsets.len().saturating_sub(1)),
            )
        {
            return (e.parent.unwrap_or(id), *offset);
        }
        (id, position.character_index as i32)
    }
    pub fn inject(&mut self, window_id: WindowId, request: ActionRequest, closed: bool) {
        if closed {
            return;
        }
        let data = request.data.map(|data| match data {
            ActionData::CustomAction(id) => AccessibilityActionData::CustomAction(id),
            ActionData::Value(v) => AccessibilityActionData::Value(v.into()),
            ActionData::NumericValue(v) => AccessibilityActionData::NumericValue(v),
            ActionData::ScrollUnit(v) => AccessibilityActionData::ScrollUnit(v as i32),
            ActionData::ScrollHint(v) => AccessibilityActionData::ScrollHint(v as i32),
            ActionData::ScrollToPoint(p) => {
                AccessibilityActionData::ScrollToPoint { x: p.x, y: p.y }
            }
            ActionData::SetScrollOffset(p) => {
                AccessibilityActionData::SetScrollOffset { x: p.x, y: p.y }
            }
            ActionData::SetTextSelection(s) => {
                let (anchor_line, anchor_offset) = self.logical_position(s.anchor);
                let (focus_line, focus_offset) = self.logical_position(s.focus);
                AccessibilityActionData::SetTextSelection {
                    anchor_line,
                    anchor_offset,
                    focus_line,
                    focus_offset,
                }
            }
        });
        self.actions.push(PlatformEvent::AccessibilityAction {
            window_id,
            target: Id(request.target_node.0),
            action: action_from_accesskit(request.action),
            data,
        });
    }
}

pub(crate) fn role_to_accesskit(role: AccessibilityRole) -> Role {
    match role {
        AccessibilityRole::Unknown => Role::Unknown,
        AccessibilityRole::DefaultButton => Role::DefaultButton,
        AccessibilityRole::Audio => Role::Audio,
        AccessibilityRole::Video => Role::Video,
        AccessibilityRole::StaticText => Role::Label,
        AccessibilityRole::Container => Role::GenericContainer,
        AccessibilityRole::Panel => Role::Pane,
        AccessibilityRole::Button => Role::Button,
        AccessibilityRole::Link => Role::Link,
        AccessibilityRole::CheckBox => Role::CheckBox,
        AccessibilityRole::RadioButton => Role::RadioButton,
        AccessibilityRole::CheckButton => Role::Switch,
        AccessibilityRole::ScrollBar => Role::ScrollBar,
        AccessibilityRole::ScrollView => Role::ScrollView,
        AccessibilityRole::Splitter => Role::Splitter,
        AccessibilityRole::Slider => Role::Slider,
        AccessibilityRole::SpinButton => Role::SpinButton,
        AccessibilityRole::ProgressIndicator => Role::ProgressIndicator,
        AccessibilityRole::TextField => Role::TextInput,
        AccessibilityRole::MultilineTextField => Role::MultilineTextInput,
        AccessibilityRole::ColorPicker => Role::ColorWell,
        AccessibilityRole::Table => Role::Table,
        AccessibilityRole::Cell => Role::Cell,
        AccessibilityRole::Row => Role::Row,
        AccessibilityRole::RowGroup => Role::RowGroup,
        AccessibilityRole::RowHeader => Role::RowHeader,
        AccessibilityRole::ColumnHeader => Role::ColumnHeader,
        AccessibilityRole::Tree => Role::Tree,
        AccessibilityRole::TreeItem => Role::TreeItem,
        AccessibilityRole::List => Role::List,
        AccessibilityRole::ListItem => Role::ListItem,
        AccessibilityRole::ListBox => Role::ListBox,
        AccessibilityRole::ListBoxOption => Role::ListBoxOption,
        AccessibilityRole::TabBar => Role::TabList,
        AccessibilityRole::Tab => Role::Tab,
        AccessibilityRole::TabPanel => Role::TabPanel,
        AccessibilityRole::MenuBar => Role::MenuBar,
        AccessibilityRole::Menu => Role::Menu,
        AccessibilityRole::MenuItem => Role::MenuItem,
        AccessibilityRole::MenuItemCheckBox => Role::MenuItemCheckBox,
        AccessibilityRole::MenuItemRadio => Role::MenuItemRadio,
        AccessibilityRole::Image => Role::Image,
        AccessibilityRole::Window => Role::Window,
        AccessibilityRole::TitleBar => Role::TitleBar,
        AccessibilityRole::Dialog => Role::Dialog,
        AccessibilityRole::Tooltip => Role::Tooltip,
        AccessibilityRole::Region => Role::Region,
        AccessibilityRole::TextRun => Role::TextRun,
        AccessibilityRole::RadioGroup => Role::RadioGroup,
        AccessibilityRole::ComboBox => Role::ComboBox,
    }
}
pub(crate) fn action_to_accesskit(action: AccessibilityActionKind) -> Result<Action> {
    Ok(match action {
        AccessibilityActionKind::Click => Action::Click,
        AccessibilityActionKind::Focus => Action::Focus,
        AccessibilityActionKind::Blur => Action::Blur,
        AccessibilityActionKind::Collapse => Action::Collapse,
        AccessibilityActionKind::Expand => Action::Expand,
        AccessibilityActionKind::Decrement => Action::Decrement,
        AccessibilityActionKind::Increment => Action::Increment,
        AccessibilityActionKind::HideTooltip => Action::HideTooltip,
        AccessibilityActionKind::ShowTooltip => Action::ShowTooltip,
        AccessibilityActionKind::SetTextSelection => Action::SetTextSelection,
        AccessibilityActionKind::ReplaceSelectedText => Action::ReplaceSelectedText,
        AccessibilityActionKind::ScrollUp => Action::ScrollUp,
        AccessibilityActionKind::ScrollDown => Action::ScrollDown,
        AccessibilityActionKind::ScrollLeft => Action::ScrollLeft,
        AccessibilityActionKind::ScrollRight => Action::ScrollRight,
        AccessibilityActionKind::ScrollIntoView => Action::ScrollIntoView,
        AccessibilityActionKind::ScrollToPoint => Action::ScrollToPoint,
        AccessibilityActionKind::SetScrollOffset => Action::SetScrollOffset,
        AccessibilityActionKind::SetValue => Action::SetValue,
        AccessibilityActionKind::ShowContextMenu => Action::ShowContextMenu,
        AccessibilityActionKind::Custom => Action::CustomAction,
        AccessibilityActionKind::Unknown(_) => {
            return Err(PlatformError::InvalidArgument(
                "unknown accessibility action".into(),
            ));
        }
    })
}
fn action_from_accesskit(action: Action) -> AccessibilityActionKind {
    match action {
        Action::Click => AccessibilityActionKind::Click,
        Action::Focus => AccessibilityActionKind::Focus,
        Action::Blur => AccessibilityActionKind::Blur,
        Action::Collapse => AccessibilityActionKind::Collapse,
        Action::Expand => AccessibilityActionKind::Expand,
        Action::Decrement => AccessibilityActionKind::Decrement,
        Action::Increment => AccessibilityActionKind::Increment,
        Action::HideTooltip => AccessibilityActionKind::HideTooltip,
        Action::ShowTooltip => AccessibilityActionKind::ShowTooltip,
        Action::SetTextSelection => AccessibilityActionKind::SetTextSelection,
        Action::ReplaceSelectedText => AccessibilityActionKind::ReplaceSelectedText,
        Action::ScrollUp => AccessibilityActionKind::ScrollUp,
        Action::ScrollDown => AccessibilityActionKind::ScrollDown,
        Action::ScrollLeft => AccessibilityActionKind::ScrollLeft,
        Action::ScrollRight => AccessibilityActionKind::ScrollRight,
        Action::ScrollIntoView => AccessibilityActionKind::ScrollIntoView,
        Action::ScrollToPoint => AccessibilityActionKind::ScrollToPoint,
        Action::SetScrollOffset => AccessibilityActionKind::SetScrollOffset,
        Action::SetValue => AccessibilityActionKind::SetValue,
        Action::ShowContextMenu => AccessibilityActionKind::ShowContextMenu,
        Action::CustomAction => AccessibilityActionKind::Custom,
        other => AccessibilityActionKind::Unknown(other as i32),
    }
}

impl WindowTree {
    pub fn create_text(
        &mut self,
        parent: Id,
        shaped: &ShapedText,
        min_height: f32,
        position: Option<i32>,
        last: bool,
    ) -> Result<TextEditElements> {
        self.validate(parent)?;
        // All layout reads go through the text seam; no accessibility RID handoff.
        let layout = shaped.text_runs()?;
        let glyphs = shaped.glyphs()?;
        let (width, height) = shaped.size()?;
        let height = height.max(min_height);
        let line = self.create_sub(parent, AccessibilityRole::Container, position)?;
        self.nodes.get_mut(&line).unwrap().line = true;
        self.node(line)?
            .set_bounds(accesskit::Rect::new(0., 0., width as f64, height as f64));
        let mut text_nodes = Vec::new();
        let mut run_x = 0.;
        let mut newline = false;
        for run in layout.runs {
            let chars: Vec<_> = run.text.chars().collect();
            if chars.is_empty() {
                continue;
            }
            newline |= chars.last() == Some(&'\n');
            let mut clusters = Vec::new();
            let mut previous = 0;
            for end in run.breaks {
                if end > previous && end as usize <= chars.len() {
                    clusters.push((run.start + previous, run.start + end));
                    previous = end;
                }
            }
            if previous < chars.len() as i32 {
                clusters.push((run.start + previous, run.end));
            }
            let mut slices = Vec::new();
            let mut begin = 0;
            while begin < clusters.len() {
                let hard_end = (begin + 253).min(clusters.len());
                let mut end = hard_end;
                if hard_end < clusters.len() {
                    let limit = clusters[hard_end - 1].1;
                    for word in layout.words.as_chunks::<2>().0 {
                        if word[0] > clusters[begin].0
                            && word[0] <= limit
                            && let Some(ci) = (begin + 1..hard_end)
                                .rev()
                                .find(|ci| clusters[*ci].0 == word[0])
                        {
                            end = ci;
                        }
                    }
                }
                slices.push((begin, end));
                begin = end;
            }
            if run.rtl {
                slices.reverse();
            }
            for (begin, end) in slices {
                let clusters = &clusters[begin..end];
                let start_cp = clusters[0].0;
                let end_cp = clusters.last().unwrap().1;
                let text: String = chars
                    [(start_cp - run.start) as usize..(end_cp - run.start) as usize]
                    .iter()
                    .collect();
                let count = clusters.len();
                let mut lengths = Vec::new();
                let mut offsets = Vec::new();
                for &(start, end) in clusters {
                    offsets.push(start);
                    lengths.push(
                        chars[(start - run.start) as usize..(end - run.start) as usize]
                            .iter()
                            .map(|c| c.len_utf8())
                            .sum::<usize>()
                            .clamp(1, 255) as u8,
                    );
                }
                offsets.push(end_cp);
                let mut words = Vec::new();
                for word in layout.words.as_chunks::<2>().0 {
                    if let Some(i) = clusters
                        .iter()
                        .position(|&(s, e)| word[0] >= s && word[0] < e)
                        && words.last() != Some(&(i as u8))
                    {
                        words.push(i as u8);
                    }
                }
                let mut left = vec![0f32; count];
                let mut right = vec![0f32; count];
                let mut assigned = vec![false; count];
                let mut size = 0.;
                let mut j = run.glyph_start.max(0) as usize;
                while j < glyphs.len() && j as i32 <= run.glyph_end {
                    let glyph = glyphs[j];
                    let step = (glyph.count as usize).max(1);
                    if glyph.end > start_cp && glyph.start < end_cp {
                        let advance = glyphs[j..(j + step).min(glyphs.len())]
                            .iter()
                            .map(|g| g.advance)
                            .sum::<f32>()
                            * glyph.repeat.max(1) as f32;
                        let covered: Vec<_> = clusters
                            .iter()
                            .enumerate()
                            .filter(|(_, (s, e))| *e > glyph.start && *s < glyph.end)
                            .map(|(i, _)| i)
                            .collect();
                        let part = advance / covered.len().max(1) as f32;
                        for (index, &m) in covered.iter().enumerate() {
                            let x = if run.rtl {
                                size + advance - (index + 1) as f32 * part
                            } else {
                                size + index as f32 * part
                            };
                            if assigned[m] {
                                left[m] = left[m].min(x);
                                right[m] = right[m].max(x + part);
                            } else {
                                left[m] = x;
                                right[m] = x + part;
                                assigned[m] = true;
                            }
                        }
                        size += advance;
                    }
                    j += step;
                }
                let m = count - 1;
                if clusters[m].1 - clusters[m].0 == 1
                    && chars[(clusters[m].0 - run.start) as usize] == '\n'
                    && (!assigned[m] || right[m] - left[m] <= 0.)
                {
                    if run.rtl {
                        for k in 0..m {
                            left[k] += 1.;
                            right[k] += 1.;
                        }
                        left[m] = 0.;
                        right[m] = 1.;
                    } else {
                        left[m] = size;
                        right[m] = size + 1.;
                    }
                    size += 1.;
                }
                let mut node = Node::new(Role::TextRun);
                node.set_value(text);
                node.set_character_lengths(lengths);
                node.set_character_positions(
                    (0..count)
                        .map(|i| {
                            if run.rtl {
                                (size - right[i]).max(0.)
                            } else {
                                left[i].max(0.)
                            }
                        })
                        .collect::<Vec<_>>(),
                );
                node.set_character_widths(
                    (0..count)
                        .map(|i| (right[i] - left[i]).max(0.))
                        .collect::<Vec<_>>(),
                );
                if !words.is_empty() {
                    node.set_word_starts(words);
                }
                node.set_text_direction(if run.rtl {
                    accesskit::TextDirection::RightToLeft
                } else {
                    accesskit::TextDirection::LeftToRight
                });
                if !run.family.is_empty() {
                    node.set_font_family(run.family.clone());
                }
                if !run.language.is_empty() {
                    node.set_language(run.language.clone());
                }
                if run.font_size > 0. {
                    node.set_font_size(run.font_size);
                }
                node.set_font_weight(run.font_weight);
                if run.italic {
                    node.set_italic();
                }
                node.set_bounds(accesskit::Rect::new(
                    run_x as f64,
                    0.,
                    (run_x + size) as f64,
                    height as f64,
                ));
                node.add_action(Action::ScrollIntoView);
                text_nodes.push((start_cp, node, offsets));
                run_x += size;
            }
        }
        let hard_break = !last && !newline && !layout.sliced;
        if hard_break || text_nodes.is_empty() {
            let mut node = Node::new(Role::TextRun);
            node.set_value(if hard_break { "\n" } else { "" });
            node.set_text_direction(accesskit::TextDirection::LeftToRight);
            let mut offsets = vec![layout.range_end];
            if hard_break {
                node.set_character_lengths(vec![1]);
                node.set_character_positions(vec![0.]);
                node.set_character_widths(vec![1.]);
                offsets.push(layout.range_end + 1);
            }
            node.set_font_weight(400.);
            node.set_bounds(accesskit::Rect::new(
                run_x as f64,
                0.,
                (run_x + 1.) as f64,
                height as f64,
            ));
            text_nodes.push((layout.range_end, node, offsets));
        }
        text_nodes.sort_by_key(|(start, _, _)| *start);
        let mut ids = Vec::new();
        for (_, node, offsets) in text_nodes {
            let id = self.create(AccessibilityRole::TextRun);
            let element = self.nodes.get_mut(&id).unwrap();
            element.node = node;
            element.offsets = offsets;
            ids.push(id);
        }
        self.set_children(line, &ids)?;
        for (i, &id) in ids.iter().enumerate() {
            if i > 0 {
                self.node(id)?.set_previous_on_line(NodeId(ids[i - 1].0));
            }
            if i + 1 < ids.len() {
                self.node(id)?.set_next_on_line(NodeId(ids[i + 1].0));
            }
        }
        Ok(TextEditElements {
            line_id: line,
            run_ids: ids,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detached_subtrees_survive_commits_and_reattachment() {
        let mut tree = WindowTree::new(Rc::new(Cell::new(1)));
        let mut consumer = accesskit_consumer::Tree::new(tree.consumer_update().unwrap(), true);
        let parent = tree.create(AccessibilityRole::Container);
        let child = tree
            .create_sub(parent, AccessibilityRole::Button, None)
            .unwrap();
        tree.node(child).unwrap().set_label("detached");
        assert!(tree.consumer_update().is_none());
        assert!(tree.consumer_update().is_none());
        tree.set_children(tree.root, &[parent]).unwrap();
        let update = tree.consumer_update().unwrap();
        assert!(update.nodes.iter().any(|(id, _)| id.0 == child.0));
        consumer.update_and_process_changes(update, &mut crate::accessibility::NoopChangeHandler);
        assert_eq!(
            consumer
                .state()
                .node_by_tree_local_id(NodeId(child.0), TreeId::ROOT)
                .unwrap()
                .label()
                .as_deref(),
            Some("detached")
        );
        tree.set_children(tree.root, &[]).unwrap();
        consumer.update_and_process_changes(
            tree.consumer_update().unwrap(),
            &mut crate::accessibility::NoopChangeHandler,
        );
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(NodeId(child.0), TreeId::ROOT)
                .is_none()
        );
        tree.node(child).unwrap().set_label("reattached");
        assert!(tree.consumer_update().is_none());
        tree.set_children(tree.root, &[parent]).unwrap();
        consumer.update_and_process_changes(
            tree.consumer_update().unwrap(),
            &mut crate::accessibility::NoopChangeHandler,
        );
        assert_eq!(
            consumer
                .state()
                .node_by_tree_local_id(NodeId(child.0), TreeId::ROOT)
                .unwrap()
                .label()
                .as_deref(),
            Some("reattached")
        );
        assert!(tree.consumer_update().is_none());
    }
    #[test]
    fn detached_edits_do_not_consume_recording_or_native_activation_updates() {
        let mut tree = WindowTree::new(Rc::new(Cell::new(1)));
        tree.activate(true);
        tree.adapter_update().unwrap();
        let detached = tree.create(AccessibilityRole::Button);
        assert!(tree.adapter_update().is_none());
        assert!(tree.native_update().is_none());
        tree.set_children(tree.root, &[detached]).unwrap();
        let update = tree.adapter_update().unwrap();
        assert!(update.nodes.iter().any(|(id, _)| id.0 == detached.0));
        tree.native_activate(true);
        assert!(tree.native_update().unwrap().tree.is_some());
        assert!(tree.native_update().is_none());
    }
}
