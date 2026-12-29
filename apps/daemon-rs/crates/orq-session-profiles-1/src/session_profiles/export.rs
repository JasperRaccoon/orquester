//! Port of apps/daemon/src/session-profiles/export.ts
//!
//! Agent Profiles, a profile's portable `.zip` and a new profile made from one (the library's "Import profile from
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
//! - a credential-named variable assignment, also in quotes or in a flag's value: `GITHUB_TOKEN=…`, `-e "GITHUB_TOKEN=…"`,
//!   `--env=GITHUB_TOKEN=…`;
//! - `Bearer …` / `Basic …` / `Token …`, and a credential-named header `X-Api-Key: …`;
//! - in `advanced`, the string value of every credential-named key.
//!
//! In one argument, or one quoted word of a command line, such a value runs to the end, spaces included; in a script (after `-c`) it is one
//! shell word.
//!
//! A credential name contains token, secret, password/passwd/pwd, api-key/apikey, access-key, private-key, auth (not "author"), credential or
//! signature, or is `key`/`sig` or ends in `-key`/`_key`/`.key`. The marker lists what was redacted (`redacted`), and an import says so in its
//! notes: those values must be entered again.
//!
//! # Reading one back, strictly
//!
//! The upload is extracted with the importer's zip rules (`agent_profile/import/zip.rs`: no absolute paths, `..`, symlinks or encrypted
//! entries), with room for the largest profile an export holds. Then anything unexpected refuses the WHOLE file (400 `IMPORT_FAILED`):
//! another top-level entry (a `secrets.json` included), a missing or foreign marker, a manifest that is not version 1 or has an item that
//! does not read, an invalid scope or name, two items clashing, a skill without a readable `SKILL.md`, a command file that does not parse, an
//! empty plugin, or a file under `skills/`, `commands/` or `plugins/` that belongs to no item.
use super::store::{EXPORT_MAX_BYTES, SessionProfileExportContent, scopes_overlap};
use orq_agent_profile_import_1::agent_profile::import::zip::{ZipLimits, extract_zip};
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{FrontmatterYamlOptions, parse_markdown_document};
use orq_api_5::api_pkg::{
    PROFILE_HOOK_EVENTS, SESSION_PROFILE_DESCRIPTION_MAX, SESSION_PROFILE_EXPORT_FORMAT, SESSION_PROFILE_EXPORT_VERSION, SESSION_PROFILE_ICON_MAX,
    SESSION_PROFILE_NAME_MAX, SessionProfileAgentScope, SessionProfileItemKind, is_valid_command_name, is_valid_mcp_server_name, is_valid_skill_name,
    session_profile_scope_problem,
};
use orq_config_3::config_pkg::{
    SessionProfileItemEntry, SessionProfileItemRecord, SessionProfileItemRecordBody, SessionProfileItemRecordKind, SessionProfileManifestFile,
    parse_session_profile_manifest, serialize_session_profile_manifest,
};
use orq_root_3::session_profiles::files::{ZipEntry, build_zip};
use orq_root_3::session_profiles::layout::{PROFILE_INSTRUCTIONS_FILE, PROFILE_MANIFEST_FILE, PROFILE_SKILL_FILE, profile_layout};
use orq_root_3::session_profiles::resolve::{item_kind, wire_scope};
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::uri::decode_uri_component;
use rt::{Error, re, str16};
use serde::Serialize;

pub const EXPORT_MARKER_FILE: &str = "orquester-export.json";

const MAX_TEXT_BYTES: i64 = 4 * 1024 * 1024;
/// What an export may hold, so it can always be imported: the entries a zip's directory counts, and the profile's files with the marker and
/// the manifest.
const ZIP_LIMITS: ZipLimits = ZipLimits { max_entries: 65_535, max_bytes: EXPORT_MAX_BYTES + 2 * MAX_TEXT_BYTES };
const TOP_LEVEL: [&str; 6] = [EXPORT_MARKER_FILE, PROFILE_MANIFEST_FILE, PROFILE_INSTRUCTIONS_FILE, "skills", "commands", "plugins"];

fn refuse(message: impl std::fmt::Display) -> Error {
    profile_errors::import_failed(format!("The profile file was refused: {message}")).into()
}

/// `Agent Profile name` → `agent-profile-name.agent-profile.zip`.
pub fn export_file_name(name: &str) -> String {
    let slug = re!(r"[\u0300-\u036f]", "g").replace(&str16::nfkd(name), "").to_lowercase();
    let slug = re!(r"[^a-z0-9]+", "g").replace(&slug, "-");
    let slug = re!(r"^-+|-+$", "g").replace(&slug, "");
    let slug = str16::slice(&slug, 0, 60);
    format!("{}.agent-profile.zip", if slug.is_empty() { "profile" } else { &slug })
}

// Redaction of credential-looking values (see the module header)

/// What replaces a redacted value.
pub const EXPORT_REDACTED: &str = "REDACTED";

fn credential_name(name: &str) -> bool {
    re!(
        r"token|secret|passw(?:or)?d|pwd|api[-_]?key|access[-_]?key|private[-_]?key|auth(?!or(?:s|ed)?$)|credential|signature|^key$|^sig$|[-_.]key$",
        "i"
    )
    .test(&re!(r"^-+").replace(name, ""))
}

/// `pattern` followed by a quoted or bare shell word.
macro_rules! and_word {
    ($pattern:literal) => {
        concat!($pattern, r#"(?:"[^"]*"|'[^']*'|[^\s"']+)"#)
    };
}

fn redact_url(url: &str) -> String {
    let url = re!(r"^([a-z][a-z0-9+.-]*:\/\/)[^/?#@\s]+@", "i").replace_with(url, |m| format!("{}{EXPORT_REDACTED}@", m.str(1)));
    re!(r"([?&;])([^=&#;\s]+)=([^&#;\s]*)", "g").replace_with(&url, |m| {
        let (sep, name) = (m.str(1), m.str(2));
        let credential = credential_name(&decode_uri_component(name).unwrap_or_else(|_| name.to_owned()));
        if credential { format!("{sep}{name}={EXPORT_REDACTED}") } else { m.text().to_owned() }
    })
}

/// A whole word (one argument, one quoted shell word): the value of a credential name runs to its end.
fn redact_word(word: &str) -> String {
    // The name the word gives a value to, up to that value: `--flag=`, `NAME=`, `Header: ` (with its `Bearer `).
    let named = re!(r"^(-{0,2}[\w.-]+)(?:=(?=[\s\S])|:(?![ \t]*\/)[ \t]*(?:(?:Bearer|Basic|Token)[ \t]+)?(?=\S))");
    let Some(m) = named.exec(word) else { return word.to_owned() };
    if credential_name(m.str(1)) {
        return format!("{}{EXPORT_REDACTED}", m.text());
    }
    if m.str(1).starts_with('-') { format!("{}{}", m.text(), redact_word(m.after())) } else { word.to_owned() }
}

/// The text rules of the module header, over one argument or one shell command line.
fn redact_text(text: &str) -> String {
    let text = re!(r#"((?:^|\s)-\w*c\s+)?(["'])((?:(?!\2)[\s\S])*)\2"#, "g").replace_with(text, |m| {
        let (quote, body) = (m.str(2), m.str(3));
        match m.get(1) {
            None => format!("{quote}{}{quote}", redact_word(body)),
            Some(script) => format!("{script}{quote}{}{quote}", redact_text(body)),
        }
    });
    let text = re!(r#"\b[a-z][a-z0-9+.-]*:\/\/[^\s"'<>]+"#, "gi").replace_with(&text, |m| redact_url(m.text()));
    let text = re!(r#"\b(Bearer|Basic|Token)[ \t]+(?!REDACTED\b)[^\s"']+"#, "g")
        .replace_with(&text, |m| format!("{} {EXPORT_REDACTED}", m.str(1)));
    let text = re!(r#"(^|[\s"'])([\w-]+):[ \t]*(?!(?:Bearer|Basic|Token|REDACTED)\b)(?!\/)([^\s"']+)"#, "g").replace_with(&text, |m| {
        if credential_name(m.str(2)) { format!("{}{}: {EXPORT_REDACTED}", m.str(1), m.str(2)) } else { m.text().to_owned() }
    });
    let text = re!(and_word!(r"(^|\s)(--?[\w.-]+)="), "g").replace_with(&text, |m| {
        if credential_name(m.str(2)) { format!("{}{}={EXPORT_REDACTED}", m.str(1), m.str(2)) } else { m.text().to_owned() }
    });
    let text = re!(and_word!(r"(^|\s)(--?[\w.-]+)([ \t]+)(?!-)"), "g").replace_with(&text, |m| {
        if credential_name(m.str(2)) { format!("{}{}{}{EXPORT_REDACTED}", m.str(1), m.str(2), m.str(3)) } else { m.text().to_owned() }
    });
    re!(and_word!(r#"(^|[\s"'=])([A-Za-z_][A-Za-z0-9_]*)="#), "g").replace_with(&text, |m| {
        if credential_name(m.str(2)) { format!("{}{}={EXPORT_REDACTED}", m.str(1), m.str(2)) } else { m.text().to_owned() }
    })
}

/// An argument list: each argument's text rules, and the argument after a credential-named flag.
fn redact_args(args: &[String]) -> Vec<String> {
    let redacted = args.iter().enumerate().map(|(index, arg)| {
        let previous = index.checked_sub(1).and_then(|index| args.get(index));
        let flagged = previous.is_some_and(|previous| re!(r"^--?[\w.-]+$").test(previous) && credential_name(previous));
        if flagged && !arg.starts_with('-') {
            return EXPORT_REDACTED.to_owned();
        }
        let script = previous.is_some_and(|previous| re!(r"^-\w*c$").test(previous));
        if script { redact_text(arg) } else { redact_text(&redact_word(arg)) }
    });
    redacted.collect()
}

/// `advanced` settings: credential-named keys' strings, and the text rules on every string.
fn redact_value(value: &Value, key: Option<&str>) -> Value {
    match value {
        Value::String(_) if key.is_some_and(credential_name) => EXPORT_REDACTED.into(),
        Value::String(text) => redact_text(&redact_word(text)).into(),
        Value::Array(entries) => entries.iter().map(|entry| redact_value(entry, None)).collect(),
        Value::Object(entries) => Value::Object(redact_object(entries)),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}
fn redact_object(entries: &Map<String, Value>) -> Map<String, Value> {
    entries.iter().map(|(name, entry)| (name.clone(), redact_value(entry, Some(name)))).collect()
}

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
    let mut redacted = Vec::new();
    let items = file.items.iter().map(|entry| {
        let mut entry = entry.clone();
        let SessionProfileItemEntry::Ok { record } = &mut entry else { return entry };
        match &mut record.body {
            SessionProfileItemRecordBody::Mcp { mcp } => {
                let mut fields = Vec::new();
                if let Some(url) = &mut mcp.url {
                    let next = redact_text(url);
                    if next != *url {
                        fields.push("its URL");
                    }
                    *url = next;
                }
                if let Some(command) = &mut mcp.command {
                    let next = redact_text(command);
                    if next != *command {
                        fields.push("its command");
                    }
                    *command = next;
                }
                if let Some(args) = &mut mcp.args {
                    let next = redact_args(args);
                    if next != *args {
                        fields.push("its arguments");
                    }
                    *args = next;
                }
                if let Some(advanced) = &mut mcp.advanced {
                    let next = redact_object(advanced);
                    if next != *advanced {
                        fields.push("its advanced settings");
                    }
                    *advanced = next;
                }
                redacted.extend(fields.iter().map(|label| format!("MCP server \"{}\": {label}", record.name)));
            }
            SessionProfileItemRecordBody::Hook { hook } => {
                let command = redact_text(&hook.command);
                if command != hook.command {
                    redacted.push(format!("hook \"{}\": its command", record.name));
                    hook.command = command;
                }
            }
            _ => {}
        }
        entry
    });
    let items = items.collect();
    RedactedExportManifest { manifest: SessionProfileManifestFile { manifest: file.manifest.clone(), items }, redacted }
}

/// `orquester-export.json`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportMarker {
    format: &'static str,
    version: i64,
    exported_at: String,
    secrets: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    redacted: Vec<String>,
}

/// The export `.zip` of `content` (see the module header).
pub fn build_profile_export(content: &SessionProfileExportContent, now: Date) -> rt::Result<Vec<u8>> {
    let RedactedExportManifest { manifest, redacted } = redact_export_manifest(&content.manifest);
    let marker = ExportMarker {
        format: SESSION_PROFILE_EXPORT_FORMAT,
        version: SESSION_PROFILE_EXPORT_VERSION,
        exported_at: now.to_iso_string()?,
        secrets: "MCP env and header values are not exported: enter them again after importing.",
        redacted,
    };
    let marker = format!("{}\n", json::stringify_pretty(&marker, 2));
    let mut entries = vec![
        ZipEntry { path: EXPORT_MARKER_FILE.to_owned(), data: marker.into_bytes(), mode: 0o644 },
        ZipEntry { path: PROFILE_MANIFEST_FILE.to_owned(), data: serialize_session_profile_manifest(&manifest).into_bytes(), mode: 0o644 },
    ];
    entries.extend_from_slice(&content.files);
    if entries.len() as i64 > ZIP_LIMITS.max_entries {
        return Err(profile_errors::import_failed("The profile holds too many files to export.").into());
    }
    build_zip(&entries, Some(now))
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
        let _ = fs::rm(&self.root, RmOptions::RECURSIVE_FORCE).await;
    }
}

/// Extracts and validates an export `.zip` (see the module header) under `work_dir`. A refusal is an `AgentProfileError` 400 `IMPORT_FAILED`
/// and leaves nothing behind.
pub async fn read_profile_export(zip_path: &str, work_dir: &str) -> rt::Result<ReadProfileExport> {
    fs::mkdir(work_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    let root = fs::mkdtemp(&join(&[work_dir, "profile-import-"])).await?;
    let read = read_export_in(zip_path, &root).await;
    if read.is_err() {
        let _ = fs::rm(&root, RmOptions::RECURSIVE_FORCE).await;
    }
    read
}

async fn read_export_in(zip_path: &str, root: &str) -> rt::Result<ReadProfileExport> {
    let dir = join(&[root, "tree"]);
    fs::mkdir(&dir, MkdirOptions::new().mode(0o700)).await?;
    extract_zip(zip_path, &dir, ZIP_LIMITS).await?;
    let RedactedExportManifest { manifest, redacted } = validate_export(&dir).await?;
    let mut notes = Vec::new();
    if !redacted.is_empty() {
        notes.push(format!(
            "Credential-looking values were replaced with {EXPORT_REDACTED} in this export: {}. Enter the real values again.",
            redacted.join("; ")
        ));
    }
    let has_keys = |keys: &Option<Vec<String>>| keys.as_ref().is_some_and(|keys| !keys.is_empty());
    let need_secrets: Vec<String> = manifest
        .items
        .iter()
        .filter_map(SessionProfileItemEntry::record)
        .filter(|record| record.mcp().is_some_and(|mcp| has_keys(&mcp.env_keys) || has_keys(&mcp.header_keys)))
        .map(|record| format!("\"{}\"", record.name))
        .collect();
    if !need_secrets.is_empty() {
        notes.push(format!(
            "Secret values are never exported: enter them again for {} (until then {} skipped).",
            need_secrets.join(", "),
            if need_secrets.len() == 1 { "it is" } else { "they are" }
        ));
    }
    Ok(ReadProfileExport { dir, manifest, notes, root: root.to_owned() })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    File,
    Dir,
}

async fn kind_at(path: &str) -> rt::Result<Option<EntryKind>> {
    let Ok(st) = fs::lstat(path).await else { return Ok(None) };
    if st.is_directory() {
        return Ok(Some(EntryKind::Dir));
    }
    if st.is_file() {
        return Ok(Some(EntryKind::File));
    }
    Err(refuse("it holds something that is not a file or folder."))
}

async fn read_text(path: &str, shown: &str) -> rt::Result<String> {
    if kind_at(path).await? != Some(EntryKind::File) {
        return Err(refuse(format!("{shown} is missing.")));
    }
    if fs::lstat(path).await?.size > MAX_TEXT_BYTES {
        return Err(refuse(format!("{shown} is too large.")));
    }
    fs::read_file_to_string(path).await
}

async fn read_json(path: &str, shown: &str) -> rt::Result<Value> {
    json::parse(&read_text(path, shown).await?)
}

/// The validated manifest, and what the marker says was redacted.
async fn validate_export(dir: &str) -> rt::Result<RedactedExportManifest> {
    for name in fs::readdir(dir).await? {
        if !TOP_LEVEL.contains(&name.as_str()) {
            return Err(refuse(format!("\"{}\" is not part of an Agent Profile export.", str16::slice(&name, 0, 80))));
        }
    }
    let marker = match read_json(&join(&[dir, EXPORT_MARKER_FILE]), EXPORT_MARKER_FILE).await {
        Err(error) if error.name() == "SyntaxError" => return Err(refuse(format!("{EXPORT_MARKER_FILE} is not JSON."))),
        read => read?,
    };
    if marker.get("format").and_then(Value::as_str) != Some(SESSION_PROFILE_EXPORT_FORMAT) {
        return Err(refuse("it is not an Agent Profile export."));
    }
    let version = marker.get("version");
    if version.and_then(json::int) != Some(SESSION_PROFILE_EXPORT_VERSION) {
        let version = version.map_or_else(|| "undefined".to_owned(), json::string);
        return Err(refuse(format!(
            "it is a version {} export; this build reads version {SESSION_PROFILE_EXPORT_VERSION}.",
            str16::slice(&version, 0, 20)
        )));
    }
    let lines = marker.get("redacted").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let redacted = lines.iter().filter_map(Value::as_str).take(200).map(|line| str16::slice(line, 0, 200).into_owned()).collect();

    let manifest = match read_json(&join(&[dir, PROFILE_MANIFEST_FILE]), PROFILE_MANIFEST_FILE).await {
        Ok(value) => parse_session_profile_manifest(&value),
        Err(error) => Err(error),
    };
    let manifest = match manifest {
        Ok(manifest) => manifest,
        Err(error) if error.name() != "SyntaxError" && error.code().is_some() => return Err(error),
        Err(error) => return Err(refuse(format!("{PROFILE_MANIFEST_FILE} does not read ({}).", str16::slice(error.message(), 0, 200)))),
    };
    let fields = &manifest.manifest;
    if str16::trim(&fields.name).is_empty() || str16::len(&fields.name) > SESSION_PROFILE_NAME_MAX {
        return Err(refuse("its profile name is empty or too long."));
    }
    if str16::len(&fields.description) > SESSION_PROFILE_DESCRIPTION_MAX {
        return Err(refuse("its description is too long."));
    }
    if fields.icon.as_deref().is_some_and(|icon| str16::len(icon) > SESSION_PROFILE_ICON_MAX) {
        return Err(refuse("its icon is too long."));
    }
    let layout = profile_layout(dir);
    let mut records: Vec<&SessionProfileItemRecord> = Vec::new();
    for (index, entry) in manifest.items.iter().enumerate() {
        match entry {
            SessionProfileItemEntry::Ok { record } => records.push(record),
            SessionProfileItemEntry::Unreadable { error, .. } => {
                return Err(refuse(format!("item {} does not read ({}).", index + 1, str16::slice(error, 0, 200))));
            }
        }
    }
    for (index, record) in records.iter().enumerate() {
        let (kind, name) = (record.kind(), &record.name);
        let scope = wire_scope(&record.agents);
        let problem = session_profile_scope_problem(item_kind(kind), &json::to_value(&scope));
        if scope.is_none() || problem.is_some() {
            let why = problem.map_or_else(|| ".".to_owned(), |problem| format!(": {problem}"));
            return Err(refuse(format!("the {kind} \"{name}\" has an invalid agent scope{why}")));
        }
        let clash = kind != SessionProfileItemRecordKind::Hook
            && records.iter().enumerate().any(|(other_index, other)| {
                other_index != index && other.kind() == kind && other.name == *name && scopes_overlap(&other.agents, &record.agents)
            });
        if clash {
            return Err(refuse(format!("two {kind} items are named \"{name}\".")));
        }
        match &record.body {
            SessionProfileItemRecordBody::Skill => {
                if !is_valid_skill_name(name) {
                    return Err(refuse(format!("\"{name}\" is not a valid skill name.")));
                }
                let text = read_text(&layout.skill_file(&record.id), &format!("skills/{}/{PROFILE_SKILL_FILE}", record.id)).await?;
                check_document(&text, &format!("the skill \"{name}\""))?;
            }
            SessionProfileItemRecordBody::Command => {
                if !is_valid_command_name(name) {
                    return Err(refuse(format!("\"{name}\" is not a valid command name.")));
                }
                let text = read_text(&layout.command_file(&record.id), &format!("commands/{}.md", record.id)).await?;
                check_document(&text, &format!("the command \"{name}\""))?;
            }
            SessionProfileItemRecordBody::Mcp { .. } => {
                if !is_valid_mcp_server_name(name) {
                    return Err(refuse(format!("\"{name}\" is not a valid MCP server name.")));
                }
            }
            SessionProfileItemRecordBody::Hook { hook } => {
                // The scope check above leaves exactly one agent.
                if let Some(agent) = scope.as_ref().and_then(SessionProfileAgentScope::agents).and_then(<[_]>::first)
                    && !PROFILE_HOOK_EVENTS[*agent].contains(&hook.event.as_str())
                {
                    return Err(refuse(format!("\"{}\" is not a hook event of {agent}.", hook.event)));
                }
            }
            SessionProfileItemRecordBody::Plugin { .. } => {
                let cache = layout.plugin_cache_dir(&record.id);
                if kind_at(&cache).await? != Some(EntryKind::Dir) || fs::readdir(&cache).await?.is_empty() {
                    return Err(refuse(format!("the plugin \"{name}\" has no files.")));
                }
            }
        }
    }
    for (folder, kind) in [
        ("skills", SessionProfileItemRecordKind::Skill),
        ("commands", SessionProfileItemRecordKind::Command),
        ("plugins", SessionProfileItemRecordKind::Plugin),
    ] {
        let place = join(&[dir, folder]);
        let found = kind_at(&place).await?;
        if found.is_none() {
            continue;
        }
        if found != Some(EntryKind::Dir) {
            return Err(refuse(format!("{folder} is not a folder.")));
        }
        let command = kind == SessionProfileItemRecordKind::Command;
        for name in fs::readdir(&place).await? {
            let owned = |record: &&SessionProfileItemRecord| {
                record.kind() == kind && if command { format!("{}.md", record.id) == name } else { record.id == name }
            };
            let shown = str16::slice(&name, 0, 80);
            if !records.iter().any(owned) {
                return Err(refuse(format!("{folder}/{shown} belongs to no {kind} of the profile.")));
            }
            let expected = if command { EntryKind::File } else { EntryKind::Dir };
            if kind_at(&join(&[&place, &name])).await? != Some(expected) {
                return Err(refuse(format!("{folder}/{shown} is not a {}.", if command { "file" } else { "folder" })));
            }
        }
    }
    let instructions = join(&[dir, PROFILE_INSTRUCTIONS_FILE]);
    if kind_at(&instructions).await?.is_some() {
        read_text(&instructions, PROFILE_INSTRUCTIONS_FILE).await?;
    }
    Ok(RedactedExportManifest { manifest, redacted })
}

fn check_document(text: &str, shown: &str) -> rt::Result<()> {
    match parse_markdown_document(text, FrontmatterYamlOptions::default()) {
        Ok(_) => Ok(()),
        Err(error) => Err(refuse(format!("{shown} does not parse ({}).", str16::slice(error.message(), 0, 200)))),
    }
}
