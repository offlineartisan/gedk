//! Zero-dependency JSON formatting primitives shared by the dynamic ABI,
//! dev telemetry, and standalone smoke-test writers.

use std::fmt::Write as _;

/// Appends a JSON-escaped, double-quoted string to `out`.
pub(crate) fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Appends `"key":"val"` (prefixed with `,` unless `first`) to `out`.
pub(crate) fn push_kv_str(out: &mut String, key: &str, val: &str, first: bool) {
    if !first {
        out.push(',');
    }
    push_json_str(out, key);
    out.push(':');
    push_json_str(out, val);
}

/// Appends a finite `f64` as a JSON number, or `"0.0"` for `NaN` / `±Infinity`.
pub(crate) fn push_json_f64(out: &mut String, v: f64) {
    if v.is_finite() {
        let _ = write!(out, "{v}");
    } else {
        out.push_str("0.0");
    }
}

/// Appends a finite `f64` as a JSON number, or `"null"` for `NaN` / `±Infinity`.
pub(crate) fn push_json_f64_or_null(out: &mut String, v: f64) {
    if v.is_finite() {
        let _ = write!(out, "{v}");
    } else {
        out.push_str("null");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_quotes_backslashes_and_control_characters() {
        let mut out = String::new();
        push_json_str(&mut out, "a\"b\\c\nd\re\tf\x00\x08\x1f");
        assert_eq!(out, r#""a\"b\\c\nd\re\tf\u0000\u0008\u001f""#);
    }

    #[test]
    fn preserves_plain_ascii_and_unicode() {
        let mut out = String::new();
        push_json_str(&mut out, "Gain (dB) — µs");
        assert_eq!(out, "\"Gain (dB) — µs\"");
    }

    #[test]
    fn formats_finite_and_non_finite_floats_consistently() {
        let mut zero_fallback = String::new();
        for (i, v) in [0.0, -12.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY]
            .into_iter()
            .enumerate()
        {
            if i > 0 {
                zero_fallback.push(',');
            }
            push_json_f64(&mut zero_fallback, v);
        }
        assert_eq!(zero_fallback, "0,-12.5,0.0,0.0,0.0");

        let mut null_fallback = String::new();
        for (i, v) in [1.25, f64::NAN, f64::INFINITY, f64::NEG_INFINITY]
            .into_iter()
            .enumerate()
        {
            if i > 0 {
                null_fallback.push(',');
            }
            push_json_f64_or_null(&mut null_fallback, v);
        }
        assert_eq!(null_fallback, "1.25,null,null,null");
    }

    #[test]
    fn formats_key_value_string_pairs_with_leading_comma_control() {
        let mut out = String::from("{");
        push_kv_str(&mut out, "a", "1\"2", true);
        push_kv_str(&mut out, "b", "x\\y", false);
        out.push('}');
        assert_eq!(out, r#"{"a":"1\"2","b":"x\\y"}"#);
    }
}
