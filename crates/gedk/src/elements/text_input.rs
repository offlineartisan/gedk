//! Single-line accessible, BiDi-aware, IME-capable text input element (`text_input`).
//!
//! Uses [`gedk_platform::ShapedText`] for BiDi-aware caret geometry, multi-span visual
//! selections, visual hit-testing, and UAX #29 grapheme stepping (with lightweight fallback
//! metrics when rendered in unit tests without an attached text engine).

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gedk_platform::{
    AccessibilityRole, CaretInfo, CursorShape, FontId, Modifiers, Rect, SelectionSpan, ShapedGlyph,
    TextDirection,
};

use crate::a11y::{A11yTextLayout, A11yTextLine, A11yTextSpec, AccessibilityNodeSpec};
use crate::app::{App, Context};
use crate::color::{Rgba, rgb, rgba};
use crate::dispatch::{
    DispatchPhase, ImePreeditEvent, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, TextInputEvent,
};
use crate::element::{Element, ElementId, GlobalElementId};
use crate::elements::caret_nav::{self, CaretPos, order_split_carets, split_caret_secondary};
use crate::elements::text::{EditableLineGeometry, EditableText, VisualLine};
use crate::entity::Entity;
use crate::focus::FocusHandle;
use crate::geometry::{Bounds, Length, Pixels, Point, px};
use crate::hitbox::HitboxBehavior;
use crate::layout::LayoutId;
use crate::scroll::ScrollHandle;
use crate::style::{PaintQuad, Style, StyleRefinement, Styled, UnderlineStyle, fill};
use crate::window::Window;

pub type TextChangeHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type TextSubmitHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

const MAX_UNDO_HISTORY: usize = 128;

/// Cached ICU boundaries around an editing gap. Prefix offsets are absolute;
/// suffix offsets are distances from the text end, so local edits need no suffix rewrite.
pub(crate) struct GraphemeBoundaries {
    before: Vec<usize>,
    after: Vec<usize>,
    len: usize,
}
impl GraphemeBoundaries {
    pub(crate) fn new(text: &str) -> Self {
        Self {
            before: gedk_platform::text::grapheme_boundaries(text).collect(),
            after: Vec::new(),
            len: text.len(),
        }
    }
    fn move_gap(&mut self, start: usize) {
        while self.before.last().is_some_and(|&b| b > start) {
            self.after.push(self.len - self.before.pop().unwrap());
        }
        while self.after.last().is_some_and(|&d| self.len - d <= start) {
            self.before.push(self.len - self.after.pop().unwrap());
        }
    }
    /// Resegment the edited junction until it rejoins an unchanged suffix boundary.
    /// Restart at the preceding complete cluster to retain Unicode context, including
    /// regional-indicator parity, extended pictographic sequences, and Indic conjuncts.
    fn replace(&mut self, text: &str, old_range: Range<usize>, inserted: usize) {
        let start = self.previous(old_range.start);
        self.move_gap(start);
        while self
            .after
            .last()
            .is_some_and(|&d| self.len - d < old_range.end)
        {
            self.after.pop();
        }
        self.len = text.len();
        // A deleted suffix can leave its old endpoint coincident with the gap boundary.
        while self.after.last().is_some_and(|&d| d >= self.len - start) {
            self.after.pop();
        }
        let new_end = old_range.start + inserted;
        for boundary in gedk_platform::text::grapheme_boundaries(&text[start..]).skip(1) {
            let boundary = start + boundary;
            if boundary >= new_end {
                while self.after.last().is_some_and(|&d| self.len - d < boundary) {
                    self.after.pop();
                }
                if self.after.last().is_some_and(|&d| self.len - d == boundary) {
                    break;
                }
            }
            self.before.push(boundary);
        }
    }
    pub(crate) fn next(&self, byte: usize) -> usize {
        let left = self.before.partition_point(|&b| b <= byte);
        let right = self.after.partition_point(|&d| self.len - d > byte);
        self.before
            .get(left)
            .copied()
            .into_iter()
            .chain(right.checked_sub(1).map(|i| self.len - self.after[i]))
            .min()
            .unwrap_or(self.len)
    }
    pub(crate) fn previous(&self, byte: usize) -> usize {
        let byte = byte.min(self.len);
        let left = self.before.partition_point(|&b| b < byte);
        let right = self.after.partition_point(|&d| self.len - d >= byte);
        left.checked_sub(1)
            .map(|i| self.before[i])
            .into_iter()
            .chain(self.after.get(right).map(|&d| self.len - d))
            .max()
            .unwrap_or(0)
    }
    pub(crate) fn contains(&self, byte: usize) -> bool {
        byte >= self.len
            || self.before.binary_search(&byte).is_ok()
            || self.after.binary_search(&(self.len - byte)).is_ok()
    }
    #[cfg(test)]
    fn offsets(&self) -> Vec<usize> {
        self.before
            .iter()
            .copied()
            .chain(self.after.iter().rev().map(|&d| self.len - d))
            .collect()
    }
}

/// The character a masked field shows in place of each character of its text.
const MASK_CHAR: char = '•';

#[derive(Clone, Debug, PartialEq, Eq)]
struct TextSnapshot {
    text: String,
    cursor: usize,
    selection_anchor: Option<usize>,
}

struct InputLineMemo {
    text: String,
    font: FontId,
    size: u32,
    scale: u32,
    direction: TextDirection,
    engine_generation: u64,
    geometry: Rc<EditableLineGeometry>,
}

/// The accessible text layout last published, kept for as long as its inputs are unchanged.
struct A11yTextMemo {
    text: String,
    font: FontId,
    size: u32,
    scale: u32,
    wrap: Option<u32>,
    line_height: u32,
    direction: TextDirection,
    engine_generation: u64,
    layout: Rc<A11yTextLayout>,
}

/// Most visual lines published as accessible text runs. A longer text is exposed as the
/// field's value alone, so an edit never republishes thousands of lines.
const A11Y_TEXT_MAX_LINES: usize = 2048;

/// Retained editing state for a [`TextInput`] element.
///
/// Store an `Entity<TextInputState>` on your view and pass it to [`text_input(&self.input)`]
/// during `Render::render`.
pub struct TextInputState {
    pub(crate) text: String,
    pub(crate) placeholder: String,
    pub(crate) a11y_label: Option<String>,
    /// Caret position as a UTF-8 byte index (always on a `char` boundary).
    pub(crate) cursor: usize,
    /// Selection anchor as a UTF-8 byte index when a selection is active.
    pub(crate) selection_anchor: Option<usize>,
    /// Active IME preedit text displayed inline at the caret.
    pub(crate) preedit: String,
    /// The composition cursor from [`ImePreeditEvent`], as character indices into `preedit`.
    pub(crate) preedit_cursor: (i32, i32),
    pub(crate) focus_handle: FocusHandle,
    pub(crate) scroll_x: f32,
    pub(crate) scroll_handle: ScrollHandle,
    pub(crate) dragging: bool,
    pub(crate) masked: bool,
    pub(crate) read_only: bool,
    pub(crate) disabled: bool,
    pub(crate) multiline: bool,
    pub(crate) submit_on_ctrl_enter: bool,
    pub(crate) wrap_lines: bool,
    pub(crate) caret_affinity_end: bool,
    pub(crate) needs_scroll_to_caret: bool,
    /// One-shot committed-text UTF-8 byte range to scroll into view on the next `TextArea`
    /// prepaint without moving the caret or requiring focus.
    pub(crate) pending_reveal_range: Option<Range<usize>>,
    /// Whether focus arriving needs no caret reveal: the text area was focused at its last
    /// prepaint, or the pointer press that focuses it set the view itself.
    pub(crate) focus_settled: bool,
    pub(crate) desired_x: Option<f32>,
    pub(crate) max_length: Option<usize>,
    pub(crate) direction: TextDirection,
    undo_stack: Vec<TextSnapshot>,
    redo_stack: Vec<TextSnapshot>,
    pub(crate) on_change: Option<TextChangeHandler>,
    pub(crate) on_submit: Option<TextSubmitHandler>,
    // Cached frame geometry for mouse hit-testing, visual-line nav, and IME cursor rect positioning.
    pub(crate) last_text_origin: Point<Pixels>,
    pub(crate) last_text_width: f32,
    pub(crate) last_viewport_height: f32,
    pub(crate) last_line_height: f32,
    pub(crate) last_font_size: f32,
    pub(crate) last_font_id: Option<FontId>,
    pub(crate) last_raster_scale: f32,
    /// Shaped paragraphs for multi-line wrapping, caret placement and hit-testing.
    editable_memo: RefCell<Vec<Rc<EditableText>>>,
    committed_graphemes: OnceCell<GraphemeBoundaries>,
    preedit_graphemes: OnceCell<GraphemeBoundaries>,
    input_line_memo: RefCell<Option<InputLineMemo>>,
    a11y_text_memo: RefCell<Option<A11yTextMemo>>,
}

impl TextInputState {
    /// Creates a new empty [`TextInputState`] with its own [`FocusHandle`].
    pub fn new(cx: &Context<Self>) -> Self {
        Self {
            text: String::new(),
            placeholder: String::new(),
            a11y_label: None,
            cursor: 0,
            selection_anchor: None,
            preedit: String::new(),
            preedit_cursor: (0, 0),
            focus_handle: cx.focus_handle(),
            scroll_x: 0.0,
            scroll_handle: ScrollHandle::new(),
            dragging: false,
            masked: false,
            read_only: false,
            disabled: false,
            multiline: false,
            submit_on_ctrl_enter: true,
            wrap_lines: true,
            caret_affinity_end: false,
            needs_scroll_to_caret: false,
            pending_reveal_range: None,
            focus_settled: false,
            desired_x: None,
            max_length: None,
            direction: TextDirection::Auto,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            on_change: None,
            on_submit: None,
            last_text_origin: Point::ZERO,
            last_text_width: 0.0,
            last_viewport_height: 0.0,
            last_line_height: 18.0,
            last_font_size: 14.0,
            last_font_id: None,
            last_raster_scale: 1.0,
            editable_memo: RefCell::new(Vec::new()),
            committed_graphemes: OnceCell::new(),
            preedit_graphemes: OnceCell::new(),
            input_line_memo: RefCell::new(None),
            a11y_text_memo: RefCell::new(None),
        }
    }

    /// Creates a new empty multi-line [`TextInputState`] for use with [`crate::text_area`].
    pub fn new_multiline(cx: &Context<Self>) -> Self {
        Self::new(cx).multiline(true)
    }

    /// Enables or disables multi-line editing mode (preserves `\n`, Enter inserts newline).
    pub fn multiline(mut self, multiline: bool) -> Self {
        self.multiline = multiline;
        if !multiline {
            self.committed_graphemes.take();
            self.text = sanitize_single_line(&self.text);
            self.cursor = self.cursor.min(self.text.len());
            self.selection_anchor = self.selection_anchor.map(|a| a.min(self.text.len()));
        }
        self
    }

    /// Configures whether `Ctrl+Enter` / `Cmd+Enter` invokes `on_submit` in multi-line mode
    /// (default `true`). When `false`, `Ctrl/Cmd+Enter` inserts a newline like plain `Enter`.
    pub fn submit_on_ctrl_enter(mut self, enabled: bool) -> Self {
        self.submit_on_ctrl_enter = enabled;
        self
    }

    /// Returns the built-in [`ScrollHandle`] tracking vertical scrolling for multi-line text areas.
    pub fn scroll_handle(&self) -> &ScrollHandle {
        &self.scroll_handle
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        let mut s = sanitize_for_mode(&text.into(), self.multiline);
        if let Some(max) = self.max_length {
            s = truncate_to_chars(&s, max);
        }
        self.committed_graphemes.take();
        self.text = s;
        self.cursor = self.text.len();
        self.selection_anchor = None;
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    pub fn masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Sets the keyboard Tab traversal index for this text input's focus handle.
    pub fn tab_index(mut self, index: i32) -> Self {
        self.focus_handle = self.focus_handle.tab_index(index);
        self
    }

    /// Limits the input to at most `max_chars` Unicode scalar characters.
    pub fn max_length(mut self, max_chars: usize) -> Self {
        self.max_length = Some(max_chars);
        self.committed_graphemes.take();
        self.text = truncate_to_chars(&self.text, max_chars);
        self.cursor = self.cursor.min(self.text.len());
        self.selection_anchor = self.selection_anchor.map(|a| a.min(self.text.len()));
        self
    }

    /// Updates or clears the character limit dynamically.
    pub fn set_max_length(&mut self, max_chars: Option<usize>) {
        self.max_length = max_chars;
        if let Some(max) = max_chars {
            self.committed_graphemes.take();
            self.text = truncate_to_chars(&self.text, max);
            self.cursor = self.cursor.min(self.text.len());
            self.selection_anchor = self.selection_anchor.map(|a| a.min(self.text.len()));
        }
    }

    pub fn max_length_limit(&self) -> Option<usize> {
        self.max_length
    }

    pub fn direction(mut self, direction: TextDirection) -> Self {
        self.direction = direction;
        self
    }

    pub fn on_change(mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    pub fn on_submit(mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_submit = Some(Rc::new(handler));
        self
    }

    /// Replaces the change listener after construction.
    pub fn set_on_change(&mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) {
        self.on_change = Some(Rc::new(handler));
    }

    /// Replaces the Enter-key submit listener after construction.
    pub fn set_on_submit(&mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) {
        self.on_submit = Some(Rc::new(handler));
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn clear_preedit(&mut self) {
        self.preedit_graphemes.take();
        self.preedit.clear();
    }

    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    pub fn cursor_byte_offset(&self) -> usize {
        self.cursor
    }

    /// Byte offset in the preedit text where the IME puts its composition caret: the start of
    /// the composition cursor, clamped to the preedit and moved back to a grapheme boundary.
    pub(crate) fn preedit_caret_byte(&self) -> usize {
        let chars = self.preedit_cursor.0.max(0) as usize;
        let byte = self
            .preedit
            .char_indices()
            .nth(chars)
            .map_or(self.preedit.len(), |(b, _)| b);
        let boundaries = self
            .preedit_graphemes
            .get_or_init(|| GraphemeBoundaries::new(&self.preedit));
        if boundaries.contains(byte) {
            byte
        } else {
            boundaries.previous(byte)
        }
    }

    pub fn selected_range(&self) -> Range<usize> {
        match self.selection_anchor {
            Some(anchor) if anchor != self.cursor => {
                anchor.min(self.cursor)..anchor.max(self.cursor)
            }
            _ => self.cursor..self.cursor,
        }
    }

    pub fn selected_text(&self) -> &str {
        let range = self.selected_range();
        &self.text[range]
    }

    fn snapshot(&self) -> TextSnapshot {
        TextSnapshot {
            text: self.text.clone(),
            cursor: self.cursor,
            selection_anchor: self.selection_anchor,
        }
    }

    fn push_undo_snapshot(&mut self) {
        let snap = self.snapshot();
        if self.undo_stack.last() != Some(&snap) {
            if self.undo_stack.len() >= MAX_UNDO_HISTORY {
                self.undo_stack.remove(0);
            }
            self.undo_stack.push(snap);
        }
        self.redo_stack.clear();
    }

    /// Reverts the most recent text edit, returning `true` if the text changed.
    pub fn undo(&mut self) -> bool {
        if self.disabled || self.read_only {
            return false;
        }
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.snapshot());
        self.restore_snapshot(prev);
        true
    }

    /// Reapplies an undone edit, returning `true` if the text changed.
    pub fn redo(&mut self) -> bool {
        if self.disabled || self.read_only {
            return false;
        }
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.snapshot());
        self.restore_snapshot(next);
        true
    }

    /// Applies an undo/redo snapshot, truncated to the current `max_length`, which may have been
    /// lowered since the snapshot was taken.
    fn restore_snapshot(&mut self, snap: TextSnapshot) {
        self.committed_graphemes.take();
        self.text = match self.max_length {
            Some(max) => truncate_to_chars(&snap.text, max),
            None => snap.text,
        };
        self.cursor = snap.cursor.min(self.text.len());
        self.selection_anchor = snap.selection_anchor.map(|a| a.min(self.text.len()));
        self.clear_preedit();
    }

    /// Replaces the hint shown while the field is empty.
    pub fn set_placeholder(&mut self, placeholder: impl Into<String>) {
        self.placeholder = placeholder.into();
    }

    /// Replaces the name assistive technology reads for the field.
    pub fn set_a11y_label(&mut self, label: impl Into<String>) {
        self.a11y_label = Some(label.into());
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        let mut clean = sanitize_for_mode(&text.into(), self.multiline);
        if let Some(max) = self.max_length {
            clean = truncate_to_chars(&clean, max);
        }
        if clean != self.text {
            self.push_undo_snapshot();
        }
        self.committed_graphemes.take();
        self.text = clean;
        self.cursor = self.text.len();
        self.selection_anchor = None;
        self.clear_preedit();
        self.scroll_x = 0.0;
        self.desired_x = None;
        self.caret_affinity_end = false;
        self.needs_scroll_to_caret = true;
        self.pending_reveal_range = None;
    }

    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.push_undo_snapshot();
        }
        self.committed_graphemes.take();
        self.text.clear();
        self.cursor = 0;
        self.selection_anchor = None;
        self.clear_preedit();
        self.scroll_x = 0.0;
        self.needs_scroll_to_caret = true;
        self.pending_reveal_range = None;
    }

    fn snap_committed_byte(&self, byte: usize) -> usize {
        let mut b = byte.min(self.text.len());
        while b > 0 && !self.text.is_char_boundary(b) {
            b -= 1;
        }
        let boundaries = self
            .committed_graphemes
            .get_or_init(|| GraphemeBoundaries::new(&self.text));
        if boundaries.contains(b) {
            b
        } else {
            boundaries.previous(b)
        }
    }

    /// Moves the caret to `byte_offset` (clamped and snapped to a grapheme boundary), clears
    /// any selection or IME preedit, and requests scrolling the caret into view when focused.
    pub fn set_cursor(&mut self, byte_offset: usize) {
        let pos = self.snap_committed_byte(byte_offset);
        self.cursor = pos;
        self.selection_anchor = None;
        self.clear_preedit();
        self.desired_x = None;
        self.caret_affinity_end = false;
        self.needs_scroll_to_caret = true;
    }

    /// Selects `range` in committed-text UTF-8 bytes (clamped and snapped to grapheme
    /// boundaries, with `range.start` as anchor and `range.end` as caret), clears any IME
    /// preedit, and requests scrolling the caret into view when focused. An empty snapped
    /// range collapses to a caret.
    pub fn set_selection(&mut self, range: Range<usize>) {
        let start = self.snap_committed_byte(range.start);
        let end = self.snap_committed_byte(range.end);
        self.cursor = end;
        self.selection_anchor = (start != end).then_some(start);
        self.clear_preedit();
        self.desired_x = None;
        self.caret_affinity_end = false;
        self.needs_scroll_to_caret = true;
    }

    /// Requests scrolling `range` (a UTF-8 byte range in committed text) into view on the
    /// next [`TextArea`](crate::TextArea) prepaint without moving the caret or requiring focus.
    pub fn reveal_range(&mut self, range: Range<usize>) {
        let mut start = range.start.min(self.text.len());
        while start > 0 && !self.text.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = range.end.min(self.text.len());
        while end > 0 && !self.text.is_char_boundary(end) {
            end -= 1;
        }
        self.pending_reveal_range = Some(start.min(end)..start.max(end));
    }

    pub fn select_all(&mut self) {
        if self.text.is_empty() {
            self.cursor = 0;
            self.selection_anchor = None;
        } else {
            self.selection_anchor = Some(0);
            self.cursor = self.text.len();
        }
        self.needs_scroll_to_caret = true;
    }

    /// Byte range of the committed text that the active composition replaces: the selection,
    /// which the commit replaces (see [`Self::insert_text`]), or the empty range at the caret.
    /// The selection itself is left alone while composing, so cancelling the composition
    /// restores it unchanged.
    pub(crate) fn composition_range(&self) -> Range<usize> {
        self.selected_range()
    }

    /// Byte offset of the caret in [`Self::display_string`]: inside the preedit while an IME
    /// composes, otherwise the committed caret.
    pub(crate) fn display_caret_byte(&self) -> usize {
        if self.preedit.is_empty() {
            self.cursor
        } else {
            self.composition_range().start + self.preedit_caret_byte()
        }
    }

    /// The committed text with the composition range replaced by the preedit, before masking.
    /// [`Self::display_caret_byte`] indexes it.
    pub(crate) fn composed_string(&self) -> Cow<'_, str> {
        if self.preedit.is_empty() {
            return Cow::Borrowed(&self.text);
        }
        let range = self.composition_range();
        let mut out = String::with_capacity(self.text.len() + self.preedit.len());
        out.push_str(&self.text[..range.start]);
        out.push_str(&self.preedit);
        out.push_str(&self.text[range.end..]);
        Cow::Owned(out)
    }

    /// The text as shown: [`Self::composed_string`], or one bullet per character of it when
    /// masked.
    pub(crate) fn display_string(&self) -> String {
        let composed = self.composed_string();
        if self.masked {
            mask(&composed)
        } else {
            composed.into_owned()
        }
    }

    /// Maps a byte offset in `unmasked`, the committed or the composed text, to the matching
    /// offset in the text as shown: the same offset, or one bullet per preceding character
    /// when masked. Bullets take three UTF-8 bytes, so masked offsets never match.
    pub(crate) fn shown_byte(&self, unmasked: &str, byte: usize) -> usize {
        if self.masked {
            masked_byte(unmasked, byte)
        } else {
            byte
        }
    }

    /// Maps a committed-text UTF-8 byte offset into [`Self::display_string`], accounting for
    /// any active IME preedit replacement and password masking.
    pub(crate) fn committed_to_display_byte(
        &self,
        composed: &str,
        byte: usize,
        is_end: bool,
    ) -> usize {
        let b = byte.min(self.text.len());
        let mapped = if self.preedit.is_empty() {
            b
        } else {
            let comp = self.composition_range();
            if b <= comp.start {
                b
            } else if b >= comp.end {
                comp.start + self.preedit.len() + (b - comp.end)
            } else if is_end {
                comp.start + self.preedit.len()
            } else {
                comp.start
            }
        };
        self.shown_byte(composed, mapped)
    }

    /// The committed text as text area geometry lays it out: the text itself, or one bullet
    /// per character of it when masked, so carets and hit tests match what paints.
    fn layout_text(&self) -> Cow<'_, str> {
        if self.masked {
            Cow::Owned(mask(&self.text))
        } else {
            Cow::Borrowed(&self.text)
        }
    }

    /// Maps a byte offset in the committed text to [`Self::layout_text`].
    fn layout_byte(&self, byte: usize) -> usize {
        self.shown_byte(&self.text, byte)
    }

    /// Maps a byte offset in [`Self::layout_text`] back to the committed text.
    fn committed_byte(&self, byte: usize) -> usize {
        if self.masked {
            char_to_byte_index(&self.text, (byte / MASK_CHAR.len_utf8()) as i32)
        } else {
            byte
        }
    }

    /// The shaping and visual lines of [`Self::layout_text`] at the last laid out width.
    /// Line byte ranges index the layout text; map them with [`Self::committed_byte`].
    fn layout_lines(&self, app: &App) -> (Rc<EditableText>, Rc<[VisualLine]>) {
        let max_w = if self.wrap_lines && self.last_text_width > 1.0 {
            Some(self.last_text_width)
        } else {
            None
        };
        let editable = self.editable_text(&self.layout_text(), app);
        let lines = editable.visual_lines(max_w);
        (editable, lines)
    }

    fn replace_committed(&mut self, range: Range<usize>, replacement: &str) {
        self.text.replace_range(range.clone(), replacement);
        if let Some(boundaries) = self.committed_graphemes.get_mut() {
            boundaries.replace(&self.text, range, replacement.len());
        }
    }

    pub(crate) fn delete_selection(&mut self) -> bool {
        let range = self.selected_range();
        if range.is_empty() {
            return false;
        }
        self.replace_committed(range.clone(), "");
        self.cursor = range.start;
        self.selection_anchor = None;
        self.desired_x = None;
        self.caret_affinity_end = false;
        true
    }

    pub(crate) fn insert_text(&mut self, input: &str) -> bool {
        if self.disabled || self.read_only {
            return false;
        }
        let mut clean = sanitize_for_mode(input, self.multiline);
        if clean.is_empty() {
            return false;
        }
        let sel = self.selected_range();
        if let Some(max) = self.max_length {
            let current_chars = self.text.chars().count();
            let replaced_chars = self.text[sel.clone()].chars().count();
            let remaining = max.saturating_sub(current_chars.saturating_sub(replaced_chars));
            if remaining == 0 {
                return false;
            }
            clean = truncate_to_chars(&clean, remaining);
            if clean.is_empty() {
                return false;
            }
        }
        self.push_undo_snapshot();
        self.delete_selection();
        self.replace_committed(self.cursor..self.cursor, &clean);
        self.cursor += clean.len();
        self.clear_preedit();
        self.preedit_cursor = (0, 0);
        self.desired_x = None;
        self.caret_affinity_end = false;
        self.needs_scroll_to_caret = true;
        true
    }

    /// Whether the field's text runs right-to-left, from the explicit direction or, for
    /// [`TextDirection::Auto`], the dominant direction the text server detects.
    fn is_rtl(&self, app: &App) -> bool {
        match self.direction {
            TextDirection::Rtl => return true,
            TextDirection::Ltr => return false,
            TextDirection::Auto => {}
        }
        if self.text.is_empty() {
            return false;
        }
        let Some(font) = self.last_font_id else {
            return false;
        };
        let phys_sz = (self.last_font_size * self.last_raster_scale)
            .round()
            .max(1.0) as u32;
        app.shape_text_interactive(&self.text, font, phys_sz, self.direction)
            .and_then(|shaped| {
                shaped
                    .dominant_direction(0, self.text.chars().count() as i32)
                    .ok()
            })
            == Some(TextDirection::Rtl)
    }

    // Caret movement and deletion step by Unicode extended grapheme clusters (UAX #29), not by
    // shaped glyph clusters: a ligature such as "ffi" is one glyph cluster but three characters.
    fn next_grapheme_byte(&self, byte_pos: usize, _app: &App) -> usize {
        self.committed_graphemes
            .get_or_init(|| GraphemeBoundaries::new(&self.text))
            .next(byte_pos)
    }

    fn prev_grapheme_byte(&self, byte_pos: usize, _app: &App) -> usize {
        self.committed_graphemes
            .get_or_init(|| GraphemeBoundaries::new(&self.text))
            .previous(byte_pos)
    }

    fn next_word_byte(&self, byte_pos: usize, app: &App) -> usize {
        if byte_pos >= self.text.len() {
            return self.text.len();
        }
        if let Some(font) = self.last_font_id {
            let phys_sz = (self.last_font_size * self.last_raster_scale)
                .round()
                .max(1.0) as u32;
            if let Some(shaped) =
                app.shape_text_interactive(&self.text, font, phys_sz, self.direction)
                && let Ok(words) = shaped.word_breaks()
            {
                let cur_ch = byte_to_char_index(&self.text, byte_pos);
                for &(_ws, we) in &words {
                    if we > cur_ch {
                        return char_to_byte_index(&self.text, we);
                    }
                }
            }
        }
        fallback_next_word(&self.text, byte_pos)
    }

    fn prev_word_byte(&self, byte_pos: usize, app: &App) -> usize {
        if byte_pos == 0 {
            return 0;
        }
        if let Some(font) = self.last_font_id {
            let phys_sz = (self.last_font_size * self.last_raster_scale)
                .round()
                .max(1.0) as u32;
            if let Some(shaped) =
                app.shape_text_interactive(&self.text, font, phys_sz, self.direction)
                && let Ok(words) = shaped.word_breaks()
            {
                let cur_ch = byte_to_char_index(&self.text, byte_pos);
                for &(ws, _we) in words.iter().rev() {
                    if ws < cur_ch {
                        return char_to_byte_index(&self.text, ws);
                    }
                }
            }
        }
        fallback_prev_word(&self.text, byte_pos)
    }

    fn word_range_at(&self, byte_pos: usize, app: &App) -> Range<usize> {
        if self.text.is_empty() {
            return 0..0;
        }
        if let Some(font) = self.last_font_id {
            let phys_sz = (self.last_font_size * self.last_raster_scale)
                .round()
                .max(1.0) as u32;
            if let Some(shaped) =
                app.shape_text_interactive(&self.text, font, phys_sz, self.direction)
                && let Ok(words) = shaped.word_breaks()
            {
                let ch = byte_to_char_index(&self.text, byte_pos);
                for &(ws, we) in &words {
                    if ch >= ws && ch <= we {
                        return char_to_byte_index(&self.text, ws)
                            ..char_to_byte_index(&self.text, we);
                    }
                }
            }
        }
        let start = fallback_prev_word(&self.text, next_char_boundary(&self.text, byte_pos));
        let end = fallback_next_word(&self.text, start);
        start..end
    }

    /// Byte ranges of the words in the committed text, from the text server's word breaks or,
    /// without a text engine, runs of non-whitespace.
    fn word_ranges(&self, app: &App) -> Vec<Range<usize>> {
        if let Some(font) = self.last_font_id {
            let phys_sz = (self.last_font_size * self.last_raster_scale)
                .round()
                .max(1.0) as u32;
            if let Some(shaped) =
                app.shape_text_interactive(&self.text, font, phys_sz, self.direction)
                && let Ok(words) = shaped.word_breaks()
            {
                return words
                    .into_iter()
                    .map(|(ws, we)| {
                        char_to_byte_index(&self.text, ws)..char_to_byte_index(&self.text, we)
                    })
                    .collect();
            }
        }
        let mut words = Vec::new();
        let mut start = None;
        for (b, c) in self.text.char_indices() {
            match (c.is_whitespace(), start) {
                (false, None) => start = Some(b),
                (true, Some(s)) => {
                    words.push(s..b);
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            words.push(s..self.text.len());
        }
        words
    }

    /// Wrap width of the caret's visual lines: the content width for wrapping text areas,
    /// otherwise unbounded.
    fn caret_wrap_width(&self) -> Option<f32> {
        (self.multiline && self.wrap_lines && self.last_text_width > 1.0)
            .then_some(self.last_text_width)
    }

    /// Where Left (`right == false`) or Right moves the caret on screen, by grapheme or by word,
    /// on a visual line that holds text running against `base_rtl`. Returns `None` to leave the
    /// move to logical stepping: on lines in the base direction only, where visual and logical
    /// order agree, in masked fields, which show bullets in the base direction, and without a
    /// shaping. At the edge of a line the caret moves to the facing edge of the adjacent line,
    /// or stays put on the first or last line.
    fn visual_horizontal_move(
        &self,
        right: bool,
        word: bool,
        base_rtl: bool,
        app: &App,
    ) -> Option<CaretPos> {
        if self.masked {
            return None;
        }
        let editable = self.editable_text(&self.text, app);
        let lines = editable.visual_lines(self.caret_wrap_width());
        let idx = Self::visual_line_index_for_byte(&lines, self.cursor, self.caret_affinity_end);
        let graphemes = editable.visual_graphemes(&lines[idx])?;
        if graphemes.iter().all(|g| g.rtl == base_rtl) {
            return None;
        }
        let here = CaretPos::new(self.cursor, self.caret_affinity_end);
        let from = caret_nav::stop_of(&graphemes, here)?;
        let boundaries = editable.line_grapheme_boundaries(&lines[idx]);
        let is_boundary = |b: usize| boundaries.binary_search(&b).is_ok();
        let moved = if word {
            let words = self.word_ranges(app);
            let word_of = |b: usize| words.iter().position(|w| w.contains(&b));
            caret_nav::step_word(&graphemes, from, right, &is_boundary, &word_of)
        } else {
            caret_nav::step(&graphemes, from, right, &is_boundary).map(|(_, pos)| pos)
        };
        if moved.is_some() {
            return moved;
        }
        // Leaving a line by its start edge goes to the previous line.
        let target = if right == base_rtl {
            idx.checked_sub(1)
        } else {
            Some(idx + 1)
        };
        let Some(line) = target.and_then(|t| lines.get(t)) else {
            return Some(here);
        };
        let entry = editable
            .visual_graphemes(line)
            .and_then(|g| caret_nav::edge_position(&g, !right));
        Some(entry.unwrap_or(CaretPos::new(line.byte_range.start, false)))
    }

    /// Where Left (`right == false`) or Right collapses the active selection on screen.
    ///
    /// On a single visual line with a real shaping, compares the visual x of the selection's two
    /// endpoints — downstream at `range.start` (before the first selected grapheme) and upstream
    /// at `range.end` (after the last selected grapheme) — so Left lands on the visual left edge
    /// and Right on the visual right edge with the matching caret affinity. Across visual lines,
    /// picks the earlier or later line according to `base_rtl`. Returns `None` for masked fields
    /// or without a shaping so the caller falls back to logical endpoints.
    fn visual_selection_collapse(
        &self,
        right: bool,
        base_rtl: bool,
        app: &App,
    ) -> Option<CaretPos> {
        if self.masked {
            return None;
        }
        let range = self.selected_range();
        if range.is_empty() {
            return None;
        }
        let editable = self.editable_text(&self.text, app);
        let lines = editable.visual_lines(self.caret_wrap_width());
        let start_pos = CaretPos::new(range.start, false);
        let end_pos = CaretPos::new(range.end, true);
        let start_line =
            Self::visual_line_index_for_byte(&lines, start_pos.byte, start_pos.upstream);
        let end_line = Self::visual_line_index_for_byte(&lines, end_pos.byte, end_pos.upstream);
        if start_line != end_line {
            let end_on_line =
                CaretPos::new(range.end, range.end != lines[end_line].byte_range.start);
            return Some(if right == base_rtl {
                start_pos
            } else {
                end_on_line
            });
        }
        let line = &lines[start_line];
        let start_x = editable.shaped_caret_x(line, start_pos.byte, start_pos.upstream)?;
        let end_x = editable.shaped_caret_x(line, end_pos.byte, end_pos.upstream)?;
        if (start_x - end_x).abs() <= f32::EPSILON {
            return Some(if right == base_rtl {
                start_pos
            } else {
                end_pos
            });
        }
        let (left_pos, right_pos) = if start_x < end_x {
            (start_pos, end_pos)
        } else {
            (end_pos, start_pos)
        };
        Some(if right { right_pos } else { left_pos })
    }

    fn hit_test_x(&self, local_x: f32, app: &App) -> usize {
        if self.text.is_empty() {
            return 0;
        }
        let target_x = (local_x + self.scroll_x).max(0.0);
        let display = self.display_string();
        if let Some(font) = self.last_font_id {
            let phys_sz = (self.last_font_size * self.last_raster_scale)
                .round()
                .max(1.0) as u32;
            if let Some(shaped) =
                app.shape_text_interactive(&display, font, phys_sz, self.direction)
                && let Ok(ch_idx) = shaped.hit_test_position(target_x * self.last_raster_scale)
            {
                let max_ch = self.text.chars().count() as i32;
                return char_to_byte_index(&self.text, ch_idx.clamp(0, max_ch));
            }
        }
        let approx_char_w = (self.last_font_size * 0.58).max(1.0);
        let ch_idx = (target_x / approx_char_w).round().max(0.0) as i32;
        char_to_byte_index(&self.text, ch_idx)
    }

    pub(crate) fn move_cursor_to(&mut self, new_pos: usize, extend_selection: bool) {
        let clamped = new_pos.min(self.text.len());
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
            self.cursor = clamped;
            if self.selection_anchor == Some(self.cursor) {
                self.selection_anchor = None;
            }
        } else {
            self.cursor = clamped;
            self.selection_anchor = None;
        }
        self.needs_scroll_to_caret = true;
    }

    /// The shaping of `text` with this input's font, size and direction, memoized for the
    /// committed text and the displayed text (which differs while an IME composes).
    pub(crate) fn editable_text(&self, text: &str, app: &App) -> Rc<EditableText> {
        let (font, size, scale, dir) = (
            self.last_font_id,
            self.last_font_size,
            self.last_raster_scale,
            self.direction,
        );
        let mut memo = self.editable_memo.borrow_mut();
        if let Some(hit) = memo
            .iter()
            .find(|e| e.engine_matches(app) && e.matches(text, font, size, scale, dir))
        {
            return Rc::clone(hit);
        }
        let shaped = Rc::new(EditableText::new(app, text, font, size, scale, dir));
        if memo.len() >= 2 {
            memo.remove(0);
        }
        memo.push(Rc::clone(&shaped));
        shaped
    }

    /// The shaped lines of `text` for the accessibility tree, at the last laid out font. The
    /// same allocation comes back until the text, the font or the wrapping changes; `shape`
    /// builds the lines on such a change. `None` for a masked field, without a text engine,
    /// and for a text of more than [`A11Y_TEXT_MAX_LINES`] lines.
    fn a11y_text_layout(
        &self,
        app: &App,
        text: &str,
        wrap: Option<f32>,
        line_height: f32,
        shape: impl FnOnce(FontId, u32) -> Option<Vec<A11yTextLine>>,
    ) -> Option<Rc<A11yTextLayout>> {
        if self.masked || !cfg!(feature = "accessibility") {
            return None;
        }
        let font = self.last_font_id?;
        if !app.text_engine()?.is_font_valid(font) {
            return None;
        }
        let scale = self.last_raster_scale.max(1.0);
        let size = (self.last_font_size * scale).round().max(1.0) as u32;
        let wrap = wrap.map(f32::to_bits);
        let mut memo = self.a11y_text_memo.borrow_mut();
        if let Some(hit) = memo.as_ref()
            && hit.text == text
            && hit.font == font
            && hit.size == size
            && hit.scale == scale.to_bits()
            && hit.wrap == wrap
            && hit.line_height == line_height.to_bits()
            && hit.direction == self.direction
            && hit.engine_generation == app.text_engine_generation
        {
            return Some(Rc::clone(&hit.layout));
        }
        *memo = None;
        let lines = shape(font, size)?;
        if lines.is_empty() || lines.len() > A11Y_TEXT_MAX_LINES {
            return None;
        }
        let layout = Rc::new(A11yTextLayout {
            lines,
            line_height,
            raster_scale: scale,
        });
        *memo = Some(A11yTextMemo {
            text: text.to_owned(),
            font,
            size,
            scale: scale.to_bits(),
            wrap,
            line_height: line_height.to_bits(),
            direction: self.direction,
            engine_generation: app.text_engine_generation,
            layout: Rc::clone(&layout),
        });
        Some(layout)
    }

    /// The accessible text of a single-line field: the one line that paints, or an empty line.
    fn a11y_line_text(&self, app: &App, line_height: f32) -> Option<A11yTextSpec> {
        let display = self.display_string();
        let layout = self.a11y_text_layout(app, &display, None, line_height, |font, size| {
            let line = if display.is_empty() {
                A11yTextLine::Owned(app.shape_text_interactive("", font, size, self.direction)?)
            } else {
                let scale = self.last_raster_scale;
                A11yTextLine::Painted(self.input_line(app, &display, font, size, scale)?)
            };
            Some(vec![line])
        })?;
        // While composing, the caret sits in the preedit and nothing is selected.
        let (anchor, focus) = if self.preedit.is_empty() {
            let caret = byte_to_char_index(&self.text, self.cursor);
            let anchor = self
                .selection_anchor
                .map_or(caret, |byte| byte_to_char_index(&self.text, byte));
            (anchor, caret)
        } else {
            let caret = byte_to_char_index(&self.text, self.composition_range().start)
                + self.preedit[..self.preedit_caret_byte()].chars().count() as i32;
            (caret, caret)
        };
        Some(A11yTextSpec {
            layout,
            origin: Point::new(
                px(self.last_text_origin.x.0 - self.scroll_x),
                self.last_text_origin.y,
            ),
            anchor: (0, anchor),
            focus: (0, focus),
        })
    }

    /// The accessible text of a text area that shows its placeholder: one empty line.
    pub(crate) fn a11y_empty_text(
        &self,
        app: &App,
        line_height: f32,
        origin: Point<Pixels>,
    ) -> Option<A11yTextSpec> {
        let layout = self.a11y_text_layout(app, "", None, line_height, |font, size| {
            let line = app.shape_text_interactive("", font, size, self.direction)?;
            Some(vec![A11yTextLine::Owned(line)])
        })?;
        Some(A11yTextSpec {
            layout,
            origin,
            anchor: (0, 0),
            focus: (0, 0),
        })
    }

    /// The accessible text of a text area: every visual line of `display`, the displayed text,
    /// laid out at `wrap`. `anchor` and `caret` are UTF-8 offsets into `display`, and
    /// `caret_line` is the visual line the caret is painted on.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn a11y_area_text(
        &self,
        app: &App,
        display: &str,
        wrap: Option<f32>,
        line_height: f32,
        origin: Point<Pixels>,
        anchor: usize,
        caret: usize,
        caret_line: usize,
    ) -> Option<A11yTextSpec> {
        let editable = self.editable_text(display, app);
        let lines = editable.visual_lines(wrap);
        let layout = self.a11y_text_layout(app, display, wrap, line_height, |_, _| {
            lines
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    // A hard-broken line that is not the last one ends at a newline.
                    let ends_at_newline = line.hard_break && index + 1 < lines.len();
                    editable
                        .a11y_line(line, ends_at_newline)
                        .map(A11yTextLine::Owned)
                })
                .collect()
        })?;
        let anchor_line = if anchor == caret {
            caret_line
        } else {
            Self::visual_line_index_for_byte(&lines, anchor, false)
        };
        Some(A11yTextSpec {
            layout,
            origin,
            anchor: (anchor_line, editable.char_of(anchor) as i32),
            focus: (caret_line, editable.char_of(caret) as i32),
        })
    }

    fn input_line(
        &self,
        app: &App,
        text: &str,
        font: FontId,
        size: u32,
        scale: f32,
    ) -> Option<Rc<EditableLineGeometry>> {
        let mut memo = self.input_line_memo.borrow_mut();
        if !app.text_engine()?.is_font_valid(font) {
            *memo = None;
            return None;
        }
        if let Some(hit) = memo.as_ref()
            && hit.text == text
            && hit.font == font
            && hit.size == size
            && hit.scale == scale.to_bits()
            && hit.direction == self.direction
            && hit.engine_generation == app.text_engine_generation
        {
            return Some(Rc::clone(&hit.geometry));
        }
        let geometry = Rc::new(EditableLineGeometry::new(app.shape_text_interactive(
            text,
            font,
            size,
            self.direction,
        )?));
        *memo = Some(InputLineMemo {
            text: text.to_owned(),
            font,
            size,
            scale: scale.to_bits(),
            direction: self.direction,
            engine_generation: app.text_engine_generation,
            geometry: Rc::clone(&geometry),
        });
        Some(geometry)
    }

    pub(crate) fn visual_line_index_for_byte(
        lines: &[VisualLine],
        byte_pos: usize,
        affinity_end: bool,
    ) -> usize {
        if lines.is_empty() {
            return 0;
        }
        for (i, line) in lines.iter().enumerate() {
            if byte_pos < line.byte_range.start {
                return i.saturating_sub(1);
            }
            if byte_pos < line.byte_range.end {
                return i;
            }
            if byte_pos == line.byte_range.end {
                // On a soft wrap boundary, byte_pos equals both line[i].end and line[i+1].start.
                let next_starts_here = lines
                    .get(i + 1)
                    .is_some_and(|next| next.byte_range.start == byte_pos);
                if !next_starts_here || affinity_end {
                    return i;
                }
            }
        }
        lines.len() - 1
    }

    fn move_vertical_visual_lines(
        &mut self,
        delta_lines: isize,
        extend_selection: bool,
        app: &App,
    ) {
        let (editable, lines) = self.layout_lines(app);
        let cursor = self.layout_byte(self.cursor);
        let cur_line_idx =
            Self::visual_line_index_for_byte(&lines, cursor, self.caret_affinity_end);
        let cur_line = &lines[cur_line_idx];
        let target_x = match self.desired_x {
            Some(x) => x,
            None => {
                let x = editable.caret_x(cur_line, cursor, self.caret_affinity_end);
                self.desired_x = Some(x);
                x
            }
        };

        if delta_lines < 0 && cur_line_idx == 0 {
            self.caret_affinity_end = false;
            self.move_cursor_to(0, extend_selection);
            return;
        }
        if delta_lines > 0 && cur_line_idx + 1 >= lines.len() {
            self.caret_affinity_end = false;
            self.move_cursor_to(self.text.len(), extend_selection);
            return;
        }

        let target_line_idx = if delta_lines < 0 {
            cur_line_idx.saturating_sub((-delta_lines) as usize)
        } else {
            (cur_line_idx + delta_lines as usize).min(lines.len() - 1)
        };
        let target_line = &lines[target_line_idx];
        let new_byte = editable.hit_test(target_line, target_x);
        self.caret_affinity_end = !target_line.hard_break && new_byte == target_line.byte_range.end;
        self.move_cursor_to(self.committed_byte(new_byte), extend_selection);
    }

    pub(crate) fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        app: &App,
    ) -> (
        bool,
        bool,
        Option<TextChangeHandler>,
        Option<TextSubmitHandler>,
    ) {
        if self.disabled {
            return (false, false, None, None);
        }
        let mods = ev.keystroke.modifiers;
        let primary = mods.contains(Modifiers::CTRL) || mods.contains(Modifiers::META);
        let shift = mods.contains(Modifiers::SHIFT);
        // Left/Right are visual. In a line that mixes directions the caret follows the shaped
        // visual order; otherwise right-to-left text swaps them for logical steps.
        let raw_key = ev.keystroke.key.as_str();
        let rtl = matches!(raw_key, "left" | "right") && self.is_rtl(app);
        let key = match (raw_key, rtl) {
            ("left", true) => "right",
            ("right", true) => "left",
            (k, _) => k,
        };
        let mut changed = false;
        let mut submitted = false;

        match key {
            "left" | "right" => {
                self.desired_x = None;
                let forward = key == "right";
                let visual_right = raw_key == "right";
                let collapsing = !shift && !self.selected_range().is_empty();
                let visual = if collapsing {
                    self.visual_selection_collapse(visual_right, rtl, app)
                } else {
                    self.visual_horizontal_move(visual_right, primary, rtl, app)
                };
                if let Some(pos) = visual {
                    self.caret_affinity_end = pos.upstream;
                    self.move_cursor_to(pos.byte, shift);
                } else if collapsing {
                    self.caret_affinity_end = false;
                    let range = self.selected_range();
                    let edge = if forward { range.end } else { range.start };
                    self.move_cursor_to(edge, false);
                } else {
                    self.caret_affinity_end = false;
                    let target = match (forward, primary) {
                        (true, true) => self.next_word_byte(self.cursor, app),
                        (true, false) => self.next_grapheme_byte(self.cursor, app),
                        (false, true) => self.prev_word_byte(self.cursor, app),
                        (false, false) => self.prev_grapheme_byte(self.cursor, app),
                    };
                    self.move_cursor_to(target, shift);
                }
            }
            "up" if self.multiline => {
                self.move_vertical_visual_lines(-1, shift, app);
            }
            "down" if self.multiline => {
                self.move_vertical_visual_lines(1, shift, app);
            }
            "pageup" if self.multiline => {
                let page = (self.last_viewport_height / self.last_line_height.max(1.0))
                    .floor()
                    .max(1.0) as isize;
                self.move_vertical_visual_lines(-page, shift, app);
            }
            "pagedown" if self.multiline => {
                let page = (self.last_viewport_height / self.last_line_height.max(1.0))
                    .floor()
                    .max(1.0) as isize;
                self.move_vertical_visual_lines(page, shift, app);
            }
            "home" => {
                self.desired_x = None;
                let prev_affinity = self.caret_affinity_end;
                self.caret_affinity_end = false;
                if self.multiline && !primary {
                    let (_, lines) = self.layout_lines(app);
                    let cursor = self.layout_byte(self.cursor);
                    let idx = Self::visual_line_index_for_byte(&lines, cursor, prev_affinity);
                    let start = self.committed_byte(lines[idx].byte_range.start);
                    self.move_cursor_to(start, shift);
                } else {
                    self.move_cursor_to(0, shift);
                }
            }
            "end" => {
                self.desired_x = None;
                if self.multiline && !primary {
                    let (_, lines) = self.layout_lines(app);
                    let cursor = self.layout_byte(self.cursor);
                    let idx =
                        Self::visual_line_index_for_byte(&lines, cursor, self.caret_affinity_end);
                    let end = self.committed_byte(lines[idx].byte_range.end);
                    self.caret_affinity_end = !lines[idx].hard_break;
                    self.move_cursor_to(end, shift);
                } else {
                    self.caret_affinity_end = false;
                    self.move_cursor_to(self.text.len(), shift);
                }
            }
            "backspace" => {
                if !self.read_only {
                    self.desired_x = None;
                    self.caret_affinity_end = false;
                    if !self.selected_range().is_empty() {
                        self.push_undo_snapshot();
                        self.delete_selection();
                        changed = true;
                    } else if self.cursor > 0 {
                        let target = if primary {
                            self.prev_word_byte(self.cursor, app)
                        } else {
                            self.prev_grapheme_byte(self.cursor, app)
                        };
                        self.push_undo_snapshot();
                        self.replace_committed(target..self.cursor, "");
                        self.cursor = target;
                        changed = true;
                    }
                }
            }
            "delete" => {
                if !self.read_only {
                    self.desired_x = None;
                    self.caret_affinity_end = false;
                    if !self.selected_range().is_empty() {
                        self.push_undo_snapshot();
                        self.delete_selection();
                        changed = true;
                    } else if self.cursor < self.text.len() {
                        let target = if primary {
                            self.next_word_byte(self.cursor, app)
                        } else {
                            self.next_grapheme_byte(self.cursor, app)
                        };
                        self.push_undo_snapshot();
                        self.replace_committed(self.cursor..target, "");
                        changed = true;
                    }
                }
            }
            "enter" => {
                if self.multiline {
                    if primary && self.submit_on_ctrl_enter {
                        submitted = true;
                    } else if !self.read_only && self.insert_text("\n") {
                        changed = true;
                    }
                } else {
                    submitted = true;
                }
            }
            "z" if primary && shift => {
                if self.redo() {
                    self.desired_x = None;
                    self.caret_affinity_end = false;
                    changed = true;
                }
            }
            "z" if primary => {
                if self.undo() {
                    self.desired_x = None;
                    self.caret_affinity_end = false;
                    changed = true;
                }
            }
            "y" if primary => {
                if self.redo() {
                    self.desired_x = None;
                    self.caret_affinity_end = false;
                    changed = true;
                }
            }
            "a" if primary => {
                self.desired_x = None;
                self.caret_affinity_end = false;
                self.select_all();
            }
            "c" if primary => {
                if !self.masked {
                    let sel = self.selected_text();
                    if !sel.is_empty() {
                        app.set_clipboard(sel);
                    }
                }
            }
            "x" if primary => {
                if !self.masked {
                    let sel = self.selected_text().to_string();
                    if !sel.is_empty() {
                        app.set_clipboard(&sel);
                        if !self.read_only {
                            self.push_undo_snapshot();
                            if self.delete_selection() {
                                changed = true;
                            }
                        }
                    }
                }
            }
            "v" if primary => {
                if !self.read_only {
                    let clip = app.clipboard();
                    if self.insert_text(&clip) {
                        changed = true;
                    }
                }
            }
            _ => {
                return (false, false, None, None);
            }
        }

        window.stop_propagation();
        window.mark_dirty();
        self.needs_scroll_to_caret = true;
        let on_change = if changed {
            self.on_change.clone()
        } else {
            None
        };
        let on_submit = if submitted {
            self.on_submit.clone()
        } else {
            None
        };
        (changed, submitted, on_change, on_submit)
    }

    /// Returns whether the text changed.
    pub(crate) fn handle_text_input(&mut self, ev: &TextInputEvent, window: &mut Window) -> bool {
        if self.disabled || self.read_only {
            return false;
        }
        // An IME commit always ends the composition, even if the text is then rejected (for
        // example by max_length); otherwise the stale preedit stays on screen.
        if ev.from_ime && !self.preedit.is_empty() {
            self.clear_preedit();
            self.preedit_cursor = (0, 0);
            window.mark_dirty();
        }
        if self.insert_text(&ev.text) {
            window.stop_propagation();
            window.mark_dirty();
            return true;
        }
        false
    }

    pub(crate) fn handle_ime_preedit(&mut self, ev: &ImePreeditEvent, window: &mut Window) {
        if self.disabled || self.read_only {
            return;
        }
        self.preedit_graphemes.take();
        self.preedit = ev.text.clone();
        self.preedit_cursor = (ev.cursor_start, ev.cursor_end);
        window.stop_propagation();
        window.mark_dirty();
        self.needs_scroll_to_caret = true;
    }

    /// Settles an active IME composition before a pointer press or drag moves the caret, so
    /// the pointer hit-tests the committed text it then edits. The preedit is committed as
    /// typed in place of the composition range, the way native text fields finalize a
    /// composition on click, and the platform IME is reset so it drops its own copy of the
    /// composition instead of composing on at the new caret or committing it again. Returns
    /// whether the text changed.
    pub(crate) fn settle_composition(&mut self, window: &mut Window) -> bool {
        if self.preedit.is_empty() {
            return false;
        }
        self.preedit_graphemes.take();
        let preedit = std::mem::take(&mut self.preedit);
        self.preedit_cursor = (0, 0);
        window.reset_ime();
        window.mark_dirty();
        self.insert_text(&preedit)
    }

    /// The `on_change` handler and the text to pass it after an edit, if `changed`.
    pub(crate) fn change_notification(&self, changed: bool) -> Option<(TextChangeHandler, String)> {
        if !changed {
            return None;
        }
        self.on_change.clone().map(|cb| (cb, self.text.clone()))
    }

    pub(crate) fn hit_test_multiline(
        &self,
        local_x: f32,
        local_y: f32,
        app: &App,
    ) -> (usize, bool) {
        let (editable, lines) = self.layout_lines(app);
        if lines.is_empty() {
            return (0, false);
        }
        let line_h = self.last_line_height.max(1.0);
        let scroll = self.scroll_handle.offset();
        let row =
            (((local_y + scroll.y.0) / line_h).floor().max(0.0) as usize).min(lines.len() - 1);
        let line = &lines[row];
        let abs_byte = editable.hit_test(line, (local_x + scroll.x.0).max(0.0));
        let aff_end = !line.hard_break && abs_byte == line.byte_range.end;
        (self.committed_byte(abs_byte), aff_end)
    }

    /// Handles a press in a text area, returning whether settling a composition changed the
    /// text.
    pub(crate) fn handle_mouse_down_multiline(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        app: &App,
    ) -> bool {
        if self.disabled || ev.button != MouseButton::Left {
            return false;
        }
        let changed = self.settle_composition(window);
        self.desired_x = None;
        let local_x = ev.position.x.0 - self.last_text_origin.x.0;
        let local_y = ev.position.y.0 - self.last_text_origin.y.0;
        let (pos, aff_end) = self.hit_test_multiline(local_x, local_y, app);
        match ev.click_count {
            3.. => {
                // Select current visual line.
                let (_, lines) = self.layout_lines(app);
                let idx = Self::visual_line_index_for_byte(&lines, self.layout_byte(pos), aff_end);
                let line = &lines[idx];
                self.selection_anchor = Some(self.committed_byte(line.byte_range.start));
                self.cursor = self.committed_byte(line.byte_range.end);
                self.caret_affinity_end = !line.hard_break;
                self.dragging = false;
            }
            2 => {
                let range = self.word_range_at(pos, app);
                if !range.is_empty() {
                    self.selection_anchor = Some(range.start);
                    self.cursor = range.end;
                    self.caret_affinity_end = false;
                } else {
                    self.caret_affinity_end = aff_end;
                    self.move_cursor_to(pos, false);
                }
                self.dragging = false;
            }
            _ => {
                let extend = ev.modifiers.contains(Modifiers::SHIFT);
                self.caret_affinity_end = aff_end;
                self.move_cursor_to(pos, extend);
                self.dragging = true;
                window.capture_pointer_with_on_cancel(|_, _| {});
            }
        }
        window.mark_dirty();
        changed
    }

    /// Extends a drag selection in a text area, returning whether settling a composition that
    /// started during the drag changed the text.
    pub(crate) fn handle_mouse_move_multiline(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        app: &App,
    ) -> bool {
        if self.disabled || !self.end_drag_without_capture(window) {
            return false;
        }
        let changed = self.settle_composition(window);
        let local_x = ev.position.x.0 - self.last_text_origin.x.0;
        let local_y = ev.position.y.0 - self.last_text_origin.y.0;
        let (pos, aff_end) = self.hit_test_multiline(local_x, local_y, app);
        self.caret_affinity_end = aff_end;
        self.move_cursor_to(pos, true);
        window.mark_dirty();
        changed
    }

    /// Returns whether a drag selection is still in progress. The drag lasts only while this
    /// element holds the pointer capture its press took, so a capture cancelled by window blur
    /// or a modal ends it even when the release lands elsewhere.
    fn end_drag_without_capture(&mut self, window: &Window) -> bool {
        if self.dragging && !window.dispatching_element_has_pointer_capture() {
            self.dragging = false;
        }
        self.dragging
    }

    pub(crate) fn handle_mouse_up(&mut self, ev: &MouseUpEvent, window: &mut Window) {
        if ev.button == MouseButton::Left && self.dragging {
            self.dragging = false;
            window.release_pointer_capture();
        }
    }

    /// Handles a press in a text input, returning whether settling a composition changed the
    /// text.
    fn handle_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, app: &App) -> bool {
        if self.disabled || ev.button != MouseButton::Left {
            return false;
        }
        let changed = self.settle_composition(window);
        let local_x = ev.position.x.0 - self.last_text_origin.x.0;
        let pos = self.hit_test_x(local_x, app);
        match ev.click_count {
            3.. => {
                self.select_all();
                self.dragging = false;
            }
            2 => {
                let range = self.word_range_at(pos, app);
                if !range.is_empty() {
                    self.selection_anchor = Some(range.start);
                    self.cursor = range.end;
                } else {
                    self.move_cursor_to(pos, false);
                }
                self.dragging = false;
            }
            _ => {
                let extend = ev.modifiers.contains(Modifiers::SHIFT);
                self.move_cursor_to(pos, extend);
                self.dragging = true;
                window.capture_pointer_with_on_cancel(|_, _| {});
            }
        }
        window.mark_dirty();
        changed
    }

    /// Extends a drag selection in a text input, returning whether settling a composition that
    /// started during the drag changed the text.
    fn handle_mouse_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, app: &App) -> bool {
        if self.disabled || !self.end_drag_without_capture(window) {
            return false;
        }
        let changed = self.settle_composition(window);
        let local_x = ev.position.x.0 - self.last_text_origin.x.0;
        let pos = self.hit_test_x(local_x, app);
        self.move_cursor_to(pos, true);
        window.mark_dirty();
        changed
    }
}

/// Constructs an accessible, BiDi-aware single-line [`TextInput`] element bound to `state`.
pub fn text_input(state: &Entity<TextInputState>) -> TextInput {
    TextInput {
        state: state.clone(),
        style: StyleRefinement::default(),
        selection_color: rgba(0x3b82f666),
        caret_color: rgb(0xf8fafc),
        caret_width: 2.0,
        line_metrics: None,
        placeholder_color: rgb(0x94a3b8),
        focus_border_color: rgb(0x60a5fa),
    }
}

/// Single-line text input element supporting BiDi carets, multi-span selections, IME composition,
/// clipboard copy/cut/paste, mouse drag selection, and AccessKit `TextField` semantics.
pub struct TextInput {
    state: Entity<TextInputState>,
    style: StyleRefinement,
    selection_color: Rgba,
    caret_color: Rgba,
    caret_width: f32,
    line_metrics: Option<(f32, f32)>,
    placeholder_color: Rgba,
    focus_border_color: Rgba,
}

impl TextInput {
    pub fn selection_color(mut self, color: impl Into<Rgba>) -> Self {
        self.selection_color = color.into();
        self
    }

    pub fn caret_color(mut self, color: impl Into<Rgba>) -> Self {
        self.caret_color = color.into();
        self
    }

    /// Sets the caret's width in pixels (default `2`).
    pub fn caret_width(mut self, width: f32) -> Self {
        self.caret_width = width.max(0.0);
        self
    }

    /// Lays the line out as a browser does from the font's unrounded `ascent` and `descent`:
    /// the line is each rounded to a whole pixel and summed, its baseline the rounded ascent,
    /// and the line and the caret sit on whole pixels. By default the line takes the shaped
    /// run's own metrics and is centred exactly.
    pub fn line_metrics(mut self, ascent: f32, descent: f32) -> Self {
        self.line_metrics = Some((ascent, descent));
        self
    }

    pub fn placeholder_color(mut self, color: impl Into<Rgba>) -> Self {
        self.placeholder_color = color.into();
        self
    }

    pub fn focus_border_color(mut self, color: impl Into<Rgba>) -> Self {
        self.focus_border_color = color.into();
        self
    }
}

impl Styled for TextInput {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

pub struct TextInputLayoutState {
    style: Style,
    font_size: f32,
    font_id: Option<FontId>,
    raster_scale: f32,
    glyphs: Option<Rc<[ShapedGlyph]>>,
    ascent: f32,
    text_height: f32,
    snap_line: bool,
    carets: Option<CaretInfo>,
    selection_spans: Vec<SelectionSpan>,
    preedit_spans: Vec<SelectionSpan>,
    showing_placeholder: bool,
    display_text: String,
    caret_x_logical: f32,
}

/// How far the line sits below the field's top: centred, and on a whole pixel when the line
/// follows a browser's metrics.
fn line_offset(height: f32, req: &TextInputLayoutState) -> f32 {
    let off = ((height - req.text_height) * 0.5).max(0.0);
    if req.snap_line { off.floor() } else { off }
}

/// The caret's left edge, rounded to a whole pixel when the line follows a browser's metrics.
fn caret_x(x: f32, req: &TextInputLayoutState) -> f32 {
    if req.snap_line { x.round() } else { x }
}

impl Element for TextInput {
    type RequestLayoutState = TextInputLayoutState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Integer(self.state.entity_id().raw() as usize))
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::from_refinement(&self.style);
        if style.background.is_none() {
            style.background = Some(rgb(0x1e2430));
        }
        if style.border_color.is_none() {
            style.border_color = Some(rgb(0x475569));
        }
        if style.border_widths.top.0 == 0.0
            && style.border_widths.right.0 == 0.0
            && style.border_widths.bottom.0 == 0.0
            && style.border_widths.left.0 == 0.0
        {
            style.border_widths = crate::geometry::Edges::all(px(1.0));
        }
        if matches!(style.padding.left, Length::Auto | Length::Px(0.0))
            && matches!(style.padding.right, Length::Auto | Length::Px(0.0))
        {
            style.padding.left = Length::Px(10.0);
            style.padding.right = Length::Px(10.0);
        }
        if matches!(style.padding.top, Length::Auto | Length::Px(0.0))
            && matches!(style.padding.bottom, Length::Auto | Length::Px(0.0))
        {
            style.padding.top = Length::Px(6.0);
            style.padding.bottom = Length::Px(6.0);
        }
        if style.corner_radii.top_left.0 == 0.0
            && style.corner_radii.top_right.0 == 0.0
            && style.corner_radii.bottom_right.0 == 0.0
            && style.corner_radii.bottom_left.0 == 0.0
        {
            style.corner_radii = crate::geometry::Corners::all(px(6.0));
        }
        let font_size = style
            .font_size
            .unwrap_or_else(|| window.text_style_ref().font_size)
            .0
            .max(1.0);
        let pad_top = length_px_or(style.padding.top, 6.0);
        let pad_bottom = length_px_or(style.padding.bottom, 6.0);
        if matches!(style.size.height, Length::Auto) {
            let default_h = (font_size * 1.4 + pad_top + pad_bottom).max(34.0);
            style.size.height = Length::Px(default_h);
        }
        if matches!(style.size.width, Length::Auto) {
            style.size.width = Length::Px(240.0);
        }

        let font_family = style
            .font_family
            .as_deref()
            .or(window.text_style_ref().font_family.as_deref());
        let is_bold = style
            .font_weight
            .unwrap_or_else(|| window.font_weight())
            .is_bold();
        let font_id = cx.resolve_font_with_weight(font_family, is_bold);
        let raster_scale = window.text_raster_scale();
        let phys_font_size = (font_size * raster_scale).round().max(1.0) as u32;
        let inv_scale = 1.0 / raster_scale;

        let (
            display_text,
            showing_placeholder,
            cursor_byte,
            sel_range,
            preedit_len,
            preedit_caret_chars,
            upstream,
        ) = {
            let st = self.state.read(cx);
            let display = st.display_string();
            let show_ph = display.is_empty() && !st.placeholder.is_empty();
            let text_to_shape = if show_ph {
                st.placeholder.clone()
            } else {
                display
            };
            // While composing, the caret and the preedit underline sit in the preedit, which
            // replaces the composition range in the displayed text.
            let caret_base = if st.preedit.is_empty() {
                st.cursor
            } else {
                st.composition_range().start
            };
            (
                text_to_shape,
                show_ph,
                caret_base,
                st.selected_range(),
                st.preedit.len(),
                st.preedit[..st.preedit_caret_byte()].chars().count() as i32,
                st.caret_affinity_end,
            )
        };

        let mut glyphs = None;
        let mut ascent = font_size * 0.85;
        let mut text_height = font_size * 1.25;
        let mut carets = None;
        let mut selection_spans = Vec::new();
        let mut preedit_spans = Vec::new();
        let mut caret_x_logical = 0.0f32;

        if let Some(font) = font_id
            && !display_text.is_empty()
            && let Some(shaped) = self.state.read(cx).input_line(
                cx,
                &display_text,
                font,
                phys_font_size,
                raster_scale,
            )
        {
            if let Some((_, h, asc, _)) = shaped.metrics {
                ascent = (asc * inv_scale).max(font_size * 0.75);
                text_height = (h * inv_scale).max(font_size * 1.15);
            }
            glyphs = shaped.glyphs.clone();

            if !showing_placeholder {
                let raw_text = &self.state.read(cx).text;
                let preedit_str = &self.state.read(cx).preedit;
                let caret_char = byte_to_char_index(raw_text, cursor_byte) + preedit_caret_chars;
                if let Some(ci) = shaped.carets(caret_char) {
                    let mut ci = order_split_carets(ci, upstream && preedit_len == 0);
                    scale_rect(&mut ci.leading_caret, inv_scale);
                    scale_rect(&mut ci.trailing_caret, inv_scale);
                    caret_x_logical = if ci.leading_caret.height > 0.0 {
                        ci.leading_caret.x
                    } else if ci.trailing_caret.height > 0.0 {
                        ci.trailing_caret.x
                    } else {
                        0.0
                    };
                    carets = Some(ci);
                }
                if !sel_range.is_empty() && preedit_len == 0 {
                    let s_ch = byte_to_char_index(raw_text, sel_range.start);
                    let e_ch = byte_to_char_index(raw_text, sel_range.end);
                    if let Some(spans) = shaped.selection(s_ch, e_ch) {
                        selection_spans = spans
                            .iter()
                            .map(|sp| SelectionSpan {
                                start: sp.start * inv_scale,
                                end: sp.end * inv_scale,
                            })
                            .collect();
                    }
                }
                if preedit_len > 0 {
                    let p_start = byte_to_char_index(raw_text, cursor_byte);
                    let p_end = p_start + preedit_str.chars().count() as i32;
                    if let Some(spans) = shaped.selection(p_start, p_end) {
                        preedit_spans = spans
                            .iter()
                            .map(|sp| SelectionSpan {
                                start: sp.start * inv_scale,
                                end: sp.end * inv_scale,
                            })
                            .collect();
                    }
                }
            }
        } else if !showing_placeholder {
            let approx_w = font_size * 0.58;
            let raw_text = &self.state.read(cx).text;
            let caret_chars = byte_to_char_index(raw_text, cursor_byte) + preedit_caret_chars;
            caret_x_logical = caret_chars as f32 * approx_w;
            if !sel_range.is_empty() && preedit_len == 0 {
                let s_ch = byte_to_char_index(raw_text, sel_range.start) as f32;
                let e_ch = byte_to_char_index(raw_text, sel_range.end) as f32;
                selection_spans.push(SelectionSpan {
                    start: s_ch * approx_w,
                    end: e_ch * approx_w,
                });
            }
        }

        if let Some((a, d)) = self.line_metrics {
            ascent = a.round();
            text_height = a.round() + d.round();
        }

        let lid = window.request_layout(&style, &[]);
        (
            lid,
            TextInputLayoutState {
                style,
                font_size,
                font_id,
                raster_scale,
                glyphs,
                ascent,
                text_height,
                snap_line: self.line_metrics.is_some(),
                carets,
                selection_spans,
                preedit_spans,
                showing_placeholder,
                display_text,
                caret_x_logical,
            },
        )
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let caret_width = self.caret_width;
        if window.is_inert() {
            return;
        }

        let pad_l = length_px_or(req.style.padding.left, 10.0);
        let pad_r = length_px_or(req.style.padding.right, 10.0);
        let content_x = bounds.origin.x.0 + pad_l;
        let content_w = (bounds.size.width.0 - pad_l - pad_r).max(1.0);
        let content_y = bounds.origin.y.0 + line_offset(bounds.size.height.0, req);

        let (focus_handle, disabled, read_only, label, value_for_a11y, scroll_x) = {
            let state_ent = self.state.clone();
            state_ent.update(cx, |st, _| {
                st.last_text_origin = Point::new(px(content_x), px(content_y));
                st.last_text_width = content_w;
                st.last_font_size = req.font_size;
                st.last_font_id = req.font_id;
                st.last_raster_scale = req.raster_scale;

                // Keep caret visible inside the content box via horizontal scrolling.
                let margin = 4.0;
                if req.caret_x_logical - st.scroll_x > content_w - margin {
                    st.scroll_x = (req.caret_x_logical - (content_w - margin)).max(0.0);
                } else if req.caret_x_logical < st.scroll_x {
                    st.scroll_x = req.caret_x_logical.max(0.0);
                }

                let label = st.a11y_label.clone().or_else(|| {
                    if !st.placeholder.is_empty() {
                        Some(st.placeholder.clone())
                    } else {
                        Some("Text Input".to_string())
                    }
                });
                let val = if st.masked {
                    String::new()
                } else {
                    st.text.clone()
                };
                (
                    st.focus_handle.clone(),
                    st.disabled,
                    st.read_only,
                    label,
                    val,
                    st.scroll_x,
                )
            })
        };

        // A field that shows its placeholder holds no text, and says so with an empty line.
        let a11y_text = self.state.read(cx).a11y_line_text(cx, req.text_height);

        let is_focused = window.focused_id() == Some(focus_handle.id);
        if is_focused && !disabled && !read_only {
            let caret_screen_x = caret_x(content_x + req.caret_x_logical - scroll_x, req);
            window.set_ime_active(
                true,
                Bounds::new(
                    Point::new(px(caret_screen_x), px(content_y)),
                    crate::geometry::Size::new(px(caret_width), px(req.text_height)),
                ),
            );
        }

        // Register focusable tab stop, hitbox (IBeam cursor), and dispatch listeners.
        let focus_id = if disabled {
            None
        } else {
            window.register_focus(&focus_handle);
            Some(focus_handle.id)
        };
        let element_key = id.map(GlobalElementId::stable_hash);
        let dispatch_node = window.push_dispatch_node();
        let cursor = if disabled {
            CursorShape::Arrow
        } else {
            CursorShape::IBeam
        };
        let hitbox = window.insert_hitbox(
            bounds,
            HitboxBehavior::Normal,
            Some(cursor),
            Some(dispatch_node),
            element_key,
        );

        let node = window.dispatch_node_mut(dispatch_node);
        node.element_key = element_key;
        node.bounds = bounds;
        node.hitbox_id = Some(hitbox);
        node.focus_id = focus_id;

        // Handle editing keys in Capture phase so app-wide keymap bindings cannot steal
        // Backspace, Delete, arrow keys, Home/End, or Ctrl/Cmd+A/C/X/V/Z/Y while focused.
        let st_key = self.state.clone();
        node.key_down.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let (on_change, on_submit, snapshot) = st_key.update(app, |st, cx| {
                let (changed, _, oc, os) = st.handle_key_down(ev, win, cx.app());
                let snap = if oc.is_some() || os.is_some() {
                    Some(st.text.clone())
                } else {
                    None
                };
                // Observers and other windows showing this input must hear about every edit,
                // whether or not an on_change handler is installed.
                if changed {
                    cx.notify();
                }
                (oc, os, snap)
            });
            if let Some(text) = snapshot {
                if let Some(cb) = on_change {
                    cb(&text, win, app);
                }
                if let Some(cb) = on_submit {
                    cb(&text, win, app);
                }
            }
        }));

        let st_text = self.state.clone();
        node.text_input.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            // Regular printable keys without IME may arrive via KeyDown(key_char) AND/OR TextInput.
            // To avoid duplicate insertion when both are dispatched, only insert when `from_ime`
            // is true OR when the last key event did not carry key_char; wait: Godot emits TextInput
            // without key_char on Wayland/X11, and Key with unicode. Let's handle TextInput when
            // `from_ime` is true or directly here (and KeyDown skips when TextInput handles it).
            let (on_change, snapshot) = st_text.update(app, |st, cx| {
                if st.handle_text_input(ev, win) {
                    cx.notify();
                    (st.on_change.clone(), Some(st.text.clone()))
                } else {
                    (None, None)
                }
            });
            if let (Some(cb), Some(text)) = (on_change, snapshot) {
                cb(&text, win, app);
            }
        }));

        let st_pre = self.state.clone();
        node.ime_preedit.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            st_pre.update(app, |st, cx| {
                st.handle_ime_preedit(ev, win);
                cx.notify();
            });
        }));

        let st_md = self.state.clone();
        node.mouse_down.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let notify = st_md.update(app, |st, cx| {
                let changed = st.handle_mouse_down(ev, win, cx.app());
                cx.notify();
                st.change_notification(changed)
            });
            if let Some((cb, text)) = notify {
                cb(&text, win, app);
            }
        }));

        let st_mm = self.state.clone();
        node.mouse_move.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let notify = st_mm.update(app, |st, cx| {
                let changed = st.handle_mouse_move(ev, win, cx.app());
                cx.notify();
                st.change_notification(changed)
            });
            if let Some((cb, text)) = notify {
                cb(&text, win, app);
            }
        }));

        let st_mu = self.state.clone();
        node.mouse_up.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            st_mu.update(app, |st, cx| {
                st.handle_mouse_up(ev, win);
                cx.notify();
            });
        }));

        let st_blur = self.state.clone();
        node.focus_change.push(Rc::new(move |focused, win, app| {
            if !focused {
                win.set_ime_active(false, Bounds::default());
                st_blur.update(app, |st, cx| {
                    st.dragging = false;
                    st.clear_preedit();
                    cx.notify();
                });
            }
        }));

        window.pop_dispatch_node();
        if focus_id.is_some() {
            window.pop_focus();
        }

        // Publish AccessKit TextField node with SetValue action support.
        let parent_key = window.current_accessibility_parent();
        let a11y_key =
            window.next_accessibility_key(element_key, focus_id, AccessibilityRole::TextField);
        let st_a11y = self.state.clone();
        let on_set_value = if !disabled && !read_only {
            Some(Rc::new(move |val: &str, win: &mut Window, app: &mut App| {
                let (oc, text) = st_a11y.update(app, |st, cx| {
                    st.set_text(val);
                    cx.notify();
                    (st.on_change.clone(), st.text.clone())
                });
                win.mark_dirty();
                if let Some(cb) = oc {
                    cb(&text, win, app);
                }
            }) as crate::a11y::A11yValueHandler)
        } else {
            None
        };

        window.push_accessibility_node(AccessibilityNodeSpec {
            key: a11y_key,
            parent_key,
            role: AccessibilityRole::TextField,
            name: label,
            description: None,
            value: Some(value_for_a11y),
            tooltip: None,
            bounds,
            focus_id,
            disabled,
            hidden: false,
            modal: false,
            busy: false,
            live: false,
            read_only,
            checked: None,
            selected: None,
            expanded: None,
            numeric_value: None,
            labelled_by: Vec::new(),
            described_by: Vec::new(),
            active_descendant: None,
            text: a11y_text,
            on_click: None,
            on_set_value,
            on_set_numeric_value: None,
            on_increment: None,
            on_decrement: None,
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let caret_width = self.caret_width;
        let (focus_id, scroll_x, disabled) = {
            let st = self.state.read(cx);
            (st.focus_handle.id, st.scroll_x, st.disabled)
        };
        let is_focused = !disabled && window.focused_id() == Some(focus_id);

        // Box background + border (high-contrast focus border when focused).
        let border_color = if is_focused {
            self.focus_border_color
        } else {
            req.style.border_color.unwrap_or(rgb(0x475569))
        };
        let border_widths = if is_focused {
            crate::geometry::Edges::all(px(2.0))
        } else {
            req.style.border_widths
        };
        if let Some(bg) = req.style.background {
            window.paint_quad(PaintQuad {
                bounds,
                corner_radii: req.style.corner_radii,
                background: bg,
                border_widths,
                border_color,
                border_style: req.style.border_style,
            });
        }

        let pad_l = length_px_or(req.style.padding.left, 10.0);
        let pad_r = length_px_or(req.style.padding.right, 10.0);
        let pad_t = length_px_or(req.style.padding.top, 6.0);
        let pad_b = length_px_or(req.style.padding.bottom, 6.0);
        let clip_bounds = Bounds::new(
            Point::new(px(bounds.origin.x.0 + pad_l), px(bounds.origin.y.0 + pad_t)),
            crate::geometry::Size::new(
                px((bounds.size.width.0 - pad_l - pad_r).max(0.0)),
                px((bounds.size.height.0 - pad_t - pad_b).max(0.0)),
            ),
        );

        let text_x = bounds.origin.x.0 + pad_l - scroll_x;
        let text_y = bounds.origin.y.0 + line_offset(bounds.size.height.0, req);
        let baseline_y = text_y + req.ascent;
        let text_color = if req.showing_placeholder {
            self.placeholder_color
        } else {
            req.style
                .text_color
                .unwrap_or_else(|| window.text_style_ref().color)
        };

        let sel_color = self.selection_color;
        let caret_color = self.caret_color;
        let selection_spans = &req.selection_spans;
        let preedit_spans = &req.preedit_spans;
        let glyphs = req.glyphs.as_deref();
        let carets = req.carets;
        let caret_x_logical = req.caret_x_logical;
        let text_height = req.text_height;
        let raster_scale = req.raster_scale;
        let _display_len = req.display_text.len();

        window.with_content_mask(clip_bounds, |win| {
            // 1. Visual BiDi selection spans.
            for span in selection_spans {
                let x0 = text_x + span.start.min(span.end);
                let w = (span.end - span.start).abs().max(1.0);
                win.paint_quad(fill(
                    Bounds::new(
                        Point::new(px(x0), px(text_y)),
                        crate::geometry::Size::new(px(w), px(text_height)),
                    ),
                    sel_color,
                ));
            }

            // 2. Shaped glyphs.
            if let Some(gs) = glyphs
                && !gs.is_empty()
            {
                win.scene_mut().insert_shaped_glyphs_scaled(
                    gs,
                    text_x,
                    baseline_y,
                    text_color.to_array(),
                    raster_scale,
                );
            }

            // 3. IME preedit underline.
            for span in preedit_spans {
                let x0 = text_x + span.start.min(span.end);
                let w = (span.end - span.start).abs().max(1.0);
                let ul = UnderlineStyle {
                    thickness: px(1.5),
                    color: Some(caret_color),
                    wavy: false,
                };
                win.scene_mut().insert_underline(
                    Rect::new(x0, baseline_y + 2.0, w, ul.thickness.0),
                    caret_color.to_array(),
                    ul.thickness.0,
                    false,
                );
            }

            // 4. Caret when focused: the full line at the affinity's x, plus a thin marker for
            // the other half of a caret split by a run boundary.
            if is_focused {
                win.paint_quad(fill(
                    Bounds::new(
                        Point::new(px(caret_x(text_x + caret_x_logical, req)), px(text_y)),
                        crate::geometry::Size::new(px(caret_width), px(text_height)),
                    ),
                    caret_color,
                ));
                if let Some(secondary) = carets.as_ref().and_then(split_caret_secondary) {
                    win.paint_quad(fill(
                        Bounds::new(
                            Point::new(px(text_x + secondary.x), px(baseline_y + secondary.y)),
                            crate::geometry::Size::new(px(1.5), px(secondary.height)),
                        ),
                        caret_color.opacity(0.65),
                    ));
                }
            }
        });
    }
}

pub(crate) fn length_px_or(len: Length, default: f32) -> f32 {
    match len {
        Length::Px(v) => v,
        _ => default,
    }
}

fn scale_rect(r: &mut Rect, scale: f32) {
    r.x *= scale;
    r.y *= scale;
    r.width *= scale;
    r.height *= scale;
}

fn sanitize_single_line(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect()
}

fn sanitize_for_mode(s: &str, multiline: bool) -> String {
    if !multiline {
        return sanitize_single_line(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\0' => {}
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            other => out.push(other),
        }
    }
    out
}

fn truncate_to_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// One [`MASK_CHAR`] per character of `s`.
fn mask(s: &str) -> String {
    std::iter::repeat_n(MASK_CHAR, s.chars().count()).collect()
}

/// The byte offset in [`mask`]`(s)` matching `byte_idx` in `s`.
fn masked_byte(s: &str, byte_idx: usize) -> usize {
    byte_to_char_index(s, byte_idx) as usize * MASK_CHAR.len_utf8()
}

fn byte_to_char_index(s: &str, byte_idx: usize) -> i32 {
    let clamped = byte_idx.min(s.len());
    s[..clamped].chars().count() as i32
}

fn char_to_byte_index(s: &str, char_idx: i32) -> usize {
    if char_idx <= 0 {
        return 0;
    }
    s.char_indices()
        .nth(char_idx as usize)
        .map_or(s.len(), |(b, _)| b)
}

fn next_char_boundary(s: &str, byte_idx: usize) -> usize {
    if byte_idx >= s.len() {
        return s.len();
    }
    s[byte_idx..]
        .chars()
        .next()
        .map_or(s.len(), |c| byte_idx + c.len_utf8())
}

fn fallback_next_word(s: &str, byte_idx: usize) -> usize {
    let mut it = s[byte_idx.min(s.len())..].char_indices().peekable();
    while let Some(&(_, c)) = it.peek() {
        if c.is_whitespace() {
            it.next();
        } else {
            break;
        }
    }
    while let Some(&(_, c)) = it.peek() {
        if !c.is_whitespace() {
            it.next();
        } else {
            break;
        }
    }
    it.peek().map_or(s.len(), |&(rel, _)| byte_idx + rel)
}

fn fallback_prev_word(s: &str, byte_idx: usize) -> usize {
    let slice = &s[..byte_idx.min(s.len())];
    let mut chars: Vec<(usize, char)> = slice.char_indices().collect();
    while let Some(&(_, c)) = chars.last() {
        if c.is_whitespace() {
            chars.pop();
        } else {
            break;
        }
    }
    while let Some(&(_, c)) = chars.last() {
        if !c.is_whitespace() {
            chars.pop();
        } else {
            break;
        }
    }
    chars.last().map_or(0, |&(b, c)| b + c.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::{IntoElement, Render};
    use crate::elements::div;
    use crate::geometry::Size;
    use gedk_platform::{KeyLocation, PlatformEvent, WindowId, key_name_to_keycode};

    struct TestForm {
        input: Entity<TextInputState>,
    }

    impl Render for TestForm {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p(px(16.0))
                .child(text_input(&self.input).w(px(300.0)))
        }
    }

    fn send_key(
        win: &mut Window,
        app: &mut App,
        key: &str,
        unicode: Option<char>,
        modifiers: Modifiers,
    ) {
        let kc = key_name_to_keycode(key).unwrap_or(0);
        win.handle_platform_event(
            &PlatformEvent::Key {
                window_id: WindowId::PRIMARY,
                keycode: kc,
                physical_keycode: kc,
                unicode,
                location: KeyLocation::Unspecified,
                pressed: true,
                echo: false,
                modifiers,
            },
            app,
        );
    }

    #[test]
    fn text_input_typing_selection_clipboard_ime_and_submit() {
        let mut app = App::new();
        let submitted = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let sub_clone = Rc::clone(&submitted);
        let input = app.new_entity(|cx| {
            TextInputState::new(cx)
                .placeholder("Enter name")
                .a11y_label("Name")
                .on_submit(move |val, _, _| sub_clone.borrow_mut().push(val.to_string()))
        });
        let form = app.new_entity(|_| TestForm {
            input: input.clone(),
        });
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(200.0)), 1.0);
        win.draw(&form, &mut app);

        // Focus via Tab.
        send_key(&mut win, &mut app, "tab", None, Modifiers::empty());
        assert_eq!(win.focused_id(), Some(input.read(&app).focus_handle().id));

        // Type "Hello" via PlatformEvent::TextInput (matching real backend key+text delivery).
        for ch in ['H', 'e', 'l', 'l', 'o'] {
            send_key(
                &mut win,
                &mut app,
                &ch.to_lowercase().to_string(),
                Some(ch),
                Modifiers::empty(),
            );
            win.handle_platform_event(
                &PlatformEvent::TextInput {
                    window_id: WindowId::PRIMARY,
                    text: ch.to_string(),
                },
                &mut app,
            );
        }
        assert_eq!(input.read(&app).text(), "Hello");

        // IME preedit + commit.
        win.handle_platform_event(
            &PlatformEvent::ImePreedit {
                window_id: WindowId::PRIMARY,
                text: "せかい".to_string(),
                cursor_start: 0,
                cursor_end: 3,
            },
            &mut app,
        );
        assert_eq!(input.read(&app).preedit(), "せかい");
        win.handle_platform_event(
            &PlatformEvent::ImeCommit {
                window_id: WindowId::PRIMARY,
                text: "世界".to_string(),
            },
            &mut app,
        );
        assert_eq!(input.read(&app).preedit(), "");
        assert_eq!(input.read(&app).text(), "Hello世界");

        // Ctrl+A, Ctrl+C, Backspace, Ctrl+V round-trip via MemoryPlatformHost clipboard.
        send_key(&mut win, &mut app, "a", Some('a'), Modifiers::CTRL);
        assert_eq!(input.read(&app).selected_text(), "Hello世界");
        send_key(&mut win, &mut app, "c", Some('c'), Modifiers::CTRL);
        assert_eq!(app.clipboard(), "Hello世界");
        send_key(&mut win, &mut app, "backspace", None, Modifiers::empty());
        assert_eq!(input.read(&app).text(), "");
        send_key(&mut win, &mut app, "v", Some('v'), Modifiers::CTRL);
        assert_eq!(input.read(&app).text(), "Hello世界");

        // Enter submits.
        send_key(&mut win, &mut app, "enter", None, Modifiers::empty());
        assert_eq!(submitted.borrow().as_slice(), &["Hello世界"]);

        // Undo / redo (Ctrl+Z, Ctrl+Shift+Z).
        send_key(&mut win, &mut app, "z", Some('z'), Modifiers::CTRL);
        assert_eq!(input.read(&app).text(), "");
        send_key(
            &mut win,
            &mut app,
            "z",
            Some('z'),
            Modifiers::CTRL | Modifiers::SHIFT,
        );
        assert_eq!(input.read(&app).text(), "Hello世界");
    }

    #[test]
    fn incremental_graphemes_match_icu_after_arbitrary_splices() {
        let atoms = [
            "a",
            "漢",
            "\u{600}",
            "\u{301}",
            "\r\n",
            "🇦",
            "🇧🇨",
            "👩‍💻",
            "क्‍",
            "क",
        ];
        for left in atoms {
            for right in atoms {
                let original = format!("{left}{right}{left}{right}");
                let chars: Vec<_> = original
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain([original.len()])
                    .collect();
                for &start in &chars {
                    for &end in chars.iter().filter(|&&b| b >= start) {
                        for replacement in ["", "漢", "\u{301}", "🇦", "‍क"] {
                            let mut text = original.clone();
                            let mut boundaries = GraphemeBoundaries::new(&text);
                            text.replace_range(start..end, replacement);
                            boundaries.replace(&text, start..end, replacement.len());
                            let expected = GraphemeBoundaries::new(&text);
                            assert_eq!(
                                boundaries.offsets(),
                                expected.offsets(),
                                "{original:?} {start}..{end} -> {replacement:?}"
                            );
                            for byte in 0..=text.len() + 1 {
                                assert_eq!(boundaries.next(byte), expected.next(byte));
                                assert_eq!(boundaries.previous(byte), expected.previous(byte));
                                assert_eq!(boundaries.contains(byte), expected.contains(byte));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn incremental_graphemes_follow_edits_across_the_gap() {
        let mut text = "漢字🇦🇧👩‍💻क्‍क\r\nW\u{301}".repeat(8);
        let mut boundaries = GraphemeBoundaries::new(&text);
        let replacements = ["", "漢", "🇦", "\u{301}", "‍क", "\r\n"];
        let mut seed = 42u64;
        for n in 0..1000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let chars: Vec<_> = text
                .char_indices()
                .map(|(i, _)| i)
                .chain([text.len()])
                .collect();
            let first = seed as usize % chars.len();
            let last = (first + (seed >> 32) as usize % 4).min(chars.len() - 1);
            let range = chars[first]..chars[last];
            let replacement = replacements[n % replacements.len()];
            text.replace_range(range.clone(), replacement);
            boundaries.replace(&text, range, replacement.len());
            let expected = GraphemeBoundaries::new(&text);
            assert_eq!(boundaries.offsets(), expected.offsets());
            for byte in [0, text.len() / 2, text.len()] {
                assert_eq!(boundaries.next(byte), expected.next(byte));
                assert_eq!(boundaries.previous(byte), expected.previous(byte));
                assert_eq!(boundaries.contains(byte), expected.contains(byte));
            }
        }
    }

    #[test]
    fn committed_graphemes_follow_text_revisions() {
        let mut app = App::new();
        let entity = app.new_entity(|cx| TextInputState::new(cx).with_text("漢字"));
        let navigation = App::new();
        app.update_entity(&entity, |state, _| {
            assert_eq!(state.next_grapheme_byte(3, &navigation), 6);
            let cached = state.committed_graphemes.get().unwrap().before.as_ptr();
            assert_eq!(state.prev_grapheme_byte(6, &navigation), 3);
            assert_eq!(
                state.committed_graphemes.get().unwrap().before.as_ptr(),
                cached
            );
            // Equal byte lengths must not reuse stale segmentation.
            state.set_text("W\u{301}abc");
            assert_eq!(state.prev_grapheme_byte(6, &navigation), 5);
            assert!(state.undo());
            assert_eq!(state.next_grapheme_byte(3, &navigation), 6);
            assert!(state.redo());
            assert_eq!(state.prev_grapheme_byte(6, &navigation), 5);
            state.cursor = 0;
            state.selection_anchor = Some(3);
            assert!(state.delete_selection());
            assert_eq!(state.next_grapheme_byte(0, &navigation), 1);
            assert!(state.insert_text("漢"));
            assert_eq!(state.next_grapheme_byte(0, &navigation), 3);
            state.set_max_length(Some(1));
            assert_eq!(state.next_grapheme_byte(0, &navigation), 3);
            state.clear();
            assert_eq!(state.next_grapheme_byte(0, &navigation), 0);
        });
    }

    #[test]
    fn local_grapheme_queries_preserve_full_unicode_context() {
        let atoms = [
            "ab",
            "W\u{301}",
            "\r\n",
            "\u{600}a",
            "\u{301}",
            "\u{200d}",
            "👩‍💻",
            "🇦🇧",
            "क्‍",
            "ש",
        ];
        for left in atoms {
            for right in atoms {
                let text = format!("prefix {left}{right} suffix");
                let expected: Vec<_> =
                    gedk_platform::text::grapheme_boundaries(&text).collect();
                let boundaries = GraphemeBoundaries::new(&text);
                for byte in 0..=text.len() + 1 {
                    assert_eq!(
                        boundaries.next(byte),
                        expected
                            .iter()
                            .copied()
                            .find(|&b| b > byte)
                            .unwrap_or(text.len()),
                        "next {text:?} at {byte}"
                    );
                    assert_eq!(
                        boundaries.previous(byte),
                        expected
                            .iter()
                            .copied()
                            .take_while(|&b| b < byte.min(text.len()))
                            .last()
                            .unwrap_or(0),
                        "previous {text:?} at {byte}"
                    );
                    assert_eq!(
                        boundaries.contains(byte),
                        byte >= text.len() || expected.binary_search(&byte).is_ok(),
                        "boundary {text:?} at {byte}"
                    );
                }
            }
        }
        assert_eq!(GraphemeBoundaries::new("").next(0), 0);
        assert_eq!(GraphemeBoundaries::new("").previous(0), 0);
        assert!(GraphemeBoundaries::new("").contains(0));
    }

    #[test]
    fn grapheme_steps_ignore_ligatures_and_keep_combining_marks() {
        // "ffi" shapes to one ligature glyph in many fonts; editing must still step per character.
        let s = "office";
        assert_eq!(GraphemeBoundaries::new(s).previous(4), 3);
        assert_eq!(GraphemeBoundaries::new(s).next(1), 2);
        // A base letter plus a combining accent is one grapheme.
        let s = "W\u{301}x";
        assert_eq!(GraphemeBoundaries::new(s).next(0), 3);
        assert_eq!(GraphemeBoundaries::new(s).previous(3), 0);
        // An emoji ZWJ sequence is one grapheme.
        let s = "a\u{1F469}\u{200D}\u{1F4BB}b";
        assert_eq!(GraphemeBoundaries::new(s).next(1), s.len() - 1);
    }

    fn focused_input_window(
        input_state: impl FnOnce(&mut Context<TextInputState>) -> TextInputState + 'static,
    ) -> (App, Window, Entity<TextInputState>) {
        let mut app = App::new();
        let input = app.new_entity(input_state);
        let form = app.new_entity(|_| TestForm {
            input: input.clone(),
        });
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(200.0)), 1.0);
        win.draw(&form, &mut app);
        send_key(&mut win, &mut app, "tab", None, Modifiers::empty());
        win.draw(&form, &mut app);
        (app, win, input)
    }

    #[test]
    fn rejected_ime_commit_still_clears_preedit() {
        let (mut app, mut win, input) =
            focused_input_window(|cx| TextInputState::new(cx).max_length(1));
        win.handle_platform_event(
            &PlatformEvent::TextInput {
                window_id: WindowId::PRIMARY,
                text: "a".to_string(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::ImePreedit {
                window_id: WindowId::PRIMARY,
                text: "b".to_string(),
                cursor_start: 0,
                cursor_end: 1,
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::ImeCommit {
                window_id: WindowId::PRIMARY,
                text: "b".to_string(),
            },
            &mut app,
        );
        assert_eq!(input.read(&app).text(), "a");
        assert_eq!(input.read(&app).preedit(), "");
    }

    #[test]
    fn arrow_keys_are_visual_in_rtl_text() {
        let (mut app, mut win, input) =
            focused_input_window(|cx| TextInputState::new(cx).direction(TextDirection::Rtl));
        win.handle_platform_event(
            &PlatformEvent::TextInput {
                window_id: WindowId::PRIMARY,
                text: "\u{05E9}\u{05DC}\u{05D5}\u{05DD}".to_string(),
            },
            &mut app,
        );
        send_key(&mut win, &mut app, "home", None, Modifiers::empty());
        assert_eq!(input.read(&app).cursor, 0);
        // At the logical start of RTL text the caret sits at the right edge; Left moves it on.
        send_key(&mut win, &mut app, "left", None, Modifiers::empty());
        assert_eq!(input.read(&app).cursor, "\u{05E9}".len());
        send_key(&mut win, &mut app, "right", None, Modifiers::empty());
        assert_eq!(input.read(&app).cursor, 0);
    }

    #[test]
    fn ime_caret_follows_the_composition_cursor() {
        let mut harness = crate::testing::TestApp::open_window(400.0, 200.0, |app| {
            let input = app.new_entity(|cx| TextInputState::new(cx).with_text("xy"));
            app.new_entity(|_| TestForm { input })
        });
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("left", Modifiers::empty());
        let mut caret_x = |text: &str, cursor: i32| {
            harness.send_ime_preedit(text, cursor, cursor);
            harness.window().ime_state().cursor_rect.origin.x.0
        };
        let (start, middle, end) = (caret_x("abc", 0), caret_x("abc", 1), caret_x("abc", 3));
        assert!(
            start < middle && middle < end,
            "IME caret x at 0, 1, 3: {start}, {middle}, {end}"
        );
        assert_eq!(caret_x("abc", 9), end, "a cursor past the end is clamped");
        assert_eq!(caret_x("abc", -2), start, "a negative cursor is clamped");
        // Character 1 of "e\u{301}x" is the combining accent, inside the first grapheme.
        assert_eq!(
            caret_x("e\u{301}x", 1),
            start,
            "the caret stays on a grapheme boundary"
        );
        assert!(caret_x("e\u{301}x", 2) > start);
    }

    #[test]
    fn edits_notify_observers_without_an_on_change_handler() {
        let (mut app, mut win, input) = focused_input_window(|cx| TextInputState::new(cx));
        let notified = Rc::new(std::cell::Cell::new(0));
        let counter = notified.clone();
        let _sub = app.observe(&input, move |_, _| counter.set(counter.get() + 1));
        win.handle_platform_event(
            &PlatformEvent::TextInput {
                window_id: WindowId::PRIMARY,
                text: "ab".to_string(),
            },
            &mut app,
        );
        assert_eq!(input.read(&app).text(), "ab");
        assert_eq!(notified.get(), 1, "typed text must notify");
        send_key(&mut win, &mut app, "backspace", None, Modifiers::empty());
        assert_eq!(input.read(&app).text(), "a");
        assert_eq!(notified.get(), 2, "editing keys must notify");
    }

    #[test]
    fn undo_and_redo_respect_a_lowered_max_length() {
        let mut app = App::new();
        let input = app.new_entity(|cx| TextInputState::new(cx).with_text("abcdef"));
        input.update(&mut app, |state, _| {
            state.set_text("xyzxyz");
            state.set_max_length(Some(2));
            assert_eq!(state.text(), "xy");

            assert!(state.undo());
            assert_eq!(state.text(), "ab");
            assert!(state.cursor_byte_offset() <= state.text().len());

            assert!(state.redo());
            assert_eq!(state.text(), "xy");
            assert!(state.cursor_byte_offset() <= state.text().len());
        });
    }

    #[test]
    fn text_input_max_length_and_app_shortcut_isolation() {
        use crate::actions;
        use crate::elements::div;
        use crate::keymap::KeyBinding;
        use std::cell::Cell;

        actions!(text_input_test, [GlobalDelete]);

        let mut app = App::new();
        app.bind_keys([KeyBinding::new("backspace", GlobalDelete, None)]);
        let global_stolen = Rc::new(Cell::new(false));
        let stolen_flag = Rc::clone(&global_stolen);

        let input = app.new_entity(|cx| TextInputState::new(cx).max_length(5));
        let mut win = Window::new(
            WindowId::PRIMARY,
            crate::geometry::Size::new(px(300.0), px(80.0)),
            1.0,
        );
        let root = div()
            .size_full()
            .on_action(move |_: &GlobalDelete, _, _| stolen_flag.set(true))
            .child(text_input(&input).w(px(220.0)))
            .into_any_element();
        win.draw_element(root, &mut app);
        let fh = input.read(&app).focus_handle().clone();
        win.focus(&fh, &mut app);

        // Max length truncates input to 5 chars.
        win.handle_platform_event(
            &PlatformEvent::TextInput {
                window_id: WindowId::PRIMARY,
                text: "abcdefghi".into(),
            },
            &mut app,
        );
        assert_eq!(input.read(&app).text(), "abcde");

        // App-wide Backspace keybinding must NOT steal Backspace from focused TextInput.
        win.handle_platform_event(
            &PlatformEvent::Key {
                window_id: WindowId::PRIMARY,
                keycode: 4194308, // Backspace
                physical_keycode: 4194308,
                unicode: None,
                location: gedk_platform::KeyLocation::Unspecified,
                pressed: true,
                echo: false,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert!(
            !global_stolen.get(),
            "app-wide backspace binding must not steal key from focused TextInput"
        );
        assert_eq!(input.read(&app).text(), "abcd");
    }

    #[test]
    fn drag_selection_ends_when_its_pointer_capture_is_cancelled() {
        let mut app = App::new();
        let input = app.new_entity(|cx| TextInputState::new(cx).with_text("hello world"));
        let form = app.new_entity(|_| TestForm {
            input: input.clone(),
        });
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(200.0)), 1.0);
        win.draw(&form, &mut app);

        let pointer = |win: &mut Window, app: &mut App, x: f32, pressed: Option<bool>| {
            let event = match pressed {
                Some(pressed) => PlatformEvent::PointerButton {
                    window_id: WindowId::PRIMARY,
                    button: 1,
                    pressed,
                    x,
                    y: 30.0,
                    modifiers: Modifiers::empty(),
                },
                None => PlatformEvent::PointerMoved {
                    window_id: WindowId::PRIMARY,
                    x,
                    y: 30.0,
                    delta_x: 0.0,
                    delta_y: 0.0,
                    modifiers: Modifiers::empty(),
                },
            };
            win.handle_platform_event(&event, app);
            win.draw_if_needed(&form, app);
        };

        // Press at the start of the text, then lose window focus mid-drag: the capture is
        // cancelled and the release lands in another window.
        pointer(&mut win, &mut app, 20.0, None);
        pointer(&mut win, &mut app, 20.0, Some(true));
        assert!(win.captured_pointer_element().is_some());
        win.handle_platform_event(
            &PlatformEvent::WindowFocusChanged {
                window_id: WindowId::PRIMARY,
                focused: false,
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::WindowFocusChanged {
                window_id: WindowId::PRIMARY,
                focused: true,
            },
            &mut app,
        );
        win.draw_if_needed(&form, &mut app);
        let before = input.read(&app).selected_range();

        // Hovering back over the text with no button held must not extend a selection.
        pointer(&mut win, &mut app, 300.0, None);
        assert_eq!(input.read(&app).selected_range(), before);
    }

    #[test]
    fn ime_composition_over_a_selection_shows_in_place_of_it() {
        let mut harness = crate::testing::TestApp::open_window(400.0, 200.0, |app| {
            let input = app.new_entity(|cx| TextInputState::new(cx).with_text("abWWWWcd"));
            app.new_entity(|_| TestForm { input })
        });
        let input = harness.read_root().input.clone();
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("home", Modifiers::empty());
        harness.press_key("right", Modifiers::empty());
        harness.press_key("right", Modifiers::empty());
        for _ in 0..4 {
            harness.press_key("right", Modifiers::SHIFT);
        }
        assert_eq!(input.read(harness.app()).selected_range(), 2..6);

        harness.send_ime_preedit("x", 1, 1);
        assert_eq!(input.read(harness.app()).display_string(), "abxcd");
        let composing_x = harness.window().ime_state().cursor_rect.origin.x;

        // Cancelling the composition restores the selection unchanged.
        harness.send_ime_preedit("", 0, 0);
        assert_eq!(input.read(harness.app()).display_string(), "abWWWWcd");
        assert_eq!(input.read(harness.app()).selected_range(), 2..6);

        harness.send_ime_preedit("x", 1, 1);
        harness.send_ime_commit("x");
        assert_eq!(input.read(harness.app()).text(), "abxcd");
        assert_eq!(
            harness.window().ime_state().cursor_rect.origin.x,
            composing_x,
            "the composition caret sits where the commit puts the caret"
        );

        // A masked field shows one bullet per displayed character.
        input.update(harness.app_mut(), |st, _| {
            st.masked = true;
            st.select_all();
        });
        harness.send_ime_preedit("yz", 2, 2);
        assert_eq!(input.read(harness.app()).display_string(), "••");
    }

    #[test]
    fn focusing_a_text_input_reveals_its_caret() {
        let mut harness = crate::testing::TestApp::open_window(600.0, 200.0, |app| {
            let input = app.new_entity(|cx| {
                TextInputState::new(cx)
                    .a11y_label("Name")
                    .with_text("W".repeat(100))
            });
            app.new_entity(|_| TestForm { input })
        });
        harness.press_key("tab", Modifiers::empty());
        let field = harness.find_by_name("Name").unwrap().bounds;
        let caret = harness.window().ime_state().cursor_rect;
        assert!(
            caret.origin.x.0 >= field.origin.x.0
                && caret.origin.x.0 + caret.size.width.0 <= field.origin.x.0 + field.size.width.0,
            "caret {caret:?} outside the field {field:?}"
        );
    }
}
