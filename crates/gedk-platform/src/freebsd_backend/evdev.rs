//! FreeBSD `/dev/input/event*` evdev input reader paired with the pure-Rust XKB (`kbvm`) engine.

use std::collections::HashSet;
use std::ffi::{c_int, c_ulong, c_void};
use std::fs::OpenOptions;
use std::mem::size_of;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

use super::scanout::{bsd_ioc, bsd_ior};
use crate::evdev_keys;
use crate::{KeyLocation, Modifiers};

const O_NONBLOCK: c_int = 0x0004;
const O_CLOEXEC: c_int = 0x0010_0000;
const IOC_OUT: c_ulong = 0x4000_0000;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

const SYN_REPORT: u16 = 0x00;
const SYN_DROPPED: u16 = 0x03;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;

const BTN_MISC: u16 = 0x100;
const BTN_LEFT: u16 = 0x110;
const BTN_EXTRA: u16 = 0x114;
const BTN_TRIGGER_HAPPY_END: u16 = 0x2ff;

// Evdev modifier scancodes (for tracking XKB depressed & locked masks).
const KEY_LEFTSHIFT: u32 = 42;
const KEY_RIGHTSHIFT: u32 = 54;
const KEY_LEFTCTRL: u32 = 29;
const KEY_RIGHTCTRL: u32 = 97;
const KEY_LEFTALT: u32 = 56;
const KEY_RIGHTALT: u32 = 100;
const KEY_LEFTMETA: u32 = 125;
const KEY_RIGHTMETA: u32 = 126;
const KEY_CAPSLOCK: u32 = 58;
const KEY_NUMLOCK: u32 = 69;

const XKB_MOD_SHIFT: u32 = 1 << 0;
#[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
const XKB_MOD_LOCK: u32 = 1 << 1;
const XKB_MOD_CONTROL: u32 = 1 << 2;
const XKB_MOD_MOD1: u32 = 1 << 3;
#[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
const XKB_MOD_MOD2: u32 = 1 << 4;
const XKB_MOD_MOD4: u32 = 1 << 6;

const fn eviocgbit(ev: u8, len: usize) -> c_ulong {
    bsd_ioc(IOC_OUT, b'E', 0x20 + ev, len)
}

const fn eviocgabs(abs: u8) -> c_ulong {
    bsd_ior::<InputAbsInfo>(b'E', 0x40 + abs)
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

unsafe extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
}

pub(super) enum RawInput {
    Key {
        keycode: u32,
        physical_keycode: u32,
        unicode: Option<char>,
        location: KeyLocation,
        pressed: bool,
        echo: bool,
        modifiers: Modifiers,
        text: Option<String>,
    },
    PointerMotion {
        abs_x: Option<f32>,
        abs_y: Option<f32>,
        rel_dx: f32,
        rel_dy: f32,
    },
    PointerButton {
        button: u32,
        pressed: bool,
    },
    PointerScroll {
        delta_x: f32,
        delta_y: f32,
    },
}

fn scale_abs(value: i32, min: i32, max: i32, extent: u32) -> f32 {
    let span = (max - min).max(1) as f32;
    let norm = ((value - min) as f32 / span).clamp(0.0, 1.0);
    norm * extent.saturating_sub(1) as f32
}

struct EvdevDevice {
    fd: OwnedFd,
    abs_x: Option<(i32, i32)>,
    abs_y: Option<(i32, i32)>,
    initial_abs: Option<(i32, i32)>,
    pending_rel_x: i32,
    pending_rel_y: i32,
    pending_abs_x: Option<i32>,
    pending_abs_y: Option<i32>,
    pending_buttons: Vec<(u32, bool)>,
    pending_scroll_x: i32,
    pending_scroll_y: i32,
}

impl EvdevDevice {
    fn clear_pending(&mut self) {
        self.pending_rel_x = 0;
        self.pending_rel_y = 0;
        self.pending_abs_x = None;
        self.pending_abs_y = None;
        self.pending_buttons.clear();
        self.pending_scroll_x = 0;
        self.pending_scroll_y = 0;
    }

    fn flush_syn_report(&mut self, screen_w: u32, screen_h: u32, out: &mut Vec<RawInput>) {
        let abs_x = self.pending_abs_x.take().and_then(|v| {
            let (min, max) = self.abs_x?;
            Some(scale_abs(v, min, max, screen_w))
        });
        let abs_y = self.pending_abs_y.take().and_then(|v| {
            let (min, max) = self.abs_y?;
            Some(scale_abs(v, min, max, screen_h))
        });
        let rel_dx = self.pending_rel_x as f32;
        let rel_dy = self.pending_rel_y as f32;
        self.pending_rel_x = 0;
        self.pending_rel_y = 0;
        if abs_x.is_some() || abs_y.is_some() || rel_dx != 0.0 || rel_dy != 0.0 {
            out.push(RawInput::PointerMotion {
                abs_x,
                abs_y,
                rel_dx,
                rel_dy,
            });
        }
        for (button, pressed) in self.pending_buttons.drain(..) {
            out.push(RawInput::PointerButton { button, pressed });
        }
        let scroll_x = self.pending_scroll_x;
        let scroll_y = self.pending_scroll_y;
        self.pending_scroll_x = 0;
        self.pending_scroll_y = 0;
        if scroll_x != 0 || scroll_y != 0 {
            out.push(RawInput::PointerScroll {
                delta_x: scroll_x as f32,
                delta_y: scroll_y as f32,
            });
        }
    }
}

struct KeyboardTranslator {
    #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
    keymap: Option<crate::xkb::Keymap>,
    #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
    keymap_loaded: bool,
    #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
    state: crate::xkb::State,
    pressed_mods: HashSet<u32>,
    caps_lock: bool,
    num_lock: bool,
}

#[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
struct QuietDiagnostics;

#[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
impl kbvm::xkb::diagnostic::DiagnosticHandler for QuietDiagnostics {
    fn handle(&mut self, _diag: kbvm::xkb::diagnostic::Diagnostic) {}
}

impl KeyboardTranslator {
    fn new() -> Self {
        Self {
            #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
            keymap: None,
            #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
            keymap_loaded: false,
            #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
            state: crate::xkb::State::default(),
            pressed_mods: HashSet::new(),
            caps_lock: false,
            num_lock: false,
        }
    }

    #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
    fn ensure_keymap(&mut self) {
        if !self.keymap_loaded {
            self.keymap = load_xkb_keymap();
            self.keymap_loaded = true;
        }
    }

    fn depressed_xkb_mask(&self) -> u32 {
        let mut mask = 0u32;
        if self.pressed_mods.contains(&KEY_LEFTSHIFT) || self.pressed_mods.contains(&KEY_RIGHTSHIFT)
        {
            mask |= XKB_MOD_SHIFT;
        }
        if self.pressed_mods.contains(&KEY_LEFTCTRL) || self.pressed_mods.contains(&KEY_RIGHTCTRL) {
            mask |= XKB_MOD_CONTROL;
        }
        if self.pressed_mods.contains(&KEY_LEFTALT) || self.pressed_mods.contains(&KEY_RIGHTALT) {
            mask |= XKB_MOD_MOD1;
        }
        if self.pressed_mods.contains(&KEY_LEFTMETA) || self.pressed_mods.contains(&KEY_RIGHTMETA) {
            mask |= XKB_MOD_MOD4;
        }
        mask
    }

    #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
    fn locked_xkb_mask(&self) -> u32 {
        let mut mask = 0u32;
        if self.caps_lock {
            mask |= XKB_MOD_LOCK;
        }
        if self.num_lock {
            mask |= XKB_MOD_MOD2;
        }
        mask
    }

    fn modifiers(&self) -> Modifiers {
        evdev_keys::modifiers_from_xkb_mask(self.depressed_xkb_mask())
    }

    fn update_modifier_state(&mut self, evdev: u32, pressed: bool, echo: bool) {
        match evdev {
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT | KEY_LEFTCTRL | KEY_RIGHTCTRL | KEY_LEFTALT
            | KEY_RIGHTALT | KEY_LEFTMETA | KEY_RIGHTMETA => {
                if pressed {
                    self.pressed_mods.insert(evdev);
                } else {
                    self.pressed_mods.remove(&evdev);
                }
            }
            KEY_CAPSLOCK if pressed && !echo => {
                self.caps_lock = !self.caps_lock;
            }
            KEY_NUMLOCK if pressed && !echo => {
                self.num_lock = !self.num_lock;
            }
            _ => {}
        }
        #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
        self.state
            .update_mask(self.depressed_xkb_mask(), 0, self.locked_xkb_mask(), 0);
    }

    fn handle_key(&mut self, evdev: u32, pressed: bool, echo: bool) -> RawInput {
        #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
        self.ensure_keymap();
        self.update_modifier_state(evdev, pressed, echo);
        let physical_keycode = evdev_keys::physical_keycode_from_evdev(evdev);
        let location = evdev_keys::location_from_evdev(evdev);

        #[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
        if let Some(keymap) = &self.keymap {
            let lookup = if pressed {
                self.state.press(keymap, evdev)
            } else {
                self.state.release(keymap, evdev)
            };
            let modifiers = evdev_keys::modifiers_from_xkb_mask(lookup.modifier_mask);
            let mut keycode = evdev_keys::keycode_from_keysym(lookup.one_sym);
            if keycode == 0 {
                keycode = evdev_keys::keycode_from_keysym(lookup.level_zero);
            }
            if keycode == 0 {
                keycode = physical_keycode;
            }
            let unicode = char::from_u32(lookup.utf32).filter(|c| !c.is_control());
            let text = if pressed
                && !modifiers.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META)
            {
                unicode.map(|c| c.to_string())
            } else {
                None
            };
            return RawInput::Key {
                keycode,
                physical_keycode,
                unicode,
                location,
                pressed,
                echo,
                modifiers,
                text,
            };
        }

        // Fallback when xkeyboard-config is absent or kbvm is disabled at compile time.
        let modifiers = self.modifiers();
        let shift = modifiers.contains(Modifiers::SHIFT);
        let unicode = evdev_keys::fallback_us_char_from_evdev(evdev, shift, self.caps_lock);
        let keycode = if physical_keycode != 0 {
            physical_keycode
        } else {
            unicode
                .map(|c| c.to_ascii_uppercase() as u32)
                .unwrap_or(evdev)
        };
        let text = if pressed
            && !modifiers.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META)
        {
            unicode.map(|c| c.to_string())
        } else {
            None
        };
        RawInput::Key {
            keycode,
            physical_keycode,
            unicode,
            location,
            pressed,
            echo,
            modifiers,
            text,
        }
    }
}

#[cfg(any(feature = "wayland", feature = "x11", feature = "rust-xkb"))]
fn load_xkb_keymap() -> Option<crate::xkb::Keymap> {
    use kbvm::xkb::rmlvo::Group;

    let ctx = crate::xkb::default_kbvm_context();
    let rules = std::env::var("XKB_DEFAULT_RULES").ok();
    let model = std::env::var("XKB_DEFAULT_MODEL").ok();
    let layout = std::env::var("XKB_DEFAULT_LAYOUT").ok();
    let variant = std::env::var("XKB_DEFAULT_VARIANT").ok();
    let options = std::env::var("XKB_DEFAULT_OPTIONS").ok();

    let groups: Vec<Group<'_>> = match (layout.as_deref(), variant.as_deref()) {
        (Some(l), Some(v)) if !l.is_empty() => Group::from_layouts_and_variants(l, v).collect(),
        (Some(l), None) if !l.is_empty() => Group::from_layouts_and_variants(l, "").collect(),
        _ => Vec::new(),
    };
    let opts: Vec<&str> = options
        .as_deref()
        .map(|o| o.split(',').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    let raw = ctx.keymap_from_names(
        QuietDiagnostics,
        rules.as_deref().filter(|s| !s.is_empty()),
        model.as_deref().filter(|s| !s.is_empty()),
        (!groups.is_empty()).then_some(groups.as_slice()),
        (!opts.is_empty()).then_some(opts.as_slice()),
    );
    let formatted = raw.format().to_string();
    let compiled = crate::xkb::Keymap::compile(formatted.as_bytes()).ok()?;
    // Verify the loaded keymap actually resolved standard keys (e.g., KEY_A = 30); if
    // xkeyboard-config is absent on a minimal system, kbvm returns an empty keymap.
    let probe = compiled.lookup(&crate::xkb::State::default(), 30, 0);
    (probe.one_sym != 0).then_some(compiled)
}

pub(super) struct EvdevHub {
    devices: Vec<EvdevDevice>,
    keyboard: KeyboardTranslator,
}

impl EvdevHub {
    pub(super) fn open() -> Self {
        let mut paths = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/dev/input") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if let Some(num) = s.strip_prefix("event").and_then(|n| n.parse::<u32>().ok()) {
                    paths.push((num, entry.path()));
                }
            }
        }
        paths.sort_by_key(|(num, _)| *num);

        let mut devices = Vec::new();
        for (_, path) in paths {
            let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(O_NONBLOCK | O_CLOEXEC)
                .open(&path)
            else {
                continue;
            };
            let fd: OwnedFd = file.into();
            let raw = fd.as_raw_fd();

            let mut ev_bits = [0u8; 4];
            if unsafe { ioctl(raw, eviocgbit(0, ev_bits.len()), ev_bits.as_mut_ptr()) } < 0 {
                continue;
            }
            let has_bit = |ev: u16| -> bool {
                let idx = (ev as usize) / 8;
                let bit = (ev as usize) % 8;
                idx < ev_bits.len() && (ev_bits[idx] & (1u8 << bit)) != 0
            };
            let has_key = has_bit(EV_KEY);
            let has_rel = has_bit(EV_REL);
            let has_abs = has_bit(EV_ABS);
            if !has_key && !has_rel && !has_abs {
                continue;
            }

            let mut abs_x = None;
            let mut abs_y = None;
            let mut abs_val_x = None;
            let mut abs_val_y = None;
            if has_abs {
                let mut info = InputAbsInfo::default();
                if unsafe { ioctl(raw, eviocgabs(ABS_X as u8), &mut info) } == 0
                    && info.maximum > info.minimum
                {
                    abs_x = Some((info.minimum, info.maximum));
                    abs_val_x = Some(info.value);
                }
                info = InputAbsInfo::default();
                if unsafe { ioctl(raw, eviocgabs(ABS_Y as u8), &mut info) } == 0
                    && info.maximum > info.minimum
                {
                    abs_y = Some((info.minimum, info.maximum));
                    abs_val_y = Some(info.value);
                }
            }
            let initial_abs = abs_val_x.zip(abs_val_y);

            devices.push(EvdevDevice {
                fd,
                abs_x,
                abs_y,
                initial_abs,
                pending_rel_x: 0,
                pending_rel_y: 0,
                pending_abs_x: None,
                pending_abs_y: None,
                pending_buttons: Vec::new(),
                pending_scroll_x: 0,
                pending_scroll_y: 0,
            });
        }

        Self {
            devices,
            keyboard: KeyboardTranslator::new(),
        }
    }

    /// Returns the initial screen-space pointer coordinates reported by `EVIOCGABS` on an
    /// active absolute-pointer device (ignoring fresh-boot devices still resting at `(min, min)`).
    pub(super) fn initial_abs_position(&self, screen_w: u32, screen_h: u32) -> Option<(f32, f32)> {
        for dev in &self.devices {
            if let (Some((min_x, max_x)), Some((min_y, max_y)), Some((vx, vy))) =
                (dev.abs_x, dev.abs_y, dev.initial_abs)
                && (vx != min_x || vy != min_y)
            {
                return Some((
                    scale_abs(vx, min_x, max_x, screen_w),
                    scale_abs(vy, min_y, max_y, screen_h),
                ));
            }
        }
        None
    }

    pub(super) fn raw_fds(&self) -> Vec<RawFd> {
        self.devices.iter().map(|d| d.fd.as_raw_fd()).collect()
    }

    pub(super) fn modifiers(&self) -> Modifiers {
        self.keyboard.modifiers()
    }

    /// Reads pending events from a single ready device index (selected by `poll(2)` `revents`).
    pub(super) fn poll_device(
        &mut self,
        index: usize,
        screen_w: u32,
        screen_h: u32,
        out: &mut Vec<RawInput>,
    ) {
        let Some(dev) = self.devices.get_mut(index) else {
            return;
        };
        let mut buf = [InputEvent::default(); 32];
        let elem_size = size_of::<InputEvent>();

        loop {
            let n = unsafe {
                read(
                    dev.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast::<c_void>(),
                    buf.len() * elem_size,
                )
            };
            if n <= 0 {
                break;
            }
            let count = (n as usize) / elem_size;
            for ev in &buf[..count] {
                match ev.type_ {
                    EV_KEY => {
                        if (BTN_LEFT..=BTN_EXTRA).contains(&ev.code) {
                            if ev.value == 0 || ev.value == 1 {
                                dev.pending_buttons.push((
                                    evdev_keys::pointer_button_from_linux(u32::from(ev.code)),
                                    ev.value != 0,
                                ));
                            }
                        } else if !(BTN_MISC..=BTN_TRIGGER_HAPPY_END).contains(&ev.code) {
                            let (pressed, echo) = match ev.value {
                                0 => (false, false),
                                1 => (true, false),
                                2 => (true, true),
                                _ => continue,
                            };
                            out.push(self.keyboard.handle_key(u32::from(ev.code), pressed, echo));
                        }
                    }
                    EV_REL => match ev.code {
                        REL_X => dev.pending_rel_x = dev.pending_rel_x.saturating_add(ev.value),
                        REL_Y => dev.pending_rel_y = dev.pending_rel_y.saturating_add(ev.value),
                        REL_WHEEL => {
                            dev.pending_scroll_y = dev.pending_scroll_y.saturating_add(ev.value)
                        }
                        REL_HWHEEL => {
                            dev.pending_scroll_x = dev.pending_scroll_x.saturating_add(ev.value)
                        }
                        _ => {}
                    },
                    EV_ABS => match ev.code {
                        ABS_X => dev.pending_abs_x = Some(ev.value),
                        ABS_Y => dev.pending_abs_y = Some(ev.value),
                        _ => {}
                    },
                    EV_SYN if ev.code == SYN_REPORT => {
                        dev.flush_syn_report(screen_w, screen_h, out);
                    }
                    EV_SYN if ev.code == SYN_DROPPED => {
                        dev.clear_pending();
                    }
                    _ => {}
                }
            }
        }
    }
}
