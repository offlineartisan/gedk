//! Pure-Rust X11 XKB keymap loading, state tracking, and Godot keycode/location mapping.

use crate::xkb::{Keymap, Lookup, State};
use crate::{KeyLocation, Modifiers};
use kbvm::xkb::{
    diagnostic::{Diagnostic, DiagnosticHandler},
    rmlvo::Group,
};

struct QuietDiagnostics;
impl DiagnosticHandler for QuietDiagnostics {
    fn handle(&mut self, _diag: Diagnostic) {}
}
use x11rb::connection::Connection;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, KeyButMask, Window};

pub(super) struct Keyboard {
    pub xkb_first_event: Option<u8>,
    keymap: Option<Keymap>,
    state: State,
    pub active_group: u32,
}

impl Keyboard {
    pub fn new<C: Connection>(conn: &C, root: Window, rules_atom: Atom) -> Self {
        let mut xkb_first_event = None;
        if let Ok(ext) = conn.query_extension(xkb::X11_EXTENSION_NAME.as_bytes())
            && let Ok(ext) = ext.reply()
            && ext.present
            && let Ok(ver) = conn.xkb_use_extension(1, 0)
            && let Ok(ver) = ver.reply()
            && ver.supported
        {
            xkb_first_event = Some(ext.first_event);
            // Enable detectable auto-repeat so held keys emit repeated KeyPress without
            // synthetic intervening KeyRelease events.
            let _ = conn.xkb_per_client_flags(
                u16::from(xkb::ID::USE_CORE_KBD),
                xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                xkb::BoolCtrl::default(),
                xkb::BoolCtrl::default(),
                xkb::BoolCtrl::default(),
            );
            let nkn = xkb::NKNDetail::KEYCODES | xkb::NKNDetail::GEOMETRY;
            let state_parts = xkb::StatePart::MODIFIER_BASE
                | xkb::StatePart::MODIFIER_LATCH
                | xkb::StatePart::MODIFIER_LOCK
                | xkb::StatePart::GROUP_BASE
                | xkb::StatePart::GROUP_LATCH
                | xkb::StatePart::GROUP_LOCK;
            let _ = conn.xkb_select_events(
                u16::from(xkb::ID::USE_CORE_KBD),
                xkb::EventType::default(),
                xkb::EventType::MAP_NOTIFY,
                xkb::MapPart::default(),
                xkb::MapPart::default(),
                &xkb::SelectEventsAux::new()
                    .new_keyboard_notify(xkb::SelectEventsAuxNewKeyboardNotify {
                        affect_new_keyboard: nkn,
                        new_keyboard_details: nkn,
                    })
                    .state_notify(xkb::SelectEventsAuxStateNotify {
                        affect_state: state_parts,
                        state_details: state_parts,
                    }),
            );
        }

        let mut kb = Self {
            xkb_first_event,
            keymap: None,
            state: State::default(),
            active_group: 0,
        };
        kb.reload_keymap(conn, root, rules_atom);
        kb.sync_xkb_state(conn);
        kb
    }

    pub fn reload_keymap<C: Connection>(&mut self, conn: &C, root: Window, rules_atom: Atom) {
        let rmlvo = read_xkb_rules_names(conn, root, rules_atom);
        let ctx = crate::xkb::default_kbvm_context();
        let raw = if let Some((rules, model, layout, variant, options)) = rmlvo.as_ref() {
            let groups: Vec<Group<'_>> =
                Group::from_layouts_and_variants(layout.as_str(), variant.as_str()).collect();
            let opts: Vec<&str> = options.split(',').filter(|s| !s.is_empty()).collect();
            ctx.keymap_from_names(
                QuietDiagnostics,
                (!rules.is_empty()).then_some(rules.as_str()),
                (!model.is_empty()).then_some(model.as_str()),
                (!groups.is_empty()).then_some(groups.as_slice()),
                (!opts.is_empty()).then_some(opts.as_slice()),
            )
        } else {
            ctx.keymap_from_names(QuietDiagnostics, None, None, None, None)
        };
        let formatted = raw.format().to_string();
        if let Ok(compiled) = Keymap::compile(formatted.as_bytes()) {
            self.keymap = Some(compiled);
        }
    }

    pub fn sync_xkb_state<C: Connection>(&mut self, conn: &C) {
        if self.xkb_first_event.is_none() {
            return;
        }
        if let Ok(cookie) = conn.xkb_get_state(u16::from(xkb::ID::USE_CORE_KBD))
            && let Ok(reply) = cookie.reply()
        {
            self.update_state(
                u32::from(u16::from(reply.base_mods)),
                u32::from(u16::from(reply.latched_mods)),
                u32::from(u16::from(reply.locked_mods)),
                u32::from(u8::from(reply.locked_group)),
            );
        }
    }

    pub fn update_state(
        &mut self,
        base_mods: u32,
        latched_mods: u32,
        locked_mods: u32,
        group: u32,
    ) {
        self.active_group = group;
        self.state
            .update_mask(base_mods, latched_mods, locked_mods, group);
    }

    pub fn update_from_core_state(&mut self, state: KeyButMask) {
        if self.xkb_first_event.is_some() {
            return;
        }
        let bits = u16::from(state) as u32;
        let mods = bits & 0xff;
        let group = (bits >> 13) & 0x3;
        self.update_state(mods, 0, 0, group);
    }

    pub fn lookup_key(&mut self, x11_keycode: u8, pressed: bool) -> Lookup {
        let Some(keymap) = &self.keymap else {
            return Lookup::default();
        };
        let Some(evdev) = u32::from(x11_keycode).checked_sub(8) else {
            return Lookup::default();
        };
        if pressed {
            self.state.press(keymap, evdev)
        } else {
            self.state.release(keymap, evdev)
        }
    }

    pub fn focus_leave(&mut self) {
        self.state.focus_leave();
    }
}

fn read_xkb_rules_names<C: Connection>(
    conn: &C,
    root: Window,
    rules_atom: Atom,
) -> Option<(String, String, String, String, String)> {
    let reply = conn
        .get_property(false, root, rules_atom, AtomEnum::STRING, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    if reply.value.is_empty() {
        return None;
    }
    let mut parts = reply
        .value
        .split(|&b| b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned());
    let rules = parts.next().unwrap_or_default();
    let model = parts.next().unwrap_or_default();
    let layout = parts.next().unwrap_or_default();
    let variant = parts.next().unwrap_or_default();
    let options = parts.next().unwrap_or_default();
    if rules.is_empty() && model.is_empty() && layout.is_empty() {
        None
    } else {
        Some((rules, model, layout, variant, options))
    }
}

pub(super) fn modifiers_from_x11(state: KeyButMask) -> Modifiers {
    let mut mods = Modifiers::empty();
    if state.contains(KeyButMask::SHIFT) {
        mods.insert(Modifiers::SHIFT);
    }
    if state.contains(KeyButMask::CONTROL) {
        mods.insert(Modifiers::CTRL);
    }
    if state.contains(KeyButMask::MOD1) {
        mods.insert(Modifiers::ALT);
    }
    if state.contains(KeyButMask::MOD4) {
        mods.insert(Modifiers::META);
    }
    mods
}

pub(super) fn modifiers_from_xkb_mask(mask: u32) -> Modifiers {
    let mut mods = Modifiers::empty();
    if mask & (1 << 0) != 0 {
        mods.insert(Modifiers::SHIFT);
    }
    if mask & (1 << 2) != 0 {
        mods.insert(Modifiers::CTRL);
    }
    if mask & (1 << 3) != 0 {
        mods.insert(Modifiers::ALT);
    }
    if mask & (1 << 6) != 0 {
        mods.insert(Modifiers::META);
    }
    mods
}

pub(super) fn location_from_keycode(x11_keycode: u8) -> KeyLocation {
    match x11_keycode {
        0x32 | 0x25 | 0x40 | 0x85 => KeyLocation::Left,
        0x3E | 0x69 | 0x6C | 0x86 => KeyLocation::Right,
        _ => KeyLocation::Unspecified,
    }
}

/// Maps an X11 hardware keycode (scancode, evdev + 8) to Godot's physical `Key` value.
pub(super) fn physical_keycode(x11_keycode: u8) -> u32 {
    const SPECIAL: u32 = 1 << 22;
    match x11_keycode {
        0x09 => SPECIAL | 0x01,                                          // ESCAPE
        0x0A => 0x31,                                                    // 1
        0x0B => 0x32,                                                    // 2
        0x0C => 0x33,                                                    // 3
        0x0D => 0x34,                                                    // 4
        0x0E => 0x35,                                                    // 5
        0x0F => 0x36,                                                    // 6
        0x10 => 0x37,                                                    // 7
        0x11 => 0x38,                                                    // 8
        0x12 => 0x39,                                                    // 9
        0x13 => 0x30,                                                    // 0
        0x14 => 0x2D,                                                    // MINUS
        0x15 => 0x3D,                                                    // EQUAL
        0x16 => SPECIAL | 0x04,                                          // BACKSPACE
        0x17 => SPECIAL | 0x02,                                          // TAB
        0x18 => 0x51,                                                    // Q
        0x19 => 0x57,                                                    // W
        0x1A => 0x45,                                                    // E
        0x1B => 0x52,                                                    // R
        0x1C => 0x54,                                                    // T
        0x1D => 0x59,                                                    // Y
        0x1E => 0x55,                                                    // U
        0x1F => 0x49,                                                    // I
        0x20 => 0x4F,                                                    // O
        0x21 => 0x50,                                                    // P
        0x22 => 0x5B,                                                    // BRACKETLEFT
        0x23 => 0x5D,                                                    // BRACKETRIGHT
        0x24 => SPECIAL | 0x05,                                          // ENTER
        0x25 => SPECIAL | 0x16,                                          // CTRL (Left)
        0x26 => 0x41,                                                    // A
        0x27 => 0x53,                                                    // S
        0x28 => 0x44,                                                    // D
        0x29 => 0x46,                                                    // F
        0x2A => 0x47,                                                    // G
        0x2B => 0x48,                                                    // H
        0x2C => 0x4A,                                                    // J
        0x2D => 0x4B,                                                    // K
        0x2E => 0x4C,                                                    // L
        0x2F => 0x3B,                                                    // SEMICOLON
        0x30 => 0x27,                                                    // APOSTROPHE
        0x31 => 0x60,                                                    // QUOTELEFT
        0x32 => SPECIAL | 0x15,                                          // SHIFT (Left)
        0x33 => 0x5C,                                                    // BACKSLASH
        0x34 => 0x5A,                                                    // Z
        0x35 => 0x58,                                                    // X
        0x36 => 0x43,                                                    // C
        0x37 => 0x56,                                                    // V
        0x38 => 0x42,                                                    // B
        0x39 => 0x4E,                                                    // N
        0x3A => 0x4D,                                                    // M
        0x3B => 0x2C,                                                    // COMMA
        0x3C => 0x2E,                                                    // PERIOD
        0x3D => 0x2F,                                                    // SLASH
        0x3E => SPECIAL | 0x15,                                          // SHIFT (Right)
        0x3F => SPECIAL | 0x81,                                          // KP_MULTIPLY
        0x40 => SPECIAL | 0x18,                                          // ALT (Left)
        0x41 => 0x20,                                                    // SPACE
        0x42 => SPECIAL | 0x19,                                          // CAPSLOCK
        0x43 => SPECIAL | 0x1C,                                          // F1
        0x44 => SPECIAL | 0x1D,                                          // F2
        0x45 => SPECIAL | 0x1E,                                          // F3
        0x46 => SPECIAL | 0x1F,                                          // F4
        0x47 => SPECIAL | 0x20,                                          // F5
        0x48 => SPECIAL | 0x21,                                          // F6
        0x49 => SPECIAL | 0x22,                                          // F7
        0x4A => SPECIAL | 0x23,                                          // F8
        0x4B => SPECIAL | 0x24,                                          // F9
        0x4C => SPECIAL | 0x25,                                          // F10
        0x4D => SPECIAL | 0x1A,                                          // NUMLOCK
        0x4E => SPECIAL | 0x1B,                                          // SCROLLLOCK
        0x4F => SPECIAL | 0x8D,                                          // KP_7
        0x50 => SPECIAL | 0x8E,                                          // KP_8
        0x51 => SPECIAL | 0x8F,                                          // KP_9
        0x52 => SPECIAL | 0x83,                                          // KP_SUBTRACT
        0x53 => SPECIAL | 0x8A,                                          // KP_4
        0x54 => SPECIAL | 0x8B,                                          // KP_5
        0x55 => SPECIAL | 0x8C,                                          // KP_6
        0x56 => SPECIAL | 0x85,                                          // KP_ADD
        0x57 => SPECIAL | 0x87,                                          // KP_1
        0x58 => SPECIAL | 0x88,                                          // KP_2
        0x59 => SPECIAL | 0x89,                                          // KP_3
        0x5A => SPECIAL | 0x86,                                          // KP_0
        0x5B => SPECIAL | 0x84,                                          // KP_PERIOD
        0x5E => 0xA7,                                                    // SECTION
        0x5F => SPECIAL | 0x26,                                          // F11
        0x60 => SPECIAL | 0x27,                                          // F12
        0x67 => 0x2C,                                                    // COMMA
        0x68 => SPECIAL | 0x06,                                          // KP_ENTER
        0x69 => SPECIAL | 0x16,                                          // CTRL (Right)
        0x6A => SPECIAL | 0x82,                                          // KP_DIVIDE
        0x6B => SPECIAL | 0x0A,                                          // PRINT
        0x6C => SPECIAL | 0x18,                                          // ALT (Right)
        0x6D => SPECIAL | 0x05,                                          // ENTER
        0x6E => SPECIAL | 0x0D,                                          // HOME
        0x6F => SPECIAL | 0x10,                                          // UP
        0x70 => SPECIAL | 0x13,                                          // PAGEUP
        0x71 => SPECIAL | 0x0F,                                          // LEFT
        0x72 => SPECIAL | 0x11,                                          // RIGHT
        0x73 => SPECIAL | 0x0E,                                          // END
        0x74 => SPECIAL | 0x12,                                          // DOWN
        0x75 => SPECIAL | 0x14,                                          // PAGEDOWN
        0x76 => SPECIAL | 0x07,                                          // INSERT
        0x77 => SPECIAL | 0x08,                                          // KEY_DELETE
        0x79 => SPECIAL | 0x52,                                          // VOLUMEMUTE
        0x7A => SPECIAL | 0x51,                                          // VOLUMEDOWN
        0x7B => SPECIAL | 0x53,                                          // VOLUMEUP
        0x7D => 0x3D,                                                    // EQUAL
        0x7F => SPECIAL | 0x09,                                          // PAUSE
        0x80 => SPECIAL | 0x62,                                          // LAUNCH0
        0x81 => 0x2C,                                                    // COMMA
        0x84 => 0xA5,                                                    // YEN
        0x85 => SPECIAL | 0x17,                                          // META (Left)
        0x86 => SPECIAL | 0x17,                                          // META (Right)
        0x87 => SPECIAL | 0x42,                                          // MENU
        0xA6 => SPECIAL | 0x48,                                          // BACK
        0xA7 => SPECIAL | 0x49,                                          // FORWARD
        0xB5 => SPECIAL | 0x4B,                                          // REFRESH
        0xBF..=0xD5 => SPECIAL | (0x28 + u32::from(x11_keycode - 0xBF)), // F13..F35
        _ => 0,
    }
}

/// Maps an X11 keysym (from XKB lookup) to Godot's logical `Key` value.
pub(super) fn logical_keycode(keysym: u32, fallback_physical: u32) -> u32 {
    const SPECIAL: u32 = 1 << 22;
    match keysym {
        0 => fallback_physical,
        0x20..=0x7E => {
            let ch = (keysym as u8 as char).to_ascii_uppercase();
            ch as u32
        }
        0x00A5 => 0xA5,                                          // YEN
        0x00A7 => 0xA7,                                          // SECTION
        0xFF1B => SPECIAL | 0x01,                                // Escape
        0xFF09 | 0xFF89 => SPECIAL | 0x02,                       // Tab / KP_Tab
        0xFE20 => SPECIAL | 0x03,                                // ISO_Left_Tab -> BACKTAB
        0xFF08 => SPECIAL | 0x04,                                // BackSpace
        0xFF0D => SPECIAL | 0x05,                                // Return
        0xFF8D => SPECIAL | 0x06,                                // KP_Enter
        0xFF63 | 0xFF9E => SPECIAL | 0x07,                       // Insert / KP_Insert
        0xFFFF | 0xFF0B | 0xFF9F => SPECIAL | 0x08,              // Delete / Clear / KP_Delete
        0xFF13 => SPECIAL | 0x09,                                // Pause
        0xFF61 => SPECIAL | 0x0A,                                // Print
        0xFF9D => SPECIAL | 0x0C,                                // KP_Begin -> CLEAR
        0xFF50 | 0xFF95 => SPECIAL | 0x0D,                       // Home / KP_Home
        0xFF57 | 0xFF9C => SPECIAL | 0x0E,                       // End / KP_End
        0xFF51 | 0xFF96 => SPECIAL | 0x0F,                       // Left / KP_Left
        0xFF52 | 0xFF97 => SPECIAL | 0x10,                       // Up / KP_Up
        0xFF53 | 0xFF98 => SPECIAL | 0x11,                       // Right / KP_Right
        0xFF54 | 0xFF99 => SPECIAL | 0x12,                       // Down / KP_Down
        0xFF55 | 0xFF9A => SPECIAL | 0x13,                       // Prior / KP_Page_Up
        0xFF56 | 0xFF9B => SPECIAL | 0x14,                       // Next / KP_Page_Down
        0xFFE1 | 0xFFE2 | 0xFFE6 => SPECIAL | 0x15,              // Shift_L / Shift_R / Shift_Lock
        0xFFE3 | 0xFFE4 => SPECIAL | 0x16,                       // Control_L / Control_R
        0xFFE7 | 0xFFE8 | 0xFFEB | 0xFFEC => SPECIAL | 0x17,     // Meta / Super
        0xFFE9 | 0xFFEA => SPECIAL | 0x18,                       // Alt_L / Alt_R
        0xFFE5 => SPECIAL | 0x19,                                // Caps_Lock
        0xFF7F => SPECIAL | 0x1A,                                // Num_Lock
        0xFF14 => SPECIAL | 0x1B,                                // Scroll_Lock
        0xFFBE..=0xFFE0 => SPECIAL | (0x1C + (keysym - 0xFFBE)), // F1..F35
        0xFF67 => SPECIAL | 0x42,                                // Menu
        0xFFED | 0xFFEE => SPECIAL | 0x44,                       // Hyper
        0xFF6A => SPECIAL | 0x45,                                // Help
        0xFF80 => 0x20,                                          // KP_Space
        0xFFBD => 0x3D,                                          // KP_Equal
        0xFFAC => 0x2C,                                          // KP_Separator
        0xFFAE => SPECIAL | 0x84,                                // KP_Decimal
        0xFFAA => SPECIAL | 0x81,                                // KP_Multiply
        0xFFAF => SPECIAL | 0x82,                                // KP_Divide
        0xFFAD => SPECIAL | 0x83,                                // KP_Subtract
        0xFFAB => SPECIAL | 0x85,                                // KP_Add
        0xFFB0..=0xFFB9 => SPECIAL | (0x86 + (keysym - 0xFFB0)), // KP_0..KP_9
        0x1008_FF26 => SPECIAL | 0x48,                           // XF86Back
        0x1008_FF27 => SPECIAL | 0x49,                           // XF86Forward
        0x1008_FF28 => SPECIAL | 0x4A,                           // XF86Stop
        0x1008_FF29 => SPECIAL | 0x4B,                           // XF86Refresh
        0x1008_FF11 => SPECIAL | 0x51,                           // XF86AudioLowerVolume
        0x1008_FF12 => SPECIAL | 0x52,                           // XF86AudioMute
        0x1008_FF13 => SPECIAL | 0x53,                           // XF86AudioRaiseVolume
        0x1008_FF14 => SPECIAL | 0x54,                           // XF86AudioPlay
        0x1008_FF15 => SPECIAL | 0x55,                           // XF86AudioStop
        0x1008_FF16 => SPECIAL | 0x56,                           // XF86AudioPrev
        0x1008_FF17 => SPECIAL | 0x57,                           // XF86AudioNext
        0x1008_FF1C => SPECIAL | 0x58,                           // XF86AudioRecord
        _ => {
            if let Some(c) = kbvm::Keysym(keysym).char() {
                c.to_uppercase().next().map_or(fallback_physical, u32::from)
            } else {
                fallback_physical
            }
        }
    }
}
