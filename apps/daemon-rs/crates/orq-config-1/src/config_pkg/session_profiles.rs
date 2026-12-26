//! Port of packages/config/src/session-profiles.ts
//!
//! Agent Profiles, the persisted shapes of `<appdir>/daemon/session-profiles/profiles/<profileId>/`: `profile.json` (the
//! manifest and its items) and `secrets.json` (0600: MCP env / header VALUES by item id, never in the manifest).
//!
//! Every object keeps the keys this build does not know. A known field whose value may come in a shape this build cannot
//! read (the settings, a plugin's source) is kept RAW and read only where it is used. An item that does not read is kept
//! VERBATIM in its place and reported, never loaded and never dropped. Anything that is not a version-1 manifest is an
//! error: the profile is listed as unreadable and never rewritten. Any change to an existing field's TYPE or MEANING must
//! bump the manifest `version`.
use indexmap::IndexMap;
use rt::json::{self, Map as JsonMap, Value};
use rt::{Error, re};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use std::collections::HashSet;
use zod::{Schema, UNDEFINED, ZodError, z};

type Map = JsonMap<String, Value>;

pub const SESSION_PROFILE_MANIFEST_VERSION: i64 = 1;
pub const SESSION_PROFILE_SECRETS_VERSION: i64 = 1;
pub const SESSION_PROFILE_DELETED_VERSION: i64 = 1;

/// `z.object({ ...itemBase, … }).passthrough()`.
fn item<const N: usize>(kind: &str, fields: [(&str, Schema); N]) -> Schema {
    z::object([
        ("id", SESSION_PROFILE_ID_SCHEMA.clone()),
        ("name", z::string().min(1)),
        ("enabled", z::boolean().default(true)),
        ("agents", SESSION_PROFILE_SCOPE_RECORD_SCHEMA.default("all")),
        ("description", z::string().optional()),
        ("createdAt", z::string().optional()),
        ("updatedAt", z::string().optional()),
        ("kind", z::literal(kind)),
    ])
    .extend(fields)
    .passthrough()
}

zod::schema! {
    /// A profile or item id: safe as one path segment (it names directories).
    pub static SESSION_PROFILE_ID_SCHEMA = z::string()
        .regex(re!(r"^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$"))
        .refine(|value| !value.str().contains(".."), "must not contain ..");

    /// `"all"` or a non-empty list of agent ids. Unknown ids are kept (a newer build's agent) and ignored on use.
    pub static SESSION_PROFILE_SCOPE_RECORD_SCHEMA = z::union([z::literal("all"), z::array(z::string().min(1)).min(1)]);

    /// A skill: `skills/<id>/SKILL.md` (+ files) holds its content.
    pub static SESSION_PROFILE_SKILL_RECORD_SCHEMA = item("skill", []);

    /// A command: `commands/<id>.md` holds its content; `name` may be `folder/name`.
    pub static SESSION_PROFILE_COMMAND_RECORD_SCHEMA = item("command", []);

    /// An MCP server; `name` is the server name. Env and header KEYS only: values are in `secrets.json`.
    pub static SESSION_PROFILE_MCP_RECORD_SCHEMA = item("mcp", [(
        "mcp",
        z::object([
            ("transport", z::enum_(["stdio", "http", "sse"])),
            ("command", z::string().optional()),
            ("args", z::array(z::string()).optional()),
            ("cwd", z::string().optional()),
            ("envKeys", z::array(z::string()).optional()),
            ("url", z::string().optional()),
            ("headerKeys", z::array(z::string()).optional()),
            ("advanced", z::record_of(z::unknown()).optional()),
            ("runInBox", z::boolean().optional()),
        ])
        .passthrough(),
    )]);

    /// A hook in its one agent's own format.
    pub static SESSION_PROFILE_HOOK_RECORD_SCHEMA = item("hook", [(
        "hook",
        z::object([
            ("event", z::string().min(1)),
            ("matcher", z::string().optional()),
            ("command", z::string().min(1)),
            ("timeoutSec", z::number().positive().optional()),
        ])
        .passthrough(),
    )]);

    /// Where a plugin's files were copied from. The record keeps the value raw (`read_session_profile_plugin_source`).
    pub static SESSION_PROFILE_PLUGIN_SOURCE_RECORD_SCHEMA = z::object([
        ("type", z::enum_(["marketplace", "global"])),
        ("marketplace", z::string().optional()),
        ("commit", z::string().optional()),
        ("url", z::string().optional()),
        ("ref", z::string().optional()),
        ("copiedAt", z::string()),
    ])
    .passthrough();

    /// A plugin of one agent; `name` is the plugin's name. Its files live in `plugins/<id>/`, the plugin's ROOT directory as
    /// its agent lays it out.
    pub static SESSION_PROFILE_PLUGIN_RECORD_SCHEMA = item("plugin", [(
        "plugin",
        z::object([
            ("marketplace", z::string().optional()),
            ("version", z::string().optional()),
            ("source", z::unknown().optional()),
        ])
        .passthrough()
        .default(json!({})),
    )]);

    pub static SESSION_PROFILE_ITEM_RECORD_SCHEMA = z::discriminated_union("kind", [
        SESSION_PROFILE_SKILL_RECORD_SCHEMA.clone(),
        SESSION_PROFILE_COMMAND_RECORD_SCHEMA.clone(),
        SESSION_PROFILE_MCP_RECORD_SCHEMA.clone(),
        SESSION_PROFILE_HOOK_RECORD_SCHEMA.clone(),
        SESSION_PROFILE_PLUGIN_RECORD_SCHEMA.clone(),
    ]);

    /// Values are kept RAW: absent, or a value this build cannot read, means the default, applied where they are used.
    pub static SESSION_PROFILE_SETTINGS_RECORD_SCHEMA = z::object([
        ("hideBuiltinSkills", z::unknown().optional()),
        ("claudeWorkflowTool", z::unknown().optional()),
        ("knowledgeCollections", z::unknown().optional()),
        ("knowledgeGraphs", z::unknown().optional()),
        ("claudeBuiltinTools", z::unknown().optional()),
    ])
    .passthrough();

    /// `profile.json`; `items` are read one by one (`parse_session_profile_manifest`).
    pub static SESSION_PROFILE_MANIFEST_SCHEMA = z::object([
        ("version", z::literal(SESSION_PROFILE_MANIFEST_VERSION)),
        ("id", SESSION_PROFILE_ID_SCHEMA.clone()),
        ("name", z::string().min(1)),
        ("icon", z::string().optional()),
        ("description", z::string().default("")),
        ("revision", z::number().int().nonnegative()),
        ("createdAt", z::string()),
        ("updatedAt", z::string()),
        ("settings", SESSION_PROFILE_SETTINGS_RECORD_SCHEMA.default(json!({}))),
        ("managed", z::string().min(1).max(64).optional().catch(UNDEFINED)),
        ("items", z::array(z::unknown()).default(json!([]))),
    ])
    .passthrough();

    /// One MCP item's secret values.
    pub static SESSION_PROFILE_ITEM_SECRETS_SCHEMA = z::object([
        ("env", z::record_of(z::string()).optional()),
        ("headers", z::record_of(z::string()).optional()),
    ])
    .passthrough();

    static SESSION_PROFILE_SECRETS_FILE_SCHEMA = z::object([
        ("version", z::literal(SESSION_PROFILE_SECRETS_VERSION)),
        ("items", z::record_of(z::unknown()).default(json!({}))),
    ])
    .passthrough();

    /// One deleted profile: its name when it was deleted.
    pub static SESSION_PROFILE_DELETED_ENTRY_SCHEMA =
        z::object([("name", z::string().min(1)), ("deletedAt", z::string().optional())]).passthrough();

    static SESSION_PROFILE_DELETED_FILE_SCHEMA = z::object([
        ("version", z::literal(SESSION_PROFILE_DELETED_VERSION)),
        ("profiles", z::record_of(z::unknown()).default(json!({}))),
    ])
    .passthrough();
}

/// `"all"`, or the agent ids an item applies to.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SessionProfileScopeRecord {
    #[default]
    All,
    Agents(Vec<String>),
}
impl Serialize for SessionProfileScopeRecord {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::All => s.serialize_str("all"),
            Self::Agents(ids) => ids.serialize(s),
        }
    }
}
impl<'de> Deserialize<'de> for SessionProfileScopeRecord {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Agents(Vec<String>),
        }
        match Raw::deserialize(d)? {
            Raw::Text(text) if text == "all" => Ok(Self::All),
            Raw::Text(text) => Err(serde::de::Error::unknown_variant(&text, &["all"])),
            Raw::Agents(ids) => Ok(Self::Agents(ids)),
        }
    }
}

rt::string_enum! {
    /// How an MCP server is reached.
    pub enum SessionProfileMcpTransport {
        Stdio = "stdio",
        Http = "http",
        Sse = "sse",
    }
}

/// The `mcp` part of an MCP item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfileMcpRecord {
    pub transport: SessionProfileMcpTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_keys: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_keys: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advanced: Option<Map>,
    /// Run this server INSIDE a box chat's box instead of on the host behind `orq-agent mcp-bridge`; its secrets then reach
    /// the box, in process env only. Absent or false: the host runs it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_in_box: Option<bool>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(SessionProfileMcpRecord: ["transport", "command", "args", "cwd", "envKeys", "url", "headerKeys", "advanced", "runInBox"]);

/// The `hook` part of a hook item.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfileHookRecord {
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_sec: Option<f64>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(SessionProfileHookRecord: ["event", "matcher", "command", "timeoutSec"]);

/// The `plugin` part of a plugin item.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfilePluginRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Raw: read it with `read_session_profile_plugin_source`; a value that does not read is kept as it is.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(SessionProfilePluginRecord: ["marketplace", "version", "source"]);

rt::string_enum! {
    /// Where a plugin came from.
    pub enum SessionProfilePluginSourceType {
        Marketplace = "marketplace",
        Global = "global",
    }
}

/// `z.infer<typeof sessionProfilePluginSourceRecordSchema>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionProfilePluginSourceRecord {
    pub r#type: SessionProfilePluginSourceType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    pub copied_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A plugin record's `source`, or `None` when it is absent or does not read (a newer build's shape).
pub fn read_session_profile_plugin_source(value: Option<&Value>) -> Option<SessionProfilePluginSourceRecord> {
    SESSION_PROFILE_PLUGIN_SOURCE_RECORD_SCHEMA.safe_parse_as(value).ok()
}

rt::string_enum! {
    /// An item's `kind`.
    pub enum SessionProfileItemRecordKind {
        Skill = "skill",
        Command = "command",
        Mcp = "mcp",
        Hook = "hook",
        Plugin = "plugin",
    }
}

/// An item's `kind` and the field that kind adds: `match &record.body { SessionProfileItemRecordBody::Mcp { mcp } => … }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SessionProfileItemRecordBody {
    Skill,
    Command,
    Mcp { mcp: SessionProfileMcpRecord },
    Hook { hook: SessionProfileHookRecord },
    Plugin { plugin: SessionProfilePluginRecord },
}

/// `z.infer<typeof sessionProfileItemRecordSchema>`: one item of a profile.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfileItemRecord {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub agents: SessionProfileScopeRecord,
    /// Cached from a skill's / command's frontmatter at write; a plugin's description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub body: SessionProfileItemRecordBody,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(SessionProfileItemRecord: ["id", "enabled", "agents", "createdAt", "updatedAt", "kind", "name", "description", "mcp", "hook", "plugin"]);
impl SessionProfileItemRecord {
    /// What a derived `Deserialize` with `remote` would make.
    fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        RawItemRecord::deserialize(from).map(Self::from)
    }
    /// `record.kind`.
    pub fn kind(&self) -> SessionProfileItemRecordKind {
        match self.body {
            SessionProfileItemRecordBody::Skill => SessionProfileItemRecordKind::Skill,
            SessionProfileItemRecordBody::Command => SessionProfileItemRecordKind::Command,
            SessionProfileItemRecordBody::Mcp { .. } => SessionProfileItemRecordKind::Mcp,
            SessionProfileItemRecordBody::Hook { .. } => SessionProfileItemRecordKind::Hook,
            SessionProfileItemRecordBody::Plugin { .. } => SessionProfileItemRecordKind::Plugin,
        }
    }
    /// `record.mcp`, on an MCP item.
    pub fn mcp(&self) -> Option<&SessionProfileMcpRecord> {
        if let SessionProfileItemRecordBody::Mcp { mcp } = &self.body { Some(mcp) } else { None }
    }
    /// `record.hook`, on a hook item.
    pub fn hook(&self) -> Option<&SessionProfileHookRecord> {
        if let SessionProfileItemRecordBody::Hook { hook } = &self.body { Some(hook) } else { None }
    }
    /// `record.plugin`, on a plugin item.
    pub fn plugin(&self) -> Option<&SessionProfilePluginRecord> {
        if let SessionProfileItemRecordBody::Plugin { plugin } = &self.body { Some(plugin) } else { None }
    }
}

/// What serde reads: a flattened tagged enum leaves its keys in `extra` too, so `From` takes them out.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawItemRecord {
    id: String,
    name: String,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default)]
    agents: SessionProfileScopeRecord,
    description: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    #[serde(flatten)]
    body: SessionProfileItemRecordBody,
    #[serde(flatten)]
    extra: Map,
}
fn enabled() -> bool {
    true
}
impl From<RawItemRecord> for SessionProfileItemRecord {
    fn from(raw: RawItemRecord) -> Self {
        let RawItemRecord { id, name, enabled, agents, description, created_at, updated_at, body, extra } = raw;
        let mut record = Self { id, name, enabled, agents, description, created_at, updated_at, body, extra, key_order: Default::default() };
        rt::json::delete(&mut record.extra, "kind");
        let kind = record.kind();
        if !matches!(kind, SessionProfileItemRecordKind::Skill | SessionProfileItemRecordKind::Command) {
            rt::json::delete(&mut record.extra, kind.as_str());
        }
        record
    }
}

/// `z.infer<typeof sessionProfileSettingsRecordSchema>`: every value raw, absent = the default.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfileSettingsRecord {
    /// Normally an object of agent → boolean.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub hide_builtin_skills: Option<Value>,
    /// Normally a boolean.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub claude_workflow_tool: Option<Value>,
    /// Normally an array of collection ids; absent means none ticked, and ids of deleted collections are kept.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub knowledge_collections: Option<Value>,
    /// Normally an array of the graph ids its chats see whole; absent means none.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub knowledge_graphs: Option<Value>,
    /// Daemon-internal, set only on managed profiles, never on the wire: `false` launches Claude with no built-in tools.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub claude_builtin_tools: Option<Value>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(SessionProfileSettingsRecord: [
    "hideBuiltinSkills", "claudeWorkflowTool", "knowledgeCollections", "knowledgeGraphs", "claudeBuiltinTools",
]);

/// The manifest's fields (unknown ones included, kept for the rewrite) without its items.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfileManifestRecord {
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub description: String,
    /// Bumped by every mutation of the profile; the wire's `revision` is its decimal string.
    #[serde(with = "rt::serde_ext::int")]
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
    pub settings: SessionProfileSettingsRecord,
    /// Set on a profile Orquester itself owns (e.g. `"knowledge-indexer"`): kept out of every user-facing list, refuses user
    /// edits and never takes part in the name-uniqueness check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(SessionProfileManifestRecord: [
    "version", "id", "name", "icon", "description", "revision", "createdAt", "updatedAt", "settings", "managed",
]);

/// One `items` entry as read.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionProfileItemEntry {
    /// `{ ok: true, record }`.
    Ok { record: SessionProfileItemRecord },
    /// `{ ok: false, raw, error, id? }`: the raw value, kept verbatim, with why it did not read.
    Unreadable { raw: Value, error: String, id: Option<String> },
}
impl SessionProfileItemEntry {
    /// `entry.ok`.
    pub fn ok(&self) -> bool {
        matches!(self, Self::Ok { .. })
    }
    /// `entry.record`, of an entry that read.
    pub fn record(&self) -> Option<&SessionProfileItemRecord> {
        if let Self::Ok { record } = self { Some(record) } else { None }
    }
}

/// A read `profile.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionProfileManifestFile {
    pub manifest: SessionProfileManifestRecord,
    /// Every `items` entry, in file order.
    pub items: Vec<SessionProfileItemEntry>,
}

fn issue_text(error: &ZodError) -> String {
    let issues = error.issues.iter().take(3).map(|issue| {
        if issue.path.is_empty() { issue.message.clone() } else { format!("{}: {}", issue.path_join("."), issue.message) }
    });
    issues.collect::<Vec<_>>().join("; ")
}

fn raw_id(value: &Value) -> Option<String> {
    let id = value.get("id")?;
    SESSION_PROFILE_ID_SCHEMA.safe_parse_as(id).ok()
}

/// `JSON.stringify(value, null, 2)` and a newline.
fn file_text(value: &Map) -> String {
    format!("{}\n", json::stringify_pretty(value, 2))
}

/// Reads a `profile.json` value: an error (with the reason) when it is not a version-1 manifest; otherwise every item is
/// read on its own.
pub fn parse_session_profile_manifest(value: &Value) -> rt::Result<SessionProfileManifestFile> {
    let mut parsed = SESSION_PROFILE_MANIFEST_SCHEMA.safe_parse(value).map_err(|error| {
        let why = issue_text(&error);
        Error::new(format!("Not a version-{SESSION_PROFILE_MANIFEST_VERSION} profile manifest ({why})."))
    })?;
    let raw_items = parsed.as_object_mut().and_then(|parsed| json::delete(parsed, "items"));
    let manifest = json::from_value(parsed)?;
    let mut seen = HashSet::new();
    let raw_items = raw_items.and_then(|items| if let Value::Array(items) = items { Some(items) } else { None });
    let items = raw_items.unwrap_or_default().into_iter().map(|raw| {
        match SESSION_PROFILE_ITEM_RECORD_SCHEMA.safe_parse_as::<SessionProfileItemRecord>(&raw) {
            Err(error) => SessionProfileItemEntry::Unreadable { error: issue_text(&error), id: raw_id(&raw), raw },
            Ok(record) if seen.contains(&record.id) => {
                let error = format!("An earlier item already has the id \"{}\".", record.id);
                SessionProfileItemEntry::Unreadable { raw, error, id: Some(record.id) }
            }
            Ok(record) => {
                seen.insert(record.id.clone());
                SessionProfileItemEntry::Ok { record }
            }
        }
    });
    Ok(SessionProfileManifestFile { manifest, items: items.collect() })
}

/// The manifest's file text: records as they are now, unreadable entries exactly as they were read.
pub fn serialize_session_profile_manifest(file: &SessionProfileManifestFile) -> String {
    let items = file.items.iter().map(|entry| match entry {
        SessionProfileItemEntry::Ok { record } => json::to_value(record),
        SessionProfileItemEntry::Unreadable { raw, .. } => raw.clone(),
    });
    let mut out = Map::new();
    json::spread(&mut out, &json::to_value(&file.manifest));
    out.insert("items".into(), Value::Array(items.collect()));
    file_text(&out)
}

// secrets.json

/// One MCP item's secret values, by env variable and header name.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfileItemSecrets {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<IndexMap<String, String>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(SessionProfileItemSecrets: ["env", "headers"]);

/// A read `secrets.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionProfileSecretsFile {
    /// Every top-level key but `items`, as read (`version` included).
    pub extra: Map,
    /// Readable entries by item id.
    pub items: IndexMap<String, SessionProfileItemSecrets>,
    /// Entries that do not read, kept verbatim by item id.
    pub unreadable: Map,
}

/// Reads a `secrets.json` value: an error when it is not a version-1 file. Error messages never quote a value.
pub fn parse_session_profile_secrets(value: &Value) -> rt::Result<SessionProfileSecretsFile> {
    let Ok(Value::Object(mut extra)) = SESSION_PROFILE_SECRETS_FILE_SCHEMA.safe_parse(value) else {
        return Err(Error::new(format!("Not a version-{SESSION_PROFILE_SECRETS_VERSION} profile secrets file.")));
    };
    let entries = json::delete(&mut extra, "items").and_then(|v| if let Value::Object(v) = v { Some(v) } else { None });
    let mut file = SessionProfileSecretsFile { extra, items: IndexMap::new(), unreadable: Map::new() };
    for (id, raw) in entries.unwrap_or_default() {
        match SESSION_PROFILE_ITEM_SECRETS_SCHEMA.safe_parse_as(&raw) {
            Ok(entry) => {
                file.items.insert(id, entry);
            }
            Err(_) => {
                file.unreadable.insert(id, raw);
            }
        }
    }
    Ok(file)
}

/// A version-1 file without entries.
pub fn empty_session_profile_secrets() -> SessionProfileSecretsFile {
    let extra = Map::from_iter([("version".to_string(), SESSION_PROFILE_SECRETS_VERSION.into())]);
    SessionProfileSecretsFile { extra, items: IndexMap::new(), unreadable: Map::new() }
}

/// The file's text.
pub fn serialize_session_profile_secrets(file: &SessionProfileSecretsFile) -> String {
    let mut out = file.extra.clone();
    out.insert("version".into(), SESSION_PROFILE_SECRETS_VERSION.into());
    let mut entries = file.unreadable.clone();
    entries.extend(file.items.iter().map(|(id, entry)| (id.clone(), json::to_value(entry))));
    out.insert("items".into(), Value::Object(entries));
    file_text(&out)
}

// deleted.json: the names of deleted profiles (a chat's fallback notice names its profile)

/// One deleted profile: its name when it was deleted.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SessionProfileDeletedEntry {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(SessionProfileDeletedEntry: ["name", "deletedAt"]);

/// A read `deleted.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionProfileDeletedFile {
    /// Every top-level key but `profiles`, as read (`version` included).
    pub extra: Map,
    /// Readable entries by profile id.
    pub profiles: IndexMap<String, SessionProfileDeletedEntry>,
    /// Entries that do not read, kept verbatim by profile id.
    pub unreadable: Map,
}

/// Reads a `deleted.json` value: an error when it is not a version-1 file.
pub fn parse_session_profile_deleted(value: &Value) -> rt::Result<SessionProfileDeletedFile> {
    let Ok(Value::Object(mut extra)) = SESSION_PROFILE_DELETED_FILE_SCHEMA.safe_parse(value) else {
        return Err(Error::new(format!("Not a version-{SESSION_PROFILE_DELETED_VERSION} deleted-profiles file.")));
    };
    let entries = json::delete(&mut extra, "profiles").and_then(|v| if let Value::Object(v) = v { Some(v) } else { None });
    let mut file = SessionProfileDeletedFile { extra, profiles: IndexMap::new(), unreadable: Map::new() };
    for (id, raw) in entries.unwrap_or_default() {
        match SESSION_PROFILE_DELETED_ENTRY_SCHEMA.safe_parse_as(&raw) {
            Ok(entry) => {
                file.profiles.insert(id, entry);
            }
            Err(_) => {
                file.unreadable.insert(id, raw);
            }
        }
    }
    Ok(file)
}

/// A version-1 file without entries.
pub fn empty_session_profile_deleted() -> SessionProfileDeletedFile {
    let extra = Map::from_iter([("version".to_string(), SESSION_PROFILE_DELETED_VERSION.into())]);
    SessionProfileDeletedFile { extra, profiles: IndexMap::new(), unreadable: Map::new() }
}

/// The file's text.
pub fn serialize_session_profile_deleted(file: &SessionProfileDeletedFile) -> String {
    let mut out = file.extra.clone();
    out.insert("version".into(), SESSION_PROFILE_DELETED_VERSION.into());
    let mut entries = file.unreadable.clone();
    entries.extend(file.profiles.iter().map(|(id, entry)| (id.clone(), json::to_value(entry))));
    out.insert("profiles".into(), Value::Object(entries));
    file_text(&out)
}
