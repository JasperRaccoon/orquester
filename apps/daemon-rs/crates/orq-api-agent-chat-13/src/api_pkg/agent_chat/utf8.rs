//! Port of packages/api/src/agent-chat/utf8.ts
//!
//! UTF-8, byte-wise: the rule both sides of a byte-window read must share. The agent host cuts `GET …/items/:itemId/output`
//! windows with it and the MCP's `read_tool_output` trims every window with it: a page is byte-identical whichever side cut it
//! only while both read a lead byte the same way, so there is one definition.

/// How many bytes the UTF-8 character a lead byte starts takes (1 for ASCII, or for a byte no character starts with).
pub const fn utf8_sequence_length(lead: u8) -> usize {
    match lead {
        0xf0.. => 4,
        0xe0.. => 3,
        0xc0.. => 2,
        _ => 1,
    }
}
