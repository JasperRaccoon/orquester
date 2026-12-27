//! Port of apps/daemon/src/terminal-history.ts
//!
//! The hot replay ring a PTY session keeps in daemon memory, and the filter that keeps terminal query traffic out of it.
//!
//! The ring is what the direct-PTY backend replays to a (re)connecting client, and what the tmux backend falls back to once a pane is gone.
//! Appends cost O(chunk): output is stored as chunks with a running size, and the full string is only built when a client asks for a
//! replay. Trimming drops whole chunks from the front and cuts the first one at a line or escape-sequence start when one is close, never
//! inside a surrogate pair.
//!
//! Replayed bytes are fed to a fresh xterm, which answers any terminal QUERY in them (device attributes, cursor position, colours, modes)
//! into the live shell, where the replies land as junk at the prompt. So query and reply sequences are stripped as output enters the ring.
//! Live output is never filtered: a program asking a question now must get its answer.
use rt::str16;
use std::collections::VecDeque;

/// UTF-16 code units the ring retains.
const TERMINAL_REPLAY_MAX_CHARS: usize = 256 * 1024;
/// Small appends are joined into the newest chunk up to this length.
const CHUNK_CHARS: usize = 16 * 1024;
/// How far past the minimum cut trimming looks for a line or sequence start.
const SAFE_CUT_SCAN: usize = 1024;
/// An unterminated sequence longer than this is stored as is, unclassified.
const MAX_PENDING_SEQUENCE: usize = 16 * 1024;

/// A stored piece of output with its length in UTF-16 units.
#[derive(Debug)]
struct Chunk {
    text: String,
    units: usize,
}

/// The replay ring of one session.
#[derive(Debug)]
pub struct TerminalOutputRing {
    max_chars: usize,
    chunks: VecDeque<Chunk>,
    /// Retained UTF-16 units.
    size: usize,
    /// An incomplete control sequence held until its end arrives (see [`sanitize_terminal_replay_chunk`]).
    pending: String,
    cached: Option<String>,
}
impl Default for TerminalOutputRing {
    fn default() -> Self {
        Self::with_max_chars(TERMINAL_REPLAY_MAX_CHARS)
    }
}
impl TerminalOutputRing {
    /// A ring of the default retention, 256 Ki UTF-16 units.
    pub fn new() -> Self {
        Self::default()
    }
    /// `new TerminalOutputRing(maxChars)`.
    pub fn with_max_chars(max_chars: usize) -> Self {
        Self { max_chars, chunks: VecDeque::new(), size: 0, pending: String::new(), cached: None }
    }
    /// `length`: retained length in UTF-16 code units.
    pub fn length(&self) -> usize {
        self.size
    }
    /// Store output, without its terminal queries.
    pub fn append(&mut self, data: &str) {
        let sanitized = sanitize_terminal_replay_chunk(&self.pending, data);
        let mut visible = sanitized.visible_text;
        self.pending = sanitized.pending_control_sequence;
        if str16::len(&self.pending) > MAX_PENDING_SEQUENCE {
            // A huge OSC (an inline image, a clipboard write) would otherwise be held forever. Its tail then arrives as plain text, so it is
            // stored intact.
            visible.push_str(&std::mem::take(&mut self.pending));
        }
        self.push(visible);
    }
    /// The retained output, oldest first (built once until the next append).
    pub fn value(&mut self) -> String {
        self.cached.get_or_insert_with(|| self.chunks.iter().map(|chunk| chunk.text.as_str()).collect()).clone()
    }
    /// Forget everything.
    pub fn clear(&mut self) {
        *self = Self::with_max_chars(self.max_chars);
    }

    fn push(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.cached = None;
        let units = str16::len(&text);
        match self.chunks.back_mut() {
            Some(last) if last.units + units <= CHUNK_CHARS => {
                last.text.push_str(&text);
                last.units += units;
            }
            _ => self.chunks.push_back(Chunk { text, units }),
        }
        self.size += units;
        self.trim();
    }

    fn trim(&mut self) {
        while self.size > self.max_chars {
            let excess = self.size - self.max_chars;
            let Some(first) = self.chunks.front_mut() else { return };
            if first.units <= excess {
                self.size -= first.units;
                self.chunks.pop_front();
                continue;
            }
            let (bytes, units) = safe_cut_index(&first.text, excess);
            first.text.drain(..bytes);
            first.units -= units;
            self.size -= units;
        }
    }
}

/// Where to cut `text` so at least `min` (≥ 1) code units go: the first line start or escape-sequence start within [`SAFE_CUT_SCAN`] of
/// `min`, else `min` itself, moved past a low surrogate so a pair is never split. In bytes and in UTF-16 units.
fn safe_cut_index(text: &str, min: usize) -> (usize, usize) {
    let mut unit = 0;
    let mut previous = '\0';
    let mut fallback = None;
    for (byte, ch) in text.char_indices() {
        if unit >= min {
            // Only one past `min` when `min` is inside a pair: that is where the pair ends.
            let fallback = *fallback.get_or_insert((byte, unit));
            if unit >= min + SAFE_CUT_SCAN {
                return fallback;
            }
            if is_sequence_introducer(ch) || previous == '\n' {
                return (byte, unit);
            }
        }
        unit += ch.len_utf16();
        previous = ch;
    }
    fallback.unwrap_or((text.len(), unit))
}

fn is_sequence_introducer(ch: char) -> bool {
    matches!(ch, '\u{1b}' | '\u{90}' | '\u{9b}' | '\u{9d}' | '\u{9e}' | '\u{9f}')
}

// Adapted from T3 Code (MIT): apps/server/src/terminal/Manager.ts
fn is_csi_final_byte(byte: u8) -> bool {
    (0x40..=0x7e).contains(&byte)
}

fn should_strip_csi_sequence(body: &str, final_byte: u8) -> bool {
    match final_byte {
        // DSR requests and status reports (5n, 6n, ?…n).
        b'n' => true,
        // Cursor position reports.
        b'R' => rt::re!(r"^[0-9;?]*$").test(body),
        // Primary, secondary and tertiary device attributes, queries and replies.
        b'c' => rt::re!(r"^[>=0-9;?]*$").test(body),
        // DECRQM mode queries ($p) and DECRPM replies ($y). The `$` guard keeps setters like DECSTR (!p) and DECSCL ("p) intact.
        b'p' | b'y' => rt::re!(r"^[0-9;?]*\$$").test(body),
        // XTVERSION query (>q). DECSCUSR (space-intermediate q) stays.
        b'q' => rt::re!(r"^>[0-9;]*$").test(body),
        // Kitty keyboard protocol query/reply (?u). Restore-cursor (bare u) stays.
        b'u' => body.starts_with('?'),
        _ => false,
    }
}

/// DECRQSS ($q) and XTGETTCAP (+q) queries plus their replies ([01]$r / [01]+r), and the tertiary device attributes reply (!|).
fn should_strip_dcs_sequence(content: &str) -> bool {
    rt::re!(r"^[01]?[$+][qr]").test(content) || content.starts_with("!|")
}

fn should_strip_osc_sequence(content: &str) -> bool {
    // Default foreground/background/cursor colour queries and their replies.
    if rt::re!(r"^(10|11|12);(?:\?|rgb:)").test(content) {
        return true;
    }
    // The other dynamic colour queries (13–19).
    if rt::re!(r"^1[3-9];\?").test(content) {
        return true;
    }
    // Palette and special colour queries (4;N;? and 5;N;?, possibly several pairs). A palette SET (4;N;rgb:…) is real output and stays.
    if content.starts_with("4;") || content.starts_with("5;") {
        return content.split(';').skip(1).skip(1).step_by(2).any(|spec| spec == "?");
    }
    // Clipboard read request (52;c;?).
    rt::re!(r"^52;[^;]*;\?$").test(content)
}

fn strip_string_terminator(value: &str) -> &str {
    value.strip_suffix("\u{1b}\\").or_else(|| value.strip_suffix(['\u{07}', '\u{9c}'])).unwrap_or(value)
}

/// The byte after the string terminator (BEL, C1 ST, ESC \) at or past byte `start`.
fn find_string_terminator_index(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    (start..bytes.len()).find_map(|index| match (bytes[index], bytes.get(index + 1)) {
        (0x07, _) => Some(index + 1),
        // U+009C.
        (0xc2, Some(0x9c)) | (0x1b, Some(b'\\')) => Some(index + 2),
        _ => None,
    })
}

/// Where the escape sequence whose ESC is just before byte `start` ends; `None` when that is not known yet.
fn find_escape_sequence_end_index(input: &str, start: usize) -> Option<usize> {
    let rest = input.get(start..)?;
    let intermediates = rest.bytes().take_while(|byte| (0x20..=0x2f).contains(byte)).count();
    let ends = rest.as_bytes().get(intermediates)?;
    if (0x30..=0x7e).contains(ends) {
        return Some(start + intermediates + 1);
    }
    Some(start + rest.chars().next().map_or(1, char::len_utf8))
}

/// The byte of the first sequence introducer at or past byte `from`.
fn next_history_sequence_start(input: &str, from: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    (from..bytes.len()).find(|&index| match bytes[index] {
        0x1b => true,
        // The C1 introducers, U+0090, U+009B and U+009D to U+009F.
        0xc2 => matches!(bytes.get(index + 1), Some(0x90 | 0x9b | 0x9d | 0x9e | 0x9f)),
        _ => false,
    })
}

/// The answer of [`sanitize_terminal_replay_chunk`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SanitizedReplayChunk {
    pub visible_text: String,
    pub pending_control_sequence: String,
}

/// Drop terminal query/response sequences from one chunk of output bound for the replay ring. `pending_control_sequence` carries a sequence
/// split across chunks: pass back what the previous call returned; it is not part of `visible_text` until its end arrives.
pub fn sanitize_terminal_replay_chunk(pending_control_sequence: &str, data: &str) -> SanitizedReplayChunk {
    if pending_control_sequence.is_empty() && next_history_sequence_start(data, 0).is_none() {
        return SanitizedReplayChunk { visible_text: data.to_owned(), pending_control_sequence: String::new() };
    }

    let input = format!("{pending_control_sequence}{data}");
    let bytes = input.as_bytes();
    let mut visible_text = String::with_capacity(input.len());
    let mut index = 0;
    let pending = |visible_text: String, index: usize| SanitizedReplayChunk { visible_text, pending_control_sequence: input[index..].to_owned() };

    while let Some(ch) = input[index..].chars().next() {
        // What follows the introducer: ESC and a byte, or one C1 character (two bytes too). `[` and U+009B open a CSI sequence, and so on.
        let introduces = match ch {
            '\u{1b}' => match bytes.get(index + 1) {
                None => return pending(visible_text, index),
                Some(next) => Some(*next),
            },
            '\u{9b}' => Some(b'['),
            '\u{9d}' => Some(b']'),
            '\u{90}' => Some(b'P'),
            '\u{9e}' => Some(b'^'),
            '\u{9f}' => Some(b'_'),
            _ => None,
        };
        index = match introduces {
            Some(b'[') => {
                let body = index + 2;
                let Some(length) = bytes[body..].iter().position(|&byte| is_csi_final_byte(byte)) else {
                    return pending(visible_text, index);
                };
                let ends = body + length;
                if !should_strip_csi_sequence(&input[body..ends], bytes[ends]) {
                    visible_text.push_str(&input[index..=ends]);
                }
                ends + 1
            }
            Some(kind @ (b']' | b'P' | b'^' | b'_')) => {
                let Some(terminator) = find_string_terminator_index(&input, index + 2) else {
                    return pending(visible_text, index);
                };
                let content = strip_string_terminator(&input[index + 2..terminator]);
                let strip = (kind == b']' && should_strip_osc_sequence(content)) || (kind == b'P' && should_strip_dcs_sequence(content));
                if !strip {
                    visible_text.push_str(&input[index..terminator]);
                }
                terminator
            }
            Some(_) => {
                let Some(ends) = find_escape_sequence_end_index(&input, index + 1) else {
                    return pending(visible_text, index);
                };
                visible_text.push_str(&input[index..ends]);
                ends
            }
            // One slice per printable run: every chunk of coloured output reaches this loop.
            None => {
                let next = next_history_sequence_start(&input, index + 1).unwrap_or(input.len());
                visible_text.push_str(&input[index..next]);
                next
            }
        };
    }

    SanitizedReplayChunk { visible_text, pending_control_sequence: String::new() }
}

#[cfg(test)]
#[path = "terminal_history_test.rs"]
mod terminal_history_test;
