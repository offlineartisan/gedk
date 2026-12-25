//! The infinite Workbench canvas, frame rendering, ghost frame, context menu, and pure input
//! mapping.
//!
//! The canvas (`workbench-canvas`, a11y name "Workbench canvas") draws a dotted ground every
//! 24 canvas units (hidden at or below 50% zoom), every visible app frame at its persisted position,
//! accent corner brackets around every selected frame (and any pending "New app" ghost), and
//! routes pan, zoom, drag, marquee selection, and module input.
//!
//! Reserved keys (F5–F8, Shift+F10, Menu) always act on the primary selected app. Every other
//! key goes to the module while the selected frame has focus. `N`, `I`, `0`, `1`, `2` work only
//! while the canvas background itself has focus.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gedk::platform::{key_name_to_keycode, Modifiers};
use gedk::prelude::*;
use gedk::{AnyElement, ImageSource, ScrollDelta};

use super::links::Link;
use super::protocol::ViewState;
use super::{chat, chat_view, palette, FixHereThreadState, GhostPhase, Workbench};
use crate::ui::css::{self, Ty};
use crate::ui::theme::DeskPalette;
use crate::workbench::canvas::{
    self, AppKey, Camera, CanvasHit, FrameRecord, FrameScreenRects, ScreenRect,
};
use crate::workbench::project::{Preset, ViewSpec};
use crate::workbench::session::RunState;
use crate::workbench::surface;
use crate::workbench::wire::{kind, mods, WireEvent, MAX_KEY_BYTES};

/// The centered invitation shown when no apps sit on the canvas.
pub(super) const EMPTY_CANVAS_COPY: &str = "Open Chat to start a new app or import a project.";
/// Shown inside the ghost frame when T3 Code ends without adding a workspace member.
pub(super) const GHOST_EMPTY_COPY: &str = "T3 Code finished without adding an app.";

/// The largest module frame side, in physical pixels.
pub(super) const MAX_SIDE: u32 = 4096;
/// The line height a pixel scroll delta is divided by, in logical pixels.
pub(super) const SCROLL_LINE: f32 = 20.0;
/// The checkerboard cell, in logical pixels.
const CHECKER: f32 = 12.0;
/// The most checkerboard cells painted; larger frames get larger cells.
const MAX_CHECKER_CELLS: f32 = 4096.0;
/// Selection corner bracket thickness, arm length and offset outside frame corners (screen px).
const BRACKET_THICK: f32 = 2.0;
const BRACKET_ARM: f32 = 10.0;
const BRACKET_OFFSET: f32 = 6.0;
/// Pointer travel before a press becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;

const TITLE_TY: Ty = Ty::mono_ui(12.0, 1.4);
const STATE_TY: Ty = Ty::mono_ui(11.0, 1.4);
const BODY_TY: Ty = Ty::mono_ui(13.0, 1.5);
const SMALL_TY: Ty = Ty::mono_ui(11.0, 1.5);

/// Computes the physical viewport `(width, height, scale)` for a fixed frame preset and scale,
/// capping each side at [`MAX_SIDE`] (4096) by lowering scale while preserving logical layout.
pub(super) fn frame_viewport(preset: Preset, scale: f32) -> (u32, u32, f32) {
    let (lw, lh) = preset.fixed_dims();
    let (lw, lh) = (lw as f32, lh as f32);
    let mut module_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let longest = lw.max(lh) * module_scale;
    if longest > MAX_SIDE as f32 {
        module_scale *= MAX_SIDE as f32 / longest;
    }
    let side = |v: f32| ((v * module_scale).round() as u32).clamp(1, MAX_SIDE);
    let (w, h) = (side(lw), side(lh));
    let effective = w as f32 / lw;
    (w, h, effective)
}

/// A key the Workbench keeps instead of forwarding to a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WbKey {
    /// F5.
    Rebuild,
    /// Shift+F5.
    RestartCarry,
    /// Ctrl+Shift+F5.
    RestartFresh,
    /// F6 (forward) or Shift+F6 (back): strip → canvas → rail.
    CycleFocus { back: bool },
    /// F7.
    TogglePause,
    /// Shift+F7.
    Step,
    /// F8 (forward) or Shift+F8 (back).
    Problem { back: bool },
    /// Shift+F10 or Menu.
    AskAgent,
}

/// Returns the Workbench action for a reserved key, or `None` when the key goes to the module.
pub(super) fn reserved(k: &Keystroke) -> Option<WbKey> {
    let shift = k.modifiers.contains(Modifiers::SHIFT);
    let ctrl = k.modifiers.contains(Modifiers::CTRL);
    match k.key.as_str() {
        "f5" if ctrl && shift => Some(WbKey::RestartFresh),
        "f5" if shift => Some(WbKey::RestartCarry),
        "f5" => Some(WbKey::Rebuild),
        "f6" => Some(WbKey::CycleFocus { back: shift }),
        "f7" if shift => Some(WbKey::Step),
        "f7" => Some(WbKey::TogglePause),
        "f8" => Some(WbKey::Problem { back: shift }),
        "f10" if shift => Some(WbKey::AskAgent),
        "menu" => Some(WbKey::AskAgent),
        _ => None,
    }
}

/// A shortcut active only while the canvas background (not a module or entry) has focus.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CanvasKey {
    Tools,
    Help,
    Minimap,
    /// `N`: Focus the new app conversation.
    Chat,
    /// `I`: Open the Import folder popover.
    ImportFolder,
    /// `0`: Fit all visible frames into view.
    FitAll,
    /// `1`: Zoom to 100% about the view center.
    Zoom100,
    /// `2`: Fit the current selection into view.
    FitSelection,
    /// Ctrl/Cmd+A: Select every visible frame.
    SelectAll,
    /// Ctrl/Cmd+Z: Undo the last canvas layout change.
    Undo,
    /// Ctrl/Cmd+Shift+Z: Redo the last undone canvas layout change.
    Redo,
    /// Escape: Clear the canvas selection.
    ClearSelection,
    /// Delete or Backspace: Take the selected frames off the canvas.
    RemoveSelection,
    /// Arrow keys: Nudge the selection by one snap unit, or three with Shift.
    Nudge {
        dx: f32,
        dy: f32,
    },
}

/// Maps a keystroke to a canvas-only shortcut. Ctrl/Cmd+A selects all. Other Ctrl, Alt or
/// Meta chords are ignored. Shift is allowed for nudge.
pub(super) fn canvas_shortcut(k: &Keystroke) -> Option<CanvasKey> {
    let ctrl = k.modifiers.intersects(Modifiers::CTRL | Modifiers::META);
    if k.key.eq_ignore_ascii_case("a") && ctrl && !k.modifiers.contains(Modifiers::ALT) {
        return Some(CanvasKey::SelectAll);
    }
    if k.key.eq_ignore_ascii_case("z") && ctrl && !k.modifiers.contains(Modifiers::ALT) {
        return Some(if k.modifiers.contains(Modifiers::SHIFT) {
            CanvasKey::Redo
        } else {
            CanvasKey::Undo
        });
    }
    if k.modifiers
        .intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META)
    {
        return None;
    }
    let nudge = if k.modifiers.contains(Modifiers::SHIFT) {
        canvas::GRID_STEP
    } else {
        canvas::SNAP_UNIT
    };
    match k.key.as_str() {
        "c" | "C" => Some(CanvasKey::Tools),
        "m" | "M" => Some(CanvasKey::Minimap),
        "?" | "/" => Some(CanvasKey::Help),
        "n" | "N" => Some(CanvasKey::Chat),
        "i" | "I" => Some(CanvasKey::ImportFolder),
        "0" => Some(CanvasKey::FitAll),
        "1" if k.modifiers.contains(Modifiers::SHIFT) => Some(CanvasKey::FitAll),
        "1" => Some(CanvasKey::Zoom100),
        "2" => Some(CanvasKey::FitSelection),
        "escape" => Some(CanvasKey::ClearSelection),
        "delete" | "backspace" => Some(CanvasKey::RemoveSelection),
        "left" => Some(CanvasKey::Nudge {
            dx: -nudge,
            dy: 0.0,
        }),
        "right" => Some(CanvasKey::Nudge { dx: nudge, dy: 0.0 }),
        "up" => Some(CanvasKey::Nudge {
            dx: 0.0,
            dy: -nudge,
        }),
        "down" => Some(CanvasKey::Nudge { dx: 0.0, dy: nudge }),
        _ => None,
    }
}

/// Maps a key press or release to a kind-2 event with an gedk key name ("enter",
/// "left", "f9", a single character…) and modifier bits 1/2/4/8. Returns `None` for keys
/// gedk cannot name.
pub fn map_key(k: &Keystroke, pressed: bool) -> Option<WireEvent> {
    if k.key.is_empty() || k.key.len() > MAX_KEY_BYTES || key_name_to_keycode(&k.key).is_none() {
        return None;
    }
    Some(WireEvent {
        kind: kind::KEY,
        pressed,
        modifiers: map_modifiers(k.modifiers),
        key: k.key.clone(),
        ..WireEvent::default()
    })
}

/// Splits typed text into kind-5 events of at most 31 bytes each, on char boundaries.
/// Control characters are dropped, because the matching key events already carry them.
pub(super) fn map_text(s: &str) -> Vec<WireEvent> {
    let mut out = Vec::new();
    let mut piece = String::new();
    for c in s.chars().filter(|c| !c.is_control()) {
        if piece.len() + c.len_utf8() > MAX_KEY_BYTES {
            out.push(text_event(std::mem::take(&mut piece)));
        }
        piece.push(c);
    }
    if !piece.is_empty() {
        out.push(text_event(piece));
    }
    out
}

fn text_event(key: String) -> WireEvent {
    WireEvent {
        kind: kind::TEXT,
        key,
        ..WireEvent::default()
    }
}

/// Returns the wire modifier bits for desk modifiers.
pub fn map_modifiers(m: Modifiers) -> u32 {
    let mut bits = 0;
    for (flag, bit) in [
        (Modifiers::SHIFT, mods::SHIFT),
        (Modifiers::CTRL, mods::CTRL),
        (Modifiers::ALT, mods::ALT),
        (Modifiers::META, mods::META),
    ] {
        if m.contains(flag) {
            bits |= bit;
        }
    }
    bits
}

/// Returns the module's button number: 1 for left, 2 for right, `None` for others.
pub(super) fn map_button(b: MouseButton) -> Option<u32> {
    match b {
        MouseButton::Left => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}

/// Adds a scroll delta to `carry` and returns the whole lines it now holds, positive
/// downwards, keeping the fraction for the next event.
pub(super) fn scroll_lines(carry: &mut f32, delta: &ScrollDelta, line_height: Pixels) -> i32 {
    let lines = match *delta {
        ScrollDelta::Lines(p) => p.y,
        ScrollDelta::Pixels(p) => p.y.0 / line_height.0.max(1.0),
    };
    if !lines.is_finite() || lines == 0.0 {
        return 0;
    }
    if carry.is_finite() && *carry * lines < 0.0 {
        *carry = 0.0;
    }
    let total = if carry.is_finite() {
        *carry + lines
    } else {
        lines
    };
    let near = total.round();
    let whole = if (total - near).abs() < 1e-3 {
        near
    } else {
        total.trunc()
    };
    let whole = whole.clamp(i32::MIN as f32, i32::MAX as f32);
    *carry = total - whole;
    whole as i32
}

/// Active pointer gesture on the canvas.
#[derive(Clone, Debug, Default)]
pub(super) enum CanvasGesture {
    #[default]
    None,
    /// Space-drag, middle-drag, or an in-progress pan.
    Panning {
        start_screen: (f32, f32),
        start_pan: (f32, f32),
        moved: bool,
    },
    /// Dragging one or more selected frames by a title bar.
    DraggingFrames {
        starts: Vec<(AppKey, (f32, f32))>,
        before: canvas::CanvasLayoutSnap,
        camera: Camera,
        start_screen: (f32, f32),
        moved: bool,
    },
    /// Rubber-band selecting frames on empty canvas.
    Marquee {
        start_screen: (f32, f32),
        current_screen: (f32, f32),
        additive: bool,
        base: Vec<AppKey>,
        primary: Option<AppKey>,
        camera: Camera,
        moved: bool,
    },
    /// Forwarding pointer capture to the selected module.
    ModuleCapture,
}

impl CanvasGesture {
    pub(super) fn is_layout(&self) -> bool {
        matches!(
            self,
            Self::DraggingFrames { .. } | Self::Marquee { .. } | Self::Panning { .. }
        )
    }
}

/// Freeze the click and picture before menu movement or a new worker frame.
#[derive(Clone, Debug)]
pub(super) struct FramePick {
    pub id: u64,
    pub at: (f32, f32),
    pub size: (u32, u32),
    pub frame: Option<Arc<crate::workbench::host::RgbaFrame>>,
    pub hit: Option<crate::workbench::wire::PanelHit>,
}

/// Right-click context menu open for one frame.
#[derive(Clone, Debug)]
pub(super) struct FrameContextMenu {
    pub key: AppKey,
    pub position: Point<Pixels>,
    pub pick: Option<FramePick>,
}

/// The canvas and module-input state.
#[derive(Clone, Debug, Default)]
pub(super) struct PreviewState {
    /// Active pointer gesture.
    pub gesture: CanvasGesture,
    /// Whether a button press holds pointer capture for the selected module.
    pub captured: bool,
    /// Whether the pointer is over the selected frame's content.
    pub hovered: bool,
    /// The last pointer position in module-logical coordinates.
    pub pointer: Option<(f32, f32)>,
    /// The canvas pane's laid-out size, written while painting and read on the next render.
    pub pane: Rc<Cell<Size<Pixels>>>,
    /// The canvas pane's bounds in window coordinates at the last paint.
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Module buttons held down, as a bit per button number.
    pub held: u32,
    /// The fraction of a scroll line not yet sent to the module.
    pub scroll_carry: f32,
    /// The button whose press holds the window's pointer capture for module input.
    pub capture: Option<u32>,
    /// Whether Space is held, so a left drag pans instead of marquee-selecting.
    pub space_held: bool,
    /// Last canvas-local pointer position, used for hover outlines.
    pub canvas_pointer: Option<(f32, f32)>,
    /// Alignment guides drawn while dragging frames, in canvas-local screen pixels.
    pub align_guides: Vec<(bool, f32)>,
    edge_tick: Option<Instant>,
}

/// Returns the canvas element's origin in window coordinates.
fn canvas_origin(wb: &Workbench, window: &Window) -> Point<Pixels> {
    wb.preview
        .bounds
        .get()
        .or_else(|| window.current_dispatch_bounds())
        .map(|b| b.origin)
        .unwrap_or(Point::ZERO)
}

fn to_local(pos: Point<Pixels>, origin: Point<Pixels>) -> (f32, f32) {
    (pos.x.0 - origin.x.0, pos.y.0 - origin.y.0)
}

impl Workbench {
    fn send_input(&mut self, e: WireEvent) {
        // A selected view that is still planned must not pass input to the one open before it.
        if self.opened != self.canvas.selected {
            return;
        }
        if let Some(core) = self.core.as_mut() {
            core.input(e);
        }
    }

    /// Maps canvas-local screen coords into the selected frame's module-logical coords.
    fn map_selected_module(&self, local: (f32, f32), clamp: bool) -> Option<(f32, f32)> {
        if self.chat.previewing() {
            return None;
        }
        let key = self.canvas.selected.as_ref()?;
        let frame = self.canvas.frame(key)?;
        let rects = canvas::frame_screen_rects(frame.x, frame.y, frame.preset, self.canvas.camera);
        let (lw, lh) = frame.preset.fixed_dims();
        canvas::screen_to_module(local, rects.content, (lw as f32, lh as f32), clamp)
    }

    fn instrument_for_study(&self) -> Option<(AppKey, &'static str)> {
        if !matches!(
            self.chat.release,
            Some(canvas::ReleaseTarget::AudioPlugin { .. })
        ) {
            return None;
        }
        let design = super::chat_view::DESIGNS.get(self.chat.design)?;
        let sample = super::chat_view::SAMPLES.get(self.chat.sample)?;
        let package = format!("{}-{}", design.slug, sample.to_lowercase());
        let frame = self.visible_frame_refs().into_iter().find(|frame| {
            frame.package == package
                && frame.design_system.as_deref() == Some(design.id)
                && matches!(
                    frame.release_target,
                    Some(canvas::ReleaseTarget::AudioPlugin { .. })
                )
        })?;
        let label = ["Open Spool", "Open Voicing", "Open Calltime"][self.chat.sample];
        Some((frame.key(), label))
    }

    /// Visits every frame record on the canvas being shown (discovered, and hostable or planned,
    /// and not taken off it) without cloning `AppKey`s or `FrameRecord`s.
    pub(super) fn visible_frame_refs(&self) -> Vec<&FrameRecord> {
        let mut seen = std::collections::HashSet::with_capacity(self.canvas.frames.len());
        let mut out = Vec::with_capacity(self.canvas.frames.len());
        let mut visit = |ws, pkg, view| {
            if !self.canvas.shows(ws, pkg)
                || !seen.insert((ws, pkg, view))
                || self.canvas.is_removed_parts(ws, pkg, view)
            {
                return;
            }
            out.extend(self.canvas.frame_by_parts(ws, pkg, view));
        };
        for slot in &self.projects.slots {
            let Some(d) = slot.current.as_ref() else {
                continue;
            };
            let ws = d.workspace_root.as_path();
            for app in &d.apps {
                for view in &app.views {
                    visit(ws, app.package.as_str(), Some(view.id.as_str()));
                }
            }
            for t in d.targets.iter().filter(|t| t.ok_has_host) {
                visit(ws, t.package.as_str(), t.view.as_deref());
            }
        }
        out
    }

    /// Returns the currently visible discovered frames on the canvas.
    #[doc(hidden)]
    pub fn visible_frames(&self) -> Vec<FrameRecord> {
        self.visible_frame_refs().into_iter().cloned().collect()
    }

    fn hit_canvas(&self, local: (f32, f32)) -> CanvasHit {
        if self.chat.previewing() {
            return CanvasHit::Empty;
        }
        let refs = self.visible_frame_refs();
        let ghost_pos = self
            .shown_ghost()
            .filter(|g| {
                canvas::frame_screen_rects(
                    g.pos.0,
                    g.pos.1,
                    self.placeholder_preset(),
                    self.canvas.camera,
                )
                .outer
                .contains(local)
            })
            .map(|g| g.pos);
        canvas::hit_test(
            local,
            &refs,
            self.canvas.selected.as_ref(),
            ghost_pos,
            self.canvas.camera,
        )
    }

    fn additive_select(modifiers: Modifiers) -> bool {
        modifiers.intersects(Modifiers::SHIFT | Modifiers::CTRL | Modifiers::META)
    }

    fn begin_pan(&mut self, local: (f32, f32), window: &mut Window, cx: &mut Context<Workbench>) {
        if self.chat.gallery.active {
            self.chat.gallery.take_control();
        }
        let camera = self.view_camera();
        self.preview.gesture = CanvasGesture::Panning {
            start_screen: local,
            start_pan: (camera.pan_x, camera.pan_y),
            moved: false,
        };
        self.install_gesture_cancel(window, cx);
        cx.notify();
    }

    fn begin_frame_drag(
        &mut self,
        key: AppKey,
        local: (f32, f32),
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let mut keys = if self.canvas.is_in_selection(&key) {
            self.canvas.selection_keys()
        } else {
            vec![key.clone()]
        };
        if let Some(i) = keys.iter().position(|k| k == &key) {
            keys.swap(0, i);
        }
        let starts = keys
            .into_iter()
            .filter_map(|k| self.canvas.frame(&k).map(|f| (k, (f.x, f.y))))
            .collect();
        self.preview.align_guides.clear();
        self.preview.gesture = CanvasGesture::DraggingFrames {
            starts,
            before: self.canvas.layout_snapshot(),
            camera: self.canvas.camera,
            start_screen: local,
            moved: false,
        };
        self.install_gesture_cancel(window, cx);
    }

    fn apply_marquee_selection(&mut self, gesture: &CanvasGesture) {
        let CanvasGesture::Marquee {
            start_screen,
            current_screen,
            additive,
            base,
            primary: initial_primary,
            moved,
            ..
        } = gesture
        else {
            return;
        };
        if !*moved {
            return;
        }
        let marquee = canvas::marquee_screen_rect(*start_screen, *current_screen);
        let hits =
            canvas::frames_in_marquee(&self.visible_frame_refs(), self.canvas.camera, marquee);
        // A marquee that hits nothing keeps the selection that was current when the drag started.
        if hits.is_empty() {
            let previous = self.canvas.selected.clone();
            self.canvas
                .replace_selection(base.clone(), initial_primary.clone());
            if self.canvas.selected != previous {
                self.capture_open_frame_for_hold();
                self.slow_dirty = true;
            }
            self.canvas_dirty = true;
            return;
        }
        let mut keys = if *additive { base.clone() } else { Vec::new() };
        for key in hits {
            if !keys.iter().any(|k| k == &key) {
                keys.push(key);
            }
        }
        let primary = keys
            .iter()
            .rev()
            .find(|k| self.canvas.selected.as_ref() == Some(*k))
            .cloned()
            .or_else(|| keys.last().cloned());
        let previous = self.canvas.selected.clone();
        self.canvas.replace_selection(keys, primary);
        if self.canvas.selected != previous {
            self.capture_open_frame_for_hold();
            self.slow_dirty = true;
        }
        self.canvas_dirty = true;
    }

    fn canvas_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        if self.preview.gesture.is_layout() {
            return;
        }
        self.canvas_tools = Default::default();
        self.menu = None;
        self.context_menu = None;
        self.empty_menu = None;
        let origin = canvas_origin(self, window);
        let local = to_local(ev.position, origin);
        let hit = self.hit_canvas(local);

        if ev.button == MouseButton::Right {
            if self.chat.previewing() {
                return;
            }
            let key = match &hit {
                CanvasHit::TitleBar(key) | CanvasHit::Content(key) => key.clone(),
                CanvasHit::Ghost => return,
                CanvasHit::Empty => {
                    self.focus_canvas(window, cx);
                    self.empty_menu = Some(ev.position);
                    window.stop_propagation();
                    cx.notify();
                    return;
                }
            };
            if !self.canvas.is_in_selection(&key) {
                self.select_app(key.clone(), false);
            } else {
                self.canvas.set_primary(key.clone());
            }
            let selected = self.canvas.selected.as_ref() == Some(&key);
            let pick = if matches!(hit, CanvasHit::Content(_)) {
                // Chorded drags still belong to the app, as does Shift+right-click.
                if selected && (self.preview.captured || ev.modifiers.contains(Modifiers::SHIFT)) {
                    self.begin_module_button_down(ev, local, window, cx);
                    return;
                }
                let Some(frame) = self.canvas.frame(&key) else {
                    return;
                };
                let rect =
                    canvas::frame_screen_rects(frame.x, frame.y, frame.preset, self.canvas.camera);
                let (w, h) = frame.preset.fixed_dims();
                let at = canvas::screen_to_module(local, rect.content, (w as f32, h as f32), true);
                at.map(|at| {
                    self.pick_id = self.pick_id.wrapping_add(1);
                    let id = self.pick_id;
                    let live =
                        selected && self.opened.as_ref() == Some(&key) && self.has_live_core();
                    if live {
                        if let Some(core) = self.live_core() {
                            core.inspect_at(id, at);
                        }
                    }
                    FramePick {
                        id,
                        at,
                        size: (w, h),
                        hit: None,
                        frame: surface::current()
                            .filter(|_| live)
                            .or_else(|| self.full_frame_for_key(&key)),
                    }
                })
            } else {
                None
            };
            self.focus_canvas(window, cx);
            if pick.is_some() && ev.modifiers.contains(Modifiers::ALT) {
                self.ask_about_frame(&key, pick, window, cx);
            } else {
                self.context_menu = Some(FrameContextMenu {
                    key,
                    position: ev.position,
                    pick,
                });
            }
            window.stop_propagation();
            cx.notify();
            return;
        }

        if self.chat.previewing() && !self.chat.gallery.active {
            return;
        }
        if ev.button == MouseButton::Middle
            || (ev.button == MouseButton::Left
                && (self.preview.space_held || self.chat.gallery.active))
        {
            self.focus_canvas(window, cx);
            self.begin_pan(local, window, cx);
            window.stop_propagation();
            return;
        }

        if ev.button != MouseButton::Left {
            return;
        }

        let additive = Self::additive_select(ev.modifiers);
        match hit {
            CanvasHit::TitleBar(key) => {
                self.click_select_frame(key.clone(), additive);
                self.focus_canvas(window, cx);
                if !additive || self.canvas.is_in_selection(&key) {
                    self.begin_frame_drag(key, local, window, cx);
                }
                window.stop_propagation();
                cx.notify();
            }
            CanvasHit::Content(key) => {
                if additive {
                    self.click_select_frame(key, true);
                    self.focus_canvas(window, cx);
                    window.stop_propagation();
                    cx.notify();
                    return;
                }
                if self.canvas.selected.as_ref() != Some(&key) {
                    // First click on an unselected frame only selects it.
                    self.click_select_frame(key, false);
                    self.focus_canvas(window, cx);
                    window.stop_propagation();
                    cx.notify();
                    return;
                }
                self.begin_module_button_down(ev, local, window, cx);
            }
            CanvasHit::Ghost => {
                self.focus_canvas(window, cx);
                cx.notify();
            }
            CanvasHit::Empty => {
                self.focus_canvas(window, cx);
                self.preview.gesture = CanvasGesture::Marquee {
                    start_screen: local,
                    current_screen: local,
                    additive,
                    base: self.canvas.selection_keys(),
                    primary: self.canvas.selected.clone(),
                    camera: self.canvas.camera,
                    moved: false,
                };
                self.install_gesture_cancel(window, cx);
                cx.notify();
            }
        }
    }

    fn install_gesture_cancel(&self, window: &mut Window, cx: &mut Context<Workbench>) {
        let weak = cx.weak_entity();
        window.capture_pointer_with_on_cancel(move |_, app| {
            if let Some(this) = weak.upgrade() {
                app.update_entity(&this, |this, cx| {
                    this.cancel_active_gesture();
                    cx.notify();
                });
            }
        });
    }

    pub(super) fn focus_canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.canvas_focus.focus(window, cx.app_mut());
        self.frame_focus_changed(false);
    }

    pub(super) fn cancel_active_gesture(&mut self) {
        self.preview.align_guides.clear();
        self.preview.edge_tick = None;
        match std::mem::take(&mut self.preview.gesture) {
            CanvasGesture::Panning { start_pan, .. } => {
                let camera = self.control_camera();
                (camera.pan_x, camera.pan_y) = start_pan;
                if self.chat.gallery.active {
                    return;
                }
            }
            CanvasGesture::DraggingFrames { starts, camera, .. } => {
                for (key, pos) in starts {
                    if let Some(f) = self.canvas.frame_mut(&key) {
                        (f.x, f.y) = pos;
                    }
                }
                self.canvas.camera = camera;
            }
            CanvasGesture::Marquee {
                base,
                primary,
                camera,
                ..
            } => {
                self.canvas.replace_selection(base, primary);
                self.canvas.camera = camera;
                self.slow_dirty = true;
            }
            CanvasGesture::ModuleCapture => {
                self.preview.capture = None;
                self.release_all_buttons();
                return;
            }
            CanvasGesture::None => return,
        }
        self.canvas_dirty = true;
    }

    fn begin_module_button_down(
        &mut self,
        ev: &MouseDownEvent,
        local: (f32, f32),
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let Some(code) = map_button(ev.button) else {
            return;
        };
        self.frame_focus.focus(window, cx.app_mut());
        self.frame_focus_changed(true);
        let Some((x, y)) = self.map_selected_module(local, false) else {
            return;
        };
        if self.preview.capture.is_none() {
            let weak = cx.weak_entity();
            window.capture_pointer_with_on_cancel(move |_, app| {
                if let Some(this) = weak.upgrade() {
                    app.update_entity(&this, |this, cx| {
                        this.preview.capture = None;
                        this.preview.gesture = CanvasGesture::None;
                        this.release_all_buttons();
                        cx.notify();
                    });
                }
            });
            self.preview.capture = Some(code);
        }
        self.preview.gesture = CanvasGesture::ModuleCapture;
        self.preview.captured = true;
        self.preview.held |= 1 << code;
        self.preview.pointer = Some((x, y));
        self.send_input(WireEvent {
            kind: kind::BUTTON,
            x,
            y,
            code,
            pressed: true,
            modifiers: map_modifiers(ev.modifiers),
            key: String::new(),
        });
        if let Some(core) = self.core.as_mut() {
            core.pointer_held(true);
        }
        window.stop_propagation();
    }

    fn canvas_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let origin = canvas_origin(self, window);
        let local = to_local(ev.position, origin);

        match self.preview.gesture.clone() {
            CanvasGesture::Panning { moved, .. }
                if ev.button == MouseButton::Left || ev.button == MouseButton::Middle =>
            {
                self.preview.gesture = CanvasGesture::None;
                if self.chat.gallery.active {
                    if !moved {
                        if let Some((design, sample)) = self.chat.gallery.hit(local) {
                            self.chat.choose(design, sample);
                        }
                    }
                } else if moved {
                    self.save_canvas_now();
                }
                cx.notify();
                return;
            }
            CanvasGesture::DraggingFrames {
                moved,
                before,
                starts,
                ..
            } if ev.button == MouseButton::Left => {
                self.preview.gesture = CanvasGesture::None;
                self.preview.align_guides.clear();
                self.preview.edge_tick = None;
                if moved {
                    if starts.iter().any(|(key, pos)| {
                        self.canvas.frame(key).is_some_and(|f| (f.x, f.y) != *pos)
                    }) {
                        self.record_layout(before);
                    }
                    self.save_canvas_now();
                }
                window.stop_propagation();
                cx.notify();
                return;
            }
            CanvasGesture::Marquee {
                additive, moved, ..
            } if ev.button == MouseButton::Left => {
                self.preview.edge_tick = None;
                let gesture = std::mem::take(&mut self.preview.gesture);
                if moved {
                    self.apply_marquee_selection(&gesture);
                    self.save_canvas_now();
                } else if !additive {
                    self.clear_canvas_selection();
                }
                window.stop_propagation();
                cx.notify();
                return;
            }
            _ => {}
        }

        let Some(code) = map_button(ev.button) else {
            return;
        };
        if self.preview.held & (1 << code) == 0 {
            return;
        }
        let at = self
            .map_selected_module(local, true)
            .or(self.preview.pointer);
        let (x, y) = at.unwrap_or_default();
        self.send_input(WireEvent {
            kind: kind::BUTTON,
            x,
            y,
            code,
            pressed: false,
            modifiers: map_modifiers(ev.modifiers),
            key: String::new(),
        });
        if self.preview.capture == Some(code) {
            self.preview.capture = None;
        }
        self.release_button(code);
        window.stop_propagation();
    }

    fn pointer_cancelled(&mut self, code: u32) {
        if self.preview.held & (1 << code) == 0 {
            return;
        }
        let (x, y) = self.preview.pointer.unwrap_or_default();
        self.send_input(WireEvent {
            kind: kind::BUTTON,
            x,
            y,
            code,
            pressed: false,
            ..WireEvent::default()
        });
        self.release_button(code);
    }

    fn release_button(&mut self, code: u32) {
        self.preview.held &= !(1 << code);
        if self.preview.held == 0 {
            self.preview.captured = false;
            self.preview.capture = None;
            if matches!(self.preview.gesture, CanvasGesture::ModuleCapture) {
                self.preview.gesture = CanvasGesture::None;
            }
            if let Some(core) = self.core.as_mut() {
                core.pointer_held(false);
            }
        }
    }

    /// Lets go of every held button, as when the tab is left mid-drag.
    pub(super) fn release_all_buttons(&mut self) {
        for code in [1, 2] {
            self.pointer_cancelled(code);
        }
    }

    fn drag_selected_frames(&mut self, local: (f32, f32)) {
        let CanvasGesture::DraggingFrames {
            starts,
            start_screen,
            moved,
            ..
        } = &mut self.preview.gesture
        else {
            return;
        };
        let z = self.canvas.camera.zoom;
        let mut dx = local.0 - start_screen.0;
        let mut dy = local.1 - start_screen.1;
        if !*moved && dx.hypot(dy) < DRAG_THRESHOLD {
            return;
        }
        *moved = true;
        dx /= z;
        dy /= z;
        // Snap the grabbed frame once. Leave a stationary axis untouched and
        // apply exactly the same translation to every other frame.
        if self.canvas.options.grid_snap {
            if let Some((_, (x, y))) = starts.first() {
                if dx != 0. {
                    dx = canvas::snap(x + dx) - x;
                }
                if dy != 0. {
                    dy = canvas::snap(y + dy) - y;
                }
            }
        }
        let mut moving = Vec::new();
        let camera = self.canvas.camera;
        // The title height is clamped in screen pixels. Compare actual displayed
        // edges so guides and their six-pixel threshold agree at every zoom.
        let displayed = |f: &FrameRecord| {
            let r = canvas::frame_screen_rects(f.x, f.y, f.preset, camera).outer;
            canvas::CanvasRect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            }
        };
        for (key, (x, y)) in starts {
            if let Some(f) = self.canvas.frame_mut(key) {
                (f.x, f.y) = (*x + dx, *y + dy);
                moving.push(displayed(f));
            }
        }
        self.preview.align_guides.clear();
        if !self.canvas.options.guides {
            return;
        }
        let others: Vec<_> = self
            .visible_frame_refs()
            .into_iter()
            .filter(|f| !self.canvas.is_in_selection(&f.key()))
            .map(displayed)
            .collect();
        let (ax, ay, guides) = canvas::align_moving_rects(&moving, &others, 6.0);
        if ax != 0. || ay != 0. {
            if let CanvasGesture::DraggingFrames { starts, .. } = &self.preview.gesture {
                for (key, _) in starts {
                    if let Some(f) = self.canvas.frame_mut(key) {
                        f.x += ax / z;
                        f.y += ay / z;
                    }
                }
            }
        }
        for g in guides {
            self.preview.align_guides.push((g.vertical, g.canvas));
        }
    }

    /// Move the world under a stationary pointer, keeping the original grab point
    /// attached to the same canvas coordinates as the camera pans.
    fn scroll_drag_edges(&mut self, window: &mut Window) {
        let local = match &self.preview.gesture {
            CanvasGesture::DraggingFrames { moved: true, .. } => self.preview.canvas_pointer,
            CanvasGesture::Marquee {
                moved: true,
                current_screen,
                ..
            } => Some(*current_screen),
            _ => None,
        };
        let Some((x, y)) = local else { return };
        let (w, h) = self.canvas_viewport();
        let speed = |v: f32, size: f32| {
            let edge = 36f32.min(size * 0.25);
            ((1. - v / edge).clamp(0., 1.) - (1. - (size - v) / edge).clamp(0., 1.)) * 720.
        };
        let (vx, vy) = (speed(x, w), speed(y, h));
        if vx == 0. && vy == 0. {
            self.preview.edge_tick = None;
            return;
        }
        window.request_animation_frame();
        let now = window.animation_time();
        let Some(last) = self.preview.edge_tick.replace(now) else {
            return;
        };
        let dt = now.saturating_duration_since(last).as_secs_f32().min(0.05);
        if dt == 0. {
            return;
        }
        let (dx, dy) = (vx * dt, vy * dt);
        self.canvas.camera.pan_x += dx;
        self.canvas.camera.pan_y += dy;
        self.needs_initial_fit = false;
        match &mut self.preview.gesture {
            CanvasGesture::DraggingFrames { start_screen, .. } => {
                start_screen.0 += dx;
                start_screen.1 += dy;
                self.drag_selected_frames((x, y));
            }
            CanvasGesture::Marquee { start_screen, .. } => {
                start_screen.0 += dx;
                start_screen.1 += dy;
                self.apply_marquee_selection(&self.preview.gesture.clone());
            }
            _ => {}
        }
    }

    fn canvas_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let origin = canvas_origin(self, window);
        let local = to_local(ev.position, origin);
        if self.preview.canvas_pointer != Some(local) {
            self.preview.canvas_pointer = Some(local);
            if matches!(self.preview.gesture, CanvasGesture::None) {
                cx.notify();
            }
        }

        match &mut self.preview.gesture {
            CanvasGesture::Panning {
                start_screen,
                start_pan,
                moved,
                ..
            } => {
                let dx = local.0 - start_screen.0;
                let dy = local.1 - start_screen.1;
                if !*moved && dx.hypot(dy) >= DRAG_THRESHOLD {
                    *moved = true;
                }
                if *moved {
                    let start = *start_pan;
                    let camera = self.control_camera();
                    camera.pan_x = start.0 + dx;
                    camera.pan_y = start.1 + dy;
                    cx.notify();
                }
                return;
            }
            CanvasGesture::DraggingFrames { .. } => {
                self.drag_selected_frames(local);
                cx.notify();
                return;
            }
            CanvasGesture::Marquee {
                start_screen,
                current_screen,
                moved,
                ..
            } => {
                *current_screen = local;
                let dx = local.0 - start_screen.0;
                let dy = local.1 - start_screen.1;
                if !*moved && dx.hypot(dy) >= DRAG_THRESHOLD {
                    *moved = true;
                }
                if *moved {
                    let gesture = self.preview.gesture.clone();
                    self.apply_marquee_selection(&gesture);
                    cx.notify();
                }
                return;
            }
            _ => {}
        }

        let mapped = self.map_selected_module(local, self.preview.captured);
        let over = mapped.is_some();
        if self.preview.hovered != over {
            self.update_module_hover(over);
        }
        let Some((x, y)) = mapped else {
            return;
        };
        if self.preview.pointer == Some((x, y)) {
            return;
        }
        self.preview.pointer = Some((x, y));
        self.send_input(WireEvent {
            kind: kind::MOVE,
            x,
            y,
            modifiers: map_modifiers(ev.modifiers),
            ..WireEvent::default()
        });
    }

    fn update_module_hover(&mut self, over: bool) {
        if self.preview.hovered == over {
            return;
        }
        self.preview.hovered = over;
        self.preview.scroll_carry = 0.0;
        if !over && self.preview.capture.is_none() {
            self.release_all_buttons();
        }
        let (x, y) = self.preview.pointer.unwrap_or_default();
        self.send_input(WireEvent {
            kind: if over { kind::ENTER } else { kind::EXIT },
            x,
            y,
            ..WireEvent::default()
        });
    }

    fn canvas_hover_changed(&mut self, over: bool) {
        if !over {
            self.update_module_hover(false);
            self.preview.canvas_pointer = None;
        }
    }

    fn canvas_scrolled(
        &mut self,
        ev: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let origin = canvas_origin(self, window);
        let local = to_local(ev.position, origin);
        window.stop_propagation();

        if self.preview.gesture.is_layout() || (self.chat.previewing() && !self.chat.gallery.active)
        {
            return;
        }
        // Ctrl/Cmd+scroll zooms about the pointer anywhere on the canvas.
        if ev.modifiers.intersects(Modifiers::CTRL | Modifiers::META) {
            let d = ev.delta.pixel_delta(px(40.0));
            if d.y.0 != 0.0 {
                self.control_camera()
                    .zoom_about(local, (d.y.0 * 0.004).exp());
                self.canvas_dirty |= !self.chat.gallery.active;
                cx.notify();
            }
            return;
        }

        // Scroll over the selected frame's content goes to the module.
        if let Some((x, y)) = self.map_selected_module(local, false) {
            let lines = scroll_lines(&mut self.preview.scroll_carry, &ev.delta, px(SCROLL_LINE));
            if lines != 0 {
                self.send_input(WireEvent {
                    kind: kind::SCROLL,
                    x,
                    y,
                    code: lines as u32,
                    modifiers: map_modifiers(ev.modifiers),
                    ..WireEvent::default()
                });
            }
            return;
        }

        // Otherwise scroll pans the canvas.
        self.preview.scroll_carry = 0.0;
        let d = ev.delta.pixel_delta(px(40.0));
        let camera = self.control_camera();
        if ev.modifiers.contains(Modifiers::SHIFT) && d.x.0 == 0.0 {
            camera.pan_x += d.y.0;
        } else {
            camera.pan_x += d.x.0;
            camera.pan_y += d.y.0;
        }
        self.canvas_dirty |= !self.chat.gallery.active;
        cx.notify();
    }

    fn frame_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        if let Some(k) = reserved(&ev.keystroke) {
            if !ev.is_held {
                self.run_key(k, window, cx);
            }
        } else if let Some(e) = map_key(&ev.keystroke, true) {
            if !ev.is_held {
                self.send_input(e);
            }
        }
        window.stop_propagation();
    }

    fn frame_key_up(&mut self, ev: &KeyUpEvent, window: &mut Window) {
        if reserved(&ev.keystroke).is_none() {
            if let Some(e) = map_key(&ev.keystroke, false) {
                self.send_input(e);
            }
        }
        window.stop_propagation();
    }

    fn frame_text_typed(&mut self, ev: &TextInputEvent) {
        for e in map_text(&ev.text) {
            self.send_input(e);
        }
    }

    fn frame_focus_changed(&mut self, focused: bool) {
        if let Some(core) = self.core.as_mut() {
            core.set_focus(focused);
        }
    }
}

/// Paints the checkerboard behind a frame's content rectangle.
fn paint_checker(window: &mut Window, rect: Bounds<Pixels>, light: Rgba, dark: Rgba) {
    let (w, h) = (rect.size.width.0, rect.size.height.0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    window.paint_quad(fill(rect, dark));
    let mut cell = CHECKER;
    while (w / cell).ceil() * (h / cell).ceil() > MAX_CHECKER_CELLS {
        cell *= 2.0;
    }
    let (cols, rows) = ((w / cell).ceil() as usize, (h / cell).ceil() as usize);
    for row in 0..rows {
        for col in (row % 2..cols).step_by(2) {
            let x = col as f32 * cell;
            let y = row as f32 * cell;
            let size = Size::new(px(cell.min(w - x)), px(cell.min(h - y)));
            let origin = point(rect.origin.x + px(x), rect.origin.y + px(y));
            window.paint_quad(fill(Bounds::new(origin, size), light));
        }
    }
}

pub(super) fn paint_dots(window: &mut Window, bounds: Bounds<Pixels>, camera: Camera, color: Rgba) {
    window.paint_disjoint_solid_quads(&grid_dots(bounds, camera), color);
}

/// Double the spacing as needed so each coarser grid keeps a subset of the same dots.
fn grid_dots(bounds: Bounds<Pixels>, camera: Camera) -> Vec<gedk::platform::Rect> {
    const MAX_DOTS: usize = 24_000;
    let camera = camera.sanitized();
    let mut step = canvas::GRID_STEP * camera.zoom;
    let (cols, rows) = loop {
        // Allow a dot just beyond each edge, independently of pan.
        let cols = (bounds.size.width.0 / step).ceil() as usize + 2;
        let rows = (bounds.size.height.0 / step).ceil() as usize + 2;
        if step >= 8.0 && cols * rows <= MAX_DOTS {
            break (cols, rows);
        }
        step *= 2.0;
    };
    let base_x = bounds.origin.x.0 + camera.pan_x.rem_euclid(step) - step - 1.0;
    let base_y = bounds.origin.y.0 + camera.pan_y.rem_euclid(step) - step - 1.0;
    let mut rects = Vec::with_capacity(cols * rows);
    for gy in 0..rows {
        let sy = base_y + gy as f32 * step;
        for gx in 0..cols {
            let sx = base_x + gx as f32 * step;
            rects.push(gedk::platform::Rect::new(sx, sy, 2.0, 2.0));
        }
    }
    rects
}

pub(super) fn paint_outline(
    window: &mut Window,
    origin: Point<Pixels>,
    rect: ScreenRect,
    color: Rgba,
) {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    let t = 1.0;
    let bars = [
        (rect.x, rect.y, rect.w, t),
        (rect.x, rect.bottom() - t, rect.w, t),
        (rect.x, rect.y, t, rect.h),
        (rect.right() - t, rect.y, t, rect.h),
    ];
    for (x, y, w, h) in bars {
        window.paint_quad(fill(
            Bounds::new(
                point(origin.x + px(x), origin.y + px(y)),
                Size::new(px(w.max(t)), px(h.max(t))),
            ),
            color,
        ));
    }
}

fn paint_marquee(
    window: &mut Window,
    origin: Point<Pixels>,
    marquee: ScreenRect,
    stroke: Rgba,
    fill_color: Rgba,
) {
    if marquee.w <= 0.0 || marquee.h <= 0.0 {
        return;
    }
    let rect = Bounds::new(
        point(origin.x + px(marquee.x), origin.y + px(marquee.y)),
        Size::new(px(marquee.w), px(marquee.h)),
    );
    window.paint_quad(fill(rect, fill_color));
    let t = 1.0;
    let bars = [
        (marquee.x, marquee.y, marquee.w, t),
        (marquee.x, marquee.bottom() - t, marquee.w, t),
        (marquee.x, marquee.y, t, marquee.h),
        (marquee.right() - t, marquee.y, t, marquee.h),
    ];
    for (x, y, w, h) in bars {
        window.paint_quad(fill(
            Bounds::new(
                point(origin.x + px(x), origin.y + px(y)),
                Size::new(px(w.max(t)), px(h.max(t))),
            ),
            stroke,
        ));
    }
}

/// Paints four accent corner brackets outside `outer` (2 px thick, 10 px arms, 6 px off).
/// Dotted ones mark a view that a change would reach, which is not the one being edited.
fn paint_brackets(
    window: &mut Window,
    origin: Point<Pixels>,
    outer: ScreenRect,
    dotted: bool,
    color: Rgba,
) {
    let x0 = origin.x.0 + outer.x - BRACKET_OFFSET;
    let y0 = origin.y.0 + outer.y - BRACKET_OFFSET;
    let x1 = origin.x.0 + outer.right() + BRACKET_OFFSET;
    let y1 = origin.y.0 + outer.bottom() + BRACKET_OFFSET;
    let t = BRACKET_THICK;
    let a = BRACKET_ARM;

    let bars = [
        // Top-left
        (x0, y0, a, t),
        (x0, y0, t, a),
        // Top-right
        (x1 - a, y0, a, t),
        (x1 - t, y0, t, a),
        // Bottom-left
        (x0, y1 - t, a, t),
        (x0, y1 - a, t, a),
        // Bottom-right
        (x1 - a, y1 - t, a, t),
        (x1 - t, y1 - a, t, a),
    ];
    for (x, y, w, h) in bars {
        let mut quad = |x: f32, y: f32, w: f32, h: f32| {
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y)), Size::new(px(w), px(h))),
                color,
            ));
        };
        if dotted {
            for step in 0..(w.max(h) / (2. * t)) as usize {
                let at = step as f32 * 2. * t;
                let (dx, dy) = if w > h { (at, 0.) } else { (0., at) };
                quad(x + dx, y + dy, t, t);
            }
        } else {
            quad(x, y, w, h);
        }
    }
}

/// A compact app outline. Gallery images cover the static version as they decode.
/// Only an active wait requests animation frames.
pub(super) fn skeleton(p: DeskPalette, animate: bool) -> impl IntoElement {
    placeholder(p,animate,false)
}

fn placeholder(p: DeskPalette, animate: bool, audio: bool) -> impl IntoElement {
    canvas(move |bounds, window, _| {
        let sweep = if animate {
            Shimmer::new(window, bounds)
        } else {
            Shimmer::default()
        };
        let scale = (bounds.size.width.0 / 280.).min(bounds.size.height.0 / 138.);
        let left = bounds.origin.x.0 + (bounds.size.width.0 - 280. * scale) * 0.5;
        let top = bounds.origin.y.0 + (bounds.size.height.0 - 138. * scale) * 0.5;
        let mut block = |x: f32, y: f32, w: f32, h: f32, color: Rgba, opacity: f32| {
            sweep.paint(
                window,
                Bounds::from_xywh(left + x * scale, top + y * scale, w * scale, h * scale),
                px(0.),
                crate::ui::adw::alpha(color, opacity),
            );
        };
        if audio {
            block(0.,0.,280.,138.,p.ink,0.07);
            block(8.,8.,94.,49.,p.ground,0.92);
            for i in 0..27 {
                let h = 6.+(i%9) as f32 * 3.5;
                block(14.+i as f32*3.,32.-h/2.,2.,h,p.accent,0.65);
            }
            for i in 0..8 {
                let x = 114.+i as f32*20.;
                block(x,10.,3.,64.,p.ink,0.22);
                block(x-5.,18.+(i*13%43) as f32,13.,7.,p.ink,0.48);
            }
            for i in 0..21 {
                let x = 8.+i as f32*12.6;
                block(x,84.,11.,46.,p.ink,0.28);
            }
            for i in 0..20 {
                if !matches!(i%7,2|6) {block(15.+i as f32*12.6,84.,8.,27.,p.ground,0.95);}
            }
            return;
        }
        block(0., 0., 86., 10., p.ink, 0.25);
        block(240., 0., 40., 10., p.accent, 0.48);
        for i in 0..3 {
            let x = i as f32 * 96.;
            block(x, 24., 88., 78., p.ink, 0.11);
            block(x, 114., 72., 7., p.ink, 0.2);
            block(x, 130., 44., 7., p.ink, 0.13);
        }
    })
    .size_full()
}

fn loading(p: DeskPalette, width: f32, height: f32, label: &str, audio: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(20.))
        .when(width >= 200. && height >= 150., |d| {
            d.child(
                div()
                    .w(px((width * 0.58).min(320.)))
                    .h(px((height * 0.36).min(158.)))
                    .child(placeholder(p, true,audio)),
            )
        })
        .when(width < 200. || height < 150., |d| {
            d.flex_row().gap(px(6.)).child(ActivityPattern::Ring.decoration(px(14.), p.accent))
        })
        .child(css::text(TITLE_TY, p.ink, label.to_owned()).a11y_busy(true).a11y_live(true))
}

/// Computes the title bar's status mark color and one-line state phrase for the selected app.
pub(super) fn selected_frame_state(wb: &Workbench, p: DeskPalette) -> (Rgba, String, Rgba, String) {
    let view = wb.view();
    let building = view.build.running;
    let stopped = matches!(view.session.run, RunState::Stopped { .. });
    let failed = view.build.last.as_ref().is_some_and(|b| !b.ok);
    if building {
        let elapsed = view.build.started_at.map_or(0,|t| t.elapsed().as_secs());
        // Elapsed time belongs in the title, outside the live region.
        let body = match &view.build.unit {
            Some(unit) => format!("{} crates ready · {unit}", view.build.completed_units),
            None => "Preparing build".to_owned(),
        };
        (p.accent, format!("building · {} crates · {elapsed}s",view.build.completed_units), p.accent, body)
    } else if stopped {
        (
            p.error,
            "stopped".to_owned(),
            p.error,
            "Stopped. Shift+F5 restarts it.".to_owned(),
        )
    } else if failed {
        (
            p.error,
            "build failed".to_owned(),
            p.error,
            "Build failed. Problems shows what stopped it.".to_owned(),
        )
    } else if view.session.paused {
        (p.warn, "paused".to_owned(), p.warn, "Paused.".to_owned())
    } else if matches!(view.session.run, RunState::Running) {
        let fps = view.timing.fps(Instant::now());
        let phrase = if fps >= 0.5 {
            format!("{fps:.0} fps")
        } else {
            "running".to_owned()
        };
        (p.ok, phrase, p.ink_dim, "Running…".to_owned())
    } else {
        (
            p.ink_dim,
            "starting".to_owned(),
            p.ink_dim,
            "Starting…".to_owned(),
        )
    }
}

/// Fits a `pic_w × pic_h` preview image inside a `content_w × content_h` frame rect without
/// stretching or squashing it. When the image's aspect ratio matches the frame within integer
/// thumbnail-rounding tolerance (plus 1% zoom-rounding slack), it fills the frame edge-to-edge;
/// otherwise it is uniformly scaled and centered ("contain") inside the frame.
fn fit_picture_rect(
    content_w: f32,
    content_h: f32,
    pic_w: u32,
    pic_h: u32,
) -> (f32, f32, f32, f32) {
    if pic_w == 0 || pic_h == 0 || content_w <= 0.0 || content_h <= 0.0 {
        return (0.0, 0.0, content_w.max(0.0), content_h.max(0.0));
    }
    let iw = pic_w as f32;
    let ih = pic_h as f32;
    let content_ar = content_w / content_h;
    let min_ar = ((iw - 0.5).max(0.5) / (ih + 0.5)) * 0.99;
    let max_ar = ((iw + 0.5) / (ih - 0.5).max(0.5)) * 1.01;
    if content_ar >= min_ar && content_ar <= max_ar {
        return (0.0, 0.0, content_w, content_h);
    }
    let scale = (content_w / iw).min(content_h / ih);
    let fit_w = iw * scale;
    let fit_h = ih * scale;
    (
        (content_w - fit_w) * 0.5,
        (content_h - fit_h) * 0.5,
        fit_w,
        fit_h,
    )
}

fn render_frame(
    wb: &Workbench,
    frame: &FrameRecord,
    rects: FrameScreenRects,
    is_selected: bool,
    in_selection: bool,
    held_pic: Option<Arc<crate::workbench::host::RgbaFrame>>,
    p: DeskPalette,
    cx: &mut Context<Workbench>,
) -> AnyElement {
    let compact_title = rects.title_bar.h < 14.0;
    let view = wb.view();
    let key = frame.key();
    let title = wb.title_of(&key);
    // How a declared view stands in the agent's work. `Ready` leaves the word to what it runs.
    let app_state = wb.view_spec(&key).map(|spec| wb.view_state(spec, cx));
    let told = app_state.filter(|s| {
        !matches!(s, ViewState::Ready | ViewState::Updating) && !(is_selected && *s == ViewState::Failed)
    });
    let building = (is_selected && view.build.running) || told == Some(ViewState::Building);
    let stopped = is_selected && matches!(view.session.run, RunState::Stopped { .. });

    let (mark_color, state_phrase, state_color, empty_status) = if is_selected {
        selected_frame_state(wb, p)
    } else if compact_title && rects.content.w < 120.0 {
        (p.ink_muted, String::new(), p.ink_muted, String::new())
    } else {
        (
            p.ink_muted,
            "held".to_owned(),
            p.ink_muted,
            "Click to run.".to_owned(),
        )
    };

    let (mark_color, state_phrase, state_color) = match (told, app_state) {
        (Some(state), _) => {
            let color = chat_view::state_color(state, p);
            (color, state.label().to_owned(), color)
        }
        (None, Some(state)) if !is_selected => (
            chat_view::state_color(state, p),
            state.label().to_owned(),
            p.ink_muted,
        ),
        _ => (mark_color, state_phrase, state_color),
    };
    let empty_status = match app_state {
        Some(ViewState::Updating) if !is_selected => "Building…".to_owned(),
        Some(ViewState::Failed) if !is_selected => "This view did not build.".to_owned(),
        _ => empty_status,
    };
    // On an app's own canvas a held picture is the view, not a stand-in for it.
    let rest = if app_state.is_some() { 1.0 } else { 0.85 };

    let (picture, pic_dims, opacity) = if is_selected {
        if let Some(src) = surface::image_source().filter(|_| wb.has_live_core()) {
            let dims = surface::current().map(|f| (f.width, f.height));
            (Some(src), dims, if stopped { 0.4 } else { 1.0 })
        } else if let Some(held) = held_pic {
            let dims = (held.width, held.height);
            (
                Some(ImageSource::Rgba {
                    width: held.width,
                    height: held.height,
                    pixels: std::sync::Arc::clone(&held.pixels),
                }),
                Some(dims),
                0.4,
            )
        } else {
            (None, None, 1.0)
        }
    } else if let Some(held) = held_pic {
        let dims = (held.width, held.height);
        (
            Some(ImageSource::Rgba {
                width: held.width,
                height: held.height,
                pixels: std::sync::Arc::clone(&held.pixels),
            }),
            Some(dims),
            rest,
        )
    } else {
        (None, None, rest)
    };

    let title_bar = if compact_title {
        div()
            .h(px(rects.title_bar.h))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .bg(if is_selected { p.surface } else { p.rail })
            .border_b_1()
            .border_color(p.border)
            .cursor(gedk::platform::CursorShape::Move)
            .child(div().w(px(6.0)).h_full().bg(mark_color))
    } else {
        let beam_badge = if rects.title_bar.w >= 260.0 {
            wb.beam_snapshot_for(&frame.key())
                .and_then(|snap| match snap.state {
                    crate::workbench::beam::BeamNodeState::Running { pid, .. } => {
                        Some((format!("BEAM:{pid}"), p.ok))
                    }
                    crate::workbench::beam::BeamNodeState::Compiling { .. }
                    | crate::workbench::beam::BeamNodeState::Exporting => {
                        Some(("BEAM:compiling".to_owned(), p.warn))
                    }
                    _ => None,
                })
        } else {
            None
        };
        div()
            .h(px(rects.title_bar.h))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .cursor(gedk::platform::CursorShape::Move)
            .child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .rounded(px(3.0))
                    .flex_shrink_0()
                    .bg(mark_color),
            )
            .child(div().flex_1().min_w(px(0.0)).child(css::ellipsized(
                TITLE_TY.bold(),
                if is_selected || app_state.is_some() {
                    p.ink
                } else {
                    p.ink_dim
                },
                title.clone(),
            )))
            .when_some(beam_badge, |d, (label, color)| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .bg(p.rail)
                        .border_1()
                        .border_color(color)
                        .child(css::line(STATE_TY, color, label)),
                )
            })
            .when(rects.title_bar.w >= 380.0 && app_state.is_none(), |d| {
                let node_badge = crate::workbench::node_bus::node_name(&key.slug());
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .bg(p.rail)
                        .border_1()
                        .border_color(p.border)
                        .child(css::line(STATE_TY, p.ink_muted, node_badge)),
                )
            })
            .when(rects.title_bar.w >= 160.0, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .child(css::line(STATE_TY, state_color, state_phrase)),
                )
            })
    };

    let fit_rect =
        pic_dims.map(|(pw, ph)| fit_picture_rect(rects.content.w, rects.content.h, pw, ph));
    let letterboxed = fit_rect.is_some_and(|(x, y, _, _)| x > 0.0 || y > 0.0);

    let mut content = div()
        .relative()
        .w(px(rects.content.w))
        .h(px(rects.content.h))
        .when(!is_selected || picture.is_none() || letterboxed, |d| {
            d.bg(p.rail)
        })
        .when(is_selected && (opacity < 1. || letterboxed), |d| {
            d.bg(rgb(0x101216))
        })
        .overflow_hidden();

    if let Some(src) = picture {
        let image =
            if let Some((x, y, w, h)) = fit_rect.filter(|(x, y, _, _)| *x > 0.0 || *y > 0.0) {
                img(src)
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .opacity(opacity)
            } else {
                img(src).w_full().h_full().opacity(opacity)
            };
        content = content.child(image);
    } else if rects.content.w >= 120.0 {
        let starting = is_selected
            && !view.session.paused
            && matches!(view.session.run, RunState::Empty | RunState::Starting)
            && view.build.last.as_ref().is_none_or(|b| b.ok);
        let status = if building || starting {
            loading(p, rects.content.w, rects.content.h, &empty_status, matches!(frame.release_target,Some(canvas::ReleaseTarget::AudioPlugin{..})))
        } else {
            css::text(TITLE_TY, p.ink_dim, empty_status)
        };
        content = content.child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.0))
                .child(status),
        );
    }

    if let Some(pick) = wb
        .context_menu
        .as_ref()
        .filter(|m| frame.is(&m.key))
        .and_then(|m| m.pick.as_ref())
    {
        if let Some(hit) = &pick.hit {
            let [x, y, w, h] = hit.bounds;
            let sx = rects.content.w / pick.size.0 as f32;
            let sy = rects.content.h / pick.size.1 as f32;
            content = content.child(
                div()
                    .absolute()
                    .left(px(x * sx))
                    .top(px(y * sy))
                    .w(px(w * sx))
                    .h(px(h * sy))
                    .border_2()
                    .border_color(p.accent),
            );
        }
    }

    if is_selected && !building && view.build.last.as_ref().is_some_and(|b| !b.ok) && rects.content.w >= 135. {
        content = content.child(div().absolute().bottom(px(6.)).left(px(6.)).flex()
            .when(rects.content.w < 270., |d|d.flex_col()).gap(px(6.)).bg(p.rail).p(px(6.)).occlude()
            .on_mouse_down(MouseButton::Left,|_,win,_|win.stop_propagation())
            .child(ghost_button("frame-problems","Open Problems","Open Problems",p,cx.listener(|this:&mut Workbench,_,win,cx|{
                this.rail.tab=super::RailTab::Problems;
                this.show_tools(win);
                cx.notify();
            })))
            .child(ghost_button("frame-ask","Fix with agent","Fix with agent",p,cx.listener(|this:&mut Workbench,_,win,cx|{
                this.ask_about_build(win,cx);
            }))));
    }
    if building {
        content = content.child(
            div()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w_full()
                .h(px(2.0))
                .bg(p.accent),
        );
    }

    let mut outer = div()
        .id(format!("workbench-frame-{}", key.slug()))
        .absolute()
        .left(px(rects.outer.x))
        .top(px(rects.outer.y))
        .w(px(rects.outer.w))
        .h(px(rects.outer.h))
        .flex()
        .flex_col()
        .border_1()
        .border_color(match (in_selection, app_state) {
            (true, Some(_)) => p.accent,
            (true, None) => p.border_strong,
            (false, _) => p.border,
        })
        .overflow_hidden()
        .a11y_role(AccessibilityRole::Region)
        .a11y_name(match app_state {
            Some(_) => format!("{title} view"),
            None => format!("{title} frame"),
        })
        .a11y_selected(in_selection)
        .child(title_bar)
        .child(content);

    if is_selected {
        let weak_focus = cx.weak_entity();
        let weak_blur = cx.weak_entity();
        outer = outer
            .track_focus(&wb.frame_focus)
            .capture_key_down(
                cx.listener(|this: &mut Workbench, ev: &KeyDownEvent, win, cx| {
                    this.frame_key_down(ev, win, cx)
                }),
            )
            .on_key_up(
                cx.listener(|this: &mut Workbench, ev: &KeyUpEvent, win, _| {
                    this.frame_key_up(ev, win)
                }),
            )
            .on_text_input(
                cx.listener(|this: &mut Workbench, ev: &TextInputEvent, _, _| {
                    this.frame_text_typed(ev)
                }),
            )
            .on_focus(move |_, app| {
                if let Some(this) = weak_focus.upgrade() {
                    let _ = app.try_update_entity(&this, |wb, _| wb.frame_focus_changed(true));
                }
            })
            .on_blur(move |_, app| {
                if let Some(this) = weak_blur.upgrade() {
                    let _ = app.try_update_entity(&this, |wb, _| wb.frame_focus_changed(false));
                }
            });
    }

    outer.into_any_element()
}

/// Draws a view that is planned but not built: what it will be for, so the plan can be read,
/// and corrected, on the canvas.
fn render_planned(
    wb: &Workbench,
    frame: &FrameRecord,
    spec: &ViewSpec,
    rects: FrameScreenRects,
    is_selected: bool,
    p: DeskPalette,
    cx: &App,
) -> AnyElement {
    let state = wb.view_state(spec, cx);
    let color = chat_view::state_color(state, p);
    let wide = rects.content.w >= 180.0;
    let title_bar = div()
        .h(px(rects.title_bar.h))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(8.0))
        .border_b_1()
        .border_dashed()
        .border_color(p.border_strong)
        .cursor(gedk::platform::CursorShape::Move)
        .when(rects.title_bar.h >= 14.0, |d| {
            d.child(div().flex_1().min_w(px(0.0)).child(css::ellipsized(
                TITLE_TY.bold(),
                p.ink,
                spec.title.clone(),
            )))
            .when(wide, |d| {
                d.child(css::line(STATE_TY, color, state.label()).flex_shrink_0())
            })
        });
    let mut body = div()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(9.0))
        .p(px(14.0));
    if wide {
        body = body.when(!spec.purpose.is_empty(), |d| {
            d.child(css::text(BODY_TY, p.ink, spec.purpose.clone()))
        });
        // The details need room; below this only the purpose reads.
        if rects.content.w >= 260.0 && rects.content.h >= 170.0 {
            for (name, value) in [
                ("When", &spec.when),
                ("Shows", &spec.shows),
                ("Leaves out", &spec.leaves_out),
            ] {
                if !value.is_empty() {
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .child(css::line(SMALL_TY.bold(), p.ink_muted, name))
                            .child(css::text(SMALL_TY, p.ink_dim, value.clone())),
                    );
                }
            }
        }
    }
    div()
        .id(format!("workbench-frame-{}", frame.key().slug()))
        .absolute()
        .left(px(rects.outer.x))
        .top(px(rects.outer.y))
        .w(px(rects.outer.w))
        .h(px(rects.outer.h))
        .flex()
        .flex_col()
        .bg(crate::ui::adw::alpha(p.surface, 0.72))
        .border_1()
        .border_dashed()
        .border_color(if is_selected { p.accent } else { p.ink_dim })
        .overflow_hidden()
        .a11y_role(AccessibilityRole::Region)
        .a11y_name(format!("{} view, planned", spec.title))
        .child(title_bar)
        .when(state == ViewState::Building, |d| {
            d.child(div().flex_shrink_0().w_full().h(px(2.0)).bg(p.accent))
        })
        .child(body)
        .into_any_element()
}

fn ghost_button(
    id: &'static str,
    name: &'static str,
    label: &'static str,
    p: DeskPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    css::press(id, name, on_click)
        .border_1()
        .border_color(p.border_strong)
        .px(px(10.0))
        .py(px(4.0))
        .flex_shrink_0()
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.border_color(p.accent))
        .child(css::line(SMALL_TY, p.accent, label))
}

fn render_ghost(
    wb: &Workbench,
    rects: FrameScreenRects,
    p: DeskPalette,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    let ghost = wb.shown_ghost()?;
    let chat_open = wb.chat.open;
    let controller = ghost.controller.read(cx);
    let unsent = controller.thread_id().is_none()
        && matches!(controller.status(), FixHereThreadState::Error(_));
    let (state, body_copy, busy) = match (ghost.phase, controller.status()) {
        (_, _) if unsent => (
            "not sent",
            "Couldn’t send your brief. Check T3 Code, then retry in Chat.",
            false,
        ),
        (GhostPhase::FinishedEmpty, FixHereThreadState::Error(_)) => {
            ("error", "The build failed. Check Chat for details.", false)
        }
        (GhostPhase::FinishedEmpty, FixHereThreadState::Stopped) => (
            "stopped",
            "Build stopped. Send a message in Chat to continue.",
            false,
        ),
        (GhostPhase::FinishedEmpty, _) => ("no app", GHOST_EMPTY_COPY, false),
        (_, FixHereThreadState::WaitingForInput) => {
            ("waiting", "Reply in Chat to continue.", false)
        }
        (_, FixHereThreadState::Sending) => ("sending", "Sending your brief…", true),
        (_, FixHereThreadState::WaitingOnTasks) => {
            ("waiting", "Waiting on background tasks…", true)
        }
        (
            _,
            FixHereThreadState::Completed
            | FixHereThreadState::Stopped
            | FixHereThreadState::Error(_),
        ) => ("checking", "Checking the workspace for your app…", true),
        _ => ("building", "Building your app…", true),
    };
    let state_phrase = match controller.run_elapsed_label() {
        Some(t) if busy => format!("{state} · {t}"),
        _ => state.to_owned(),
    };
    let heading = format!("{} · {}",wb.chat.release.map_or("App preview", |r| r.summary()),super::chat_view::DESIGNS[wb.chat.design].name);
    let status = if busy {
        loading(p, rects.content.w, rects.content.h, body_copy,matches!(wb.chat.release,Some(canvas::ReleaseTarget::AudioPlugin{..})))
    } else {
        css::text(TITLE_TY, p.ink_dim, body_copy).a11y_live(true)
    };

    let title_bar = div()
        .h(px(rects.title_bar.h))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(8.0))
        .border_b_1()
        .border_dashed()
        .border_color(p.border_strong)
        .child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .rounded(px(3.0))
                .flex_shrink_0()
                .bg(p.accent),
        )
        .child(div().flex_1().min_w(px(0.0)).child(css::ellipsized(
            TITLE_TY.bold(),
            p.ink,
            heading,
        )))
        .child(
            div()
                .flex_shrink_0()
                .child(css::line(STATE_TY, p.ink_dim, state_phrase)),
        );

    let mut body = div()
        .flex_1()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .px(px(16.0))
        .child(status);

    match ghost.phase {
        GhostPhase::Building if !chat_open => {
            body = body.child(ghost_button(
                "workbench-ghost-open",
                "Open T3 Code thread",
                "Open thread",
                p,
                cx.listener(|this: &mut Workbench, _, win, cx| {
                    this.focus_chat(win, cx);
                    cx.notify();
                }),
            ));
        }
        GhostPhase::FinishedEmpty => {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(ghost_button(
                        "workbench-ghost-reopen",
                        if unsent {
                            "T3 Code setup"
                        } else {
                            "Reopen thread"
                        },
                        if unsent {
                            "T3 Code setup"
                        } else {
                            "Reopen thread"
                        },
                        p,
                        cx.listener(move |this: &mut Workbench, _, win, cx| {
                            if unsent {
                                this.show_welcome(cx);
                                this.focus.focus(win, cx.app_mut());
                            } else {
                                this.focus_chat(win, cx);
                            }
                        }),
                    ))
                    .child(ghost_button(
                        "workbench-ghost-dismiss",
                        "Dismiss",
                        "Dismiss",
                        p,
                        cx.listener(|this: &mut Workbench, _, _, cx| {
                            this.discard_build();
                            cx.notify();
                        }),
                    )),
            );
        }
        _ => {}
    }

    Some(
        div()
            .id("workbench-ghost-frame")
            .absolute()
            .left(px(rects.outer.x))
            .top(px(rects.outer.y))
            .w(px(rects.outer.w))
            .h(px(rects.outer.h))
            .flex()
            .flex_col()
            .bg(crate::ui::adw::alpha(p.surface, 0.72))
            .border_1()
            .border_dashed()
            .border_color(p.ink_dim)
            .overflow_hidden()
            .a11y_role(AccessibilityRole::Region)
            .a11y_name("Pending app")
            .child(title_bar)
            .child(body)
            .into_any_element(),
    )
}

fn render_empty_menu(
    wb: &Workbench,
    p: DeskPalette,
    window: &Window,
    cx: &mut Context<Workbench>,
) -> Vec<AnyElement> {
    let Some(position) = wb.empty_menu else {
        return Vec::new();
    };
    let viewport = window.viewport_size();
    let x = position.x.0.min((viewport.width.0 - 220.0).max(0.0));
    let y = position.y.0.min((viewport.height.0 - 120.0).max(0.0));
    let item = |id: &'static str,
                label: &'static str,
                action: fn(&mut Workbench, &mut Window, &mut Context<Workbench>)| {
        css::press(
            id,
            label,
            cx.listener(move |this: &mut Workbench, _, win, cx| {
                this.empty_menu = None;
                action(this, win, cx);
                cx.notify();
            }),
        )
        .a11y_role(AccessibilityRole::MenuItem)
        .px(px(10.0))
        .py(px(5.0))
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.bg(p.surface_hover))
        .child(css::line(TITLE_TY, p.ink, label))
    };
    // Only offer actions that can act: with no frames on the canvas, Select all and the
    // Fit commands silently do nothing, so offer the two ways to get a first frame instead.
    let has_frames = !wb.visible_frame_refs().is_empty();
    let has_selection = !wb.canvas.selection_keys().is_empty();
    let mut menu = div()
        .id("workbench-empty-context-menu")
        .w(px(210.0))
        .py(px(4.0))
        .flex()
        .flex_col()
        .bg(p.surface)
        .border_1()
        .border_color(p.border_strong)
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, win, _| win.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, win, _| win.stop_propagation())
        .a11y_role(AccessibilityRole::Menu);
    if has_frames {
        menu = menu
            .child(item(
                "workbench-empty-select-all",
                "Select all",
                |this, _, _| this.select_all_visible(),
            ))
            .child(item("workbench-empty-fit-all", "Fit all", |this, _, _| {
                this.fit_all()
            }));
        if has_selection {
            menu = menu.child(item(
                "workbench-empty-fit-selection",
                "Fit selection",
                |this, _, _| this.fit_selection(),
            ));
        }
    } else {
        menu = menu
            .child(item(
                "workbench-empty-open-chat",
                "Open Chat",
                |this, win, cx| this.focus_chat(win, cx),
            ))
            .child(item(
                "workbench-empty-import-folder",
                "Import folder",
                |this, win, cx| this.open_import_popover(win, cx),
            ));
    }
    let menu = menu;
    let backdrop = div()
        .id("workbench-empty-context-backdrop")
        .w(viewport.width)
        .h(viewport.height)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this: &mut Workbench, _, win, cx| {
                this.empty_menu = None;
                win.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this: &mut Workbench, _, win, cx| {
                this.empty_menu = None;
                win.stop_propagation();
                cx.notify();
            }),
        );
    vec![
        deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
            .with_priority(1)
            .into_any_element(),
        deferred(anchored().position(point(px(x), px(y))).child(menu))
            .with_priority(2)
            .into_any_element(),
    ]
}

fn render_context_menu(
    wb: &Workbench,
    p: DeskPalette,
    window: &Window,
    cx: &mut Context<Workbench>,
) -> Vec<AnyElement> {
    if wb.context_menu.is_none() {
        return render_empty_menu(wb, p, window, cx);
    }
    let Some(ctx) = wb.context_menu.as_ref() else {
        return Vec::new();
    };
    let viewport = window.viewport_size();
    let key_ask = ctx.key.clone();
    let key_remove = ctx.key.clone();
    let remove_count = if wb.canvas.is_in_selection(&ctx.key) {
        wb.canvas.selection_keys().len().max(1)
    } else {
        1
    };
    let remove_label = if remove_count > 1 {
        format!("Take {remove_count} frames off the canvas")
    } else {
        "Remove from canvas".to_owned()
    };
    let is_selected = wb.canvas.selected.as_ref() == Some(&ctx.key);
    let error_count = if is_selected {
        wb.view()
            .diagnostics
            .iter()
            .filter(|d| d.level == crate::workbench::cargo_json::Level::Error)
            .count()
    } else {
        0
    };
    let target = wb.projects.find_target(&ctx.key).map(|(_,_,t)| t);
    let sandbox = target.is_some_and(|t|matches!(t.tier,crate::workbench::project::Tier::Sandbox{..}));
    let folder = target.and_then(|t|t.manifest.parent()).unwrap_or(&ctx.key.workspace).to_owned();
    let key_size = ctx.key.clone();
    let key_duplicate = ctx.key.clone();
    let label = ctx.pick.as_ref().map(|pick| match &pick.hit {
        Some(hit) => match hit.name.as_deref() {
            Some(name) => format!("{} · {name}", hit.role),
            None => hit.role.clone(),
        },
        None => format!("{} · {:.0}, {:.0}", wb.title_of(&ctx.key), pick.at.0, pick.at.1),
    });
    let est_height = 208.0
        + if remove_count > 1 { 98. } else { 0. }
        + if label.is_some() { 54.0 } else { 0.0 }
        + if error_count > 0 { 28.0 } else { 0.0 };
    let x = ctx.position.x.0.min((viewport.width.0 - 270.0).max(0.0));
    // Leave the picked control visible. Keep the menu stationary as the worker
    // replaces the coordinate label with a semantic name.
    let offset = if ctx.pick.is_some() { 32.0 } else { 0.0 };
    let below = ctx.position.y.0 + offset;
    let y = if below + est_height <= viewport.height.0 {
        below
    } else {
        (ctx.position.y.0 - offset - est_height).max(0.0)
    };

    let mut menu = div()
        .id("workbench-frame-context-menu")
        .w(px(260.0))
        .max_h(px(viewport.height.0 - 8.))
        .overflow_y_scroll()
        .py(px(4.0))
        .flex()
        .flex_col()
        .bg(p.surface)
        .border_1()
        .border_color(p.border_strong)
        .occlude()
        // Stop MouseDown from bubbling to workbench-canvas, which clears self.context_menu
        // on press and would unmount these items before MouseUp/on_click can fire.
        .on_mouse_down(MouseButton::Left, |_, win, _| win.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, win, _| win.stop_propagation())
        .a11y_role(AccessibilityRole::Menu)
        .when(remove_count > 1, |d| {
            d.child(super::canvas_tools::menu_actions(remove_count, p, cx))
        })
        .when_some(label, |d, label| {
            d.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_color(p.accent)
                    .text_size(px(12.0))
                    .child(TextElement::new(label).truncate()),
            )
        })
        .child(
            css::press(
                "workbench-ctx-ask",
                "Fix right here…",
                cx.listener(move |this: &mut Workbench, _, win, cx| {
                    let pick = this.context_menu.take().and_then(|menu| menu.pick);
                    this.ask_about_frame(&key_ask, pick, win, cx);
                    cx.notify();
                }),
            )
            .a11y_role(AccessibilityRole::MenuItem)
            .px(px(10.0))
            .py(px(5.0))
            .hover(move |s| s.bg(p.surface_hover))
            .focus(move |s| s.bg(p.surface_hover))
            .child(css::line(TITLE_TY, p.ink, "Fix right here…")),
        );

    if error_count > 0 {
        let label = format!(
            "Fix {} build {}…",
            error_count,
            if error_count == 1 { "error" } else { "errors" }
        );
        menu = menu.child(
            css::press(
                "workbench-ctx-fix-errors",
                label.clone(),
                cx.listener(|this: &mut Workbench, _, win, cx| {
                    this.context_menu = None;
                    this.ask_about_build(win, cx);
                    cx.notify();
                }),
            )
            .a11y_role(AccessibilityRole::MenuItem)
            .px(px(10.0))
            .py(px(5.0))
            .hover(move |s| s.bg(p.surface_hover))
            .focus(move |s| s.bg(p.surface_hover))
            .child(css::line(TITLE_TY, p.error, label)),
        );
    }

    let menu = menu.child(
        div()
            .mt(px(4.0))
            .pt(px(4.0))
            .border_t_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .when(sandbox, |d| d.child(
                ghost_button("frame-size","Fit frame to app size","Fit frame to app size",p,
                    cx.listener(move |wb:&mut Workbench,_,_,cx|{
                        wb.context_menu = None;
                        wb.select_app(key_size.clone(),false);
                        let dims = wb.view().session.module.as_ref().filter(|_|wb.opened.as_ref()==Some(&key_size)).and_then(|m|m.app_size);
                        wb.update_selected_frame(|f| {
                            let (w,h) = dims.unwrap_or_else(||f.preset.fixed_dims());
                            f.preset = Preset::App(w,h).normalized_fixed();
                        });
                        wb.fit_selection();
                        cx.notify();
                    })).a11y_role(AccessibilityRole::MenuItem)))
            .child(ghost_button("frame-folder","Open folder","Open folder",p,
                cx.listener(move |wb:&mut Workbench,_,_,cx|{
                    wb.context_menu = None;
                    let folder = folder.clone();
                    std::thread::spawn(move ||{
                        let program = if cfg!(target_os="macos") {"open"} else {"xdg-open"};
                        if let Err(e) = std::process::Command::new(program).arg(folder).status() {
                            eprintln!("Workbench could not open folder: {e}");
                        }
                    });
                    cx.notify();
                })).a11y_role(AccessibilityRole::MenuItem))
            .when(sandbox, |d| d.child(ghost_button("frame-duplicate","Duplicate","Duplicate",p,
                cx.listener(move |wb:&mut Workbench,_,_,cx|{
                    wb.context_menu = None;
                    wb.duplicate_frame(&key_duplicate);
                    cx.notify();
                })).a11y_role(AccessibilityRole::MenuItem)))
            .child(
                css::press(
                    "workbench-ctx-remove",
                    remove_label.clone(),
                    cx.listener(move |this: &mut Workbench, _, _, cx| {
                        this.context_menu = None;
                        if remove_count > 1 {
                            this.remove_selection_from_canvas();
                        } else {
                            this.remove_frame_from_canvas(&key_remove);
                        }
                        cx.notify();
                    }),
                )
                .a11y_role(AccessibilityRole::MenuItem)
                .px(px(10.0))
                .py(px(5.0))
                .hover(move |s| s.bg(p.surface_hover))
                .focus(move |s| s.bg(p.surface_hover))
                .child(css::line(TITLE_TY, p.ink, remove_label)),
            ),
    );

    let menu = menu.when(is_selected && ctx.pick.is_some(), |d| {
        d.child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(p.border)
                .child(css::line(
                    SMALL_TY,
                    p.ink_dim,
                    "Shift + right-click for app menu",
                )),
        )
    });
    let backdrop = div()
        .id("workbench-frame-context-backdrop")
        .w(viewport.width)
        .h(viewport.height)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this: &mut Workbench, _, win, cx| {
                this.context_menu = None;
                this.empty_menu = None;
                win.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this: &mut Workbench, _, win, cx| {
                this.context_menu = None;
                this.empty_menu = None;
                win.stop_propagation();
                cx.notify();
            }),
        )
        .on_click(|_, win, _| {
            win.stop_propagation();
        });

    vec![
        deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
            .with_priority(1)
            .into_any_element(),
        deferred(anchored().position(point(px(x), px(y))).child(menu))
            .with_priority(2)
            .into_any_element(),
    ]
}

/// Returns the arrows between the views of the app being shown.
fn view_links(wb: &Workbench, camera: Camera) -> Vec<Link> {
    let Some(plan) = wb.current_plan() else {
        return Vec::new();
    };
    let frames = wb.visible_frame_refs();
    let outer = |id: &str| {
        let f = frames.iter().find(|f| f.view.as_deref() == Some(id))?;
        Some(canvas::frame_screen_rects(f.x, f.y, f.preset, camera).outer)
    };
    let mut links = Vec::new();
    for view in &plan.views {
        for link in &view.opens {
            let (Some(from), Some(to)) = (outer(&view.id), outer(&link.view)) else {
                continue;
            };
            let planned = view.panel.is_none()
                || plan.view(&link.view).is_none_or(|v| v.panel.is_none());
            links.extend(Link::between(from, to, link.label.clone(), planned));
        }
    }
    links
}

fn render_link_label(link: &Link, p: DeskPalette) -> AnyElement {
    const H: f32 = 18.0;
    // Mono text is close enough to one width per character to center it without measuring.
    let wide = link.label.chars().count() as f32 * STATE_TY.mono_advance() + 10.0;
    let w = wide.min(link.room - 12.0);
    div()
        .absolute()
        .left(px(link.label_at.0 - w * 0.5))
        .top(px(link.label_at.1 - H * 0.5))
        .w(px(w))
        .h(px(H))
        .px(px(3.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(p.ground)
        .child(css::ellipsized(
            STATE_TY,
            if link.planned { p.ink_muted } else { p.ink_dim },
            link.label.clone(),
        ))
        .into_any_element()
}

/// Draws the Workbench canvas (or the unsupported platform notice).
pub(super) fn render(
    wb: &mut Workbench,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) -> AnyElement {
    let p = palette(window, cx);
    if !wb.supported {
        return super::projects::render_message(
            "The Workbench runs on Linux and macOS.".to_owned(),
            None,
            None,
            p,
            cx,
        );
    }

    if !wb.lazy_limits_configured {
        window.set_lazy_image_cache_limits(
            super::LAZY_IMAGE_MAX_ENTRIES,
            super::LAZY_IMAGE_MAX_BYTES,
        );
        wb.lazy_limits_configured = true;
    }

    wb.scroll_drag_edges(window);
    let camera = wb.view_camera();
    let pane_size = wb.preview.pane.get();
    let vp = (pane_size.width.0, pane_size.height.0);
    let selected_key = wb.canvas.selected.clone();

    let mut frame_rects: Vec<(FrameRecord, FrameScreenRects, bool, bool)> = Vec::new();
    let mut checker_rects: Vec<ScreenRect> = Vec::new();
    // Each with whether it is dotted.
    let mut bracket_rects: Vec<(ScreenRect, bool)> = Vec::new();
    let mut hover_rect: Option<ScreenRect> = None;
    let mut union_rect: Option<ScreenRect> = None;
    let empty_canvas: bool;
    let affected = match (wb.chat.controller(), wb.current_plan()) {
        (Some(c), plan @ Some(_)) => chat::affected_views(c.read(cx), plan),
        _ => Vec::new(),
    };
    let links = if wb.chat.previewing() {
        Vec::new()
    } else {
        view_links(wb, camera)
    };

    // Unselected frames first, selected frames on top, primary last. Only clone frames that
    // intersect the viewport.
    {
        let visible = if wb.chat.previewing() {
            Vec::new()
        } else {
            wb.visible_frame_refs()
        };
        empty_canvas = visible.is_empty() && wb.shown_ghost().is_none();
        let mut selected_frames: Vec<&FrameRecord> = Vec::new();
        let mut primary_frame: Option<&FrameRecord> = None;
        for &frame in &visible {
            let key = frame.key();
            let is_primary = selected_key.as_ref() == Some(&key);
            let in_selection = wb.canvas.is_in_selection(&key);
            if is_primary {
                primary_frame = Some(frame);
                continue;
            }
            if in_selection {
                selected_frames.push(frame);
                continue;
            }
            let rects = canvas::frame_screen_rects(frame.x, frame.y, frame.preset, camera);
            if vp.0 > 0.0 && vp.1 > 0.0 && !rects.outer.intersects_viewport(vp, 32.0) {
                continue;
            }
            if frame.view.as_ref().is_some_and(|v| affected.contains(v)) {
                bracket_rects.push((rects.outer, true));
            }
            frame_rects.push((frame.clone(), rects, false, false));
        }
        for frame in selected_frames {
            let rects = canvas::frame_screen_rects(frame.x, frame.y, frame.preset, camera);
            if vp.0 <= 0.0 || vp.1 <= 0.0 || rects.outer.intersects_viewport(vp, 32.0) {
                bracket_rects.push((rects.outer, false));
                frame_rects.push((frame.clone(), rects, false, true));
            }
        }
        if let (Some(sel_key), Some(frame)) = (&selected_key, primary_frame) {
            let rects = canvas::frame_screen_rects(frame.x, frame.y, frame.preset, camera);
            if vp.0 <= 0.0 || vp.1 <= 0.0 || rects.outer.intersects_viewport(vp, 32.0) {
                if (surface::current().is_some() && wb.has_live_core())
                    || wb.has_held_picture(sel_key)
                {
                    checker_rects.push(rects.content);
                }
                bracket_rects.push((rects.outer, false));
                frame_rects.push((frame.clone(), rects, true, true));
            }
        }
        if !bracket_rects.is_empty() && wb.canvas.selection.len() >= 2 {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for r in visible
                .iter()
                .filter(|f| wb.canvas.is_in_selection(&f.key()))
                .map(|f| canvas::frame_screen_rects(f.x, f.y, f.preset, camera).outer)
            {
                min_x = min_x.min(r.x);
                min_y = min_y.min(r.y);
                max_x = max_x.max(r.right());
                max_y = max_y.max(r.bottom());
            }
            union_rect = Some(ScreenRect {
                x: min_x - 4.0,
                y: min_y - 4.0,
                w: (max_x - min_x) + 8.0,
                h: (max_y - min_y) + 8.0,
            });
        }
        if let Some(local) = wb.preview.canvas_pointer {
            if matches!(wb.preview.gesture, CanvasGesture::None) {
                if let CanvasHit::TitleBar(key) | CanvasHit::Content(key) = wb.hit_canvas(local) {
                    if !wb.canvas.is_in_selection(&key) {
                        if let Some(frame) = wb.canvas.frame(&key) {
                            hover_rect = Some(
                                canvas::frame_screen_rects(frame.x, frame.y, frame.preset, camera)
                                    .outer,
                            );
                        }
                    }
                }
            }
        }
    }

    let ghost_rects = wb
        .shown_ghost()
        .map(|g| {
            canvas::frame_screen_rects(g.pos.0, g.pos.1, wb.placeholder_preset(), camera)
        });
    if let Some(gr) = ghost_rects {
        bracket_rects.push((gr.outer, false));
    }

    let align_guides = wb.preview.align_guides.clone();
    let marquee_rect = match &wb.preview.gesture {
        CanvasGesture::Marquee {
            start_screen,
            current_screen,
            moved: true,
            ..
        } => Some(canvas::marquee_screen_rect(*start_screen, *current_screen)),
        _ => None,
    };

    let size_cell = Rc::clone(&wb.preview.pane);
    let bounds_cell = Rc::clone(&wb.preview.bounds);
    let dot_color = crate::ui::adw::alpha(p.ink_muted, 0.28);
    let (link_color, planned_color) = (p.ink_dim, p.ink_muted);
    let link_labels: Vec<AnyElement> = links
        .iter()
        .filter(|link| !link.label.is_empty() && link.room >= 40.0)
        .map(|link| render_link_label(link, p))
        .collect();
    let checker_colors = (crate::ui::adw::alpha(p.ink, 0.10), p.rail);

    let bg_canvas = canvas(move |bounds, window, _| {
        bounds_cell.set(Some(bounds));
        if size_cell.get() != bounds.size {
            size_cell.set(bounds.size);
            window.request_animation_frame();
        }
        window.with_content_mask(bounds, |win| {
            paint_dots(win, bounds, camera, dot_color);
            for cr in &checker_rects {
                let rect = Bounds::new(
                    point(bounds.origin.x + px(cr.x), bounds.origin.y + px(cr.y)),
                    Size::new(px(cr.w), px(cr.h)),
                );
                paint_checker(win, rect, checker_colors.0, checker_colors.1);
            }
            for link in &links {
                let color = if link.planned { planned_color } else { link_color };
                link.paint(win, bounds.origin, color);
            }
        });
    })
    .absolute()
    .left(px(0.0))
    .top(px(0.0))
    .size_full();

    let accent = p.accent;
    let hover_color = crate::ui::adw::alpha(p.accent, 0.7);
    let marquee_fill = crate::ui::adw::alpha(p.accent, 0.12);
    let brackets_canvas = canvas(move |bounds, window, _| {
        if bracket_rects.is_empty()
            && marquee_rect.is_none()
            && hover_rect.is_none()
            && union_rect.is_none()
            && align_guides.is_empty()
        {
            return;
        }
        window.with_content_mask(bounds, |win| {
            for (vertical, at) in &align_guides {
                let rect = if *vertical {
                    ScreenRect {
                        x: *at,
                        y: 0.0,
                        w: 1.0,
                        h: bounds.size.height.0,
                    }
                } else {
                    ScreenRect {
                        x: 0.0,
                        y: *at,
                        w: bounds.size.width.0,
                        h: 1.0,
                    }
                };
                paint_outline(win, bounds.origin, rect, accent);
            }
            if let Some(h) = hover_rect {
                paint_outline(win, bounds.origin, h, hover_color);
            }
            if let Some(u) = union_rect {
                paint_outline(win, bounds.origin, u, accent);
            }
            for (rect, dotted) in &bracket_rects {
                paint_brackets(win, bounds.origin, *rect, *dotted, accent);
            }
            if let Some(m) = marquee_rect {
                paint_marquee(win, bounds.origin, m, accent, marquee_fill);
            }
        });
    })
    .absolute()
    .left(px(0.0))
    .top(px(0.0))
    .size_full();

    let mut any_high_res_demanded = false;
    let mut resolved_pics: Vec<Option<Arc<crate::workbench::host::RgbaFrame>>> =
        Vec::with_capacity(frame_rects.len());
    for (frame, rects, _, _) in &frame_rects {
        let need_high_res = rects.content.w > canvas::HIGH_RES_MIN_SCREEN_W;
        any_high_res_demanded |= need_high_res;
        let pic = wb.pull_held_picture(&frame.key(), need_high_res);
        resolved_pics.push(pic);
    }
    wb.finish_picture_pull(any_high_res_demanded);

    let frame_elements: Vec<AnyElement> = frame_rects
        .iter()
        .zip(resolved_pics)
        .map(|((frame, rects, is_primary, in_selection), held_pic)| {
            let planned = wb.view_spec(&frame.key()).filter(|v| v.panel.is_none());
            match planned {
                Some(spec) => render_planned(wb, frame, spec, *rects, *in_selection, p, cx),
                None => render_frame(
                    wb,
                    frame,
                    *rects,
                    *is_primary,
                    *in_selection,
                    held_pic,
                    p,
                    cx,
                ),
            }
        })
        .collect();
    let ghost_el = ghost_rects.and_then(|gr| render_ghost(wb, gr, p, cx));
    let ctx_menu = render_context_menu(wb, p, window, cx);
    let (outlines, labels) = if wb.chat.previewing() {
        Default::default()
    } else {
        super::canvas_tools::sections(wb, vp, p, cx)
    };
    let canvas_overlays = if !wb.chat.previewing() {
        super::canvas_tools::render(wb, union_rect, vp, p, window, cx)
    } else {
        Vec::new()
    };

    div()
        .id("workbench-canvas")
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .bg(p.ground)
        .track_focus(&wb.canvas_focus)
        .a11y_role(AccessibilityRole::Region)
        .a11y_name("Workbench canvas")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this: &mut Workbench, ev: &MouseDownEvent, win, cx| {
                this.canvas_mouse_down(ev, win, cx)
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this: &mut Workbench, ev: &MouseDownEvent, win, cx| {
                this.canvas_mouse_down(ev, win, cx)
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(|this: &mut Workbench, ev: &MouseDownEvent, win, cx| {
                this.canvas_mouse_down(ev, win, cx)
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this: &mut Workbench, ev: &MouseUpEvent, win, cx| {
                this.canvas_mouse_up(ev, win, cx)
            }),
        )
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(|this: &mut Workbench, ev: &MouseUpEvent, win, cx| {
                this.canvas_mouse_up(ev, win, cx)
            }),
        )
        .on_mouse_up(
            MouseButton::Middle,
            cx.listener(|this: &mut Workbench, ev: &MouseUpEvent, win, cx| {
                this.canvas_mouse_up(ev, win, cx)
            }),
        )
        .on_mouse_move(
            cx.listener(|this: &mut Workbench, ev: &MouseMoveEvent, win, cx| {
                this.canvas_mouse_move(ev, win, cx)
            }),
        )
        .on_hover(cx.value_listener(|this: &mut Workbench, over: bool, _, _| {
            this.canvas_hover_changed(over)
        }))
        .on_scroll_wheel(
            cx.listener(|this: &mut Workbench, ev: &ScrollWheelEvent, win, cx| {
                this.canvas_scrolled(ev, win, cx)
            }),
        )
        .child(bg_canvas)
        .when(wb.chat.gallery.active, |d| {
            let gallery = d.child(wb.chat.gallery.render(p));
            // A study can be opened as a running instrument when its matching
            // audio frame is installed. Keep the brief and target in Chat.
            let Some((key, label)) = wb.instrument_for_study() else {
                return gallery;
            };
            gallery.child(
                super::chat_view::action(
                    "open-instrument",
                    label,
                    true,
                    true,
                    p,
                    cx.listener(move |wb, _, win, cx| {
                        wb.select_app(key.clone(), false);
                        wb.fit_selection();
                        wb.focus_canvas(win, cx);
                        wb.sync_open();
                        cx.notify();
                    }),
                )
                .absolute()
                .right(px(16.))
                .top(px(12.))
                .on_mouse_down(MouseButton::Left, |_, win, _| win.stop_propagation()),
            )
        })
        .when(empty_canvas && !wb.chat.gallery.active, |d| {
            let placeholder: AnyElement =
                if !wb.chat.previewing() && wb.projects.pending_name().is_some() {
                    loading(p, vp.0, vp.1, "Loading projects…",false).into_any_element()
                } else if let Some(reference) = wb.chat.canvas_reference(p, vp) {
                    reference.into_any_element()
                } else {
                    // Chat is closed, so the invitation itself must offer the way in.
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(14.0))
                        .child(css::text(BODY_TY, p.ink_dim, EMPTY_CANVAS_COPY))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .on_mouse_down(MouseButton::Left, |_, win, _| {
                                    win.stop_propagation()
                                })
                                .child(ghost_button(
                                    "workbench-empty-open-chat",
                                    "Open Chat",
                                    "Open Chat",
                                    p,
                                    cx.listener(|this: &mut Workbench, _, win, cx| {
                                        this.focus_chat(win, cx);
                                    }),
                                ))
                                .child(ghost_button(
                                    "workbench-empty-import",
                                    "Import folder",
                                    "Import folder",
                                    p,
                                    cx.listener(|this: &mut Workbench, _, win, cx| {
                                        this.open_import_popover(win, cx);
                                    }),
                                )),
                        )
                        .into_any_element()
                };
            d.child(
                div()
                    .id("workbench-empty-canvas")
                    .absolute()
                    .left(px(0.0))
                    .top(px(0.0))
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(24.0))
                    .child(placeholder),
            )
        })
        .children(outlines)
        .children(frame_elements)
        .children(labels)
        .children(link_labels)
        .when_some(ghost_el, |d, g| d.child(g))
        .child(brackets_canvas)
        .children(canvas_overlays)
        .children(ctx_menu)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, m: Modifiers) -> Keystroke {
        Keystroke::new(name, m)
    }

    #[test]
    fn grid_stays_visible_and_aligned_across_zoom_levels() {
        for (w, h) in [(1556., 990.), (3840., 2160.)] {
            let bounds = Bounds::new(point(px(0.), px(40.)), Size::new(px(w), px(h)));
            for zoom in [canvas::MIN_ZOOM, 0.49, 0.5, 0.51, 1., canvas::MAX_ZOOM] {
                let camera = Camera {
                    pan_x: -17.,
                    pan_y: 23.,
                    zoom,
                };
                let dots = grid_dots(bounds, camera);
                assert!(dots.len() <= 24_000);
                assert!(dots
                    .iter()
                    .any(|dot| dot.x > w / 2. && dot.y > h / 2. && dot.x < w && dot.y < h));
                let step = dots[1].x - dots[0].x;
                assert!(step >= 8.);
                if w == 1556. && zoom == 0.5 {
                    assert_eq!(step, 12.);
                }
                let x = (dots[0].x + 1. - camera.pan_x) / step;
                let y = (dots[0].y + 1. - bounds.origin.y.0 - camera.pan_y) / step;
                assert!((x - x.round()).abs() < 0.001);
                assert!((y - y.round()).abs() < 0.001);
            }
        }
    }

    #[test]
    fn frame_viewport_scales_fixed_presets_and_caps_at_4096() {
        assert_eq!(frame_viewport(Preset::Small, 1.0), (480, 280, 1.0));
        assert_eq!(frame_viewport(Preset::Small, 2.0), (960, 560, 2.0));
        assert_eq!(frame_viewport(Preset::Fit, 1.0), (480, 280, 1.0));
        assert_eq!(frame_viewport(Preset::FullHd, 2.0), (3840, 2160, 2.0));
        let (w, h, s) = frame_viewport(Preset::FullHd, 4.0);
        assert_eq!(w, 4096);
        assert_eq!(h, 2304);
        assert!(s < 4.0 && s > 2.0);
    }

    #[test]
    fn reserved_keeps_f5_to_f8_shift_f10_and_menu() {
        let none = Modifiers::empty();
        let shift = Modifiers::SHIFT;
        assert_eq!(reserved(&key("f5", none)), Some(WbKey::Rebuild));
        assert_eq!(reserved(&key("f5", shift)), Some(WbKey::RestartCarry));
        assert_eq!(
            reserved(&key("f5", Modifiers::CTRL | Modifiers::SHIFT)),
            Some(WbKey::RestartFresh)
        );
        assert_eq!(
            reserved(&key("f6", none)),
            Some(WbKey::CycleFocus { back: false })
        );
        assert_eq!(
            reserved(&key("f6", shift)),
            Some(WbKey::CycleFocus { back: true })
        );
        assert_eq!(reserved(&key("f7", none)), Some(WbKey::TogglePause));
        assert_eq!(reserved(&key("f7", shift)), Some(WbKey::Step));
        assert_eq!(
            reserved(&key("f8", shift)),
            Some(WbKey::Problem { back: true })
        );
        assert_eq!(reserved(&key("f10", shift)), Some(WbKey::AskAgent));
        assert_eq!(reserved(&key("menu", none)), Some(WbKey::AskAgent));
        for free in [
            "f9", "f10", "escape", "tab", "a", "enter", "f4", "f11", "n", "i", "0", "1",
        ] {
            assert_eq!(
                reserved(&key(free, none)),
                None,
                "{free} goes to the module"
            );
        }
    }

    #[test]
    fn canvas_shortcuts_map_n_i_0_1_without_ctrl_or_alt() {
        let none = Modifiers::empty();
        assert_eq!(canvas_shortcut(&key("n", none)), Some(CanvasKey::Chat));
        assert_eq!(
            canvas_shortcut(&key("i", none)),
            Some(CanvasKey::ImportFolder)
        );
        assert_eq!(canvas_shortcut(&key("0", none)), Some(CanvasKey::FitAll));
        assert_eq!(canvas_shortcut(&key("1", none)), Some(CanvasKey::Zoom100));
        assert_eq!(
            canvas_shortcut(&key("1", Modifiers::SHIFT)),
            Some(CanvasKey::FitAll)
        );
        assert_eq!(
            canvas_shortcut(&key("2", none)),
            Some(CanvasKey::FitSelection)
        );
        assert_eq!(
            canvas_shortcut(&key("a", Modifiers::CTRL)),
            Some(CanvasKey::SelectAll)
        );
        assert_eq!(
            canvas_shortcut(&key("z", Modifiers::CTRL)),
            Some(CanvasKey::Undo)
        );
        assert_eq!(
            canvas_shortcut(&key("escape", none)),
            Some(CanvasKey::ClearSelection)
        );
        assert_eq!(
            canvas_shortcut(&key("left", none)),
            Some(CanvasKey::Nudge {
                dx: -canvas::SNAP_UNIT,
                dy: 0.0
            })
        );
        assert_eq!(canvas_shortcut(&key("n", Modifiers::CTRL)), None);
        assert_eq!(canvas_shortcut(&key("i", Modifiers::ALT)), None);
        assert_eq!(canvas_shortcut(&key("a", none)), None);
    }

    #[test]
    fn map_key_names_keys_and_carries_modifiers() {
        let e = map_key(&key("a", Modifiers::CTRL | Modifiers::SHIFT), true).unwrap();
        assert_eq!(e.kind, kind::KEY);
        assert_eq!(e.key, "a");
        assert!(e.pressed);
        assert_eq!(e.modifiers, mods::CTRL | mods::SHIFT);
        for name in [
            "enter",
            "left",
            "f9",
            "escape",
            "space",
            "backspace",
            "pagedown",
            "1",
        ] {
            assert_eq!(
                map_key(&key(name, Modifiers::empty()), false).unwrap().key,
                name
            );
        }
        let up = map_key(&key("tab", Modifiers::ALT | Modifiers::META), false).unwrap();
        assert!(!up.pressed);
        assert_eq!(up.modifiers, mods::ALT | mods::META);
        for unnamed in ["shift", "control", "alt", "meta", "key-123456", ""] {
            assert_eq!(
                map_key(&key(unnamed, Modifiers::empty()), true),
                None,
                "{unnamed}"
            );
        }
    }

    #[test]
    fn map_text_splits_on_char_boundaries_within_31_bytes() {
        assert!(map_text("").is_empty());
        let one = map_text("hi");
        assert_eq!(one.len(), 1);
        assert_eq!((one[0].kind, one[0].key.as_str()), (kind::TEXT, "hi"));
        let accents = map_text(&"é".repeat(20));
        assert_eq!(accents.len(), 2);
        assert_eq!(accents[0].key.len(), 30);
        assert_eq!(accents[1].key.len(), 10);
        let long = "x".repeat(70);
        let parts = map_text(&long);
        assert_eq!(
            parts.iter().map(|e| e.key.len()).collect::<Vec<_>>(),
            vec![31, 31, 8]
        );
        assert_eq!(
            parts.iter().map(|e| e.key.as_str()).collect::<String>(),
            long
        );
        assert_eq!(
            map_text("a\r\nb\t")
                .iter()
                .map(|e| e.key.as_str())
                .collect::<String>(),
            "ab"
        );
        let emoji = map_text(&"🦀".repeat(9));
        assert!(emoji
            .iter()
            .all(|e| e.key.len() <= MAX_KEY_BYTES && e.key.len() % 4 == 0));
    }

    #[test]
    fn buttons_and_modifiers_map_to_wire_values() {
        assert_eq!(map_button(MouseButton::Left), Some(1));
        assert_eq!(map_button(MouseButton::Right), Some(2));
        assert_eq!(map_button(MouseButton::Middle), None);
        assert_eq!(map_modifiers(Modifiers::empty()), 0);
        assert_eq!(map_modifiers(Modifiers::all()), 15);
    }

    #[test]
    fn scroll_lines_sends_whole_lines_and_carries_the_fraction() {
        let lh = px(20.0);
        let mut carry = 0.0;
        let lines = |carry: &mut f32, y: f32| {
            scroll_lines(carry, &ScrollDelta::Lines(Point::new(0.0, y)), lh)
        };
        assert_eq!(lines(&mut carry, 3.0), 3);
        assert_eq!(carry, 0.0);
        assert_eq!(
            scroll_lines(&mut carry, &ScrollDelta::Lines(Point::new(5.0, 0.0)), lh),
            0
        );
        assert_eq!(
            scroll_lines(
                &mut carry,
                &ScrollDelta::Pixels(point(px(0.0), px(f32::NAN))),
                lh
            ),
            0
        );
        assert_eq!(
            scroll_lines(
                &mut carry,
                &ScrollDelta::Pixels(point(px(0.0), px(45.0))),
                lh
            ),
            2
        );
        assert!((carry - 0.25).abs() < 1e-6);
        assert_eq!(lines(&mut carry, -0.2), 0);
        assert!((carry + 0.2).abs() < 1e-6);
        assert_eq!(lines(&mut carry, -0.9), -1);
        assert_eq!(-2i32 as u32 as i32, -2);
    }

    #[test]
    fn a_touchpad_swipe_scrolls_as_far_as_it_moved() {
        let lh = px(20.0);
        let mut carry = 0.0;
        let sent: i32 = (0..10)
            .map(|_| scroll_lines(&mut carry, &ScrollDelta::Lines(Point::new(0.0, -0.2)), lh))
            .sum();
        assert_eq!(sent, -2);
        let mut carry = 0.0;
        let sent: i32 = (0..5)
            .map(|_| {
                scroll_lines(
                    &mut carry,
                    &ScrollDelta::Pixels(point(px(0.0), px(5.0))),
                    lh,
                )
            })
            .sum();
        assert_eq!(sent, 1);
    }

    #[test]
    fn fit_picture_rect_preserves_aspect_ratio_without_squashing() {
        // Matching aspect ratio (including integer-rounded 160px overview thumbnails) fills cleanly.
        assert_eq!(fit_picture_rect(800.0, 169.0, 800, 169), (0.0, 0.0, 800.0, 169.0));
        assert_eq!(fit_picture_rect(800.0, 169.0, 160, 34), (0.0, 0.0, 800.0, 169.0));
        assert_eq!(fit_picture_rect(800.0, 450.0, 160, 90), (0.0, 0.0, 800.0, 450.0));
        assert_eq!(fit_picture_rect(800.0, 600.0, 160, 120), (0.0, 0.0, 800.0, 600.0));

        // Stale 4:3 (800x600 or 160x120) preview inside an 800x169 Live frame is pillarboxed,
        // not vertically squashed by 3.55x.
        let (x, y, w, h) = fit_picture_rect(800.0, 169.0, 800, 600);
        assert!((h - 169.0).abs() < 1e-3);
        assert!((w / h - 4.0 / 3.0).abs() < 1e-3);
        assert!((x - (800.0 - w) * 0.5).abs() < 1e-3);
        assert!(y.abs() < 1e-3);

        // Stale 4:3 preview inside an 800x450 App frame is also pillarboxed.
        let (x, y, w, h) = fit_picture_rect(800.0, 450.0, 800, 600);
        assert!((h - 450.0).abs() < 1e-3);
        assert!((w - 600.0).abs() < 1e-3);
        assert!((x - 100.0).abs() < 1e-3);
        assert!(y.abs() < 1e-3);

        // Wide Live preview inside a taller 800x600 frame is letterboxed vertically.
        let (x, y, w, h) = fit_picture_rect(800.0, 600.0, 800, 169);
        assert!((w - 800.0).abs() < 1e-3);
        assert!((h - 169.0).abs() < 1e-3);
        assert!(x.abs() < 1e-3);
        assert!((y - (600.0 - 169.0) * 0.5).abs() < 1e-3);
    }
}
