//! Port of apps/daemon/src/knowledge/store/validate.ts
//!
//! The limits of an entry's and a collection's fields. Every refusal is a `KnowledgeError`; `where_` names the item in its message. Lengths are
//! in UTF-16 units.
use super::errors::{KnowledgeError, invalid};
use orq_api_5::api_pkg::{
    KNOWLEDGE_COLLECTION_DESCRIPTION_MAX, KNOWLEDGE_COLLECTION_NAME_MAX, KNOWLEDGE_ENTRY_MAX_BYTES, KNOWLEDGE_TITLE_MAX, KnowledgeErrorCode,
};
use rt::url::Url;
use rt::{Result, date, re, str16};
use std::borrow::Cow;

pub const KNOWLEDGE_KIND_MAX: usize = 40;
pub const KNOWLEDGE_AUTHOR_MAX: usize = 120;
pub const KNOWLEDGE_HANDLE_MAX: usize = 64;
pub const KNOWLEDGE_URL_MAX: usize = 2_048;
/// A derived title (no title given) is the body's first line, cut to this.
const DERIVED_TITLE_MAX: usize = 80;

/// `value.normalize("NFC").replace(/\s+/g, " ").trim()`.
fn one_line(value: &str) -> String {
    str16::one_line(&str16::nfc(value))
}

/// The body as stored: verbatim except a BOM and trailing whitespace; refuses empty and oversized.
pub fn check_body(body: &str, where_: &str) -> Result<String> {
    let stored = str16::trim_end(body.strip_prefix('\u{feff}').unwrap_or(body));
    if str16::trim(stored).is_empty() {
        return Err(invalid(format!("{where_}: the body is empty.")));
    }
    let bytes = stored.len();
    if bytes > KNOWLEDGE_ENTRY_MAX_BYTES {
        let message = format!("{where_}: the body is {bytes} bytes; the limit is {KNOWLEDGE_ENTRY_MAX_BYTES}. Split it into several entries.");
        return Err(KnowledgeError::new(KnowledgeErrorCode::TooLarge, message).into());
    }
    Ok(stored.to_owned())
}

/// The title on one line; refuses empty and too long.
pub fn check_title(title: &str, where_: &str) -> Result<String> {
    let clean = one_line(title);
    if clean.is_empty() {
        return Err(invalid(format!("{where_}: the title is empty.")));
    }
    if str16::len(&clean) > KNOWLEDGE_TITLE_MAX {
        return Err(invalid(format!("{where_}: the title is longer than {KNOWLEDGE_TITLE_MAX} characters.")));
    }
    Ok(clean)
}

/// The first `max` UTF-16 units of a longer text, one fewer when the cut would keep half a surrogate pair.
pub fn head_units(text: &str, max: usize) -> Cow<'_, str> {
    let half = max.checked_sub(1).and_then(|last| str16::char_code_at(text, last)).is_some_and(|unit| (0xd800..=0xdbff).contains(&unit));
    str16::slice(text, 0, max as i64 - i64::from(half))
}

/// A title from the body's first meaningful line (Markdown markers dropped).
pub fn derive_title(body: &str) -> String {
    for line in body.split('\n') {
        let unmarked = re!(r"^\s*(?:#{1,6}\s+|[-*+>]\s+|\d+[.)]\s+)").replace(line, "");
        let text = one_line(&unmarked.replace(['*', '_', '`'], ""));
        if text.is_empty() {
            continue;
        }
        if str16::len(&text) > DERIVED_TITLE_MAX {
            return format!("{}…", str16::trim_end(&head_units(&text, DERIVED_TITLE_MAX - 1)));
        }
        return text;
    }
    "Untitled".to_owned()
}

/// The kind on one line; "note" when absent or empty.
pub fn check_kind(kind: Option<&str>, where_: &str) -> Result<String> {
    let clean = one_line(kind.unwrap_or_default());
    if clean.is_empty() {
        return Ok("note".to_owned());
    }
    if str16::len(&clean) > KNOWLEDGE_KIND_MAX {
        return Err(invalid(format!("{where_}: the kind is longer than {KNOWLEDGE_KIND_MAX} characters.")));
    }
    Ok(clean)
}

/// The author on one line; `None` when absent, null or empty.
pub fn check_author(author: Option<&str>, where_: &str) -> Result<Option<String>> {
    let clean = one_line(author.unwrap_or_default());
    if clean.is_empty() {
        return Ok(None);
    }
    if str16::len(&clean) > KNOWLEDGE_AUTHOR_MAX {
        return Err(invalid(format!("{where_}: the author is longer than {KNOWLEDGE_AUTHOR_MAX} characters.")));
    }
    Ok(Some(clean))
}

/// Without the "@"; no whitespace.
pub fn check_handle(handle: Option<&str>, where_: &str) -> Result<Option<String>> {
    let line = one_line(handle.unwrap_or_default());
    let clean = line.trim_start_matches('@');
    if clean.is_empty() {
        return Ok(None);
    }
    if str16::len(clean) > KNOWLEDGE_HANDLE_MAX || clean.contains(str16::is_whitespace) {
        return Err(invalid(format!("{where_}: \"{}\" is not a handle.", str16::slice(clean, 0, 80))));
    }
    Ok(Some(clean.to_owned()))
}

/// An http(s) URL as given, trimmed.
pub fn check_url(url: Option<&str>, where_: &str) -> Result<Option<String>> {
    let clean = str16::trim(url.unwrap_or_default());
    if clean.is_empty() {
        return Ok(None);
    }
    if str16::len(clean) > KNOWLEDGE_URL_MAX {
        return Err(invalid(format!("{where_}: the URL is too long.")));
    }
    let Ok(parsed) = Url::parse(clean) else {
        return Err(invalid(format!("{where_}: \"{}\" is not a URL.", str16::slice(clean, 0, 80))));
    };
    if !matches!(parsed.protocol(), "http:" | "https:") {
        return Err(invalid(format!("{where_}: only http(s) URLs are kept.")));
    }
    Ok(Some(clean.to_owned()))
}

/// An ISO date (`2026-10-11`) or date-time.
pub fn check_posted_at(posted_at: Option<&str>, where_: &str) -> Result<Option<String>> {
    let clean = str16::trim(posted_at.unwrap_or_default());
    if clean.is_empty() {
        return Ok(None);
    }
    let valid = if re!(r"^\d{4}-\d{2}-\d{2}$").test(clean) {
        !date::parse(&format!("{clean}T00:00:00Z")).is_nan()
    } else {
        re!(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d{1,9})?)?(?:Z|[+-]\d{2}:\d{2})?$").test(clean) && !date::parse(clean).is_nan()
    };
    if !valid {
        return Err(invalid(format!("{where_}: postedAt must be an ISO date (2026-10-11) or date-time.")));
    }
    Ok(Some(clean.to_owned()))
}

/// The collection's name on one line; refuses empty, too long and the reserved names.
pub fn check_collection_name(name: &str) -> Result<String> {
    let clean = one_line(name);
    if clean.is_empty() {
        return Err(invalid("A collection needs a name.".to_owned()));
    }
    if str16::len(&clean) > KNOWLEDGE_COLLECTION_NAME_MAX {
        return Err(invalid(format!("A collection name is at most {KNOWLEDGE_COLLECTION_NAME_MAX} characters.")));
    }
    if matches!(clean.to_lowercase().as_str(), "unfiled" | "all") {
        return Err(invalid(format!("\"{clean}\" is reserved.")));
    }
    Ok(clean)
}

/// The description on one line; "" when absent.
pub fn check_collection_description(description: Option<&str>) -> Result<String> {
    let clean = one_line(description.unwrap_or_default());
    if str16::len(&clean) > KNOWLEDGE_COLLECTION_DESCRIPTION_MAX {
        return Err(invalid(format!("A collection description is one line of at most {KNOWLEDGE_COLLECTION_DESCRIPTION_MAX} characters.")));
    }
    Ok(clean)
}
