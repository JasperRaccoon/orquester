//! Port of packages/api/src/repo-identities.ts
//!
//! Repo identities: a user-chosen icon and label per git repository, shown wherever a project's repo is named.
//!
//! Owned by the daemon so every client and every workspace shares one identity per repo: persisted at
//! `<appdir>/daemon/repo-identities.json` (image icons as files beside it), served by `/api/repo-identities`, and every
//! change is broadcast on [`REPO_IDENTITIES_CHANNEL`].
//!
//! A repo is known by its `repoKey`: `ProjectSummary.repoKey`, the daemon's canonical lowercased `host/owner/repo` of a
//! checkout's `origin` remote. Only remote-backed repos have one; a local-only repo has no identity.
use rt::{str16, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// Limits (enforced by the daemon; the UI mirrors them)

/// A stored icon image, after any client-side shrinking.
pub const REPO_ICON_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Content types an upload may declare (and its bytes must sniff as).
pub const REPO_ICON_UPLOAD_TYPES: &[RepoIconUploadType] = RepoIconUploadType::ALL;

string_enum! {
    /// One of [`REPO_ICON_UPLOAD_TYPES`].
    pub enum RepoIconUploadType {
        Png = "image/png",
        Jpeg = "image/jpeg",
        Webp = "image/webp",
        Svg = "image/svg+xml",
    }
}
impl From<RepoIconUploadType> for RepoIconStoredType {
    fn from(upload: RepoIconUploadType) -> Self {
        match upload {
            RepoIconUploadType::Png => Self::Png,
            RepoIconUploadType::Jpeg => Self::Jpeg,
            RepoIconUploadType::Webp => Self::Webp,
            RepoIconUploadType::Svg => Self::Svg,
        }
    }
}

/// Content types a stored icon may have: uploads, plus ICO from a website favicon.
pub use orq_config_3::config_pkg::repo_identities::REPO_ICON_STORED_CONTENT_TYPES as REPO_ICON_STORED_TYPES;

/// One of [`REPO_ICON_STORED_TYPES`] (the stored record's type: the same union in TS).
pub use orq_config_3::config_pkg::repo_identities::RepoIconStoredContentType as RepoIconStoredType;

/// UTF-16 units, after trimming.
pub const REPO_LABEL_MAX: usize = 80;

pub const REPO_KEY_MAX: usize = 512;

/// UTF-8 bytes of one emoji (ZWJ family sequences run long).
pub const REPO_EMOJI_MAX_BYTES: usize = 32;

/// A typed website domain, before normalization.
pub const REPO_FAVICON_DOMAIN_MAX: usize = 253;

// The record and the routes

/// Where a fetched icon came from. Serialised with `kind: "favicon"`, its only kind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "favicon")]
pub struct RepoFaviconSource {
    /// The normalized hostname the icon was fetched from, e.g. `matssmile.com`.
    pub domain: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RepoIcon {
    Emoji {
        value: String,
    },
    Image {
        content_type: RepoIconStoredType,
        /// Changes whenever the bytes do; part of the icon URL so caches never go stale.
        version: String,
        /// Absent: the user uploaded it.
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<RepoFaviconSource>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentity {
    pub repo_key: String,
    /// Absent: the UI shows the repo's own `owner/repo` name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Absent: the UI shows its neutral repo icon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<RepoIcon>,
    pub updated_at: String,
}

/// TS `repoIdentityRoutes`.
pub mod repo_identity_routes {
    /// GET → `RepoIdentitiesResponse`.
    pub const LIST: &str = "/api/repo-identities";
    /// PUT `SetRepoLabelRequest` → `RepoIdentityResponse`.
    pub const LABEL: &str = "/api/repo-identities/label";
    /// PUT `SetRepoEmojiRequest` → `RepoIdentityResponse`.
    pub const EMOJI: &str = "/api/repo-identities/emoji";
    /// `?repoKey=`. POST (raw `application/octet-stream` body, `&contentType=` one of `REPO_ICON_UPLOAD_TYPES`) →
    /// `RepoIdentityResponse`; GET → the image bytes; DELETE (any icon kind) → `RepoIdentityResponse`.
    pub const ICON: &str = "/api/repo-identities/icon";
    /// POST `FetchRepoFaviconRequest` → `RepoIdentityResponse`.
    pub const FAVICON: &str = "/api/repo-identities/favicon";
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentitiesResponse {
    pub identities: Vec<RepoIdentity>,
}

/// The identity after a change; `null` when it has neither label nor icon left.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentityResponse {
    pub identity: Option<RepoIdentity>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetRepoLabelRequest {
    pub repo_key: String,
    /// `null` or blank clears it.
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetRepoEmojiRequest {
    pub repo_key: String,
    pub emoji: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchRepoFaviconRequest {
    pub repo_key: String,
    /// `matssmile.com`, `www.matssmile.com` or `https://matssmile.com/any/path`.
    pub domain: String,
}

string_enum! {
    /// Refusal codes (`{ code, message }` bodies). The message is user-facing and names the domain for the favicon codes; it never
    /// carries a fetched response body.
    pub enum RepoIdentityErrorCode {
        /// 400
        InvalidRepoKey = "INVALID_REPO_KEY",
        /// 400
        InvalidLabel = "INVALID_LABEL",
        /// 400
        InvalidEmoji = "INVALID_EMOJI",
        /// 400 — bad content type, bytes that don't sniff as it, a broken SVG
        InvalidIcon = "INVALID_ICON",
        /// 413
        IconTooLarge = "ICON_TOO_LARGE",
        /// 404 — GET of a repo with no image icon
        IconNotFound = "ICON_NOT_FOUND",
        /// 400
        FaviconBadDomain = "FAVICON_BAD_DOMAIN",
        /// 400 — resolves to a loopback/private/link-local/metadata address
        FaviconBlocked = "FAVICON_BLOCKED",
        /// 502 — DNS, TLS, timeout, non-2xx page
        FaviconUnreachable = "FAVICON_UNREACHABLE",
        /// 404 — the site has no usable icon
        FaviconNotFound = "FAVICON_NOT_FOUND",
        /// 409 — a fetch for this repo is already running
        FaviconBusy = "FAVICON_BUSY",
        /// 503 — the store could not be read; changes are refused
        RepoIdentitiesUnavailable = "REPO_IDENTITIES_UNAVAILABLE",
        /// 500 — an unexpected failure
        RepoIdentitiesError = "REPO_IDENTITIES_ERROR",
    }
}

// Events

/// The `/events` channel every identity change is broadcast on.
pub const REPO_IDENTITIES_CHANNEL: &str = "repo-identities";

/// Payload: [`RepoIdentityChangedPayload`].
pub const REPO_IDENTITY_CHANGED: &str = "repoIdentity.changed";

/// What [`REPO_IDENTITY_CHANGED`] carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum RepoIdentityChangedPayload {
    Changed {
        identity: RepoIdentity,
    },
    Deleted {
        repo_key: String,
        /// Always `true`.
        deleted: bool,
    },
}

// Validation shared by the daemon and the UI

/// Why `repo_key` is not a repo key, or `None` when it is one: a lowercased `host/owner[/…]/repo` of at most
/// [`REPO_KEY_MAX`] chars, never a filesystem path, never `..`. (TS takes `unknown`: pass `""` for a non-string, it answers
/// the same.)
pub fn repo_key_problem(repo_key: &str) -> Option<String> {
    if repo_key.is_empty() {
        return Some("The repo key is empty.".into());
    }
    if str16::len(repo_key) > REPO_KEY_MAX {
        return Some("The repo key is too long.".into());
    }
    if rt::re!(r"[\s\u0000-\u001f\u007f]").test(repo_key) {
        return Some("The repo key may not contain whitespace or control characters.".into());
    }
    if repo_key != repo_key.to_lowercase() {
        return Some("The repo key must be lowercase.".into());
    }
    if rt::re!(r"^[/\\]|^[a-z]:", "i").test(repo_key) || repo_key.contains('\\') {
        return Some("The repo key may not be a path.".into());
    }
    let segments: Vec<&str> = repo_key.split('/').collect();
    if segments.len() < 3 || segments.iter().any(|s| matches!(*s, "" | "." | "..")) {
        return Some("The repo key must look like host/owner/repo.".into());
    }
    None
}

/// The label as stored: trimmed; `None` when blank (clear it). See [`repo_label_problem`].
pub fn normalize_repo_label(label: Option<&str>) -> Option<String> {
    let trimmed = str16::trim(label.unwrap_or(""));
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Why a normalized label cannot be stored, or `None` when it can.
pub fn repo_label_problem(label: &str) -> Option<String> {
    if str16::len(label) > REPO_LABEL_MAX {
        return Some(format!("A label is at most {REPO_LABEL_MAX} characters."));
    }
    if rt::re!(r"[\u0000-\u001f\u007f]").test(label) {
        return Some("A label may not contain control characters.".into());
    }
    None
}

/// True when `value` (already trimmed) is exactly one emoji grapheme of bounded size.
pub fn is_single_emoji(value: &str) -> bool {
    if value.is_empty() || value.len() > REPO_EMOJI_MAX_BYTES {
        return false;
    }
    if !rt::re!(r"\p{Extended_Pictographic}|\p{Regional_Indicator}|\u20E3", "u").test(value) {
        return false;
    }
    rt::intl::graphemes(value).take(2).count() == 1
}

/// Whether an unknown value is a [`RepoIconUploadType`] ([`RepoIconUploadType::from_name`] gives it).
pub fn is_repo_icon_upload_type(value: &Value) -> bool {
    value.as_str().and_then(RepoIconUploadType::from_name).is_some()
}

/// Whether an unknown value is a [`RepoIconStoredType`] ([`RepoIconStoredType::from_name`] gives it).
pub fn is_repo_icon_stored_type(value: &Value) -> bool {
    value.as_str().and_then(RepoIconStoredType::from_name).is_some()
}

#[cfg(test)]
#[path = "repo_identities_test.rs"]
mod repo_identities_test;
