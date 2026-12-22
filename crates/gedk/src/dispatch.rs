//! Capture & bubble event dispatch tree, input events, drag/drop payloads, and typed action listeners.

use std::any::{Any, TypeId};
use std::path::PathBuf;
use std::rc::Rc;

use gedk_platform::{KeyLocation, Modifiers};

use crate::action::Action;
use crate::app::App;
use crate::focus::FocusId;
use crate::geometry::{Bounds, Pixels, Point};
use crate::hitbox::HitboxId;
use crate::keymap::{KeyContext, Keystroke};
use crate::window::Window;

/// Event propagation phase (Capture: root -> target; Bubble: target -> root).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum DispatchPhase {
    Capture,
    Bubble,
}

/// Index into a frame's [`DispatchTree`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct DispatchNodeId(pub usize);

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    NavigateBack,
    NavigateForward,
    Other(u32),
}

impl MouseButton {
    pub fn from_platform(button: u32) -> Self {
        match button {
            gedk_platform::POINTER_BUTTON_LEFT => Self::Left,
            gedk_platform::POINTER_BUTTON_RIGHT => Self::Right,
            gedk_platform::POINTER_BUTTON_MIDDLE => Self::Middle,
            gedk_platform::POINTER_BUTTON_XBUTTON1 => Self::NavigateBack,
            gedk_platform::POINTER_BUTTON_XBUTTON2 => Self::NavigateForward,
            other => Self::Other(other),
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct MouseDownEvent {
    pub button: MouseButton,
    pub position: Point<Pixels>,
    pub modifiers: Modifiers,
    pub click_count: u32,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct MouseUpEvent {
    pub button: MouseButton,
    pub position: Point<Pixels>,
    pub modifiers: Modifiers,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct MouseMoveEvent {
    pub position: Point<Pixels>,
    /// Relative pointer movement delta since the previous motion event (in logical pixels).
    /// Populated on all backends and remains active when [`gedk_platform::MouseMode::Captured`] is set.
    pub delta: Point<Pixels>,
    pub pressed_button: Option<MouseButton>,
    pub modifiers: Modifiers,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ClickEvent {
    pub position: Point<Pixels>,
    pub modifiers: Modifiers,
    pub click_count: u32,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum ScrollDelta {
    /// Discrete mouse wheel lines.
    Lines(Point<f32>),
    /// Smooth pixel-precision trackpad pan.
    Pixels(Point<Pixels>),
}

impl ScrollDelta {
    pub fn pixel_delta(self, line_height: Pixels) -> Point<Pixels> {
        match self {
            Self::Lines(l) => Point::new(Pixels(l.x * line_height.0), Pixels(l.y * line_height.0)),
            Self::Pixels(p) => p,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ScrollWheelEvent {
    pub position: Point<Pixels>,
    pub delta: ScrollDelta,
    pub modifiers: Modifiers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyDownEvent {
    pub keystroke: Keystroke,
    pub location: KeyLocation,
    pub is_held: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyUpEvent {
    pub keystroke: Keystroke,
    pub location: KeyLocation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DropFilesEvent {
    pub paths: Vec<PathBuf>,
    pub position: Point<Pixels>,
}

/// Phase of a touch input event.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum TouchPhase {
    Began,
    Moved,
    Ended,
    Canceled,
}

/// Touch contact event delivered from `PlatformEvent::Touch` and `PlatformEvent::TouchDrag`.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct TouchEvent {
    pub id: i32,
    pub phase: TouchPhase,
    pub position: Point<Pixels>,
    pub delta: Point<Pixels>,
    pub double_tap: bool,
}

/// Pinch-to-zoom / magnify gesture event delivered from `PlatformEvent::MagnifyGesture`.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct MagnifyGestureEvent {
    pub position: Point<Pixels>,
    pub factor: f32,
    pub modifiers: Modifiers,
}

/// Committed text input delivered to the focused element (from `TextInput` or `ImeCommit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputEvent {
    pub text: String,
    pub from_ime: bool,
}

/// Active IME composition (preedit) update delivered to the focused element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImePreeditEvent {
    pub text: String,
    /// Start of the composition cursor or selected clause, as a character index into `text`.
    /// Text inputs draw the caret here.
    pub cursor_start: i32,
    /// End of the composition cursor or selected clause, as a character index into `text`.
    pub cursor_end: i32,
}

/// Active in-app drag session created by an element's `on_drag` callback.
pub struct ActiveDrag {
    pub payload_type: TypeId,
    pub payload: Rc<dyn Any>,
    pub start_position: Point<Pixels>,
    pub current_position: Point<Pixels>,
    pub moved: bool,
}

pub type MouseDownListener = Rc<dyn Fn(&MouseDownEvent, DispatchPhase, &mut Window, &mut App)>;
pub type MouseUpListener = Rc<dyn Fn(&MouseUpEvent, DispatchPhase, &mut Window, &mut App)>;
pub type MouseMoveListener = Rc<dyn Fn(&MouseMoveEvent, DispatchPhase, &mut Window, &mut App)>;
pub type ClickListener = Rc<dyn Fn(&ClickEvent, DispatchPhase, &mut Window, &mut App)>;
pub type HoverListener = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub type ScrollListener = Rc<dyn Fn(&ScrollWheelEvent, DispatchPhase, &mut Window, &mut App)>;
pub type KeyDownListener = Rc<dyn Fn(&KeyDownEvent, DispatchPhase, &mut Window, &mut App)>;
pub type KeyUpListener = Rc<dyn Fn(&KeyUpEvent, DispatchPhase, &mut Window, &mut App)>;
pub type DragStartListener =
    Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App) -> (TypeId, Rc<dyn Any>)>;
pub type DropListener = Rc<dyn Fn(&dyn Any, DispatchPhase, &mut Window, &mut App)>;
pub type DropFilesListener = Rc<dyn Fn(&DropFilesEvent, DispatchPhase, &mut Window, &mut App)>;
pub type TouchListener = Rc<dyn Fn(&TouchEvent, DispatchPhase, &mut Window, &mut App)>;
pub type MagnifyListener = Rc<dyn Fn(&MagnifyGestureEvent, DispatchPhase, &mut Window, &mut App)>;
pub type TextInputListener = Rc<dyn Fn(&TextInputEvent, DispatchPhase, &mut Window, &mut App)>;
pub type ImePreeditListener = Rc<dyn Fn(&ImePreeditEvent, DispatchPhase, &mut Window, &mut App)>;
pub type FocusChangeListener = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub type ActionListenerFn = Rc<dyn Fn(&dyn Action, DispatchPhase, &mut Window, &mut App)>;

pub struct ActionListenerEntry {
    pub action_type: TypeId,
    pub handler: ActionListenerFn,
}

pub struct DropListenerEntry {
    pub payload_type: TypeId,
    pub handler: DropListener,
}

/// Scrollable viewport metadata recorded during prepaint so focus changes can reveal focused
/// descendants inside any scrolling ancestor (`Div` with `overflow_*_scroll`, `UniformList`).
#[derive(Clone, Debug)]
pub(crate) struct ScrollContainerInfo {
    pub scroll_key: u64,
    pub scroll_x: bool,
    pub scroll_y: bool,
    /// Scroll offset in effect when this frame's `DispatchNode::bounds` were computed.
    pub rendered_offset: Point<Pixels>,
    pub max_offset: Point<Pixels>,
    pub scroll_handle: Option<crate::scroll::ScrollHandle>,
}

/// Single node in a frame's hierarchical [`DispatchTree`].
#[derive(Default)]
pub struct DispatchNode {
    pub parent: Option<DispatchNodeId>,
    pub element_key: Option<u64>,
    pub bounds: Bounds<Pixels>,
    pub hitbox_id: Option<HitboxId>,
    pub focus_id: Option<FocusId>,
    pub(crate) pointer_focus_id: Option<FocusId>,
    pub(crate) deferred_layer: crate::window::DeferredLayer,
    pub(crate) scroll_container: Option<ScrollContainerInfo>,
    pub key_context: Option<KeyContext>,
    pub mouse_down: Vec<MouseDownListener>,
    pub mouse_up: Vec<MouseUpListener>,
    pub mouse_move: Vec<MouseMoveListener>,
    pub click: Vec<ClickListener>,
    pub hover: Vec<HoverListener>,
    pub scroll: Vec<ScrollListener>,
    pub key_down: Vec<KeyDownListener>,
    pub key_up: Vec<KeyUpListener>,
    pub drag_start: Option<DragStartListener>,
    pub drop: Vec<DropListenerEntry>,
    pub drop_files: Vec<DropFilesListener>,
    pub touch: Vec<TouchListener>,
    pub magnify: Vec<MagnifyListener>,
    pub text_input: Vec<TextInputListener>,
    pub ime_preedit: Vec<ImePreeditListener>,
    pub focus_change: Vec<FocusChangeListener>,
    pub actions: Vec<ActionListenerEntry>,
}

/// Per-frame tree of dispatch nodes mirroring the element hierarchy for capture/bubble dispatch.
#[derive(Default)]
pub struct DispatchTree {
    pub(crate) nodes: Vec<DispatchNode>,
    stack: Vec<DispatchNodeId>,
}

impl DispatchTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.nodes.clear();
        self.stack.clear();
    }

    pub fn push_node(&mut self) -> DispatchNodeId {
        let parent = self.stack.last().copied();
        let id = DispatchNodeId(self.nodes.len());
        self.nodes.push(DispatchNode {
            parent,
            ..Default::default()
        });
        self.stack.push(id);
        id
    }

    pub fn pop_node(&mut self) {
        self.stack.pop();
    }

    pub fn current_node(&self) -> Option<DispatchNodeId> {
        self.stack.last().copied()
    }

    pub fn node(&self, id: DispatchNodeId) -> &DispatchNode {
        &self.nodes[id.0]
    }

    pub fn node_mut(&mut self, id: DispatchNodeId) -> &mut DispatchNode {
        &mut self.nodes[id.0]
    }

    /// Returns the ancestor path from root down to `target` (inclusive).
    pub fn path_to(&self, target: DispatchNodeId) -> Vec<DispatchNodeId> {
        let mut path = Vec::new();
        let mut cur = Some(target);
        while let Some(id) = cur {
            path.push(id);
            cur = self.nodes.get(id.0).and_then(|n| n.parent);
        }
        path.reverse();
        path
    }

    /// Finds the dispatch node associated with `focus_id`.
    pub fn node_for_focus(&self, focus_id: FocusId) -> Option<DispatchNodeId> {
        self.nodes
            .iter()
            .enumerate()
            .find_map(|(i, n)| (n.focus_id == Some(focus_id)).then_some(DispatchNodeId(i)))
    }

    /// Collects the ordered [`KeyContext`] stack along `path` (outermost to innermost).
    pub fn context_stack(&self, path: &[DispatchNodeId]) -> Vec<KeyContext> {
        path.iter()
            .filter_map(|id| self.nodes[id.0].key_context.clone())
            .collect()
    }
}
