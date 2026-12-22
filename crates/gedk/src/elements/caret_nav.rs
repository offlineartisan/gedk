//! Visual caret movement through bidirectional text.
//!
//! A line is a row of graphemes in visual order, each running left-to-right or right-to-left.
//! Caret stop `k` sits left of grapheme `k`, and stop `len` is the right edge of the line. Inside a
//! run a stop is one logical offset. At a run boundary a stop has two offsets: the right edge of
//! the grapheme on its left and the left edge of the grapheme on its right. So one offset can
//! name two stops. [`CaretPos::upstream`] tells them apart. An upstream caret belongs to the
//! grapheme that ends at its offset, and a downstream caret to the grapheme that starts there.

use std::ops::Range;

use gedk_platform::{CaretInfo, Rect};

/// A caret offset with its affinity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CaretPos {
    /// UTF-8 byte offset in the text.
    pub byte: usize,
    /// The caret belongs to the grapheme before `byte` rather than the one after it.
    pub upstream: bool,
}

impl CaretPos {
    pub(crate) fn new(byte: usize, upstream: bool) -> Self {
        Self { byte, upstream }
    }
}

/// One grapheme of a line, as an element of the line's visual order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VisualGrapheme {
    /// UTF-8 byte range of the grapheme in the text.
    pub bytes: Range<usize>,
    /// The grapheme belongs to a right-to-left run.
    pub rtl: bool,
}

impl VisualGrapheme {
    fn left_edge(&self) -> CaretPos {
        if self.rtl {
            CaretPos::new(self.bytes.end, true)
        } else {
            CaretPos::new(self.bytes.start, false)
        }
    }

    fn right_edge(&self) -> CaretPos {
        if self.rtl {
            CaretPos::new(self.bytes.start, false)
        } else {
            CaretPos::new(self.bytes.end, true)
        }
    }
}

/// The caret positions at stop `k`.
fn stop_positions(line: &[VisualGrapheme], k: usize) -> impl Iterator<Item = CaretPos> {
    let left = k
        .checked_sub(1)
        .and_then(|i| line.get(i))
        .map(VisualGrapheme::right_edge);
    let right = line.get(k).map(VisualGrapheme::left_edge);
    left.into_iter().chain(right)
}

/// The stop that shows `pos`. Prefers a stop that matches the affinity, then any stop at the offset.
pub(crate) fn stop_of(line: &[VisualGrapheme], pos: CaretPos) -> Option<usize> {
    let stops = 0..=line.len();
    stops
        .clone()
        .find(|&k| stop_positions(line, k).any(|p| p == pos))
        .or_else(|| {
            stops
                .into_iter()
                .find(|&k| stop_positions(line, k).any(|p| p.byte == pos.byte))
        })
}

/// The caret at the outer stop of `line` on the given side.
pub(crate) fn edge_position(line: &[VisualGrapheme], right: bool) -> Option<CaretPos> {
    if right {
        line.last().map(VisualGrapheme::right_edge)
    } else {
        line.first().map(VisualGrapheme::left_edge)
    }
}

/// Moves from stop `from` across one grapheme to the left or right. Returns the new stop and the
/// caret at the far edge of the grapheme crossed, or `None` at the edge of the line. Stops where
/// an offset is not a grapheme boundary, in a grapheme split across shaping clusters, are skipped.
pub(crate) fn step(
    line: &[VisualGrapheme],
    from: usize,
    right: bool,
    is_boundary: &impl Fn(usize) -> bool,
) -> Option<(usize, CaretPos)> {
    let valid = |k: usize| {
        k == 0 || k == line.len() || stop_positions(line, k).all(|p| is_boundary(p.byte))
    };
    if right {
        if from >= line.len() {
            return None;
        }
        let mut k = from + 1;
        while k < line.len() && !valid(k) {
            k += 1;
        }
        Some((k, line[k - 1].right_edge()))
    } else {
        if from == 0 {
            return None;
        }
        let mut k = from - 1;
        while k > 0 && !valid(k) {
            k -= 1;
        }
        Some((k, line[k].left_edge()))
    }
}

/// Moves from stop `from` to the next visual word edge on the left or right: the first stop where
/// the grapheme just crossed is in a word and the grapheme beyond is not in that word. Stops at
/// the edge of the line if no word edge comes first, and returns `None` if already there.
/// `word_of` names the word holding a byte offset.
pub(crate) fn step_word(
    line: &[VisualGrapheme],
    from: usize,
    right: bool,
    is_boundary: &impl Fn(usize) -> bool,
    word_of: &impl Fn(usize) -> Option<usize>,
) -> Option<CaretPos> {
    let (mut k, mut pos) = step(line, from, right, is_boundary)?;
    loop {
        let (crossed, beyond) = if right {
            (line.get(k - 1), line.get(k))
        } else {
            (line.get(k), k.checked_sub(1).and_then(|i| line.get(i)))
        };
        let word = crossed.and_then(|g| word_of(g.bytes.start));
        if word.is_some() && beyond.and_then(|g| word_of(g.bytes.start)) != word {
            return Some(pos);
        }
        match step(line, k, right, is_boundary) {
            Some(next) => (k, pos) = next,
            None => return Some(pos),
        }
    }
}

/// Puts the caret that the affinity selects in `leading_caret` when a run boundary splits the
/// caret in two. The leading caret follows the grapheme before the offset (upstream), and the
/// trailing caret precedes the grapheme after it (downstream).
pub(crate) fn order_split_carets(mut ci: CaretInfo, upstream: bool) -> CaretInfo {
    let split = ci.leading_caret.height > 0.0
        && ci.trailing_caret.height > 0.0
        && (ci.leading_caret.x - ci.trailing_caret.x).abs() > 0.5;
    if split && !upstream {
        std::mem::swap(&mut ci.leading_caret, &mut ci.trailing_caret);
        std::mem::swap(&mut ci.leading_direction, &mut ci.trailing_direction);
    }
    ci
}

/// The other half of a caret that a run boundary splits, after [`order_split_carets`] has put
/// the affinity's half in `leading_caret`, or `None` when the caret is not split.
///
/// The text server returns half-height rectangles at every offset inside a line, the trailing
/// one over the top half and the leading one over the bottom half, even when both sit at the
/// same x. Elements draw the primary caret over the full line at the leading x and may mark this
/// rectangle as a secondary caret.
pub(crate) fn split_caret_secondary(ci: &CaretInfo) -> Option<Rect> {
    let split = ci.leading_caret.height > 0.0
        && ci.trailing_caret.height > 0.0
        && (ci.leading_caret.x - ci.trailing_caret.x).abs() > 0.5;
    split.then_some(ci.trailing_caret)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(bytes: Range<usize>, rtl: bool) -> VisualGrapheme {
        VisualGrapheme { bytes, rtl }
    }

    /// "שלום abc" in a right-to-left paragraph: four two-byte Hebrew letters, a space, then
    /// "abc", displayed as `abc ␣םולש` from left to right.
    fn hebrew_then_latin() -> Vec<VisualGrapheme> {
        vec![
            g(9..10, false),
            g(10..11, false),
            g(11..12, false),
            g(8..9, true),
            g(6..8, true),
            g(4..6, true),
            g(2..4, true),
            g(0..2, true),
        ]
    }

    fn walk(line: &[VisualGrapheme], start: CaretPos, right: bool) -> Vec<CaretPos> {
        let all = |_: usize| true;
        let mut out = Vec::new();
        let mut k = stop_of(line, start).expect("start is on the line");
        while let Some((next, pos)) = step(line, k, right, &all) {
            assert_eq!(
                stop_of(line, pos),
                Some(next),
                "{pos:?} maps back to its stop"
            );
            out.push(pos);
            k = next;
        }
        out
    }

    #[test]
    fn steps_visit_every_stop_in_screen_order_across_runs() {
        let line = hebrew_then_latin();
        let left = walk(&line, CaretPos::new(0, false), false);
        let bytes: Vec<usize> = left.iter().map(|p| p.byte).collect();
        // From the right edge leftwards through the Hebrew run, across the space to the stop
        // right of `c` (the left edge of the space, offset 9 upstream), then through "abc".
        assert_eq!(bytes, [2, 4, 6, 8, 9, 11, 10, 9]);
        assert!(left[4].upstream, "left edge of the space, right of `c`");
        assert!(!left[7].upstream, "before `a`: the left edge of the line");

        let right = walk(&line, CaretPos::new(9, false), true);
        let bytes: Vec<usize> = right.iter().map(|p| p.byte).collect();
        assert_eq!(bytes, [10, 11, 12, 8, 6, 4, 2, 0]);
    }

    #[test]
    fn offset_at_a_run_boundary_uses_affinity_to_pick_its_stop() {
        let line = hebrew_then_latin();
        assert_eq!(stop_of(&line, CaretPos::new(9, false)), Some(0));
        assert_eq!(stop_of(&line, CaretPos::new(9, true)), Some(3));
        // Offset 12 has only one stop; either affinity finds it.
        assert_eq!(stop_of(&line, CaretPos::new(12, false)), Some(3));
        assert_eq!(stop_of(&line, CaretPos::new(12, true)), Some(3));
    }

    #[test]
    fn stops_inside_a_grapheme_are_skipped() {
        // Clusters split "e" + combining acute (bytes 1..4) in two.
        let line = vec![
            g(0..1, false),
            g(1..2, false),
            g(2..4, false),
            g(4..5, false),
        ];
        let is_boundary = |b: usize| b != 2;
        assert_eq!(
            step(&line, 1, true, &is_boundary),
            Some((3, CaretPos::new(4, true)))
        );
        assert_eq!(
            step(&line, 3, false, &is_boundary),
            Some((1, CaretPos::new(1, false)))
        );
    }

    #[test]
    fn word_steps_stop_at_visual_word_edges() {
        let line = hebrew_then_latin();
        let all = |_: usize| true;
        // Words: "שלום" (bytes 0..8) and "abc" (9..12).
        let words = [0..8, 9..12];
        let word_of = |b: usize| words.iter().position(|w| w.contains(&b));
        let from_right_edge = stop_of(&line, CaretPos::new(0, false)).unwrap();
        assert_eq!(
            step_word(&line, from_right_edge, false, &all, &word_of),
            Some(CaretPos::new(8, true)),
            "left edge of the Hebrew word"
        );
        let after_space = stop_of(&line, CaretPos::new(8, false)).unwrap();
        assert_eq!(
            step_word(&line, after_space, false, &all, &word_of),
            Some(CaretPos::new(9, false)),
            "left edge of abc"
        );
        let left_edge = stop_of(&line, CaretPos::new(9, false)).unwrap();
        assert_eq!(
            step_word(&line, left_edge, true, &all, &word_of),
            Some(CaretPos::new(12, true)),
            "right edge of abc"
        );
        assert_eq!(step_word(&line, line.len(), true, &all, &word_of), None);
    }
}
