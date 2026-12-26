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
    remaining_bytes: Option<i64>,
) -> Vec<PlannedAttachment<'a>> {
    todo!()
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
    todo!()
}

/// The line a question ANSWER names a file with (§6.2): `Attached file: <name> (<path>)`, or `(not available)` for a file the host can no
/// longer resolve.
pub fn attached_file_line(name: &str, path: Option<&str>) -> String {
    todo!()
}

/// The inverse of [`append_attachment_path_lines`], for a provider's NATIVE history: `text` without exactly one trailing block in the shape that
/// function writes. Anything else (a block typed mid-message, a block with only whitespace before it) is returned whole.
pub fn strip_attachment_path_lines(text: &str) -> &str {
    todo!()
}

/// Whether `text` is exactly one block and nothing else: the shape [`append_attachment_path_lines`] writes. The strip and Claude's replay
/// projection both key on it: change all three together.
pub fn is_attachment_path_block(text: &str) -> bool {
    todo!()
}
