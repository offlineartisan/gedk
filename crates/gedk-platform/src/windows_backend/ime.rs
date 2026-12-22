//! Per-window IMM32 context, UTF-16/scalar translation, and inline candidate placement.
use super::*;
use windows_sys::Win32::UI::Input::Ime::*;

pub(super) struct Ime {
    context: HIMC,
    pub active: Cell<bool>,
    pub composing: Cell<bool>,
    preedit: Cell<bool>,
    rect: Cell<Rect>,
}
impl Ime {
    pub fn new() -> Result<Self> {
        let context = unsafe { ImmCreateContext() };
        if context.is_null() {
            return Err(last_error());
        }
        Ok(Self {
            context,
            active: Cell::new(false),
            composing: Cell::new(false),
            preedit: Cell::new(false),
            rect: Cell::new(Rect::default()),
        })
    }
    pub fn attach(&self, hwnd: HWND) {
        unsafe {
            ImmAssociateContext(hwnd, null_mut());
        }
    }
    pub fn detach(&self, hwnd: HWND) {
        unsafe {
            ImmAssociateContext(hwnd, null_mut());
        }
    }
    pub fn set_active(&self, hwnd: HWND, active: bool) {
        if !active {
            unsafe {
                ImmNotifyIME(self.context, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            }
            self.composing.set(false);
        }
        self.active.set(active);
        unsafe {
            ImmAssociateContext(hwnd, if active { self.context } else { null_mut() });
        }
    }
    pub fn set_rect(&self, rect: Rect, scale: f32) {
        self.rect.set(rect);
        self.reposition(scale);
    }
    pub fn reposition(&self, scale: f32) {
        let r = self.rect.get();
        let area = RECT {
            left: (r.x * scale).round() as i32,
            top: (r.y * scale).round() as i32,
            right: ((r.x + r.width) * scale).round() as i32,
            bottom: ((r.y + r.height.max(1.)) * scale).round() as i32,
        };
        let point = POINT {
            x: area.left,
            y: area.bottom,
        };
        let comp = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: point,
            rcArea: area,
        };
        let candidate = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: point,
            rcArea: area,
        };
        unsafe {
            ImmSetCompositionWindow(self.context, &comp);
            ImmSetCandidateWindow(self.context, &candidate);
        }
    }
    fn string(&self, kind: u32) -> Vec<u16> {
        let bytes = unsafe { ImmGetCompositionStringW(self.context, kind, null_mut(), 0) };
        if bytes <= 0 {
            return Vec::new();
        }
        let mut result = vec![0u16; bytes as usize / 2];
        let read = unsafe {
            ImmGetCompositionStringW(self.context, kind, result.as_mut_ptr().cast(), bytes as u32)
        };
        result.truncate(read.max(0) as usize / 2);
        result
    }
    fn clear_preedit(&self, window: &NativeWindow) {
        if self.preedit.replace(false) {
            window.push(PlatformEvent::ImePreedit {
                window_id: window.id,
                text: String::new(),
                cursor_start: 0,
                cursor_end: 0,
            });
        }
    }
    pub fn cancel(&self, window: &NativeWindow) {
        if self.composing.replace(false) {
            unsafe {
                ImmNotifyIME(self.context, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            }
        }
        self.clear_preedit(window);
    }
    pub fn message(&self, window: &NativeWindow, msg: u32, lp: LPARAM) -> bool {
        if !self.active.get() {
            return false;
        }
        self.reposition(window.metrics().scale_factor);
        match msg {
            WM_IME_STARTCOMPOSITION => {
                self.composing.set(true);
            }
            WM_IME_ENDCOMPOSITION => {
                self.composing.set(false);
                self.clear_preedit(window);
            }
            WM_IME_COMPOSITION => {
                if lp as u32 & (GCS_COMPSTR | GCS_COMPATTR | GCS_CURSORPOS) != 0 {
                    let units = self.string(GCS_COMPSTR);
                    let text = String::from_utf16_lossy(&units);
                    let cursor = unsafe {
                        ImmGetCompositionStringW(self.context, GCS_CURSORPOS, null_mut(), 0)
                    }
                    .max(0) as usize;
                    let bytes = unsafe {
                        ImmGetCompositionStringW(self.context, GCS_COMPATTR, null_mut(), 0)
                    }
                    .max(0) as usize;
                    let mut attributes = vec![0u8; bytes];
                    if bytes > 0 {
                        unsafe {
                            ImmGetCompositionStringW(
                                self.context,
                                GCS_COMPATTR,
                                attributes.as_mut_ptr().cast(),
                                bytes as u32,
                            );
                        }
                    }
                    let target = |attr: &u8| {
                        *attr == ATTR_TARGET_CONVERTED as u8
                            || *attr == ATTR_TARGET_NOTCONVERTED as u8
                    };
                    let (start, end) = if let Some(start) = attributes.iter().position(target) {
                        let end = start
                            + attributes[start..]
                                .iter()
                                .take_while(|attr| target(attr))
                                .count();
                        (scalar_index(&units, start), scalar_index(&units, end))
                    } else {
                        let cursor = scalar_index(&units, cursor);
                        (cursor, cursor)
                    };
                    self.preedit.set(!text.is_empty());
                    window.push(PlatformEvent::ImePreedit {
                        window_id: window.id,
                        text,
                        cursor_start: start,
                        cursor_end: end,
                    });
                } else if lp == 0 {
                    self.clear_preedit(window);
                }
                if lp as u32 & GCS_RESULTSTR != 0 {
                    let text = String::from_utf16_lossy(&self.string(GCS_RESULTSTR));
                    self.clear_preedit(window);
                    if !text.is_empty() {
                        window.push(PlatformEvent::ImeCommit {
                            window_id: window.id,
                            text,
                        });
                    }
                }
            }
            // DefWindowProc must not synthesize a duplicate WM_CHAR after our commit.
            WM_IME_CHAR => {}
            _ => return false,
        }
        true
    }
}
impl Drop for Ime {
    fn drop(&mut self) {
        unsafe {
            ImmDestroyContext(self.context);
        }
    }
}

// Count complete scalars only, including when IMM reports an offset inside a pair.
fn scalar_index(units: &[u16], offset: usize) -> i32 {
    let mut used = 0;
    let mut count = 0;
    for scalar in char::decode_utf16(units.iter().copied()) {
        let width = scalar.map_or(1, char::len_utf16);
        if used + width > offset {
            break;
        }
        used += width;
        count += 1;
    }
    count
}
