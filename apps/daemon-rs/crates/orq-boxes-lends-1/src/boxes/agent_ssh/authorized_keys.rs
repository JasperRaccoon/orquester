//! Port of apps/daemon/src/boxes/agent-ssh/authorized-keys.ts
//!
//! Agent SSH Phase 1 (spec 2026-11-22 §4.3): the lines Orquester adds to a box work user's `~/.ssh/authorized_keys`, found again by their tag comment
//! (`agent_ssh_key_comment`). Pure text functions: every line that is not ours, comments and blank lines included, is kept byte for byte.
use orq_api_5::api_pkg::{AgentSshKeyTag, parse_agent_ssh_key_comment};
use rt::date::Date;
use rt::{Error, Regex, Result, re, str16};

/// Key types an `authorized_keys` line may start with (OpenSSH `sshkey.c`), options absent.
fn key_type() -> &'static Regex {
    re!(r"^(?:ssh-(?:ed25519|rsa|dss)|ecdsa-sha2-nistp(?:256|384|521)|sk-(?:ssh-ed25519|ecdsa-sha2-nistp256)@openssh\.com|(?:ssh-(?:ed25519|rsa|dss)|ecdsa-sha2-nistp(?:256|384|521))-cert-v01@openssh\.com)$")
}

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

/// Skip one options field (`a,b="x y",c`) honouring double quotes; the index after it.
fn end_of_options(line: &str) -> Option<usize> {
    let mut quoted = false;
    let mut chars = line.bytes().enumerate();
    while let Some((index, char)) = chars.next() {
        match char {
            b'\\' if quoted => {
                chars.next();
            }
            b'"' => quoted = !quoted,
            b' ' | b'\t' if !quoted => return Some(index),
            _ => {}
        }
    }
    None
}

/// `None` for blank lines, comments and lines it cannot read.
pub fn parse_authorized_key_line(line: &str) -> Option<AuthorizedKeyLine> {
    let text = str16::trim(line.strip_suffix('\r').unwrap_or(line));
    if text.is_empty() || text.starts_with('#') {
        return None;
    }
    let mut options = None;
    let mut rest = text;
    let first = text.split([' ', '\t']).next().unwrap_or_default();
    if !key_type().test(first) {
        let (before, after) = text.split_at(end_of_options(text)?);
        options = Some(before.to_owned());
        rest = str16::trim_start(after);
    }
    let found = re!(r"^(\S+)[ \t]+(\S+)(?:[ \t]+(.*))?$").exec(rest)?;
    let (kind, key) = (found.str(1), found.str(2));
    if !key_type().test(kind) {
        return None;
    }
    Some(AuthorizedKeyLine { options, key_type: kind.to_owned(), key: key.to_owned(), comment: str16::trim(found.str(3)).to_owned() })
}

/// The tag of a line Orquester added; `None` for every other line.
pub fn agent_key_tag_of_line(line: &str) -> Option<AgentSshKeyTag> {
    parse_agent_ssh_key_comment(&parse_authorized_key_line(line)?.comment)
}

/// `expiry-time`'s timespec for a deadline (epoch ms): `YYYYMMDDHHMM` in UTC, [`EXPIRY_ZONE_MARGIN_HOURS`] after it.
pub fn authorized_key_expiry(deadline_ms: i64) -> String {
    let at = Date::from_ms(deadline_ms + EXPIRY_ZONE_MARGIN_HOURS * 3_600_000);
    format!("{}{:02}{:02}{:02}{:02}", at.get_utc_full_year(), at.get_utc_month() + 1, at.get_utc_date(), at.get_utc_hours(), at.get_utc_minutes())
}

/// The line for one key: `[expiry-time="…" ]<type> <base64> <tag comment>`. `public_key` is `<type> <base64>`; fails when it is not one.
pub fn authorized_key_line(public_key: &str, comment: &str, deadline_ms: Option<i64>) -> Result<String> {
    let parts = re!(r"\s+").split(str16::trim(public_key));
    let (kind, key) = match parts.as_slice() {
        [kind, key, ..] if key_type().test(kind) && !key.is_empty() => (*kind, *key),
        _ => return Err(Error::new("Not an OpenSSH public key.")),
    };
    let expiry = deadline_ms.map(|deadline| format!("expiry-time=\"{}\" ", authorized_key_expiry(deadline))).unwrap_or_default();
    Ok(format!("{expiry}{kind} {key} {comment}"))
}

/// `content` with every Orquester line for which `drop(tag)` holds removed, and `add` appended (lines whose tag equals an added line's are removed
/// first, so a key is never there twice). Lines that are not ours stay as they are; the file keeps a final newline when it has any line.
pub fn rewrite_authorized_keys(content: &str, drop: impl Fn(&AgentSshKeyTag) -> bool, add: &[String]) -> String {
    let added_tags: Vec<AgentSshKeyTag> = add.iter().filter_map(|line| agent_key_tag_of_line(line)).collect();
    let mut lines: Vec<&str> = if content.is_empty() { Vec::new() } else { content.split('\n').collect() };
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let total = lines.len();
    lines.retain(|line| agent_key_tag_of_line(line).is_none_or(|tag| !drop(&tag) && !added_tags.contains(&tag)));
    if lines.len() == total && add.is_empty() {
        return content.to_owned();
    }
    lines.extend(add.iter().map(String::as_str));
    if lines.is_empty() { String::new() } else { format!("{}\n", lines.join("\n")) }
}

#[cfg(test)]
#[path = "authorized_keys_test.rs"]
mod authorized_keys_test;
