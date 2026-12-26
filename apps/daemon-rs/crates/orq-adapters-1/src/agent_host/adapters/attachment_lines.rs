//! Port of apps/daemon/src/agent-host/adapters/attachment-lines.ts
//!
//! The path line a non-native attachment rides into the prompt (§4.1, §4.5).
//!
//! The one spelling of that step, called by each adapter for exactly the refs it does not ingest natively: Claude ingests images, Codex
//! images by path, OpenCode image/`text/*`/pdf as `file` parts, Grok nothing.
//!
//! Two rules, both load-bearing:
//! - **A suffix, never a prefix or a wrap** (§4.6.9): a `/command` the user typed stays first.
//! - **A path the text already names is skipped.** The composer inserts the path at the caret when the upload completes (§7.4), so the common
//!   case appends nothing; this block is the guarantee for the text the user edited it out of, an older bundle, or a ref delivered from
//!   outside the composer.
use orq_api_agent_chat_13::api_pkg::agent_chat::AttachmentRef;
use rt::{re, str16};

/// Orquester's direct-input budget. Keep large batches usable across providers and leave the remaining uploads accessible by their resolved
/// path. Count only parts the adapter can ingest.
const MAX_NATIVE_PARTS: usize = 20;

/// One attachment as [`plan_attachments`] places it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedAttachment<'a> {
    pub attachment: &'a AttachmentRef,
    /// The adapter hands it to the provider itself; otherwise it rides as a path line.
    pub native: bool,
    /// The name its path line shows: `[Image #n] name` for an image, numbered as the composer numbers them even when files are interleaved or
    /// names repeat.
    pub path_label: String,
}

/// Which attachments go in natively and which as path lines, in order. `supports` answers whether the adapter can ingest one;
/// `remaining_bytes` is the budget the native ones share, `None` for no limit.
pub fn plan_attachments<'a>(
    attachments: &'a [AttachmentRef],
    supports: impl Fn(&AttachmentRef) -> bool,
    mut remaining_bytes: Option<i64>,
) -> Vec<PlannedAttachment<'a>> {
    let mut remaining = MAX_NATIVE_PARTS;
    let mut image = 0;
    attachments
        .iter()
        .map(|attachment| {
            let is_image = attachment.attachment_type() == "image";
            if is_image {
                image += 1;
            }
            let size = attachment.size_bytes().unwrap_or(0);
            let supported = supports(attachment);
            // Keep direct images a prefix. A smaller later image must not take an earlier one's number.
            if (supported && remaining_bytes.is_some_and(|left| size > left)) || (!supported && is_image) {
                remaining = 0;
            }
            let native = remaining > 0 && supported;
            if native {
                remaining -= 1;
                remaining_bytes = remaining_bytes.map(|left| left.saturating_sub(size));
            }
            let name = attachment.name();
            let path_label = if is_image { format!("[Image #{image}] {name}") } else { name.to_owned() };
            PlannedAttachment { attachment, native, path_label }
        })
        .collect()
}

/// One line of the `Attached files:` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentPathLine {
    /// The original file name, for the agent's benefit; the path is what it reads.
    pub name: String,
    /// Absolute host path, as `AdapterContext::resolve_attachment_path` answers it.
    pub path: String,
}

/// `text` with an `Attached files:` block after it for the attachments whose path it does not name yet. `named_in` is the text that check
/// reads, `text` when `None`: a skill dispatch splits the message into a leading block and a command block, and a path typed in either counts
/// as named.
pub fn append_attachment_path_lines(text: &str, attachments: &[AttachmentPathLine], named_in: Option<&str>) -> String {
    let named_in = named_in.unwrap_or(text);
    let missing: Vec<String> = attachments
        .iter()
        .filter(|attachment| !named_in.contains(&attachment.path))
        .map(|attachment| format!("- {}: {}", single_line_name(&attachment.name), attachment.path))
        .collect();
    if missing.is_empty() {
        return text.to_owned();
    }
    let block = format!("Attached files:\n{}", missing.join("\n"));
    if text.is_empty() { block } else { format!("{text}\n\n{block}") }
}

/// The line a question ANSWER names a file with (§6.2): `Attached file: <name> (<path>)`, or `(not available)` for a file the host can no
/// longer resolve. The orchestrator folds it into a native answer's text, and echoes it under its question in a message-mode answer, where
/// naming the path is what lets [`append_attachment_path_lines`] find the file already named and add no block of its own.
pub fn attached_file_line(name: &str, path: Option<&str>) -> String {
    format!("Attached file: {} ({})", single_line_name(name), path.unwrap_or("not available"))
}

/// A name in a line is capped at this many code points.
const LINE_NAME_MAX_CHARS: usize = 255;

/// A name as a line shows it. A name is the uploader's text and the command hop bounds it only as non-empty, so every run of control characters
/// (C0, DEL, C1), Unicode line or paragraph separators and other whitespace becomes one space (a line break in it would forge a line of the
/// user's turn), the ends are trimmed, the length is capped, and a name with nothing left is `attachment`: a line always names something.
fn single_line_name(name: &str) -> String {
    let flat = re!(r"[\u0000-\u001f\u007f-\u009f\u2028\u2029]+", "g").replace(name, " ");
    let flat = re!(r"\s+", "g").replace(&flat, " ");
    let capped: String = str16::trim(&flat).chars().take(LINE_NAME_MAX_CHARS).collect();
    let capped = str16::trim_end(&capped);
    if capped.is_empty() { "attachment".to_owned() } else { capped.to_owned() }
}

/// The inverse of [`append_attachment_path_lines`], for a provider's NATIVE history: `text` without exactly one trailing block in the shape that
/// function writes. Anything else (a block typed mid-message, a block with only whitespace before it) is returned whole. The block is provider
/// input the host never persists, but the CLI's own transcript keeps it, so a thread resumed from there would replay it in the user's bubble.
///
/// A line is `- <name>: <path>`, checked by a lookahead and then consumed whole. `- [^\n]*: [^\n]+` accepts the same lines, but splits a line
/// holding several ": " in as many ways, and a block-shaped run that fails at its end then retries every combination: exponential, on the one
/// event loop every thread shares.
pub fn strip_attachment_path_lines(text: &str) -> &str {
    let Some(found) = re!(r"(?:^|\n\n)Attached files:(?:\n- (?=[^\n]*: [^\n])[^\n]*)+$").exec(text) else { return text };
    let kept = found.before();
    // A block that is the whole message is all the user sent, and a replay has no attachment chips to show instead, so it stays as the turn's
    // evidence.
    if str16::trim(kept).is_empty() { text } else { kept }
}

/// Whether `text` is exactly one block and nothing else: the shape [`append_attachment_path_lines`] writes. The strip and Claude's replay
/// projection both key on it: change all three together.
pub fn is_attachment_path_block(text: &str) -> bool {
    re!(r"^Attached files:(?:\n- (?=[^\n]*: [^\n])[^\n]*)+$").test(text)
}

#[cfg(test)]
#[path = "attachment_lines_test.rs"]
mod attachment_lines_test;
