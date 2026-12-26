//! Port of packages/api/src/agent-chat/command-output.ts
//!
//! What a command row shows under its label: one rule for the GUI's timeline and the MCP's `read_transcript`.
//!
//! A `command_execution` row's `detail` is the line its provider chose, and for some providers that line is the command again:
//! Grok's ACP tool call repeats the command there (ingestion cuts a long one short with "...") and carries what it printed in
//! `rawOutput` or in ACP `content` blocks. So a command row shows the output its provider data carries whenever `detail` says
//! less (it is empty, it repeats the row's title, or, on a call whose data says it executes, it repeats the command), and no
//! detail at all when it only echoes the command and no output has arrived. Otherwise the provider's `detail` stands.
//!
//! The output read here is the one the wire carries: on every read path `slim_activity_payload` has cut it to a one-line
//! preview, and `GET …/items/:itemId` holds the whole of it. [`command_output_text`] reads the WHOLE output out of the
//! unslimmed item, from the one list of places the preview reads, in its order.

use serde_json::Value;

/// A command's output as its item stores it ([`stored_command_output`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCommandOutput {
    pub text: String,
    /// Whether `text` is all of the output.
    pub whole: bool,
}

/// The WHOLE output a command's provider data carries, as the provider wrote it: nothing trimmed. A place of several pieces
/// (`stdout` then `stderr`; ACP content blocks) starts each piece on a line of its own: a newline goes between two pieces only
/// where the first does not already end with one. `None` when the data (absent or not) carries no output.
///
/// Read it from the UNSLIMMED item: on the wire the output is already cut to its preview. Output the provider only streamed is
/// in no item's data at all: `GET …/items/:itemId/output` joins its chunks instead.
pub fn command_output_text(data: Option<&Value>) -> Option<String> {
    todo!()
}

/// A command's output as its ITEM stores it (`GET …/items/:itemId`, the unslimmed read), and whether that is all of it.
///
/// - An item stored whole holds its output whole: `whole: true`.
/// - A COMPLETION stored cut (`payload.truncated`) holds only part of its output: `whole: false`. A reader asks the call's
///   streamed output first, which the host joins whole, and answers the kept part only when that comes back empty, saying it is
///   only part of the output.
/// - An UPDATE stored cut holds no part of it: ingestion persists every `tool.updated` already slimmed, its data a one-line
///   preview that is never labelled as the output. `None`, as for an item that is no command's, or whose data carries no output.
pub fn stored_command_output(activity_kind: &str, payload: &Value) -> Option<StoredCommandOutput> {
    todo!()
}

/// The `options` of [`command_display_detail`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandDisplayDetailOptions<'a> {
    /// The detail the caller kept, as it is; `None` reads as an empty detail.
    pub detail: Option<&'a str>,
}

/// The detail a row shows for this activity payload: for a `command_execution` payload the module's rule, for any other the
/// row's `detail` as it is.
///
/// The row's `detail` is the payload's own, trimmed, unless `options` names the one the caller kept. The command is the
/// payload's `command`, else its data's; an echo counts only on a call whose data says it executes (`data.kind`, ACP's
/// `execute`).
pub fn command_display_detail(payload: &Value, options: Option<CommandDisplayDetailOptions<'_>>) -> Option<String> {
    todo!()
}
