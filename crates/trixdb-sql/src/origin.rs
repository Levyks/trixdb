//! Byte-accurate origin of rewritten statement text (G14.C).
//!
//! The grammar passes hand the parser a text that differs from the client's:
//! clauses are removed, markers added, spellings changed. Positions the parser
//! reports are positions in that text. The map is derived from the two texts,
//! so it covers every pass and their compositions: a byte the passes left alone
//! maps to itself, and a byte they produced maps to the start of the source
//! range it replaced.

use sqlparser::tokenizer::Location;

use crate::params::LineIndex;

/// One maximal run of the rewritten text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Segment {
    rewritten_start: usize,
    rewritten_end: usize,
    original_start: usize,
    /// Copied byte for byte from the original.
    copied: bool,
}

#[derive(Debug, Default)]
pub(crate) struct OriginMap {
    segments: Vec<Segment>,
    original_len: usize,
}

/// Past this many differing chunks the middle of the two texts is treated as
/// one replaced range.
const MAX_EDITS: usize = 2048;

/// Words, whitespace runs and single other characters.
fn chunks(text: &str) -> Vec<(usize, &str)> {
    let class = |c: char| {
        if c.is_alphanumeric() || matches!(c, '_' | '$' | '#') {
            1
        } else if c.is_whitespace() {
            2
        } else {
            0
        }
    };
    let mut out = Vec::new();
    let mut start = 0;
    let mut previous = None;
    for (at, c) in text.char_indices() {
        let this = class(c);
        if previous.is_some_and(|p| p != this || p == 0) {
            out.push((start, &text[start..at]));
            start = at;
        }
        previous = Some(this);
    }
    if start < text.len() {
        out.push((start, &text[start..]));
    }
    out
}

/// Pairs `(rewritten index, original index)` of chunks the two texts share, in
/// order: Myers' shortest edit script.
fn common(rewritten: &[(usize, &str)], original: &[(usize, &str)]) -> Vec<(usize, usize)> {
    let (n, m) = (rewritten.len() as isize, original.len() as isize);
    let max = ((n + m) as usize).min(MAX_EDITS) as isize;
    let offset = max + 1;
    let mut furthest = vec![0isize; 2 * max as usize + 3];
    let mut trace = Vec::new();
    let at = |k: isize| (offset + k) as usize;
    let mut found = false;
    'search: for d in 0..=max {
        trace.push(furthest.clone());
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && furthest[at(k - 1)] < furthest[at(k + 1)]) {
                furthest[at(k + 1)]
            } else {
                furthest[at(k - 1)] + 1
            };
            let mut y = x - k;
            while x < n && y < m && rewritten[x as usize].1 == original[y as usize].1 {
                x += 1;
                y += 1;
            }
            furthest[at(k)] = x;
            if x >= n && y >= m {
                found = true;
                break 'search;
            }
            k += 2;
        }
    }
    if !found {
        return Vec::new();
    }
    let mut pairs = Vec::new();
    let (mut x, mut y) = (n, m);
    for (d, before) in trace.iter().enumerate().rev() {
        let d = d as isize;
        let k = x - y;
        let previous = if k == -d || (k != d && before[at(k - 1)] < before[at(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let previous_x = before[at(previous)];
        let previous_y = previous_x - previous;
        while x > previous_x && y > previous_y && x > 0 && y > 0 {
            x -= 1;
            y -= 1;
            if rewritten[x as usize].1 != original[y as usize].1 {
                break;
            }
            pairs.push((x as usize, y as usize));
        }
        x = previous_x;
        y = previous_y;
    }
    pairs.reverse();
    pairs
}

impl OriginMap {
    pub(crate) fn between(rewritten: &str, original: &str) -> Self {
        let new = chunks(rewritten);
        let old = chunks(original);
        let prefix = new.iter().zip(&old).take_while(|(a, b)| a.1 == b.1).count();
        let suffix = new[prefix..]
            .iter()
            .rev()
            .zip(old[prefix..].iter().rev())
            .take_while(|(a, b)| a.1 == b.1)
            .count();
        let middle = common(&new[prefix..new.len() - suffix], &old[prefix..old.len() - suffix]);
        let mut shared: Vec<(usize, usize)> = (0..prefix).map(|i| (i, i)).collect();
        shared.extend(middle.into_iter().map(|(x, y)| (x + prefix, y + prefix)));
        shared.extend((0..suffix).map(|i| (new.len() - suffix + i, old.len() - suffix + i)));

        let mut segments: Vec<Segment> = Vec::new();
        let mut push = |start: usize, end: usize, original_start: usize, copied: bool| {
            if start == end {
                return;
            }
            if let Some(last) = segments.last_mut()
                && last.copied
                && copied
                && last.rewritten_end == start
                && last.original_start + (start - last.rewritten_start) == original_start
            {
                last.rewritten_end = end;
                return;
            }
            segments.push(Segment {
                rewritten_start: start,
                rewritten_end: end,
                original_start,
                copied,
            });
        };
        // Ends of the last shared chunk in each text.
        let (mut new_end, mut old_end) = (0, 0);
        for (x, y) in shared {
            let (new_start, text) = new[x];
            let (old_start, _) = old[y];
            push(new_end, new_start, old_end, false);
            push(new_start, new_start + text.len(), old_start, true);
            new_end = new_start + text.len();
            old_end = old_start + text.len();
        }
        push(new_end, rewritten.len(), old_end, false);
        Self {
            segments,
            original_len: original.len(),
        }
    }

    /// The original byte offset of a byte offset in the rewritten text.
    pub(crate) fn to_original(&self, rewritten: usize) -> usize {
        match self
            .segments
            .iter()
            .find(|s| rewritten >= s.rewritten_start && rewritten < s.rewritten_end)
        {
            Some(s) if s.copied => s.original_start + (rewritten - s.rewritten_start),
            Some(s) => s.original_start,
            None => self.original_len,
        }
    }
}

/// A parser message with its trailing `at Line: L, Column: C` moved from the
/// rewritten text to the client's.
pub(crate) fn relocate_message(message: String, rewritten: &str, original: &str) -> String {
    if rewritten == original {
        return message;
    }
    let Some((head, tail)) = message.rsplit_once(" at Line: ") else {
        return message;
    };
    let Some((line, column)) = tail.split_once(", Column: ") else {
        return message;
    };
    let (Ok(line), Ok(column)) = (line.trim().parse(), column.trim().parse()) else {
        return message;
    };
    let Some(offset) = LineIndex::new(rewritten).byte_offset(rewritten, Location { line, column })
    else {
        return message;
    };
    let offset = OriginMap::between(rewritten, original).to_original(offset);
    let before = original.get(..offset).unwrap_or(original);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
    format!("{head} at Line: {line}, Column: {column}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untouched_bytes_keep_their_origin_across_edits() {
        let original = "SELECT _rowid, 'é' FROM t ORDER SIBLINGS BY x";
        let rewritten = "SELECT \"_ROWID\", 'é' FROM t ORDER BY \"TRIXDB$SIBLINGS\", x";
        let map = OriginMap::between(rewritten, original);
        for word in ["SELECT", "'é'", "FROM", "ORDER"] {
            assert_eq!(
                map.to_original(rewritten.find(word).unwrap()),
                original.find(word).unwrap(),
                "{word}"
            );
        }
        assert_eq!(
            map.to_original(rewritten.len() - 1),
            original.len() - 1,
            "the last column keeps its position"
        );
    }

    #[test]
    fn a_parser_position_is_reported_in_the_original() {
        let message = relocate_message(
            "sql parser error: Expected x at Line: 1, Column: 12".into(),
            "SELECT a b c",
            "SELECT\na b c",
        );
        assert!(message.ends_with("at Line: 2, Column: 5"), "{message}");
    }
}
