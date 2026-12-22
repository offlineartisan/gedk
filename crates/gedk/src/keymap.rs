//! `Keystroke`, `KeyContext`, `KeyContextPredicate`, `KeyBinding`, and `Keymap`.

use std::collections::BTreeMap;

use gedk_platform::{Modifiers, keycode_to_key_name};

use crate::action::Action;

/// Normalized keyboard stroke (key name + modifier flags + optional produced character).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Keystroke {
    pub key: String,
    pub modifiers: Modifiers,
    pub key_char: Option<String>,
}

impl Keystroke {
    pub fn new(key: impl Into<String>, modifiers: Modifiers) -> Self {
        Self {
            key: key.into().to_ascii_lowercase(),
            modifiers,
            key_char: None,
        }
    }

    pub fn from_keycode(keycode: u32, modifiers: Modifiers, key_char: Option<String>) -> Self {
        Self {
            key: keycode_to_key_name(keycode),
            modifiers,
            key_char,
        }
    }

    /// Parses a keystroke specification like `"ctrl-shift-s"`, `"cmd-k"`, `"alt-enter"`, or `"escape"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err("empty keystroke specification".to_string());
        }
        let mut modifiers = Modifiers::empty();
        let mut key: Option<String> = None;

        for part in trimmed.split('-') {
            let token = part.trim().to_ascii_lowercase();
            match token.as_str() {
                "ctrl" | "control" => modifiers |= Modifiers::CTRL,
                "shift" => modifiers |= Modifiers::SHIFT,
                "alt" | "opt" | "option" => modifiers |= Modifiers::ALT,
                "cmd" | "super" | "meta" | "win" => modifiers |= Modifiers::META,
                "secondary" => {
                    if cfg!(target_os = "macos") {
                        modifiers |= Modifiers::META;
                    } else {
                        modifiers |= Modifiers::CTRL;
                    }
                }
                "" => {
                    // Handle literal '-' key in specs like "ctrl--".
                    key = Some("-".to_string());
                }
                other => {
                    let canonical = match other {
                        "esc" => "escape",
                        "return" => "enter",
                        "del" => "delete",
                        "pgup" => "pageup",
                        "pgdn" => "pagedown",
                        _ => other,
                    };
                    key = Some(canonical.to_string());
                }
            }
        }

        let key = key.ok_or_else(|| format!("missing key in keystroke specification {spec:?}"))?;
        Ok(Self {
            key,
            modifiers,
            key_char: None,
        })
    }

    /// Matches ignoring `key_char` (only `key` and `modifiers`).
    pub fn matches(&self, incoming: &Keystroke) -> bool {
        self.key == incoming.key && self.modifiers == incoming.modifiers
    }
}

/// Hierarchical context identifiers attached to an element in the dispatch tree (e.g. `"Editor"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyContext {
    entries: BTreeMap<String, Option<String>>,
}

impl KeyContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses space-separated context tokens (e.g. `"Workspace Editor mode=normal"`).
    pub fn parse(spec: &str) -> Self {
        let mut ctx = Self::new();
        for token in spec.split_whitespace() {
            if let Some((k, v)) = token.split_once('=') {
                ctx.set(k, v);
            } else {
                ctx.add(token);
            }
        }
        ctx
    }

    pub fn add(&mut self, identifier: impl Into<String>) {
        self.entries.insert(identifier.into(), None);
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.entries.insert(key.into(), Some(value.into()));
    }

    pub fn contains(&self, identifier: &str) -> bool {
        self.entries.contains_key(identifier)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).and_then(|v| v.as_deref())
    }
}

/// Boolean predicate evaluated against a stack of [`KeyContext`]s.
///
/// Supports `Identifier`, `key == value`, `!Expr`, `Expr && Expr`, `Expr || Expr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyContextPredicate {
    Identifier(String),
    Equal(String, String),
    Not(Box<KeyContextPredicate>),
    And(Box<KeyContextPredicate>, Box<KeyContextPredicate>),
    Or(Box<KeyContextPredicate>, Box<KeyContextPredicate>),
}

impl KeyContextPredicate {
    pub fn parse(input: &str) -> Result<Self, String> {
        let s = input.trim();
        if s.is_empty() {
            return Err("empty key context predicate".to_string());
        }
        // Lowest precedence: ||
        if let Some((lhs, rhs)) = split_top_level(s, "||") {
            return Ok(Self::Or(
                Box::new(Self::parse(lhs)?),
                Box::new(Self::parse(rhs)?),
            ));
        }
        // Next precedence: &&
        if let Some((lhs, rhs)) = split_top_level(s, "&&") {
            return Ok(Self::And(
                Box::new(Self::parse(lhs)?),
                Box::new(Self::parse(rhs)?),
            ));
        }
        // Parenthesized expression
        if s.starts_with('(') && s.ends_with(')') && matching_outer_parens(s) {
            return Self::parse(&s[1..s.len() - 1]);
        }
        // Unary !
        if let Some(rest) = s.strip_prefix('!') {
            return Ok(Self::Not(Box::new(Self::parse(rest)?)));
        }
        // Equality key == value
        if let Some((k, v)) = s.split_once("==") {
            return Ok(Self::Equal(k.trim().to_string(), v.trim().to_string()));
        }
        Ok(Self::Identifier(s.to_string()))
    }

    /// Evaluates this predicate against a stack of contexts (outermost to innermost).
    pub fn eval(&self, stack: &[KeyContext]) -> bool {
        match self {
            Self::Identifier(id) => stack.iter().any(|ctx| ctx.contains(id)),
            Self::Equal(k, v) => stack
                .iter()
                .rev()
                .find_map(|ctx| ctx.get(k))
                .is_some_and(|val| val == v),
            Self::Not(inner) => !inner.eval(stack),
            Self::And(a, b) => a.eval(stack) && b.eval(stack),
            Self::Or(a, b) => a.eval(stack) || b.eval(stack),
        }
    }
}

fn matching_outer_parens(s: &str) -> bool {
    let mut depth = 0i32;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && i + 1 < s.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn split_top_level<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let op_bytes = op.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i + op_bytes.len() <= bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && &bytes[i..i + op_bytes.len()] == op_bytes => {
                return Some((&s[..i], &s[i + op_bytes.len()..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Binding from one or more keystrokes (chord) in an optional context to an [`Action`].
#[derive(Debug)]
pub struct KeyBinding {
    pub keystrokes: Vec<Keystroke>,
    pub action: Box<dyn Action>,
    pub context: Option<KeyContextPredicate>,
}

impl KeyBinding {
    /// Creates a binding from a whitespace-separated chord string (e.g. `"ctrl-s"` or `"ctrl-k ctrl-s"`).
    pub fn new(keystrokes: &str, action: impl Action, context: Option<&str>) -> Self {
        let parsed: Vec<Keystroke> = keystrokes
            .split_whitespace()
            .map(|tok| {
                Keystroke::parse(tok)
                    .unwrap_or_else(|e| panic!("invalid keybinding {keystrokes:?}: {e}"))
            })
            .collect();
        assert!(
            !parsed.is_empty(),
            "keybinding must contain at least one keystroke"
        );
        let predicate = context.map(|c| {
            KeyContextPredicate::parse(c)
                .unwrap_or_else(|e| panic!("invalid key context predicate {c:?}: {e}"))
        });
        Self {
            keystrokes: parsed,
            action: Box::new(action),
            context: predicate,
        }
    }
}

/// Result of attempting to match a pending chord sequence against a [`Keymap`].
#[derive(Debug)]
pub enum KeyMatchResult {
    /// One or more bindings matched completely (highest-priority action first).
    Matched(Vec<Box<dyn Action>>),
    /// At least one multi-stroke chord shares this prefix; keep waiting for the next stroke.
    Pending,
    /// No binding matched.
    None,
}

/// Registry of [`KeyBinding`]s evaluated against an element's active [`KeyContext`] stack.
#[derive(Debug, Default)]
pub struct Keymap {
    bindings: Vec<KeyBinding>,
}

impl Keymap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_bindings(&mut self, bindings: impl IntoIterator<Item = KeyBinding>) {
        self.bindings.extend(bindings);
    }

    pub fn clear(&mut self) {
        self.bindings.clear();
    }

    /// Evaluates `pending_keystrokes` against `context_stack` (outermost to innermost).
    /// Later-registered bindings take precedence over earlier ones; bindings with matching
    /// predicates take precedence over global bindings.
    pub fn match_keystrokes(
        &self,
        pending_keystrokes: &[Keystroke],
        context_stack: &[KeyContext],
    ) -> KeyMatchResult {
        if pending_keystrokes.is_empty() {
            return KeyMatchResult::None;
        }
        let mut matched_contextual: Vec<Box<dyn Action>> = Vec::new();
        let mut matched_global: Vec<Box<dyn Action>> = Vec::new();
        let mut has_pending_prefix = false;

        // Walk in reverse registration order so newer bindings override older ones.
        for binding in self.bindings.iter().rev() {
            let context_ok = match &binding.context {
                Some(pred) => pred.eval(context_stack),
                None => true,
            };
            if !context_ok {
                continue;
            }
            if binding.keystrokes.len() == pending_keystrokes.len()
                && binding
                    .keystrokes
                    .iter()
                    .zip(pending_keystrokes.iter())
                    .all(|(b, k)| b.matches(k))
            {
                if binding.context.is_some() {
                    matched_contextual.push(binding.action.boxed_clone());
                } else {
                    matched_global.push(binding.action.boxed_clone());
                }
            } else if binding.keystrokes.len() > pending_keystrokes.len()
                && binding
                    .keystrokes
                    .iter()
                    .zip(pending_keystrokes.iter())
                    .all(|(b, k)| b.matches(k))
            {
                has_pending_prefix = true;
            }
        }

        matched_contextual.extend(matched_global);
        if !matched_contextual.is_empty() {
            KeyMatchResult::Matched(matched_contextual)
        } else if has_pending_prefix {
            KeyMatchResult::Pending
        } else {
            KeyMatchResult::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::actions!(test_km, [Save, SaveAll, Quit]);

    #[test]
    fn keystroke_parse_and_context_predicates_and_chords() {
        let mut km = Keymap::new();
        km.add_bindings([
            KeyBinding::new("ctrl-q", Quit, None),
            KeyBinding::new("ctrl-s", Save, Some("Editor && !ReadOnly")),
            KeyBinding::new("ctrl-k ctrl-s", SaveAll, Some("Editor")),
        ]);

        let editor = vec![KeyContext::parse("Workspace Editor")];
        let readonly_editor = vec![KeyContext::parse("Workspace Editor ReadOnly")];

        // Context match succeeds in writable Editor.
        let ks_save = Keystroke::parse("ctrl-s").unwrap();
        match km.match_keystrokes(std::slice::from_ref(&ks_save), &editor) {
            KeyMatchResult::Matched(actions) => assert_eq!(actions[0].name(), "test_km::Save"),
            other => panic!("expected Save match, got {other:?}"),
        }
        // Predicate !ReadOnly blocks Save in ReadOnly Editor.
        assert!(matches!(
            km.match_keystrokes(&[ks_save], &readonly_editor),
            KeyMatchResult::None
        ));

        // Multi-stroke chord: first stroke returns Pending, second returns Matched(SaveAll).
        let ks_k = Keystroke::parse("ctrl-k").unwrap();
        let ks_s = Keystroke::parse("ctrl-s").unwrap();
        assert!(matches!(
            km.match_keystrokes(std::slice::from_ref(&ks_k), &editor),
            KeyMatchResult::Pending
        ));
        match km.match_keystrokes(&[ks_k, ks_s], &editor) {
            KeyMatchResult::Matched(actions) => assert_eq!(actions[0].name(), "test_km::SaveAll"),
            other => panic!("expected SaveAll chord match, got {other:?}"),
        }
    }
}
