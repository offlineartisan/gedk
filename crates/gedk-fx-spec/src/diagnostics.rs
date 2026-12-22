//! Canonical diagnostic codes and retired-symbol diagnostic rules from `catalog/diagnostics.json`.

use std::sync::OnceLock;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct DiagnosticsCatalog {
    #[serde(rename = "retiredSymbolRules")]
    retired_symbol_rules: Vec<RetiredRule>,
}

#[derive(Debug, Deserialize)]
struct RetiredRule {
    #[serde(rename = "match")]
    matcher: RetiredMatcher,
    code: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum RetiredMatcher {
    Exact { names: Vec<String> },
    Prefix { prefix: String },
    NumberedPrefix { prefix: String },
    FixedDigitsPrefix { prefix: String, digits: usize },
}

fn catalog() -> &'static DiagnosticsCatalog {
    static CATALOG: OnceLock<DiagnosticsCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../../catalog/diagnostics.json"))
            .expect("valid catalog/diagnostics.json")
    })
}

/// If `name` is a retired imperative JSFX/EEL2 symbol, returns `(canonical_code, message)`.
pub fn retired_symbol_diagnostic(name: &str) -> Option<(&'static str, String)> {
    for rule in &catalog().retired_symbol_rules {
        let matched = match &rule.matcher {
            RetiredMatcher::Exact { names } => names.iter().any(|n| n == name),
            RetiredMatcher::Prefix { prefix } => name.starts_with(prefix.as_str()),
            RetiredMatcher::NumberedPrefix { prefix } => name
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())),
            RetiredMatcher::FixedDigitsPrefix { prefix, digits } => name
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| {
                    rest.len() == *digits && rest.bytes().all(|b| b.is_ascii_digit())
                }),
        };
        if matched {
            let msg = rule.message.replace("{name}", name);
            return Some((rule.code.as_str(), msg));
        }
    }
    None
}
