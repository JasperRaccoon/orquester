//! Port of apps/daemon/src/boxes/sync/codecs.ts
//!
//! Config sync: how a host file becomes its box copy and back ([`SyncCodecId`]).
//!
//! Every codec defines two *views*: `host_view(host)` is what the box copy must be equal to, and `box_view(box, host)` is the box copy seen
//! the same way. The two sides are in sync exactly when the views are byte-equal, and the sync baseline stores the SHA-256 of that view: so
//! a host write that does not touch what syncs (Claude rewriting `.claude.json` state) is not a change, and a pending box change is only
//! stale when the host's view moved.
//!
//! **Secrets.** MCP server env and header values and credential-named keys (`apiKey`, `GITHUB_TOKEN`, `experimental_bearer_token`, …) are
//! blanked to `""` in the box copy (spec §2: no secret on disk in a box; MCP servers run on the host by default, §8.4). Approving a box edit
//! restores every value the box left blank from the host file, so an agent that adds a key next to a secret never wipes the secret. A config
//! that does not parse cannot be checked for secrets and does not sync (its `host_view` is `None`).
//!
//! **Codex project trust** (`codex-toml`). Codex trusts the project it runs in by adding `[projects."<dir>"] trust_level` to its
//! `config.toml`. In a box that trust is the box's own: the box view takes its trust entries from the host (`box_view` gets the host file),
//! so a box that only trusts dirs is in sync, approving a box edit never carries trust to the host (a box must not trust host dirs), and a
//! host trust change still moves the host view and is pushed. A push keeps the box's own entries (`to_box` gets the box copy) so Codex need
//! not add them again.
//!
//! Formatting: JSON(C) and TOML edits go through the `jsonc` crate's `modify` and the Agent config TOML editor (`edit_toml`), so comments and
//! layout survive on both sides.
use super::rules::{ConfigKeyPattern, SyncCodecId};
use orq_agent_profile_adapters_4::agent_profile::adapters::grok::toml_patch::{TomlEdit, TomlValue, edit_toml, parse_toml};
use orq_api_5::api_pkg::{BoxPathMap, box_to_host_path, host_to_box_path};
use rt::Result;
use rt::stream::Bytes;
use serde_json::Value;

/// What a codec knows of the box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecContext {
    /// The box's path mapping (Claude's `.claude.json` keys projects by box path).
    pub paths: BoxPathMap,
}

/// One file format's way into a box and back. An `Err` is what TS throws (an edit that cannot be expressed).
pub trait SyncCodec {
    /// What the box copy must equal; `None` = the host file cannot be synced (unparseable config).
    fn host_view(&self, host: &Bytes, ctx: &CodecContext) -> Result<Option<Bytes>>;
    /// The box copy seen as `host_view` sees the host; `host` = the host file now (`None` = none), for Codex trust.
    fn box_view(&self, r#box: &Bytes, host: Option<&Bytes>, ctx: &CodecContext) -> Result<Bytes>;
    /// The bytes to write into the box, given its current copy (`None` = none). `None` = do not write.
    fn to_box(&self, host: &Bytes, r#box: Option<&Bytes>, ctx: &CodecContext) -> Result<Option<Bytes>>;
    /// The host bytes after approving the box's copy (`None` host = the file is new on the host).
    fn to_host(&self, r#box: &Bytes, host: Option<&Bytes>, ctx: &CodecContext) -> Result<Bytes>;
    /// Whether keys that start processes or redirect credentials (`keys`, from `executable_config_keys`) differ between two views, or what a
    /// blanked secret would be restored next to (its server's command or URL, a provider's base URL…).
    fn executable_keys_changed(&self, host_view: Option<&Bytes>, box_view: Option<&Bytes>, keys: &[ConfigKeyPattern]) -> Result<bool>;
}

/// Sorted keys, 2-space indent, trailing newline: one spelling per value. A TOML date is passed as its ISO string, which is what
/// `JSON.stringify` makes of it.
pub fn canonical_json(value: &Value) -> String {
    todo!()
}

/// The per-project `.claude.json` keys that sync: MCP servers, `.mcp.json` approvals, trust, allowed tools.
pub const CLAUDE_JSON_PROJECT_KEYS: [&str; 5] =
    ["mcpServers", "enabledMcpjsonServers", "disabledMcpjsonServers", "hasTrustDialogAccepted", "allowedTools"];

/// The codec of an id. They hold no state.
pub fn sync_codec(id: SyncCodecId) -> &'static dyn SyncCodec {
    todo!()
}
