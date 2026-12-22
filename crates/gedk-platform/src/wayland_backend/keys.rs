//! Shared XKB keysym and Linux/FreeBSD evdev scancode mapping.
#![allow(dead_code)]
use crate::{KeyLocation, Modifiers};

const SPECIAL: u32 = 1 << 22;

const ESCAPE: u32 = SPECIAL | 0x01;
const TAB: u32 = SPECIAL | 0x02;
const BACKTAB: u32 = SPECIAL | 0x03;
const BACKSPACE: u32 = SPECIAL | 0x04;
const ENTER: u32 = SPECIAL | 0x05;
const KP_ENTER: u32 = SPECIAL | 0x06;
const INSERT: u32 = SPECIAL | 0x07;
const KEY_DELETE: u32 = SPECIAL | 0x08;
const PAUSE: u32 = SPECIAL | 0x09;
const PRINT: u32 = SPECIAL | 0x0A;
const CLEAR: u32 = SPECIAL | 0x0C;
const HOME: u32 = SPECIAL | 0x0D;
const END: u32 = SPECIAL | 0x0E;
const LEFT: u32 = SPECIAL | 0x0F;
const UP: u32 = SPECIAL | 0x10;
const RIGHT: u32 = SPECIAL | 0x11;
const DOWN: u32 = SPECIAL | 0x12;
const PAGEUP: u32 = SPECIAL | 0x13;
const PAGEDOWN: u32 = SPECIAL | 0x14;
const SHIFT: u32 = SPECIAL | 0x15;
const CTRL: u32 = SPECIAL | 0x16;
const META: u32 = SPECIAL | 0x17;
const ALT: u32 = SPECIAL | 0x18;
const CAPSLOCK: u32 = SPECIAL | 0x19;
const NUMLOCK: u32 = SPECIAL | 0x1A;
const SCROLLLOCK: u32 = SPECIAL | 0x1B;
const F1: u32 = SPECIAL | 0x1C;
const KP_MULTIPLY: u32 = SPECIAL | 0x81;
const KP_DIVIDE: u32 = SPECIAL | 0x82;
const KP_SUBTRACT: u32 = SPECIAL | 0x83;
const KP_PERIOD: u32 = SPECIAL | 0x84;
const KP_ADD: u32 = SPECIAL | 0x85;
const KP_0: u32 = SPECIAL | 0x86;
const MENU: u32 = SPECIAL | 0x42;
const HYPER: u32 = SPECIAL | 0x43;
const HELP: u32 = SPECIAL | 0x45;
const BACK: u32 = SPECIAL | 0x48;
const FORWARD: u32 = SPECIAL | 0x49;
const STOP: u32 = SPECIAL | 0x4A;
const REFRESH: u32 = SPECIAL | 0x4B;
const VOLUMEDOWN: u32 = SPECIAL | 0x4C;
const VOLUMEMUTE: u32 = SPECIAL | 0x4D;
const VOLUMEUP: u32 = SPECIAL | 0x4E;
const MEDIAPLAY: u32 = SPECIAL | 0x54;
const MEDIASTOP: u32 = SPECIAL | 0x55;
const MEDIAPREVIOUS: u32 = SPECIAL | 0x56;
const MEDIANEXT: u32 = SPECIAL | 0x57;
const MEDIARECORD: u32 = SPECIAL | 0x58;
const HOMEPAGE: u32 = SPECIAL | 0x59;
const FAVORITES: u32 = SPECIAL | 0x5A;
const SEARCH: u32 = SPECIAL | 0x5B;
const STANDBY: u32 = SPECIAL | 0x5C;
const OPENURL: u32 = SPECIAL | 0x5D;
const LAUNCHMAIL: u32 = SPECIAL | 0x5E;
const LAUNCHMEDIA: u32 = SPECIAL | 0x5F;
const LAUNCH0: u32 = SPECIAL | 0x60;
const LAUNCH1: u32 = SPECIAL | 0x61;
const LAUNCH2: u32 = SPECIAL | 0x62;

/// Maps an XKB keysym to a Godot `Key` value (`0` if unmapped).
pub(crate) fn keycode_from_keysym(keysym: u32) -> u32 {
    if (0x20..0x7E).contains(&keysym) {
        if (0x61..=0x7A).contains(&keysym) {
            return keysym - 32;
        }
        return keysym;
    }
    match keysym {
        0xff1b => ESCAPE,
        0xff09 => TAB,
        0xfe20 => BACKTAB,
        0xff08 => BACKSPACE,
        0xff0d => ENTER,
        0xff63 | 0xff9e => INSERT,
        0xffff | 0xff0b | 0xff9f => KEY_DELETE,
        0xff13 => PAUSE,
        0xff61 => PRINT,
        0xff50 | 0xff95 => HOME,
        0xff57 | 0xff9c => END,
        0xff51 | 0xff96 => LEFT,
        0xff52 | 0xff97 => UP,
        0xff53 | 0xff98 => RIGHT,
        0xff54 | 0xff99 => DOWN,
        0xff55 | 0xff9a => PAGEUP,
        0xff56 | 0xff9b => PAGEDOWN,
        0xffe1 | 0xffe2 | 0xffe6 => SHIFT,
        0xffe3 | 0xffe4 => CTRL,
        0xffe7 | 0xffe8 | 0xffeb | 0xffec => META,
        0xffe9 | 0xffea => ALT,
        0xffe5 => CAPSLOCK,
        0xff7f => NUMLOCK,
        0xff14 => SCROLLLOCK,
        0xff67 => MENU,
        0xffed | 0xffee => HYPER,
        0xff6a => HELP,
        0xff80 => 0x20, // KP_Space
        0xff89 => TAB,  // KP_Tab
        0xff8d => KP_ENTER,
        0xff9d => CLEAR, // KP_Begin
        0xffbd => 0x3d,  // KP_Equal
        0xffac => 0x2c,  // KP_Separator
        0xffae => KP_PERIOD,
        0xffaa => KP_MULTIPLY,
        0xffaf => KP_DIVIDE,
        0xffad => KP_SUBTRACT,
        0xffab => KP_ADD,
        0xffb0..=0xffb9 => KP_0 + (keysym - 0xffb0),
        0xffbe..=0xffe0 => F1 + (keysym - 0xffbe),
        0x00a5 => 0x00a5, // YEN
        0x00a7 => 0x00a7, // SECTION
        0x1008ff26 => BACK,
        0x1008ff27 => FORWARD,
        0x1008ff28 => STOP,
        0x1008ff29 => REFRESH,
        0x1008ff30 => FAVORITES,
        0x1008ff38 => OPENURL,
        0x1008ff18 => HOMEPAGE,
        0x1008ff1b => SEARCH,
        0x1008ff11 => VOLUMEDOWN,
        0x1008ff12 => VOLUMEMUTE,
        0x1008ff13 => VOLUMEUP,
        0x1008ff14 => MEDIAPLAY,
        0x1008ff15 => MEDIASTOP,
        0x1008ff16 => MEDIAPREVIOUS,
        0x1008ff17 => MEDIANEXT,
        0x1008ff1c => MEDIARECORD,
        0x1008ff10 => STANDBY,
        0x1008ff19 => LAUNCHMAIL,
        0x1008ff32 => LAUNCHMEDIA,
        0x1008ff33 => LAUNCH0,
        0x1008ff1d => LAUNCH1,
        0x1008ff40..=0x1008ff49 => LAUNCH2 + (keysym - 0x1008ff40),
        0x1008ff4a..=0x1008ff4f => (SPECIAL | 0x6a) + (keysym - 0x1008ff4a),
        _ => 0,
    }
}

/// Maps an evdev keycode to a Godot physical `Key` (`evdev + 8 == XKB scancode`).
pub(crate) fn physical_keycode_from_evdev(evdev: u32) -> u32 {
    let scancode = evdev.saturating_add(8);
    match scancode {
        0x09 => ESCAPE,
        0x0A => 0x31, // 1
        0x0B => 0x32,
        0x0C => 0x33,
        0x0D => 0x34,
        0x0E => 0x35,
        0x0F => 0x36,
        0x10 => 0x37,
        0x11 => 0x38,
        0x12 => 0x39,
        0x13 => 0x30, // 0
        0x14 => 0x2d, // MINUS
        0x15 => 0x3d, // EQUAL
        0x16 => BACKSPACE,
        0x17 => TAB,
        0x18 => b'Q' as u32,
        0x19 => b'W' as u32,
        0x1A => b'E' as u32,
        0x1B => b'R' as u32,
        0x1C => b'T' as u32,
        0x1D => b'Y' as u32,
        0x1E => b'U' as u32,
        0x1F => b'I' as u32,
        0x20 => b'O' as u32,
        0x21 => b'P' as u32,
        0x22 => 0x7b, // BRACELEFT (matching KeyMappingXKB)
        0x23 => 0x7d, // BRACERIGHT
        0x24 => ENTER,
        0x25 => CTRL,
        0x26 => b'A' as u32,
        0x27 => b'S' as u32,
        0x28 => b'D' as u32,
        0x29 => b'F' as u32,
        0x2A => b'G' as u32,
        0x2B => b'H' as u32,
        0x2C => b'J' as u32,
        0x2D => b'K' as u32,
        0x2E => b'L' as u32,
        0x2F => 0x3b, // SEMICOLON
        0x30 => 0x27, // APOSTROPHE
        0x31 => 0xa7, // SECTION
        0x32 => SHIFT,
        0x33 => 0x5c, // BACKSLASH
        0x34 => b'Z' as u32,
        0x35 => b'X' as u32,
        0x36 => b'C' as u32,
        0x37 => b'V' as u32,
        0x38 => b'B' as u32,
        0x39 => b'N' as u32,
        0x3A => b'M' as u32,
        0x3B => 0x2c, // COMMA
        0x3C => 0x2e, // PERIOD
        0x3D => 0x2f, // SLASH
        0x3E => SHIFT,
        0x3F => KP_MULTIPLY,
        0x40 => ALT,
        0x41 => 0x20, // SPACE
        0x42 => CAPSLOCK,
        0x43..=0x4C => F1 + (scancode - 0x43),
        0x4D => NUMLOCK,
        0x4E => SCROLLLOCK,
        0x4F => KP_0 + 7,
        0x50 => KP_0 + 8,
        0x51 => KP_0 + 9,
        0x52 => KP_SUBTRACT,
        0x53 => KP_0 + 4,
        0x54 => KP_0 + 5,
        0x55 => KP_0 + 6,
        0x56 => KP_ADD,
        0x57 => KP_0 + 1,
        0x58 => KP_0 + 2,
        0x59 => KP_0 + 3,
        0x5A => KP_0,
        0x5B => KP_PERIOD,
        0x5E => 0x60, // QUOTELEFT
        0x5F => F1 + 10,
        0x60 => F1 + 11,
        0x67 | 0x81 => 0x2c, // KP_Separator / KP_Comma
        0x68 => KP_ENTER,
        0x69 => CTRL,
        0x6A => KP_DIVIDE,
        0x6B => PRINT,
        0x6C => ALT,
        0x6D => ENTER,
        0x6E => HOME,
        0x6F => UP,
        0x70 => PAGEUP,
        0x71 => LEFT,
        0x72 => RIGHT,
        0x73 => END,
        0x74 => DOWN,
        0x75 => PAGEDOWN,
        0x76 => INSERT,
        0x77 => KEY_DELETE,
        0x79 => VOLUMEMUTE,
        0x7A => VOLUMEDOWN,
        0x7B => VOLUMEUP,
        0x7D => 0x3d, // KP_Equal
        0x7F => PAUSE,
        0x80 => LAUNCH0,
        0x84 => 0xa5, // YEN
        0x85 | 0x86 => META,
        0x87 => MENU,
        0xA6 => BACK,
        0xA7 => FORWARD,
        0xB5 => REFRESH,
        0xBF..=0xD5 => (F1 + 12) + (scancode - 0xBF),
        _ => 0,
    }
}

pub(crate) fn location_from_evdev(evdev: u32) -> KeyLocation {
    match evdev.saturating_add(8) {
        0x25 | 0x32 | 0x40 | 0x85 => KeyLocation::Left,
        0x69 | 0x3E | 0x6C | 0x86 => KeyLocation::Right,
        _ => KeyLocation::Unspecified,
    }
}

/// Converts `crate::xkb::Lookup::modifier_mask` (XKB `SHIFT | CONTROL | MOD1 | MOD4`)
/// to `crate::Modifiers`.
pub(crate) fn modifiers_from_xkb_mask(mask: u32) -> Modifiers {
    let mut mods = Modifiers::empty();
    if mask & (1 << 0) != 0 {
        mods |= Modifiers::SHIFT;
    }
    if mask & (1 << 2) != 0 {
        mods |= Modifiers::CTRL;
    }
    if mask & (1 << 3) != 0 {
        mods |= Modifiers::ALT;
    }
    if mask & (1 << 6) != 0 {
        mods |= Modifiers::META;
    }
    mods
}

/// Converts Linux/FreeBSD evdev pointer button code (`BTN_LEFT = 0x110`, etc.) to platform button code.
pub(crate) fn pointer_button_from_linux(button: u32) -> u32 {
    match button {
        0x110 => crate::POINTER_BUTTON_LEFT,
        0x111 => crate::POINTER_BUTTON_RIGHT,
        0x112 => crate::POINTER_BUTTON_MIDDLE,
        0x113 => crate::POINTER_BUTTON_XBUTTON1,
        0x114 => crate::POINTER_BUTTON_XBUTTON2,
        other => other,
    }
}

/// Minimal US-QWERTY fallback printable char mapping when XKB keymap data is unavailable
/// (e.g. minimal bare-metal FreeBSD without `xkeyboard-config`, or `--no-default-features`).
#[cfg(target_os = "freebsd")]
pub(crate) fn fallback_us_char_from_evdev(evdev: u32, shift: bool, caps: bool) -> Option<char> {
    let upper = shift ^ caps;
    let letter = |lo: char, hi: char| Some(if upper { hi } else { lo });
    let pair = |lo: char, hi: char| Some(if shift { hi } else { lo });
    match evdev {
        2 => pair('1', '!'),
        3 => pair('2', '@'),
        4 => pair('3', '#'),
        5 => pair('4', '$'),
        6 => pair('5', '%'),
        7 => pair('6', '^'),
        8 => pair('7', '&'),
        9 => pair('8', '*'),
        10 => pair('9', '('),
        11 => pair('0', ')'),
        12 => pair('-', '_'),
        13 => pair('=', '+'),
        16 => letter('q', 'Q'),
        17 => letter('w', 'W'),
        18 => letter('e', 'E'),
        19 => letter('r', 'R'),
        20 => letter('t', 'T'),
        21 => letter('y', 'Y'),
        22 => letter('u', 'U'),
        23 => letter('i', 'I'),
        24 => letter('o', 'O'),
        25 => letter('p', 'P'),
        26 => pair('[', '{'),
        27 => pair(']', '}'),
        30 => letter('a', 'A'),
        31 => letter('s', 'S'),
        32 => letter('d', 'D'),
        33 => letter('f', 'F'),
        34 => letter('g', 'G'),
        35 => letter('h', 'H'),
        36 => letter('j', 'J'),
        37 => letter('k', 'K'),
        38 => letter('l', 'L'),
        39 => pair(';', ':'),
        40 => pair('\'', '"'),
        41 => pair('`', '~'),
        43 => pair('\\', '|'),
        44 => letter('z', 'Z'),
        45 => letter('x', 'X'),
        46 => letter('c', 'C'),
        47 => letter('v', 'V'),
        48 => letter('b', 'B'),
        49 => letter('n', 'N'),
        50 => letter('m', 'M'),
        51 => pair(',', '<'),
        52 => pair('.', '>'),
        53 => pair('/', '?'),
        57 => Some(' '),
        _ => None,
    }
}
