//! window runtime orchestrating 3-phase layout/prepaint/paint, revision-tracked
//! redraw invalidation, scene building, focus hierarchy, hitboxes, ordered hit-stack
//! capture/bubble input & action dispatch, IME, and hierarchical diffed AccessKit sync.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use gedk_platform::render::{ImageStore, WindowRenderer};
use gedk_platform::{
    AccessibilityElementId, AccessibilityPreferences, AccessibilityRole, Appearance, CursorShape,
    Event, FileDialogOptions, ImageId, KeyLocation, Modifiers, POINTER_BUTTON_LEFT, PlatformApp,
    PlatformEvent, Result, Scene, WindowId, WindowInsets,
};

const MULTI_CLICK_MAX_INTERVAL: Duration = Duration::from_millis(450);
const MULTI_CLICK_MAX_DISTANCE: f32 = 6.0;
const LAZY_IMAGE_ID_BIT: u64 = 1u64 << 63;

/// Allocates a lazy-image [`ImageId`] unique across every window in the process, so windows that
/// share one renderer (as [`crate::run`] does for multi-window apps) never overwrite each other's
/// uploaded textures.
fn next_lazy_image_id() -> ImageId {
    let seq = gedk_platform::hot_reload::next_lazy_image_seq();
    ImageId(LAZY_IMAGE_ID_BIT | (seq & !LAZY_IMAGE_ID_BIT))
}
const DEFAULT_MAX_LAZY_IMAGE_ENTRIES: usize = 64;
const DEFAULT_MAX_LAZY_IMAGE_BYTES: usize = 128 * 1024 * 1024;
/// Byte buffers at or below this threshold fall back to content hashing when passed as freshly
/// allocated `Arc<[u8]>` slices (e.g. `img(&bytes[..])`), while larger buffers use O(1) `Arc`
/// identity with `Weak` liveness verification so 4K frames never re-hash megabytes per paint.

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum LazyImageKey {
    Path {
        path: PathBuf,
        len: u64,
        mtime: Option<SystemTime>,
    },
    Content {
        kind: u8,
        len: usize,
        width: u32,
        height: u32,
        hash: u64,
    },
}

enum LazyImageStatus {
    #[allow(dead_code)]
    Decoding,
    Ready {
        id: ImageId,
        width: u32,
        height: u32,
        byte_size: usize,
    },
    #[allow(dead_code)]
    Failed,
}

struct LazyImageEntry {
    status: LazyImageStatus,
    access_tick: u64,
    last_used_frame: u64,
}

/// Content hash of a byte buffer, remembered per `Arc` allocation so a buffer reused across
/// frames is hashed once.
#[derive(Default)]
struct ContentHashMemo {
    by_ptr: HashMap<(usize, usize), (Weak<[u8]>, u64)>,
}

impl ContentHashMemo {
    fn hash(&mut self, bytes: &Arc<[u8]>) -> u64 {
        let key = (Arc::as_ptr(bytes) as *const u8 as usize, bytes.len());
        if let Some((weak, hash)) = self.by_ptr.get(&key)
            && weak.upgrade().is_some_and(|live| Arc::ptr_eq(&live, bytes))
        {
            return *hash;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.as_ref().hash(&mut h);
        let hash = h.finish();
        self.by_ptr.insert(key, (Arc::downgrade(bytes), hash));
        hash
    }

    fn prune(&mut self) {
        self.by_ptr.retain(|_, (weak, _)| weak.strong_count() > 0);
    }
}

struct DecodedLazyImage {
    key: LazyImageKey,
    result: Option<(u32, u32, Arc<[u8]>)>,
}

#[cfg(any(feature = "image-png", feature = "images"))]
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[cfg(feature = "images")]
fn decode_ico_rgba(bytes: &[u8]) -> std::result::Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() < 6 || bytes[0..2] != [0, 0] || (bytes[2..4] != [1, 0] && bytes[2..4] != [2, 0])
    {
        return Err("invalid ICO header".to_string());
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let dir_end = 6usize
        .checked_add(count.checked_mul(16).ok_or("ICO directory overflow")?)
        .ok_or("ICO directory overflow")?;
    if count == 0 || dir_end > bytes.len() {
        return Err("truncated ICO directory".to_string());
    }

    let mut best: Option<(usize, u16, usize, usize)> = None;
    for idx in 0..count {
        let entry = &bytes[6 + idx * 16..6 + (idx + 1) * 16];
        let w = if entry[0] == 0 {
            256
        } else {
            entry[0] as usize
        };
        let h = if entry[1] == 0 {
            256
        } else {
            entry[1] as usize
        };
        let bpp = u16::from_le_bytes([entry[6], entry[7]]);
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let Some(end) = offset.checked_add(size) else {
            continue;
        };
        if size == 0 || end > bytes.len() {
            continue;
        }
        let area = w * h;
        let is_better = best.is_none_or(|(best_area, best_bpp, _, _)| {
            area > best_area || (area == best_area && bpp > best_bpp)
        });
        if is_better {
            best = Some((area, bpp, offset, end));
        }
    }

    let (_, _, offset, end) = best.ok_or("ICO contains no valid image entries")?;
    let entry_bytes = &bytes[offset..end];
    if entry_bytes.starts_with(PNG_SIGNATURE) {
        return gedk_platform::decode_png_rgba(entry_bytes).map_err(|e| e.to_string());
    }

    // DIB-encoded ICO entry: BITMAPINFOHEADER (>= 40 bytes) with doubled height (XOR + AND mask).
    if entry_bytes.len() < 40 {
        return Err("truncated ICO DIB header".to_string());
    }
    let header_size = u32::from_le_bytes([
        entry_bytes[0],
        entry_bytes[1],
        entry_bytes[2],
        entry_bytes[3],
    ]) as usize;
    if header_size < 40 || header_size > entry_bytes.len() {
        return Err("unsupported ICO DIB header size".to_string());
    }
    let dib_w = i32::from_le_bytes([
        entry_bytes[4],
        entry_bytes[5],
        entry_bytes[6],
        entry_bytes[7],
    ]);
    let dib_h = i32::from_le_bytes([
        entry_bytes[8],
        entry_bytes[9],
        entry_bytes[10],
        entry_bytes[11],
    ]);
    let bpp = u16::from_le_bytes([entry_bytes[14], entry_bytes[15]]);
    let compression = u32::from_le_bytes([
        entry_bytes[16],
        entry_bytes[17],
        entry_bytes[18],
        entry_bytes[19],
    ]);
    let clr_used = u32::from_le_bytes([
        entry_bytes[32],
        entry_bytes[33],
        entry_bytes[34],
        entry_bytes[35],
    ]) as usize;
    if dib_w <= 0 || dib_h == 0 || dib_h % 2 != 0 {
        return Err("invalid ICO DIB dimensions".to_string());
    }
    let single_h = dib_h / 2;
    let abs_w = dib_w as usize;
    let abs_h = single_h.unsigned_abs() as usize;

    let palette_entries = if bpp <= 8 {
        if clr_used > 0 {
            clr_used
        } else {
            1usize << bpp
        }
    } else if compression == 3 && header_size == 40 {
        // BI_BITFIELDS stores 3 u32 masks immediately after BITMAPINFOHEADER.
        3
    } else {
        clr_used
    };
    let pixel_offset_in_dib = header_size
        .checked_add(
            palette_entries
                .checked_mul(4)
                .ok_or("ICO palette overflow")?,
        )
        .ok_or("ICO palette overflow")?;
    if pixel_offset_in_dib > entry_bytes.len() {
        return Err("truncated ICO DIB palette".to_string());
    }
    let xor_row_bytes = (abs_w
        .checked_mul(bpp as usize)
        .ok_or("ICO row size overflow")?
        .checked_add(31)
        .ok_or("ICO row size overflow")?
        / 32)
        * 4;
    let xor_bytes = xor_row_bytes
        .checked_mul(abs_h)
        .ok_or("ICO pixel buffer overflow")?;
    let xor_end = pixel_offset_in_dib
        .checked_add(xor_bytes)
        .ok_or("ICO XOR offset overflow")?;
    if xor_end > entry_bytes.len() {
        return Err("truncated ICO DIB pixel data".to_string());
    }

    let (w, h, mut rgba) = if bpp == 32 && compression == 0 {
        // 32-bpp BI_RGB ICO entries store straight BGRA with an explicit alpha channel (unlike
        // standalone 40-byte BITMAPINFOHEADER BMPs where the 4th byte is padding).
        let bottom_up = single_h > 0;
        let mut out = Vec::with_capacity(abs_w * abs_h * 4);
        let xor_pixels = &entry_bytes[pixel_offset_in_dib..xor_end];
        for y in 0..abs_h {
            let src_row_idx = if bottom_up { abs_h - 1 - y } else { y };
            let src_row =
                &xor_pixels[src_row_idx * xor_row_bytes..src_row_idx * xor_row_bytes + abs_w * 4];
            for bgra in src_row.as_chunks::<4>().0 {
                out.extend_from_slice(&[bgra[2], bgra[1], bgra[0], bgra[3]]);
            }
        }
        (abs_w as u32, abs_h as u32, out)
    } else {
        let bmp_file_size = 14usize
            .checked_add(xor_end)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("ICO BMP size overflow")?;
        let bmp_pixel_offset = 14usize
            .checked_add(pixel_offset_in_dib)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("ICO BMP offset overflow")?;
        let mut bmp = Vec::with_capacity(14 + xor_end);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&bmp_file_size.to_le_bytes());
        bmp.extend_from_slice(&[0, 0, 0, 0]);
        bmp.extend_from_slice(&bmp_pixel_offset.to_le_bytes());
        bmp.extend_from_slice(&entry_bytes[..xor_end]);
        // Patch biHeight from doubled (XOR+AND) height to single image height.
        bmp[14 + 8..14 + 12].copy_from_slice(&single_h.to_le_bytes());

        let decoded = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp)
            .map_err(|e| e.to_string())?
            .to_rgba8();
        let (w, h) = decoded.dimensions();
        (w, h, decoded.into_raw())
    };

    // Apply 1-bpp AND transparency mask when present and the XOR bitmap lacks explicit alpha.
    let has_explicit_alpha = bpp == 32 && rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    if !has_explicit_alpha {
        let and_row_bytes = (abs_w.div_ceil(32)) * 4;
        let and_bytes = and_row_bytes.saturating_mul(abs_h);
        if let Some(and_mask) = entry_bytes.get(xor_end..xor_end.saturating_add(and_bytes)) {
            let bottom_up = single_h > 0;
            for y in 0..abs_h {
                let mask_row_idx = if bottom_up { abs_h - 1 - y } else { y };
                let mask_row = &and_mask[mask_row_idx * and_row_bytes..];
                for x in 0..abs_w {
                    let transparent = (mask_row[x / 8] >> (7 - (x % 8))) & 1 != 0;
                    rgba[(y * abs_w + x) * 4 + 3] = if transparent { 0 } else { 255 };
                }
            }
        }
    }

    Ok((w, h, rgba))
}

#[cfg(any(feature = "image-png", feature = "images"))]
fn decode_encoded_bytes(bytes: &[u8]) -> std::result::Result<(u32, u32, Vec<u8>), String> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return gedk_platform::decode_png_rgba(bytes).map_err(|err| err.to_string());
    }
    #[cfg(feature = "images")]
    {
        if bytes.len() >= 6
            && bytes[0..2] == [0, 0]
            && (bytes[2..4] == [1, 0] || bytes[2..4] == [2, 0])
        {
            return decode_ico_rgba(bytes);
        }
        let img = image::load_from_memory(bytes).map_err(|err| err.to_string())?;
        let decoded = img.to_rgba8();
        let (w, h) = decoded.dimensions();
        Ok((w, h, decoded.into_raw()))
    }
    #[cfg(not(feature = "images"))]
    {
        Err("unsupported image format: enable `images` feature for non-PNG codecs".to_string())
    }
}

fn decode_encoded_image(source: &ImageSource) -> Option<(u32, u32, Arc<[u8]>)> {
    match source {
        ImageSource::Path(path) => {
            #[cfg(any(feature = "image-png", feature = "images"))]
            {
                let bytes = match std::fs::read(path) {
                    Ok(b) => b,
                    Err(err) => {
                        crate::logging::okit_warn!("failed to read image file {:?}: {err}", path);
                        return None;
                    }
                };
                match decode_encoded_bytes(&bytes) {
                    Ok((w, h, rgba)) => Some((w, h, Arc::from(rgba))),
                    Err(err) => {
                        crate::logging::okit_warn!("failed to decode image file {:?}: {err}", path);
                        None
                    }
                }
            }
            #[cfg(not(any(feature = "image-png", feature = "images")))]
            {
                crate::logging::okit_warn!(
                    "cannot decode image file {:?}: `image-png`/`images` Cargo features are disabled",
                    path
                );
                None
            }
        }
        ImageSource::Bytes(bytes) => {
            #[cfg(any(feature = "image-png", feature = "images"))]
            {
                match decode_encoded_bytes(bytes) {
                    Ok((w, h, rgba)) => Some((w, h, Arc::from(rgba))),
                    Err(err) => {
                        crate::logging::okit_warn!(
                            "failed to decode in-memory image ({} bytes): {err}",
                            bytes.len()
                        );
                        None
                    }
                }
            }
            #[cfg(not(any(feature = "image-png", feature = "images")))]
            {
                crate::logging::okit_warn!(
                    "cannot decode in-memory image ({} bytes): `image-png`/`images` Cargo features are disabled",
                    bytes.len()
                );
                None
            }
        }
        ImageSource::Id(_) | ImageSource::Rgba { .. } => None,
    }
}

use crate::a11y::{AccessibilityNodeSpec, AccessibilitySyncState};
use crate::action::Action;
use crate::app::{App, FxHashMap, FxHashSet};
use crate::color::{Rgba, white};
use crate::dispatch::{
    ActiveDrag, ClickEvent, DispatchNodeId, DispatchPhase, DispatchTree, DragStartListener,
    DropFilesEvent, FocusChangeListener, ImePreeditEvent, KeyDownEvent, KeyUpEvent,
    MagnifyGestureEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollDelta,
    ScrollWheelEvent, TextInputEvent, TouchEvent, TouchPhase,
};
use crate::element::{AnyElement, ElementId, GlobalElementId, IntoElement, Render};
use crate::elements::media::ImageSource;
use crate::entity::{Entity, EntityId};
use crate::focus::{FocusHandle, FocusHierarchy, FocusId};
use crate::geometry::{Bounds, Pixels, Point, Size, px};
use crate::hitbox::{HitTest, HitTestEntry, Hitbox, HitboxBehavior, HitboxId, hit_test};
use crate::keymap::{KeyContext, KeyMatchResult, Keystroke};
use crate::layout::{LayoutId, TaffyLayoutEngine};
use crate::path::Path;
use crate::platform_services::FileDialogResult;
use crate::scroll::ScrollHandle;
use crate::style::{FontFeatures, FontWeight, PaintQuad, Style, UnderlineStyle, WhiteSpace};

/// Inherited text styling propagated down the element tree during layout and painting.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub color: Rgba,
    pub font_size: Pixels,
    pub font_family: Option<crate::style::SharedString>,
    pub underline: Option<UnderlineStyle>,
    pub white_space: WhiteSpace,
    pub line_height: Option<Pixels>,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            color: white(),
            font_size: px(14.0),
            font_family: None,
            underline: None,
            white_space: WhiteSpace::Normal,
            line_height: None,
        }
    }
}

/// Live IME state tracked per window.
#[derive(Debug, Clone, Default)]
pub struct ImeState {
    pub active: bool,
    pub cursor_rect: Bounds<Pixels>,
    pub preedit_text: String,
    pub preedit_cursor: (i32, i32),
    pub last_commit: Option<String>,
}

/// Callback invoked when an active pointer capture is lost due to window focus loss,
/// window destruction, or the capturing element disappearing across a redraw.
pub type CaptureLostListener = Rc<dyn Fn(&mut Window, &mut App)>;

struct PendingDrag {
    button: MouseButton,
    element_key: Option<u64>,
    start_position: Point<Pixels>,
    drag_start: DragStartListener,
}

#[derive(Debug, Copy, Clone)]
struct ClickSequence {
    time: Instant,
    target_key: Option<u64>,
    position: Point<Pixels>,
    count: u32,
}

#[derive(Debug, Copy, Clone)]
struct ProvisionalClick {
    target_key: Option<u64>,
    start_position: Point<Pixels>,
    count: u32,
    moved: bool,
}

#[derive(Debug, Copy, Clone)]
struct ButtonClickState {
    button: MouseButton,
    last_committed: Option<ClickSequence>,
    provisional: Option<ProvisionalClick>,
}

struct PointerCapture {
    element_key: u64,
    dispatch_node: DispatchNodeId,
    button: MouseButton,
    start_position: Point<Pixels>,
    moved: bool,
    on_cancel: CaptureLostListener,
}

#[derive(Debug, Copy, Clone)]
struct ActiveMouseDownCaptureContext {
    element_key: u64,
    dispatch_node: DispatchNodeId,
    button: MouseButton,
}

/// Stacking position of a [`crate::Deferred`] overlay, ordered back to front.
///
/// Main-tree content sits in the default layer. Each deferred overlay is one level deeper than
/// the layer it was prepainted in, so a popup nested in a dialog stacks above the dialog and
/// every other overlay at the dialog's level. Within a level, overlays stack by priority, then
/// by prepaint order. Painting and hit testing both use this order.
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeferredLayer {
    depth: u32,
    priority: usize,
    seq: u64,
}

/// A modal dialog whose overlay is being prepainted; see [`Window::begin_modal_overlay`].
struct OpenModalScope {
    key: u64,
    stacking: (u32, u64),
    /// Layer of the overlay's own [`crate::Deferred`], once prepaint pushes it.
    overlay_layer: Option<DeferredLayer>,
    deferred_start: u64,
    hitbox_start: usize,
    dispatch_start: usize,
    focus_start: usize,
    a11y_start: usize,
    outer_focus_stack: Vec<FocusId>,
    outer_a11y_parents: Vec<u64>,
    outer_a11y_ordinals: FxHashMap<Option<u64>, u64>,
}

/// What one modal dialog's overlay registered during this frame's prepaint, as index ranges
/// into the hitboxes, focus registrations, and accessibility specs.
#[derive(Clone)]
struct ModalScope {
    key: u64,
    /// Stacking position of the dialog's overlay: the deferred depth it opened at, then its
    /// prepaint order. Dialogs share one priority, so this is the order their overlays paint in.
    stacking: (u32, u64),
    /// Layer the overlay paints in.
    overlay_layer: Option<DeferredLayer>,
    /// Sequence numbers of the deferred layers the overlay pushed, its own and nested popups'.
    deferred: std::ops::Range<u64>,
    hitboxes: std::ops::Range<usize>,
    /// Dispatch nodes the overlay pushed, as indices of their [`DispatchNodeId`]s.
    dispatch: std::ops::Range<usize>,
    focus: std::ops::Range<usize>,
    a11y: std::ops::Range<usize>,
}

/// Keeps only `range` of `items`.
fn retain_range<T>(items: &mut Vec<T>, range: std::ops::Range<usize>) {
    items.truncate(range.end);
    items.drain(..range.start.min(items.len()));
}

#[derive(Default, Clone, Copy)]
struct DispatchVisit {
    target: bool,
    last_path: Option<usize>,
    capture: bool,
    bubble: bool,
}

enum HitStack<'a> {
    Point(Point<Pixels>),
    Entries(&'a [HitTestEntry]),
}

/// Taken out of the window during callbacks so nested dispatch owns separate scratch.
#[derive(Default)]
struct HitStackScratch {
    path: Vec<DispatchNodeId>,
    ends: Vec<usize>,
    visits: Vec<DispatchVisit>,
}

#[derive(Clone, Copy)]
struct PrimaryTouchState {
    id: i32,
    start: Point<Pixels>,
    scrolling: bool,
}

/// Retained window hosting a root view, layout engine, 2D GPU [`Scene`],
/// focus hierarchy, hitbox/dispatch tree, interactive state, IME state, and AccessKit bridge.
pub struct Window {
    window_id: WindowId,
    viewport_size: Size<Pixels>,
    scale_factor: f32,
    safe_area_insets: WindowInsets,
    keyboard_insets: WindowInsets,
    layout_engine: TaffyLayoutEngine,
    child_layout_scratch: Vec<LayoutId>,
    scene: Scene,
    dispatch_tree: DispatchTree,
    hit_stack_scratch: HitStackScratch,
    hover_scratch: FxHashSet<u64>,
    hover_hit_entries: Vec<HitTestEntry>,
    button_hit_entries: Vec<HitTestEntry>,
    hitboxes: Vec<Hitbox>,
    /// Deferred layer of each entry in `hitboxes`, at the same index.
    hitbox_layers: Vec<DeferredLayer>,
    next_hitbox_id: u64,
    focus_hierarchy: FocusHierarchy,
    focus_stack: Vec<FocusId>,
    focused_id: Option<FocusId>,
    /// Focus target waiting to be scrolled into view once it appears in the dispatch tree.
    pending_focus_reveal: Option<FocusId>,
    element_id_stack: Vec<ElementId>,
    element_id_hash_stack: Vec<u64>,
    anon_element_ordinals: FxHashMap<(u64, Option<u64>), u64>,
    text_style_stack: Vec<TextStyle>,
    layout_residual: Point<Pixels>,
    font_features_stack: Vec<FontFeatures>,
    font_weight_stack: Vec<FontWeight>,
    // Interactive state persisted across frames (keyed by GlobalElementId hash or DispatchNode).
    mouse_position: Point<Pixels>,
    pressed_button: Option<MouseButton>,
    primary_touch: Option<PrimaryTouchState>,
    hovered_element_keys: FxHashSet<u64>,
    active_element_keys: FxHashSet<u64>,
    click_states: Vec<ButtonClickState>,
    captured_pointer: Option<PointerCapture>,
    pending_capture_cancels: Vec<CaptureLostListener>,
    current_dispatch_bounds: Option<Bounds<Pixels>>,
    current_dispatch_element_key: Option<u64>,
    active_mouse_down_capture: Option<ActiveMouseDownCaptureContext>,
    pending_drag: Option<PendingDrag>,
    active_drag: Option<ActiveDrag>,
    /// Element key of the element whose `on_drag` started [`Self::active_drag`].
    active_drag_origin: Option<u64>,
    active_drag_button: Option<MouseButton>,
    scroll_offsets: FxHashMap<u64, Point<Pixels>>,
    /// Scroll element key and axis (`true` = vertical) of the scrollbar thumb drag in progress.
    /// Lives on the window so the gesture survives the redraws its own offset changes trigger.
    scrollbar_drag: Option<(u64, bool)>,
    /// [`ScrollHandle`]s attached during the last frame and the offsets that frame rendered, so
    /// programmatic handle changes (`scroll_to_bottom`, `set_offset`, ...) request a redraw.
    tracked_scroll_handles: Vec<(ScrollHandle, Point<Pixels>)>,
    resolved_cursor: CursorShape,
    pending_keystrokes: Vec<Keystroke>,
    propagation_stopped: bool,
    event_consumed: bool,
    ime: ImeState,
    /// Set by [`Window::reset_ime`] until [`Window::sync_platform_state`] resets the
    /// platform IME.
    ime_reset_pending: Cell<bool>,
    // Accessibility specs & hierarchy tracking collected during prepaint.
    a11y_specs: Vec<AccessibilityNodeSpec>,
    a11y_parent_stack: Vec<u64>,
    a11y_sibling_ordinals: FxHashMap<Option<u64>, u64>,
    a11y_sync: AccessibilitySyncState,
    inert_depth: u32,
    tooltip_state: Rc<RefCell<crate::elements::tooltip::TooltipWindowState>>,
    menu_state: Rc<RefCell<crate::elements::menu::MenuWindowState>>,
    select_state: Rc<RefCell<crate::elements::select::SelectWindowState>>,
    /// Modal overlays begun but not yet ended in the current prepaint, innermost last.
    open_modal_scopes: Vec<OpenModalScope>,
    /// Modal overlays prepainted this frame.
    frame_modals: Vec<ModalScope>,
    /// Open dialogs in the order they opened, each with the focus it opened from.
    modal_restore_focus: Vec<(u64, Option<FocusId>)>,
    modal_focus_handles: HashMap<u64, FocusHandle>,
    /// Topmost modal overlay key from the previous completed frame.
    last_top_modal: Option<u64>,
    // Per-window invalidation & frame-paced animation tracking.
    dirty: bool,
    animation_frame_requested: bool,
    animation_now: Instant,
    animation_starts: HashMap<u64, Instant>,
    deferred_paints: Vec<(DeferredLayer, AnyElement)>,
    /// Layer of the deferred overlay being prepainted; the default layer outside any overlay.
    deferred_layer: DeferredLayer,
    next_deferred_seq: u64,
    has_prepared_frame: bool,
    last_drawn_revision: u64,
    prepared_root: Option<(u64, EntityId)>,
    // Platform event listeners & cached OS state.
    appearance: Appearance,
    accessibility_preferences: AccessibilityPreferences,
    appearance_listeners: Vec<Rc<dyn Fn(Appearance, &mut Window, &mut App)>>,
    file_dialog_callbacks: HashMap<u64, Box<dyn FnOnce(FileDialogResult, &mut Window, &mut App)>>,
    file_dialog_listeners: Vec<Rc<dyn Fn(&FileDialogResult, &mut Window, &mut App)>>,
    // Lazy image decode cache and pending GPU uploads/evictions drained in render_to_renderer.
    lazy_image_frame: u64,
    lazy_image_tick: u64,
    max_lazy_image_entries: usize,
    max_lazy_image_bytes: usize,
    sync_image_decode: bool,
    lazy_image_cache: HashMap<LazyImageKey, LazyImageEntry>,
    content_hash_memo: ContentHashMemo,
    pending_image_uploads: RefCell<Vec<(ImageId, u32, u32, Arc<[u8]>)>>,
    pending_image_evictions: RefCell<Vec<ImageId>>,
    decoded_image_completions: Arc<Mutex<Vec<DecodedLazyImage>>>,
    close_requested_handler: Option<Box<dyn FnMut(&mut Window, &mut App) -> bool>>,
    debug_overlay: bool,
    // Shaped wrapping text, kept one frame past its last use.
    text_paragraphs: crate::elements::text::TextParagraphCache,
    // Built-in control state keyed by element path and type; kept one frame past its last use.
    keyed_state: FxHashMap<(u64, TypeId), Box<dyn Any>>,
    previous_keyed_state: FxHashMap<(u64, TypeId), Box<dyn Any>>,
}

impl Window {
    pub fn new(window_id: WindowId, viewport_size: Size<Pixels>, scale_factor: f32) -> Self {
        let mut scene = Scene::new();
        // Window always calls `scene.finish()` at the end of `draw_element`, so opt in to
        // order-preserving draw-batch coalescing across non-overlapping primitives.
        scene.set_batch_coalescing(true);
        Self {
            window_id,
            viewport_size,
            scale_factor: scale_factor.max(0.25),
            safe_area_insets: WindowInsets::ZERO,
            keyboard_insets: WindowInsets::ZERO,
            layout_engine: TaffyLayoutEngine::new(),
            child_layout_scratch: Vec::new(),
            scene,
            dispatch_tree: DispatchTree::new(),
            hit_stack_scratch: HitStackScratch::default(),
            hover_scratch: FxHashSet::default(),
            hover_hit_entries: Vec::new(),
            button_hit_entries: Vec::new(),
            hitboxes: Vec::new(),
            hitbox_layers: Vec::new(),
            next_hitbox_id: 1,
            focus_hierarchy: FocusHierarchy::default(),
            focus_stack: Vec::new(),
            focused_id: None,
            pending_focus_reveal: None,
            element_id_stack: Vec::new(),
            element_id_hash_stack: Vec::new(),
            anon_element_ordinals: FxHashMap::default(),
            text_style_stack: vec![TextStyle::default()],
            layout_residual: Point::default(),
            font_features_stack: vec![FontFeatures::default()],
            font_weight_stack: vec![FontWeight::NORMAL],
            mouse_position: Point::new(px(-1.0), px(-1.0)),
            pressed_button: None,
            primary_touch: None,
            hovered_element_keys: FxHashSet::default(),
            active_element_keys: FxHashSet::default(),
            click_states: Vec::new(),
            captured_pointer: None,
            pending_capture_cancels: Vec::new(),
            current_dispatch_bounds: None,
            current_dispatch_element_key: None,
            active_mouse_down_capture: None,
            pending_drag: None,
            active_drag: None,
            active_drag_origin: None,
            active_drag_button: None,
            scroll_offsets: FxHashMap::default(),
            scrollbar_drag: None,
            tracked_scroll_handles: Vec::new(),
            resolved_cursor: CursorShape::Arrow,
            pending_keystrokes: Vec::new(),
            propagation_stopped: false,
            event_consumed: false,
            ime: ImeState::default(),
            ime_reset_pending: Cell::new(false),
            a11y_specs: Vec::new(),
            a11y_parent_stack: Vec::new(),
            a11y_sibling_ordinals: FxHashMap::default(),
            a11y_sync: AccessibilitySyncState::new(),
            inert_depth: 0,
            tooltip_state: Rc::new(RefCell::new(
                crate::elements::tooltip::TooltipWindowState::default(),
            )),
            menu_state: Rc::new(RefCell::new(
                crate::elements::menu::MenuWindowState::default(),
            )),
            select_state: Rc::new(RefCell::new(
                crate::elements::select::SelectWindowState::default(),
            )),
            open_modal_scopes: Vec::new(),
            frame_modals: Vec::new(),
            modal_restore_focus: Vec::new(),
            modal_focus_handles: HashMap::new(),
            last_top_modal: None,
            dirty: true,
            animation_frame_requested: false,
            animation_now: Instant::now(),
            animation_starts: HashMap::new(),
            deferred_paints: Vec::new(),
            deferred_layer: DeferredLayer::default(),
            next_deferred_seq: 0,
            has_prepared_frame: false,
            last_drawn_revision: 0,
            prepared_root: None,
            appearance: Appearance::Unknown,
            accessibility_preferences: AccessibilityPreferences::default(),
            appearance_listeners: Vec::new(),
            file_dialog_callbacks: HashMap::new(),
            file_dialog_listeners: Vec::new(),
            lazy_image_frame: 0,
            lazy_image_tick: 0,
            max_lazy_image_entries: DEFAULT_MAX_LAZY_IMAGE_ENTRIES,
            max_lazy_image_bytes: DEFAULT_MAX_LAZY_IMAGE_BYTES,
            sync_image_decode: false,
            lazy_image_cache: HashMap::new(),
            content_hash_memo: ContentHashMemo::default(),
            pending_image_uploads: RefCell::new(Vec::new()),
            pending_image_evictions: RefCell::new(Vec::new()),
            decoded_image_completions: Arc::new(Mutex::new(Vec::new())),
            close_requested_handler: None,
            debug_overlay: false,
            text_paragraphs: Default::default(),
            keyed_state: FxHashMap::default(),
            previous_keyed_state: FxHashMap::default(),
        }
    }

    /// State retained across frames for the element at `path` below the current element-ID scope.
    ///
    /// A key is the current scope's ID path extended by `path`, so `[id]` inside a parent `id`
    /// scope and `[parent_id, id]` from outside it name the same state. `init` runs the first
    /// time; the state is dropped after a frame that does not ask for it.
    ///
    /// Each call this frame gets its own state: when siblings repeat an ID under anonymous
    /// parents, the second request for a key gets the key's second slot, and so on in paint
    /// order. Ask once per element and frame.
    pub(crate) fn keyed_state<T: 'static>(
        &mut self,
        path: &[&ElementId],
        init: impl FnOnce() -> T,
    ) -> &mut T {
        let mut hash = self.element_id_hash_stack.last().copied().unwrap_or(0);
        for id in path {
            hash = Self::extend_id_hash(hash, id);
        }
        let mut key = (hash, TypeId::of::<T>());
        while self.keyed_state.contains_key(&key) {
            key.0 = Self::extend_id_hash(key.0, &ElementId::Integer(1));
        }
        let state = self
            .previous_keyed_state
            .remove(&key)
            .unwrap_or_else(|| Box::new(init()));
        self.keyed_state
            .entry(key)
            .or_insert(state)
            .downcast_mut::<T>()
            .expect("keyed state is stored under its own TypeId")
    }

    pub(crate) fn text_paragraphs_mut(&mut self) -> &mut crate::elements::text::TextParagraphCache {
        &mut self.text_paragraphs
    }

    /// Registers a close-request interceptor for this window (e.g. to prompt about unsaved
    /// changes). Return `true` to allow the window to close, or `false` to keep it open.
    pub fn on_close_requested(
        &mut self,
        handler: impl FnMut(&mut Window, &mut App) -> bool + 'static,
    ) {
        self.close_requested_handler = Some(Box::new(handler));
    }

    /// Evaluates the registered [`Self::on_close_requested`] handler (if any), returning `true`
    /// when the window should close.
    pub fn should_close(&mut self, app: &mut App) -> bool {
        let Some(mut handler) = self.close_requested_handler.take() else {
            return true;
        };
        let allow = handler(self, app);
        if self.close_requested_handler.is_none() {
            self.close_requested_handler = Some(handler);
        }
        allow
    }

    /// Returns this window's current `(x, y, logical_width, logical_height)` bounds via
    /// [`App::platform`] so applications can save and restore window placement across runs.
    pub fn window_bounds(&self, app: &App) -> Option<(i32, i32, u32, u32)> {
        let (x, y) = app.platform().window_position(self.window_id).ok()?;
        let (w, h) = app
            .platform()
            .window_logical_size(self.window_id)
            .unwrap_or((
                self.viewport_size.width.0.round().max(1.0) as u32,
                self.viewport_size.height.0.round().max(1.0) as u32,
            ));
        Some((x, y, w, h))
    }

    /// Moves and resizes this window to `(x, y, width, height)` in logical pixels via
    /// [`App::platform`].
    pub fn set_window_bounds(&self, x: i32, y: i32, width: u32, height: u32, app: &App) {
        let _ = app.platform().set_window_position(self.window_id, x, y);
        let _ = app
            .platform()
            .set_window_size(self.window_id, width, height);
    }

    /// Returns this window's top-left screen position in logical coordinates, if supported.
    pub fn window_position(&self, app: &App) -> Option<(i32, i32)> {
        app.platform().window_position(self.window_id).ok()
    }

    /// Moves this window to `(x, y)` in screen coordinates.
    pub fn set_window_position(&self, x: i32, y: i32, app: &App) {
        let _ = app.platform().set_window_position(self.window_id, x, y);
    }

    /// Resizes this window to `(width, height)` in logical pixels.
    pub fn set_window_size(&self, width: u32, height: u32, app: &App) {
        let _ = app
            .platform()
            .set_window_size(self.window_id, width, height);
    }

    /// Updates this window's native title bar text.
    pub fn set_window_title(&self, title: &str, app: &App) {
        let _ = app.platform().set_window_title(self.window_id, title);
    }

    /// Sets this window's mode (`Windowed`, `Minimized`, `Maximized`, `Fullscreen`, etc.).
    pub fn set_window_mode(&self, mode: gedk_platform::WindowMode, app: &App) {
        let _ = app.platform().set_window_mode(self.window_id, mode);
    }

    /// Queries this window's current mode.
    pub fn window_mode(&self, app: &App) -> gedk_platform::WindowMode {
        app.platform()
            .window_mode(self.window_id)
            .unwrap_or(gedk_platform::WindowMode::Windowed)
    }

    /// Enables or disables the live debug overlay painting hitbox outlines and accessible node
    /// names on top of the rendered scene.
    pub fn set_debug_overlay(&mut self, enabled: bool) {
        if self.debug_overlay != enabled {
            self.debug_overlay = enabled;
            self.dirty = true;
        }
    }

    /// Returns `true` when the hitbox/accessibility debug overlay is active.
    pub fn debug_overlay(&self) -> bool {
        self.debug_overlay
    }

    fn paint_debug_overlay(&mut self, cx: &mut App) {
        let hitbox_color = [0.15, 0.78, 0.96, 0.7];
        let a11y_color = [0.98, 0.72, 0.15, 0.9];
        let badge_bg = [0.06, 0.08, 0.12, 0.85];
        let border_1 = gedk_platform::Edges::all(1.0);
        let zero_radii = gedk_platform::Corners::ZERO;

        let hitboxes: Vec<Bounds<Pixels>> = self.hitboxes.iter().map(|h| h.bounds).collect();
        for b in hitboxes {
            if !b.is_empty() {
                self.scene.insert_quad_ex(
                    b.to_rect(),
                    gedk_platform::QuadBackground::Solid([0.0; 4]),
                    hitbox_color,
                    zero_radii,
                    border_1,
                    gedk_platform::BorderStyle::Solid,
                );
            }
        }

        let specs: Vec<(Bounds<Pixels>, String)> = self
            .a11y_specs
            .iter()
            .filter_map(|s| {
                let label = s
                    .name
                    .as_deref()
                    .filter(|n| !n.is_empty())
                    .map(|n| format!("{:?}: {n}", s.role))?;
                Some((s.bounds, label))
            })
            .collect();
        let label_style = TextStyle {
            color: crate::color::rgb(0xfacc15),
            font_size: px(10.0),
            font_family: None,
            underline: None,
            white_space: WhiteSpace::Nowrap,
            line_height: None,
        };
        for (b, label) in specs {
            if b.is_empty() {
                continue;
            }
            self.scene.insert_quad_ex(
                b.to_rect(),
                gedk_platform::QuadBackground::Solid([0.0; 4]),
                a11y_color,
                zero_radii,
                border_1,
                gedk_platform::BorderStyle::Solid,
            );
            let badge_w = (label.chars().count() as f32 * 6.0 + 6.0).min(240.0);
            self.scene.insert_quad_ex(
                gedk_platform::Rect::new(b.origin.x.0, b.origin.y.0, badge_w, 14.0),
                gedk_platform::QuadBackground::Solid(badge_bg),
                a11y_color,
                zero_radii,
                border_1,
                gedk_platform::BorderStyle::Solid,
            );
            self.paint_text(
                Point::new(px(b.origin.x.0 + 3.0), px(b.origin.y.0 + 1.0)),
                &label,
                &label_style,
                cx,
            );
        }
    }

    pub fn window_id(&self) -> WindowId {
        self.window_id
    }

    pub fn viewport_size(&self) -> Size<Pixels> {
        self.viewport_size
    }

    pub fn set_viewport_size(&mut self, size: Size<Pixels>, scale_factor: f32) {
        if self.viewport_size != size || (self.scale_factor - scale_factor).abs() > 1e-4 {
            self.viewport_size = size;
            self.scale_factor = scale_factor.max(0.25);
            self.dirty = true;
        }
    }

    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub fn safe_area_insets(&self) -> WindowInsets {
        self.safe_area_insets
    }

    pub fn keyboard_insets(&self) -> WindowInsets {
        self.keyboard_insets
    }

    pub fn set_insets(&mut self, safe_area: WindowInsets, keyboard: WindowInsets) {
        if self.safe_area_insets != safe_area || self.keyboard_insets != keyboard {
            self.safe_area_insets = safe_area;
            self.keyboard_insets = keyboard;
            self.dirty = true;
        }
    }

    /// Physical-pixel rasterization scale used for shaped text on this window.
    pub(crate) fn text_raster_scale(&self) -> f32 {
        let scale_factor = self.scale_factor.max(1.0);
        if (scale_factor - 1.0).abs() > 1e-3 {
            scale_factor
        } else {
            1.0
        }
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    pub fn scene_mut(&mut self) -> &mut Scene {
        &mut self.scene
    }

    pub fn resolved_cursor(&self) -> CursorShape {
        self.resolved_cursor
    }

    pub fn mouse_position(&self) -> Point<Pixels> {
        self.mouse_position
    }

    pub fn ime_state(&self) -> &ImeState {
        &self.ime
    }

    pub fn set_ime_active(&mut self, active: bool, cursor_rect: Bounds<Pixels>) {
        if self.ime.active != active || self.ime.cursor_rect != cursor_rect {
            self.ime.active = active;
            self.ime.cursor_rect = cursor_rect;
            self.dirty = true;
        }
    }

    /// Asks the platform IME to drop its composition, after the focused element settled the
    /// composition itself (for example by committing the preedit when a click moves the
    /// caret). The next [`Self::sync_platform_state`] deactivates and reactivates the IME:
    /// deactivation discards the native composition on every backend, so the IME does not
    /// keep composing the settled text or commit it a second time.
    pub fn reset_ime(&mut self) {
        self.ime.preedit_text.clear();
        self.ime.preedit_cursor = (0, 0);
        self.ime_reset_pending.set(true);
        self.dirty = true;
    }

    /// Whether a [`Self::reset_ime`] request waits for the next [`Self::sync_platform_state`].
    pub fn ime_reset_pending(&self) -> bool {
        self.ime_reset_pending.get()
    }

    /// Returns `true` if this window needs a new render/layout/prepaint/paint pass based on
    /// either local window invalidation (input/resize/focus/scroll/IME) or a newer [`App::state_revision`].
    pub fn needs_redraw(&self, app: &App) -> bool {
        let has_completed_decodes = self
            .decoded_image_completions
            .lock()
            .map(|q| !q.is_empty())
            .unwrap_or(false);
        !self.has_prepared_frame
            || self.dirty
            || has_completed_decodes
            || self
                .tracked_scroll_handles
                .iter()
                .any(|(handle, rendered)| handle.offset() != *rendered)
            || self.last_drawn_revision != app.state_revision()
    }

    /// Returns `true` if this window needs a redraw for `root_view`, accounting for local
    /// invalidation, [`App::state_revision`], and whether the prepared frame belongs to a
    /// different root entity (or different [`App`] arena).
    pub fn needs_redraw_for<V: Render>(&self, root_view: &Entity<V>, app: &App) -> bool {
        self.needs_redraw(app)
            || self.prepared_root != Some((root_view.app_id(), root_view.entity_id()))
    }

    /// Marks this window locally dirty so the next [`Self::draw_if_needed`] rebuilds its frame.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Returns the window's cached OS appearance (`Light`, `Dark`, or `Unknown`), kept up to date
    /// by `PlatformEvent::AppearanceChanged`.
    pub fn appearance(&self) -> Appearance {
        self.appearance
    }

    /// Returns the window's cached OS accessibility preferences (high contrast, reduce motion,
    /// reduce transparency).
    pub fn accessibility_preferences(&self) -> AccessibilityPreferences {
        self.accessibility_preferences
    }

    /// Returns the window's active [`crate::Theme`]: an explicit [`crate::App`] global override
    /// if set via [`crate::App::set_theme`], otherwise the [`crate::App::theme_family`] palette
    /// for the window's OS appearance and high-contrast accessibility preference.
    pub fn theme(&self, app: &App) -> crate::theme::Theme {
        if let Some(custom) = app.try_global::<crate::theme::Theme>() {
            return custom.clone();
        }
        app.theme_family()
            .resolve(self.appearance, self.accessibility_preferences)
    }

    /// Returns `true` when the OS reports a reduced-motion preference.
    pub fn prefers_reduced_motion(&self) -> bool {
        self.accessibility_preferences.prefers_reduced_motion()
    }

    /// Returns `true` when the OS reports a high-contrast preference.
    pub fn prefers_high_contrast(&self) -> bool {
        self.accessibility_preferences.prefers_high_contrast()
    }

    /// Updates cached OS appearance and accessibility preferences (called at startup by [`crate::run`]).
    pub fn set_os_preferences(&mut self, appearance: Appearance, prefs: AccessibilityPreferences) {
        self.appearance = appearance;
        self.accessibility_preferences = prefs;
    }

    /// Registers a persistent listener invoked whenever the OS light/dark appearance changes.
    pub fn on_appearance_changed(
        &mut self,
        listener: impl Fn(Appearance, &mut Window, &mut App) + 'static,
    ) {
        self.appearance_listeners.push(Rc::new(listener));
    }

    /// Registers a persistent listener invoked whenever any native file dialog completes on this window.
    pub fn on_file_dialog_result(
        &mut self,
        listener: impl Fn(&FileDialogResult, &mut Window, &mut App) + 'static,
    ) {
        self.file_dialog_listeners.push(Rc::new(listener));
    }

    /// Opens a native file dialog anchored to this window via [`App::platform`] and invokes
    /// `on_result` when the user confirms or cancels it.
    pub fn show_file_dialog(
        &mut self,
        options: &FileDialogOptions,
        on_result: impl FnOnce(FileDialogResult, &mut Window, &mut App) + 'static,
        app: &App,
    ) -> Result<u64> {
        let request_id = app.platform().show_file_dialog(self.window_id, options)?;
        self.file_dialog_callbacks
            .insert(request_id, Box::new(on_result));
        Ok(request_id)
    }

    /// Configures the bounded LRU cache limits (maximum entry count and decoded RGBA byte budget)
    /// for lazy [`ImageSource`] textures. Evicted textures are released from the GPU on the next
    /// render pass.
    pub fn set_lazy_image_cache_limits(&mut self, max_entries: usize, max_bytes: usize) {
        self.max_lazy_image_entries = max_entries.max(1);
        self.max_lazy_image_bytes = max_bytes;
        self.evict_lazy_images_if_needed();
    }

    /// Forces synchronous image decoding on the UI thread when `enabled` is `true` (default
    /// `false`, which decodes `Path` and `Bytes` sources off the UI thread whenever an
    /// `EventWaker` is attached to [`App`]).
    pub fn set_sync_image_decode(&mut self, enabled: bool) {
        self.sync_image_decode = enabled;
    }

    /// Clears all cached lazy images and schedules their GPU textures for release on the next
    /// render pass.
    pub fn clear_lazy_image_cache(&mut self) {
        let mut evictions = self.pending_image_evictions.borrow_mut();
        for (_, entry) in self.lazy_image_cache.drain() {
            if let LazyImageStatus::Ready { id, .. } = entry.status {
                evictions.push(id);
            }
        }
        self.pending_image_uploads.borrow_mut().clear();
        self.dirty = true;
    }

    /// Number of ready (decoded) lazy images currently held in the LRU cache.
    pub fn lazy_image_cache_len(&self) -> usize {
        self.lazy_image_cache
            .values()
            .filter(|e| matches!(e.status, LazyImageStatus::Ready { .. }))
            .count()
    }

    /// Total decoded RGBA8 bytes currently held in the lazy image LRU cache.
    pub fn lazy_image_cache_bytes(&self) -> usize {
        self.lazy_image_cache
            .values()
            .filter_map(|e| match e.status {
                LazyImageStatus::Ready { byte_size, .. } => Some(byte_size),
                _ => None,
            })
            .sum()
    }

    /// Returns `true` if any background image decodes are currently in flight.
    pub fn has_pending_image_decodes(&self) -> bool {
        self.lazy_image_cache
            .values()
            .any(|e| matches!(e.status, LazyImageStatus::Decoding))
    }

    /// Number of evicted lazy image IDs queued for GPU texture release on the next render pass.
    pub fn pending_image_eviction_count(&self) -> usize {
        self.pending_image_evictions.borrow().len()
    }

    /// Integrates any completed background image decodes into the LRU cache and queues their
    /// decoded RGBA8 pixels for GPU upload. Returns `true` if any decode completed.
    pub fn drain_decoded_images(&mut self) -> bool {
        let completed: Vec<DecodedLazyImage> = {
            let Ok(mut guard) = self.decoded_image_completions.lock() else {
                return false;
            };
            std::mem::take(&mut *guard)
        };
        if completed.is_empty() {
            return false;
        }
        let mut any_applied = false;
        for item in completed {
            let Some(entry) = self.lazy_image_cache.get_mut(&item.key) else {
                continue;
            };
            if !matches!(entry.status, LazyImageStatus::Decoding) {
                continue;
            }
            match item.result {
                Some((width, height, rgba)) => {
                    let id = next_lazy_image_id();
                    let byte_size = rgba.len();
                    self.lazy_image_tick = self.lazy_image_tick.wrapping_add(1);
                    entry.status = LazyImageStatus::Ready {
                        id,
                        width,
                        height,
                        byte_size,
                    };
                    entry.access_tick = self.lazy_image_tick;
                    self.pending_image_uploads
                        .borrow_mut()
                        .push((id, width, height, rgba));
                    any_applied = true;
                }
                None => {
                    entry.status = LazyImageStatus::Failed;
                    any_applied = true;
                }
            }
        }
        if any_applied {
            self.evict_lazy_images_if_needed();
            self.dirty = true;
        }
        any_applied
    }

    fn evict_lazy_images_if_needed(&mut self) {
        let current_frame = self.lazy_image_frame;
        let mut evictions = self.pending_image_evictions.borrow_mut();

        // Next enforce entry count and byte budgets using LRU order, skipping entries actively
        // referenced by the current frame's scene so we never evict a texture before drawing it.
        let mut ready_count = 0usize;
        let mut ready_bytes = 0usize;
        for entry in self.lazy_image_cache.values() {
            if let LazyImageStatus::Ready { byte_size, .. } = entry.status {
                ready_count += 1;
                ready_bytes = ready_bytes.saturating_add(byte_size);
            }
        }

        if ready_count <= self.max_lazy_image_entries && ready_bytes <= self.max_lazy_image_bytes {
            return;
        }

        let mut candidates: Vec<(u64, LazyImageKey, usize)> = self
            .lazy_image_cache
            .iter()
            .filter_map(|(k, entry)| match entry.status {
                LazyImageStatus::Ready { byte_size, .. }
                    if entry.last_used_frame != current_frame =>
                {
                    Some((entry.access_tick, k.clone(), byte_size))
                }
                _ => None,
            })
            .collect();
        candidates.sort_by_key(|(tick, _, _)| *tick);

        for (_, key, byte_size) in candidates {
            if ready_count <= self.max_lazy_image_entries
                && ready_bytes <= self.max_lazy_image_bytes
            {
                break;
            }
            if let Some(entry) = self.lazy_image_cache.remove(&key)
                && let LazyImageStatus::Ready { id, .. } = entry.status
            {
                evictions.push(id);
                ready_count = ready_count.saturating_sub(1);
                ready_bytes = ready_bytes.saturating_sub(byte_size);
            }
        }
    }

    /// Keys encoded bytes and raw pixels by content, so a fresh `Arc` holding the same image (for
    /// example `img(bytes.to_vec())` in a render function) hits the cache instead of decoding
    /// again every frame.
    fn make_lazy_image_key(&mut self, source: &ImageSource) -> LazyImageKey {
        match source {
            ImageSource::Id(_) => unreachable!(),
            ImageSource::Path(path) => {
                let (len, mtime) = std::fs::metadata(path)
                    .map(|m| (m.len(), m.modified().ok()))
                    .unwrap_or((0, None));
                LazyImageKey::Path {
                    path: path.clone(),
                    len,
                    mtime,
                }
            }
            ImageSource::Bytes(bytes) => LazyImageKey::Content {
                kind: 2,
                len: bytes.len(),
                width: 0,
                height: 0,
                hash: self.content_hash_memo.hash(bytes),
            },
            ImageSource::Rgba {
                width,
                height,
                pixels,
            } => LazyImageKey::Content {
                kind: 3,
                len: pixels.len(),
                width: *width,
                height: *height,
                hash: self.content_hash_memo.hash(pixels),
            },
        }
    }

    /// Decodes/resolves a lazy [`ImageSource`] (path, encoded bytes, or raw RGBA8), caching the
    /// assigned [`ImageId`] in a bounded LRU cache and queuing GPU upload/eviction for the next
    /// [`Self::render_to_renderer`].
    ///
    /// When an [`gedk_platform::EventWaker`] is attached to `cx` (as under [`crate::run`])
    /// and neither `force_sync` nor [`Self::set_sync_image_decode`] is set, encoded `Path` and
    /// `Bytes` sources decode on a background worker thread and wake the event loop when ready.
    pub(crate) fn resolve_lazy_image(
        &mut self,
        source: &ImageSource,
        cx: &App,
        force_sync: bool,
    ) -> Option<(ImageId, u32, u32)> {
        if let ImageSource::Id(id) = source {
            return Some((*id, 0, 0));
        }

        let cache_key = self.make_lazy_image_key(source);
        self.lazy_image_tick = self.lazy_image_tick.wrapping_add(1);
        let tick = self.lazy_image_tick;
        let frame = self.lazy_image_frame;

        if let Some(entry) = self.lazy_image_cache.get_mut(&cache_key) {
            entry.access_tick = tick;
            entry.last_used_frame = frame;
            return match entry.status {
                LazyImageStatus::Ready {
                    id, width, height, ..
                } => Some((id, width, height)),
                LazyImageStatus::Decoding | LazyImageStatus::Failed => None,
            };
        }

        // Raw RGBA8 needs no decoding — register immediately on the UI thread.
        if let ImageSource::Rgba {
            width,
            height,
            pixels,
        } = source
        {
            let expected = (*width as usize)
                .saturating_mul(*height as usize)
                .saturating_mul(4);
            if *width == 0 || *height == 0 || pixels.len() != expected {
                return None;
            }
            let id = next_lazy_image_id();
            let byte_size = pixels.len();
            self.lazy_image_cache.insert(
                cache_key,
                LazyImageEntry {
                    status: LazyImageStatus::Ready {
                        id,
                        width: *width,
                        height: *height,
                        byte_size,
                    },
                    access_tick: tick,
                    last_used_frame: frame,
                },
            );
            self.pending_image_uploads
                .borrow_mut()
                .push((id, *width, *height, Arc::clone(pixels)));
            self.evict_lazy_images_if_needed();
            return Some((id, *width, *height));
        }

        // Encoded Path / Bytes sources: decode asynchronously on a background worker when a
        // live EventWaker is present and synchronous decode wasn't requested.
        let use_async = !force_sync && !self.sync_image_decode && cx.event_waker().is_some();
        if use_async {
            #[cfg(any(feature = "image-png", feature = "images"))]
            {
                let bg_source = source.clone();
                let key_clone = cache_key.clone();
                let completions = Arc::clone(&self.decoded_image_completions);
                let waker = cx.event_waker();
                self.lazy_image_cache.insert(
                    cache_key,
                    LazyImageEntry {
                        status: LazyImageStatus::Decoding,
                        access_tick: tick,
                        last_used_frame: frame,
                    },
                );
                cx.background_executor()
                    .spawn(async move {
                        let result = decode_encoded_image(&bg_source);
                        if let Ok(mut guard) = completions.lock() {
                            guard.push(DecodedLazyImage {
                                key: key_clone,
                                result,
                            });
                        }
                        if let Some(waker) = waker {
                            waker.wake();
                        }
                    })
                    .detach();
                return None;
            }
            #[cfg(not(any(feature = "image-png", feature = "images")))]
            {
                return None;
            }
        }

        let (width, height, rgba) = decode_encoded_image(source)?;
        let id = next_lazy_image_id();
        let byte_size = rgba.len();
        self.lazy_image_cache.insert(
            cache_key,
            LazyImageEntry {
                status: LazyImageStatus::Ready {
                    id,
                    width,
                    height,
                    byte_size,
                },
                access_tick: tick,
                last_used_frame: frame,
            },
        );
        self.pending_image_uploads
            .borrow_mut()
            .push((id, width, height, rgba));
        self.evict_lazy_images_if_needed();
        Some((id, width, height))
    }

    /// Releases evicted lazy [`ImageSource`] GPU textures and uploads any newly decoded textures
    /// queued during the last draw pass. Called automatically by [`Self::render_to_renderer`].
    /// Drains queued texture work. An upload whose image was evicted before it reached the
    /// renderer is dropped, since the window no longer owns that ID and could never free it.
    #[allow(clippy::type_complexity)]
    fn take_pending_image_work(&self) -> (Vec<ImageId>, Vec<(ImageId, u32, u32, Arc<[u8]>)>) {
        let evictions: Vec<ImageId> = self
            .pending_image_evictions
            .borrow_mut()
            .drain(..)
            .collect();
        let mut uploads: Vec<_> = self.pending_image_uploads.borrow_mut().drain(..).collect();
        uploads.retain(|(id, ..)| !evictions.contains(id));
        (evictions, uploads)
    }

    /// Releases evicted lazy [`ImageSource`] textures and uploads any newly decoded textures into
    /// any [`ImageStore`] (`Renderer2D`, `OffscreenGlRenderer`, `SoftwareRasterizer`,
    /// `OffscreenRenderer`, or a custom renderer).
    pub fn upload_pending_images(&self, renderer: &mut impl ImageStore) -> Result<()> {
        let (evictions, uploads) = self.take_pending_image_work();
        for id in evictions {
            renderer.unregister_rgba_image(id);
        }
        for (id, width, height, rgba) in uploads {
            renderer.register_rgba_image_arc_with_id(id, width, height, rgba)?;
        }
        Ok(())
    }

    /// Releases evicted lazy [`ImageSource`] textures and uploads any newly decoded textures into
    /// an [`gedk_renderer::OffscreenGlRenderer`] (compatibility alias for [`Self::upload_pending_images`]).
    #[cfg(all(
        feature = "renderer-gpu",
        any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows",
            target_os = "macos"
        )
    ))]
    pub fn upload_pending_images_offscreen(
        &self,
        renderer: &mut gedk_renderer::OffscreenGlRenderer,
    ) -> Result<()> {
        self.upload_pending_images(renderer)
    }

    /// Releases evicted lazy [`ImageSource`] buffers and registers newly decoded RGBA8 images
    /// on a CPU [`gedk_renderer::SoftwareRasterizer`] (compatibility alias for
    /// [`Self::upload_pending_images`]).
    #[cfg(feature = "renderer-software")]
    pub fn upload_pending_images_software(
        &self,
        rasterizer: &mut gedk_renderer::SoftwareRasterizer,
    ) -> Result<()> {
        self.upload_pending_images(rasterizer)
    }

    /// Number of lazily decoded images waiting to be uploaded to a GPU renderer.
    pub fn pending_image_upload_count(&self) -> usize {
        self.pending_image_uploads.borrow().len()
    }

    /// Applies the window's active cursor and IME bounds onto `PlatformApp`.
    pub fn sync_platform_state(&self, platform: &PlatformApp) -> Result<()> {
        let _ = platform.set_cursor_shape(self.resolved_cursor);
        if self.ime_reset_pending.replace(false) && self.ime.active {
            let _ = platform.set_ime_active(self.window_id, false);
        }
        let _ = platform.set_ime_active(self.window_id, self.ime.active);
        if self.ime.active {
            let _ = platform.set_ime_rect(self.window_id, self.ime.cursor_rect.to_rect());
        }
        Ok(())
    }

    // ---- Focus management ----

    pub fn focus(&mut self, handle: &FocusHandle, app: &mut App) {
        self.focus_id(handle.id, app);
    }

    pub fn focus_id(&mut self, id: FocusId, app: &mut App) {
        self.change_focus(Some(id), app);
    }

    pub fn blur(&mut self, app: &mut App) {
        self.change_focus(None, app);
    }

    pub fn focused_id(&self) -> Option<FocusId> {
        self.focused_id
    }

    pub fn focus_hierarchy(&self) -> &FocusHierarchy {
        &self.focus_hierarchy
    }

    pub fn focus_next(&mut self, app: &mut App) {
        if let Some(next) = self.focus_hierarchy.next_tab_stop(self.focused_id, false) {
            self.change_focus(Some(next), app);
        }
    }

    pub fn focus_prev(&mut self, app: &mut App) {
        if let Some(prev) = self.focus_hierarchy.next_tab_stop(self.focused_id, true) {
            self.change_focus(Some(prev), app);
        }
    }

    fn change_focus(&mut self, new_focus: Option<FocusId>, app: &mut App) {
        self.change_focus_with_fallback(new_focus, None, app);
    }

    fn change_focus_with_fallback(
        &mut self,
        new_focus: Option<FocusId>,
        vanished_old_listeners: Option<Vec<FocusChangeListener>>,
        app: &mut App,
    ) {
        self.with_suspended_mouse_down_capture(|win| {
            win.change_focus_with_fallback_inner(new_focus, vanished_old_listeners, app);
        });
    }

    fn change_focus_with_fallback_inner(
        &mut self,
        new_focus: Option<FocusId>,
        vanished_old_listeners: Option<Vec<FocusChangeListener>>,
        app: &mut App,
    ) {
        let prev = self.focused_id;
        if prev == new_focus {
            return;
        }
        self.focused_id = new_focus;
        self.tooltip_state.borrow_mut().on_focus_change(new_focus);
        self.pending_keystrokes.clear();
        self.dirty = true;

        if let Some(old_id) = prev {
            let listeners = self
                .dispatch_tree
                .node_for_focus(old_id)
                .map(|node_id| self.dispatch_tree.node(node_id).focus_change.clone())
                .or(vanished_old_listeners);
            if let Some(listeners) = listeners {
                for l in listeners {
                    l(false, self, app);
                }
            }
        }
        if self.focused_id == new_focus
            && let Some(new_id) = new_focus
            && let Some(node_id) = self.dispatch_tree.node_for_focus(new_id)
        {
            let listeners = self.dispatch_tree.node(node_id).focus_change.clone();
            for l in listeners {
                l(true, self, app);
            }
        }
        if self.focused_id == new_focus {
            match new_focus {
                Some(new_id) => self.request_focus_reveal(new_id),
                None => self.pending_focus_reveal = None,
            }
        }
        app.flush_effects();
    }

    /// Scrolls every scrolling ancestor of `focus_id` to reveal it if it is already in the current
    /// frame's dispatch tree; otherwise queues it to be revealed after the next prepaint.
    fn request_focus_reveal(&mut self, focus_id: FocusId) {
        if self.reveal_focus_in_scroll_ancestors(focus_id).is_some() {
            self.pending_focus_reveal = None;
        } else {
            self.pending_focus_reveal = Some(focus_id);
        }
    }

    /// Minimally scrolls every scrolling ancestor of `focus_id` within the same deferred layer so
    /// the focused element is visible (`scrollIntoView({ block: "nearest", inline: "nearest" })`).
    ///
    /// Returns `Some(scrolled)` if `focus_id` is present in the dispatch tree (`scrolled == true`
    /// when at least one ancestor's scroll offset changed), or `None` if not yet prepainted.
    fn reveal_focus_in_scroll_ancestors(&mut self, focus_id: FocusId) -> Option<bool> {
        let target_node_id = self.dispatch_tree.node_for_focus(focus_id)?;
        let path = self.dispatch_tree.path_to(target_node_id);
        let (target_layer, mut rect) = {
            let node = self.dispatch_tree.node(target_node_id);
            (node.deferred_layer, node.bounds)
        };
        let mut any_scrolled = false;

        // Walk strict ancestors innermost-to-outermost, stopping at deferred overlay boundaries
        // because overlays paint in root coordinates outside enclosing clips/scrollers.
        for &ancestor_id in path[..path.len().saturating_sub(1)].iter().rev() {
            let (ancestor_layer, vp, info) = {
                let node = self.dispatch_tree.node(ancestor_id);
                (
                    node.deferred_layer,
                    node.bounds,
                    node.scroll_container.clone(),
                )
            };
            if ancestor_layer != target_layer {
                break;
            }
            let Some(info) = info else {
                continue;
            };

            let cur = info
                .scroll_handle
                .as_ref()
                .map_or_else(|| self.scroll_offset(info.scroll_key), ScrollHandle::offset);
            let pending_x = if info.scroll_x {
                cur.x.0 - info.rendered_offset.x.0
            } else {
                0.0
            };
            let pending_y = if info.scroll_y {
                cur.y.0 - info.rendered_offset.y.0
            } else {
                0.0
            };

            // Bring `rect` into this ancestor's current scroll position (accounting for any
            // offset changes applied since `rendered_offset` without an intervening draw).
            rect.origin.x = px(rect.origin.x.0 - pending_x);
            rect.origin.y = px(rect.origin.y.0 - pending_y);

            let max_x = info.max_offset.x.0.max(0.0);
            let max_y = info.max_offset.y.0.max(0.0);

            let mut next_x = cur.x.0;
            if info.scroll_x && vp.size.width.0 > 0.0 {
                let dx = crate::scroll::nearest_scroll_delta(
                    rect.origin.x.0,
                    rect.origin.x.0 + rect.size.width.0,
                    vp.origin.x.0,
                    vp.origin.x.0 + vp.size.width.0,
                );
                next_x = (cur.x.0 + dx).clamp(0.0, max_x);
            }

            let mut next_y = cur.y.0;
            if info.scroll_y && vp.size.height.0 > 0.0 {
                let dy = crate::scroll::nearest_scroll_delta(
                    rect.origin.y.0,
                    rect.origin.y.0 + rect.size.height.0,
                    vp.origin.y.0,
                    vp.origin.y.0 + vp.size.height.0,
                );
                next_y = (cur.y.0 + dy).clamp(0.0, max_y);
            }

            let applied_x = if info.scroll_x { next_x - cur.x.0 } else { 0.0 };
            let applied_y = if info.scroll_y { next_y - cur.y.0 } else { 0.0 };

            if applied_x.abs() > 1e-4 || applied_y.abs() > 1e-4 {
                let next = Point::new(px(next_x), px(next_y));
                self.set_scroll_offset(info.scroll_key, next);
                if let Some(handle) = &info.scroll_handle {
                    handle.set_offset(next);
                }
                self.dirty = true;
                any_scrolled = true;
                rect.origin.x = px(rect.origin.x.0 - applied_x);
                rect.origin.y = px(rect.origin.y.0 - applied_y);
            }

            // Propagate the portion of `rect` visible inside this viewport to outer scrollers.
            if info.scroll_x && vp.size.width.0 > 0.0 {
                let left = rect.origin.x.0.max(vp.origin.x.0);
                let right =
                    (rect.origin.x.0 + rect.size.width.0).min(vp.origin.x.0 + vp.size.width.0);
                if right > left {
                    rect.origin.x = px(left);
                    rect.size.width = px(right - left);
                }
            }
            if info.scroll_y && vp.size.height.0 > 0.0 {
                let top = rect.origin.y.0.max(vp.origin.y.0);
                let bottom =
                    (rect.origin.y.0 + rect.size.height.0).min(vp.origin.y.0 + vp.size.height.0);
                if bottom > top {
                    rect.origin.y = px(top);
                    rect.size.height = px(bottom - top);
                }
            }
        }

        Some(any_scrolled)
    }

    // ---- Element ID, TextStyle, Focus, Dispatch, Hitbox, Layout, Clip, A11y helpers ----

    #[inline]
    fn extend_id_hash(seed: u64, id: &ElementId) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        seed.hash(&mut h);
        id.hash(&mut h);
        h.finish()
    }

    pub fn push_element_id(&mut self, id: ElementId) -> GlobalElementId {
        let prev = self.element_id_hash_stack.last().copied().unwrap_or(0);
        let next = Self::extend_id_hash(prev, &id);
        self.element_id_hash_stack.push(next);
        self.element_id_stack.push(id);
        GlobalElementId(self.element_id_stack.clone())
    }

    #[inline]
    pub(crate) fn push_element_id_only(&mut self, id: ElementId) {
        let prev = self.element_id_hash_stack.last().copied().unwrap_or(0);
        let next = Self::extend_id_hash(prev, &id);
        self.element_id_hash_stack.push(next);
        self.element_id_stack.push(id);
    }

    pub fn pop_element_id(&mut self) {
        self.element_id_stack.pop();
        self.element_id_hash_stack.pop();
    }

    pub fn text_style(&self) -> TextStyle {
        self.text_style_stack.last().cloned().unwrap_or_default()
    }

    #[inline]
    pub(crate) fn text_style_ref(&self) -> &TextStyle {
        self.text_style_stack
            .last()
            .expect("text_style_stack always has base entry")
    }

    pub fn with_text_style<R>(&mut self, style: TextStyle, f: impl FnOnce(&mut Self) -> R) -> R {
        self.text_style_stack.push(style);
        let r = f(self);
        self.text_style_stack.pop();
        r
    }

    pub fn font_features(&self) -> FontFeatures {
        self.font_features_stack.last().cloned().unwrap_or_default()
    }

    #[inline]
    pub(crate) fn font_features_ref(&self) -> &FontFeatures {
        self.font_features_stack
            .last()
            .expect("font_features_stack always has base entry")
    }

    pub fn with_font_features<R>(
        &mut self,
        features: FontFeatures,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.font_features_stack.push(features);
        let r = f(self);
        self.font_features_stack.pop();
        r
    }

    pub fn font_weight(&self) -> FontWeight {
        self.font_weight_stack.last().copied().unwrap_or_default()
    }

    pub fn with_font_weight<R>(&mut self, weight: FontWeight, f: impl FnOnce(&mut Self) -> R) -> R {
        self.font_weight_stack.push(weight);
        let r = f(self);
        self.font_weight_stack.pop();
        r
    }

    /// Logical rem size (16.0 px).
    pub fn rem_size(&self) -> Pixels {
        px(16.0)
    }

    /// Requests a follow-up animation frame by marking this window dirty and armed for animation.
    pub fn request_animation_frame(&mut self) {
        self.dirty = true;
        self.animation_frame_requested = true;
    }

    /// Returns whether an active animation requested another frame during the latest draw pass.
    pub fn has_pending_animation_frame(&self) -> bool {
        self.animation_frame_requested
    }

    /// Returns the current frame timestamp used by declarative [`crate::Animation`] elements.
    pub fn animation_time(&self) -> Instant {
        self.animation_now
    }

    /// Advances the frame animation clock to wall-clock `Instant::now()`.
    pub fn tick_animation_clock(&mut self) {
        let now = Instant::now();
        if now > self.animation_now {
            self.animation_now = now;
        }
    }

    /// Deterministically advances the animation clock by `dt` (for tests and offline renders).
    pub fn advance_animation_clock(&mut self, dt: Duration) {
        self.animation_now += dt;
        if self.animation_frame_requested {
            self.dirty = true;
        }
    }

    /// Returns elapsed duration since animation `key` first started (recording start on first use).
    pub fn animation_elapsed(&mut self, key: u64) -> Duration {
        let now = self.animation_now;
        let start = *self.animation_starts.entry(key).or_insert(now);
        now.saturating_duration_since(start)
    }

    /// Resets the start timestamp of animation `key` so it replays from `0.0`.
    pub fn reset_animation(&mut self, key: u64) {
        self.animation_starts.insert(key, self.animation_now);
        self.request_animation_frame();
    }

    /// Queues a [`crate::Deferred`] element to paint after the main element tree in layer order.
    pub(crate) fn push_deferred_paint(&mut self, layer: DeferredLayer, element: AnyElement) {
        self.deferred_paints.push((layer, element));
    }

    /// Enters a new deferred layer one level above the current one and returns the previous
    /// layer, which the caller passes back to [`Self::restore_deferred_layer`].
    pub(crate) fn push_deferred_layer(&mut self, priority: usize) -> DeferredLayer {
        let layer = DeferredLayer {
            depth: self.deferred_layer.depth + 1,
            priority,
            seq: self.next_deferred_seq,
        };
        self.next_deferred_seq += 1;
        if let Some(scope) = self.open_modal_scopes.last_mut()
            && scope.overlay_layer.is_none()
        {
            scope.overlay_layer = Some(layer);
        }
        std::mem::replace(&mut self.deferred_layer, layer)
    }

    pub(crate) fn restore_deferred_layer(&mut self, previous: DeferredLayer) {
        self.deferred_layer = previous;
    }

    /// Returns the deferred layer currently being prepainted.
    pub(crate) fn deferred_layer(&self) -> DeferredLayer {
        self.deferred_layer
    }

    /// Computes Taffy layout for a standalone subtree (used by virtualized lists).
    pub(crate) fn compute_sublayout(&mut self, root: LayoutId, available: Size<Pixels>) {
        self.layout_engine.compute_layout(root, available);
    }

    /// Paints a tessellated vector [`Path`] directly into the current [`Scene`] under the
    /// active content mask.
    pub fn paint_path(&mut self, path: Path, color: impl Into<Rgba>) {
        let rgba: Rgba = color.into();
        if !path.is_empty() && rgba.a > 0.0001 {
            self.scene
                .insert_path_triangles(path.vertices(), rgba.to_array());
        }
    }

    /// Tessellates `builder` into a reusable thread-local vertex buffer and paints it directly
    /// into the current [`Scene`] without allocating a temporary [`Path`].
    ///
    /// Consistently consumes all pending contours and any pending affine transform on `builder`
    /// (matching [`crate::path::PathBuilder::tessellate_into`]) while retaining its internal
    /// scratch capacity for subsequent builds.
    pub fn paint_path_builder(
        &mut self,
        builder: &mut crate::path::PathBuilder,
        color: impl Into<Rgba>,
    ) {
        let rgba: Rgba = color.into();
        if rgba.a <= 0.0001 {
            builder.consume_pending();
            return;
        }
        builder.paint_into_scene(&mut self.scene, rgba.to_array());
    }

    /// Paints an immediate-mode [`PaintQuad`] directly into the current [`Scene`] under the
    /// active content mask, honoring [`crate::BorderStyle`].
    pub fn paint_quad(&mut self, q: PaintQuad) {
        if q.bounds.is_empty() {
            return;
        }
        self.scene.insert_quad_ex(
            q.bounds.to_rect(),
            gedk_platform::QuadBackground::Solid(q.background.to_array()),
            q.border_color.to_array(),
            q.corner_radii.to_scene(),
            q.border_widths.to_scene(),
            q.border_style.to_scene(),
        );
    }

    /// Paints a batch of mutually disjoint solid-color rectangles in one spatial-tree pass.
    pub fn paint_disjoint_solid_quads(&mut self, rects: &[gedk_platform::Rect], color: Rgba) {
        self.scene
            .insert_disjoint_solid_quads(rects, color.to_array());
    }

    pub fn request_layout(&mut self, style: &Style, children: &[LayoutId]) -> LayoutId {
        self.layout_engine.request_layout(style, children)
    }

    pub(crate) fn request_fixed_layout(
        &mut self,
        style: &Style,
        width: f32,
        height: f32,
    ) -> LayoutId {
        self.layout_engine
            .request_fixed_layout(style, width, height)
    }

    #[inline]
    pub(crate) fn begin_child_layouts(&self) -> usize {
        self.child_layout_scratch.len()
    }

    #[inline]
    pub(crate) fn push_child_layout(&mut self, id: LayoutId) {
        self.child_layout_scratch.push(id);
    }

    #[inline]
    pub(crate) fn finish_child_layouts(&mut self, mark: usize, style: &Style) -> LayoutId {
        let lid = self
            .layout_engine
            .request_layout(style, &self.child_layout_scratch[mark..]);
        self.child_layout_scratch.truncate(mark);
        lid
    }

    pub(crate) fn request_text_layout(
        &mut self,
        style: &Style,
        measure: crate::elements::text::TextMeasure,
    ) -> LayoutId {
        self.layout_engine.request_text_layout(style, measure)
    }

    pub fn request_measured_layout(
        &mut self,
        style: &Style,
        measure: impl FnMut(Size<Option<Pixels>>, Size<taffy::prelude::AvailableSpace>) -> Size<Pixels>
        + 'static,
    ) -> LayoutId {
        self.layout_engine.request_measured_layout(style, measure)
    }

    pub fn layout_bounds(&self, id: LayoutId, parent_origin: Point<Pixels>) -> Bounds<Pixels> {
        self.layout_engine.layout_bounds(id, parent_origin)
    }

    /// See [`crate::layout::TaffyLayoutEngine::rounding_residual`].
    pub fn rounding_residual(&self, id: LayoutId) -> Point<Pixels> {
        self.layout_engine.rounding_residual(id)
    }

    /// The offset from the rounded origin of the element being prepainted or painted to its
    /// unrounded layout position. Layout rounds every box to whole pixels; text a browser lays
    /// out keeps the fraction, which an element can add back here.
    pub fn layout_residual(&self) -> Point<Pixels> {
        self.layout_residual
    }

    pub(crate) fn replace_layout_residual(&mut self, residual: Point<Pixels>) -> Point<Pixels> {
        std::mem::replace(&mut self.layout_residual, residual)
    }

    pub fn content_size(&self, id: LayoutId) -> Size<Pixels> {
        self.layout_engine.content_size(id)
    }

    pub fn current_dispatch_node(&self) -> Option<DispatchNodeId> {
        self.dispatch_tree.current_node()
    }

    pub fn push_dispatch_node(&mut self) -> DispatchNodeId {
        let id = self.dispatch_tree.push_node();
        self.dispatch_tree.node_mut(id).deferred_layer = self.deferred_layer;
        id
    }

    pub fn pop_dispatch_node(&mut self) {
        self.dispatch_tree.pop_node();
    }

    /// Derives a deterministic positional element key for an anonymous element scoped to the
    /// active ancestor [`ElementId`] stack, parent dispatch element key, and sibling ordinal.
    ///
    /// Positional identity keeps clicks/drags on anonymous controls intact across normal redraws
    /// (such as `:active` repaints between mouse-down and mouse-up) and distinguishes anonymous
    /// children under different keyed ancestors. Reorderable or conditionally replaced interactive
    /// siblings under the same parent must carry explicit `.id(...)` values for cross-frame
    /// gesture ownership.
    pub fn next_anonymous_element_key(&mut self, parent_dispatch: Option<DispatchNodeId>) -> u64 {
        let path_hash = self.element_id_hash_stack.last().copied().unwrap_or(0);

        let parent_key = parent_dispatch.and_then(|id| self.dispatch_tree.node(id).element_key);
        let ord = self
            .anon_element_ordinals
            .entry((path_hash, parent_key))
            .or_insert(0);
        let my_ord = *ord;
        *ord += 1;

        // Mix (0xA110, path_hash, parent_key, my_ord) deterministically without SipHash overhead.
        const K: u64 = 0x517cc1b727220a95;
        let mut h = 0xA110_u64.wrapping_mul(K) ^ path_hash;
        h = h.rotate_left(5).wrapping_mul(K) ^ parent_key.unwrap_or(0x9e37_79b9_7f4a_7c15);
        h = h.rotate_left(5).wrapping_mul(K) ^ my_ord;
        h ^ (h >> 33)
    }

    pub fn dispatch_node_mut(&mut self, id: DispatchNodeId) -> &mut crate::dispatch::DispatchNode {
        self.dispatch_tree.node_mut(id)
    }

    /// Returns every top-level dispatch node (`parent == None`) registered so far in this frame.
    pub(crate) fn root_dispatch_nodes(&self) -> Vec<DispatchNodeId> {
        self.dispatch_tree
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.parent.is_none())
            .map(|(i, _)| DispatchNodeId(i))
            .collect()
    }

    pub fn register_focus(&mut self, handle: &FocusHandle) {
        let parent = self.focus_stack.last().copied();
        self.focus_hierarchy.register(handle, parent);
        self.focus_stack.push(handle.id);
    }

    pub fn pop_focus(&mut self) {
        self.focus_stack.pop();
    }

    pub fn insert_hitbox(
        &mut self,
        bounds: Bounds<Pixels>,
        behavior: HitboxBehavior,
        cursor_style: Option<CursorShape>,
        dispatch_node: Option<DispatchNodeId>,
        element_key: Option<u64>,
    ) -> HitboxId {
        let id = HitboxId(self.next_hitbox_id);
        self.next_hitbox_id += 1;
        let content_mask = self.scene.current_content_mask();
        self.hitboxes.push(Hitbox {
            id,
            bounds,
            content_mask,
            behavior,
            cursor_style,
            dispatch_node,
            element_key,
        });
        self.hitbox_layers.push(self.deferred_layer);
        id
    }

    /// Inserts a fallback hitbox behind all existing hitboxes at index 0.
    pub(crate) fn insert_background_hitbox(
        &mut self,
        bounds: Bounds<Pixels>,
        dispatch_node: DispatchNodeId,
        element_key: Option<u64>,
    ) -> HitboxId {
        let id = HitboxId(self.next_hitbox_id);
        self.next_hitbox_id += 1;
        let content_mask = self.scene.current_content_mask();
        self.hitboxes.insert(
            0,
            Hitbox {
                id,
                bounds,
                content_mask,
                behavior: HitboxBehavior::Normal,
                cursor_style: None,
                dispatch_node: Some(dispatch_node),
                element_key,
            },
        );
        self.hitbox_layers.insert(0, self.deferred_layer);
        id
    }

    pub fn with_content_mask<R>(
        &mut self,
        bounds: Bounds<Pixels>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.scene.push_content_mask(bounds.to_rect());
        let r = f(self);
        self.scene.pop_content_mask();
        r
    }

    /// Runs `f` under the window's root content mask instead of the enclosing clip. Deferred
    /// overlays paint after the main tree under the root mask, so they prepaint under it too.
    pub(crate) fn with_root_content_mask<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.scene.push_root_content_mask();
        let r = f(self);
        self.scene.pop_content_mask();
        r
    }

    /// Pushes a per-axis content mask that clips only along axes where `clip_x`/`clip_y` is true,
    /// leaving unclipped axes bounded by the enclosing active content mask.
    pub(crate) fn with_axis_content_mask<R>(
        &mut self,
        bounds: Bounds<Pixels>,
        clip_x: bool,
        clip_y: bool,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if !clip_x && !clip_y {
            return f(self);
        }
        let current = self.scene.current_content_mask().bounds;
        let x = if clip_x { bounds.origin.x.0 } else { current.x };
        let width = if clip_x {
            bounds.size.width.0
        } else {
            current.width
        };
        let y = if clip_y { bounds.origin.y.0 } else { current.y };
        let height = if clip_y {
            bounds.size.height.0
        } else {
            current.height
        };
        let mask = Bounds::new(
            Point::new(Pixels(x), Pixels(y)),
            Size::new(Pixels(width), Pixels(height)),
        );
        self.with_content_mask(mask, f)
    }

    pub fn is_element_hovered(&self, element_key: u64) -> bool {
        self.hovered_element_keys.contains(&element_key)
    }

    pub fn is_element_active(&self, element_key: u64) -> bool {
        self.active_element_keys.contains(&element_key)
    }

    pub fn scroll_offset(&self, element_key: u64) -> Point<Pixels> {
        self.scroll_offsets
            .get(&element_key)
            .copied()
            .unwrap_or(Point::ZERO)
    }

    pub fn set_scroll_offset(&mut self, element_key: u64, offset: Point<Pixels>) {
        if self.scroll_offset(element_key) != offset {
            self.scroll_offsets.insert(element_key, offset);
            self.dirty = true;
        }
    }

    /// Records `handle`'s current offset as the one this frame renders, so later changes made
    /// through the handle mark the window as needing a redraw.
    pub(crate) fn track_scroll_handle(&mut self, handle: &ScrollHandle) {
        self.tracked_scroll_handles
            .push((handle.clone(), handle.offset()));
    }

    /// Records a scrollbar thumb drag on `element_key` along the vertical (`true`) or horizontal
    /// axis. Call after capturing the pointer from the initiating `mouse_down` listener.
    pub(crate) fn begin_scrollbar_drag(&mut self, element_key: u64, vertical: bool) {
        self.scrollbar_drag = Some((element_key, vertical));
    }

    /// Returns the axis of the scrollbar drag on `element_key`, which stays valid only while
    /// that element holds the pointer capture taken when the drag began.
    pub(crate) fn scrollbar_drag_axis(&self, element_key: u64) -> Option<bool> {
        match self.scrollbar_drag {
            Some((key, vertical))
                if key == element_key && self.captured_pointer_element() == Some(element_key) =>
            {
                Some(vertical)
            }
            _ => None,
        }
    }

    /// Applies a scroll delta clamped to `[0, max_offset]` and returns `true` iff the scroll
    /// offset actually changed.
    pub fn scroll_by(
        &mut self,
        element_key: u64,
        delta: Point<Pixels>,
        max_offset: Point<Pixels>,
    ) -> bool {
        let cur = self.scroll_offset(element_key);
        let next = Point::new(
            Pixels((cur.x.0 - delta.x.0).clamp(0.0, max_offset.x.0.max(0.0))),
            Pixels((cur.y.0 - delta.y.0).clamp(0.0, max_offset.y.0.max(0.0))),
        );
        if next != cur {
            self.scroll_offsets.insert(element_key, next);
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn stop_propagation(&mut self) {
        self.propagation_stopped = true;
    }

    /// Marks the currently dispatched event as consumed (e.g., an actual scroll offset change)
    /// so lower hit-stack entries and outer built-in handlers do not also consume it.
    pub fn mark_event_consumed(&mut self) {
        self.event_consumed = true;
    }

    pub fn is_event_consumed(&self) -> bool {
        self.event_consumed
    }

    pub fn active_drag(&self) -> Option<&ActiveDrag> {
        self.active_drag.as_ref()
    }

    fn button_click_state_mut(&mut self, button: MouseButton) -> &mut ButtonClickState {
        if let Some(idx) = self.click_states.iter().position(|s| s.button == button) {
            return &mut self.click_states[idx];
        }
        self.click_states.push(ButtonClickState {
            button,
            last_committed: None,
            provisional: None,
        });
        self.click_states
            .last_mut()
            .expect("just pushed button click state")
    }

    fn invalidate_button_clicks(&mut self, button: MouseButton) {
        if let Some(state) = self.click_states.iter_mut().find(|s| s.button == button) {
            state.last_committed = None;
            state.provisional = None;
        }
    }

    fn invalidate_button_committed_click(&mut self, button: MouseButton) {
        if let Some(state) = self.click_states.iter_mut().find(|s| s.button == button) {
            state.last_committed = None;
        }
    }

    fn with_suspended_mouse_down_capture<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = self.active_mouse_down_capture.take();
        let res = f(self);
        self.active_mouse_down_capture = prev;
        res
    }

    /// Captures pointer motion and button release events for the currently dispatching element
    /// during an initiating `mouse_down` listener, registering `on_cancel` to run if capture is
    /// lost on window blur, destroy, target removal, or replacement by another capture.
    ///
    /// Calling this outside a `mouse_down` dispatch (for example from a scroll, file-drop,
    /// typed-action, or `mouse_up` listener, including nested dispatches invoked synchronously
    /// from inside a `mouse_down` listener) or on a node without a stable element key is a no-op.
    pub fn capture_pointer_with_on_cancel(
        &mut self,
        on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        if let Some(ctx) = self.active_mouse_down_capture {
            if let Some(prev) = self.captured_pointer.take()
                && (prev.element_key != ctx.element_key || prev.button != ctx.button)
            {
                self.invalidate_button_clicks(prev.button);
                self.dirty = true;
                self.pending_capture_cancels.push(prev.on_cancel);
            }
            self.captured_pointer = Some(PointerCapture {
                element_key: ctx.element_key,
                dispatch_node: ctx.dispatch_node,
                button: ctx.button,
                start_position: self.mouse_position,
                moved: false,
                on_cancel: Rc::new(on_cancel),
            });
        }
    }

    /// Releases any active pointer capture without invoking its cancellation callback.
    pub fn release_pointer_capture(&mut self) {
        self.captured_pointer = None;
    }

    /// Returns `true` when the element whose listener is running holds the pointer capture,
    /// i.e. it began the current gesture by calling [`Self::capture_pointer_with_on_cancel`] from
    /// its own `mouse_down` listener. The capture ends on button release or cancellation, so drag
    /// listeners can use this to ignore gestures that started on another element.
    pub fn dispatching_element_has_pointer_capture(&self) -> bool {
        self.current_dispatch_element_key
            .is_some_and(|key| self.captured_pointer_element() == Some(key))
    }

    /// Returns the currently pointer-captured element key, if any.
    pub fn captured_pointer_element(&self) -> Option<u64> {
        self.captured_pointer.as_ref().map(|c| c.element_key)
    }

    fn cancel_pointer_capture(&mut self, app: &mut App) {
        if let Some(cap) = self.captured_pointer.take() {
            self.invalidate_button_clicks(cap.button);
            self.dirty = true;
            self.with_suspended_mouse_down_capture(|win| {
                (cap.on_cancel)(win, app);
                app.flush_effects();
            });
        }
    }

    fn flush_pending_capture_cancels(&mut self, app: &mut App) {
        if self.pending_capture_cancels.is_empty() {
            return;
        }
        let cancels = std::mem::take(&mut self.pending_capture_cancels);
        self.with_suspended_mouse_down_capture(|win| {
            for on_cancel in cancels {
                on_cancel(win, app);
            }
            app.flush_effects();
        });
    }

    fn dispatch_node_for_element_key(&self, element_key: u64) -> Option<DispatchNodeId> {
        self.dispatch_tree
            .nodes
            .iter()
            .enumerate()
            .find_map(|(i, n)| (n.element_key == Some(element_key)).then_some(DispatchNodeId(i)))
    }

    /// Returns the laid-out bounds of the dispatch node currently executing a listener callback.
    pub fn current_dispatch_bounds(&self) -> Option<Bounds<Pixels>> {
        self.current_dispatch_bounds
    }

    /// Paints shaped text directly into the current [`Scene`] at `origin` (top-left),
    /// returning the laid-out advance width. Useful inside [`crate::Canvas`] callbacks.
    pub fn paint_text(
        &mut self,
        origin: Point<Pixels>,
        text: &str,
        style: &TextStyle,
        cx: &mut App,
    ) -> f32 {
        let ff = self.font_features();
        ff.with_harfbuzz_str(|feat| self.paint_text_with_features(origin, text, style, feat, cx))
    }

    /// Paints shaped text with explicit OpenType HarfBuzz features directly into the current
    /// [`Scene`] at `origin` (top-left), returning the laid-out advance width.
    pub fn paint_text_with_features(
        &mut self,
        origin: Point<Pixels>,
        text: &str,
        style: &TextStyle,
        features: Option<&str>,
        cx: &mut App,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let font_size = style.font_size.0.max(1.0);
        let raster_scale = self.text_raster_scale();
        let phys_font_size = (font_size * raster_scale).round().max(1.0) as u32;
        let inv_scale = 1.0 / raster_scale;
        if let Some(run) = cx.shape_text_run_with_features(
            text,
            style.font_family.as_deref(),
            phys_font_size,
            features,
        ) && let Some((width, _, ascent, _)) = run.metrics
            && let Some(glyphs) = run.glyphs.as_deref()
        {
            if !glyphs.is_empty() {
                let logical_ascent = (ascent * inv_scale).max(font_size * 0.75);
                self.scene.insert_shaped_glyphs_scaled(
                    glyphs,
                    origin.x.0,
                    origin.y.0 + logical_ascent,
                    style.color.to_array(),
                    raster_scale,
                );
            }
            (width * inv_scale).max(0.0)
        } else {
            text.chars().count() as f32 * font_size * 0.58
        }
    }

    pub fn current_accessibility_parent(&self) -> Option<u64> {
        self.a11y_parent_stack.last().copied()
    }

    pub fn push_accessibility_parent(&mut self, key: u64) {
        self.a11y_parent_stack.push(key);
    }

    pub fn pop_accessibility_parent(&mut self) {
        self.a11y_parent_stack.pop();
    }

    /// Derives a deterministic stable semantic key for an accessibility node from explicit
    /// element identity, focus identity, or its structural `(parent, role, ordinal)` position.
    pub fn next_accessibility_key(
        &mut self,
        element_id_hash: Option<u64>,
        focus_id: Option<FocusId>,
        role: AccessibilityRole,
    ) -> u64 {
        let parent = self.current_accessibility_parent();
        let ord = self.a11y_sibling_ordinals.entry(parent).or_insert(0);
        let my_ord = *ord;
        *ord += 1;

        let mut h = std::collections::hash_map::DefaultHasher::new();
        if let Some(eh) = element_id_hash {
            0u8.hash(&mut h);
            eh.hash(&mut h);
        } else if let Some(fid) = focus_id {
            1u8.hash(&mut h);
            fid.0.hash(&mut h);
        } else {
            2u8.hash(&mut h);
            parent.hash(&mut h);
            (role as i32).hash(&mut h);
            my_ord.hash(&mut h);
        }
        h.finish()
    }

    pub fn push_accessibility_node(&mut self, spec: AccessibilityNodeSpec) {
        self.a11y_specs.push(spec);
    }

    pub fn accessibility_specs(&self) -> &[AccessibilityNodeSpec] {
        &self.a11y_specs
    }

    pub(crate) fn accessibility_specs_mut(&mut self) -> &mut Vec<AccessibilityNodeSpec> {
        &mut self.a11y_specs
    }

    pub(crate) fn tooltip_state(
        &self,
    ) -> Rc<RefCell<crate::elements::tooltip::TooltipWindowState>> {
        Rc::clone(&self.tooltip_state)
    }

    pub(crate) fn menu_state(&self) -> Rc<RefCell<crate::elements::menu::MenuWindowState>> {
        Rc::clone(&self.menu_state)
    }

    pub(crate) fn select_state(&self) -> Rc<RefCell<crate::elements::select::SelectWindowState>> {
        Rc::clone(&self.select_state)
    }

    /// Marks the start of a modal dialog overlay during prepaint and returns a stable container
    /// [`FocusHandle`] for the dialog. Pair it with [`Self::end_modal_overlay`].
    ///
    /// The overlay's focus and accessibility nodes start new roots. After prepaint, the window
    /// keeps only the hitboxes, focus registrations, and accessibility nodes of the topmost
    /// modal overlay, so the rest of the window is inert wherever it sits in the tree.
    pub(crate) fn begin_modal_overlay(&mut self, modal_key: u64) -> FocusHandle {
        let fh = self
            .modal_focus_handles
            .entry(modal_key)
            .or_insert_with(|| FocusHandle::new().tab_stop(false))
            .clone();
        self.open_modal_scopes.push(OpenModalScope {
            key: modal_key,
            stacking: (self.deferred_layer.depth, self.next_deferred_seq),
            overlay_layer: None,
            deferred_start: self.next_deferred_seq,
            hitbox_start: self.hitboxes.len(),
            dispatch_start: self.dispatch_tree.nodes.len(),
            focus_start: self.focus_hierarchy.registered_count(),
            a11y_start: self.a11y_specs.len(),
            outer_focus_stack: std::mem::take(&mut self.focus_stack),
            outer_a11y_parents: std::mem::take(&mut self.a11y_parent_stack),
            outer_a11y_ordinals: std::mem::take(&mut self.a11y_sibling_ordinals),
        });
        fh
    }

    /// Marks the end of the modal overlay started by the matching [`Self::begin_modal_overlay`].
    pub(crate) fn end_modal_overlay(&mut self) {
        let Some(scope) = self.open_modal_scopes.pop() else {
            debug_assert!(false, "end_modal_overlay without begin_modal_overlay");
            return;
        };
        self.focus_stack = scope.outer_focus_stack;
        self.a11y_parent_stack = scope.outer_a11y_parents;
        self.a11y_sibling_ordinals = scope.outer_a11y_ordinals;
        self.frame_modals.push(ModalScope {
            key: scope.key,
            stacking: scope.stacking,
            overlay_layer: scope.overlay_layer,
            deferred: scope.deferred_start..self.next_deferred_seq,
            hitboxes: scope.hitbox_start..self.hitboxes.len(),
            dispatch: scope.dispatch_start..self.dispatch_tree.nodes.len(),
            focus: scope.focus_start..self.focus_hierarchy.registered_count(),
            a11y: scope.a11y_start..self.a11y_specs.len(),
        });
    }

    /// Returns the modal overlay key currently being prepainted, or `None` outside any modal.
    pub(crate) fn current_modal_scope_key(&self) -> Option<u64> {
        self.open_modal_scopes.last().map(|s| s.key)
    }

    /// Returns true when the current prepaint scope sits outside an active topmost modal overlay
    /// (either a modal already prepainted outside this scope this frame, or the previous frame's
    /// topmost modal was above this scope).
    pub(crate) fn is_outside_active_modal(&self) -> bool {
        match self.current_modal_scope_key() {
            None => !self.frame_modals.is_empty() || self.last_top_modal.is_some(),
            Some(scope_key) => self.last_top_modal.is_some_and(|top| {
                top != scope_key
                    && self
                        .modal_restore_focus
                        .iter()
                        .any(|(k, _)| *k == scope_key)
            }),
        }
    }

    /// Drops every hitbox, focus registration, and accessibility node outside the topmost modal
    /// overlay prepainted this frame, and returns that overlay.
    fn inert_outside_topmost_modal(&mut self) -> Option<ModalScope> {
        debug_assert!(self.open_modal_scopes.is_empty());
        self.open_modal_scopes.clear();
        let top = self.frame_modals.iter().max_by_key(|m| m.stacking)?.clone();
        retain_range(&mut self.hitboxes, top.hitboxes.clone());
        retain_range(&mut self.hitbox_layers, top.hitboxes.clone());
        self.focus_hierarchy.retain_registered(top.focus.clone());
        retain_range(&mut self.a11y_specs, top.a11y.clone());
        Some(top)
    }

    /// Closes the menus left open outside the topmost modal overlay. Their panels lost their
    /// focus registrations to the modal filter, so they would otherwise stay open, inert, behind
    /// the dialog. A dialog opened from such a menu returns focus to the menu's opener.
    fn close_menus_outside_modal(&mut self, cx: &mut App) {
        let closed = self
            .menu_state
            .borrow_mut()
            .close_unregistered(&self.focus_hierarchy);
        if closed.is_empty() {
            return;
        }
        self.dirty = true;
        for menu in &closed {
            for (_, opener) in &mut self.modal_restore_focus {
                if *opener == Some(menu.focus) {
                    *opener = menu.restore_focus;
                }
            }
        }
        let callbacks: Vec<_> = closed.into_iter().filter_map(|m| m.on_close).collect();
        if callbacks.is_empty() {
            return;
        }
        self.with_suspended_mouse_down_capture(|win| {
            for cb in callbacks {
                cb(win, cx);
            }
            cx.flush_effects();
        });
    }

    /// Ends every pointer gesture owned by an element outside the topmost modal overlay, whose
    /// dispatch nodes are `modal`: those elements just became inert, so they must not keep
    /// receiving motion, release, or drop events through a capture or drag begun before.
    /// Capture owners get their cancel callback.
    fn cancel_pointer_gestures_outside_modal(
        &mut self,
        modal: &std::ops::Range<usize>,
        mouse_down_capture: &mut Option<ActiveMouseDownCaptureContext>,
        cx: &mut App,
    ) {
        let in_modal = |win: &Self, key: u64| {
            win.dispatch_node_for_element_key(key)
                .is_some_and(|node| modal.contains(&node.0))
                || win.hitboxes.iter().any(|h| h.element_key == Some(key))
        };
        if self
            .captured_pointer
            .as_ref()
            .is_some_and(|cap| !modal.contains(&cap.dispatch_node.0))
        {
            self.cancel_pointer_capture(cx);
        }
        if let Some((key, _)) = self.scrollbar_drag
            && self.captured_pointer_element() != Some(key)
        {
            self.scrollbar_drag = None;
        }
        if mouse_down_capture
            .as_ref()
            .is_some_and(|ctx| !modal.contains(&ctx.dispatch_node.0))
        {
            *mouse_down_capture = None;
        }
        if self
            .pending_drag
            .as_ref()
            .is_some_and(|p| !p.element_key.is_some_and(|k| in_modal(self, k)))
        {
            self.pending_drag = None;
        }
        if self.active_drag.is_some() && !self.active_drag_origin.is_some_and(|k| in_modal(self, k))
        {
            self.active_drag = None;
            self.active_drag_origin = None;
            if let Some(button) = self.active_drag_button.take() {
                self.invalidate_button_clicks(button);
            }
            self.dirty = true;
        }
        let mut active = std::mem::take(&mut self.active_element_keys);
        active.retain(|&k| in_modal(self, k));
        self.active_element_keys = active;
    }

    /// Sends `on_hover(false)` to elements outside the topmost modal overlay that were hovered
    /// before this frame, since the modal now covers them.
    fn exit_hover_outside_modal(
        &mut self,
        modal: &std::ops::Range<usize>,
        prev_hovered: &FxHashSet<u64>,
        cx: &mut App,
    ) {
        let exits: Vec<_> = self
            .dispatch_tree
            .nodes
            .iter()
            .enumerate()
            .filter(|(i, node)| {
                !modal.contains(i)
                    && !node.hover.is_empty()
                    && node.element_key.is_some_and(|k| {
                        prev_hovered.contains(&k) && !self.hovered_element_keys.contains(&k)
                    })
            })
            .map(|(_, node)| node.hover.clone())
            .collect();
        if exits.is_empty() {
            return;
        }
        self.dirty = true;
        self.with_suspended_mouse_down_capture(|win| {
            for l in exits.into_iter().flatten() {
                l(false, win, cx);
            }
            cx.flush_effects();
        });
    }

    pub fn accessibility_element_id_for_key(&self, key: u64) -> Option<AccessibilityElementId> {
        self.a11y_sync.element_id_for_key(key)
    }

    /// Returns true while prepainting inside an inert subtree (e.g. background behind a modal).
    pub fn is_inert(&self) -> bool {
        self.inert_depth > 0
    }

    /// Executes `f` with inert-subtree suppression active when `inert` is true.
    pub fn with_inert<R>(&mut self, inert: bool, f: impl FnOnce(&mut Self) -> R) -> R {
        if inert {
            self.inert_depth = self.inert_depth.saturating_add(1);
        }
        let out = f(self);
        if inert {
            self.inert_depth = self.inert_depth.saturating_sub(1);
        }
        out
    }

    pub fn hitboxes(&self) -> &[Hitbox] {
        &self.hitboxes
    }

    pub fn hit_test(&self, pt: Point<Pixels>) -> HitTest {
        hit_test(&self.hitboxes, pt, false)
    }

    // ---- 3-Phase Frame Lifecycle ----

    /// Rebuilds the frame ONLY if this window is dirty, [`App::state_revision`] advanced since
    /// the last draw, or `root_view`'s identity differs from the previously prepared root.
    /// Returns `true` when rebuilt, or `false` when the previously prepared [`Scene`], hitboxes,
    /// dispatch tree, and accessibility specs were kept untouched.
    pub fn draw_if_needed<V: Render>(&mut self, root_view: &Entity<V>, cx: &mut App) -> bool {
        self.drain_decoded_images();
        if !self.needs_redraw_for(root_view, cx) {
            return false;
        }
        self.draw(root_view, cx);
        true
    }

    /// Runs the complete frame lifecycle (`render` -> `request_layout` -> `compute_layout` ->
    /// `prepaint` -> `paint`) on a root [`Entity<V>`] view, populating [`Self::scene`],
    /// [`Self::hitboxes`], the dispatch tree, focus hierarchy, and accessibility specs.
    pub fn draw<V: Render>(&mut self, root_view: &Entity<V>, cx: &mut App) {
        let root_key = (root_view.app_id(), root_view.entity_id());
        let root_el = root_view.clone().into_any_element();
        self.draw_element(root_el, cx);
        self.prepared_root = Some(root_key);
    }

    /// Runs the 3-phase frame lifecycle on any [`AnyElement`].
    pub fn draw_element(&mut self, mut root: AnyElement, cx: &mut App) {
        // Integrate any completed background image decodes and advance the frame counter used
        // to protect active-frame textures from LRU eviction.
        self.drain_decoded_images();
        self.lazy_image_frame = self.lazy_image_frame.wrapping_add(1);
        self.content_hash_memo.prune();
        self.text_paragraphs.begin_frame();
        self.previous_keyed_state.clear();
        std::mem::swap(&mut self.previous_keyed_state, &mut self.keyed_state);
        // Capture the app revision being rendered and consume local dirty BEFORE entering user
        // render/layout/prepaint/paint callbacks so any invalidation raised during the frame
        // remains pending for the next redraw.
        let mut prev_mouse_down_capture = self.active_mouse_down_capture.take();
        let render_revision = cx.state_revision();
        self.dirty = false;
        self.animation_frame_requested = false;
        self.deferred_paints.clear();
        self.prepared_root = None;

        // Snapshot the previously focused node's focus_change listeners before clearing the
        // dispatch tree so vanished-focus reconciliation can still deliver its `on_blur` callback.
        let prev_focused_listeners = self.focused_id.and_then(|fid| {
            self.dispatch_tree
                .node_for_focus(fid)
                .map(|node_id| (fid, self.dispatch_tree.node(node_id).focus_change.clone()))
        });

        self.layout_engine.clear();
        self.child_layout_scratch.clear();
        self.scene.clear();
        self.dispatch_tree.clear();
        self.hitboxes.clear();
        self.hitbox_layers.clear();
        self.next_hitbox_id = 1;
        self.deferred_layer = DeferredLayer::default();
        self.next_deferred_seq = 0;
        self.tracked_scroll_handles.clear();
        self.focus_hierarchy.clear();
        self.focus_stack.clear();
        self.element_id_stack.clear();
        self.element_id_hash_stack.clear();
        self.anon_element_ordinals.clear();
        self.text_style_stack.clear();
        self.text_style_stack.push(TextStyle::default());
        self.a11y_specs.clear();
        self.a11y_parent_stack.clear();
        self.a11y_sibling_ordinals.clear();
        self.inert_depth = 0;
        self.open_modal_scopes.clear();
        self.frame_modals.clear();
        self.menu_state.borrow_mut().begin_frame();
        self.tooltip_state.borrow_mut().begin_frame();

        // Phase 1: Request Layout
        let root_layout_id = root.request_layout(self, cx);

        // Phase 1b: Taffy Layout Computation
        self.layout_engine
            .compute_layout(root_layout_id, self.viewport_size);

        // Phase 2: Prepaint (hitboxes, focus tree, dispatch nodes, scroll offsets, clip masks, a11y)
        let root_bounds = Bounds::new(Point::ZERO, self.viewport_size);
        self.scene.push_content_mask(root_bounds.to_rect());
        root.prepaint_with_origin(Point::ZERO, self, cx);
        let top_modal = self.inert_outside_topmost_modal();
        self.sort_hitboxes_by_layer();
        self.reconcile_modal_focus(
            top_modal.as_ref().map(|m| m.key),
            prev_focused_listeners.as_ref(),
            cx,
        );
        if top_modal.is_some() {
            self.close_menus_outside_modal(cx);
        }
        let top_modal_key = top_modal.as_ref().map(|m| m.key);
        if self
            .menu_state
            .borrow_mut()
            .reconcile_modal_suppression(top_modal_key)
        {
            self.dirty = true;
        }
        self.last_top_modal = top_modal_key;

        // Reconcile keyboard focus against the rebuilt focus hierarchy so removed controls never
        // leave Window::focused_id pointing at a vanished FocusId or diverging from AccessKit.
        if let Some(fid) = self.focused_id
            && !self.focus_hierarchy.contains(fid)
        {
            let next = self.focus_hierarchy.next_tab_stop(None, false);
            let vanished_listeners = prev_focused_listeners
                .filter(|(prev_fid, _)| *prev_fid == fid)
                .map(|(_, listeners)| listeners);
            self.change_focus_with_fallback(next, vanished_listeners, cx);
        }

        // Complete any focus-reveal queued before the target element had been prepainted.
        if let Some(fid) = self.pending_focus_reveal.take()
            && self.focused_id == Some(fid)
        {
            self.reveal_focus_in_scroll_ancestors(fid);
        }

        // Reconcile tooltip state against this frame's live (non-inert) tooltips and focus.
        if self
            .tooltip_state
            .borrow_mut()
            .reconcile_frame(top_modal.as_ref().map(|m| &m.dispatch), self.focused_id)
        {
            self.dirty = true;
        }

        // Reconcile active press ownership, pointer capture, and pending drag against the rebuilt
        // frame:
        // - disappeared or replaced keyed elements immediately lose press ownership;
        // - captured_pointer rebinds its frame-local DispatchNodeId or cancels if its dispatch
        //   node vanished;
        // - pending_drag refreshes its callback from the rebuilt node or cancels if the
        //   originating node vanished or no longer registers `on_drag`.
        if !self.active_element_keys.is_empty() {
            let live_keys: FxHashSet<u64> = self
                .dispatch_tree
                .nodes
                .iter()
                .filter_map(|n| n.element_key)
                .chain(self.hitboxes.iter().filter_map(|h| h.element_key))
                .collect();
            self.active_element_keys.retain(|k| live_keys.contains(k));
        }
        if let Some(cap_key) = self.captured_pointer.as_ref().map(|cap| cap.element_key) {
            if let Some(node_id) = self.dispatch_node_for_element_key(cap_key) {
                if let Some(cap) = self.captured_pointer.as_mut() {
                    cap.dispatch_node = node_id;
                }
            } else {
                self.cancel_pointer_capture(cx);
            }
        }
        if let Some(ctx) = prev_mouse_down_capture.as_mut() {
            if let Some(node_id) = self.dispatch_node_for_element_key(ctx.element_key) {
                ctx.dispatch_node = node_id;
            } else {
                prev_mouse_down_capture = None;
            }
        }
        if let Some(pending) = &mut self.pending_drag {
            let refreshed = pending.element_key.and_then(|origin_key| {
                self.dispatch_tree
                    .nodes
                    .iter()
                    .find(|n| n.element_key == Some(origin_key))
                    .and_then(|n| n.drag_start.clone())
            });
            if let Some(drag_start) = refreshed {
                pending.drag_start = drag_start;
            } else {
                self.pending_drag = None;
            }
        }
        if let Some(modal) = &top_modal {
            self.cancel_pointer_gestures_outside_modal(
                &modal.dispatch,
                &mut prev_mouse_down_capture,
                cx,
            );
        }

        // Recompute hovered set for current pointer coordinates before painting interactive styles.
        let prev_hovered = top_modal
            .is_some()
            .then(|| self.hovered_element_keys.clone());
        self.refresh_hover_keys_silent();
        if let (Some(modal), Some(prev_hovered)) = (&top_modal, prev_hovered) {
            self.exit_hover_outside_modal(&modal.dispatch, &prev_hovered, cx);
        }

        // Phase 3: Paint into batched GPU Scene
        root.paint(self, cx);
        // Painting an overlay queues the overlays nested in it, one level deeper, so drain the
        // queue level by level until no overlay is left. An overlay the topmost modal leaves
        // inert, such as a background menu or tooltip, would paint above the modal, so it is
        // skipped; overlays below the modal still paint beneath its scrim.
        let above_modal = |layer: DeferredLayer| {
            top_modal.as_ref().is_some_and(|m| {
                m.overlay_layer.is_some_and(|overlay| layer > overlay)
                    && !m.deferred.contains(&layer.seq)
            })
        };
        loop {
            let mut deferred = std::mem::take(&mut self.deferred_paints);
            if deferred.is_empty() {
                break;
            }
            deferred.sort_by_key(|(layer, _)| *layer);
            for (layer, mut el) in deferred {
                if !above_modal(layer) {
                    el.paint(self, cx);
                }
            }
        }
        if self.debug_overlay {
            self.paint_debug_overlay(cx);
        }
        self.scene.pop_content_mask();
        self.scene.finish();
        // Images that dropped out of this frame may leave the cache over budget; trim it now,
        // keeping everything this frame draws.
        self.evict_lazy_images_if_needed();

        self.has_prepared_frame = true;
        self.last_drawn_revision = render_revision;
        self.active_mouse_down_capture = prev_mouse_down_capture;
    }

    /// Traps focus in the topmost modal dialog, and returns focus to the control a dialog opened
    /// from once that dialog closes.
    fn reconcile_modal_focus(
        &mut self,
        top_modal: Option<u64>,
        prev_focused_listeners: Option<&(FocusId, Vec<FocusChangeListener>)>,
        cx: &mut App,
    ) {
        let is_open =
            |frame_modals: &[ModalScope], key: u64| frame_modals.iter().any(|m| m.key == key);
        for modal in &self.frame_modals {
            if !self
                .modal_restore_focus
                .iter()
                .any(|(k, _)| *k == modal.key)
            {
                self.modal_restore_focus.push((modal.key, self.focused_id));
            }
        }
        // When several dialogs close at once, the most recently opened one whose opener is
        // still focusable wins.
        let restore = self
            .modal_restore_focus
            .iter()
            .rev()
            .filter(|(k, _)| !is_open(&self.frame_modals, *k))
            .find_map(|(_, opener)| opener.filter(|id| self.focus_hierarchy.contains(*id)));
        let frame_modals = &self.frame_modals;
        self.modal_restore_focus
            .retain(|(k, _)| is_open(frame_modals, *k));
        self.modal_focus_handles
            .retain(|k, _| is_open(frame_modals, *k));

        let target = match top_modal {
            Some(key) => {
                let focused_in_modal = self
                    .focused_id
                    .is_some_and(|fid| self.focus_hierarchy.contains(fid));
                if focused_in_modal {
                    return;
                }
                restore
                    .or_else(|| self.focus_hierarchy.next_tab_stop(None, false))
                    .or_else(|| self.modal_focus_handles.get(&key).map(|h| h.id))
            }
            None if restore.is_some() => restore,
            None => return,
        };
        let vanished_listeners = self.focused_id.and_then(|fid| {
            prev_focused_listeners
                .filter(|(prev_fid, _)| *prev_fid == fid)
                .map(|(_, listeners)| listeners.clone())
        });
        self.change_focus_with_fallback(target, vanished_listeners, cx);
    }

    /// Reorders hitboxes registered inline by deferred overlays into stacking order, so hit
    /// testing sees an overlay above main-tree content prepainted after it.
    fn sort_hitboxes_by_layer(&mut self) {
        debug_assert_eq!(self.hitboxes.len(), self.hitbox_layers.len());
        if self.hitbox_layers.is_sorted() {
            return;
        }
        let mut entries: Vec<(DeferredLayer, Hitbox)> = self
            .hitbox_layers
            .drain(..)
            .zip(self.hitboxes.drain(..))
            .collect();
        entries.sort_by_key(|(layer, _)| *layer);
        for (layer, hitbox) in entries {
            self.hitbox_layers.push(layer);
            self.hitboxes.push(hitbox);
        }
    }

    fn refresh_hover_keys_silent(&mut self) {
        self.refresh_hover_keys(None);
    }

    fn refresh_hover_keys(&mut self, mut entries: Option<&mut Vec<HitTestEntry>>) {
        if let Some(entries) = entries.as_mut() {
            entries.clear();
        }
        self.resolved_cursor = CursorShape::Arrow;
        let mut cursor_found = false;
        self.hovered_element_keys.clear();
        for hitbox in self.hitboxes.iter().rev() {
            if !hitbox.contains(self.mouse_position) {
                continue;
            }
            if let Some(entries) = entries.as_mut() {
                entries.push(hitbox.into());
            }
            if !cursor_found && let Some(cursor) = hitbox.cursor_style {
                self.resolved_cursor = cursor;
                cursor_found = true;
            }
            if let Some(key) = hitbox.element_key {
                self.hovered_element_keys.insert(key);
            }
            if hitbox.behavior != HitboxBehavior::Normal {
                break;
            }
        }
    }

    fn collect_hit_entries(
        &self,
        point: Point<Pixels>,
        for_scroll: bool,
        out: &mut Vec<HitTestEntry>,
    ) {
        out.clear();
        for hitbox in self.hitboxes.iter().rev() {
            if !hitbox.contains(point) {
                continue;
            }
            out.push(hitbox.into());
            if hitbox.behavior == HitboxBehavior::BlockMouse
                || hitbox.behavior == HitboxBehavior::BlockMouseExceptScroll && !for_scroll
            {
                break;
            }
        }
    }

    /// Incrementally synchronizes this frame's hierarchical semantic accessibility specs into
    /// `platform`'s AccessKit tree, preserving stable element IDs across redraws.
    pub fn sync_accessibility(&mut self, platform: &mut PlatformApp) -> Result<()> {
        let bounds = Bounds::new(Point::ZERO, self.viewport_size);
        self.a11y_sync.sync(
            platform,
            self.window_id,
            bounds,
            self.focused_id,
            &self.a11y_specs,
        )
    }

    /// Renders this window's prepared [`Scene`] via any [`WindowRenderer`] and swaps buffers.
    pub fn render_to_renderer(
        &self,
        renderer: &mut impl WindowRenderer,
        platform: &mut PlatformApp,
        clear_rgba: [f32; 4],
    ) -> Result<()> {
        self.upload_pending_images(renderer)?;
        let _ = renderer.render_window_scene(platform, self.window_id, &self.scene, clear_rgba)?;
        Ok(())
    }

    /// Renders this window's prepared [`Scene`] via any [`WindowRenderer`], reads back top-down
    /// RGBA8 pixels, and swaps.
    pub fn render_and_readback(
        &self,
        renderer: &mut impl WindowRenderer,
        platform: &mut PlatformApp,
        clear_rgba: [f32; 4],
    ) -> Result<Vec<u8>> {
        self.upload_pending_images(renderer)?;
        renderer.render_window_scene_and_readback(platform, self.window_id, &self.scene, clear_rgba)
    }

    // ---- Shared ordered hit-stack Capture -> Bubble dispatch helpers ----

    /// Runs Capture (root -> target) then Bubble (target -> root) along eligible hit-stack
    /// targets in front-to-back order.
    ///
    /// Separates observation from consumption:
    /// - Shared ancestors are invoked at most once per phase across all eligible hit paths.
    /// - Listeners that merely observe (without calling `stop_propagation()` or triggering
    ///   `mark_event_consumed()`, such as an actual scroll offset change) do NOT stop the walk.
    /// - Physical occlusion (`BlockMouse`, or `BlockMouseExceptScroll` for non-scroll events)
    ///   remains its own routing decision.
    fn invoke_dispatch_node<F>(
        &mut self,
        node_id: DispatchNodeId,
        phase: DispatchPhase,
        app: &mut App,
        invoke_node: &mut F,
    ) where
        F: FnMut(DispatchNodeId, DispatchPhase, &mut Window, &mut App),
    {
        let node = self.dispatch_tree.node(node_id);
        let (bounds, element_key) = (node.bounds, node.element_key);
        let prev_bounds = self.current_dispatch_bounds.replace(bounds);
        let prev_key = std::mem::replace(&mut self.current_dispatch_element_key, element_key);
        invoke_node(node_id, phase, self, app);
        self.current_dispatch_bounds = prev_bounds;
        self.current_dispatch_element_key = prev_key;
        self.flush_pending_capture_cancels(app);
    }

    fn dispatch_to_node_path<F>(
        &mut self,
        target: DispatchNodeId,
        app: &mut App,
        mut invoke_node: F,
    ) -> bool
    where
        F: FnMut(DispatchNodeId, DispatchPhase, &mut Window, &mut App),
    {
        self.propagation_stopped = false;
        self.event_consumed = false;
        let path = self.dispatch_tree.path_to(target);

        for &node_id in &path {
            self.invoke_dispatch_node(node_id, DispatchPhase::Capture, app, &mut invoke_node);
            if self.propagation_stopped {
                app.flush_effects();
                return true;
            }
        }
        for &node_id in path.iter().rev() {
            self.invoke_dispatch_node(node_id, DispatchPhase::Bubble, app, &mut invoke_node);
            if self.propagation_stopped {
                app.flush_effects();
                return true;
            }
        }
        app.flush_effects();
        self.propagation_stopped || self.event_consumed
    }

    fn dispatch_over_hit_stack<F>(
        &mut self,
        hits: HitStack<'_>,
        for_scroll: bool,
        fallback_root: bool,
        app: &mut App,
        mut invoke_node: F,
    ) -> bool
    where
        F: FnMut(DispatchNodeId, DispatchPhase, &mut Window, &mut App),
    {
        self.propagation_stopped = false;
        self.event_consumed = false;

        let mut scratch = std::mem::take(&mut self.hit_stack_scratch);
        // Every marked target or ancestor is in the previous path. Clear only those slots,
        // before resizing in case a redraw changed the number of dispatch nodes.
        for &id in &scratch.path {
            scratch.visits[id.0] = DispatchVisit::default();
        }
        scratch.path.clear();
        scratch.ends.clear();
        scratch
            .visits
            .resize(self.dispatch_tree.nodes.len(), DispatchVisit::default());

        // Flat root-to-target paths, with direct indexing by frame-local DispatchNodeId.
        let mut collect = |entry: HitTestEntry| {
            if let Some(target) = entry.dispatch_node
                && !scratch.visits[target.0].target
            {
                scratch.visits[target.0].target = true;
                let start = scratch.path.len();
                let index = scratch.ends.len();
                let mut current = Some(target);
                while let Some(id) = current {
                    scratch.path.push(id);
                    scratch.visits[id.0].last_path = Some(index);
                    current = self.dispatch_tree.nodes[id.0].parent;
                }
                scratch.path[start..].reverse();
                scratch.ends.push(scratch.path.len());
            }
            match entry.behavior {
                HitboxBehavior::BlockMouse => false,
                HitboxBehavior::BlockMouseExceptScroll if !for_scroll => false,
                _ => true,
            }
        };
        match hits {
            HitStack::Point(point) => {
                for hitbox in self.hitboxes.iter().rev() {
                    if hitbox.contains(point) && !collect(hitbox.into()) {
                        break;
                    }
                }
            }
            HitStack::Entries(entries) => {
                for &entry in entries {
                    if !collect(entry) {
                        break;
                    }
                }
            }
        }

        let handled = (|| {
            let mut start = 0;
            for (index, &end) in scratch.ends.iter().enumerate() {
                let path = &scratch.path[start..end];
                start = end;
                for &id in path {
                    if !scratch.visits[id.0].capture {
                        scratch.visits[id.0].capture = true;
                        self.invoke_dispatch_node(
                            id,
                            DispatchPhase::Capture,
                            app,
                            &mut invoke_node,
                        );
                        if self.propagation_stopped {
                            app.flush_effects();
                            return true;
                        }
                    }
                }
                for &id in path.iter().rev() {
                    let visit = &mut scratch.visits[id.0];
                    if (visit.last_path == Some(index) || self.event_consumed) && !visit.bubble {
                        visit.bubble = true;
                        self.invoke_dispatch_node(id, DispatchPhase::Bubble, app, &mut invoke_node);
                        if self.propagation_stopped {
                            app.flush_effects();
                            return true;
                        }
                    }
                }
                if self.event_consumed {
                    break;
                }
            }

            if !self.propagation_stopped
                && !self.event_consumed
                && fallback_root
                && scratch.ends.is_empty()
                && !self.dispatch_tree.nodes.is_empty()
            {
                let root = DispatchNodeId(0);
                self.invoke_dispatch_node(root, DispatchPhase::Capture, app, &mut invoke_node);
                if !self.propagation_stopped {
                    self.invoke_dispatch_node(root, DispatchPhase::Bubble, app, &mut invoke_node);
                }
            }
            app.flush_effects();
            self.propagation_stopped || self.event_consumed
        })();
        self.hit_stack_scratch = scratch;
        handled
    }

    // ---- Event & Action Dispatch (Capture -> Bubble) ----

    /// Dispatches a typed [`Action`] along the currently focused element's ancestor chain
    /// (Capture: root -> focused; Bubble: focused -> root). Returns `true` if any listener handled it.
    pub fn dispatch_action(&mut self, action: Box<dyn Action>, app: &mut App) -> bool {
        self.with_suspended_mouse_down_capture(|win| win.dispatch_action_inner(action, app))
    }

    fn dispatch_action_inner(&mut self, action: Box<dyn Action>, app: &mut App) -> bool {
        let target_node = self
            .focused_id
            .and_then(|fid| self.dispatch_tree.node_for_focus(fid))
            .or_else(|| (!self.dispatch_tree.nodes.is_empty()).then_some(DispatchNodeId(0)));
        let Some(target) = target_node else {
            return false;
        };
        let path = self.dispatch_tree.path_to(target);
        let action_type = action.action_type_id();
        self.propagation_stopped = false;
        let mut handled = false;

        // Capture phase: root -> target
        for &node_id in &path {
            let listeners: Vec<_> = self
                .dispatch_tree
                .node(node_id)
                .actions
                .iter()
                .filter(|e| e.action_type == action_type)
                .map(|e| Rc::clone(&e.handler))
                .collect();
            for handler in listeners {
                handled = true;
                handler(action.as_ref(), DispatchPhase::Capture, self, app);
                if self.propagation_stopped {
                    app.flush_effects();
                    return true;
                }
            }
        }

        // Bubble phase: target -> root
        for &node_id in path.iter().rev() {
            let listeners: Vec<_> = self
                .dispatch_tree
                .node(node_id)
                .actions
                .iter()
                .filter(|e| e.action_type == action_type)
                .map(|e| Rc::clone(&e.handler))
                .collect();
            for handler in listeners {
                handled = true;
                handler(action.as_ref(), DispatchPhase::Bubble, self, app);
                if self.propagation_stopped {
                    break;
                }
            }
            if self.propagation_stopped {
                break;
            }
        }

        app.flush_effects();
        handled
    }

    /// Convenience wrapper accepting a legacy [`gedk_platform::Event`].
    ///
    /// Legacy `Event` pointer coordinates remain in native physical pixels and legacy
    /// horizontal wheel deltas keep `+delta_x` for `WHEEL_RIGHT` / `-delta_x` for `WHEEL_LEFT`
    /// for backward compatibility with `PlatformApp::poll_events()`; this adapter normalizes
    /// pointer positions by `scale_factor` and aligns horizontal scroll delta with the
    /// content-translation convention before dispatch.
    pub fn handle_event(&mut self, event: &Event, app: &mut App) {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let mut rich = PlatformEvent::from(event.clone());
        match &mut rich {
            PlatformEvent::PointerMoved { x, y, .. }
            | PlatformEvent::PointerButton { x, y, .. }
                if scale != 1.0 =>
            {
                *x /= scale;
                *y /= scale;
            }
            PlatformEvent::PointerScroll { delta_x, x, y, .. } => {
                if scale != 1.0 {
                    *x /= scale;
                    *y /= scale;
                }
                if *delta_x != 0.0 {
                    *delta_x = -*delta_x;
                }
            }
            _ => {}
        }
        self.handle_platform_event(&rich, app);
    }

    fn clear_pointer_gesture_state(&mut self, app: &mut App) {
        let had_state = self.pressed_button.is_some()
            || !self.active_element_keys.is_empty()
            || self.captured_pointer.is_some()
            || self.pending_drag.is_some()
            || self.active_drag.is_some()
            || self.active_drag_button.is_some();
        self.pressed_button = None;
        self.primary_touch = None;
        self.active_element_keys.clear();
        self.click_states.clear();
        self.pending_drag = None;
        self.active_drag = None;
        self.active_drag_button = None;
        self.cancel_pointer_capture(app);
        if had_state {
            self.dirty = true;
        }
    }

    /// Processes a single [`gedk_platform::PlatformEvent`] targeted at this window, updating
    /// hover/active/drag/focus/IME state and dispatching ordered hit-stack capture/bubble mouse,
    /// scroll, key, keybinding/action, drop-files, and AccessKit action events.
    pub fn handle_platform_event(&mut self, event: &PlatformEvent, app: &mut App) {
        self.with_suspended_mouse_down_capture(|win| win.handle_platform_event_inner(event, app));
    }

    fn handle_platform_event_inner(&mut self, event: &PlatformEvent, app: &mut App) {
        match event {
            PlatformEvent::WindowFocusChanged {
                window_id,
                focused: false,
            } if *window_id == self.window_id => {
                self.clear_pointer_gesture_state(app);
                self.pending_keystrokes.clear();
            }
            PlatformEvent::WindowDestroyed { window_id } if *window_id == self.window_id => {
                self.clear_pointer_gesture_state(app);
                self.pending_keystrokes.clear();
                if !self.hovered_element_keys.is_empty() {
                    self.hovered_element_keys.clear();
                    self.dirty = true;
                }
            }
            PlatformEvent::WindowResized {
                window_id,
                logical_size,
                scale_factor,
                ..
            }
            | PlatformEvent::WindowScaleChanged {
                window_id,
                logical_size,
                scale_factor,
                ..
            } if *window_id == self.window_id => {
                self.set_viewport_size(
                    Size::new(px(logical_size.0 as f32), px(logical_size.1 as f32)),
                    *scale_factor,
                );
            }
            PlatformEvent::InsetsChanged {
                window_id,
                safe_area_insets,
                keyboard_insets,
            } if *window_id == self.window_id => {
                self.set_insets(*safe_area_insets, *keyboard_insets);
            }
            PlatformEvent::PointerExited { window_id } if *window_id == self.window_id => {
                self.mouse_position = Point::new(px(-1.0), px(-1.0));
                self.update_hover_and_notify(app);
            }
            PlatformEvent::PointerMoved {
                window_id,
                x,
                y,
                delta_x,
                delta_y,
                modifiers,
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let delta = Point::new(px(*delta_x), px(*delta_y));
                self.mouse_position = pos;
                if let Some(drag) = self.active_drag.as_mut() {
                    drag.current_position = pos;
                } else if self
                    .pending_drag
                    .as_ref()
                    .is_some_and(|pending| pending.start_position.distance(pos) >= 4.0)
                    && let Some(pending) = self.pending_drag.take()
                {
                    let (payload_type, payload) =
                        (pending.drag_start)(pending.start_position, self, app);
                    self.active_drag = Some(ActiveDrag {
                        payload_type,
                        payload,
                        start_position: pending.start_position,
                        current_position: pos,
                        moved: true,
                    });
                    self.active_drag_button = Some(pending.button);
                    self.active_drag_origin = pending.element_key;
                    self.invalidate_button_clicks(pending.button);
                    self.dirty = true;
                    app.flush_effects();
                }
                for state in &mut self.click_states {
                    if let Some(provisional) = state.provisional.as_mut()
                        && !provisional.moved
                        && provisional.start_position.distance(pos) >= 4.0
                    {
                        provisional.moved = true;
                        state.last_committed = None;
                    }
                }
                let mut captured_moved_button = None;
                if let Some(cap) = self.captured_pointer.as_mut()
                    && !cap.moved
                    && cap.start_position.distance(pos) >= 4.0
                {
                    cap.moved = true;
                    captured_moved_button = Some(cap.button);
                }
                if let Some(cap_btn) = captured_moved_button {
                    self.invalidate_button_committed_click(cap_btn);
                }
                let reuse_hover = self.update_hover_and_notify(app);

                if let Some((target_node, cap_button)) = self
                    .captured_pointer
                    .as_ref()
                    .map(|cap| (cap.dispatch_node, cap.button))
                {
                    let ev = MouseMoveEvent {
                        position: pos,
                        delta,
                        pressed_button: Some(cap_button),
                        modifiers: *modifiers,
                    };
                    self.dispatch_to_node_path(target_node, app, |node_id, phase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).mouse_move.clone();
                        for l in ls {
                            l(&ev, phase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    });
                } else {
                    let ev = MouseMoveEvent {
                        position: pos,
                        delta,
                        pressed_button: self.pressed_button,
                        modifiers: *modifiers,
                    };
                    let entries = std::mem::take(&mut self.hover_hit_entries);
                    let hits = if reuse_hover {
                        HitStack::Entries(&entries)
                    } else {
                        HitStack::Point(pos)
                    };
                    self.dispatch_over_hit_stack(
                        hits,
                        false,
                        false,
                        app,
                        |node_id, phase, win, app| {
                            let ls = win.dispatch_tree.node(node_id).mouse_move.clone();
                            for l in ls {
                                l(&ev, phase, win, app);
                                if win.propagation_stopped {
                                    break;
                                }
                            }
                        },
                    );
                    self.hover_hit_entries = entries;
                }
            }
            PlatformEvent::PointerButton {
                window_id,
                button,
                pressed,
                x,
                y,
                modifiers,
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                self.mouse_position = pos;
                let btn = MouseButton::from_platform(*button);
                let mut entries = std::mem::take(&mut self.button_hit_entries);
                self.collect_hit_entries(pos, false, &mut entries);

                if *pressed {
                    if self
                        .captured_pointer
                        .as_ref()
                        .is_some_and(|cap| cap.button == btn)
                    {
                        self.cancel_pointer_capture(app);
                    }
                    // A new press starts a new gesture; scrollbar listeners re-arm their drag.
                    self.scrollbar_drag = None;

                    // Keep active/drag/click gesture ownership bound to MouseButton::Left so
                    // pressing secondary buttons cannot clobber an in-flight left gesture.
                    if btn == MouseButton::Left {
                        self.pressed_button = Some(MouseButton::Left);
                        self.active_element_keys.clear();
                        for entry in &entries {
                            if let Some(key) = entry.element_key {
                                self.active_element_keys.insert(key);
                            }
                        }
                        self.dirty = true;

                        // Focus the topmost focusable hit entry (walking hit stack front-to-back).
                        'focus_search: for entry in &entries {
                            if let Some(target) = entry.dispatch_node {
                                let path = self.dispatch_tree.path_to(target);
                                if let Some(fid) = path.iter().rev().find_map(|id| {
                                    let node = self.dispatch_tree.node(*id);
                                    node.pointer_focus_id.or(node.focus_id)
                                }) {
                                    self.change_focus(Some(fid), app);
                                    break 'focus_search;
                                }
                            }
                            if entry.behavior != HitboxBehavior::Normal {
                                break;
                            }
                        }

                        // Record potential drag session without invoking drag_start until pointer
                        // movement crosses the drag threshold.
                        self.pending_drag = None;
                        self.active_drag = None;
                        self.active_drag_button = None;
                        'drag_search: for entry in &entries {
                            if let Some(target) = entry.dispatch_node {
                                let path = self.dispatch_tree.path_to(target);
                                if let Some((origin_key, drag_fn)) =
                                    path.iter().rev().find_map(|id| {
                                        let node = self.dispatch_tree.node(*id);
                                        node.drag_start.clone().map(|f| (node.element_key, f))
                                    })
                                {
                                    self.pending_drag = Some(PendingDrag {
                                        button: MouseButton::Left,
                                        element_key: origin_key,
                                        start_position: pos,
                                        drag_start: drag_fn,
                                    });
                                    break 'drag_search;
                                }
                            }
                            if entry.behavior != HitboxBehavior::Normal {
                                break;
                            }
                        }
                    } else if self.pressed_button != Some(MouseButton::Left) {
                        self.pressed_button = Some(btn);
                    }

                    let now = Instant::now();
                    let target_key = entries.first().and_then(|e| e.element_key);
                    let click_state = self.button_click_state_mut(btn);
                    let click_count = match &click_state.last_committed {
                        Some(prev)
                            if target_key.is_some()
                                && prev.target_key == target_key
                                && now.duration_since(prev.time) <= MULTI_CLICK_MAX_INTERVAL
                                && prev.position.distance(pos) <= MULTI_CLICK_MAX_DISTANCE =>
                        {
                            prev.count.saturating_add(1)
                        }
                        _ => 1,
                    };
                    if click_count == 1 {
                        click_state.last_committed = None;
                    }
                    click_state.provisional = Some(ProvisionalClick {
                        target_key,
                        start_position: pos,
                        count: click_count,
                        moved: false,
                    });

                    let ev = MouseDownEvent {
                        button: btn,
                        position: pos,
                        modifiers: *modifiers,
                        click_count,
                    };
                    self.dispatch_over_hit_stack(
                        HitStack::Entries(&entries),
                        false,
                        false,
                        app,
                        |node_id, phase, win, app| {
                            let node = win.dispatch_tree.node(node_id);
                            let ls = node.mouse_down.clone();
                            let capture_ctx =
                                node.element_key
                                    .map(|element_key| ActiveMouseDownCaptureContext {
                                        element_key,
                                        dispatch_node: node_id,
                                        button: btn,
                                    });
                            for l in ls {
                                let prev_capture = std::mem::replace(
                                    &mut win.active_mouse_down_capture,
                                    capture_ctx,
                                );
                                l(&ev, phase, win, app);
                                win.active_mouse_down_capture = prev_capture;
                                if win.propagation_stopped {
                                    break;
                                }
                            }
                        },
                    );
                } else {
                    let is_left = btn == MouseButton::Left;
                    let was_active = if is_left {
                        self.dirty = true;
                        std::mem::take(&mut self.active_element_keys)
                    } else {
                        FxHashSet::default()
                    };
                    if self.pressed_button == Some(btn) {
                        self.pressed_button = None;
                        self.primary_touch = None;
                        self.dirty = true;
                    }
                    if self.pending_drag.as_ref().is_some_and(|p| p.button == btn) {
                        self.pending_drag = None;
                    }

                    // Complete active drag-and-drop only when the drag-owning button is released,
                    // suppressing click dispatch for that gesture if drag activated.
                    let completed_drag = if self.active_drag_button == Some(btn) {
                        self.active_drag_button = None;
                        self.dirty = true;
                        self.active_drag.take()
                    } else {
                        None
                    };
                    let drag_activated = completed_drag.as_ref().is_some_and(|drag| drag.moved);
                    if let Some(drag) = completed_drag
                        && drag.moved
                    {
                        let payload_type = drag.payload_type;
                        let payload = drag.payload;
                        self.dispatch_over_hit_stack(
                            HitStack::Entries(&entries),
                            false,
                            false,
                            app,
                            |node_id, phase, win, app| {
                                let ls: Vec<_> = win
                                    .dispatch_tree
                                    .node(node_id)
                                    .drop
                                    .iter()
                                    .filter(|e| e.payload_type == payload_type)
                                    .map(|e| Rc::clone(&e.handler))
                                    .collect();
                                for l in ls {
                                    l(payload.as_ref(), phase, win, app);
                                    if win.propagation_stopped {
                                        break;
                                    }
                                }
                            },
                        );
                    }

                    let mut captured_drag_moved = false;
                    let captured_release_target = if self
                        .captured_pointer
                        .as_ref()
                        .is_some_and(|cap| cap.button == btn)
                    {
                        let cap = self.captured_pointer.take().unwrap();
                        captured_drag_moved = cap.moved || cap.start_position.distance(pos) >= 4.0;
                        Some(cap.dispatch_node)
                    } else {
                        None
                    };

                    let release_target_key = entries.first().and_then(|e| e.element_key);
                    let click_state = self.button_click_state_mut(btn);
                    let provisional = click_state.provisional.take();
                    let valid_click_completion = provisional.is_some_and(|p| {
                        p.target_key.is_some()
                            && p.target_key == release_target_key
                            && !p.moved
                            && p.start_position.distance(pos) < 4.0
                            && !drag_activated
                            && !captured_drag_moved
                            && (!is_left
                                || release_target_key.is_some_and(|k| was_active.contains(&k)))
                    });
                    let release_click_count = if valid_click_completion {
                        let count = provisional.map_or(1, |p| p.count.max(1));
                        click_state.last_committed = Some(ClickSequence {
                            time: Instant::now(),
                            target_key: release_target_key,
                            position: pos,
                            count,
                        });
                        count
                    } else {
                        click_state.last_committed = None;
                        1
                    };

                    let up_ev = MouseUpEvent {
                        button: btn,
                        position: pos,
                        modifiers: *modifiers,
                    };
                    if let Some(target_node) = captured_release_target {
                        self.dispatch_to_node_path(target_node, app, |node_id, phase, win, app| {
                            let ls = win.dispatch_tree.node(node_id).mouse_up.clone();
                            for l in ls {
                                l(&up_ev, phase, win, app);
                                if win.propagation_stopped {
                                    break;
                                }
                            }
                        });
                    } else {
                        self.dispatch_over_hit_stack(
                            HitStack::Entries(&entries),
                            false,
                            false,
                            app,
                            |node_id, phase, win, app| {
                                let ls = win.dispatch_tree.node(node_id).mouse_up.clone();
                                for l in ls {
                                    l(&up_ev, phase, win, app);
                                    if win.propagation_stopped {
                                        break;
                                    }
                                }
                            },
                        );
                    }

                    if is_left && !drag_activated && !captured_drag_moved {
                        let click_ev = ClickEvent {
                            position: pos,
                            modifiers: *modifiers,
                            click_count: release_click_count,
                        };
                        self.dispatch_over_hit_stack(
                            HitStack::Entries(&entries),
                            false,
                            false,
                            app,
                            |node_id, phase, win, app| {
                                let node = win.dispatch_tree.node(node_id);
                                let eligible = node
                                    .element_key
                                    .is_some_and(|key| was_active.contains(&key));
                                if !eligible || node.click.is_empty() {
                                    return;
                                }
                                let ls = node.click.clone();
                                for l in ls {
                                    l(&click_ev, phase, win, app);
                                    if win.propagation_stopped {
                                        break;
                                    }
                                }
                            },
                        );
                    }
                }
                self.button_hit_entries = entries;
            }
            PlatformEvent::PointerScroll {
                window_id,
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let ev = ScrollWheelEvent {
                    position: pos,
                    delta: ScrollDelta::Lines(Point::new(*delta_x, *delta_y)),
                    modifiers: *modifiers,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    true,
                    false,
                    app,
                    |node_id, phase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).scroll.clone();
                        for l in ls {
                            l(&ev, phase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
            }
            PlatformEvent::PointerScrollPrecise {
                window_id,
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let ev = ScrollWheelEvent {
                    position: pos,
                    delta: ScrollDelta::Pixels(Point::new(px(*delta_x), px(*delta_y))),
                    modifiers: *modifiers,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    true,
                    false,
                    app,
                    |node_id, phase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).scroll.clone();
                        for l in ls {
                            l(&ev, phase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
            }
            PlatformEvent::Key {
                window_id,
                keycode,
                unicode,
                location,
                pressed,
                echo,
                modifiers,
                ..
            } if *window_id == self.window_id => {
                let key_char = unicode.map(|c| c.to_string());
                let keystroke = Keystroke::from_keycode(*keycode, *modifiers, key_char);
                if *pressed {
                    self.handle_key_down(keystroke, *location, *echo, app);
                } else {
                    self.handle_key_up(keystroke, *location, app);
                }
            }
            PlatformEvent::TextInput { window_id, text } if *window_id == self.window_id => {
                if !text.is_empty()
                    && let Some(focused_id) = self.focused_id
                    && let Some(target_node) = self.dispatch_tree.node_for_focus(focused_id)
                {
                    let ev = TextInputEvent {
                        text: text.clone(),
                        from_ime: false,
                    };
                    self.dispatch_to_node_path(target_node, app, |node_id, phase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).text_input.clone();
                        for l in ls {
                            l(&ev, phase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    });
                }
            }
            PlatformEvent::ImePreedit {
                window_id,
                text,
                cursor_start,
                cursor_end,
            } if *window_id == self.window_id => {
                self.ime.preedit_text = text.clone();
                self.ime.preedit_cursor = (*cursor_start, *cursor_end);
                self.dirty = true;
                if let Some(focused_id) = self.focused_id
                    && let Some(target_node) = self.dispatch_tree.node_for_focus(focused_id)
                {
                    let ev = ImePreeditEvent {
                        text: text.clone(),
                        cursor_start: *cursor_start,
                        cursor_end: *cursor_end,
                    };
                    self.dispatch_to_node_path(target_node, app, |node_id, phase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).ime_preedit.clone();
                        for l in ls {
                            l(&ev, phase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    });
                }
            }
            PlatformEvent::ImeCommit { window_id, text } if *window_id == self.window_id => {
                self.ime.preedit_text.clear();
                self.ime.preedit_cursor = (0, 0);
                self.ime.last_commit = Some(text.clone());
                self.dirty = true;
                if let Some(focused_id) = self.focused_id
                    && let Some(target_node) = self.dispatch_tree.node_for_focus(focused_id)
                {
                    let ev = TextInputEvent {
                        text: text.clone(),
                        from_ime: true,
                    };
                    self.dispatch_to_node_path(target_node, app, |node_id, phase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).text_input.clone();
                        for l in ls {
                            l(&ev, phase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    });
                }
            }
            PlatformEvent::Touch {
                window_id,
                touch_id,
                pressed,
                canceled,
                double_tap,
                x,
                y,
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let phase = if *canceled {
                    TouchPhase::Canceled
                } else if *pressed {
                    TouchPhase::Began
                } else {
                    TouchPhase::Ended
                };
                let ev = TouchEvent {
                    id: *touch_id,
                    phase,
                    position: pos,
                    delta: Point::ZERO,
                    double_tap: *double_tap,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    false,
                    false,
                    app,
                    |node_id, dphase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).touch.clone();
                        for l in ls {
                            l(&ev, dphase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
            }
            PlatformEvent::TouchDrag {
                window_id,
                touch_id,
                x,
                y,
                delta_x,
                delta_y,
                ..
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let ev = TouchEvent {
                    id: *touch_id,
                    phase: TouchPhase::Moved,
                    position: pos,
                    delta: Point::new(px(*delta_x), px(*delta_y)),
                    double_tap: false,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    false,
                    false,
                    app,
                    |node_id, dphase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).touch.clone();
                        for l in ls {
                            l(&ev, dphase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
            }
            PlatformEvent::TouchStart {
                window_id,
                touch_id,
                x,
                y,
                double_tap,
                ..
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let ev = TouchEvent {
                    id: *touch_id,
                    phase: TouchPhase::Began,
                    position: pos,
                    delta: Point::ZERO,
                    double_tap: *double_tap,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    false,
                    false,
                    app,
                    |node_id, dphase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).touch.clone();
                        for l in ls {
                            l(&ev, dphase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
                if !self.propagation_stopped && self.primary_touch.is_none() {
                    self.primary_touch = Some(PrimaryTouchState {
                        id: *touch_id,
                        start: pos,
                        scrolling: false,
                    });
                }
            }
            PlatformEvent::TouchMove {
                window_id,
                touch_id,
                x,
                y,
                delta_x,
                delta_y,
                ..
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let ev = TouchEvent {
                    id: *touch_id,
                    phase: TouchPhase::Moved,
                    position: pos,
                    delta: Point::new(px(*delta_x), px(*delta_y)),
                    double_tap: false,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    false,
                    false,
                    app,
                    |node_id, dphase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).touch.clone();
                        for l in ls {
                            l(&ev, dphase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
                if !self.propagation_stopped
                    && let Some(pt) = self.primary_touch.as_mut()
                    && pt.id == *touch_id
                {
                    const TOUCH_SLOP_SQ: f32 = 8.0 * 8.0;
                    let total_dx = pos.x.0 - pt.start.x.0;
                    let total_dy = pos.y.0 - pt.start.y.0;
                    let scroll_delta = if pt.scrolling {
                        Some((*delta_x, *delta_y))
                    } else if total_dx * total_dx + total_dy * total_dy >= TOUCH_SLOP_SQ {
                        pt.scrolling = true;
                        Some((total_dx, total_dy))
                    } else {
                        None
                    };
                    if let Some((sdx, sdy)) = scroll_delta
                        && (sdx.abs() > 0.0 || sdy.abs() > 0.0)
                    {
                        self.handle_platform_event(
                            &PlatformEvent::PointerScrollPrecise {
                                window_id: *window_id,
                                delta_x: sdx,
                                delta_y: sdy,
                                x: *x,
                                y: *y,
                                modifiers: Modifiers::empty(),
                            },
                            app,
                        );
                    }
                }
            }
            PlatformEvent::TouchEnd {
                window_id,
                touch_id,
                x,
                y,
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let ev = TouchEvent {
                    id: *touch_id,
                    phase: TouchPhase::Ended,
                    position: pos,
                    delta: Point::ZERO,
                    double_tap: false,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    false,
                    false,
                    app,
                    |node_id, dphase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).touch.clone();
                        for l in ls {
                            l(&ev, dphase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
                let completed_tap = if self.primary_touch.is_some_and(|pt| pt.id == *touch_id) {
                    self.primary_touch.take().filter(|pt| !pt.scrolling)
                } else {
                    None
                };
                if !self.propagation_stopped && completed_tap.is_some() {
                    self.handle_platform_event(
                        &PlatformEvent::PointerMoved {
                            window_id: *window_id,
                            x: *x,
                            y: *y,
                            delta_x: 0.0,
                            delta_y: 0.0,
                            modifiers: Modifiers::empty(),
                        },
                        app,
                    );
                    self.handle_platform_event(
                        &PlatformEvent::PointerButton {
                            window_id: *window_id,
                            button: POINTER_BUTTON_LEFT,
                            pressed: true,
                            x: *x,
                            y: *y,
                            modifiers: Modifiers::empty(),
                        },
                        app,
                    );
                    self.handle_platform_event(
                        &PlatformEvent::PointerButton {
                            window_id: *window_id,
                            button: POINTER_BUTTON_LEFT,
                            pressed: false,
                            x: *x,
                            y: *y,
                            modifiers: Modifiers::empty(),
                        },
                        app,
                    );
                }
            }
            PlatformEvent::TouchCancel {
                window_id,
                touch_id,
                x,
                y,
            } if *window_id == self.window_id => {
                if self.primary_touch.is_some_and(|pt| pt.id == *touch_id) {
                    self.primary_touch = None;
                }
                let pos = Point::new(px(*x), px(*y));
                let ev = TouchEvent {
                    id: *touch_id,
                    phase: TouchPhase::Canceled,
                    position: pos,
                    delta: Point::ZERO,
                    double_tap: false,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    false,
                    false,
                    app,
                    |node_id, dphase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).touch.clone();
                        for l in ls {
                            l(&ev, dphase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
            }
            PlatformEvent::MagnifyGesture {
                window_id,
                factor,
                x,
                y,
                modifiers,
            } if *window_id == self.window_id => {
                let pos = Point::new(px(*x), px(*y));
                let ev = MagnifyGestureEvent {
                    position: pos,
                    factor: *factor,
                    modifiers: *modifiers,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(pos),
                    false,
                    false,
                    app,
                    |node_id, dphase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).magnify.clone();
                        for l in ls {
                            l(&ev, dphase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
            }
            PlatformEvent::FileDialogResult {
                window_id,
                request_id,
                confirmed,
                paths,
            } if *window_id == self.window_id => {
                let res = FileDialogResult {
                    request_id: *request_id,
                    confirmed: *confirmed,
                    paths: paths.clone(),
                };
                if let Some(cb) = self.file_dialog_callbacks.remove(request_id) {
                    cb(res.clone(), self, app);
                }
                let listeners = self.file_dialog_listeners.clone();
                for l in listeners {
                    l(&res, self, app);
                }
                self.dirty = true;
                app.flush_effects();
            }
            PlatformEvent::AppearanceChanged { appearance } => {
                self.appearance = *appearance;
                self.accessibility_preferences = app.accessibility_preferences();
                let listeners = self.appearance_listeners.clone();
                for l in listeners {
                    l(*appearance, self, app);
                }
                self.dirty = true;
                app.flush_effects();
            }
            PlatformEvent::FilesDropped {
                window_id,
                paths,
                position,
            } if *window_id == self.window_id => {
                let drop_pos = if let Some((x, y)) = *position {
                    let p = Point::new(px(x), px(y));
                    self.mouse_position = p;
                    p
                } else {
                    self.mouse_position
                };
                let ev = DropFilesEvent {
                    paths: paths.clone(),
                    position: drop_pos,
                };
                self.dispatch_over_hit_stack(
                    HitStack::Point(drop_pos),
                    false,
                    true,
                    app,
                    |node_id, phase, win, app| {
                        let ls = win.dispatch_tree.node(node_id).drop_files.clone();
                        for l in ls {
                            l(&ev, phase, win, app);
                            if win.propagation_stopped {
                                break;
                            }
                        }
                    },
                );
            }
            PlatformEvent::AccessibilityAction {
                window_id,
                target,
                action,
                data,
            } if *window_id == self.window_id => {
                let sync = std::mem::take(&mut self.a11y_sync);
                let _ = sync.handle_action(*target, *action, data.as_ref(), self, app);
                self.a11y_sync = sync;
                app.flush_effects();
            }
            _ => {}
        }
    }

    fn update_hover_and_notify(&mut self, app: &mut App) -> bool {
        let mut prev_keys = std::mem::take(&mut self.hover_scratch);
        std::mem::swap(&mut prev_keys, &mut self.hovered_element_keys);
        let mut entries = std::mem::take(&mut self.hover_hit_entries);
        self.refresh_hover_keys(Some(&mut entries));
        self.hover_hit_entries = entries;
        if prev_keys == self.hovered_element_keys {
            self.hover_scratch = prev_keys;
            return true;
        }
        self.dirty = true;

        // Fire on_hover(false) for exited elements and on_hover(true) for entered elements.
        let mut transitions: Vec<(Vec<crate::dispatch::HoverListener>, bool)> = Vec::new();
        for node in &self.dispatch_tree.nodes {
            if let Some(key) = node.element_key
                && !node.hover.is_empty()
            {
                let was = prev_keys.contains(&key);
                let now = self.hovered_element_keys.contains(&key);
                if was != now {
                    transitions.push((node.hover.clone(), now));
                }
            }
        }
        self.hover_scratch = prev_keys;
        for (listeners, hovered) in transitions {
            for l in listeners {
                l(hovered, self, app);
            }
        }
        app.flush_effects();
        false
    }

    fn handle_key_down(
        &mut self,
        keystroke: Keystroke,
        location: KeyLocation,
        is_held: bool,
        app: &mut App,
    ) {
        // Dismiss any active tooltip on Escape (WCAG 1.4.13) without moving focus.
        if keystroke.key == "escape"
            && !is_held
            && self.tooltip_state.borrow_mut().dismiss_visible()
        {
            self.dirty = true;
        }

        let target_node = self
            .focused_id
            .and_then(|fid| self.dispatch_tree.node_for_focus(fid))
            .or_else(|| (!self.dispatch_tree.nodes.is_empty()).then_some(DispatchNodeId(0)));

        let path = target_node
            .map(|t| self.dispatch_tree.path_to(t))
            .unwrap_or_default();

        // 1. KeyDown capture phase
        let ev = KeyDownEvent {
            keystroke: keystroke.clone(),
            location,
            is_held,
        };
        self.propagation_stopped = false;
        for &node_id in &path {
            let ls = self.dispatch_tree.node(node_id).key_down.clone();
            for l in ls {
                l(&ev, DispatchPhase::Capture, self, app);
                if self.propagation_stopped {
                    app.flush_effects();
                    return;
                }
            }
        }

        // 2. Keymap matching (including multi-stroke chords) against active KeyContext stack
        let context_stack: Vec<KeyContext> = self.dispatch_tree.context_stack(&path);
        self.pending_keystrokes.push(keystroke.clone());
        let match_res = app
            .keymap()
            .match_keystrokes(&self.pending_keystrokes, &context_stack);
        match match_res {
            KeyMatchResult::Matched(actions) => {
                self.pending_keystrokes.clear();
                for action in actions {
                    if self.dispatch_action(action, app) {
                        return;
                    }
                }
            }
            KeyMatchResult::Pending => {
                return;
            }
            KeyMatchResult::None => {
                // If a multi-stroke chord failed on a subsequent stroke, retry progressively
                // shorter suffixes so the new stroke can match a single-stroke binding OR start
                // a fresh chord prefix without being discarded.
                while self.pending_keystrokes.len() > 1 {
                    self.pending_keystrokes.remove(0);
                    match app
                        .keymap()
                        .match_keystrokes(&self.pending_keystrokes, &context_stack)
                    {
                        KeyMatchResult::Matched(actions) => {
                            self.pending_keystrokes.clear();
                            for action in actions {
                                if self.dispatch_action(action, app) {
                                    return;
                                }
                            }
                            break;
                        }
                        KeyMatchResult::Pending => {
                            return;
                        }
                        KeyMatchResult::None => {}
                    }
                }
                self.pending_keystrokes.clear();
            }
        }

        // 3. KeyDown bubble phase
        for &node_id in path.iter().rev() {
            let ls = self.dispatch_tree.node(node_id).key_down.clone();
            for l in ls {
                l(&ev, DispatchPhase::Bubble, self, app);
                if self.propagation_stopped {
                    app.flush_effects();
                    return;
                }
            }
        }

        // 4. Built-in Tab / Shift-Tab focus traversal if unhandled
        if keystroke.key == "tab"
            && !keystroke.modifiers.intersects(
                gedk_platform::Modifiers::CTRL
                    | gedk_platform::Modifiers::ALT
                    | gedk_platform::Modifiers::META,
            )
        {
            let reverse = keystroke
                .modifiers
                .contains(gedk_platform::Modifiers::SHIFT);
            if reverse {
                self.focus_prev(app);
            } else {
                self.focus_next(app);
            }
        } else if keystroke.key == "backtab" {
            self.focus_prev(app);
        } else if !is_held
            && (keystroke.key == "enter" || keystroke.key == "space")
            && keystroke.modifiers.is_empty()
            && let Some(focused_id) = self.focused_id
            && let Some(node_id) = self.dispatch_tree.node_for_focus(focused_id)
        {
            // 5. Built-in Enter / Space keyboard activation for focused clickable controls
            //    when not already consumed by a keymap binding or custom key listener.
            let node = self.dispatch_tree.node(node_id);
            if !node.click.is_empty() && node.text_input.is_empty() {
                let click_pos = self
                    .a11y_specs
                    .iter()
                    .find(|s| s.focus_id == Some(focused_id))
                    .map(|s| {
                        Point::new(
                            px(s.bounds.origin.x.0 + s.bounds.size.width.0 * 0.5),
                            px(s.bounds.origin.y.0 + s.bounds.size.height.0 * 0.5),
                        )
                    })
                    .unwrap_or(Point::ZERO);
                let click_ev = ClickEvent {
                    position: click_pos,
                    modifiers: keystroke.modifiers,
                    click_count: 1,
                };
                let ls = node.click.clone();
                self.propagation_stopped = false;
                for l in ls {
                    l(&click_ev, DispatchPhase::Bubble, self, app);
                    if self.propagation_stopped {
                        break;
                    }
                }
            }
        }

        app.flush_effects();
    }

    fn handle_key_up(&mut self, keystroke: Keystroke, location: KeyLocation, app: &mut App) {
        let target_node = self
            .focused_id
            .and_then(|fid| self.dispatch_tree.node_for_focus(fid))
            .or_else(|| (!self.dispatch_tree.nodes.is_empty()).then_some(DispatchNodeId(0)));
        let Some(target) = target_node else {
            return;
        };
        let path = self.dispatch_tree.path_to(target);
        let ev = KeyUpEvent {
            keystroke,
            location,
        };
        self.propagation_stopped = false;
        for &node_id in &path {
            let ls = self.dispatch_tree.node(node_id).key_up.clone();
            for l in ls {
                l(&ev, DispatchPhase::Capture, self, app);
                if self.propagation_stopped {
                    app.flush_effects();
                    return;
                }
            }
        }
        for &node_id in path.iter().rev() {
            let ls = self.dispatch_tree.node(node_id).key_up.clone();
            for l in ls {
                l(&ev, DispatchPhase::Bubble, self, app);
                if self.propagation_stopped {
                    break;
                }
            }
            if self.propagation_stopped {
                break;
            }
        }
        app.flush_effects();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gedk_platform::{
        AccessibilityActionData, AccessibilityActionKind, AccessibilityRole, Modifiers,
        POINTER_BUTTON_LEFT, PlatformEvent, Rect, WindowId,
    };

    use super::*;
    use crate::elements::{canvas, div};
    use crate::geometry::size;
    use crate::style::Styled;

    #[test]
    fn multi_click_pointer_capture_canvas_and_per_axis_scroll() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(400.0), px(300.0)), 1.0);

        let clicks = Rc::new(RefCell::new(Vec::<u32>::new()));
        let move_positions = Rc::new(RefCell::new(Vec::<(f32, f32)>::new()));
        let up_outside = Rc::new(Cell::new(false));
        let dispatch_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));

        let clicks_c = Rc::clone(&clicks);
        let moves_c = Rc::clone(&move_positions);
        let up_c = Rc::clone(&up_outside);
        let bounds_c = Rc::clone(&dispatch_bounds);

        let root = div()
            .id("root")
            .size_full()
            .flex_col()
            .child(
                div()
                    .id("fader")
                    .w(px(100.0))
                    .h(px(40.0))
                    .on_mouse_down(MouseButton::Left, move |_, w, _| {
                        bounds_c.set(w.current_dispatch_bounds());
                        w.capture_pointer_with_on_cancel(|_, _| {});
                    })
                    .on_mouse_move(move |ev, _, _| {
                        moves_c
                            .borrow_mut()
                            .push((ev.position.x.0, ev.position.y.0));
                    })
                    .on_mouse_up(MouseButton::Left, move |ev, _, _| {
                        if ev.position.x.0 > 200.0 {
                            up_c.set(true);
                        }
                    })
                    .on_click(move |ev, _, _| {
                        clicks_c.borrow_mut().push(ev.click_count);
                    })
                    .child(
                        canvas(|bounds, w, _| {
                            w.scene_mut().insert_quad(
                                Rect::new(
                                    bounds.origin.x.0 + 2.0,
                                    bounds.origin.y.0 + 2.0,
                                    10.0,
                                    10.0,
                                ),
                                [1.0, 0.5, 0.0, 1.0],
                                [0.0; 4],
                                gedk_platform::Corners::ZERO,
                                gedk_platform::Edges::ZERO,
                            );
                        })
                        .size_full(),
                    ),
            )
            .child(
                div()
                    .id("horiz-scroll")
                    .w(px(100.0))
                    .h(px(40.0))
                    .overflow_x_scroll()
                    .child(div().w(px(300.0)).h(px(120.0)).flex_shrink_0()),
            )
            .into_any_element();

        win.draw_element(root, &mut app);
        assert!(
            !win.scene().quads().is_empty(),
            "canvas element should paint quad into scene"
        );

        // First click + second click quickly at same point => click_count 1 then 2
        for _ in 0..2 {
            win.handle_platform_event(
                &PlatformEvent::PointerButton {
                    window_id: WindowId::PRIMARY,
                    button: POINTER_BUTTON_LEFT,
                    pressed: true,
                    x: 20.0,
                    y: 20.0,
                    modifiers: Modifiers::empty(),
                },
                &mut app,
            );
            win.handle_platform_event(
                &PlatformEvent::PointerButton {
                    window_id: WindowId::PRIMARY,
                    button: POINTER_BUTTON_LEFT,
                    pressed: false,
                    x: 20.0,
                    y: 20.0,
                    modifiers: Modifiers::empty(),
                },
                &mut app,
            );
        }
        assert_eq!(&*clicks.borrow(), &[1, 2]);
        assert!(dispatch_bounds.get().is_some());

        // Drag outside fader hitbox with pointer capture
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerMoved {
                window_id: WindowId::PRIMARY,
                x: 320.0,
                y: 250.0,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: false,
                x: 320.0,
                y: 250.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert!(moves_c_contains(&move_positions.borrow(), (320.0, 250.0)));
        assert!(up_outside.get());
        assert!(win.captured_pointer_element().is_none());

        // Scroll on overflow_x_scroll container scrolls X only (vertical wheel remapped to X)
        win.handle_platform_event(
            &PlatformEvent::PointerScroll {
                window_id: WindowId::PRIMARY,
                delta_x: 0.0,
                delta_y: -2.0,
                x: 30.0,
                y: 60.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        let horiz_key = win
            .dispatch_tree
            .nodes
            .iter()
            .find(|n| n.bounds.origin.y.0 >= 39.0)
            .and_then(|n| n.element_key)
            .expect("horiz scroll key");
        let off = win.scroll_offset(horiz_key);
        assert!(off.x.0 > 0.0, "expected horizontal scroll offset > 0");
        assert_eq!(off.y.0, 0.0, "overflow_x_scroll must not scroll Y");
    }

    fn moves_c_contains(moves: &[(f32, f32)], target: (f32, f32)) -> bool {
        moves
            .iter()
            .any(|&(x, y)| (x - target.0).abs() < 0.01 && (y - target.1).abs() < 0.01)
    }

    #[test]
    fn numeric_a11y_actions_dispatch_set_numeric_increment_and_decrement() {
        struct SliderView {
            value: f64,
            text_value: String,
        }

        impl Render for SliderView {
            fn render(
                &mut self,
                _window: &mut Window,
                cx: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                div()
                    .id("root")
                    .size_full()
                    .flex_col()
                    .child(
                        div()
                            .id("slider")
                            .w(px(120.0))
                            .h(px(30.0))
                            .a11y_role(AccessibilityRole::Slider)
                            .a11y_name("Volume")
                            .a11y_numeric(self.value, 0.0, 100.0, 5.0)
                            .on_a11y_set_numeric_value(cx.value_listener(|this, v: f64, _, cx| {
                                this.value = v;
                                cx.notify();
                            }))
                            .on_a11y_increment(cx.handler(|this, _, cx| {
                                this.value += 5.0;
                                cx.notify();
                            }))
                            .on_a11y_decrement(cx.handler(|this, _, cx| {
                                this.value -= 5.0;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("text-input")
                            .w(px(120.0))
                            .h(px(30.0))
                            .a11y_role(AccessibilityRole::TextField)
                            .a11y_name("Label")
                            .on_a11y_set_value(cx.listener(|this, v: &str, _, cx| {
                                this.text_value = v.to_string();
                                cx.notify();
                            })),
                    )
            }
        }

        let mut app = App::new();
        let view = app.new_entity(|_| SliderView {
            value: 50.0,
            text_value: String::new(),
        });
        let mut win = Window::new(WindowId::PRIMARY, size(px(300.0), px(120.0)), 1.0);
        win.draw(&view, &mut app);

        let specs = win.accessibility_specs().to_vec();
        assert_eq!(specs.len(), 2);
        let bound = win.a11y_sync.bind_specs_for_test(&specs);
        let slider_id = bound[0].1;
        let text_id = bound[1].1;

        // 1. NumericValue dispatches to on_a11y_set_numeric_value via Context::value_listener.
        win.handle_platform_event(
            &PlatformEvent::AccessibilityAction {
                window_id: WindowId::PRIMARY,
                target: slider_id,
                action: AccessibilityActionKind::SetValue,
                data: Some(AccessibilityActionData::NumericValue(72.5)),
            },
            &mut app,
        );
        assert_eq!(view.read(&app).value, 72.5);

        // 2. Non-finite NumericValue (NaN / Infinity) must be rejected.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            win.handle_platform_event(
                &PlatformEvent::AccessibilityAction {
                    window_id: WindowId::PRIMARY,
                    target: slider_id,
                    action: AccessibilityActionKind::SetValue,
                    data: Some(AccessibilityActionData::NumericValue(bad)),
                },
                &mut app,
            );
            assert_eq!(view.read(&app).value, 72.5);
        }

        // 3. String Value fallback parses trimmed finite floats and rejects invalid/non-finite strings.
        win.handle_platform_event(
            &PlatformEvent::AccessibilityAction {
                window_id: WindowId::PRIMARY,
                target: slider_id,
                action: AccessibilityActionKind::SetValue,
                data: Some(AccessibilityActionData::Value(" 81.25 ".to_string())),
            },
            &mut app,
        );
        assert_eq!(view.read(&app).value, 81.25);

        for bad in ["not-a-number", "NaN", "inf", "-infinity", ""] {
            win.handle_platform_event(
                &PlatformEvent::AccessibilityAction {
                    window_id: WindowId::PRIMARY,
                    target: slider_id,
                    action: AccessibilityActionKind::SetValue,
                    data: Some(AccessibilityActionData::Value(bad.to_string())),
                },
                &mut app,
            );
            assert_eq!(view.read(&app).value, 81.25);
        }

        // 4. Increment and Decrement dispatch via Context::handler.
        win.handle_platform_event(
            &PlatformEvent::AccessibilityAction {
                window_id: WindowId::PRIMARY,
                target: slider_id,
                action: AccessibilityActionKind::Increment,
                data: None,
            },
            &mut app,
        );
        assert_eq!(view.read(&app).value, 86.25);

        win.handle_platform_event(
            &PlatformEvent::AccessibilityAction {
                window_id: WindowId::PRIMARY,
                target: slider_id,
                action: AccessibilityActionKind::Decrement,
                data: None,
            },
            &mut app,
        );
        assert_eq!(view.read(&app).value, 81.25);

        // 5. NumericValue delivered to a string-only on_a11y_set_value falls back to formatting.
        win.handle_platform_event(
            &PlatformEvent::AccessibilityAction {
                window_id: WindowId::PRIMARY,
                target: text_id,
                action: AccessibilityActionKind::SetValue,
                data: Some(AccessibilityActionData::NumericValue(42.5)),
            },
            &mut app,
        );
        assert_eq!(view.read(&app).text_value, "42.5");
    }

    #[test]
    fn pointer_capture_tracks_dispatch_button_superseding_cancel_and_explicit_release() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(300.0), px(120.0)), 1.0);
        let cancel_a = Rc::new(Cell::new(0u32));
        let cancel_b = Rc::new(Cell::new(0u32));
        let up_b = Rc::new(Cell::new(0u32));
        let moved_buttons_b = Rc::new(RefCell::new(Vec::<Option<MouseButton>>::new()));
        let scroll_captured = Rc::new(Cell::new(false));

        let ca = Rc::clone(&cancel_a);
        let cb = Rc::clone(&cancel_b);
        let ub = Rc::clone(&up_b);
        let mb = Rc::clone(&moved_buttons_b);
        let sc = Rc::clone(&scroll_captured);
        let root = div()
            .id("root")
            .size_full()
            .flex_row()
            .child(
                div()
                    .id("ctrl-a")
                    .w(px(60.0))
                    .h(px(40.0))
                    .on_mouse_down(MouseButton::Left, move |_, w, _| {
                        let c = Rc::clone(&ca);
                        w.capture_pointer_with_on_cancel(move |_, _| c.set(c.get() + 1));
                    })
                    .on_scroll_wheel(move |_, w, _| {
                        w.capture_pointer_with_on_cancel(|_, _| {});
                        sc.set(w.captured_pointer_element().is_some());
                    }),
            )
            .child(
                div()
                    .id("ctrl-b")
                    .w(px(60.0))
                    .h(px(40.0))
                    .on_mouse_down(MouseButton::Right, move |_, w, _| {
                        let c = Rc::clone(&cb);
                        w.capture_pointer_with_on_cancel(move |_, _| c.set(c.get() + 1));
                    })
                    .on_mouse_move(move |ev, _, _| {
                        mb.borrow_mut().push(ev.pressed_button);
                    })
                    .on_mouse_up(MouseButton::Right, move |_, w, _| {
                        ub.set(ub.get() + 1);
                        // Recapturing inside mouse_up must be a no-op.
                        w.capture_pointer_with_on_cancel(|_, _| {});
                    }),
            )
            .into_any_element();

        win.draw_element(root, &mut app);

        // 0. Calling capture_pointer_with_on_cancel from a scroll listener is a no-op.
        win.handle_platform_event(
            &PlatformEvent::PointerScroll {
                window_id: WindowId::PRIMARY,
                delta_x: 0.0,
                delta_y: -1.0,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert!(!scroll_captured.get());
        assert!(win.captured_pointer_element().is_none());

        // 1. Left press on ctrl-a captures Left; while Left is still held, Right press on ctrl-b
        //    captures Right, firing ctrl-a's on_cancel and binding capture to MouseButton::Right.
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        let key_a = win.captured_pointer_element().expect("ctrl-a captured");
        assert_eq!(cancel_a.get(), 0);

        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: gedk_platform::POINTER_BUTTON_RIGHT,
                pressed: true,
                x: 80.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(
            cancel_a.get(),
            1,
            "superseding capture must invoke the previous owner's on_cancel"
        );
        let key_b = win.captured_pointer_element().expect("ctrl-b captured");
        assert_ne!(key_a, key_b);

        // Captured motion while Left is still held must report Right (the capture owner button).
        win.handle_platform_event(
            &PlatformEvent::PointerMoved {
                window_id: WindowId::PRIMARY,
                x: 220.0,
                y: 90.0,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(&*moved_buttons_b.borrow(), &[Some(MouseButton::Right)]);

        // Releasing Left must NOT prematurely release ctrl-b's Right capture.
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: false,
                x: 200.0,
                y: 80.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(win.captured_pointer_element(), Some(key_b));
        assert_eq!(cancel_b.get(), 0);

        // Releasing Right far outside ctrl-b routes mouse_up to ctrl-b, ends capture cleanly,
        // and ignores any recapture attempt inside mouse_up.
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: gedk_platform::POINTER_BUTTON_RIGHT,
                pressed: false,
                x: 250.0,
                y: 100.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(up_b.get(), 1);
        assert!(win.captured_pointer_element().is_none());
        assert_eq!(cancel_b.get(), 0);

        // 2. Redraw rebinding shifted DispatchNodeId continues routing capture cleanly.
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: gedk_platform::POINTER_BUTTON_RIGHT,
                pressed: true,
                x: 80.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(win.captured_pointer_element(), Some(key_b));
        let ub2 = Rc::clone(&up_b);
        let shifted_root = div()
            .id("root")
            .size_full()
            .flex_row()
            .child(
                div()
                    .id("spacer")
                    .w(px(20.0))
                    .h(px(40.0))
                    .on_click(|_, _, _| {}),
            )
            .child(div().id("ctrl-b").w(px(60.0)).h(px(40.0)).on_mouse_up(
                MouseButton::Right,
                move |_, _, _| {
                    ub2.set(ub2.get() + 1);
                },
            ))
            .into_any_element();
        win.draw_element(shifted_root, &mut app);
        assert_eq!(win.captured_pointer_element(), Some(key_b));
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: gedk_platform::POINTER_BUTTON_RIGHT,
                pressed: false,
                x: 280.0,
                y: 100.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(up_b.get(), 2);
        assert!(win.captured_pointer_element().is_none());
        assert_eq!(cancel_b.get(), 0);

        // 3. Missed release followed by fresh press of the same button cancels stale capture first.
        let ca2 = Rc::clone(&cancel_a);
        let root_again = div()
            .id("root")
            .size_full()
            .flex_row()
            .child(div().id("ctrl-a").w(px(60.0)).h(px(40.0)).on_mouse_down(
                MouseButton::Left,
                move |_, w, _| {
                    let c = Rc::clone(&ca2);
                    w.capture_pointer_with_on_cancel(move |_, _| c.set(c.get() + 1));
                },
            ))
            .into_any_element();
        win.draw_element(root_again, &mut app);
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(cancel_a.get(), 1);
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(cancel_a.get(), 2);

        // 4. Explicit release_pointer_capture clears capture without invoking on_cancel.
        assert!(win.captured_pointer_element().is_some());
        win.release_pointer_capture();
        assert!(win.captured_pointer_element().is_none());
        assert_eq!(cancel_a.get(), 2);
    }

    #[test]
    fn text_truncate_shrinks_and_clips_and_paint_text_handles_empty_and_fallback() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(300.0), px(100.0)), 1.0);

        let long = "SuperLongUnbrokenTrackNameThatMustClip";

        let root = div()
            .id("root")
            .size_full()
            .flex_col()
            .child(
                div()
                    .w(px(48.0))
                    .flex_row()
                    .underline()
                    .child(crate::elements::TextElement::new(long).truncate()),
            )
            .child(
                div()
                    .w(px(48.0))
                    .flex_row()
                    .underline()
                    .child(crate::elements::TextElement::new(long)),
            )
            .child(
                div()
                    .w(px(80.0))
                    .flex_row()
                    .underline()
                    .child(crate::elements::TextElement::new("Hi").truncate()),
            )
            .into_any_element();

        win.draw_element(root, &mut app);
        let underlines = win.scene().underlines();
        assert_eq!(underlines.len(), 3);
        // Truncated long text shrinks to container width (48px) and pushes a 48px content mask.
        assert!((underlines[0].bounds.width - 48.0).abs() < 0.5);
        assert!((underlines[0].content_mask.bounds.width - 48.0).abs() < 0.5);
        // Non-truncated text keeps its full intrinsic width (> 48px) and viewport mask (300px).
        assert!(underlines[1].bounds.width > 100.0);
        assert!((underlines[1].content_mask.bounds.width - 300.0).abs() < 0.5);
        // Short truncated text still applies its own layout bounds content mask (not viewport 300px).
        assert!(
            (underlines[2].content_mask.bounds.width - underlines[2].bounds.width).abs() < 0.5
                && underlines[2].content_mask.bounds.width < 40.0
        );

        // paint_text returns 0.0 for empty strings and positive fallback width without text engine.
        let ts = TextStyle::default();
        assert_eq!(win.paint_text(Point::ZERO, "", &ts, &mut app), 0.0);
        let fallback_w = win.paint_text(Point::ZERO, "BPM 120", &ts, &mut app);
        assert!(fallback_w > 20.0);

        // Canvas FnMut callback runs on repeated AnyElement::paint_at calls without being consumed.
        let paint_calls = Rc::new(Cell::new(0u32));
        let pc = Rc::clone(&paint_calls);
        let mut c = canvas(move |_, _, _| pc.set(pc.get() + 1))
            .w(px(20.0))
            .h(px(20.0))
            .into_any_element();
        let lid = c.request_layout(&mut win, &mut app);
        win.layout_engine
            .compute_layout(lid, size(px(300.0), px(100.0)));
        let b = Bounds::new(Point::ZERO, size(px(20.0), px(20.0)));
        c.prepaint_at(b, &mut win, &mut app);
        c.paint_at(b, &mut win, &mut app);
        c.paint_at(b, &mut win, &mut app);
        assert_eq!(paint_calls.get(), 2);
    }

    #[test]
    fn click_sequencing_respects_target_button_drag_and_capture_loss_callback() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(300.0), px(120.0)), 1.0);
        let counts_a = Rc::new(RefCell::new(Vec::<u32>::new()));
        let counts_b = Rc::new(RefCell::new(Vec::<u32>::new()));
        let canceled = Rc::new(Cell::new(0u32));

        let ca = Rc::clone(&counts_a);
        let cb = Rc::clone(&counts_b);
        let can = Rc::clone(&canceled);
        let root = div()
            .id("root")
            .size_full()
            .flex_row()
            .child(
                div()
                    .id("btn-a")
                    .w(px(50.0))
                    .h(px(40.0))
                    .on_mouse_down(MouseButton::Left, move |_, w, _| {
                        let c = Rc::clone(&can);
                        w.capture_pointer_with_on_cancel(move |_, _| c.set(c.get() + 1));
                    })
                    .on_click(move |ev, _, _| ca.borrow_mut().push(ev.click_count)),
            )
            .child(
                div()
                    .id("btn-b")
                    .w(px(50.0))
                    .h(px(40.0))
                    .on_click(move |ev, _, _| cb.borrow_mut().push(ev.click_count)),
            )
            .into_any_element();

        win.draw_element(root, &mut app);

        // Click near right edge of btn-a (x=48) then immediately near left edge of btn-b (x=51):
        // within 6px distance, but DIFFERENT targets => both MUST be click_count == 1.
        for &(x, y) in &[(48.0, 20.0), (51.0, 20.0)] {
            win.handle_platform_event(
                &PlatformEvent::PointerButton {
                    window_id: WindowId::PRIMARY,
                    button: POINTER_BUTTON_LEFT,
                    pressed: true,
                    x,
                    y,
                    modifiers: Modifiers::empty(),
                },
                &mut app,
            );
            win.handle_platform_event(
                &PlatformEvent::PointerButton {
                    window_id: WindowId::PRIMARY,
                    button: POINTER_BUTTON_LEFT,
                    pressed: false,
                    x,
                    y,
                    modifiers: Modifiers::empty(),
                },
                &mut app,
            );
        }
        assert_eq!(&*counts_a.borrow(), &[1]);
        assert_eq!(&*counts_b.borrow(), &[1]);

        // Press on B (no capture/drag), release OUTSIDE B (both edge exit and >4px move),
        // then one valid click on B -> must produce click_count == 1 (NOT 2)!
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 80.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: false,
                x: 150.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 80.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: false,
                x: 80.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(
            &*counts_b.borrow(),
            &[1, 1],
            "failed release outside target must not promote a provisional click into a double-click"
        );

        // Left press #1 + release, then left press #2 + right press/release before left release:
        // secondary button press MUST NOT clobber left click_count == 2!
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: false,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: gedk_platform::POINTER_BUTTON_RIGHT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: gedk_platform::POINTER_BUTTON_RIGHT,
                pressed: false,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: false,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(&*counts_a.borrow(), &[1, 1, 2]);

        // Completed Left -> Right -> Left at the same target keeps Left history per button (3).
        for &(btn, pressed) in &[
            (gedk_platform::POINTER_BUTTON_RIGHT, true),
            (gedk_platform::POINTER_BUTTON_RIGHT, false),
            (POINTER_BUTTON_LEFT, true),
            (POINTER_BUTTON_LEFT, false),
        ] {
            win.handle_platform_event(
                &PlatformEvent::PointerButton {
                    window_id: WindowId::PRIMARY,
                    button: btn,
                    pressed,
                    x: 20.0,
                    y: 20.0,
                    modifiers: Modifiers::empty(),
                },
                &mut app,
            );
        }
        assert_eq!(&*counts_a.borrow(), &[1, 1, 2, 3]);

        // Captured drag followed by focus loss fires on_cancel callback deterministically.
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert!(win.captured_pointer_element().is_some());
        win.handle_platform_event(
            &PlatformEvent::WindowFocusChanged {
                window_id: WindowId::PRIMARY,
                focused: false,
            },
            &mut app,
        );
        assert!(win.captured_pointer_element().is_none());
        assert_eq!(canceled.get(), 1);

        // Captured target disappearing across a redraw also fires on_cancel callback.
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert!(win.captured_pointer_element().is_some());
        win.draw_element(div().id("root").size_full().into_any_element(), &mut app);
        assert!(win.captured_pointer_element().is_none());
        assert_eq!(canceled.get(), 2);
    }

    #[test]
    fn nested_dispatch_from_mouse_down_suspends_and_restores_capture_context() {
        crate::actions!(nested_capture, [NestedProbe]);

        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(300.0), px(120.0)), 1.0);
        let focus_b = app.focus_handle();
        let scroll_ran = Rc::new(Cell::new(false));
        let scroll_captured = Rc::new(Cell::new(false));
        let action_ran = Rc::new(Cell::new(false));
        let action_captured = Rc::new(Cell::new(false));
        let focus_ran = Rc::new(Cell::new(false));
        let focus_captured = Rc::new(Cell::new(false));
        let moved_buttons_a = Rc::new(RefCell::new(Vec::<Option<MouseButton>>::new()));

        let sr = Rc::clone(&scroll_ran);
        let sc = Rc::clone(&scroll_captured);
        let ar = Rc::clone(&action_ran);
        let ac = Rc::clone(&action_captured);
        let fr = Rc::clone(&focus_ran);
        let fc = Rc::clone(&focus_captured);
        let ma = Rc::clone(&moved_buttons_a);
        let fb_for_down = focus_b.clone();

        let root = div()
            .id("root")
            .size_full()
            .flex_row()
            .on_action::<NestedProbe>(move |_, w, _| {
                ar.set(true);
                w.capture_pointer_with_on_cancel(|_, _| {});
                ac.set(w.captured_pointer_element().is_some());
            })
            .child(
                div()
                    .id("outer-a")
                    .w(px(60.0))
                    .h(px(40.0))
                    .on_mouse_down(MouseButton::Left, move |_, w, app| {
                        // Nested scroll dispatch must not inherit outer mouse_down capture context.
                        w.handle_platform_event(
                            &PlatformEvent::PointerScroll {
                                window_id: WindowId::PRIMARY,
                                delta_x: 0.0,
                                delta_y: -1.0,
                                x: 80.0,
                                y: 20.0,
                                modifiers: Modifiers::empty(),
                            },
                            app,
                        );
                        // Nested typed-action dispatch must not inherit outer capture context.
                        assert!(w.dispatch_action(Box::new(NestedProbe), app));
                        // Nested focus callback must not inherit outer capture context.
                        w.focus(&fb_for_down, app);
                        // Outer mouse_down listener still retains its own capture eligibility.
                        w.capture_pointer_with_on_cancel(|_, _| {});
                    })
                    .on_mouse_move(move |ev, _, _| {
                        ma.borrow_mut().push(ev.pressed_button);
                    }),
            )
            .child(
                div()
                    .id("nested-b")
                    .w(px(60.0))
                    .h(px(40.0))
                    .track_focus(&focus_b)
                    .on_focus(move |w, _| {
                        fr.set(true);
                        w.capture_pointer_with_on_cancel(|_, _| {});
                        fc.set(w.captured_pointer_element().is_some());
                    })
                    .on_scroll_wheel(move |_, w, _| {
                        sr.set(true);
                        w.capture_pointer_with_on_cancel(|_, _| {});
                        sc.set(w.captured_pointer_element().is_some());
                    }),
            )
            .into_any_element();

        win.draw_element(root, &mut app);

        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: POINTER_BUTTON_LEFT,
                pressed: true,
                x: 20.0,
                y: 20.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );

        assert!(scroll_ran.get());
        assert!(
            !scroll_captured.get(),
            "nested scroll listener must not inherit outer mouse_down capture eligibility"
        );
        assert!(action_ran.get());
        assert!(
            !action_captured.get(),
            "nested typed-action listener must not inherit outer mouse_down capture eligibility"
        );
        assert!(focus_ran.get());
        assert!(
            !focus_captured.get(),
            "nested focus listener must not inherit outer mouse_down capture eligibility"
        );
        assert!(
            win.captured_pointer_element().is_some(),
            "outer mouse_down listener must still acquire capture after nested dispatches return"
        );

        // Captured motion outside outer-a routes to outer-a with its owning Left button.
        win.handle_platform_event(
            &PlatformEvent::PointerMoved {
                window_id: WindowId::PRIMARY,
                x: 250.0,
                y: 90.0,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert_eq!(&*moved_buttons_a.borrow(), &[Some(MouseButton::Left)]);
    }

    #[test]
    fn inert_subtree_suppresses_hitboxes_focus_a11y_and_disabled_blocks_a11y_actions() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(200.0)), 1.0);
        let bg_focus = FocusHandle::new();
        let modal_focus = FocusHandle::new();
        let bg_clicked = Rc::new(Cell::new(false));
        let disabled_clicked = Rc::new(Cell::new(false));

        let bg_flag = Rc::clone(&bg_clicked);
        let dis_flag = Rc::clone(&disabled_clicked);
        let root = div()
            .size_full()
            .child(
                div().id("bg-inert").size_full().inert(true).child(
                    div()
                        .id("bg-btn")
                        .w(px(120.0))
                        .h(px(40.0))
                        .bg(crate::color::rgba(0x334455ff))
                        .track_focus(&bg_focus)
                        .a11y_role(AccessibilityRole::Button)
                        .a11y_name("Background Button")
                        .on_click(move |_, _, _| bg_flag.set(true))
                        .child(crate::TextElement::new("BG").accessible()),
                ),
            )
            .child(
                div()
                    .id("modal-btn")
                    .w(px(120.0))
                    .h(px(40.0))
                    .track_focus(&modal_focus)
                    .a11y_role(AccessibilityRole::Button)
                    .a11y_name("Modal Button")
                    .a11y_disabled(true)
                    .on_click(move |_, _, _| dis_flag.set(true)),
            )
            .into_any_element();

        win.draw_element(root, &mut app);
        assert!(
            !win.accessibility_specs()
                .iter()
                .any(|s| matches!(s.name.as_deref(), Some("Background Button" | "BG"))),
            "inert subtree must suppress both Div and TextElement accessibility specs"
        );
        assert!(
            !win.focus_hierarchy().contains(bg_focus.id),
            "inert subtree must not register focus handles"
        );
        assert!(win.focus_hierarchy().contains(modal_focus.id));
        assert!(
            !win.scene().quads().is_empty(),
            "inert subtree must still paint its background visuals"
        );

        let bound = win.a11y_sync.bind_specs_for_test(&win.a11y_specs);
        let modal_elem = bound[0].1;
        win.handle_platform_event(
            &PlatformEvent::AccessibilityAction {
                window_id: WindowId::PRIMARY,
                target: modal_elem,
                action: AccessibilityActionKind::Click,
                data: None,
            },
            &mut app,
        );
        assert!(
            !disabled_clicked.get(),
            "disabled accessibility node must not execute Click action"
        );
        assert!(!bg_clicked.get());
    }

    #[test]
    fn lazy_images_from_windows_sharing_a_renderer_get_distinct_ids() {
        use crate::elements::img;

        let mut app = App::new();
        let mut win_a = Window::new(WindowId::PRIMARY, size(px(10.0), px(10.0)), 1.0);
        let mut win_b = Window::new(WindowId::PRIMARY, size(px(10.0), px(10.0)), 1.0);
        let solid = |rgba: [u8; 4]| ImageSource::from_rgba(1, 1, Arc::<[u8]>::from(rgba));
        win_a.draw_element(img(solid([255, 0, 0, 255])).into_any_element(), &mut app);
        win_b.draw_element(img(solid([0, 255, 0, 255])).into_any_element(), &mut app);
        let source_a = win_a.scene().polychrome_sprites()[0].source;
        let source_b = win_b.scene().polychrome_sprites()[0].source;
        assert_ne!(
            source_a, source_b,
            "windows sharing one renderer must not reuse lazy image IDs"
        );

        #[cfg(target_os = "linux")]
        {
            // Uploading window B's image to the shared renderer must leave window A's texture intact.
            let Ok(mut gpu) = gedk_renderer::OffscreenGlRenderer::new() else {
                return;
            };
            win_a.upload_pending_images(&mut gpu).unwrap();
            win_b.upload_pending_images(&mut gpu).unwrap();
            let pixels = gpu
                .render_scene_to_rgba(win_a.scene(), 10, 10, 1.0, [0.0, 0.0, 0.0, 1.0])
                .unwrap();
            assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn image_evicted_before_upload_never_reaches_the_renderer() {
        use crate::elements::img;

        let Ok(mut gpu) = gedk_renderer::OffscreenGlRenderer::new() else {
            return;
        };
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(10.0), px(10.0)), 1.0);
        win.set_lazy_image_cache_limits(1, 4);
        let solid = |r: u8| ImageSource::from_rgba(1, 1, Arc::<[u8]>::from([r, 0, 0, 255]));
        let image_id = |win: &Window| match win.scene().polychrome_sprites()[0].source {
            gedk_platform::PolychromeSource::Image(id) => id,
            _ => panic!("expected an image sprite"),
        };
        win.draw_element(img(solid(1)).into_any_element(), &mut app);
        let first = image_id(&win);
        // The second image evicts the first while the first is still waiting to upload.
        win.draw_element(img(solid(2)).into_any_element(), &mut app);
        let second = image_id(&win);
        win.upload_pending_images(&mut gpu).unwrap();
        assert!(
            !gpu.has_rgba_image(first),
            "evicted image must not be uploaded"
        );
        assert!(gpu.has_rgba_image(second));
    }

    #[test]
    fn image_cache_returns_to_budget_once_images_leave_the_frame() {
        use crate::elements::img;

        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(100.0), px(100.0)), 1.0);
        win.set_lazy_image_cache_limits(1, 4);
        let solid = |r: u8| ImageSource::from_rgba(1, 1, Arc::<[u8]>::from([r, 0, 0, 255]));
        // One frame may draw more than the budget allows; all three stay while visible.
        win.draw_element(
            div()
                .children((1..=3).map(|r| img(solid(r))))
                .into_any_element(),
            &mut app,
        );
        assert_eq!(win.lazy_image_cache_len(), 3);
        win.draw_element(div().into_any_element(), &mut app);
        assert!(win.lazy_image_cache_len() <= 1);
        assert!(win.lazy_image_cache_bytes() <= 4);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn clearing_the_image_cache_frees_renderer_textures() {
        use crate::elements::img;

        let Ok(mut gpu) = gedk_renderer::OffscreenGlRenderer::new() else {
            return;
        };
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(10.0), px(10.0)), 1.0);
        let source = ImageSource::from_rgba(1, 1, Arc::<[u8]>::from([1u8, 2, 3, 255]));
        win.draw_element(img(source).into_any_element(), &mut app);
        let gedk_platform::PolychromeSource::Image(id) =
            win.scene().polychrome_sprites()[0].source
        else {
            panic!("expected an image sprite");
        };
        win.upload_pending_images(&mut gpu).unwrap();
        assert!(gpu.has_rgba_image(id));

        // `run` does this when a secondary window closes on a renderer shared with others.
        win.clear_lazy_image_cache();
        win.upload_pending_images(&mut gpu).unwrap();
        assert!(!gpu.has_rgba_image(id));
    }

    #[test]
    fn large_image_rebuilt_each_frame_reuses_one_cache_entry() {
        use crate::elements::img;

        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(200.0), px(200.0)), 1.0);
        // 200x200 RGBA is well past the old 64 KiB content-hash cutoff.
        let pixels = [9u8, 8, 7, 255].repeat(200 * 200);
        let mut ids = Vec::new();
        for _ in 0..3 {
            // A fresh allocation every frame, as `img(bytes.to_vec())` in a render fn produces.
            let source = ImageSource::from_rgba(200, 200, Arc::<[u8]>::from(pixels.clone()));
            win.draw_element(img(source).into_any_element(), &mut app);
            ids.push(win.scene().polychrome_sprites()[0].source);
        }
        assert_eq!(ids[0], ids[1]);
        assert_eq!(ids[1], ids[2]);
        assert_eq!(win.lazy_image_cache_len(), 1);
        assert_eq!(win.pending_image_upload_count(), 1);
        // The pending upload still holds the first buffer, and the last frame's buffer has not
        // been pruned yet; every buffer in between must be gone.
        assert!(win.content_hash_memo.by_ptr.len() <= 2);
    }

    #[test]
    fn lazy_image_lru_cache_evicts_and_lifecycle_close_veto_and_debug_overlay_work() {
        use crate::elements::img;

        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, size(px(200.0), px(200.0)), 1.0);
        // Allow at most 2 cached images so opening 3 across frames evicts the oldest.
        win.set_lazy_image_cache_limits(2, 1024 * 1024);

        let mk_img = |r: u8| -> ImageSource {
            let px_buf: Arc<[u8]> = Arc::from([r, 0, 0, 255].repeat(4 * 4));
            ImageSource::from_rgba(4, 4, px_buf)
        };

        win.draw_element(img(mk_img(10)).into_any_element(), &mut app);
        assert_eq!(win.lazy_image_cache_len(), 1);
        win.draw_element(img(mk_img(20)).into_any_element(), &mut app);
        assert_eq!(win.lazy_image_cache_len(), 2);
        win.draw_element(img(mk_img(30)).into_any_element(), &mut app);
        assert_eq!(win.lazy_image_cache_len(), 2);
        assert!(
            win.pending_image_eviction_count() >= 1,
            "evicting LRU image must queue GPU unregister"
        );

        // Lifecycle close-request veto and allow.
        let allow_close = Rc::new(Cell::new(false));
        let allow_flag = Rc::clone(&allow_close);
        win.on_close_requested(move |_, _| allow_flag.get());
        assert!(!win.should_close(&mut app));
        allow_close.set(true);
        assert!(win.should_close(&mut app));

        // Window bounds round-trip through PlatformServices.
        win.set_window_bounds(120, 80, 640, 480, &app);
        assert_eq!(win.window_bounds(&app), Some((120, 80, 640, 480)));

        // Debug overlay adds hitbox/a11y outline quads.
        win.set_debug_overlay(false);
        win.draw_element(
            div()
                .w(px(80.0))
                .h(px(30.0))
                .a11y_role(AccessibilityRole::Button)
                .a11y_name("Inspect Me")
                .into_any_element(),
            &mut app,
        );
        let normal_quads = win.scene().quads().len();
        win.set_debug_overlay(true);
        win.draw_element(
            div()
                .w(px(80.0))
                .h(px(30.0))
                .a11y_role(AccessibilityRole::Button)
                .a11y_name("Inspect Me")
                .into_any_element(),
            &mut app,
        );
        assert!(win.scene().quads().len() > normal_quads);
    }

    #[cfg(any(feature = "image-png", feature = "images"))]
    #[test]
    fn decode_encoded_bytes_handles_png() {
        let pixels = vec![10, 20, 30, 255, 40, 50, 60, 128];
        let png = gedk_platform::encode_rgba_png(2, 1, &pixels).expect("encode png");
        let (w, h, decoded) = decode_encoded_bytes(&png).expect("decode png");
        assert_eq!((w, h), (2, 1));
        assert_eq!(decoded, pixels);
    }

    #[cfg(feature = "images")]
    #[test]
    fn decode_encoded_bytes_handles_png_and_dib_ico() {
        // 1) PNG-embedded ICO entry.
        let pixels = vec![200, 100, 50, 255];
        let png = gedk_platform::encode_rgba_png(1, 1, &pixels).expect("encode png");
        let mut png_ico = Vec::new();
        png_ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]); // ICONDIR: type=1, count=1
        png_ico.extend_from_slice(&[1, 1, 0, 0, 1, 0, 32, 0]); // 1x1, 32bpp
        png_ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        png_ico.extend_from_slice(&(22u32).to_le_bytes()); // offset = 6 + 16
        png_ico.extend_from_slice(&png);
        let (w, h, decoded) = decode_encoded_bytes(&png_ico).expect("decode png-in-ico");
        assert_eq!((w, h), (1, 1));
        assert_eq!(decoded, pixels);

        // 2) DIB-embedded 2x1 32bpp BGRA ICO entry (bottom-up, doubled height = 2).
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&2i32.to_le_bytes()); // biWidth = 2
        dib.extend_from_slice(&2i32.to_le_bytes()); // biHeight = 2 * 1 (XOR + AND)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
        dib.extend_from_slice(&8u32.to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&[0u8; 16]); // pels/clr fields
        // XOR pixels in BGRA: pixel 0 = (R=10,G=20,B=30,A=255), pixel 1 = (R=40,G=50,B=60,A=200)
        dib.extend_from_slice(&[30, 20, 10, 255, 60, 50, 40, 200]);
        // 1-bpp AND mask (padded to 4 bytes per row)
        dib.extend_from_slice(&[0u8; 4]);

        let mut dib_ico = Vec::new();
        dib_ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
        dib_ico.extend_from_slice(&[2, 1, 0, 0, 1, 0, 32, 0]);
        dib_ico.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        dib_ico.extend_from_slice(&(22u32).to_le_bytes());
        dib_ico.extend_from_slice(&dib);
        let (w, h, decoded) = decode_encoded_bytes(&dib_ico).expect("decode dib-in-ico");
        assert_eq!((w, h), (2, 1));
        assert_eq!(decoded, vec![10, 20, 30, 255, 40, 50, 60, 200]);
    }

    #[test]
    fn touch_tap_clicks_touch_drag_scrolls_and_insets_update_window() {
        use crate::elements::div;
        use crate::scroll::ScrollHandle;
        use crate::style::Styled;
        use std::cell::Cell;

        struct TouchView {
            clicks: Rc<Cell<u32>>,
            scroll: ScrollHandle,
        }

        impl Render for TouchView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut crate::Context<Self>,
            ) -> impl IntoElement {
                let clicks = Rc::clone(&self.clicks);
                div()
                    .id("touch-scroll")
                    .w(px(200.0))
                    .h(px(200.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(div().id("touch-btn").w(px(200.0)).h(px(600.0)).on_click(
                        move |_, _, _| {
                            clicks.set(clicks.get() + 1);
                        },
                    ))
            }
        }

        let clicks = Rc::new(Cell::new(0));
        let scroll = ScrollHandle::new();
        let mut app = App::new();
        let root = app.new_entity(|_| TouchView {
            clicks: Rc::clone(&clicks),
            scroll: scroll.clone(),
        });
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(200.0), px(200.0)), 2.0);
        win.draw(&root, &mut app);

        // Insets update cleanly and mark dirty.
        let safe = WindowInsets::new(48.0, 0.0, 34.0, 0.0);
        let kb = WindowInsets::new(0.0, 0.0, 260.0, 0.0);
        win.handle_platform_event(
            &PlatformEvent::InsetsChanged {
                window_id: WindowId::PRIMARY,
                safe_area_insets: safe,
                keyboard_insets: kb,
            },
            &mut app,
        );
        assert_eq!(win.safe_area_insets(), safe);
        assert_eq!(win.keyboard_insets(), kb);
        assert!(win.needs_redraw(&app));

        // Single-finger tap synthesizes a click.
        win.handle_platform_event(
            &PlatformEvent::TouchStart {
                window_id: WindowId::PRIMARY,
                touch_id: 1,
                x: 50.0,
                y: 50.0,
                pressure: 1.0,
                double_tap: false,
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::TouchEnd {
                window_id: WindowId::PRIMARY,
                touch_id: 1,
                x: 51.0,
                y: 51.0,
            },
            &mut app,
        );
        assert_eq!(clicks.get(), 1);

        // Single-finger drag past slop scrolls naturally and suppresses click.
        win.handle_platform_event(
            &PlatformEvent::TouchStart {
                window_id: WindowId::PRIMARY,
                touch_id: 2,
                x: 50.0,
                y: 120.0,
                pressure: 1.0,
                double_tap: false,
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::TouchMove {
                window_id: WindowId::PRIMARY,
                touch_id: 2,
                x: 50.0,
                y: 80.0,
                delta_x: 0.0,
                delta_y: -40.0,
                pressure: 1.0,
            },
            &mut app,
        );
        win.handle_platform_event(
            &PlatformEvent::TouchEnd {
                window_id: WindowId::PRIMARY,
                touch_id: 2,
                x: 50.0,
                y: 80.0,
            },
            &mut app,
        );
        assert_eq!(clicks.get(), 1, "touch scroll drag must not fire click");
        assert!(
            scroll.offset().y.0 > 30.0,
            "dragging finger up must scroll content down, got {}",
            scroll.offset().y.0
        );
    }
}
