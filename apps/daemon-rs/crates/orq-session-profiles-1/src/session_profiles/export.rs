//! Port of apps/daemon/src/session-profiles/export.ts
//!
//! Agent Profiles, a profile's portable `.zip` (spec §5.2 "⋯ → Export") and a new profile made from one (the library's "Import profile from
//! file").
//!
//! # The format (`SESSION_PROFILE_EXPORT_FORMAT`, version 1)
//!
//! ```text
//! orquester-export.json   {format, version, exportedAt, secrets}: the marker an import requires
//! profile.json            the profile's manifest as stored: fields, settings, items with their
//!                         scopes; an MCP server's env / header KEYS only (`envKeys`, `headerKeys`)
//! instructions.md         when the profile has instructions
//! skills/<itemId>/…       each skill's directory
//! commands/<itemId>.md    each command
//! plugins/<itemId>/…      each plugin's cached files
//! ```
//!
//! **Secrets are never exported**: `secrets.json` is not in the zip and the manifest never holds a value. A profile made from an export keeps
//! its MCP servers' keys without values: each is skipped at launch ("The value of KEY is missing") until its values are entered again, and
//! the import's notes name them. Items the daemon cannot read are left out of an export.
//!
//! **Credential-looking values are redacted** ([`redact_export_manifest`]) in fields the profile keeps verbatim, where users put tokens
//! anyway: an MCP server's `url`, `command`, `args` and `advanced` settings, and a hook's `command`. Heuristics (each value becomes
//! `REDACTED`):
//! - a URL's userinfo (`https://user:pw@host` → `https://REDACTED@host`) and the value of every query parameter with a credential name
//!   (`?api_key=…&team=eng` keeps `team`);
//! - a credential-named flag's value: `--token=…`, `--token …` (the next argument / word);
//! - a credential-named variable assignment: `GITHUB_TOKEN=…`;
//! - `Bearer …` / `Basic …` / `Token …`, and a credential-named header `X-Api-Key: …`;
//! - in `advanced`, the string value of every credential-named key.
//!
//! A credential name contains token, secret, password/passwd/pwd, api-key/apikey, access-key, private-key, auth (not "author"), credential or
//! signature, or is `key`/`sig` or ends in `-key`/`_key`/`.key`. The marker lists what was redacted (`redacted`), and an import says so in its
//! notes: those values must be entered again.
//!
//! # Reading one back, strictly
//!
//! The upload is extracted with the importer's zip rules (`agent_profile/import/zip.rs`: no absolute paths, `..`, symlinks or encrypted
//! entries; ≤ 5 000 entries, ≤ 100 MB). Then anything unexpected refuses the WHOLE file (400 `IMPORT_FAILED`): another top-level entry (a
//! `secrets.json` included), a missing or foreign marker, a manifest that is not version 1 or has an item that does not read, an invalid
//! scope or name, two items clashing, a skill without a readable `SKILL.md`, a command file that does not parse, an empty plugin, or a file
//! under `skills/`, `commands/` or `plugins/` that belongs to no item.
use super::store::SessionProfileExportContent;
use orq_config_3::config_pkg::SessionProfileManifestFile;
use rt::date::Date;

pub const EXPORT_MARKER_FILE: &str = "orquester-export.json";

/// `Agent Profile name` → `agent-profile-name.agent-profile.zip`.
pub fn export_file_name(name: &str) -> String {
    todo!()
}

/// What replaces a redacted value.
pub const EXPORT_REDACTED: &str = "REDACTED";

/// [`redact_export_manifest`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct RedactedExportManifest {
    pub manifest: SessionProfileManifestFile,
    /// One line per redacted field (`MCP server "x": its URL`).
    pub redacted: Vec<String>,
}

/// The manifest an export carries: every readable item with its credential-looking values replaced (see the module header). The stored
/// profile is not touched.
pub fn redact_export_manifest(file: &SessionProfileManifestFile) -> RedactedExportManifest {
    todo!()
}

/// The export `.zip` of `content` (see the module header).
pub fn build_profile_export(content: &SessionProfileExportContent, now: Date) -> rt::Result<Vec<u8>> {
    todo!()
}

/// What [`read_profile_export`] answers. The caller must [`dispose`](Self::dispose) it.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadProfileExport {
    /// The extracted tree, laid out as a profile (`layout.rs`).
    pub dir: String,
    pub manifest: SessionProfileManifestFile,
    pub notes: Vec<String>,
    /// The temp directory `dir` is in: what `dispose` removes.
    root: String,
}
impl ReadProfileExport {
    /// Removes the extracted tree (idempotent, never fails).
    pub async fn dispose(&self) {
        todo!()
    }
}

/// Extracts and validates an export `.zip` (see the module header) under `work_dir`. A refusal is an `AgentProfileError` 400 `IMPORT_FAILED`
/// and leaves nothing behind.
pub async fn read_profile_export(zip_path: &str, work_dir: &str) -> rt::Result<ReadProfileExport> {
    todo!()
}
