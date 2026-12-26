//! Port of packages/config/src/repo-identities.ts
//!
//! `repo-identities.json`: a user-chosen label and icon per git repository (`RepoIdentity` in @orquester/api), owned by the daemon so every
//! client shares one identity per repo. Image icons are files in `repo_icons_dir`, named by the record's `file`.
//!
//! A field a newer build added survives this build's rewrite; a record this build cannot read is kept VERBATIM in `rejected`; a bad outer
//! shape is an error, so the daemon moves the file aside. Any change to an existing field's TYPE or MEANING must bump the file `version`.
use super::auth_sessions::{first_problem, read_records, without_keys};
use rt::json::{self, Value};
use rt::{Error, Regex, re, str16, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::sync::LazyLock;
use zod::{DatetimeOptions, z};

type Map = json::Map<String, Value>;

/// An icon file's name: a generated id plus an extension, never derived from the repo key. Strict on purpose: it is joined onto the icons
/// directory, so no separator, no dot segment, no other shape is ever read or deleted.
pub static REPO_ICON_FILE_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[a-z0-9-]+\.(png|jpg|webp|svg|ico)$").clone());

/// Whether `value` is a generated icon file name.
pub fn is_repo_icon_file_name(value: &str) -> bool {
    str16::len(value) <= 128 && REPO_ICON_FILE_PATTERN.test(value)
}

string_enum! {
    /// A stored icon content type.
    pub enum RepoIconStoredContentType {
        Png = "image/png",
        Jpeg = "image/jpeg",
        Webp = "image/webp",
        Svg = "image/svg+xml",
        Ico = "image/x-icon",
    }
}
/// The stored icon content types; mirrors `REPO_ICON_STORED_TYPES` in @orquester/api.
pub const REPO_ICON_STORED_CONTENT_TYPES: &[RepoIconStoredContentType] = RepoIconStoredContentType::ALL;

zod::schema! {
    /// Checks SHAPE, not the editor's limits (label length, emoji size): a read that re-applied them would hide one a build with other limits
    /// stored.
    pub static REPO_IDENTITY_RECORD_SCHEMA = z::object([
        ("repoKey", z::string().min(1)),
        ("label", z::string().min(1).optional()),
        (
            "icon",
            z::discriminated_union("kind", [
                z::object([("kind", z::literal("emoji")), ("value", z::string().min(1))]).passthrough(),
                z::object([
                    ("kind", z::literal("image")),
                    ("file", z::string().refine(|v| v.as_str().is_some_and(is_repo_icon_file_name), "not a generated icon file name")),
                    ("contentType", z::enum_(REPO_ICON_STORED_CONTENT_TYPES.iter().map(|t| t.as_str()))),
                    ("version", z::string().min(1)),
                    ("source", z::object([("kind", z::literal("favicon")), ("domain", z::string().min(1))]).passthrough().optional()),
                ])
                .passthrough(),
            ])
            .optional(),
        ),
        ("updatedAt", z::string().datetime_with(DatetimeOptions { offset: true, ..Default::default() })),
    ])
    .passthrough();
}

zod::schema! {
    static REPO_IDENTITIES_OUTER_SCHEMA =
        z::object([("version", z::literal(1).default(1)), ("identities", z::array(z::unknown()).default(json!([])))]);
}

/// Where an image icon came from (its `kind` is always `favicon`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIconSourceRecord {
    pub kind: String,
    pub domain: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `RepoIdentityRecord["icon"]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RepoIdentityIconRecord {
    Emoji {
        value: String,
        #[serde(flatten)]
        extra: Map,
    },
    Image {
        file: String,
        content_type: RepoIconStoredContentType,
        version: String,
        /// Absent: the user uploaded it.
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<RepoIconSourceRecord>,
        #[serde(flatten)]
        extra: Map,
    },
}

/// One stored identity.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct RepoIdentityRecord {
    pub repo_key: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<RepoIdentityIconRecord>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(RepoIdentityRecord: ["repoKey", "updatedAt", "label", "icon"]);

/// A read `repo-identities.json`: the identities, plus everything in the file this build cannot use, kept VERBATIM so every rewrite puts it
/// back unchanged.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RepoIdentitiesFile {
    /// Always 1.
    pub version: i64,
    pub identities: Vec<RepoIdentityRecord>,
    /// The `identities` entries not in `identities`, exactly as found, in file order: each one that fails the record schema, and each whose
    /// repoKey an earlier record already has.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `identities`, exactly as found.
    pub extra: Map,
}

/// Entry-wise tolerant; a bad outer shape (a `version` other than 1 included) is an error.
pub fn parse_repo_identities_config(raw: &Value) -> rt::Result<RepoIdentitiesFile> {
    let outer = REPO_IDENTITIES_OUTER_SCHEMA
        .safe_parse(raw)
        .map_err(|error| Error::new(format!("Not a version-1 repo identities file ({})", first_problem(&error))))?;
    let mut keys = HashSet::new();
    let (identities, rejected) =
        read_records(outer.get("identities"), &REPO_IDENTITY_RECORD_SCHEMA, |identity: &RepoIdentityRecord| keys.insert(identity.repo_key.clone()));
    let extra = raw.as_object().map(|record| without_keys(record, &["version", "identities"])).unwrap_or_default();
    Ok(RepoIdentitiesFile { version: 1, identities, rejected, extra })
}

/// The icon file a raw (possibly rejected) entry names, if it names a well-formed one: the daemon keeps such files when it sweeps orphans, so
/// a record only a newer build reads keeps its image.
pub fn repo_icon_file_of_entry(entry: &Value) -> Option<String> {
    json::get_str(entry, &["icon", "file"]).filter(|file| is_repo_icon_file_name(file)).map(str::to_owned)
}

#[cfg(test)]
#[path = "repo_identities_test.rs"]
mod repo_identities_test;
