//! Port of apps/daemon/src/repo-identities/image-sniff.ts
use orq_api_5::api_pkg::RepoIconStoredType;
use rt::buffer::{TextDecoder, index_of, last_index_of};
use rt::str16::is_whitespace;

/// What a repo icon's bytes really are, judged from the bytes alone, never from a declared content type or a file name. `None` when
/// they are none of the stored icon types ([`RepoIconStoredType`]).
///
/// SVG is text, so it has no magic number: it counts when the document (after an optional BOM, XML declaration, comments and doctype)
/// opens with an `<svg` root element and closes it. That is a shape check, not sanitizing: an SVG is only ever shown through `<img>`,
/// where its scripts do not run.
pub fn sniff_repo_icon(bytes: &[u8]) -> Option<RepoIconStoredType> {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some(RepoIconStoredType::Png);
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some(RepoIconStoredType::Jpeg);
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some(RepoIconStoredType::Webp);
    }
    // ICONDIR: reserved 0, type 1 (icon), then a non-zero image count.
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) && bytes.get(4..6).is_some_and(|count| count != [0, 0]) {
        return Some(RepoIconStoredType::Ico);
    }
    is_svg_document(bytes).then_some(RepoIconStoredType::Svg)
}

/// A hand scan rather than regexes: the bytes are untrusted (uploads, favicon responses, `data:` URLs), and every step here is an
/// index-of or a single pass, so the check stays linear. Every index is a byte's: what is looked for is ASCII.
fn is_svg_document(bytes: &[u8]) -> bool {
    let Ok(text) = TextDecoder::fatal().decode(bytes) else {
        return false;
    };
    let raw = text.as_bytes();
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    // Prolog: XML declaration, comments, processing instructions, a doctype; any order, any count.
    loop {
        at = skip_space_forward(&text, at);
        let rest = &raw[at..];
        let next = if rest.starts_with(b"<?") {
            index_of(raw, b"?>", at + 2).map(|close| close + 2)
        } else if rest.starts_with(b"<!--") {
            index_of(raw, b"-->", at + 4).map(|close| close + 3)
        } else if rest.get(..9).is_some_and(|start| start.eq_ignore_ascii_case(b"<!DOCTYPE")) {
            doctype_end(&text, at + 9)
        } else {
            break;
        };
        let Some(next) = next else { return false };
        at = next;
    }
    let root = &raw[at..];
    if !root.get(..4).is_some_and(|start| start.eq_ignore_ascii_case(b"<svg")) {
        return false;
    }
    if !text[at + 4..].starts_with(|c| is_whitespace(c) || c == '>' || c == '/') {
        return false;
    }
    // The document without its trailing whitespace and comments.
    let end = trailing_start(&text, at);
    // A self-closing root: the root tag's own `/>` ends it.
    if let Some(root_end) = index_of(raw, b">", at)
        && root_end + 1 == end
        && raw[root_end - 1] == b'/'
    {
        return true;
    }
    // Otherwise a closing `</svg\s*>` ends it.
    if raw[end - 1] != b'>' {
        return false;
    }
    let close = skip_space_backward(&text, end - 1, at);
    close > at + 5 && raw[close - 5..close].eq_ignore_ascii_case(b"</svg")
}

/// Past `<!DOCTYPE`: the index after its `>` (an internal `[...]` subset may hold `>`).
fn doctype_end(text: &str, from: usize) -> Option<usize> {
    let raw = text.as_bytes();
    let stop = from + raw[from..].iter().position(|byte| matches!(byte, b'>' | b'['))?;
    if raw[stop] == b'>' {
        return Some(stop + 1);
    }
    // The subset closes at the first `]` followed by optional whitespace and `>`.
    let mut close = index_of(raw, b"]", stop + 1);
    while let Some(bracket) = close {
        let after = skip_space_forward(text, bracket + 1);
        if raw.get(after) == Some(&b'>') {
            return Some(after + 1);
        }
        close = index_of(raw, b"]", bracket + 1);
    }
    None
}

/// Where the trailing run of whitespace and `<!-- ... -->` comments starts (never before `floor`). Walks back one comment at a time; a
/// comment's body never holds `-->`.
fn trailing_start(text: &str, floor: usize) -> usize {
    let raw = text.as_bytes();
    let mut end = skip_space_backward(text, text.len(), floor);
    while end - floor >= 7 && raw[..end].ends_with(b"-->") {
        let close_at = end - 3;
        // The last one that starts before this comment's own.
        let previous_close = last_index_of(&raw[..close_at + 2], b"-->");
        // The earliest `<!--` whose body does not reach back over the previous `-->`.
        let from = previous_close.map_or(floor, |close| close.saturating_sub(3).max(floor));
        match index_of(raw, b"<!--", from) {
            Some(open) if open + 4 <= close_at => end = skip_space_backward(text, open, floor),
            _ => break,
        }
    }
    end
}

fn skip_space_forward(text: &str, from: usize) -> usize {
    text[from..].find(|c| !is_whitespace(c)).map_or(text.len(), |offset| from + offset)
}

/// The index after the last non-space character before `end`, not below `floor`.
fn skip_space_backward(text: &str, end: usize, floor: usize) -> usize {
    floor + text[floor..end].trim_end_matches(is_whitespace).len()
}

#[cfg(test)]
#[path = "image_sniff_test.rs"]
mod image_sniff_test;
