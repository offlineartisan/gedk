//! Pure-Rust macOS coordinate flipping, UTF-16 IME cursor conversion, and window flag rules.
//!
//! Kept free of AppKit types so unit tests run on both Linux and macOS.
use crate::{PlatformError, Rect, Result, WindowFlags};

/// AppKit `NSWindowStyleMask` bit constants.
pub(crate) const STYLE_BORDERLESS: usize = 0;
pub(crate) const STYLE_TITLED: usize = 1 << 0;
pub(crate) const STYLE_CLOSABLE: usize = 1 << 1;
pub(crate) const STYLE_MINIATURIZABLE: usize = 1 << 2;
pub(crate) const STYLE_RESIZABLE: usize = 1 << 3;

/// Computes the AppKit `NSWindowStyleMask` bitmask from [`WindowFlags`].
pub(crate) const fn window_style_mask(flags: WindowFlags) -> usize {
    if flags.intersects(WindowFlags::POPUP.union(WindowFlags::BORDERLESS)) {
        STYLE_BORDERLESS
    } else {
        let mut mask = STYLE_TITLED | STYLE_CLOSABLE | STYLE_MINIATURIZABLE;
        if flags.contains(WindowFlags::RESIZABLE) {
            mask |= STYLE_RESIZABLE;
        }
        mask
    }
}

/// Validates that `flag` is a single known [`WindowFlags`] bit.
pub(crate) fn validate_flag(flag: WindowFlags) -> Result<()> {
    if flag.bits().count_ones() != 1 || !WindowFlags::all().contains(flag) {
        Err(PlatformError::InvalidArgument(
            "expected a single window flag".into(),
        ))
    } else {
        Ok(())
    }
}

/// Converts a bottom-left AppKit view-local point `(x, y)` into top-left logical coordinates
/// for a view of height `view_height`.
pub(crate) fn view_point_to_logical(x: f64, y: f64, view_height: f64) -> (f32, f32) {
    (x as f32, (view_height - y) as f32)
}

/// Converts a top-left logical IME caret rectangle inside a view of height `view_height` into
/// a bottom-left AppKit view-local `(x, y, width, height)` rectangle.
pub(crate) fn logical_rect_to_view_rect(rect: Rect, view_height: f64) -> (f64, f64, f64, f64) {
    let x = rect.x as f64;
    let w = (rect.width as f64).max(1.0);
    let h = (rect.height as f64).max(1.0);
    let y = view_height - (rect.y as f64) - h;
    (x, y, w, h)
}

/// Converts an AppKit bottom-left screen rectangle `(x, y, width, height)` into top-left logical
/// screen coordinates relative to the primary screen height `primary_screen_height`.
pub(crate) fn screen_rect_to_top_left(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    primary_screen_height: f64,
) -> Rect {
    Rect::new(
        x as f32,
        (primary_screen_height - (y + height)) as f32,
        width as f32,
        height as f32,
    )
}

/// Converts a top-left logical screen origin `(x, y)` for a window of `height` into AppKit's
/// bottom-left screen origin `(x, y)` relative to `primary_screen_height`.
pub(crate) fn top_left_origin_to_appkit(
    x: f64,
    y: f64,
    height: f64,
    primary_screen_height: f64,
) -> (f64, f64) {
    (x, primary_screen_height - (y + height))
}

/// Computes the top-left logical screen origin for a popup anchored at `anchor` inside a parent
/// whose content view has top-left logical screen origin `(parent_x, parent_y)`.
pub(crate) fn anchored_popup_top_left(parent_x: f64, parent_y: f64, anchor: Rect) -> (f64, f64) {
    (
        parent_x + anchor.x as f64,
        parent_y + anchor.y as f64 + anchor.height as f64,
    )
}

/// Converts a UTF-16 code-unit offset into `text` to a Unicode scalar index.
///
/// Negative offsets clamp to `0`, offsets past the end clamp to `text.chars().count()`, and an
/// offset inside a surrogate pair snaps to the start of that character — matching
/// `okit_ime::char_index_from_utf16_offset` and `tests/ime_preedit_cursor.rs`.
pub(crate) fn utf16_offset_to_scalar(text: &str, utf16_offset: isize) -> i32 {
    if text.is_empty() || utf16_offset <= 0 {
        return 0;
    }
    let target = utf16_offset as usize;
    let mut units = 0usize;
    let mut count = 0i32;
    for ch in text.chars() {
        units += ch.len_utf16();
        if units > target {
            return count;
        }
        count += 1;
    }
    count
}

/// Converts a `[utf16_start, utf16_end)` UTF-16 code-unit range (as reported by macOS
/// `NSTextInputClient::setMarkedText:selectedRange:replacementRange:`) into a clamped
/// `[cursor_start, cursor_end)` Unicode scalar range where `0 <= start <= end <= len`.
pub(crate) fn ime_range_from_utf16(text: &str, utf16_start: isize, utf16_end: isize) -> (i32, i32) {
    let start = utf16_offset_to_scalar(text, utf16_start);
    let end = utf16_offset_to_scalar(text, utf16_end).max(start);
    (start, end)
}

/// Converts a Cocoa `(location, length)` `NSRange` (where `NSNotFound == usize::MAX / isize::MAX`)
/// into a clamped `[cursor_start, cursor_end)` Unicode scalar range.
pub(crate) fn ime_range_from_nsrange(text: &str, location: usize, length: usize) -> (i32, i32) {
    if location == isize::MAX as usize || location == usize::MAX {
        return (0, 0);
    }
    let start = location.min(isize::MAX as usize) as isize;
    let end = location.saturating_add(length).min(isize::MAX as usize) as isize;
    ime_range_from_utf16(text, start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_style_masks_and_flag_validation() {
        assert_eq!(
            window_style_mask(WindowFlags::RESIZABLE),
            STYLE_TITLED | STYLE_CLOSABLE | STYLE_MINIATURIZABLE | STYLE_RESIZABLE
        );
        assert_eq!(
            window_style_mask(WindowFlags::empty()),
            STYLE_TITLED | STYLE_CLOSABLE | STYLE_MINIATURIZABLE
        );
        assert_eq!(window_style_mask(WindowFlags::BORDERLESS), STYLE_BORDERLESS);
        assert_eq!(
            window_style_mask(WindowFlags::POPUP | WindowFlags::NO_FOCUS),
            STYLE_BORDERLESS
        );
        assert_eq!(
            window_style_mask(WindowFlags::POPUP | WindowFlags::RESIZABLE),
            STYLE_BORDERLESS
        );
        assert_eq!(
            window_style_mask(WindowFlags::ALWAYS_ON_TOP | WindowFlags::TRANSPARENT),
            STYLE_TITLED | STYLE_CLOSABLE | STYLE_MINIATURIZABLE
        );

        for flag in [
            WindowFlags::RESIZABLE,
            WindowFlags::BORDERLESS,
            WindowFlags::POPUP,
            WindowFlags::NO_FOCUS,
            WindowFlags::ALWAYS_ON_TOP,
            WindowFlags::TRANSPARENT,
            WindowFlags::TRANSIENT,
        ] {
            assert!(validate_flag(flag).is_ok());
        }
        assert!(validate_flag(WindowFlags::empty()).is_err());
        assert!(validate_flag(WindowFlags::POPUP | WindowFlags::NO_FOCUS).is_err());
    }

    #[test]
    fn coordinate_flipping_between_appkit_and_top_left_logical() {
        // View-local bottom-left -> top-left logical.
        assert_eq!(view_point_to_logical(12.0, 300.0, 300.0), (12.0, 0.0));
        assert_eq!(view_point_to_logical(12.0, 0.0, 300.0), (12.0, 300.0));
        assert_eq!(view_point_to_logical(45.5, 100.0, 300.0), (45.5, 200.0));

        // Logical IME caret rect -> AppKit view-local bottom-left rect.
        assert_eq!(
            logical_rect_to_view_rect(Rect::new(20.0, 30.0, 2.0, 18.0), 400.0),
            (20.0, 352.0, 2.0, 18.0)
        );
        // Zero-sized rect clamps to 1x1.
        assert_eq!(
            logical_rect_to_view_rect(Rect::new(10.0, 0.0, 0.0, 0.0), 100.0),
            (10.0, 99.0, 1.0, 1.0)
        );

        // Screen rect flip (primary 1440x900).
        let primary_h = 900.0;
        assert_eq!(
            screen_rect_to_top_left(0.0, 0.0, 1440.0, 900.0, primary_h),
            Rect::new(0.0, 0.0, 1440.0, 900.0)
        );
        // Menu bar of 25pt at top + dock of 70pt at bottom -> visibleFrame y=70, h=805.
        assert_eq!(
            screen_rect_to_top_left(0.0, 70.0, 1440.0, 805.0, primary_h),
            Rect::new(0.0, 25.0, 1440.0, 805.0)
        );

        // Round-trip top-left <-> AppKit bottom-left window origin.
        let appkit = top_left_origin_to_appkit(120.0, 80.0, 360.0, primary_h);
        assert_eq!(appkit, (120.0, 460.0));
        let back = screen_rect_to_top_left(appkit.0, appkit.1, 480.0, 360.0, primary_h);
        assert_eq!(back, Rect::new(120.0, 80.0, 480.0, 360.0));

        // Popup anchored below anchor rect inside parent.
        assert_eq!(
            anchored_popup_top_left(100.0, 200.0, Rect::new(16.0, 24.0, 80.0, 24.0)),
            (116.0, 248.0)
        );
    }

    #[test]
    fn ime_utf16_to_unicode_scalar_conversion() {
        assert_eq!(ime_range_from_utf16("日本語", 1, 3), (1, 3));
        assert_eq!(ime_range_from_utf16("abc", 2, 2), (2, 2));
        assert_eq!(ime_range_from_utf16("", 0, 0), (0, 0));

        // "a😀b😀c": UTF-16 units a=0, 😀=1..3, b=3, 😀=4..6, c=6.
        let text = "a😀b😀c";
        assert_eq!(ime_range_from_utf16(text, 3, 3), (2, 2));
        assert_eq!(ime_range_from_utf16(text, 1, 3), (1, 2));
        assert_eq!(ime_range_from_utf16(text, 4, 7), (3, 5));
        assert_eq!(ime_range_from_utf16(text, 7, 7), (5, 5));
        // Offsets inside surrogate pairs snap to character start.
        assert_eq!(ime_range_from_utf16(text, 2, 5), (1, 3));

        // Clamping & NSNotFound handling.
        assert_eq!(ime_range_from_utf16("😀😀", 0, 99), (0, 2));
        assert_eq!(ime_range_from_utf16("😀😀", 99, 99), (2, 2));
        assert_eq!(ime_range_from_utf16("😀😀", -1, -1), (0, 0));
        assert_eq!(ime_range_from_utf16("😀😀", 4, 2), (2, 2));
        assert_eq!(
            ime_range_from_nsrange("😀😀", isize::MAX as usize, 0),
            (0, 0)
        );
        assert_eq!(ime_range_from_nsrange(text, 1, 2), (1, 2));
    }
}
