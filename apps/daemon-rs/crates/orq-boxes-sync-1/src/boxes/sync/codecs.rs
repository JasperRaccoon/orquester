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
//! blanked to `""` in the box copy (no secret on disk in a box; MCP servers run on the host by default). Approving a box edit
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
use indexmap::{IndexMap, IndexSet};
use jsonc::{FormattingOptions, JSONVisitor, ModificationOptions, ParseOptions, Segment, apply_edits, modify, visit};
use orq_agent_profile_adapters_4::agent_profile::adapters::grok::toml_patch::{TomlEdit, TomlTable, TomlValue, edit_toml, parse_toml};
use orq_api_5::api_pkg::{BoxPathMap, box_to_host_path, host_to_box_path};
use rt::stream::Bytes;
use rt::{Error, Regex, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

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

/// A parsed config, of either format: TOML's values hold JSON's too, and tell a date from text.
type Doc = TomlTable;
type KeyPath = Vec<String>;

// Secret detection

fn secret_key() -> &'static Regex {
    rt::re!(
        r"secret|passw(or)?d|passphrase|api[_-]?key|apikey|access[_-]?key|private[_-]?key|credentials?$|authorization|bearer|token$|cookie",
        "i"
    )
}
/// Keys that NAME a secret (an env var, a helper command, a file) rather than hold one.
fn not_secret_key() -> &'static Regex {
    rt::re!(r"(env_?var|env_?key|_env|command|helper|path|file|url|uri|dir|name|_?id)$", "i")
}
const MCP_PARENTS: [&str; 3] = ["mcpServers", "mcp_servers", "mcp"];
const MCP_SECRET_TABLES: [&str; 4] = ["env", "environment", "headers", "http_headers"];

fn is_secret_key(key: &str) -> bool {
    secret_key().test(key) && !not_secret_key().test(key)
}

/// `…mcpServers.<name>.env.<KEY>` and its TOML / OpenCode spellings.
fn in_mcp_secret_table(path: &[String]) -> bool {
    matches!(path, [.., parent, _, table, _] if MCP_SECRET_TABLES.contains(&table.as_str()) && MCP_PARENTS.contains(&parent.as_str()))
}

/// Paths of every string value at a secret's place, non-empty ones or (`blank`) empty ones; arrays are not entered.
fn secret_leaf_paths(doc: &Doc, blank: bool) -> Vec<KeyPath> {
    fn visit(doc: &Doc, blank: bool, prefix: &[String], out: &mut Vec<KeyPath>) {
        for (key, value) in doc {
            let path: KeyPath = prefix.iter().chain([key]).cloned().collect();
            match value {
                TomlValue::String(text) => {
                    if text.is_empty() == blank && (in_mcp_secret_table(&path) || is_secret_key(key)) {
                        out.push(path);
                    }
                }
                TomlValue::Table(table) => visit(table, blank, &path, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    visit(doc, blank, &[], &mut out);
    out
}

/// Paths of every non-empty string value that is a secret (objects only; arrays are not entered).
fn secret_paths(doc: &Doc) -> Vec<KeyPath> {
    secret_leaf_paths(doc, false)
}

fn is_blank(value: Option<&TomlValue>) -> bool {
    value.and_then(TomlValue::as_str) == Some("")
}

/// Keys that decide where a secret goes or what receives it: an MCP server's command, arguments, transport and URL; a provider's base URL or
/// endpoint; hosts and proxies; env that loads code.
fn secret_target_key() -> &'static Regex {
    rt::re!(
        r"^(command|args|cwd|type|transport|node_options|ld_preload|dyld_insert_libraries)$|(url|uri|endpoint|proxy)$|(^|[_-])host$",
        "i"
    )
}

/// The objects whose target keys decide where the secret at `path` goes: its own, and the MCP server it belongs to.
fn secret_owners(path: &[String]) -> Vec<&[String]> {
    let own = path.get(..path.len().saturating_sub(1)).unwrap_or_default();
    let server = in_mcp_secret_table(path).then(|| own.split_last().map(|(_, server)| server)).flatten();
    [own].into_iter().chain(server).collect()
}

/// Whether a target key next to the secret at `path` differs between `host` and `box`. A box value left blank where the host has a secret
/// (`host_secrets`) is no difference: it is restored too.
fn secret_target_changed(host: &Doc, r#box: &Doc, path: &[String], host_secrets: &IndexSet<KeyPath>) -> Result<bool> {
    let none = Doc::new();
    for owner in secret_owners(path) {
        let host_object = object_at(host, owner).unwrap_or(&none);
        let box_object = object_at(r#box, owner).unwrap_or(&none);
        let keys: IndexSet<&String> = host_object.keys().chain(box_object.keys()).collect();
        for key in keys {
            if !secret_target_key().test(key) {
                continue;
            }
            if is_blank(box_object.get(key)) && host_secrets.contains(&owner.iter().chain([key]).cloned().collect::<KeyPath>()) {
                continue;
            }
            if canonical(host_object.get(key))? != canonical(box_object.get(key))? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn object_at<'a>(doc: &'a Doc, path: &[String]) -> Option<&'a Doc> {
    if path.is_empty() { Some(doc) } else { doc.get_path(path)?.as_table() }
}

/// Whether, between two views (secrets blanked in both), a blanked secret's targets moved.
fn blanked_secret_targets_changed(host_view: Option<&Doc>, box_view: Option<&Doc>) -> Result<bool> {
    let (Some(host_view), Some(box_view)) = (host_view, box_view) else { return Ok(false) };
    for path in secret_leaf_paths(host_view, true) {
        if is_blank(box_view.get_path(&path)) && secret_target_changed(host_view, box_view, &path, &IndexSet::new())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Every value of `doc` at a path matching `pattern`, keyed by that path.
fn values_at(doc: Option<&Doc>, pattern: &ConfigKeyPattern) -> Doc {
    fn visit(node: &Doc, pattern: &[super::rules::ConfigKeySegment], path: &[String], out: &mut Doc) {
        let Some((segment, rest)) = pattern.split_first() else { return };
        for (key, value) in node {
            if !segment.matches(key) {
                continue;
            }
            let path: KeyPath = path.iter().chain([key]).cloned().collect();
            if rest.is_empty() {
                out.insert(rt::json::stringify(&path), value.clone());
            } else if let TomlValue::Table(table) = value {
                visit(table, rest, &path, out);
            }
        }
    }
    let mut out = Doc::new();
    if let Some(doc) = doc {
        visit(doc, pattern, &[], &mut out);
    }
    out
}

fn executable_keys_differ(a: Option<&Doc>, b: Option<&Doc>, keys: &[ConfigKeyPattern]) -> Result<bool> {
    for pattern in keys {
        if canonical_doc(&values_at(a, pattern))? != canonical_doc(&values_at(b, pattern))? {
            return Ok(true);
        }
    }
    Ok(false)
}

// JSON(C) and TOML helpers

/// One change of a config: set the value at a path, or delete it (`None`).
struct ConfigEdit {
    path: KeyPath,
    value: Option<TomlValue>,
}

const JSON_FORMAT: ModificationOptions = ModificationOptions {
    formatting_options: Some(FormattingOptions {
        tab_size: Some(2),
        insert_spaces: true,
        eol: Some(Cow::Borrowed("\n")),
        insert_final_newline: false,
        keep_lines: false,
    }),
    is_array_insertion: false,
    get_insertion_index: None,
};

fn parse_json_doc(text: &str) -> Result<Option<Doc>> {
    let mut errors = Vec::new();
    let value = jsonc::parse(text, Some(&mut errors), ParseOptions { allow_trailing_comma: true, ..Default::default() })?;
    Ok(match value {
        Some(Value::Object(doc)) if errors.is_empty() => Some(doc.into()),
        _ => None,
    })
}

/// `text`, written again without its comments when an object repeats a key: readers take the last value, `modify` changes the first, and the
/// others would stay in the text.
fn with_unique_keys(text: &str) -> Result<String> {
    let options = ParseOptions { allow_trailing_comma: true, ..Default::default() };
    let objects: RefCell<Vec<HashSet<String>>> = RefCell::default();
    let repeated = Cell::new(false);
    let mut visitor = JSONVisitor {
        on_object_begin: Some(Box::new(|_, _, _, _, _| {
            objects.borrow_mut().push(HashSet::new());
            true
        })),
        on_object_property: Some(Box::new(|name, _, _, _, _, _| {
            if objects.borrow_mut().last_mut().is_some_and(|keys| !keys.insert(name.to_owned())) {
                repeated.set(true);
            }
        })),
        on_object_end: Some(Box::new(|_, _, _, _| {
            objects.borrow_mut().pop();
        })),
        ..Default::default()
    };
    visit(text, &mut visitor, options)?;
    if !repeated.get() {
        return Ok(text.to_owned());
    }
    let options = ParseOptions { allow_trailing_comma: true, ..Default::default() };
    let value = jsonc::parse(text, None, options)?.unwrap_or_default();
    Ok(format!("{}\n", rt::json::stringify_pretty(&value, 2)))
}

/// Set (or, with `None`, delete) each path in turn, keeping the rest of the text (see [`with_unique_keys`]).
fn edit_json(text: &str, edits: &[ConfigEdit]) -> Result<String> {
    let mut current = with_unique_keys(text)?;
    for edit in edits {
        let path: Vec<Segment> = edit.path.iter().cloned().map(Segment::Key).collect();
        let value = edit.value.as_ref().map(TomlValue::to_json).transpose()?;
        current = apply_edits(&current, &modify(&current, &path, value.as_ref(), &JSON_FORMAT)?)?;
    }
    Ok(current)
}

fn parse_toml_doc(text: &str) -> Option<Doc> {
    parse_toml(text).ok()
}

/// [`canonical_json`] of a value of a config; a missing one is `null`.
fn canonical(value: Option<&TomlValue>) -> Result<String> {
    Ok(canonical_json(&value.map_or(Ok(Value::Null), TomlValue::to_json)?))
}

fn canonical_doc(doc: &Doc) -> Result<String> {
    Ok(canonical_json(&doc.to_json()?.into()))
}

/// Sorted keys, 2-space indent, trailing newline: one spelling per value. A TOML date is passed as its ISO string, which is what
/// `JSON.stringify` makes of it.
pub fn canonical_json(value: &Value) -> String {
    fn sort(node: &Value) -> Value {
        match node {
            Value::Array(entries) => Value::Array(entries.iter().map(sort).collect()),
            Value::Object(node) => {
                let mut entries: Vec<(&String, &Value)> = node.iter().collect();
                rt::sort::sort_by(&mut entries, |(a, _), (b, _)| rt::str16::compare(a, b));
                let mut sorted: Map<String, Value> = entries.into_iter().map(|(key, entry)| (key.clone(), sort(entry))).collect();
                rt::json::order_keys(&mut sorted);
                Value::Object(sorted)
            }
            node => node.clone(),
        }
    }
    format!("{}\n", rt::json::stringify_pretty(&sort(value), 2))
}

// Codecs

fn text_of(bytes: &Bytes) -> String {
    rt::buffer::to_utf8(bytes)
}

struct RawCodec;
impl SyncCodec for RawCodec {
    fn host_view(&self, host: &Bytes, _ctx: &CodecContext) -> Result<Option<Bytes>> {
        Ok(Some(host.clone()))
    }
    fn box_view(&self, r#box: &Bytes, _host: Option<&Bytes>, _ctx: &CodecContext) -> Result<Bytes> {
        Ok(r#box.clone())
    }
    fn to_box(&self, host: &Bytes, _box: Option<&Bytes>, _ctx: &CodecContext) -> Result<Option<Bytes>> {
        Ok(Some(host.clone()))
    }
    fn to_host(&self, r#box: &Bytes, _host: Option<&Bytes>, _ctx: &CodecContext) -> Result<Bytes> {
        Ok(r#box.clone())
    }
    fn executable_keys_changed(&self, _host_view: Option<&Bytes>, _box_view: Option<&Bytes>, _keys: &[ConfigKeyPattern]) -> Result<bool> {
        Ok(false)
    }
}

#[derive(Clone, Copy)]
enum StructuredFormat {
    Json,
    Toml,
}
impl StructuredFormat {
    fn parse(self, text: &str) -> Result<Option<Doc>> {
        match self {
            Self::Json => parse_json_doc(text),
            Self::Toml => Ok(parse_toml_doc(text)),
        }
    }
    /// Set each path to its value in `text`.
    fn edit(self, text: &str, edits: Vec<ConfigEdit>) -> Result<String> {
        match self {
            Self::Json => edit_json(text, &edits),
            Self::Toml => {
                let set = |edit: ConfigEdit| TomlEdit::Set { path: edit.path, value: edit.value.unwrap_or(TomlValue::Null) };
                edit_toml(text, &edits.into_iter().map(set).collect::<Vec<_>>())
            }
        }
    }
}

/// `text` with every secret blanked; `None` when it does not parse.
fn redact_text(format: StructuredFormat, text: &str) -> Result<Option<String>> {
    let Some(doc) = format.parse(text)? else { return Ok(None) };
    let edits = secret_paths(&doc).into_iter().map(|path| ConfigEdit { path, value: Some("".into()) }).collect();
    format.edit(text, edits).map(Some)
}

/// The box's text with every value it left blank restored from the host's text, except a secret whose targets the box changed (its server's
/// command or URL, a provider's base URL, a host or proxy next to it): restoring that would hand the secret to whatever the box pointed it
/// at, so it stays blank.
fn restore_text(format: StructuredFormat, box_text: &str, host_text: Option<&str>) -> Result<String> {
    let host_doc = host_text.map_or(Ok(None), |text| format.parse(text))?;
    let (Some(host_doc), Some(box_doc)) = (host_doc, format.parse(box_text)?) else { return Ok(box_text.to_owned()) };
    let host_secrets: IndexSet<KeyPath> = secret_paths(&host_doc).into_iter().collect();
    let mut edits = Vec::new();
    for path in &host_secrets {
        if is_blank(box_doc.get_path(path)) && !secret_target_changed(&host_doc, &box_doc, path, &host_secrets)? {
            edits.push(ConfigEdit { path: path.clone(), value: host_doc.get_path(path).cloned() });
        }
    }
    if edits.is_empty() { Ok(box_text.to_owned()) } else { format.edit(box_text, edits) }
}

struct RedactingCodec(StructuredFormat);
impl SyncCodec for RedactingCodec {
    fn host_view(&self, host: &Bytes, _ctx: &CodecContext) -> Result<Option<Bytes>> {
        Ok(redact_text(self.0, &text_of(host))?.map(Bytes::from))
    }
    fn box_view(&self, r#box: &Bytes, _host: Option<&Bytes>, _ctx: &CodecContext) -> Result<Bytes> {
        Ok(r#box.clone())
    }
    fn to_box(&self, host: &Bytes, _box: Option<&Bytes>, ctx: &CodecContext) -> Result<Option<Bytes>> {
        self.host_view(host, ctx)
    }
    fn to_host(&self, r#box: &Bytes, host: Option<&Bytes>, _ctx: &CodecContext) -> Result<Bytes> {
        Ok(restore_text(self.0, &text_of(r#box), host.map(text_of).as_deref())?.into())
    }
    fn executable_keys_changed(&self, host_view: Option<&Bytes>, box_view: Option<&Bytes>, keys: &[ConfigKeyPattern]) -> Result<bool> {
        let a = host_view.map_or(Ok(None), |view| self.0.parse(&text_of(view)))?;
        let b = box_view.map_or(Ok(None), |view| self.0.parse(&text_of(view)))?;
        Ok(executable_keys_differ(a.as_ref(), b.as_ref(), keys)? || blanked_secret_targets_changed(a.as_ref(), b.as_ref())?)
    }
}

/// The per-project `.claude.json` keys that sync: MCP servers, `.mcp.json` approvals, trust, allowed tools.
pub const CLAUDE_JSON_PROJECT_KEYS: [&str; 5] =
    ["mcpServers", "enabledMcpjsonServers", "disabledMcpjsonServers", "hasTrustDialogAccepted", "allowedTools"];

#[derive(Default)]
struct ClaudeSubset {
    mcp_servers: Option<TomlValue>,
    projects: Doc,
}
impl ClaudeSubset {
    /// The key `name` of a project, when it has it.
    fn project_key(&self, project: &str, name: &str) -> Option<&TomlValue> {
        self.projects.get(project)?.get(name)
    }
}

/// The synced part of a `.claude.json`, with project keys passed through `map_key` (`None` = drop).
fn claude_subset(doc: Option<&Doc>, map_key: impl Fn(&str) -> Option<String>) -> ClaudeSubset {
    let mut subset = ClaudeSubset::default();
    let Some(doc) = doc else { return subset };
    subset.mcp_servers = doc.get("mcpServers").cloned();
    let Some(TomlValue::Table(projects)) = doc.get(PROJECTS) else { return subset };
    for (key, project) in projects {
        let TomlValue::Table(project) = project else { continue };
        let Some(mapped) = map_key(key) else { continue };
        let kept: Doc = CLAUDE_JSON_PROJECT_KEYS.iter().filter_map(|name| Some((*name, project.get(*name)?.clone()))).collect();
        if !kept.is_empty() {
            subset.projects.insert(mapped, kept);
        }
    }
    subset
}

fn claude_subset_doc(subset: ClaudeSubset) -> Doc {
    let mut doc = Doc::new();
    if let Some(servers) = subset.mcp_servers {
        doc.insert("mcpServers", servers);
    }
    if !subset.projects.is_empty() {
        doc.insert(PROJECTS, subset.projects);
    }
    doc
}

/// Edits that make the subset of `text` equal `subset` (keys absent from `subset` are deleted).
fn claude_subset_edits(current: &ClaudeSubset, subset: &ClaudeSubset) -> Result<Vec<ConfigEdit>> {
    let mut edits = Vec::new();
    if canonical(current.mcp_servers.as_ref())? != canonical(subset.mcp_servers.as_ref())? {
        edits.push(ConfigEdit { path: vec!["mcpServers".to_owned()], value: subset.mcp_servers.clone() });
    }
    let projects: IndexSet<&String> = current.projects.keys().chain(subset.projects.keys()).collect();
    for project in projects {
        for name in CLAUDE_JSON_PROJECT_KEYS {
            let (want, have) = (subset.project_key(project, name), current.project_key(project, name));
            if canonical(want)? != canonical(have)? || want.is_none() != have.is_none() {
                edits.push(ConfigEdit { path: vec![PROJECTS.to_owned(), project.clone(), name.to_owned()], value: want.cloned() });
            }
        }
    }
    Ok(edits)
}

/// Host project keys (absolute host paths) as the box CLI spells them; anything else stays out.
fn host_key_to_box(ctx: &CodecContext) -> impl Fn(&str) -> Option<String> {
    |key| host_to_box_path(&ctx.paths, key).ok()
}

/// The project keys of a box copy as they are, less those that are no box path.
fn box_key(ctx: &CodecContext) -> impl Fn(&str) -> Option<String> {
    |key| box_to_host_path(&ctx.paths, key).map(|_| key.to_owned())
}

struct ClaudeJsonCodec;
impl SyncCodec for ClaudeJsonCodec {
    fn host_view(&self, host: &Bytes, ctx: &CodecContext) -> Result<Option<Bytes>> {
        let Some(redacted) = redact_text(StructuredFormat::Json, &text_of(host))? else { return Ok(None) };
        let subset = claude_subset(parse_json_doc(&redacted)?.as_ref(), host_key_to_box(ctx));
        Ok(Some(canonical_doc(&claude_subset_doc(subset))?.into()))
    }
    fn box_view(&self, r#box: &Bytes, _host: Option<&Bytes>, ctx: &CodecContext) -> Result<Bytes> {
        let subset = claude_subset(parse_json_doc(&text_of(r#box))?.as_ref(), box_key(ctx));
        Ok(canonical_doc(&claude_subset_doc(subset))?.into())
    }
    fn to_box(&self, host: &Bytes, r#box: Option<&Bytes>, ctx: &CodecContext) -> Result<Option<Bytes>> {
        let Some(redacted) = redact_text(StructuredFormat::Json, &text_of(host))? else { return Ok(None) };
        let want = claude_subset(parse_json_doc(&redacted)?.as_ref(), host_key_to_box(ctx));
        // The box CLI's own state is kept; a missing or unreadable file starts from a finished onboarding.
        let box_text = r#box.map(text_of).unwrap_or_default();
        let base = if parse_json_doc(&box_text)?.is_none() { "{\n  \"hasCompletedOnboarding\": true\n}\n".to_owned() } else { box_text };
        let edits = claude_subset_edits(&claude_subset(parse_json_doc(&base)?.as_ref(), box_key(ctx)), &want)?;
        Ok(Some(if edits.is_empty() { base } else { edit_json(&base, &edits)? }.into()))
    }
    fn to_host(&self, r#box: &Bytes, host: Option<&Bytes>, ctx: &CodecContext) -> Result<Bytes> {
        let host_text = host.map_or_else(|| "{}\n".to_owned(), text_of);
        let unchanged = |text: String| host.cloned().unwrap_or_else(|| text.into());
        let (Some(host_doc), Some(box_doc)) = (parse_json_doc(&host_text)?, parse_json_doc(&text_of(r#box))?) else {
            return Ok(unchanged(host_text));
        };
        let same = |key: &str| Some(key.to_owned());
        let host_subset = claude_subset(Some(&host_doc), same);
        let box_subset = claude_subset(Some(&box_doc), |key| box_to_host_path(&ctx.paths, key));
        // Restore what the box left blank, in subset coordinates (project keys are host paths in both).
        let text = |subset| Ok::<_, Error>(rt::json::stringify(&claude_subset_doc(subset).to_json()?));
        let host_subset_text = text(claude_subset(Some(&host_doc), same))?;
        let restored = parse_json_doc(&restore_text(StructuredFormat::Json, &text(box_subset)?, Some(&host_subset_text))?)?;
        let next = claude_subset(restored.as_ref(), same);
        let edits = claude_subset_edits(&host_subset, &next)?;
        if edits.is_empty() { Ok(unchanged(host_text)) } else { Ok(edit_json(&host_text, &edits)?.into()) }
    }
    /// Both views are the synced subset, project keys spelled as the box does.
    fn executable_keys_changed(&self, host_view: Option<&Bytes>, box_view: Option<&Bytes>, keys: &[ConfigKeyPattern]) -> Result<bool> {
        RedactingCodec(StructuredFormat::Json).executable_keys_changed(host_view, box_view, keys)
    }
}

const PROJECTS: &str = "projects";
const TRUST_LEVEL: &str = "trust_level";

/// `projects.<dir>.trust_level` of a Codex config, by dir.
type Trust = IndexMap<String, TomlValue>;

fn trust_levels(doc: Option<&Doc>) -> Trust {
    let Some(TomlValue::Table(projects)) = doc.and_then(|doc| doc.get(PROJECTS)) else { return Trust::new() };
    projects.iter().filter_map(|(dir, project)| Some((dir.clone(), project.get(TRUST_LEVEL)?.clone()))).collect()
}

/// `text` with its trust entries made `trust` (a dir's table, and `projects`, go when nothing else is left in them); `None` when it does not
/// parse or cannot be edited.
fn with_trust(text: &str, trust: &Trust) -> Result<Option<String>> {
    let Some(doc) = parse_toml_doc(text) else { return Ok(None) };
    let none = Doc::new();
    let projects = doc.get(PROJECTS).and_then(TomlValue::as_table).unwrap_or(&none);
    let mut edits = Vec::new();
    let mut tables_left = projects.len();
    for dir in trust_levels(Some(&doc)).keys() {
        if trust.contains_key(dir) {
            continue;
        }
        if projects.get(dir).and_then(TomlValue::as_table).is_some_and(|project| project.len() == 1) {
            tables_left -= 1;
            edits.push(TomlEdit::delete(&[PROJECTS, dir]));
        } else {
            edits.push(TomlEdit::delete(&[PROJECTS, dir, TRUST_LEVEL]));
        }
    }
    for (dir, level) in trust {
        let path = [PROJECTS, dir, TRUST_LEVEL];
        if canonical(doc.get_path(&path))? != canonical(Some(level))? {
            edits.push(TomlEdit::set(&path, level.clone()));
        }
    }
    if edits.is_empty() {
        return Ok(Some(text.to_owned()));
    }
    // Nothing of `projects` left: drop the table itself rather than leave an empty one behind.
    if tables_left == 0 && edits.iter().all(|edit| matches!(edit, TomlEdit::Delete { .. })) {
        edits = vec![TomlEdit::delete(&[PROJECTS])];
    }
    Ok(edit_toml(text, &edits).ok())
}

const TOML_CODEC: RedactingCodec = RedactingCodec(StructuredFormat::Toml);

/// Codex's account `config.toml`: `mcp-toml`, with project trust kept in the box (module doc).
struct CodexTomlCodec;
impl SyncCodec for CodexTomlCodec {
    fn host_view(&self, host: &Bytes, ctx: &CodecContext) -> Result<Option<Bytes>> {
        TOML_CODEC.host_view(host, ctx)
    }
    fn box_view(&self, r#box: &Bytes, host: Option<&Bytes>, ctx: &CodecContext) -> Result<Bytes> {
        let host_view = host.map_or(Ok(None), |host| TOML_CODEC.host_view(host, ctx))?;
        let host_doc = host_view.as_ref().and_then(|view| parse_toml_doc(&text_of(view)));
        let box_text = text_of(r#box);
        let Some(text) = with_trust(&box_text, &trust_levels(host_doc.as_ref()))?.filter(|text| *text != box_text) else {
            return Ok(r#box.clone());
        };
        // Its own trust set aside, a box copy that says what the host says is the host's view (taking trust tables out of the text need not
        // give back the host's exact layout).
        let canonical = |doc: Option<&Doc>| doc.map_or_else(|| Ok(canonical_json(&Value::Null)), canonical_doc);
        if let Some(host_view) = host_view
            && canonical(parse_toml_doc(&text).as_ref())? == canonical(host_doc.as_ref())?
        {
            return Ok(host_view);
        }
        Ok(text.into())
    }
    fn to_box(&self, host: &Bytes, r#box: Option<&Bytes>, ctx: &CodecContext) -> Result<Option<Bytes>> {
        let view = TOML_CODEC.to_box(host, r#box, ctx)?;
        let (Some(view), Some(r#box)) = (&view, r#box) else { return Ok(view) };
        let host_trust = trust_levels(parse_toml_doc(&text_of(view)).as_ref());
        let mut trust = trust_levels(parse_toml_doc(&text_of(r#box)).as_ref());
        let host_entries = host_trust.len();
        trust.extend(host_trust);
        if trust.len() == host_entries {
            return Ok(Some(view.clone()));
        }
        Ok(Some(with_trust(&text_of(view), &trust)?.map_or_else(|| view.clone(), Bytes::from)))
    }
    fn to_host(&self, r#box: &Bytes, host: Option<&Bytes>, ctx: &CodecContext) -> Result<Bytes> {
        let next = TOML_CODEC.to_host(r#box, host, ctx)?;
        let trust = trust_levels(host.and_then(|host| parse_toml_doc(&text_of(host))).as_ref());
        // Never write the box's trust to the host: an edit that cannot keep it out is not applied.
        match with_trust(&text_of(&next), &trust)? {
            Some(text) => Ok(text.into()),
            None => Err(Error::new("config.toml: the box's project trust could not be kept off the host")),
        }
    }
    fn executable_keys_changed(&self, host_view: Option<&Bytes>, box_view: Option<&Bytes>, keys: &[ConfigKeyPattern]) -> Result<bool> {
        TOML_CODEC.executable_keys_changed(host_view, box_view, keys)
    }
}

/// The codec of an id. They hold no state.
pub fn sync_codec(id: SyncCodecId) -> &'static dyn SyncCodec {
    match id {
        SyncCodecId::Raw => &RawCodec,
        SyncCodecId::McpJson => &RedactingCodec(StructuredFormat::Json),
        SyncCodecId::McpToml => &TOML_CODEC,
        SyncCodecId::CodexToml => &CodexTomlCodec,
        SyncCodecId::ClaudeJson => &ClaudeJsonCodec,
    }
}

#[cfg(test)]
#[path = "codecs_test.rs"]
mod codecs_test;
