//! Byte offsets to 1-based line/column numbers and LSP UTF-16/UTF-8 positions.

/// Line start offsets for one source text.
#[derive(Debug, Clone)]
pub struct LineIndex {
    starts: Vec<u32>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i as u32 + 1);
            }
        }
        Self { starts }
    }

    /// Number of lines in the source text.
    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// 1-based line and character column for a byte offset.
    pub fn line_col(&self, text: &str, offset: u32) -> (u32, u32) {
        let line = self.line_index(offset);
        let start = self.starts[line] as usize;
        let end = clamp_char_boundary(text, offset as usize);
        let column = text
            .get(start..end)
            .map_or(end.saturating_sub(start), |s| s.chars().count());
        (line as u32 + 1, column as u32 + 1)
    }

    /// 0-based line and UTF-16 code unit column for a byte offset.
    pub fn utf16_line_col(&self, text: &str, offset: u32) -> (u32, u32) {
        let line = self.line_index(offset);
        let start = self.starts[line] as usize;
        let end = clamp_char_boundary(text, offset as usize);
        let units = text
            .get(start..end)
            .map_or(0, |s| s.encode_utf16().count());
        (line as u32, units as u32)
    }

    /// 0-based line and UTF-8 byte column for a byte offset.
    pub fn utf8_line_col(&self, text: &str, offset: u32) -> (u32, u32) {
        let line = self.line_index(offset);
        let start = self.starts[line] as usize;
        let end = clamp_char_boundary(text, offset as usize);
        (line as u32, end.saturating_sub(start) as u32)
    }

    /// Converts a 0-based line and UTF-16 code unit offset into a byte offset.
    pub fn offset_from_utf16(&self, text: &str, line: u32, character: u32) -> usize {
        let Some((line_start, line_end)) = self.line_bounds(text, line) else {
            return text.len();
        };
        let slice = &text[line_start..line_end];
        let mut units = 0u32;
        for (byte_idx, ch) in slice.char_indices() {
            if units >= character {
                return line_start + byte_idx;
            }
            units += ch.len_utf16() as u32;
        }
        line_end
    }

    /// Converts a 0-based line and UTF-8 byte column into a byte offset.
    pub fn offset_from_utf8(&self, text: &str, line: u32, character: u32) -> usize {
        let Some((line_start, line_end)) = self.line_bounds(text, line) else {
            return text.len();
        };
        let target = (line_start + character as usize).min(line_end);
        clamp_char_boundary(text, target)
    }

    fn line_index(&self, offset: u32) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        }
    }

    /// Half-open byte range `(start, end)` for 0-based `line`, excluding any line ending.
    pub fn line_bounds(&self, text: &str, line: u32) -> Option<(usize, usize)> {
        let idx = line as usize;
        if idx >= self.starts.len() {
            return None;
        }
        let start = (self.starts[idx] as usize).min(text.len());
        let end = if idx + 1 < self.starts.len() {
            let next = (self.starts[idx + 1] as usize).min(text.len());
            let mut trim = next;
            if trim > start && text.as_bytes()[trim - 1] == b'\n' {
                trim -= 1;
            }
            if trim > start && text.as_bytes()[trim - 1] == b'\r' {
                trim -= 1;
            }
            trim
        } else {
            text.len()
        };
        Some((start, end))
    }
}

/// Computes a sensible token end byte offset starting at `start`.
pub fn token_end(text: &str, start: u32) -> u32 {
    let len = text.len();
    let idx = clamp_char_boundary(text, start as usize);
    if idx >= len {
        return len as u32;
    }
    let rest = &text[idx..];
    let Some(first) = rest.chars().next() else {
        return len as u32;
    };

    if first == '_' || first == '$' || first.is_alphabetic() {
        let end = rest
            .char_indices()
            .find(|&(_, c)| !(c == '_' || c == '$' || c.is_alphanumeric()))
            .map_or(rest.len(), |(i, _)| i);
        return (idx + end) as u32;
    }

    if first.is_ascii_digit() {
        let end = rest
            .char_indices()
            .find(|&(_, c)| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
            .map_or(rest.len(), |(i, _)| i);
        return (idx + end) as u32;
    }

    if first == '"' || first == '\'' || first == '`' {
        let mut escaped = false;
        for (i, ch) in rest.char_indices().skip(1) {
            if ch == '\n' || ch == '\r' {
                return (idx + i) as u32;
            }
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == first {
                return (idx + i + ch.len_utf8()) as u32;
            }
        }
        return (idx + rest.len()) as u32;
    }

    const MULTI_OPS: &[&str] = &[
        ">>>=", ">>>", "===", "!==", "<<=", ">>=", "**=", "&&=", "||=", "??=", "<=", ">=", "==",
        "!=", "&&", "||", "++", "--", "=>", "<<", ">>", "**", "+=", "-=", "*=", "/=", "%=", "&=",
        "|=", "^=",
    ];
    for op in MULTI_OPS {
        if rest.starts_with(op) {
            return (idx + op.len()) as u32;
        }
    }

    (idx + first.len_utf8()) as u32
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut i = offset.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}
