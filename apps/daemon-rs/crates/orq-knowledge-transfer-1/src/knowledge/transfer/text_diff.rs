//! Port of apps/daemon/src/knowledge/transfer/text-diff.ts
//!
//! Knowledge Graph plugin: a document body's diff for an update preview (update-from-file spec, "The comparison"): paragraphs removed and
//! added between the copy's text and the file's, the unchanged ones collapsed to a count. Paragraphs are separated by blank lines; within a
//! changed stretch, runs of removed and added text are kept in order. Cut at `max_chars` of removed and added text (`truncated`).
//!
//! The diff is Myers' over paragraphs, after the common start and end are set aside. Its work grows with the paragraphs times the edits
//! between them: past `MAX_EDITS` or `MAX_WORK`, the changed middle is shown as wholly replaced (removed, then added) rather than computed.
use orq_api_5::api_pkg::{KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS, KnowledgeTextDiff, KnowledgeTextDiffPart};
use rt::{re, str16};
use std::collections::HashMap;

/// The most paragraph edits looked for (the search keeps one row per edit: memory grows with its square).
const MAX_EDITS: usize = 2_000;
/// About the most steps the search takes (paragraphs of the changed middle × edits).
const MAX_WORK: usize = 16_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Same,
    Removed,
    Added,
}

/// The diff from `before` to `after`. `max_chars` (UTF-16 units): `None` is `KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS`, `Some(usize::MAX)` TS's
/// `Infinity`.
pub fn paragraph_diff(before: &str, after: &str, max_chars: Option<usize>) -> KnowledgeTextDiff {
    let a = paragraphs_of(before);
    let b = paragraphs_of(after);
    let start = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let mut ops = vec![Op::Same; start];
    ops.extend(middle_ops(&a[start..a.len() - end], &b[start..b.len() - end]));
    ops.resize(ops.len() + end, Op::Same);
    cut(group(&ops, &a, &b), max_chars.unwrap_or(KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS))
}

/// Paragraphs: split on blank lines (CRLF read as LF), each without trailing whitespace; empty ones dropped.
fn paragraphs_of(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let paragraphs = re!(r"\n(?:[ \t]*\n)+").split(&text).into_iter().map(|paragraph| {
        let paragraph = re!(r"^(?:[ \t]*\n)+").replace(paragraph, "");
        str16::trim_end(&paragraph).to_owned()
    });
    paragraphs.filter(|paragraph| !paragraph.is_empty()).collect()
}

/// All of the first text removed, then all of the second added.
fn replaced(removed: usize, added: usize) -> Vec<Op> {
    let mut ops = vec![Op::Removed; removed];
    ops.resize(removed + added, Op::Added);
    ops
}

/// The edit script from `a` to `b` (neither shares a first or last paragraph with the other).
fn middle_ops(a: &[String], b: &[String]) -> Vec<Op> {
    if a.is_empty() || b.is_empty() {
        return replaced(a.len(), b.len());
    }
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut intern = |paragraph| {
        let next = ids.len();
        *ids.entry(paragraph).or_insert(next)
    };
    let x: Vec<usize> = a.iter().map(|paragraph| intern(paragraph.as_str())).collect();
    let y: Vec<usize> = b.iter().map(|paragraph| intern(paragraph.as_str())).collect();
    let total = x.len() + y.len();
    myers(&x, &y, total.min(MAX_EDITS).min(MAX_WORK / total)).unwrap_or_else(|| replaced(a.len(), b.len()))
}

/// Whether the `edit`-th edit reaches diagonal `k` by adding (from `k + 1`) rather than by removing (from `k - 1`). `at`: the furthest x of a
/// diagonal before it.
fn from_above(k: i64, edit: i64, at: impl Fn(i64) -> i64) -> bool {
    k == -edit || (k != edit && at(k - 1) < at(k + 1))
}

/// Myers' O((N+M)D) shortest edit script; `None` when it takes more than `max_edits` edits.
fn myers(a: &[usize], b: &[usize], max_edits: usize) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as i64, b.len() as i64);
    let offset = n + m + 1;
    let index = |k: i64| (offset + k) as usize;
    let mut v = vec![0_i64; 2 * (a.len() + b.len()) + 3];
    // trace[d]: the furthest x per diagonal k in [-d-1, d+1] before the d-th edit, at index k + d + 1.
    let mut trace: Vec<Vec<i32>> = Vec::new();
    for d in 0..=max_edits as i64 {
        trace.push(v[index(-d - 1)..=index(d + 1)].iter().map(|x| *x as i32).collect());
        for k in (-d..=d).step_by(2) {
            let mut x = if from_above(k, d, |k| v[index(k)]) { v[index(k + 1)] } else { v[index(k - 1)] + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[index(k)] = x;
            if x >= n && y >= m {
                return Some(backtrack(&trace, n, m));
            }
        }
    }
    None
}

fn backtrack(trace: &[Vec<i32>], n: i64, m: i64) -> Vec<Op> {
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for (d, row) in trace.iter().enumerate().rev() {
        let d = d as i64;
        let at = |k: i64| i64::from(row[(k + d + 1) as usize]);
        let k = x - y;
        let prev_k = if from_above(k, d, at) { k + 1 } else { k - 1 };
        let prev_x = at(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            ops.push(Op::Same);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            ops.push(if x == prev_x { Op::Added } else { Op::Removed });
        }
        x = prev_x;
        y = prev_y;
    }
    ops.reverse();
    ops
}

/// Runs of equal paragraphs as counts; each changed stretch as its removed text, then its added text.
fn group(ops: &[Op], a: &[String], b: &[String]) -> Vec<KnowledgeTextDiffPart> {
    let mut parts = Vec::new();
    let (mut ia, mut ib) = (0, 0);
    for stretch in ops.chunk_by(|before, after| (*before == Op::Same) == (*after == Op::Same)) {
        if stretch[0] == Op::Same {
            parts.push(KnowledgeTextDiffPart::Same { paragraphs: stretch.len() as i64 });
            ia += stretch.len();
            ib += stretch.len();
            continue;
        }
        let removed = stretch.iter().filter(|op| **op == Op::Removed).count();
        let added = stretch.len() - removed;
        if removed > 0 {
            parts.push(KnowledgeTextDiffPart::Removed { text: a[ia..ia + removed].join("\n\n") });
        }
        if added > 0 {
            parts.push(KnowledgeTextDiffPart::Added { text: b[ib..ib + added].join("\n\n") });
        }
        ia += removed;
        ib += added;
    }
    parts
}

/// The parts in order until `max_chars` of removed and added text; the part that passes it is cut cleanly, and the rest left out.
fn cut(parts: Vec<KnowledgeTextDiffPart>, max_chars: usize) -> KnowledgeTextDiff {
    let mut out = Vec::with_capacity(parts.len());
    let mut budget = max_chars;
    for mut part in parts {
        if let KnowledgeTextDiffPart::Removed { text } | KnowledgeTextDiffPart::Added { text } = &mut part {
            let len = str16::len(text);
            if len > budget {
                *text = head_of(text, budget);
                if !text.is_empty() {
                    out.push(part);
                }
                return KnowledgeTextDiff { parts: out, truncated: true };
            }
            budget -= len;
        }
        out.push(part);
    }
    KnowledgeTextDiff { parts: out, truncated: false }
}

/// At most `max` characters of `text` (longer than that): whole paragraphs, else whole words, else whole characters.
fn head_of(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if let Some(paragraph_end) = str16::last_index_of_from(text, "\n\n", max).filter(|at| *at > 0) {
        return str16::slice(text, 0, paragraph_end as i64).into_owned();
    }
    let head = str16::slice(text, 0, max as i64 + 1);
    if let Some(space) = head.rfind([' ', '\n', '\t']).filter(|at| *at > 0) {
        return str16::trim_end(&head[..space]).to_owned();
    }
    let splits_a_pair = str16::char_code_at(text, max - 1).is_some_and(|code| (0xd800..=0xdbff).contains(&code));
    str16::slice(text, 0, max as i64 - i64::from(splits_a_pair)).into_owned()
}

#[cfg(test)]
#[path = "text_diff_test.rs"]
mod text_diff_test;
