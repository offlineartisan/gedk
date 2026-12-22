//! Godot-compatible macOS virtual keycode, modifier, location, and Carbon layout translation.
use crate::{KeyLocation, Modifiers};

pub(crate) const KEY_SPECIAL: u32 = 1 << 22;

/// NSEventModifierFlags bitmasks (matching AppKit `NSEventModifierFlags`).
pub(crate) const NS_MOD_SHIFT: usize = 1 << 17;
pub(crate) const NS_MOD_CONTROL: usize = 1 << 18;
pub(crate) const NS_MOD_OPTION: usize = 1 << 19;
pub(crate) const NS_MOD_COMMAND: usize = 1 << 20;

/// Returns true if the macOS virtual keycode belongs to the numeric keypad.
pub(crate) const fn is_numpad_key(keycode: u16) -> bool {
    matches!(
        keycode,
        0x41 | 0x43
            | 0x45
            | 0x47
            | 0x4b
            | 0x4c
            | 0x4e
            | 0x51
            | 0x52
            | 0x53
            | 0x54
            | 0x55
            | 0x56
            | 0x57
            | 0x58
            | 0x59
            | 0x5b
            | 0x5c
            | 0x5f
    )
}

/// Translates a macOS virtual keycode (`NSEvent.keyCode`) into a Godot physical `Key` value.
pub(crate) const fn translate_physical(keycode: u16) -> u32 {
    match keycode {
        0x00 => 0x41,               // A
        0x01 => 0x53,               // S
        0x02 => 0x44,               // D
        0x03 => 0x46,               // F
        0x04 => 0x48,               // H
        0x05 => 0x47,               // G
        0x06 => 0x5a,               // Z
        0x07 => 0x58,               // X
        0x08 => 0x43,               // C
        0x09 => 0x56,               // V
        0x0a => 0xa7,               // SECTION
        0x0b => 0x42,               // B
        0x0c => 0x51,               // Q
        0x0d => 0x57,               // W
        0x0e => 0x45,               // E
        0x0f => 0x52,               // R
        0x10 => 0x59,               // Y
        0x11 => 0x54,               // T
        0x12 => 0x31,               // KEY_1
        0x13 => 0x32,               // KEY_2
        0x14 => 0x33,               // KEY_3
        0x15 => 0x34,               // KEY_4
        0x16 => 0x36,               // KEY_6
        0x17 => 0x35,               // KEY_5
        0x18 => 0x3d,               // EQUAL
        0x19 => 0x39,               // KEY_9
        0x1a => 0x37,               // KEY_7
        0x1b => 0x2d,               // MINUS
        0x1c => 0x38,               // KEY_8
        0x1d => 0x30,               // KEY_0
        0x1e => 0x5d,               // BRACKETRIGHT
        0x1f => 0x4f,               // O
        0x20 => 0x55,               // U
        0x21 => 0x5b,               // BRACKETLEFT
        0x22 => 0x49,               // I
        0x23 => 0x50,               // P
        0x24 => KEY_SPECIAL | 0x05, // ENTER
        0x25 => 0x4c,               // L
        0x26 => 0x4a,               // J
        0x27 => 0x27,               // APOSTROPHE
        0x28 => 0x4b,               // K
        0x29 => 0x3b,               // SEMICOLON
        0x2a => 0x5c,               // BACKSLASH
        0x2b => 0x2c,               // COMMA
        0x2c => 0x2f,               // SLASH
        0x2d => 0x4e,               // N
        0x2e => 0x4d,               // M
        0x2f => 0x2e,               // PERIOD
        0x30 => KEY_SPECIAL | 0x02, // TAB
        0x31 => 0x20,               // SPACE
        0x32 => 0x60,               // QUOTELEFT
        0x33 => KEY_SPECIAL | 0x04, // BACKSPACE
        0x35 => KEY_SPECIAL | 0x01, // ESCAPE
        0x36 => KEY_SPECIAL | 0x17, // META (right)
        0x37 => KEY_SPECIAL | 0x17, // META (left)
        0x38 => KEY_SPECIAL | 0x15, // SHIFT (left)
        0x39 => KEY_SPECIAL | 0x19, // CAPSLOCK
        0x3a => KEY_SPECIAL | 0x18, // ALT (left)
        0x3b => KEY_SPECIAL | 0x16, // CTRL (left)
        0x3c => KEY_SPECIAL | 0x15, // SHIFT (right)
        0x3d => KEY_SPECIAL | 0x18, // ALT (right)
        0x3e => KEY_SPECIAL | 0x16, // CTRL (right)
        0x40 => KEY_SPECIAL | 0x2c, // F17
        0x41 => KEY_SPECIAL | 0x84, // KP_PERIOD
        0x43 => KEY_SPECIAL | 0x81, // KP_MULTIPLY
        0x45 => KEY_SPECIAL | 0x85, // KP_ADD
        0x47 => KEY_SPECIAL | 0x1a, // NUMLOCK
        0x48 => KEY_SPECIAL | 0x4e, // VOLUMEUP
        0x49 => KEY_SPECIAL | 0x4c, // VOLUMEDOWN
        0x4a => KEY_SPECIAL | 0x4d, // VOLUMEMUTE
        0x4b => KEY_SPECIAL | 0x82, // KP_DIVIDE
        0x4c => KEY_SPECIAL | 0x06, // KP_ENTER
        0x4e => KEY_SPECIAL | 0x83, // KP_SUBTRACT
        0x4f => KEY_SPECIAL | 0x2d, // F18
        0x50 => KEY_SPECIAL | 0x2e, // F19
        0x51 => 0x3d,               // EQUAL
        0x52 => KEY_SPECIAL | 0x86, // KP_0
        0x53 => KEY_SPECIAL | 0x87, // KP_1
        0x54 => KEY_SPECIAL | 0x88, // KP_2
        0x55 => KEY_SPECIAL | 0x89, // KP_3
        0x56 => KEY_SPECIAL | 0x8a, // KP_4
        0x57 => KEY_SPECIAL | 0x8b, // KP_5
        0x58 => KEY_SPECIAL | 0x8c, // KP_6
        0x59 => KEY_SPECIAL | 0x8d, // KP_7
        0x5a => KEY_SPECIAL | 0x2f, // F20
        0x5b => KEY_SPECIAL | 0x8e, // KP_8
        0x5c => KEY_SPECIAL | 0x8f, // KP_9
        0x5d => 0xa5,               // YEN
        0x5e => 0x5f,               // UNDERSCORE
        0x5f => 0x2c,               // COMMA
        0x60 => KEY_SPECIAL | 0x20, // F5
        0x61 => KEY_SPECIAL | 0x21, // F6
        0x62 => KEY_SPECIAL | 0x22, // F7
        0x63 => KEY_SPECIAL | 0x1e, // F3
        0x64 => KEY_SPECIAL | 0x23, // F8
        0x65 => KEY_SPECIAL | 0x24, // F9
        0x66 => KEY_SPECIAL | 0x72, // JIS_EISU
        0x67 => KEY_SPECIAL | 0x26, // F11
        0x68 => KEY_SPECIAL | 0x73, // JIS_KANA
        0x69 => KEY_SPECIAL | 0x28, // F13
        0x6a => KEY_SPECIAL | 0x2b, // F16
        0x6b => KEY_SPECIAL | 0x29, // F14
        0x6d => KEY_SPECIAL | 0x25, // F10
        0x6e => KEY_SPECIAL | 0x42, // MENU
        0x6f => KEY_SPECIAL | 0x27, // F12
        0x71 => KEY_SPECIAL | 0x2a, // F15
        0x72 => KEY_SPECIAL | 0x07, // INSERT
        0x73 => KEY_SPECIAL | 0x0d, // HOME
        0x74 => KEY_SPECIAL | 0x13, // PAGEUP
        0x75 => KEY_SPECIAL | 0x08, // KEY_DELETE
        0x76 => KEY_SPECIAL | 0x1f, // F4
        0x77 => KEY_SPECIAL | 0x0e, // END
        0x78 => KEY_SPECIAL | 0x1d, // F2
        0x79 => KEY_SPECIAL | 0x14, // PAGEDOWN
        0x7a => KEY_SPECIAL | 0x1c, // F1
        0x7b => KEY_SPECIAL | 0x0f, // LEFT
        0x7c => KEY_SPECIAL | 0x11, // RIGHT
        0x7d => KEY_SPECIAL | 0x12, // DOWN
        0x7e => KEY_SPECIAL | 0x10, // UP
        _ => 0,
    }
}

/// Translates a macOS virtual keycode into its physical [`KeyLocation`] (Left / Right / Unspecified).
///
/// Note that on macOS, Right Command is `0x36` and Left Command is `0x37` (right < left).
pub(crate) const fn translate_location(keycode: u16) -> KeyLocation {
    match keycode {
        0x3b | 0x38 | 0x3a | 0x37 => KeyLocation::Left,
        0x3e | 0x3c | 0x3d | 0x36 => KeyLocation::Right,
        _ => KeyLocation::Unspecified,
    }
}

/// Converts raw AppKit `NSEventModifierFlags` bits into [`Modifiers`].
pub(crate) const fn modifiers_from_flags(flags: usize) -> Modifiers {
    let mut mods = Modifiers::empty();
    if flags & NS_MOD_SHIFT != 0 {
        mods = mods.union(Modifiers::SHIFT);
    }
    if flags & NS_MOD_CONTROL != 0 {
        mods = mods.union(Modifiers::CTRL);
    }
    if flags & NS_MOD_OPTION != 0 {
        mods = mods.union(Modifiers::ALT);
    }
    if flags & NS_MOD_COMMAND != 0 {
        mods = mods.union(Modifiers::META);
    }
    mods
}

/// Normalizes a layout-translated Unicode character into a Godot logical keycode
/// (matching Godot's `fix_keycode`).
pub(crate) fn fix_keycode(c: char, fallback: u32) -> u32 {
    let code = c as u32;
    if (0x20..=0x7e).contains(&code) || code == 0xa5 || code == 0xa7 {
        if c.is_ascii_lowercase() {
            c.to_ascii_uppercase() as u32
        } else {
            code
        }
    } else {
        fallback
    }
}

/// Filters macOS private-use function key codepoints (`0xF700..=0xF7FF`) and control characters
/// from text payloads, matching Godot's `fix_unicode` + text filter.
pub(crate) fn filter_text_char(c: char) -> Option<char> {
    let code = c as u32;
    if (code & 0xff00) == 0xf700 {
        return None;
    }
    let fixed = match code {
        0x7f | 0x08 | 0x0d | 0x0a | 0x09 | 0x1b | 0x19 => return None,
        _ if c.is_control() => return None,
        _ => c,
    };
    Some(fixed)
}

/// Decodes `flagsChanged:` for a modifier key, returning `(pressed, remaining_flags)` if the
/// keycode is a known modifier key.
pub(crate) const fn modifier_key_state(keycode: u16, flags: usize) -> Option<(bool, usize)> {
    let bit = match keycode {
        0x36 | 0x37 => NS_MOD_COMMAND,
        0x38 | 0x3c => NS_MOD_SHIFT,
        0x3a | 0x3d => NS_MOD_OPTION,
        0x3b | 0x3e => NS_MOD_CONTROL,
        _ => return None,
    };
    if flags & bit != 0 {
        Some((true, flags & !bit))
    } else {
        Some((false, flags))
    }
}

/// Queries the current macOS keyboard layout via Carbon HIToolbox (`TISCopyCurrentKeyboardInputSource`
/// + `UCKeyTranslate`) to remap a virtual keycode into the active layout's Godot logical keycode.
#[cfg(target_os = "macos")]
pub(crate) fn remap_key(keycode: u16, modifier_flags: usize) -> u32 {
    use std::ffi::c_void;

    if is_numpad_key(keycode) {
        return translate_physical(keycode);
    }

    let fallback = translate_physical(keycode);

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn TISCopyCurrentKeyboardInputSource() -> *const c_void;
        fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
        static kTISPropertyUnicodeKeyLayoutData: *const c_void;
        fn LMGetKbdType() -> u8;
        fn UCKeyTranslate(
            key_layout_ptr: *const c_void,
            virtual_key_code: u16,
            key_action: u16,
            modifier_key_state: u32,
            keyboard_type: u32,
            key_translate_options: u32,
            dead_key_state: *mut u32,
            max_string_length: usize,
            actual_string_length: *mut usize,
            unicode_string: *mut u16,
        ) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
        fn CFRelease(cf: *const c_void);
    }

    const K_UC_KEY_ACTION_DISPLAY: u16 = 3;
    const K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_BIT: u32 = 1 << 0;

    unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return fallback;
        }
        let layout_data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        let result = if !layout_data.is_null() {
            let layout_ptr = CFDataGetBytePtr(layout_data);
            if !layout_ptr.is_null() {
                let mut dead_key_state = 0u32;
                let mut chars = [0u16; 16];
                let mut len = 0usize;
                let status = UCKeyTranslate(
                    layout_ptr.cast(),
                    keycode,
                    K_UC_KEY_ACTION_DISPLAY,
                    ((modifier_flags >> 8) & 0xff) as u32,
                    LMGetKbdType() as u32,
                    K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_BIT,
                    &mut dead_key_state,
                    chars.len(),
                    &mut len,
                    chars.as_mut_ptr(),
                );
                if status == 0 && len > 0 {
                    char::decode_utf16(chars[..len].iter().copied())
                        .next()
                        .and_then(|r| r.ok())
                        .map_or(fallback, |c| fix_keycode(c, fallback))
                } else {
                    fallback
                }
            } else {
                fallback
            }
        } else {
            fallback
        };
        CFRelease(source);
        result
    }
}

/// Returns the identifier of the current macOS keyboard input source (e.g. `"com.apple.keylayout.US"`),
/// using Carbon HIToolbox (`TISCopyCurrentKeyboardInputSource`).
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub(crate) fn current_keyboard_layout_id() -> Option<String> {
    use objc2_foundation::NSString;
    use std::ffi::c_void;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn TISCopyCurrentKeyboardInputSource() -> *const c_void;
        fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
        static kTISPropertyInputSourceID: *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return None;
        }
        let prop = TISGetInputSourceProperty(source, kTISPropertyInputSourceID);
        let name = if !prop.is_null() {
            let ns: &NSString = &*prop.cast::<NSString>();
            Some(ns.to_string())
        } else {
            None
        };
        CFRelease(source);
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycode_to_key_name;

    #[test]
    fn macos_virtual_keycodes_match_godot_key_constants() {
        assert_eq!(translate_physical(0x00), b'A' as u32);
        assert_eq!(translate_physical(0x01), b'S' as u32);
        assert_eq!(translate_physical(0x02), b'D' as u32);
        assert_eq!(translate_physical(0x0c), b'Q' as u32);
        assert_eq!(translate_physical(0x12), b'1' as u32);
        assert_eq!(translate_physical(0x1d), b'0' as u32);
        assert_eq!(translate_physical(0x24), KEY_SPECIAL | 0x05); // ENTER
        assert_eq!(translate_physical(0x30), KEY_SPECIAL | 0x02); // TAB
        assert_eq!(translate_physical(0x31), 0x20); // SPACE
        assert_eq!(translate_physical(0x33), KEY_SPECIAL | 0x04); // BACKSPACE
        assert_eq!(translate_physical(0x35), KEY_SPECIAL | 0x01); // ESCAPE
        assert_eq!(translate_physical(0x75), KEY_SPECIAL | 0x08); // KEY_DELETE
        assert_eq!(translate_physical(0x7a), KEY_SPECIAL | 0x1c); // F1
        assert_eq!(translate_physical(0x6f), KEY_SPECIAL | 0x27); // F12
        assert_eq!(translate_physical(0x7b), KEY_SPECIAL | 0x0f); // LEFT
        assert_eq!(translate_physical(0x7c), KEY_SPECIAL | 0x11); // RIGHT
        assert_eq!(translate_physical(0x7d), KEY_SPECIAL | 0x12); // DOWN
        assert_eq!(translate_physical(0x7e), KEY_SPECIAL | 0x10); // UP
        assert_eq!(translate_physical(0x4c), KEY_SPECIAL | 0x06); // KP_ENTER
        assert_eq!(translate_physical(0x52), KEY_SPECIAL | 0x86); // KP_0
        assert_eq!(translate_physical(0x5c), KEY_SPECIAL | 0x8f); // KP_9
        assert_eq!(translate_physical(0xff), 0);

        // Verify keycode_to_key_name agreement.
        assert_eq!(keycode_to_key_name(translate_physical(0x00)), "a");
        assert_eq!(keycode_to_key_name(translate_physical(0x24)), "enter");
        assert_eq!(keycode_to_key_name(translate_physical(0x35)), "escape");
        assert_eq!(keycode_to_key_name(translate_physical(0x33)), "backspace");
        assert_eq!(keycode_to_key_name(translate_physical(0x7a)), "f1");
    }

    #[test]
    fn macos_modifier_locations_and_flags() {
        // Command keys have right (0x36) < left (0x37) on macOS.
        assert_eq!(translate_location(0x37), KeyLocation::Left);
        assert_eq!(translate_location(0x36), KeyLocation::Right);
        assert_eq!(translate_location(0x38), KeyLocation::Left);
        assert_eq!(translate_location(0x3c), KeyLocation::Right);
        assert_eq!(translate_location(0x3a), KeyLocation::Left);
        assert_eq!(translate_location(0x3d), KeyLocation::Right);
        assert_eq!(translate_location(0x3b), KeyLocation::Left);
        assert_eq!(translate_location(0x3e), KeyLocation::Right);
        assert_eq!(translate_location(0x00), KeyLocation::Unspecified);

        let all =
            modifiers_from_flags(NS_MOD_SHIFT | NS_MOD_CONTROL | NS_MOD_OPTION | NS_MOD_COMMAND);
        assert_eq!(
            all,
            Modifiers::SHIFT | Modifiers::CTRL | Modifiers::ALT | Modifiers::META
        );
        assert_eq!(modifiers_from_flags(0), Modifiers::empty());

        // Press Command while Shift is already held -> pressed=true, remaining flags retain Shift only.
        assert_eq!(
            modifier_key_state(0x37, NS_MOD_COMMAND | NS_MOD_SHIFT),
            Some((true, NS_MOD_SHIFT))
        );
        // Release Command while Shift is still held -> pressed=false, Shift remains.
        assert_eq!(
            modifier_key_state(0x37, NS_MOD_SHIFT),
            Some((false, NS_MOD_SHIFT))
        );
        assert_eq!(modifier_key_state(0x00, 0), None);
    }

    #[test]
    fn macos_numpad_fix_keycode_and_text_filtering() {
        assert!(is_numpad_key(0x52)); // KP_0
        assert!(is_numpad_key(0x4c)); // KP_ENTER
        assert!(!is_numpad_key(0x00)); // A

        assert_eq!(fix_keycode('a', 0), b'A' as u32);
        assert_eq!(fix_keycode('Z', 0), b'Z' as u32);
        assert_eq!(fix_keycode('-', 0), b'-' as u32);
        assert_eq!(
            fix_keycode('\u{f700}', KEY_SPECIAL | 0x10),
            KEY_SPECIAL | 0x10
        );

        assert_eq!(filter_text_char('a'), Some('a'));
        assert_eq!(filter_text_char('日'), Some('日'));
        assert_eq!(filter_text_char('\u{f700}'), None); // NSUpArrowFunctionKey
        assert_eq!(filter_text_char('\x7f'), None); // Delete
        assert_eq!(filter_text_char('\r'), None); // Return
        assert_eq!(filter_text_char('\x1b'), None); // Escape
    }
}
