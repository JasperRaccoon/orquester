//! Port of apps/daemon/src/boxes/agent-ssh/authorized-keys.ts
//!
//! Agent SSH Phase 1 (spec 2026-11-22 §4.3): the lines Orquester adds to a box work user's `~/.ssh/authorized_keys`, found again by their tag comment
//! (`agent_ssh_key_comment`). Pure text functions: every line that is not ours, comments and blank lines included, is kept byte for byte.
use orq_api_5::api_pkg::AgentSshKeyTag;
use rt::Result;

/// Hours added to the deadline in `expiry-time`: sshd before 9.x reads its timespec in the box's local time zone (a trailing `Z` it does not know makes
/// the whole line invalid), and no zone is more than 14 hours ahead of UTC, so the key never lapses before its deadline wherever the box is.
/// Revocation removes the line at the deadline itself; this is only the backstop.
pub const EXPIRY_ZONE_MARGIN_HOURS: i64 = 14;

/// One `authorized_keys` line split up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizedKeyLine {
    pub options: Option<String>,
    pub key_type: String,
    pub key: String,
    pub comment: String,
}

/// `None` for blank lines, comments and lines it cannot read.
pub fn parse_authorized_key_line(line: &str) -> Option<AuthorizedKeyLine> {
    todo!()
}

/// The tag of a line Orquester added; `None` for every other line.
pub fn agent_key_tag_of_line(line: &str) -> Option<AgentSshKeyTag> {
    todo!()
}

/// `expiry-time`'s timespec for a deadline (epoch ms): `YYYYMMDDHHMM` in UTC, [`EXPIRY_ZONE_MARGIN_HOURS`] after it.
pub fn authorized_key_expiry(deadline_ms: i64) -> String {
    todo!()
}

/// The line for one key: `[expiry-time="…" ]<type> <base64> <tag comment>`. `public_key` is `<type> <base64>`; fails when it is not one.
pub fn authorized_key_line(public_key: &str, comment: &str, deadline_ms: Option<i64>) -> Result<String> {
    todo!()
}

/// `content` with every Orquester line for which `drop(tag)` holds removed, and `add` appended (lines whose tag equals an added line's are removed
/// first, so a key is never there twice). Lines that are not ours stay as they are; the file keeps a final newline when it has any line.
pub fn rewrite_authorized_keys(content: &str, drop: impl Fn(&AgentSshKeyTag) -> bool, add: &[String]) -> String {
    todo!()
}
