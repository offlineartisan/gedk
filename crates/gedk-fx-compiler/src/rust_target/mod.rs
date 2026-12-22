//! Shared Rust-target core used by `native_dsp` and `functional` codegen.

pub(crate) mod config;

use crate::{Diagnostic, Severity};

/// Formats an `f64` value as an unambiguous Rust `f64` literal expression.
pub(crate) fn f64_lit(v: f64) -> String {
    if v.is_nan() {
        return "0.0_f64".to_string();
    }
    if v.is_infinite() {
        return if v.is_sign_positive() {
            "1e308_f64".to_string()
        } else {
            "(-1e308_f64)".to_string()
        };
    }
    if v == 0.0 && v.is_sign_negative() {
        return "(-0.0_f64)".to_string();
    }
    let body = if v == v.trunc() && v.abs() < 1e15 {
        format!("{}.0_f64", v as i64)
    } else {
        let s = format!("{v}");
        if s.contains(['.', 'e', 'E']) {
            format!("{s}_f64")
        } else {
            format!("{s}.0_f64")
        }
    };
    if body.starts_with('-') {
        format!("({body})")
    } else {
        body
    }
}

pub(crate) fn entry_error(entry: &str, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        file: entry.to_string(),
        line: 1,
        column: 1,
        end_line: 1,
        end_column: 1,
        start_offset: 0,
        end_offset: 0,
        severity: Severity::Error,
        code: None,
        message: message.into(),
        related: Vec::new(),
    }
}
