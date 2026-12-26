//! Port of apps/daemon/src/workflows/agent/secret-text.ts
//!
//! Keeping secret values out of the agent block's persisted state (spec §5.7, §5.8).
//!
//! An agent block's prompt may carry `{{ secrets.X }}`, and the block persists what it is about to send (its template, its prompt, the pending
//! input, the command body) in its `WaitingOn` BEFORE the POST, so a restart re-sends the same text, and `WaitingOn` lands in `run.json`
//! unredacted. So the block never keeps a secret's value in that state: every occurrence of a secret value (the engine redactor's own matching:
//! ≥ 4 characters, longest value first, one pass) is replaced by a marker naming the secret, `\u{E000}<NAME>\u{E001}` (Unicode private-use code
//! points, which no prompt, git status or `{variable}` produces), and the value is put back only in the body actually POSTed. A resumed
//! `creating` / `sending` therefore re-sends the real values, read from the run's secrets at that moment. A marker naming a secret that no longer
//! exists is sent as nothing.
//!
//! Unlike `«secret:NAME»`, the marker is reversible without ambiguity: a prompt can quote the redactor's placeholder text, but not a private-use
//! pair.
use indexmap::IndexMap;
use orq_root_3::workflows::sandbox::redact::create_redactor;
use rt::regex::Regex;

const OPEN: char = '\u{E000}';
const CLOSE: char = '\u{E001}';

fn marker() -> &'static Regex {
    rt::re!("\u{E000}([^\u{E000}\u{E001}]+)\u{E001}", "g")
}

fn secret_marker(name: &str) -> String {
    format!("{OPEN}{name}{CLOSE}")
}

/// Every secret value replaced by its marker; already-protected state stays protected.
pub fn protect_secrets(text: &str, secrets: &IndexMap<String, String>) -> String {
    if text.is_empty() {
        return String::new();
    }
    let redactor = create_redactor(secrets);
    let mut out = String::with_capacity(text.len());
    let protect = |out: &mut String, part: &str| {
        let mut at = 0;
        for found in redactor.byte_matches(part.as_bytes()) {
            out.push_str(&part[at..found.start]);
            out.push_str(&secret_marker(&found.name));
            at = found.end;
        }
        out.push_str(&part[at..]);
    };
    // The executor protects each persisted stage. A marker's name may itself be another secret's value: preserve existing markers rather than
    // nesting a new marker inside one.
    let mut at = 0;
    for kept in marker().match_all(text) {
        protect(&mut out, &text[at..kept.start()]);
        out.push_str(kept.text());
        at = kept.end();
    }
    protect(&mut out, &text[at..]);
    out
}

/// Every marker replaced by its secret's value (only for what is sent, never for what is kept).
pub fn reveal_secrets(text: &str, secrets: &IndexMap<String, String>) -> String {
    if !text.contains(OPEN) {
        return text.to_owned();
    }
    marker().replace_with(text, |found| secrets.get(found.str(1)).cloned().unwrap_or_default())
}
