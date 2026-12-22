//! Pure Rust XKB text-format-1 compilation and compositor-owned keyboard state.
//!
//! Wayland, X11, or the standalone `rust-xkb` feature enables kbvm's compiler and XCompose parser.
//! Its dependency requires Rust 1.95.
//! Original source is normalized before compilation: a typed empty group has a
//! real span, while an unspecified trailing group wraps and an interior hole
//! inherits group one. No native keyboard library is loaded or linked.
mod source;

use kbvm::xkb::{
    Context,
    compose::{ComposeTable, FeedResult, State as ComposeState},
    diagnostic::{Diagnostic, DiagnosticHandler, DiagnosticKind},
};

struct DiscardDiagnostics;

impl DiagnosticHandler for DiscardDiagnostics {
    fn filter(&self, _kind: DiagnosticKind, _is_fatal: bool) -> bool {
        false
    }

    fn handle(&mut self, _diag: Diagnostic) {}
}
use kbvm::{Components, GroupIndex, Keycode, Keysym, ModifierMask, lookup::LookupTable};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Error(pub String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

struct Key {
    level_zero: [u32; 4],
    groups: u8,
    inherit_mask: u8,
    repeat: bool,
}

/// Immutable compiled keymap. Keycodes at this boundary are evdev codes.
pub struct Keymap {
    table: LookupTable,
    keys: HashMap<Keycode, Key>,
    names: Vec<Option<String>>,
    marker: u32,
}

/// The independent observations used by the Wayland keyboard backend.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct Lookup {
    pub key_layout_count: u32,
    pub effective_group: u32,
    pub one_sym: u32,
    pub level_zero: u32,
    pub utf32: u32,
    pub uppercase_utf32: u32,
    pub repeat: bool,
    pub modifier_mask: u32,
}

/// Builds a `kbvm` XKB context including FreeBSD's `/usr/local/share/X11/xkb` search path
/// alongside `kbvm`'s default `/usr/share/X11/xkb`.
pub(crate) fn default_kbvm_context() -> Context {
    #[cfg_attr(not(target_os = "freebsd"), allow(unused_mut))]
    let mut builder = Context::builder();
    #[cfg(target_os = "freebsd")]
    builder.append_path("/usr/local/share/X11/xkb");
    builder.build()
}

fn only<T>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

impl Keymap {
    pub fn compile(text: &[u8]) -> Result<Self, Error> {
        Self::compile_impl(text, false).map(|(map, _)| map)
    }

    /// Compile with diagnostic formatter output for parity tooling. Normal
    /// compilation neither formats nor retains this non-serialization text.
    pub fn compile_with_formatted(text: &[u8]) -> Result<(Self, String), Error> {
        Self::compile_impl(text, true).map(|(map, formatted)| (map, formatted.unwrap()))
    }

    fn compile_impl(text: &[u8], formatted: bool) -> Result<(Self, Option<String>), Error> {
        let text = std::str::from_utf8(text).map_err(|e| Error(e.to_string()))?;
        let source = source::Source::new(text.trim_end_matches('\0'));
        let map = Context::default()
            .keymap_from_bytes(DiscardDiagnostics, None, source.text.as_bytes())
            .map_err(|e| Error(e.to_string()))?;
        // Preserve the compiler's original repeat inference and explicit key
        // overrides, before an empty first group receives its synthetic marker.
        let original_repeat = source
            .repeat_source
            .as_ref()
            .map(|original| {
                Context::default()
                    .keymap_from_bytes(DiscardDiagnostics, None, original.as_bytes())
                    .map(|original| {
                        original
                            .keys()
                            .map(|k| (k.keycode(), k.repeats()))
                            .collect::<HashMap<_, _>>()
                    })
                    .map_err(|e| Error(e.to_string()))
            })
            .transpose()?;
        let table = map.to_builder().build_lookup_table();
        let keys: HashMap<_, _> = map
            .keys()
            .map(|k| {
                let mut key = Key {
                    level_zero: [0; 4],
                    groups: 0,
                    inherit_mask: 0,
                    repeat: original_repeat.as_ref().map_or_else(
                        || k.repeats(),
                        |original| original.get(&k.keycode()).copied().unwrap_or(false),
                    ),
                };
                for (i, group) in k.groups().enumerate().take(4) {
                    key.groups += 1;
                    if group.is_none() && i > 0 {
                        key.inherit_mask |= 1 << i;
                        key.level_zero[i] = key.level_zero[0];
                        continue;
                    }
                    let first = group
                        .and_then(|g| g.levels().next())
                        .and_then(|l| l.symbols().first())
                        .map_or(0, |s| s.0);
                    // Aliases and key merges have resolved before marker removal.
                    key.level_zero[i] = if first == source.marker { 0 } else { first };
                }
                (k.keycode(), key)
            })
            .collect();
        let count = keys
            .values()
            .map(|k| usize::from(k.groups))
            .max()
            .unwrap_or(0);
        let mut names = source.names;
        names.resize(count, None);
        let diagnostic = formatted.then(|| map.format().to_string());
        Ok((
            Self {
                table,
                keys,
                names,
                marker: source.marker,
            },
            diagnostic,
        ))
    }

    pub fn layout_names(&self) -> &[Option<String>] {
        &self.names
    }
    pub fn layout_count(&self) -> u32 {
        self.names.len() as u32
    }
    pub fn lookup(&self, state: &State, evdev: u32, label_group: u32) -> Lookup {
        let Some(code) = evdev.checked_add(8).map(Keycode::from_x11) else {
            return Lookup {
                effective_group: u32::MAX,
                ..Default::default()
            };
        };
        let key = self.keys.get(&code);
        let active_group = GroupIndex(state.components.group.0 % self.layout_count().max(1));
        let group = self.table.effective_group(active_group, code);
        let lookup_group =
            if group.is_some_and(|g| key.is_some_and(|k| k.inherit_mask & (1 << g.0) != 0)) {
                GroupIndex(0)
            } else {
                active_group
            };
        let lookup = self.table.lookup(lookup_group, state.components.mods, code);
        let ctrl = lookup.remaining_mods().contains(ModifierMask::CONTROL);
        let raw_sym =
            only(lookup.with_ctrl_fallback(false).into_iter()).map_or(Keysym(0), |s| s.keysym());
        let sym = if raw_sym.0 == self.marker {
            Keysym(0)
        } else {
            raw_sym
        };
        // Explicit physical labels use actual level zero, independently of the
        // key type's default-level mapping and the active state group.
        let plain = self
            .table
            .effective_group(GroupIndex(label_group), code)
            .and_then(|g| {
                let key = key?;
                key.level_zero.get(g.0 as usize).copied()
            })
            .unwrap_or(0);
        // Text can differ from the effective symbol under Control fallback
        // (for example a Cyrillic layout with a Latin group). Reuse the same
        // lookup, and only iterate again when that fallback can apply.
        let text_sym = if ctrl && sym.0 > 127 {
            only(lookup.into_iter()).map_or(Keysym(0), |s| s.keysym())
        } else {
            sym
        };
        let utf32 = text_sym
            .char()
            .map(|c| {
                let c = u32::from(c);
                if ctrl {
                    match c {
                        0x40..=0x7e | 0x20 => c & 0x1f,
                        0x32 => 0,
                        0x33..=0x37 => c - 0x18,
                        0x38 => 0x7f,
                        0x2f => 0x1f,
                        _ => c,
                    }
                } else {
                    c
                }
            })
            .unwrap_or(0);
        Lookup {
            key_layout_count: key.map_or(0, |k| u32::from(k.groups)),
            effective_group: group.map_or(u32::MAX, |g| g.0),
            one_sym: sym.0,
            level_zero: plain,
            utf32,
            uppercase_utf32: sym.to_uppercase().char().map_or(0, u32::from),
            repeat: key.is_some_and(|k| k.repeat),
            modifier_mask: (state.components.mods
                & (ModifierMask::SHIFT
                    | ModifierMask::CONTROL
                    | ModifierMask::MOD1
                    | ModifierMask::MOD4))
                .0,
        }
    }
}

/// Compositor masks replace state; presses do not apply server-side XKB actions.
#[derive(Default)]
pub struct State {
    components: Components,
    repeating: Option<u32>,
}
impl State {
    pub fn update_mask(&mut self, down: u32, latched: u32, locked: u32, group: u32) {
        self.components.mods_pressed = ModifierMask(down);
        self.components.mods_latched = ModifierMask(latched);
        self.components.mods_locked = ModifierMask(locked);
        self.components.group_locked = GroupIndex(group);
        self.components.update_effective();
    }
    pub fn press(&mut self, map: &Keymap, evdev: u32) -> Lookup {
        let value = map.lookup(self, evdev, self.components.group.0);
        if value.repeat {
            self.repeating = Some(evdev);
        }
        value
    }
    pub fn release(&mut self, map: &Keymap, evdev: u32) -> Lookup {
        if self.repeating == Some(evdev) {
            self.repeating = None;
        }
        map.lookup(self, evdev, self.components.group.0)
    }
    pub fn repeat(&self, map: &Keymap) -> Option<Lookup> {
        self.repeating
            .map(|code| map.lookup(self, code, self.components.group.0))
    }
    pub fn repeat_owner(&self) -> Option<u32> {
        self.repeating
    }
    pub fn focus_leave(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ComposeStatus {
    Nothing,
    Composing,
    Composed,
    Cancelled,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Feed {
    Accepted,
    Ignored,
}
/// Owns the locale table and persistent observable status. Releases and ignored
/// modifier presses leave terminal status and composed text intact.
pub struct Compose {
    table: ComposeTable,
    state: ComposeState,
    status: ComposeStatus,
    text: String,
}
impl Compose {
    pub fn locale_from_env() -> String {
        ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "C".into())
    }
    pub fn new(locale: &str) -> Result<Self, Error> {
        let context = Context::default();
        let mut builder = context.compose_table_builder();
        builder.locale(locale);
        let table = builder
            .build(DiscardDiagnostics)
            .ok_or_else(|| Error(format!("could not load Compose table for {locale}")))?;
        let state = table.create_state();
        Ok(Self {
            table,
            state,
            status: ComposeStatus::Nothing,
            text: String::new(),
        })
    }
    pub fn feed(&mut self, sym: u32) -> Feed {
        let sym = Keysym(sym);
        let result = self.table.feed(&mut self.state, sym);
        if result.is_none() && sym.is_modifier() {
            return Feed::Ignored;
        }
        self.text.clear();
        self.status = match result {
            None => ComposeStatus::Nothing,
            Some(FeedResult::Pending) => ComposeStatus::Composing,
            Some(FeedResult::Aborted) => ComposeStatus::Cancelled,
            Some(FeedResult::Composed { string, keysym }) => {
                if let Some(s) = string {
                    self.text.push_str(s);
                } else if let Some(c) = keysym.and_then(Keysym::char) {
                    self.text.push(c);
                }
                ComposeStatus::Composed
            }
        };
        Feed::Accepted
    }
    pub fn release(&self) -> ComposeStatus {
        self.status
    }
    pub fn reset(&mut self) {
        self.state = self.table.create_state();
        self.status = ComposeStatus::Nothing;
        self.text.clear();
    }
    pub fn status(&self) -> ComposeStatus {
        self.status
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}
