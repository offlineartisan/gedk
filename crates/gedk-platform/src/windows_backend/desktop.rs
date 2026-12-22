use super::*;
use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmGetColorizationColor};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Shell::ShellExecuteW;

struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
impl WindowsBackend {
    pub fn set_default_icon(&self, width: u32, height: u32, pixels: &[u8]) -> Result<()> {
        crate::headless::validate_image(width, height, pixels)?;
        *self.default_icon.borrow_mut() = Some((width, height, pixels.to_vec()));
        Ok(())
    }
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        let owner = self
            .ids()
            .first()
            .map(|&id| self.hwnd(id))
            .transpose()?
            .unwrap_or(null_mut());
        checked(unsafe { OpenClipboard(owner) })?;
        let _clipboard = Clipboard;
        let data = wide(text);
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len() * 2) };
        if memory.is_null() {
            return Err(last_error());
        }
        let target = unsafe { GlobalLock(memory) }.cast::<u16>();
        if target.is_null() {
            unsafe {
                GlobalFree(memory);
            }
            return Err(last_error());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
            GlobalUnlock(memory);
        }
        if unsafe { EmptyClipboard() } == 0 || unsafe { SetClipboardData(13, memory) }.is_null() {
            unsafe {
                GlobalFree(memory);
            }
            return Err(last_error());
        }
        Ok(())
    }
    pub fn has_clipboard(&self) -> bool {
        unsafe { IsClipboardFormatAvailable(13) != 0 }
    }
    pub fn clipboard(&self) -> Result<String> {
        if !self.has_clipboard() {
            return Ok(String::new());
        }
        checked(unsafe { OpenClipboard(null_mut()) })?;
        let _clipboard = Clipboard;
        let data = unsafe { GetClipboardData(13) };
        if data.is_null() {
            return Err(last_error());
        }
        let bytes = unsafe { GlobalSize(data) };
        let units = unsafe { GlobalLock(data) }.cast::<u16>();
        if units.is_null() {
            return Err(last_error());
        }
        let slice = unsafe { std::slice::from_raw_parts(units, bytes / 2) };
        let len = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..len]);
        unsafe {
            GlobalUnlock(data);
        }
        Ok(text)
    }
    pub fn open_url(&self, uri: &str) -> Result<()> {
        if uri.is_empty() || uri.contains('\0') {
            return Err(PlatformError::InvalidArgument("invalid URI".into()));
        }
        let result = unsafe {
            ShellExecuteW(
                null_mut(),
                wide("open").as_ptr(),
                wide(uri).as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        } as usize;
        if result <= 32 {
            return Err(PlatformError::BackendUnavailable(format!(
                "ShellExecuteW: {result}"
            )));
        }
        Ok(())
    }
    pub fn set_cursor(&self, shape: CursorShape) -> Result<()> {
        let custom = self.custom_cursors.borrow().get(&shape).copied();
        let cursor = custom.unwrap_or_else(|| unsafe {
            LoadCursorW(
                null_mut(),
                match shape {
                    CursorShape::Arrow => IDC_ARROW,
                    CursorShape::IBeam => IDC_IBEAM,
                    CursorShape::PointingHand => IDC_HAND,
                    CursorShape::CanDrop => IDC_ARROW,
                    CursorShape::Cross => IDC_CROSS,
                    CursorShape::Wait => IDC_WAIT,
                    CursorShape::Busy => IDC_APPSTARTING,
                    CursorShape::Drag | CursorShape::Move => IDC_SIZEALL,
                    CursorShape::Forbidden => IDC_NO,
                    CursorShape::VSize | CursorShape::VSplit => IDC_SIZENS,
                    CursorShape::HSize | CursorShape::HSplit => IDC_SIZEWE,
                    CursorShape::BDiagSize => IDC_SIZENESW,
                    CursorShape::FDiagSize => IDC_SIZENWSE,
                    CursorShape::Help => IDC_HELP,
                },
            )
        });
        if cursor.is_null() {
            return Err(last_error());
        }
        self.shared.cursor.set(cursor);
        self.cursor_shape.set(shape);
        unsafe {
            SetCursor(
                if matches!(
                    self.shared.mouse.get(),
                    MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
                ) {
                    null_mut()
                } else {
                    cursor
                },
            );
        }
        Ok(())
    }
    pub fn cursor(&self) -> CursorShape {
        self.cursor_shape.get()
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
            || hotspot.0 < 0.
            || hotspot.1 < 0.
            || hotspot.0 >= width as f32
            || hotspot.1 >= height as f32
        {
            return Err(PlatformError::InvalidArgument(
                "invalid cursor dimensions or hotspot".into(),
            ));
        }
        let icon = image(width, height, pixels, Some(hotspot))?;
        let old = self.custom_cursors.borrow_mut().insert(shape, icon);
        if self.cursor_shape.get() == shape {
            self.set_cursor(shape)?;
        }
        if let Some(old) = old {
            unsafe {
                DestroyCursor(old);
            }
        }
        Ok(())
    }
    pub fn clear_cursor(&self, shape: CursorShape) -> Result<()> {
        let old = self.custom_cursors.borrow_mut().remove(&shape);
        if self.cursor_shape.get() == shape {
            self.set_cursor(shape)?;
        }
        if let Some(old) = old {
            unsafe {
                DestroyCursor(old);
            }
        }
        Ok(())
    }
    pub fn set_icon(&self, id: WindowId, width: u32, height: u32, pixels: &[u8]) -> Result<()> {
        let window = self.window(id)?;
        let icon = image(width, height, pixels, None)?;
        unsafe {
            SendMessageW(
                window.hwnd.get(),
                WM_SETICON,
                ICON_BIG as usize,
                icon as isize,
            );
            SendMessageW(
                window.hwnd.get(),
                WM_SETICON,
                ICON_SMALL as usize,
                icon as isize,
            );
        }
        let old = window.icon.replace(icon);
        if !old.is_null() {
            unsafe {
                DestroyIcon(old);
            }
        }
        Ok(())
    }
    pub fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        self.shared.mouse.set(mode);
        if matches!(
            mode,
            MouseMode::Captured | MouseMode::Confined | MouseMode::ConfinedHidden
        ) {
            let hwnd = unsafe { GetFocus() };
            if !hwnd.is_null() {
                let mut rect = RECT::default();
                unsafe {
                    GetClientRect(hwnd, &mut rect);
                    MapWindowPoints(hwnd, null_mut(), (&mut rect as *mut RECT).cast(), 2);
                }
                checked(unsafe { ClipCursor(&rect) })?;
            }
        } else {
            checked(unsafe { ClipCursor(null()) })?;
        }
        self.set_cursor(self.cursor_shape.get())
    }
    pub fn mouse_mode(&self) -> MouseMode {
        self.shared.mouse.get()
    }
    pub fn warp(&self, id: WindowId, x: f32, y: f32) -> Result<()> {
        let w = self.window(id)?;
        let s = w.metrics().scale_factor;
        let mut p = POINT {
            x: (x * s).round() as i32,
            y: (y * s).round() as i32,
        };
        unsafe {
            ClientToScreen(w.hwnd.get(), &mut p);
        }
        checked(unsafe { SetCursorPos(p.x, p.y) })
    }
    pub fn set_keep_on(&self, enabled: bool) -> Result<()> {
        let result = unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | if enabled { ES_DISPLAY_REQUIRED } else { 0 })
        };
        if result == 0 {
            return Err(last_error());
        }
        self.keep_on.set(enabled);
        Ok(())
    }
    pub fn keep_on(&self) -> bool {
        self.keep_on.get()
    }
    pub fn preferences(&self) -> AccessibilityPreferences {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let high_contrast = if unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&mut contrast as *mut HIGHCONTRASTW).cast(),
                0,
            )
        } != 0
        {
            Some(contrast.dwFlags & HCF_HIGHCONTRASTON != 0)
        } else {
            None
        };
        let mut animation = 1i32;
        let reduce_motion = if unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut animation as *mut i32).cast(),
                0,
            )
        } != 0
        {
            Some(animation == 0)
        } else {
            None
        };
        AccessibilityPreferences {
            high_contrast,
            reduce_motion,
            reduce_transparency: registry_dword(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                "EnableTransparency",
            )
            .map(|v| v == 0),
        }
    }
    pub fn appearance(&self) -> Appearance {
        system_appearance()
    }
    pub fn accent(&self) -> Result<[f32; 4]> {
        let mut color = 0;
        let mut opaque = 0;
        if unsafe { DwmGetColorizationColor(&mut color, &mut opaque) } < 0 {
            return Err(last_error());
        }
        Ok([
            ((color >> 16) & 255) as f32 / 255.,
            ((color >> 8) & 255) as f32 / 255.,
            (color & 255) as f32 / 255.,
            if opaque != 0 {
                1.
            } else {
                (color >> 24) as f32 / 255.
            },
        ])
    }
    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        monitors()?
            .into_iter()
            .enumerate()
            .map(|(index, monitor)| {
                let mut info = MONITORINFOEXW::default();
                info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
                checked(unsafe {
                    GetMonitorInfoW(monitor, (&mut info as *mut MONITORINFOEXW).cast())
                })?;
                let (mut x, mut y) = (96, 96);
                unsafe {
                    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
                }
                let mut mode = DEVMODEW {
                    dmSize: size_of::<DEVMODEW>() as u16,
                    ..Default::default()
                };
                unsafe {
                    EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode);
                }
                let rect = |r: RECT| {
                    Rect::new(
                        r.left as f32,
                        r.top as f32,
                        (r.right - r.left) as f32,
                        (r.bottom - r.top) as f32,
                    )
                };
                Ok(DisplayInfo {
                    id: DisplayId(index as i32),
                    is_primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                    bounds: rect(info.monitorInfo.rcMonitor),
                    usable_bounds: rect(info.monitorInfo.rcWork),
                    dpi: x as i32,
                    scale: x as f32 / 96.,
                    refresh_rate: mode.dmDisplayFrequency as f32,
                })
            })
            .collect()
    }
    pub fn current_display(&self, id: WindowId) -> Result<DisplayId> {
        let monitor = unsafe { MonitorFromWindow(self.hwnd(id)?, MONITOR_DEFAULTTONEAREST) };
        monitors()?
            .iter()
            .position(|&m| m == monitor)
            .map(|i| DisplayId(i as i32))
            .ok_or(PlatformError::Internal)
    }
    pub(super) fn transparency(&self, id: WindowId, enabled: bool) -> Result<()> {
        let margins = windows_sys::Win32::UI::Controls::MARGINS {
            cxLeftWidth: if enabled { -1 } else { 0 },
            ..Default::default()
        };
        if unsafe { DwmExtendFrameIntoClientArea(self.hwnd(id)?, &margins) } < 0 {
            return Err(last_error());
        }
        Ok(())
    }
}
fn registry_dword(key: &str, value: &str) -> Option<u32> {
    let mut result = 0u32;
    let mut size = 4;
    (unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut result as *mut u32).cast(),
            &mut size,
        )
    } == ERROR_SUCCESS)
        .then_some(result)
}
fn monitors() -> Result<Vec<HMONITOR>> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        unsafe { &mut *(data as *mut Vec<HMONITOR>) }.push(monitor);
        1
    }
    let mut monitors = Vec::<HMONITOR>::new();
    checked(unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect),
            (&mut monitors as *mut Vec<HMONITOR>) as isize,
        )
    })?;
    Ok(monitors)
}
fn image(width: u32, height: u32, pixels: &[u8], hotspot: Option<(f32, f32)>) -> Result<HICON> {
    crate::headless::validate_image(width, height, pixels)?;
    if width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(PlatformError::InvalidArgument("image too large".into()));
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = null_mut();
    let bitmap =
        unsafe { CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if bitmap.is_null() {
        return Err(last_error());
    }
    let target = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), pixels.len()) };
    for (p, q) in pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(target.as_chunks_mut::<4>().0.iter_mut())
    {
        let alpha = p[3] as u16;
        q.copy_from_slice(&[
            ((p[2] as u16 * alpha + 127) / 255) as u8,
            ((p[1] as u16 * alpha + 127) / 255) as u8,
            ((p[0] as u16 * alpha + 127) / 255) as u8,
            p[3],
        ]);
    }
    let mask_bits = vec![0u8; (width as usize).div_ceil(16) * 2 * height as usize];
    let mask =
        unsafe { CreateBitmap(width as i32, height as i32, 1, 1, mask_bits.as_ptr().cast()) };
    if mask.is_null() {
        unsafe {
            DeleteObject(bitmap);
        }
        return Err(last_error());
    }
    let icon_info = ICONINFO {
        fIcon: i32::from(hotspot.is_none()),
        xHotspot: hotspot.map_or(0, |p| p.0 as u32),
        yHotspot: hotspot.map_or(0, |p| p.1 as u32),
        hbmMask: mask,
        hbmColor: bitmap,
    };
    let icon = unsafe { CreateIconIndirect(&icon_info) };
    unsafe {
        DeleteObject(bitmap);
        DeleteObject(mask);
    }
    if icon.is_null() {
        Err(last_error())
    } else {
        Ok(icon)
    }
}

pub(super) fn system_appearance() -> Appearance {
    match registry_dword(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "AppsUseLightTheme",
    ) {
        Some(0) => Appearance::Dark,
        Some(_) => Appearance::Light,
        None => Appearance::Unknown,
    }
}
