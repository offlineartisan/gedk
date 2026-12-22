//! macOS desktop integration: displays, cursors, icons, clipboard, URLs, appearance,
//! accessibility preferences, mouse modes, and display sleep inhibition.
use super::MacOSBackend;
use super::coords;
use crate::*;
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSAppearanceNameDarkAqua, NSApplication, NSBitmapFormat, NSBitmapImageRep, NSColor,
    NSColorSpace, NSCursor, NSDeviceRGBColorSpace, NSImage, NSPasteboard, NSPasteboardTypeString,
    NSScreen, NSWorkspace,
};
use objc2_core_foundation::{CFString, CGPoint, CGSize};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGDisplayBounds, CGDisplayCopyDisplayMode,
    CGDisplayMode, CGDisplayScreenSize, CGMainDisplayID, CGWarpMouseCursorPosition,
};
use objc2_foundation::{NSArray, NSPoint, NSSize, NSString, NSURL, NSUserDefaults};
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

/// Returns the height of macOS's primary display in AppKit points.
pub(super) fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    let screens = NSScreen::screens(mtm);
    if !screens.is_empty() {
        let h = screens.objectAtIndex(0).frame().size.height;
        if h > 0.0 && h.is_finite() {
            return h;
        }
    }
    let cg_h = CGDisplayBounds(CGMainDisplayID()).size.height;
    if cg_h > 0.0 && cg_h.is_finite() {
        cg_h
    } else {
        1080.0
    }
}

/// Extracts the `CGDirectDisplayID` for an `NSScreen` via `deviceDescription[@"NSScreenNumber"]`.
pub(super) fn screen_display_id(screen: &NSScreen) -> u32 {
    let key = NSString::from_str("NSScreenNumber");
    let desc = screen.deviceDescription();
    if let Some(val) = desc.objectForKey(&key) {
        let id: u32 = unsafe { msg_send![&*val, unsignedIntValue] };
        if id != 0 {
            return id;
        }
    }
    CGMainDisplayID()
}

pub(super) fn system_appearance(mtm: MainThreadMarker) -> Appearance {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str("AppleInterfaceStyle");
    if let Some(style) = defaults.stringForKey(&key)
        && style.to_string().eq_ignore_ascii_case("dark")
    {
        return Appearance::Dark;
    }
    let app = NSApplication::sharedApplication(mtm);
    let effective = app.effectiveAppearance();
    let dark_name = unsafe { NSAppearanceNameDarkAqua };
    let names = NSArray::from_slice(&[dark_name]);
    if effective
        .bestMatchFromAppearancesWithNames(&names)
        .is_some()
    {
        // Distinguish explicit DarkAqua vs fallback match by inspecting the effective name.
        if effective.name().to_string().contains("Dark") {
            return Appearance::Dark;
        }
    }
    Appearance::Light
}

pub(super) fn accent_color() -> Result<[f32; 4]> {
    let color = NSColor::controlAccentColor();
    let space = NSColorSpace::genericRGBColorSpace();
    let converted = color
        .colorUsingColorSpace(&space)
        .ok_or(PlatformError::Internal)?;
    let (mut r, mut g, mut b, mut a) = (0.0f64, 0.0f64, 0.0f64, 1.0f64);
    unsafe {
        converted.getRed_green_blue_alpha(&mut r, &mut g, &mut b, &mut a);
    }
    Ok([r as f32, g as f32, b as f32, a as f32])
}

pub(super) fn accessibility_preferences() -> AccessibilityPreferences {
    let workspace = NSWorkspace::sharedWorkspace();
    let high_contrast: bool =
        unsafe { msg_send![&*workspace, accessibilityDisplayShouldIncreaseContrast] };
    let reduce_motion: bool =
        unsafe { msg_send![&*workspace, accessibilityDisplayShouldReduceMotion] };
    let reduce_transparency: bool =
        unsafe { msg_send![&*workspace, accessibilityDisplayShouldReduceTransparency] };
    AccessibilityPreferences {
        high_contrast: Some(high_contrast),
        reduce_motion: Some(reduce_motion),
        reduce_transparency: Some(reduce_transparency),
    }
}

pub(super) fn rgba8_to_nsimage(
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<Retained<NSImage>> {
    crate::headless::validate_image(width, height, pixels)?;
    if width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(PlatformError::InvalidArgument("image too large".into()));
    }
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat::AlphaNonpremultiplied,
            (width as isize) * 4,
            32,
        )
    }
    .ok_or(PlatformError::Internal)?;
    let dst = rep.bitmapData();
    if dst.is_null() {
        return Err(PlatformError::Internal);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
    }
    let size = NSSize::new(width as f64, height as f64);
    let image = NSImage::initWithSize(NSImage::alloc(), size);
    image.addRepresentation(&rep);
    Ok(image)
}

pub(super) fn system_cursor(shape: CursorShape) -> Retained<NSCursor> {
    match shape {
        CursorShape::Arrow => NSCursor::arrowCursor(),
        CursorShape::IBeam => NSCursor::IBeamCursor(),
        CursorShape::PointingHand => NSCursor::pointingHandCursor(),
        CursorShape::Cross => NSCursor::crosshairCursor(),
        CursorShape::Wait | CursorShape::Busy => NSCursor::arrowCursor(),
        CursorShape::Drag => NSCursor::closedHandCursor(),
        CursorShape::CanDrop => NSCursor::dragCopyCursor(),
        CursorShape::Forbidden => NSCursor::operationNotAllowedCursor(),
        #[allow(deprecated)]
        CursorShape::VSize | CursorShape::VSplit => NSCursor::resizeUpDownCursor(),
        #[allow(deprecated)]
        CursorShape::HSize | CursorShape::HSplit => NSCursor::resizeLeftRightCursor(),
        CursorShape::BDiagSize | CursorShape::FDiagSize => NSCursor::crosshairCursor(),
        CursorShape::Move => NSCursor::openHandCursor(),
        CursorShape::Help => NSCursor::contextualMenuCursor(),
    }
}

/// Manages an IOKit `IOPMAssertion` that keeps the display awake while enabled.
pub(super) struct KeepScreenOn {
    assertion_id: Cell<u32>,
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithDescription(
        assertion_type: *const c_void,
        name: *const c_void,
        details: *const c_void,
        human_readable_reason: *const c_void,
        localization_bundle_path: *const c_void,
        timeout: f64,
        timeout_action: *const c_void,
        assertion_id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}

impl KeepScreenOn {
    pub fn new() -> Self {
        Self {
            assertion_id: Cell::new(0),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.assertion_id.get() != 0
    }

    pub fn set(&self, enabled: bool, app_name: &str) -> Result<()> {
        let prev = self.assertion_id.replace(0);
        if prev != 0 {
            unsafe {
                let _ = IOPMAssertionRelease(prev);
            }
        }
        if !enabled {
            return Ok(());
        }
        let assertion_type = CFString::from_str("PreventUserIdleDisplaySleep");
        let name = CFString::from_str(if app_name.is_empty() {
            "gedk"
        } else {
            app_name
        });
        let reason = CFString::from_str("Application requested keep_screen_on");
        let mut id = 0u32;
        let status = unsafe {
            IOPMAssertionCreateWithDescription(
                (&*assertion_type as *const CFString).cast(),
                (&*name as *const CFString).cast(),
                (&*reason as *const CFString).cast(),
                (&*reason as *const CFString).cast(),
                null(),
                0.0,
                null(),
                &mut id,
            )
        };
        if status != 0 {
            return Err(PlatformError::BackendUnavailable(format!(
                "IOPMAssertionCreateWithDescription failed ({status})"
            )));
        }
        self.assertion_id.set(id);
        Ok(())
    }
}

impl Drop for KeepScreenOn {
    fn drop(&mut self) {
        let id = self.assertion_id.replace(0);
        if id != 0 {
            unsafe {
                let _ = IOPMAssertionRelease(id);
            }
        }
    }
}

impl MacOSBackend {
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        let ns = NSString::from_str(text);
        let ok = unsafe { pb.setString_forType(&ns, NSPasteboardTypeString) };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Internal)
        }
    }

    pub fn has_clipboard(&self) -> bool {
        let pb = NSPasteboard::generalPasteboard();
        unsafe { pb.stringForType(NSPasteboardTypeString) }.is_some_and(|s| s.length() > 0)
    }

    pub fn clipboard(&self) -> Result<String> {
        let pb = NSPasteboard::generalPasteboard();
        Ok(unsafe { pb.stringForType(NSPasteboardTypeString) }
            .map(|s| s.to_string())
            .unwrap_or_default())
    }

    pub fn open_url(&self, uri: &str) -> Result<()> {
        if uri.is_empty() || uri.contains('\0') {
            return Err(PlatformError::InvalidArgument("invalid URI".into()));
        }
        let ns = NSString::from_str(uri);
        let url = NSURL::URLWithString(&ns)
            .filter(|u| u.scheme().is_some())
            .unwrap_or_else(|| NSURL::fileURLWithPath(&ns));
        let workspace = NSWorkspace::sharedWorkspace();
        if workspace.openURL(&url) {
            Ok(())
        } else {
            Err(PlatformError::BackendUnavailable(
                "NSWorkspace openURL failed".into(),
            ))
        }
    }

    pub fn set_cursor(&self, shape: CursorShape) -> Result<()> {
        self.shared.cursor_shape.set(shape);
        self.apply_current_cursor();
        Ok(())
    }

    pub(super) fn apply_current_cursor(&self) {
        let shape = self.shared.cursor_shape.get();
        let cursor = self
            .shared
            .custom_cursors
            .borrow()
            .get(&shape)
            .cloned()
            .unwrap_or_else(|| system_cursor(shape));
        cursor.set();
    }

    pub fn cursor(&self) -> CursorShape {
        self.shared.cursor_shape.get()
    }

    pub fn custom_cursor(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        pixels: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()> {
        crate::headless::validate_image(width, height, pixels)?;
        if width > 256
            || height > 256
            || !hotspot.0.is_finite()
            || !hotspot.1.is_finite()
            || hotspot.0 < 0.0
            || hotspot.1 < 0.0
            || hotspot.0 >= width as f32
            || hotspot.1 >= height as f32
        {
            return Err(PlatformError::InvalidArgument(
                "invalid cursor dimensions or hotspot".into(),
            ));
        }
        let image = rgba8_to_nsimage(width, height, pixels)?;
        let cursor = NSCursor::initWithImage_hotSpot(
            NSCursor::alloc(),
            &image,
            NSPoint::new(hotspot.0 as f64, hotspot.1 as f64),
        );
        self.shared
            .custom_cursors
            .borrow_mut()
            .insert(shape, cursor);
        if self.shared.cursor_shape.get() == shape {
            self.apply_current_cursor();
        }
        Ok(())
    }

    pub fn clear_cursor(&self, shape: CursorShape) -> Result<()> {
        self.shared.custom_cursors.borrow_mut().remove(&shape);
        if self.shared.cursor_shape.get() == shape {
            self.apply_current_cursor();
        }
        Ok(())
    }

    pub fn set_app_icon(&self, width: u32, height: u32, pixels: &[u8]) -> Result<()> {
        let image = rgba8_to_nsimage(width, height, pixels)?;
        let app = NSApplication::sharedApplication(self.mtm);
        unsafe {
            app.setApplicationIconImage(Some(&image));
        }
        Ok(())
    }

    pub fn set_window_icon(
        &self,
        id: WindowId,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<()> {
        let _ = self.window(id)?;
        crate::headless::validate_image(width, height, pixels)?;
        if id == WindowId::PRIMARY {
            self.set_app_icon(width, height, pixels)?;
        }
        Ok(())
    }

    pub fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        let prev = self.shared.mouse.replace(mode);
        let was_hidden = matches!(
            prev,
            MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
        );
        let now_hidden = matches!(
            mode,
            MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
        );
        if now_hidden != was_hidden {
            if now_hidden {
                NSCursor::hide();
            } else {
                NSCursor::unhide();
            }
        }
        let captured = mode == MouseMode::Captured;
        CGAssociateMouseAndMouseCursorPosition(!captured);
        if !now_hidden {
            self.apply_current_cursor();
        }
        Ok(())
    }

    pub fn mouse_mode(&self) -> MouseMode {
        self.shared.mouse.get()
    }

    pub fn warp(&self, id: WindowId, x: f32, y: f32) -> Result<()> {
        let w = self.window(id)?;
        let view_h = w.view.bounds().size.height;
        let view_pt = NSPoint::new(x as f64, view_h - y as f64);
        let screen_pt = if let Some(ns_win) = w.host_or_owned_window() {
            let win_pt = w.view.convertPoint_toView(view_pt, None);
            let rect = objc2_foundation::NSRect::new(win_pt, NSSize::new(0.0, 0.0));
            ns_win.convertRectToScreen(rect).origin
        } else {
            return Err(PlatformError::InvalidWindow(id.0));
        };
        let primary_h = primary_screen_height(self.mtm);
        let cg_pt = CGPoint::new(screen_pt.x, primary_h - screen_pt.y);
        CGWarpMouseCursorPosition(cg_pt);
        Ok(())
    }

    pub fn set_keep_on(&self, enabled: bool) -> Result<()> {
        self.keep_on.set(enabled, &self.app_id)
    }

    pub fn keep_on(&self) -> bool {
        self.keep_on.is_enabled()
    }

    pub fn preferences(&self) -> AccessibilityPreferences {
        accessibility_preferences()
    }

    pub fn appearance(&self) -> Appearance {
        system_appearance(self.mtm)
    }

    pub fn accent(&self) -> Result<[f32; 4]> {
        accent_color()
    }

    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let screens = NSScreen::screens(self.mtm);
        let primary_h = primary_screen_height(self.mtm);
        let mut out = Vec::with_capacity(screens.len());
        for i in 0..screens.len() {
            let screen = screens.objectAtIndex(i);
            let frame = screen.frame();
            let visible = screen.visibleFrame();
            let scale = (screen.backingScaleFactor() as f32).max(1.0);
            let display_id = screen_display_id(&screen);

            let phys_mm: CGSize = CGDisplayScreenSize(display_id);
            let dpi = if phys_mm.width > 0.0 && phys_mm.height > 0.0 {
                let diag_in =
                    ((phys_mm.width / 25.4).powi(2) + (phys_mm.height / 25.4).powi(2)).sqrt();
                let diag_px =
                    (frame.size.width.powi(2) + frame.size.height.powi(2)).sqrt() * scale as f64;
                if diag_in > 0.0 {
                    (diag_px / diag_in).ceil() as i32
                } else {
                    (72.0 * scale).round() as i32
                }
            } else {
                (72.0 * scale).round() as i32
            };

            let refresh_rate = {
                let mode = CGDisplayCopyDisplayMode(display_id);
                let hz = mode
                    .as_deref()
                    .map(|m| CGDisplayMode::refresh_rate(Some(m)) as f32)
                    .unwrap_or(0.0);
                if hz > 0.0 { hz } else { 60.0 }
            };

            out.push(DisplayInfo {
                id: DisplayId(i as i32),
                is_primary: i == 0,
                bounds: coords::screen_rect_to_top_left(
                    frame.origin.x,
                    frame.origin.y,
                    frame.size.width,
                    frame.size.height,
                    primary_h,
                ),
                usable_bounds: coords::screen_rect_to_top_left(
                    visible.origin.x,
                    visible.origin.y,
                    visible.size.width,
                    visible.size.height,
                    primary_h,
                ),
                dpi,
                scale,
                refresh_rate,
            });
        }
        if out.is_empty() {
            out.push(DisplayInfo {
                id: DisplayId(0),
                is_primary: true,
                bounds: Rect::new(0.0, 0.0, 1920.0, 1080.0),
                usable_bounds: Rect::new(0.0, 0.0, 1920.0, 1040.0),
                dpi: 72,
                scale: 1.0,
                refresh_rate: 60.0,
            });
        }
        Ok(out)
    }

    pub fn current_display(&self, id: WindowId) -> Result<DisplayId> {
        let w = self.window(id)?;
        let Some(screen) = w.host_or_owned_window().and_then(|win| win.screen()) else {
            return Ok(DisplayId(0));
        };
        let target_id = screen_display_id(&screen);
        let screens = NSScreen::screens(self.mtm);
        for i in 0..screens.len() {
            if screen_display_id(&screens.objectAtIndex(i)) == target_id {
                return Ok(DisplayId(i as i32));
            }
        }
        Ok(DisplayId(0))
    }
}
