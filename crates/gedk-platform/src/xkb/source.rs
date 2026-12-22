//! Preserve information that kbvm's resolved map discards. This lexer operates on
//! compositor text-format-1 maps, before the compiler sees empty groups or strings.

// An internal, non-Unicode keysym keeps explicitly typed empty groups alive in
// the compiler. It is never exposed by lookup. Choose an unused value per map.
pub(super) struct Source {
    pub text: String,
    pub names: Vec<Option<String>>,
    pub marker: u32,
    pub repeat_source: Option<String>,
}

fn tokens(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b if b.is_ascii_whitespace() || b == 0 => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && &bytes[i..i + 2] != b"*/" {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'"' => {
                i += 1;
                let mut value = Vec::new();
                while i < bytes.len() && bytes[i] != b'"' {
                    let mut b = bytes[i];
                    i += 1;
                    if b == b'\\' && i < bytes.len() {
                        b = bytes[i];
                        i += 1;
                        if (b'0'..=b'7').contains(&b) {
                            let mut n = u32::from(b - b'0');
                            // XKB accepts a leading zero plus three octal digits.
                            let limit = if b == b'0' { 3 } else { 2 };
                            for _ in 0..limit {
                                if i == bytes.len() || !(b'0'..=b'7').contains(&bytes[i]) {
                                    break;
                                }
                                n = n * 8 + u32::from(bytes[i] - b'0');
                                i += 1;
                            }
                            b = n as u8;
                        } else {
                            b = match b {
                                b'n' => b'\n',
                                b'r' => b'\r',
                                b't' => b'\t',
                                b'b' => 8,
                                b'f' => 12,
                                b'v' => 11,
                                b'e' => 27,
                                _ => b,
                            };
                        }
                    }
                    value.push(b);
                }
                if i < bytes.len() {
                    i += 1;
                }
                let mut quoted = String::from("\"");
                for c in String::from_utf8_lossy(&value).chars() {
                    let b = c as u32;
                    match b {
                        34 => quoted.push_str("\\\""),
                        92 => quoted.push_str("\\\\"),
                        0..=31 | 127 => quoted.push_str(&format!("\\{b:03o}")),
                        _ => quoted.push(c),
                    }
                }
                quoted.push('"');
                out.push(quoted);
            }
            b'<' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                i = (i + 1).min(bytes.len());
                out.push(text[start..i].to_owned());
            }
            b if b.is_ascii_alphanumeric() || b == b'_' => {
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                out.push(text[start..i].to_owned());
            }
            _ => {
                i += text[i..].chars().next().unwrap().len_utf8();
                out.push(text[start..i].to_owned());
            }
        }
    }
    out
}

fn group(token: &str) -> Option<usize> {
    (if token
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("Group"))
    {
        &token[5..]
    } else {
        token
    })
    .parse::<usize>()
    .ok()?
    .checked_sub(1)
    .filter(|n| *n < 4)
}

fn unquote(token: &str) -> String {
    // Reuse the canonical lexer to decode only the printable metadata escapes.
    let mut out = String::new();
    let mut chars = token[1..token.len() - 1].chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(c) = chars.next() else {
            break;
        };
        if ('0'..='7').contains(&c) {
            let digits: String = [Some(c), chars.next(), chars.next()]
                .into_iter()
                .flatten()
                .collect();
            if let Ok(n) = u32::from_str_radix(&digits, 8)
                && let Some(c) = char::from_u32(n)
            {
                out.push(c);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn number(token: &str) -> Option<u32> {
    token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
        .map_or_else(
            || token.parse().ok(),
            |hex| u32::from_str_radix(hex, 16).ok(),
        )
}

fn join_tokens(tokens: &[String]) -> String {
    let mut text = String::with_capacity(tokens.iter().map(|t| t.len() + 1).sum());
    for (i, token) in tokens.iter().enumerate() {
        if i != 0 {
            text.push(' ');
        }
        text.push_str(token);
        if token == ";" {
            text.push('\n');
        }
    }
    text
}

impl Source {
    pub fn new(text: &str) -> Self {
        let t = tokens(text);
        let mut marker = 0x1fff_ffff;
        while t.iter().any(|s| number(s) == Some(marker)) {
            marker -= 1;
        }
        let mut result = Self {
            text: String::new(),
            names: Vec::new(),
            marker,
            repeat_source: None,
        };
        let mut output = Vec::new();
        let mut i = 0;
        let mut brace_depth = 0;
        let mut symbols_depth = None;
        let mut symbols_pending = false;
        let mut inherited_types = [false; 4];
        let mut inherited_shared_type = false;
        let mut repeat_changed = false;
        while i < t.len() {
            if t[i].eq_ignore_ascii_case("xkb_symbols") {
                symbols_pending = true;
            }
            if t[i] == "{" {
                brace_depth += 1;
                if symbols_pending {
                    symbols_pending = false;
                    symbols_depth = Some(brace_depth);
                    inherited_types = [false; 4];
                    inherited_shared_type = false;
                }
            } else if t[i] == "}" {
                if symbols_depth == Some(brace_depth) {
                    symbols_depth = None;
                }
                brace_depth -= 1;
            }
            let in_symbols = symbols_depth == Some(brace_depth);
            if in_symbols
                && t[i].eq_ignore_ascii_case("key")
                && t.get(i + 1).map(String::as_str) == Some(".")
                && t.get(i + 2).is_some_and(|s| s.eq_ignore_ascii_case("type"))
            {
                if t.get(i + 3).map(String::as_str) == Some("=") {
                    inherited_shared_type = t.get(i + 4).is_some_and(|s| s.starts_with('"'));
                } else if t.get(i + 3).map(String::as_str) == Some("[")
                    && t.get(i + 5).map(String::as_str) == Some("]")
                    && t.get(i + 6).map(String::as_str) == Some("=")
                    && t.get(i + 7).is_some_and(|s| s.starts_with('"'))
                    && let Some(g) = group(&t[i + 4])
                {
                    inherited_types[g] = true;
                }
            }

            if in_symbols
                && t[i].eq_ignore_ascii_case("name")
                && t.get(i + 1).map(String::as_str) == Some("[")
                && t.get(i + 3).map(String::as_str) == Some("]")
                && t.get(i + 4).map(String::as_str) == Some("=")
                && t.get(i + 5).is_some_and(|s| s.starts_with('"'))
                && let Some(g) = group(&t[i + 2])
            {
                result.names.resize(result.names.len().max(g + 1), None);
                // Match the compiler's group-name merge rule: augment fills
                // unset names; unqualified/override/replace declarations win.
                let augment = i > 0 && t[i - 1].eq_ignore_ascii_case("augment");
                if !augment || result.names[g].is_none() {
                    result.names[g] = Some(unquote(&t[i + 5]));
                }
            }
            if !in_symbols
                || !t[i].eq_ignore_ascii_case("key")
                || !t.get(i + 1).is_some_and(|s| s.starts_with('<'))
                || t.get(i + 2).map(String::as_str) != Some("{")
            {
                output.push(t[i].clone());
                i += 1;
                continue;
            }
            let start = i + 3;
            let mut end = start;
            let mut depth = 1;
            while end < t.len() {
                match t[end].as_str() {
                    "{" => depth += 1,
                    "}" => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                end += 1;
            }
            let mut symbols: [Option<Vec<String>>; 4] = Default::default();
            let mut types = inherited_types;
            let mut default_type = inherited_shared_type;
            let mut implicit = 0;
            let mut field = start;
            let mut depth = 0;
            for j in start..=end {
                let boundary = j == end || (t[j] == "," && depth == 0);
                if boundary {
                    let f = &t[field..j];
                    if f.first().is_some_and(|s| s.eq_ignore_ascii_case("type")) {
                        if f.get(1).map(String::as_str) == Some("=") {
                            default_type = f.get(2).is_some_and(|s| s.starts_with('"'));
                        } else if f.len() >= 6
                            && let Some(g) = group(&f[2])
                        {
                            types[g] = f[5].starts_with('"');
                        }
                    } else if f.first().is_some_and(|s| s.eq_ignore_ascii_case("symbols"))
                        && f.len() >= 7
                    {
                        if let Some(g) = group(&f[2]) {
                            symbols[g] = Some(f[5..].to_vec());
                        }
                    } else if f.first().map(String::as_str) == Some("[") && implicit < 4 {
                        symbols[implicit] = Some(f.to_vec());
                        implicit += 1;
                    }
                    field = j + 1;
                } else {
                    match t[j].as_str() {
                        "[" | "{" | "(" => depth += 1,
                        "]" | "}" | ")" => depth -= 1,
                        _ => {}
                    }
                }
            }
            let nonempty = |s: &Option<Vec<String>>| {
                s.as_ref().is_some_and(|s| {
                    s.iter().any(|s| {
                        !matches!(s.as_str(), "[" | "]" | "{" | "}" | "," | "NoSymbol")
                            && number(s) != Some(0)
                    })
                })
            };
            let span = (0..4)
                .rev()
                .find(|&g| {
                    nonempty(&symbols[g]) || types[g] || (default_type && symbols[g].is_some())
                })
                .map_or(0, |g| g + 1);
            let is_replace = i > 0 && t[i - 1].eq_ignore_ascii_case("replace");
            output.extend_from_slice(&t[i..end]);
            let mut augment = Vec::new();
            for g in 0..span {
                if nonempty(&symbols[g]) {
                    continue;
                }
                // Leave unspecified groups to the compiler's merge logic.
                // Their inheritance is applied only after the final map exists.
                if symbols[g].is_none() {
                    if types[g] {
                        augment.push(g);
                        repeat_changed |= g == 0;
                    }
                    continue;
                }
                repeat_changed |= g == 0;
                if is_replace {
                    if output.last().map(String::as_str) != Some(",") {
                        output.push(",".into());
                    }
                    output.push(format!("symbols[Group{}] = [ 0x{marker:x} ]", g + 1));
                } else {
                    // In XKB, `NoSymbol` in override/augment/unqualified merges
                    // never erases an existing symbol from an earlier key
                    // declaration. Use a trailing `augment` so genuinely empty
                    // typed groups retain their span without clobbering prior
                    // symbols.
                    augment.push(g);
                }
            }
            output.push("}".into());
            output.push(";".into());
            // A type-only declaration creates a span but must not overwrite
            // existing symbols from an earlier key definition or alias.
            for g in augment {
                output.push(format!(
                    "augment key {} {{ symbols[Group{}] = [ 0x{marker:x} ] }} ;",
                    t[i + 1],
                    g + 1
                ));
            }
            i = end + 1;
            if t.get(i).map(String::as_str) == Some(";") {
                i += 1;
            }
        }
        // Repeat inference examines the first group's first level. A marker
        // there must not replace the original symbols when deriving repeat.
        result.repeat_source = repeat_changed.then(|| join_tokens(&t));
        result.text = join_tokens(&output);
        result
    }
}
