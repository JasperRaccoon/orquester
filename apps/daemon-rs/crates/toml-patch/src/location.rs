//! Port of `location.ts`: positions (line 1-based, column 0-based, both in UTF-16 units).

/// A place in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Position {
    /// 1-based.
    pub line: i64,
    /// 0-based, in UTF-16 code units.
    pub column: i64,
}

/// `node.loc`: `end` is exclusive, on the line the node ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub lines: i64,
    pub columns: i64,
}

pub(crate) const fn pos(line: i64, column: i64) -> Position {
    Position { line, column }
}

pub(crate) const fn zero() -> Position {
    pos(1, 0)
}

pub(crate) const fn span(lines: i64, columns: i64) -> Span {
    Span { lines, columns }
}

pub(crate) fn get_span(loc: Location) -> Span {
    span(loc.end.line - loc.start.line + 1, loc.end.column - loc.start.column)
}

/// Binary search for the line holding `index`; `lines` are line-break offsets, possibly without the end sentinel.
pub(crate) fn find_position(lines: &[usize], index: usize) -> Position {
    if lines.is_empty() {
        return pos(1, index as i64);
    }
    let (mut lo, mut hi) = (0usize, lines.len() - 1);
    while lo < hi {
        let mid = (lo + hi) >> 1;
        if lines[mid] < index {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lines[lo] < index {
        lo += 1;
    }
    let base = if lo == 0 { 0 } else { lines[lo - 1] + 1 };
    pos(lo as i64 + 1, index as i64 - base as i64)
}

pub(crate) fn find_lines(input: &[u16]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            0x0a => out.push(i),
            0x0d if input.get(i + 1) == Some(&0x0a) => {
                out.push(i + 1);
                i += 1;
            }
            0x0d => out.push(i),
            _ => {}
        }
        i += 1;
    }
    out.push(input.len());
    out
}

/// The text of the line `position` is on, without its line break.
pub(crate) fn get_line<'a>(input: &'a [u16], lines: &[usize], position: Position) -> &'a [u16] {
    let at = |i: i64| if i < 0 { None } else { lines.get(i as usize).copied() };
    let start = at(position.line - 2).map_or(0, |v| v + 1);
    let end = at(position.line - 1).filter(|v| *v != 0).unwrap_or(input.len());
    // `substring` swaps its arguments and clamps them.
    let (a, b) = (start.min(end).min(input.len()), start.max(end).min(input.len()));
    &input[a..b]
}
