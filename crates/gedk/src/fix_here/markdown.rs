//! Block-level Markdown for agent replies in the Fix-Right-Here transcript.
//!
//! Agent hosts render replies as Markdown, and so does the popup: headings, paragraphs, nested
//! and numbered lists, task items, fenced code, quotes, rules and tables each become one block.
//! A [`crate::elements::TextElement`] holds a single style, so inline emphasis markers are
//! removed, inline code keeps its backticks, and a link reads `text (url)`.

use crate::color::Rgba;
use crate::element::{AnyElement, IntoElement};
use crate::elements::{TextElement, div};
use crate::geometry::{Pixels, px};
use crate::style::{FontWeight, Styled};

const MAX_LIST_DEPTH: usize = 6;
const MAX_TABLE_COLUMN_CHARS: usize = 40;

/// One rendered block of a Markdown document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MdBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
        /// The whole paragraph was one bold span, such as `**Summary**`.
        strong: bool,
    },
    ListItem {
        depth: usize,
        marker: String,
        text: String,
    },
    Code {
        lang: String,
        text: String,
    },
    Quote(String),
    Rule,
}

fn fence_of(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start();
    let ch = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let count = trimmed.chars().take_while(|c| *c == ch).count();
    (count >= 3).then(|| (ch, count, trimmed[count..].trim()))
}

fn heading_of(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let level = trimmed.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    Some((level as u8, rest.trim().trim_end_matches('#').trim_end()))
}

fn is_rule(line: &str) -> bool {
    let trimmed = line.trim();
    let Some(first) = trimmed.chars().next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_')
        && trimmed.chars().filter(|c| *c == first).count() >= 3
        && trimmed.chars().all(|c| c == first || c == ' ')
}

/// `(indent columns, marker, rest)` when `line` opens a list item.
fn list_item_of(line: &str) -> Option<(usize, String, &str)> {
    let indent = line
        .chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum::<usize>();
    let trimmed = line.trim_start();
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    if matches!(first, '-' | '*' | '+') {
        let rest = &trimmed[1..];
        if !rest.starts_with([' ', '\t']) {
            return None;
        }
        let rest = rest.trim_start();
        let lower = rest.get(..3).map(str::to_ascii_lowercase);
        return Some(match lower.as_deref() {
            Some("[ ]") => (indent, "☐".to_string(), rest[3..].trim_start()),
            Some("[x]") => (indent, "☑".to_string(), rest[3..].trim_start()),
            _ => (indent, "•".to_string(), rest),
        });
    }
    if first.is_ascii_digit() {
        let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
        let after = &trimmed[digits..];
        if digits <= 9 && after.starts_with(['.', ')']) && after[1..].starts_with([' ', '\t']) {
            return Some((
                indent,
                format!("{}.", &trimmed[..digits]),
                after[1..].trim_start(),
            ));
        }
    }
    None
}

fn table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner
        .split('|')
        .map(|cell| inline_text(cell.trim()))
        .collect()
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('-')
        && trimmed.contains('|')
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn clip_cell(cell: &str) -> String {
    if cell.chars().count() <= MAX_TABLE_COLUMN_CHARS {
        return cell.to_string();
    }
    let mut out: String = cell.chars().take(MAX_TABLE_COLUMN_CHARS - 1).collect();
    out.push('…');
    out
}

/// Lays a table out as aligned monospace rows.
fn table_text(rows: &[Vec<String>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| clip_cell(cell)).collect())
        .collect();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|col| {
            rows.iter()
                .filter_map(|row| row.get(col))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for (idx, row) in rows.iter().enumerate() {
        let mut line = String::new();
        for (col, width) in widths.iter().enumerate() {
            let cell = row.get(col).map(String::as_str).unwrap_or("");
            line.push_str(cell);
            if col + 1 < columns {
                line.extend(std::iter::repeat_n(
                    ' ',
                    width.saturating_sub(cell.chars().count()) + 2,
                ));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
        if idx == 0 && rows.len() > 1 {
            let rule_len = widths.iter().sum::<usize>() + 2 * columns.saturating_sub(1);
            out.extend(std::iter::repeat_n('─', rule_len));
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn flush_paragraph(lines: &mut Vec<&str>, blocks: &mut Vec<MdBlock>) {
    if lines.is_empty() {
        return;
    }
    let mut joined = String::new();
    for (idx, line) in lines.iter().enumerate() {
        let hard_break = line.ends_with("  ") || line.ends_with('\\');
        joined.push_str(line.trim().trim_end_matches('\\').trim_end());
        if idx + 1 < lines.len() {
            joined.push(if hard_break { '\n' } else { ' ' });
        }
    }
    lines.clear();
    let trimmed = joined.trim();
    let strong = trimmed.len() > 4
        && ((trimmed.starts_with("**") && trimmed.ends_with("**"))
            || (trimmed.starts_with("__") && trimmed.ends_with("__")))
        && !trimmed[2..trimmed.len() - 2].contains(&trimmed[..2]);
    let text = inline_text(trimmed);
    if !text.is_empty() {
        blocks.push(MdBlock::Paragraph { text, strong });
    }
}

/// Splits `src` into blocks. Unclosed code fences run to the end, so a reply that is still
/// being written renders as it grows.
pub(super) fn parse_markdown(src: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = src.lines().collect();
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        if let Some((fence_ch, fence_len, info)) = fence_of(line) {
            flush_paragraph(&mut paragraph, &mut blocks);
            let mut code = Vec::new();
            i += 1;
            while i < lines.len() {
                if let Some((ch, len, rest)) = fence_of(lines[i])
                    && ch == fence_ch
                    && len >= fence_len
                    && rest.is_empty()
                {
                    break;
                }
                code.push(lines[i]);
                i += 1;
            }
            i += 1; // closing fence, or one past the end
            blocks.push(MdBlock::Code {
                lang: info.split_whitespace().next().unwrap_or("").to_string(),
                text: code.join("\n"),
            });
            continue;
        }

        if line.trim().is_empty() {
            flush_paragraph(&mut paragraph, &mut blocks);
            i += 1;
            continue;
        }

        if let Some((level, text)) = heading_of(line) {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(MdBlock::Heading {
                level,
                text: inline_text(text),
            });
            i += 1;
            continue;
        }

        if is_rule(line) && list_item_of(line).is_none() {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }

        if line.trim_start().starts_with('>') {
            flush_paragraph(&mut paragraph, &mut blocks);
            let mut quoted = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('>') {
                let inner = lines[i].trim_start()[1..].trim();
                quoted.push(inline_text(inner));
                i += 1;
            }
            blocks.push(MdBlock::Quote(quoted.join("\n").trim().to_string()));
            continue;
        }

        if line.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]) {
            flush_paragraph(&mut paragraph, &mut blocks);
            let mut rows = vec![table_cells(line)];
            i += 2;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                rows.push(table_cells(lines[i]));
                i += 1;
            }
            blocks.push(MdBlock::Code {
                lang: "table".to_string(),
                text: table_text(&rows),
            });
            continue;
        }

        if let Some((indent, marker, rest)) = list_item_of(line) {
            flush_paragraph(&mut paragraph, &mut blocks);
            let mut text = rest.trim().to_string();
            i += 1;
            // Indented follow-on lines belong to the item.
            while i < lines.len()
                && !lines[i].trim().is_empty()
                && lines[i].starts_with([' ', '\t'])
                && list_item_of(lines[i]).is_none()
                && fence_of(lines[i]).is_none()
            {
                text.push(' ');
                text.push_str(lines[i].trim());
                i += 1;
            }
            blocks.push(MdBlock::ListItem {
                depth: (indent / 2).min(MAX_LIST_DEPTH),
                marker,
                text: inline_text(&text),
            });
            continue;
        }

        paragraph.push(line);
        i += 1;
    }
    flush_paragraph(&mut paragraph, &mut blocks);
    blocks
}

#[derive(Debug, Clone, Copy)]
struct Delim {
    /// Byte range of the delimiter run in the scanned text.
    start: usize,
    end: usize,
    ch: char,
    count: usize,
    can_open: bool,
    can_close: bool,
    matched: bool,
}

/// Removes emphasis markers and rewrites links, leaving code spans untouched.
pub(super) fn inline_text(src: &str) -> String {
    // Pass 1: resolve escapes, links and code spans into `text`, protecting literal ranges.
    let chars: Vec<char> = src.chars().collect();
    let mut text = String::with_capacity(src.len());
    let mut literal: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() && chars[i + 1].is_ascii_punctuation() => {
                let start = text.len();
                text.push(chars[i + 1]);
                literal.push((start, text.len()));
                i += 2;
            }
            '`' => {
                let ticks = chars[i..].iter().take_while(|c| **c == '`').count();
                let mut j = i + ticks;
                let mut close = None;
                while j < chars.len() {
                    if chars[j] == '`' {
                        let run = chars[j..].iter().take_while(|c| **c == '`').count();
                        if run == ticks {
                            close = Some(j);
                            break;
                        }
                        j += run;
                    } else {
                        j += 1;
                    }
                }
                let start = text.len();
                match close {
                    Some(end) => {
                        text.push('`');
                        text.extend(chars[i + ticks..end].iter());
                        text.push('`');
                        i = end + ticks;
                    }
                    None => {
                        text.extend(chars[i..i + ticks].iter());
                        i += ticks;
                    }
                }
                literal.push((start, text.len()));
            }
            '!' | '[' => {
                let image = c == '!';
                let open = if image { i + 1 } else { i };
                if chars.get(open) == Some(&'[')
                    && let Some((label, url, next)) = link_at(&chars, open)
                {
                    let label = inline_text(&label);
                    let start = text.len();
                    if image {
                        text.push_str(&format!("[image: {label}] ({url})"));
                    } else if label.is_empty() || label == url {
                        text.push_str(&url);
                    } else {
                        text.push_str(&format!("{label} ({url})"));
                    }
                    literal.push((start, text.len()));
                    i = next;
                } else {
                    text.push(c);
                    i += 1;
                }
            }
            '<' => {
                let close = chars[i..].iter().position(|c| *c == '>').map(|p| i + p);
                let inner: Option<String> = close.map(|end| chars[i + 1..end].iter().collect());
                match inner {
                    Some(url)
                        if (url.starts_with("http://")
                            || url.starts_with("https://")
                            || url.starts_with("mailto:"))
                            && !url.contains(' ') =>
                    {
                        let start = text.len();
                        text.push_str(&url);
                        literal.push((start, text.len()));
                        i = close.unwrap_or(i) + 1;
                    }
                    _ => {
                        text.push(c);
                        i += 1;
                    }
                }
            }
            _ => {
                text.push(c);
                i += 1;
            }
        }
    }

    // Pass 2: pair emphasis delimiters outside the literal ranges and drop the matched ones.
    let is_literal = |pos: usize| literal.iter().any(|(s, e)| pos >= *s && pos < *e);
    let mut delims: Vec<Delim> = Vec::new();
    let indexed: Vec<(usize, char)> = text.char_indices().collect();
    let mut k = 0;
    while k < indexed.len() {
        let (pos, ch) = indexed[k];
        if !matches!(ch, '*' | '_' | '~') || is_literal(pos) {
            k += 1;
            continue;
        }
        let mut run = 1;
        while k + run < indexed.len() && indexed[k + run].1 == ch && !is_literal(indexed[k + run].0)
        {
            run += 1;
        }
        let before = k.checked_sub(1).map(|p| indexed[p].1);
        let after = indexed.get(k + run).map(|(_, c)| *c);
        let space_before = before.is_none_or(char::is_whitespace);
        let space_after = after.is_none_or(char::is_whitespace);
        let word_before = before.is_some_and(char::is_alphanumeric);
        let word_after = after.is_some_and(char::is_alphanumeric);
        let (mut can_open, mut can_close) = (!space_after, !space_before);
        if ch == '_' {
            // `snake_case` keeps its underscores.
            can_open &= !word_before;
            can_close &= !word_after;
        }
        if ch == '~' && run != 2 {
            can_open = false;
            can_close = false;
        }
        let end = indexed.get(k + run).map(|(p, _)| *p).unwrap_or(text.len());
        delims.push(Delim {
            start: pos,
            end,
            ch,
            count: run.min(3),
            can_open,
            can_close,
            matched: false,
        });
        k += run;
    }
    for closer in 0..delims.len() {
        if !delims[closer].can_close || delims[closer].matched {
            continue;
        }
        let opener = (0..closer).rev().find(|o| {
            let d = &delims[*o];
            !d.matched && d.can_open && d.ch == delims[closer].ch && d.count == delims[closer].count
        });
        if let Some(opener) = opener {
            delims[opener].matched = true;
            delims[closer].matched = true;
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for d in delims.iter().filter(|d| d.matched) {
        out.push_str(&text[cursor..d.start]);
        cursor = d.end;
    }
    out.push_str(&text[cursor..]);
    out.trim().to_string()
}

/// Parses `[label](url)` starting at the `[` at `open`. Returns label, url and the next index.
fn link_at(chars: &[char], open: usize) -> Option<(String, String, usize)> {
    let mut depth = 0usize;
    let mut close = None;
    for (offset, c) in chars[open..].iter().enumerate() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + offset);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    let close = close?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let url_start = close + 2;
    let url_end = url_start + chars[url_start..].iter().position(|c| *c == ')')?;
    let raw: String = chars[url_start..url_end].iter().collect();
    // Drop an optional link title: `(url "title")`.
    let url = raw.split_whitespace().next().unwrap_or("").to_string();
    if url.is_empty() {
        return None;
    }
    let label: String = chars[open + 1..close].iter().collect();
    Some((label, url, url_end + 1))
}

/// Colors and metrics [`render_markdown`] draws with.
#[derive(Debug, Clone, Copy)]
pub(super) struct MarkdownStyle {
    pub text: Rgba,
    pub muted: Rgba,
    pub code_background: Rgba,
    pub border: Rgba,
    pub radius: Pixels,
    pub text_size: Pixels,
}

/// Renders `src` as a column of Markdown blocks.
pub(super) fn render_markdown(src: &str, style: &MarkdownStyle) -> AnyElement {
    let mut column = div().w_full().flex().flex_col().gap(px(6.0));
    for block in parse_markdown(src) {
        column = column.child(render_block(block, style));
    }
    column.into_any_element()
}

fn render_block(block: MdBlock, style: &MarkdownStyle) -> AnyElement {
    let base = style.text_size.0;
    match block {
        MdBlock::Heading { level, text } => {
            let size = match level {
                1 => base + 3.0,
                2 => base + 1.5,
                _ => base + 0.5,
            };
            div()
                .w_full()
                .pt(px(2.0))
                .text_size(px(size))
                .font_weight(FontWeight::BOLD)
                .text_color(style.text)
                .child(TextElement::new(text).break_words())
                .into_any_element()
        }
        MdBlock::Paragraph { text, strong } => div()
            .w_full()
            .text_size(style.text_size)
            .font_weight(if strong {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(style.text)
            .child(TextElement::new(text).break_words())
            .into_any_element(),
        MdBlock::ListItem {
            depth,
            marker,
            text,
        } => div()
            .w_full()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(6.0))
            .pl(px(4.0 + depth as f32 * 14.0))
            .text_size(style.text_size)
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(style.muted)
                    .child(TextElement::new(marker).decorative()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_color(style.text)
                    .child(TextElement::new(text).break_words()),
            )
            .into_any_element(),
        MdBlock::Code { lang, text } => {
            let mut code = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(8.0))
                .rounded(style.radius)
                .bg(style.code_background)
                .border_1()
                .border_color(style.border);
            if !lang.is_empty() && lang != "table" {
                code = code.child(
                    div()
                        .text_size(px(base - 2.0))
                        .text_color(style.muted)
                        .child(TextElement::new(lang).decorative()),
                );
            }
            code.child(
                div()
                    .w_full()
                    .font_family("monospace")
                    .text_size(px(base - 1.0))
                    .text_color(style.text)
                    .child(TextElement::new(text).break_words()),
            )
            .into_any_element()
        }
        MdBlock::Quote(text) => div()
            .w_full()
            .pl(px(8.0))
            .border_l(px(2.0))
            .border_color(style.border)
            .text_size(style.text_size)
            .text_color(style.muted)
            .child(TextElement::new(text).break_words())
            .into_any_element(),
        MdBlock::Rule => div()
            .w_full()
            .h(px(1.0))
            .my(px(2.0))
            .bg(style.border)
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paragraph(text: &str) -> MdBlock {
        MdBlock::Paragraph {
            text: text.to_string(),
            strong: false,
        }
    }

    #[test]
    fn splits_an_agent_reply_into_blocks() {
        let src = "## Summary\n\nFixed the **Save** button in `ui/mod.rs`.\nIt now uses the theme.\n\n- one\n- [x] done\n  - nested *item*\n    continues here\n1. first\n2) second\n\n> quoted\n> text\n\n---\n\n```rust\nfn main() {}\n```\n\n**Verification**\n";
        assert_eq!(
            parse_markdown(src),
            vec![
                MdBlock::Heading {
                    level: 2,
                    text: "Summary".to_string()
                },
                paragraph("Fixed the Save button in `ui/mod.rs`. It now uses the theme."),
                MdBlock::ListItem {
                    depth: 0,
                    marker: "•".to_string(),
                    text: "one".to_string()
                },
                MdBlock::ListItem {
                    depth: 0,
                    marker: "☑".to_string(),
                    text: "done".to_string()
                },
                MdBlock::ListItem {
                    depth: 1,
                    marker: "•".to_string(),
                    text: "nested item continues here".to_string()
                },
                MdBlock::ListItem {
                    depth: 0,
                    marker: "1.".to_string(),
                    text: "first".to_string()
                },
                MdBlock::ListItem {
                    depth: 0,
                    marker: "2.".to_string(),
                    text: "second".to_string()
                },
                MdBlock::Quote("quoted\ntext".to_string()),
                MdBlock::Rule,
                MdBlock::Code {
                    lang: "rust".to_string(),
                    text: "fn main() {}".to_string()
                },
                MdBlock::Paragraph {
                    text: "Verification".to_string(),
                    strong: true
                },
            ]
        );
    }

    #[test]
    fn unclosed_fence_runs_to_the_end_and_keeps_markers_inside() {
        let blocks = parse_markdown("Before\n```sh\ncargo test **all**\n# not a heading");
        assert_eq!(
            blocks,
            vec![
                paragraph("Before"),
                MdBlock::Code {
                    lang: "sh".to_string(),
                    text: "cargo test **all**\n# not a heading".to_string()
                },
            ]
        );
    }

    #[test]
    fn tables_become_aligned_rows() {
        let blocks =
            parse_markdown("| File | Lines |\n| --- | ---: |\n| `a.rs` | 12 |\n| b.rs | 3 |\n");
        assert_eq!(
            blocks,
            vec![MdBlock::Code {
                lang: "table".to_string(),
                text: "File    Lines\n─────────────\n`a.rs`  12\nb.rs    3".to_string()
            }]
        );
    }

    #[test]
    fn inline_text_strips_emphasis_and_rewrites_links() {
        assert_eq!(
            inline_text("**bold** and *it* and __b__ and ~~gone~~"),
            "bold and it and b and gone"
        );
        assert_eq!(
            inline_text("keep snake_case_name and 2 * 3 * 4"),
            "keep snake_case_name and 2 * 3 * 4"
        );
        assert_eq!(
            inline_text("run `a * b` and `**x**`"),
            "run `a * b` and `**x**`"
        );
        assert_eq!(
            inline_text(
                "see [the docs](https://example.test/a_b \"title\") and <https://example.test>"
            ),
            "see the docs (https://example.test/a_b) and https://example.test"
        );
        assert_eq!(inline_text("![shot](a.png)"), "[image: shot] (a.png)");
        assert_eq!(
            inline_text(r"escaped \*star\* stays"),
            "escaped *star* stays"
        );
        assert_eq!(inline_text("***both***"), "both");
        assert_eq!(inline_text("unmatched **open"), "unmatched **open");
        assert_eq!(inline_text("[not a link] here"), "[not a link] here");
    }

    #[test]
    fn hard_breaks_and_plain_lines() {
        assert_eq!(
            parse_markdown("line one  \nline two\nline three"),
            vec![paragraph("line one\nline two line three")]
        );
        assert_eq!(
            parse_markdown("#hashtag is text\n\n-not a list"),
            vec![paragraph("#hashtag is text"), paragraph("-not a list")]
        );
    }
}
