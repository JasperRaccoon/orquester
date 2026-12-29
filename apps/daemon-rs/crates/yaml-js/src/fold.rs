//! Line folding of flow scalars and folded blocks.
use crate::js::{PushStr, U, UNDEF, at, slice};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Flow,
    Block,
    Quoted,
}
/// `minContentWidth`: a line keeps at least this many characters after its indent.
pub const MIN_CONTENT_WIDTH: i64 = 20;

pub struct FoldOptions {
    pub indent_at_start: Option<i64>,
    pub line_width: i64,
}

/// Tries to keep input at up to `line_width` characters, splitting only on spaces not followed by newlines or
/// spaces unless `mode` is quoted. Lines end in `\n` and start with the indent. The flag tells whether a line overflowed.
pub fn fold_flow_lines(text: U, indent: usize, mode: Mode, options: &FoldOptions) -> (U, bool) {
    let &FoldOptions { indent_at_start, line_width } = options;
    if line_width <= 0 {
        return (text, false);
    }
    let min_content_width = if line_width < MIN_CONTENT_WIDTH { 0 } else { MIN_CONTENT_WIDTH };
    let ilen = indent as i64;
    let end_step = (1 + min_content_width).max(1 + line_width - ilen);
    if text.len() as i64 <= end_step {
        return (text, false);
    }
    let mut folds: Vec<i64> = Vec::new();
    let mut escaped_folds: HashSet<i64> = HashSet::new();
    let mut end = line_width - ilen;
    if let Some(start) = indent_at_start {
        if start > line_width - min_content_width.max(2) {
            folds.push(0);
        } else {
            end = line_width - start;
        }
    }
    let mut split = 0; // 0: none
    let mut prev = UNDEF;
    let mut overflow = false;
    let mut i = -1;
    let mut esc_start = -1;
    let mut esc_end = -1;
    if mode == Mode::Block {
        i = consume_more_indented_lines(&text, i, ilen);
        if i != -1 {
            end = i + end_step;
        }
    }
    loop {
        i += 1;
        let mut ch = at(&text, i);
        if ch == UNDEF {
            break;
        }
        if mode == Mode::Quoted && ch == '\\' {
            esc_start = i;
            i += match at(&text, i + 1) {
                'x' => 3,
                'u' => 5,
                'U' => 9,
                _ => 1,
            };
            esc_end = i;
        }
        if ch == '\n' {
            if mode == Mode::Block {
                i = consume_more_indented_lines(&text, i, ilen);
            }
            end = i + ilen + end_step;
            split = 0;
        } else {
            if ch == ' ' && !matches!(prev, UNDEF | ' ' | '\n' | '\t') {
                // space surrounded by non-space can be replaced with newline + indent
                if !matches!(at(&text, i + 1), UNDEF | ' ' | '\n' | '\t') {
                    split = i;
                }
            }
            if i >= end {
                if split != 0 {
                    folds.push(split);
                    end = split + end_step;
                    split = 0;
                } else if mode == Mode::Quoted {
                    // white-space collected at end may stretch past lineWidth
                    while prev == ' ' || prev == '\t' {
                        prev = ch;
                        i += 1;
                        ch = at(&text, i);
                        overflow = true;
                    }
                    // Account for newline escape, but don't break preceding escape
                    let j = if i > esc_end + 1 { i - 2 } else { esc_start - 1 };
                    // Bail out if lineWidth & minContentWidth are shorter than an escape string
                    if !escaped_folds.insert(j) {
                        return (text, false);
                    }
                    folds.push(j);
                    end = j + end_step;
                    split = 0;
                } else {
                    overflow = true;
                }
            }
        }
        prev = ch;
    }
    if folds.is_empty() {
        return (text, overflow);
    }
    let mut res: U = slice(&text, 0, folds[0]).to_vec();
    for (n, &fold) in folds.iter().enumerate() {
        let end = folds.get(n + 1).copied().filter(|&e| e != 0).unwrap_or(text.len() as i64);
        if fold == 0 {
            res = vec![crate::js::NL];
            res.spaces(indent);
            res.add_u(slice(&text, 0, end));
        } else {
            if mode == Mode::Quoted && escaped_folds.contains(&fold) {
                if fold < 0 {
                    // A fold before the start of the text: the original writes `undefined`.
                    res.add("undefined");
                } else {
                    res.add_u(slice(&text, fold, fold + 1));
                }
                res.add("\\");
            }
            res.add("\n");
            res.spaces(indent);
            res.add_u(slice(&text, fold + 1, end));
        }
    }
    (res, overflow)
}

/// Presumes `i + 1` is at the start of a line. Returns the index of the last newline in the more-indented block.
fn consume_more_indented_lines(text: &[u16], mut i: i64, indent: i64) -> i64 {
    let mut end = i;
    let mut start = i + 1;
    let mut ch = at(text, start);
    while ch == ' ' || ch == '\t' {
        if i < start + indent {
            i += 1;
            ch = at(text, i);
        } else {
            loop {
                i += 1;
                ch = at(text, i);
                if ch == UNDEF || ch == '\n' {
                    break;
                }
            }
            end = i;
            start = i + 1;
            ch = at(text, start);
        }
    }
    end
}
