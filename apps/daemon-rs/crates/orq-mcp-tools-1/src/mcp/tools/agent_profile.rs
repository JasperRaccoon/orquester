//! Port of apps/daemon/src/mcp/tools/agent-profile.ts
//!
//! Catalog family module `agent-profile` (unified MCP design 2026-10-15 §4 rows 38–39, §4.1, §7, §12.1): each agent CLI's own global
//! configuration: MCP servers, skills, plugins, plugin marketplaces, hooks, slash commands and the global instruction file
//! (docs/superpowers/specs/2026-09-28-agent-profile-design.md).
//!
//! - `get_agent_profile` (Read, `reads`): every CLI's summary; one CLI's items; one item; the instruction file (paged); a
//!   marketplace's plugins.
//! - `edit_agent_profile` (Admin `agent-profile`, `agent-profile-editing`): a batch of ≤ 10 changes under ONE approval card for chat
//!   callers: every action, `import_scan` included (network egress to an arbitrary URL); never grantable; never for workflow-owned
//!   chats (the gate). The card, its validation and its pins: `agent_profile_preview.rs`.
//!
//! Every tool reaches the daemon's agent-profile routes through `DaemonApi` only. Secret values (an MCP server's env and headers) are
//! WRITE-ONLY: never returned, quoted or logged; a view names keys only (`{key, set: true}`), rebuilt here from the key alone whatever
//! the daemon sent. Chat callers may leave a value to the user (`{ask: true}`): it is typed in the card and goes from the card's answer
//! to the write, never through the agent. Every result is bounded below the 60 000-byte cap and says what it cut.
use super::agent_profile_preview::{
    Agent, CLI_LABELS, McpChange, PROFILE_ACTIONS, ProfileAction, ProfileChange, ProfileClient, SecretInput, change_kind, edit_preview, profile_client, redact_url_credentials,
    validate_changes, verify_pins,
};
use super::{set, set_text};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENTS, AGENT_PROFILE_CREATABLE_KINDS, AGENT_PROFILE_KINDS, AdminFamily, CreateProfileItemRequest, HookDraft, MCP_ADVANCED_FIELDS, MCP_TRANSPORTS,
    MarkdownDocumentDraft, MarketplaceDraft, MarketplaceSource, McpServerDraft, McpServerView, McpTransport, PROFILE_COPYABLE_KINDS, PROFILE_FRONTMATTER_FIELDS,
    PROFILE_HOOK_EVENTS, PROFILE_ITEM_KIND_LABELS, PROFILE_ITEM_KINDS, PluginInstallDraft, ProfileConflictPolicy, ProfileDocumentKind, ProfileFieldSpec,
    ProfileImportPicks, ProfileInstructionsInfo, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind, ProfileMutationResponse, SecretEntryDraft,
    SecretEntryView, ToolsetId,
};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, MAX_RESULT_BYTES, clip_text, fit_json_bytes, result_bytes};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, DESTRUCTIVE, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, Tier, ToolAnnotations, ToolResultKind, ToolSpec,
    define_tool,
};
use rt::json::{self, Map, Value};
use rt::{Result, str16};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use zod::{Schema, z};

/// What a profile tool plans its result to: the cap less room for ok()'s own framing and a few keys added last.
const PROFILE_RESULT_BUDGET: i64 = MAX_RESULT_BYTES - 4_000;
/// The longest description, warning or note a row carries, in code points.
const MAX_ROW_TEXT: i64 = 300;
const MAX_NOTE_TEXT: i64 = 500;
/// A skill's other files listed by get_agent_profile {itemId}.
const MAX_SKILL_FILES: usize = 200;
const MAX_SECRET_VALUE_CHARS: usize = 16_384;
const MAX_PATH_CHARS: usize = 4_096;
const MAX_TEXT_CHARS: usize = 4 * 1024 * 1024;
/// Changes one edit_agent_profile call may carry (one card).
pub const MAX_PROFILE_CHANGES: usize = 10;

/// Agent profiles are global: no project, no session (§5.2 "Global" row).
fn global_scope(writes: bool) -> ScopeClaim {
    ScopeClaim { reads: if writes { ScopeReads::None } else { ScopeReads::Metadata }, writes, ..Default::default() }
}

fn invalid(message: impl Into<String>) -> rt::Error {
    ToolError::new("INVALID_ARGUMENT", message).into()
}

// Views

/// One item as every result shows it: what it is, where it comes from, what may be done to it, and its revision.
fn item_view(item: &ProfileItem) -> Map<String, Value> {
    let mut view = Map::new();
    set(&mut view, "id", &item.id);
    set(&mut view, "kind", item.kind);
    set(&mut view, "name", &item.name);
    if let Some(description) = json::non_empty(item.description.as_deref()) {
        set(&mut view, "description", clip_text(&redact_url_credentials(description), MAX_ROW_TEXT));
    }
    set(&mut view, "enabled", item.enabled);
    if item.stashed == Some(true) {
        set(&mut view, "stashed", true);
    }
    set(&mut view, "source", &item.source.label);
    set(&mut view, "sourceType", item.source.r#type);
    if let Some(owner) = item.source.owner_agent {
        set(&mut view, "ownerAgent", owner);
    }
    set_text(&mut view, "pluginId", item.source.plugin_id.as_deref());
    set(&mut view, "locked", item.locked);
    set(&mut view, "toggleable", item.toggleable);
    set(&mut view, "editable", item.editable);
    set(&mut view, "deletable", item.deletable);
    if !item.warnings.is_empty() {
        let warnings: Vec<Map<String, Value>> = item
            .warnings
            .iter()
            .map(|warning| {
                let mut row = Map::new();
                set(&mut row, "code", &warning.code);
                set(&mut row, "message", clip_text(&warning.message, MAX_ROW_TEXT));
                if let Some(action) = warning.action {
                    set(&mut row, "action", action);
                }
                row
            })
            .collect();
        set(&mut view, "warnings", warnings);
    }
    if let Some(meta) = item.meta.as_ref().filter(|meta| !meta.is_empty()) {
        let meta: IndexMap<&String, String> = meta.iter().map(|(key, value)| (key, clip_text(&redact_url_credentials(value), 200))).collect();
        set(&mut view, "meta", meta);
    }
    set(&mut view, "revision", &item.revision);
    view
}

fn instructions_view(info: &ProfileInstructionsInfo) -> Map<String, Value> {
    let mut view = Map::new();
    set(&mut view, "path", &info.path);
    set(&mut view, "exists", info.exists);
    set(&mut view, "bytes", info.bytes);
    set(&mut view, "lines", info.lines);
    set_text(&mut view, "mtime", info.mtime.as_deref());
    set(&mut view, "revision", &info.revision);
    if !info.warnings.is_empty() {
        let warnings: Vec<String> = info.warnings.iter().map(|w| clip_text(&format!("{}: {}", w.code, w.message), MAX_ROW_TEXT)).collect();
        set(&mut view, "warnings", warnings);
    }
    set_text(&mut view, "legacyPath", info.legacy_path.as_deref());
    view
}

/// A secret list as a result shows it: the keys, never a value, rebuilt from the key alone whatever arrived.
fn secret_keys(entries: &[SecretEntryView]) -> Vec<SecretEntryView> {
    entries.iter().map(|entry| SecretEntryView { key: entry.key.clone(), set: true }).collect()
}

fn mcp_view(mcp: &McpServerView) -> Map<String, Value> {
    let mut view = Map::new();
    set(&mut view, "name", &mcp.name);
    set(&mut view, "transport", mcp.transport);
    if let Some(command) = &mcp.command {
        set(&mut view, "command", command);
    }
    if let Some(args) = &mcp.args {
        set(&mut view, "args", args);
    }
    if let Some(cwd) = &mcp.cwd {
        set(&mut view, "cwd", cwd);
    }
    if let Some(env) = &mcp.env {
        set(&mut view, "env", secret_keys(env));
    }
    if let Some(url) = &mcp.url {
        set(&mut view, "url", redact_url_credentials(url));
    }
    if let Some(headers) = &mcp.headers {
        set(&mut view, "headers", secret_keys(headers));
    }
    if let Some(advanced) = mcp.advanced.as_ref().filter(|advanced| !advanced.is_empty()) {
        set(&mut view, "advanced", advanced);
    }
    view
}

/// Keep the longest prefix of `rows` under the budget; names what it left out.
fn fit_rows(mut result: Map<String, Value>, key: &str, rows: Vec<Value>, note: &str, budget: i64) -> Map<String, Value> {
    set(&mut result, key, &rows);
    if result_bytes(&result) <= budget {
        return result;
    }
    let mut place = |n: usize| {
        set(&mut result, key, &rows[..n]);
        set(&mut result, "truncated", true);
        set(&mut result, "omitted", rows.len() - n);
        set(&mut result, "note", note);
        result_bytes(&result)
    };
    let (mut lo, mut hi) = (0, rows.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if place(mid) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    place(lo);
    result
}

/// The daemon's notes on a write, each cut to its cap.
fn notes_view(notes: &[String]) -> Vec<String> {
    notes.iter().map(|note| clip_text(note, MAX_NOTE_TEXT)).collect()
}

/// What a write answers: the ids it created or changed, the daemon's notes, and a compact summary of each changed item (from the fresh
/// snapshot the write returned). An id the snapshot no longer lists (a delete) is named in `absentIds`.
fn mutation_result(res: &ProfileMutationResponse, head: Map<String, Value>, budget: i64) -> Map<String, Value> {
    let by_id: HashMap<&str, &ProfileItem> = res.snapshot.items.iter().map(|item| (item.id.as_str(), item)).collect();
    let items: Vec<Value> = res.item_ids.iter().filter_map(|id| by_id.get(id.as_str())).map(|item| Value::Object(item_view(item))).collect();
    let absent_ids: Vec<&String> = res.item_ids.iter().filter(|id| !by_id.contains_key(id.as_str())).collect();
    let mut result = head;
    set(&mut result, "itemIds", &res.item_ids);
    set(&mut result, "notes", notes_view(&res.notes));
    if !absent_ids.is_empty() {
        set(&mut result, "absentIds", absent_ids);
    }
    fit_rows(result, "items", items, "Changed items past the size cap were left out of `items`: itemIds names them all; get_agent_profile shows them.", budget)
}

/// What an author needs to know about one agent: kinds, MCP transports and extras, hook events, frontmatter fields.
fn authoring_view(agent: Agent) -> Map<String, Value> {
    let field_list = |fields: &[ProfileFieldSpec], with_required: bool| -> Vec<Map<String, Value>> {
        fields
            .iter()
            .map(|field| {
                let mut row = Map::new();
                set(&mut row, "key", field.key);
                set(&mut row, "type", field.r#type);
                if with_required && field.required {
                    set(&mut row, "required", true);
                }
                row
            })
            .collect()
    };
    let frontmatter = &PROFILE_FRONTMATTER_FIELDS[agent];
    let mut view = Map::new();
    set(&mut view, "kinds", AGENT_PROFILE_KINDS[agent]);
    set(&mut view, "creatableKinds", AGENT_PROFILE_CREATABLE_KINDS[agent]);
    set(&mut view, "copyableKinds", PROFILE_COPYABLE_KINDS);
    set(&mut view, "mcpTransports", MCP_TRANSPORTS[agent]);
    set(&mut view, "mcpAdvancedFields", field_list(MCP_ADVANCED_FIELDS[agent], false));
    // OpenCode has no hooks: no list, rather than an empty one.
    if !PROFILE_HOOK_EVENTS[agent].is_empty() {
        set(&mut view, "hookEvents", PROFILE_HOOK_EVENTS[agent]);
    }
    let mut frontmatter_fields = Map::new();
    set(&mut frontmatter_fields, "skill", field_list(frontmatter.skill, true));
    set(&mut frontmatter_fields, "command", field_list(frontmatter.command, true));
    set(&mut view, "frontmatterFields", frontmatter_fields);
    view
}

// get_agent_profile

/// A factory here: one instance in two fields is listed as a "$ref" (see the catalog registry's test).
fn agent_arg() -> Schema {
    z::enum_(AGENT_PROFILE_AGENTS.iter().map(|agent| agent.as_str()))
}

async fn profile_summary(client: &ProfileClient<'_>) -> Result<Map<String, Value>> {
    let body = client.overview().await?;
    let agents: Vec<Map<String, Value>> = body
        .agents
        .iter()
        .map(|summary| {
            let mut row = Map::new();
            set(&mut row, "agent", summary.agent);
            set(&mut row, "label", CLI_LABELS[summary.agent]);
            set(&mut row, "installed", summary.installed);
            set_text(&mut row, "version", summary.version.as_deref());
            set(&mut row, "counts", &summary.counts);
            row
        })
        .collect();
    let mut result = Map::new();
    set(&mut result, "agents", agents);
    Ok(result)
}

async fn profile_items(client: &ProfileClient<'_>, agent: Agent, kind: Option<ProfileItemKind>, query: Option<&str>) -> Result<Map<String, Value>> {
    let snapshot = client.snapshot(agent).await?;
    let mut counts: IndexMap<ProfileItemKind, i64> = IndexMap::new();
    for item in &snapshot.items {
        *counts.entry(item.kind).or_default() += 1;
    }
    let needle = query.map(str::to_lowercase);
    let matches = |item: &&ProfileItem| {
        kind.is_none_or(|kind| item.kind == kind)
            && needle.as_deref().is_none_or(|needle| {
                [&item.id, &item.name, item.description.as_deref().unwrap_or_default(), &item.source.label].iter().any(|text| text.to_lowercase().contains(needle))
            })
    };
    let matching: Vec<Value> = snapshot.items.iter().filter(matches).map(|item| Value::Object(item_view(item))).collect();
    let mut result = Map::new();
    set(&mut result, "agent", snapshot.agent);
    set(&mut result, "label", CLI_LABELS[agent]);
    set(&mut result, "installed", snapshot.installed);
    set_text(&mut result, "version", snapshot.version.as_deref());
    if !snapshot.installed {
        set(&mut result, "note", format!("{} is not installed on this host: it has no items to manage.", CLI_LABELS[agent]));
    }
    set(&mut result, "counts", counts);
    set(&mut result, "instructions", instructions_view(&snapshot.instructions));
    if !snapshot.file_errors.is_empty() {
        let errors: Vec<Map<String, Value>> = snapshot
            .file_errors
            .iter()
            .take(20)
            .map(|error| {
                let mut row = Map::new();
                set(&mut row, "path", &error.path);
                set(&mut row, "message", clip_text(&error.message, MAX_ROW_TEXT));
                row
            })
            .collect();
        set(&mut result, "fileErrors", errors);
        set(
            &mut result,
            "fileErrorsNote",
            "These files could not be parsed: the list is partial and changes to them are refused (CONFIG_UNREADABLE) until they are fixed by hand.",
        );
    }
    set(&mut result, "authoring", authoring_view(agent));
    set(&mut result, "matched", matching.len());
    set(&mut result, "truncated", false);
    Ok(fit_rows(result, "items", matching, "Items past the result size cap were left out: narrow the list with kind or query.", PROFILE_RESULT_BUDGET))
}

async fn profile_item(client: &ProfileClient<'_>, agent: Agent, id: &str) -> Result<Map<String, Value>> {
    let detail = client.item(agent, id).await?;
    let mut item = item_view(detail.item());
    set_text(&mut item, "path", detail.item().path.as_deref());
    let mut result = Map::new();
    set(&mut result, "agent", agent);
    set(&mut result, "item", item);
    match &detail {
        ProfileItemDetail::Mcp { mcp, .. } => {
            set(&mut result, "mcp", mcp_view(mcp));
            set(&mut result, "secretsNote", "env and header values are write-only: an update keeps every key you do not name.");
        }
        ProfileItemDetail::Hook { hook, .. } => set(&mut result, "hook", hook),
        ProfileItemDetail::Plugin { plugin, .. } => set(&mut result, "plugin", plugin),
        ProfileItemDetail::Marketplace { marketplace, .. } => {
            let mut marketplace = marketplace.clone();
            if let MarketplaceSource::Git { url, .. } = &mut marketplace.source {
                *url = redact_url_credentials(url);
            }
            set(&mut result, "marketplace", marketplace);
        }
        ProfileItemDetail::Skill { document, files, .. } | ProfileItemDetail::Command { document, files, .. } => {
            let shown = |body: &str| {
                let mut view = Map::new();
                set(&mut view, "frontmatter", &document.frontmatter);
                set(&mut view, "body", body);
                view
            };
            set(&mut result, "document", shown(""));
            if let Some(files) = files {
                set(&mut result, "files", files.iter().take(MAX_SKILL_FILES).collect::<Vec<_>>());
                if files.len() > MAX_SKILL_FILES {
                    set(&mut result, "filesOmitted", files.len() - MAX_SKILL_FILES);
                }
            }
            let room = PROFILE_RESULT_BUDGET - result_bytes(&result) - 400;
            let fitted = fit_json_bytes(&document.body, room.max(0));
            set(&mut result, "document", shown(&fitted.text));
            if fitted.truncated {
                set(&mut result, "bodyTruncated", true);
                set(&mut result, "bodyChars", str16::len(&document.body));
                set(
                    &mut result,
                    "bodyNote",
                    "The body was cut to fit the result. Never send a cut body back: an update without body keeps the whole current body.",
                );
            }
        }
    }
    Ok(result)
}

async fn profile_instructions(client: &ProfileClient<'_>, agent: Agent, offset: i64) -> Result<Map<String, Value>> {
    let current = client.instructions(agent).await?;
    let total = str16::len(&current.text) as i64;
    let mut result = Map::new();
    set(&mut result, "agent", agent);
    set(&mut result, "instructions", instructions_view(&current.info));
    set(&mut result, "totalChars", total);
    if offset > total {
        return Err(invalid(format!("offset {offset} is past the end of the text ({total} characters).")));
    }
    let room = PROFILE_RESULT_BUDGET - result_bytes(&result) - 300;
    let rest = str16::slice_from(&current.text, offset);
    let fitted = fit_json_bytes(&rest, room.max(1_000));
    set(&mut result, "text", &fitted.text);
    if offset > 0 {
        set(&mut result, "offset", offset);
    }
    if fitted.truncated {
        set(&mut result, "truncated", true);
        set(&mut result, "nextOffset", offset + str16::len(&fitted.text) as i64);
        set(
            &mut result,
            "note",
            "The text continues: call again with offset = nextOffset. write_instructions replaces the WHOLE file — never write back a partial text.",
        );
    }
    Ok(result)
}

async fn marketplace_plugins(client: &ProfileClient<'_>, agent: Agent, marketplace: &str) -> Result<Map<String, Value>> {
    let body = client.marketplace_plugins(agent, marketplace).await?;
    let plugins = body
        .plugins
        .iter()
        .map(|plugin| {
            let mut row = Map::new();
            set(&mut row, "name", &plugin.name);
            if let Some(description) = json::non_empty(plugin.description.as_deref()) {
                set(&mut row, "description", clip_text(description, MAX_ROW_TEXT));
            }
            set_text(&mut row, "version", plugin.version.as_deref());
            set(&mut row, "installed", plugin.installed);
            Value::Object(row)
        })
        .collect();
    let mut result = Map::new();
    set(&mut result, "agent", agent);
    set(&mut result, "marketplace", marketplace);
    Ok(fit_rows(result, "plugins", plugins, "Plugins past the result size cap were left out.", PROFILE_RESULT_BUDGET))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetArgs {
    agent: Option<Agent>,
    kind: Option<ProfileItemKind>,
    query: Option<String>,
    item_id: Option<String>,
    instructions: Option<bool>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    offset: Option<i64>,
    marketplace: Option<String>,
}

/// The names of the fields that are set.
fn given(fields: &[(&'static str, bool)]) -> Vec<&'static str> {
    fields.iter().filter(|(_, given)| *given).map(|(name, _)| *name).collect()
}

fn get_agent_profile() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "get_agent_profile".to_owned(),
        title: "Get agent config".to_owned(),
        description: "Agent CLIs' global config (Claude Code, Codex, Grok, OpenCode). {} → each CLI: installed, version, counts. {agent} → its items (id, source, revision), instruction file, `authoring`. {agent, itemId} → one item (MCP env/header values never shown). {agent, instructions: true} → the instruction file, paged by offset. {agent, marketplace} → its plugins.".to_owned(),
        input: z::shape([
            ("agent", agent_arg().optional().describe("Omit for every CLI's summary.")),
            ("kind", z::enum_(PROFILE_ITEM_KINDS.iter().map(|kind| kind.as_str())).optional()),
            ("query", z::string().min(1).max(256).optional().describe("Filter: id, name, description or source contains it.")),
            ("itemId", z::string().min(1).max(1_024).optional().describe("e.g. \"mcp:jira\", \"skill:handoff\".")),
            ("instructions", z::boolean().optional()),
            ("offset", z::number().int().min(0).optional().describe("The previous nextOffset.")),
            ("marketplace", z::string().min(1).max(256).optional().describe("A marketplace's name.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Reads,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let run = async |args: GetArgs, ctx: CallContext| {
        let client = profile_client(&*ctx.api);
        let modes = given(&[("itemId", args.item_id.is_some()), ("instructions", args.instructions == Some(true)), ("marketplace", args.marketplace.is_some())]);
        let Some(agent) = args.agent else {
            let given = given(&[
                ("kind", args.kind.is_some()),
                ("query", args.query.is_some()),
                ("itemId", args.item_id.is_some()),
                ("instructions", args.instructions.is_some()),
                ("offset", args.offset.is_some()),
                ("marketplace", args.marketplace.is_some()),
            ]);
            if !given.is_empty() {
                return Err(invalid(format!("{} {} agent.", given.join(", "), if given.len() == 1 { "needs" } else { "need" })));
            }
            return profile_summary(&client).await;
        };
        if modes.len() > 1 {
            return Err(invalid(format!("Pass one of itemId, instructions, marketplace (got {}).", modes.join(", "))));
        }
        if modes.len() == 1 && (args.kind.is_some() || args.query.is_some()) {
            return Err(invalid("kind and query filter the item list only."));
        }
        let instructions = args.instructions == Some(true);
        if args.offset.is_some() && !instructions {
            return Err(invalid("offset pages the instruction file only."));
        }
        if let Some(id) = &args.item_id {
            profile_item(&client, agent, id).await
        } else if instructions {
            profile_instructions(&client, agent, args.offset.unwrap_or(0)).await
        } else if let Some(marketplace) = &args.marketplace {
            marketplace_plugins(&client, agent, marketplace).await
        } else {
            profile_items(&client, agent, args.kind, args.query.as_deref()).await
        }
    };
    define_tool(OrquesterTool::new(spec, async |_: GetArgs, _| Ok(global_scope(false)), run))
}

// edit_agent_profile

fn secret_value() -> Schema {
    z::union([z::string().max(MAX_SECRET_VALUE_CHARS), z::null(), z::object([("ask", z::literal(true))]).strict()])
}

fn secret_map() -> Schema {
    z::record(z::string().min(1).max(256), secret_value())
}

fn doc_schema() -> Schema {
    z::object([
        ("name", z::string().min(1).max(256).optional()),
        (
            "frontmatter",
            z::record_of(z::unknown()).optional().describe("e.g. {description}; update changes only the keys named, null removes one."),
        ),
        ("body", z::string().max(MAX_TEXT_CHARS).optional().describe("The whole markdown body; update: omit to keep.")),
    ])
    .strict()
}

fn change_schema() -> Schema {
    let path = || z::string().min(1).max(MAX_PATH_CHARS);
    let name = || z::string().min(1).max(256);
    z::object([
        ("action", z::enum_(PROFILE_ACTIONS.iter().map(|action| action.as_str()))),
        ("id", z::string().min(1).max(1_024).optional().describe("From get_agent_profile, e.g. \"skill:handoff\".")),
        ("revision", z::string().max(1_024).optional().describe("As read; a stale one is refused.")),
        (
            "mcp",
            z::object([
                ("name", z::string().min(1).max(64).optional()),
                ("transport", z::enum_(["stdio", "http", "sse"]).optional()),
                ("command", path().optional()),
                ("args", z::array(z::string().max(MAX_PATH_CHARS)).max(500).optional()),
                ("cwd", path().nullable().optional()),
                ("env", secret_map().optional().describe("{KEY: value | {ask: true} | null (remove)}; keys not named are kept.")),
                ("url", path().optional()),
                ("headers", secret_map().optional().describe("As env.")),
                (
                    "advanced",
                    z::record_of(z::unknown()).optional().describe("Non-secret extras (get_agent_profile authoring.mcpAdvancedFields)."),
                ),
            ])
            .strict()
            .optional(),
        ),
        ("skill", doc_schema().optional()),
        ("command", doc_schema().optional()),
        (
            "hook",
            z::object([
                ("event", name().optional()),
                ("matcher", z::string().max(MAX_PATH_CHARS).nullable().optional()),
                ("command", z::string().min(1).max(MAX_TEXT_CHARS).optional()),
                ("timeoutSec", z::number().positive().nullable().optional()),
            ])
            .strict()
            .optional(),
        ),
        (
            "plugin",
            z::object([
                ("plugin", name().optional()),
                ("marketplace", name().optional()),
                ("spec", path().optional().describe("OpenCode: an npm spec or file path.")),
            ])
            .strict()
            .optional(),
        ),
        (
            "marketplace",
            z::object([
                ("name", name().optional()),
                (
                    "source",
                    z::discriminated_union(
                        "type",
                        [
                            z::object([("type", z::literal("github")), ("repo", name()), ("ref", name().optional())]).strict(),
                            z::object([("type", z::literal("git")), ("url", path()), ("ref", name().optional())]).strict(),
                            z::object([("type", z::literal("path")), ("path", path())]).strict(),
                        ],
                    ),
                ),
            ])
            .strict()
            .optional(),
        ),
        ("toAgent", agent_arg().optional()),
        ("onConflict", z::enum_(["fail", "replace", "keep-both"]).optional().describe("If an item of that name exists. Default fail.")),
        ("text", z::string().max(MAX_TEXT_CHARS).optional().describe("write_instructions: the whole new file.")),
        (
            "url",
            path().optional().describe("import_scan: a Git URL (https or ssh; …/tree/<ref>/<path> picks a folder)."),
        ),
        ("importId", z::string().min(1).max(1_024).optional()),
        ("picks", z::array(path()).min(1).max(500).optional().describe("import_pick: candidate refs from import_scan.")),
    ])
    .strict()
}

/// An env / header patch with every asked value typed in; `None`: remove the key.
type SecretPatch = IndexMap<String, Option<String>>;

/// The card values for change `index` (`c<i>.env.<KEY>`): an asked value the card did not return is refused.
fn resolve_secrets(map: Option<&IndexMap<String, SecretInput>>, index: usize, field: &str, ctx: &CallContext) -> Result<Option<SecretPatch>> {
    let Some(map) = map else { return Ok(None) };
    let secrets = ctx.approval.as_ref().and_then(|approval| approval.secrets.as_ref());
    let resolve = |(key, value): (&String, &SecretInput)| {
        let value = match value {
            SecretInput::Value(value) => Some(value.clone()),
            SecretInput::Remove => None,
            SecretInput::Ask { .. } => match secrets.and_then(|secrets| secrets.get(&format!("c{index}.{field}.{key}"))) {
                Some(typed) => Some(typed.clone()),
                None => return Err(invalid(format!("changes[{index}]: no value was typed for {field} {}.", clip_text(key, MAX_ECHO_CHARS)))),
            },
        };
        Ok((key.clone(), value))
    };
    map.iter().map(resolve).collect::<Result<SecretPatch>>().map(Some)
}

/// The update's entries: every current key kept (`{keep: true}`) unless the patch names it (a string replaces it, null removes it),
/// then the patch's new keys. Only keys are read from `current`; values never pass through here.
fn merge_secret_entries(current: Option<&Vec<SecretEntryView>>, patch: Option<&SecretPatch>) -> Vec<SecretEntryDraft> {
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for entry in current.into_iter().flatten() {
        if !seen.insert(&entry.key) {
            continue;
        }
        let key = entry.key.clone();
        match patch.and_then(|patch| patch.get(&entry.key)) {
            Some(Some(value)) => out.push(SecretEntryDraft::Value { key, value: value.clone() }),
            Some(None) => {}
            None => out.push(SecretEntryDraft::Keep { key, keep: true }),
        }
    }
    out.extend(value_entries(patch.into_iter().flatten().filter(|(key, _)| !seen.contains(key.as_str()))));
    out
}

/// The entries of a patch that carry a value.
fn value_entries<'p>(patch: impl IntoIterator<Item = (&'p String, &'p Option<String>)>) -> Vec<SecretEntryDraft> {
    patch.into_iter().filter_map(|(key, value)| Some(SecretEntryDraft::Value { key: key.clone(), value: value.clone()? })).collect()
}

fn mcp_create_draft(mcp: &McpChange, env: Option<&SecretPatch>, headers: Option<&SecretPatch>) -> McpServerDraft {
    let transport = mcp.transport.unwrap_or(if mcp.url.is_some() { McpTransport::Http } else { McpTransport::Stdio });
    let mut draft = McpServerDraft { name: mcp.name.clone().unwrap_or_default(), transport, ..Default::default() };
    if transport == McpTransport::Stdio {
        draft.command.clone_from(&mcp.command);
        draft.args.clone_from(&mcp.args);
        draft.cwd = mcp.cwd.clone().flatten();
        draft.env = env.map(value_entries);
    } else {
        draft.url.clone_from(&mcp.url);
        draft.headers = headers.map(value_entries);
    }
    draft.advanced.clone_from(&mcp.advanced);
    draft
}

/// Keys merged over `current`: a key the patch names takes its value, null removes it.
fn merge_record(current: Option<&Map<String, Value>>, patch: Option<&Map<String, Value>>) -> Map<String, Value> {
    let mut out = current.cloned().unwrap_or_default();
    for (key, value) in patch.into_iter().flatten() {
        if value.is_null() {
            json::delete(&mut out, key);
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// The whole draft an MCP update sends: the current definition with the patch applied (secrets by key only).
fn mcp_update_draft(current: &McpServerView, patch: &McpChange, env: Option<&SecretPatch>, headers: Option<&SecretPatch>) -> Result<McpServerDraft> {
    let transport = patch.transport.unwrap_or(current.transport);
    let stdio = transport == McpTransport::Stdio;
    // What the server already holds, when it stays on the same side (stdio or remote).
    let carried = (stdio == (current.transport == McpTransport::Stdio)).then_some(current);
    let mut draft = McpServerDraft { name: patch.name.as_ref().unwrap_or(&current.name).clone(), transport, ..Default::default() };
    if stdio {
        let Some(command) = patch.command.as_ref().or(carried.and_then(|current| current.command.as_ref())) else {
            return Err(invalid("mcp.command is required when switching the server to stdio."));
        };
        draft.command = Some(command.clone());
        draft.args = patch.args.as_ref().or(carried.and_then(|current| current.args.as_ref())).cloned();
        draft.cwd = patch.cwd.clone().unwrap_or_else(|| carried?.cwd.clone());
        draft.env = Some(merge_secret_entries(carried.and_then(|current| current.env.as_ref()), env));
    } else {
        let Some(url) = patch.url.as_ref().or(carried.and_then(|current| current.url.as_ref())) else {
            return Err(invalid(format!("mcp.url is required when switching the server to {transport}.")));
        };
        draft.url = Some(url.clone());
        draft.headers = Some(merge_secret_entries(carried.and_then(|current| current.headers.as_ref()), headers));
    }
    let advanced = merge_record(current.advanced.as_ref(), patch.advanced.as_ref());
    draft.advanced = (!advanced.is_empty()).then_some(advanced);
    Ok(draft)
}

/// The conflict a write was refused with, when it is one.
fn profile_conflict(error: &rt::Error) -> Option<&ToolError> {
    error.downcast_ref::<ToolError>().filter(|refused| refused.code == "PROFILE_CONFLICT")
}

/// Run a write that carries an item revision; a PROFILE_CONFLICT it answers is re-thrown with the item's fresh summary (`detail.item`),
/// or `detail.itemGone` when the item no longer exists.
async fn with_item_conflict<T>(client: &ProfileClient<'_>, agent: Agent, id: &str, write: impl Future<Output = Result<T>>) -> Result<T> {
    let error = match write.await {
        Ok(done) => return Ok(done),
        Err(error) => error,
    };
    let Some(conflict) = profile_conflict(&error) else { return Err(error) };
    let Ok(snapshot) = client.snapshot(agent).await else { return Err(error) };
    let mut detail = Map::new();
    let message = if let Some(current) = snapshot.items.iter().find(|item| item.id == id) {
        set(&mut detail, "item", item_view(current));
        format!(
            "{} The item changed since that revision was read; it is now at revision {} (detail.item). Check your change still applies, then retry.",
            conflict.message, current.revision
        )
    } else {
        set(&mut detail, "itemGone", true);
        format!(
            "{} The item \"{}\" no longer exists under that id: get_agent_profile lists the current items.",
            conflict.message,
            clip_text(id, MAX_ECHO_CHARS)
        )
    };
    Err(ToolError::with_detail("PROFILE_CONFLICT", message, detail).into())
}

/// The pin named `name`, of a call that passed a card.
fn pin<'c>(ctx: &'c CallContext, name: &str) -> Option<&'c String> {
    ctx.approval.as_ref()?.pins.as_ref()?.get(name)
}

/// The revision a write carries: the one the card pinned, else the caller's, else the current one.
async fn write_revision(client: &ProfileClient<'_>, agent: Agent, change: &ProfileChange, index: usize, ctx: &CallContext) -> Result<String> {
    if let Some(revision) = pin(ctx, &format!("c{index}.revision")).or(change.revision.as_ref()) {
        return Ok(revision.clone());
    }
    let snapshot = client.snapshot(agent).await?;
    if !snapshot.installed {
        return Err(ToolError::new("AGENT_NOT_INSTALLED", format!("{} is not installed on this host.", CLI_LABELS[agent])).into());
    }
    match snapshot.items.into_iter().find(|entry| Some(&entry.id) == change.id.as_ref()) {
        Some(item) => Ok(item.revision),
        None => Err(ToolError::new(
            "ITEM_NOT_FOUND",
            format!("{} has no item \"{}\". get_agent_profile {{agent}} lists the items.", CLI_LABELS[agent], clip_text(change_id(change), MAX_ECHO_CHARS)),
        )
        .into()),
    }
}

/// `change.id!`: [`validate_changes`] lets no change through without the fields its action needs.
fn change_id(change: &ProfileChange) -> &str {
    change.id.as_deref().unwrap_or_default()
}

/// The draft a create sends.
fn create_draft(change: &ProfileChange, kind: ProfileItemKind, index: usize, ctx: &CallContext) -> Result<ProfileItemDraft> {
    let missing = || rt::Error::type_error(format!("change.{kind} is undefined"));
    let document = |kind: ProfileDocumentKind| {
        let doc = change.document(kind).cloned().unwrap_or_default();
        MarkdownDocumentDraft {
            name: doc.name.unwrap_or_default(),
            frontmatter: doc.frontmatter.unwrap_or_default(),
            body: doc.body.unwrap_or_default(),
        }
    };
    Ok(match kind {
        ProfileItemKind::Mcp => {
            let mcp = change.mcp.as_ref().ok_or_else(missing)?;
            let env = resolve_secrets(mcp.env.as_ref(), index, "env", ctx)?;
            let headers = resolve_secrets(mcp.headers.as_ref(), index, "headers", ctx)?;
            ProfileItemDraft::Mcp { mcp: mcp_create_draft(mcp, env.as_ref(), headers.as_ref()) }
        }
        ProfileItemKind::Skill => ProfileItemDraft::Skill { document: document(ProfileDocumentKind::Skill) },
        ProfileItemKind::Command => ProfileItemDraft::Command { document: document(ProfileDocumentKind::Command) },
        ProfileItemKind::Hook => {
            let hook = change.hook.clone().ok_or_else(missing)?;
            ProfileItemDraft::Hook {
                hook: HookDraft {
                    event: hook.event.unwrap_or_default(),
                    matcher: hook.matcher.flatten(),
                    command: hook.command.unwrap_or_default(),
                    timeout_sec: hook.timeout_sec.flatten(),
                },
            }
        }
        ProfileItemKind::Plugin => {
            let plugin = change.plugin.clone().ok_or_else(missing)?;
            ProfileItemDraft::Plugin {
                plugin: match plugin.spec {
                    Some(spec) => PluginInstallDraft::Spec { spec },
                    None => PluginInstallDraft::Marketplace { plugin: plugin.plugin.unwrap_or_default(), marketplace: plugin.marketplace.unwrap_or_default() },
                },
            }
        }
        ProfileItemKind::Marketplace => {
            let marketplace = change.marketplace.clone().ok_or_else(missing)?;
            ProfileItemDraft::Marketplace {
                marketplace: MarketplaceDraft { name: marketplace.name.filter(|name| !name.is_empty()), source: marketplace.source },
            }
        }
    })
}

/// The draft an update sends, over the item as it is now.
fn update_draft(detail: &ProfileItemDetail, change: &ProfileChange, index: usize, ctx: &CallContext) -> Result<ProfileItemDraft> {
    let kind = detail.kind();
    let labels = &PROFILE_ITEM_KIND_LABELS[kind];
    if matches!(kind, ProfileItemKind::Plugin | ProfileItemKind::Marketplace) {
        return Err(ToolError::new("KIND_NOT_SUPPORTED", format!("{} cannot be edited; delete it and create it again.", labels.many)).into());
    }
    if change_kind(change) != Some(kind) {
        return Err(invalid(format!(
            "\"{}\" is a {}: pass its changes as {kind}.",
            clip_text(change_id(change), MAX_ECHO_CHARS),
            labels.one.to_lowercase()
        )));
    }
    let nothing = || invalid("Nothing to change.");
    let document = |kind: ProfileDocumentKind, body: &str| {
        let patch = change.document(kind).cloned().unwrap_or_default();
        MarkdownDocumentDraft {
            name: patch.name.unwrap_or_else(|| detail.item().name.clone()),
            frontmatter: patch.frontmatter.unwrap_or_default(),
            body: patch.body.unwrap_or_else(|| body.to_owned()),
        }
    };
    Ok(match detail {
        ProfileItemDetail::Mcp { mcp: current, .. } => {
            let patch = change.mcp.as_ref().ok_or_else(nothing)?;
            let env = resolve_secrets(patch.env.as_ref(), index, "env", ctx)?;
            let headers = resolve_secrets(patch.headers.as_ref(), index, "headers", ctx)?;
            ProfileItemDraft::Mcp { mcp: mcp_update_draft(current, patch, env.as_ref(), headers.as_ref())? }
        }
        ProfileItemDetail::Skill { document: current, .. } => ProfileItemDraft::Skill { document: document(ProfileDocumentKind::Skill, &current.body) },
        ProfileItemDetail::Command { document: current, .. } => ProfileItemDraft::Command { document: document(ProfileDocumentKind::Command, &current.body) },
        ProfileItemDetail::Hook { hook: current, .. } => {
            let patch = change.hook.clone().ok_or_else(nothing)?;
            ProfileItemDraft::Hook {
                hook: HookDraft {
                    event: patch.event.unwrap_or_else(|| current.event.clone()),
                    matcher: patch.matcher.unwrap_or_else(|| current.matcher.clone()),
                    command: patch.command.unwrap_or_else(|| current.command.clone()),
                    timeout_sec: patch.timeout_sec.unwrap_or(current.timeout_sec),
                },
            }
        }
        ProfileItemDetail::Plugin { .. } | ProfileItemDetail::Marketplace { .. } => return Err(nothing()),
    })
}

async fn apply_change(agent: Agent, change: &ProfileChange, index: usize, ctx: &CallContext, budget: i64) -> Result<Map<String, Value>> {
    let client = profile_client(&*ctx.api);
    let id = change_id(change);
    let mut head = Map::new();
    set(&mut head, "index", index);
    set(&mut head, "action", change.action);
    let on_conflict = change.on_conflict.unwrap_or(ProfileConflictPolicy::Fail);
    match change.action {
        ProfileAction::Create => {
            let kind = change_kind(change).ok_or_else(|| rt::Error::type_error("the kind is undefined"))?;
            let draft = create_draft(change, kind, index, ctx)?;
            let res = client.create(agent, &CreateProfileItemRequest::Draft { draft, on_conflict: Some(on_conflict) }).await?;
            set(&mut head, "kind", kind);
            Ok(mutation_result(&res, head, budget))
        }
        ProfileAction::Update => {
            let detail = client.item(agent, id).await?;
            let draft = update_draft(&detail, change, index, ctx)?;
            let revision = pin(ctx, &format!("c{index}.revision")).or(change.revision.as_ref()).unwrap_or(&detail.item().revision);
            let res = with_item_conflict(&client, agent, id, client.update(agent, id, revision, draft)).await?;
            set(&mut head, "previousId", id);
            Ok(mutation_result(&res, head, budget))
        }
        ProfileAction::Enable | ProfileAction::Disable => {
            let enabled = change.action == ProfileAction::Enable;
            let revision = write_revision(&client, agent, change, index, ctx).await?;
            let res = with_item_conflict(&client, agent, id, client.set_enabled(agent, id, &revision, enabled)).await?;
            set(&mut head, "enabled", enabled);
            Ok(mutation_result(&res, head, budget))
        }
        ProfileAction::Delete => {
            let revision = write_revision(&client, agent, change, index, ctx).await?;
            let res = with_item_conflict(&client, agent, id, client.remove(agent, id, &revision)).await?;
            set(&mut head, "deleted", true);
            set(&mut head, "id", id);
            set(&mut head, "notes", notes_view(&res.notes));
            Ok(head)
        }
        ProfileAction::TrustHook => {
            let revision = write_revision(&client, agent, change, index, ctx).await?;
            let res = with_item_conflict(&client, agent, id, client.trust(agent, id, &revision)).await?;
            set(&mut head, "trusted", true);
            Ok(mutation_result(&res, head, budget))
        }
        ProfileAction::Copy => {
            let to_agent = change.to_agent.ok_or_else(|| rt::Error::type_error("change.toAgent is undefined"))?;
            let res = client.copy(agent, id, to_agent, on_conflict).await?;
            set(&mut head, "fromId", id);
            set(&mut head, "toAgent", to_agent);
            Ok(mutation_result(&res, head, budget))
        }
        ProfileAction::WriteInstructions => {
            let revision = match pin(ctx, "instructions.revision").or(change.revision.as_ref()) {
                Some(revision) => revision.clone(),
                None => client.instructions(agent).await?.info.revision,
            };
            let res = match client.write_instructions(agent, change.text.as_deref().unwrap_or_default(), &revision).await {
                Ok(res) => res,
                Err(error) => return Err(instructions_conflict(&client, agent, error).await),
            };
            set(&mut head, "written", true);
            set(&mut head, "instructions", instructions_view(&res.snapshot.instructions));
            set(&mut head, "notes", notes_view(&res.notes));
            Ok(head)
        }
        ProfileAction::ImportScan => {
            let body = client.import_git(agent, change.url.as_deref().unwrap_or_default()).await?;
            let candidates: Vec<Value> = body
                .candidates
                .iter()
                .map(|candidate| {
                    let mut row = Map::new();
                    set(&mut row, "ref", &candidate.r#ref);
                    set(&mut row, "kind", candidate.kind);
                    set(&mut row, "name", &candidate.name);
                    if let Some(description) = json::non_empty(candidate.description.as_deref()) {
                        set(&mut row, "description", clip_text(description, MAX_ROW_TEXT));
                    }
                    set(&mut row, "exists", candidate.exists);
                    Value::Object(row)
                })
                .collect();
            set(&mut head, "importId", &body.import_id);
            set(&mut head, "notes", notes_view(&body.notes));
            set(
                &mut head,
                "next",
                if candidates.is_empty() {
                    "Nothing importable was found (skills are folders with a SKILL.md; commands are .md files)."
                } else {
                    "Import with edit_agent_profile {agent, changes: [{action: \"import_pick\", importId, picks: [refs]}]} within 15 minutes; one with exists: true needs onConflict replace or keep-both."
                },
            );
            Ok(fit_rows(head, "candidates", candidates, "Candidates past the result size cap were left out.", budget))
        }
        ProfileAction::ImportPick => {
            let import = ProfileImportPicks { import_id: change.import_id.clone().unwrap_or_default(), picks: change.picks.clone().unwrap_or_default() };
            let res = client.create(agent, &CreateProfileItemRequest::Import { import, on_conflict: Some(on_conflict) }).await?;
            Ok(mutation_result(&res, head, budget))
        }
    }
}

/// A refused instruction write: a conflict names the file's fresh state (`detail.instructions`), when it can be read.
async fn instructions_conflict(client: &ProfileClient<'_>, agent: Agent, error: rt::Error) -> rt::Error {
    let Some(conflict) = profile_conflict(&error) else { return error };
    // The conflict is the answer either way.
    let info = client.instructions(agent).await.ok().map(|current| current.info);
    let now = info.as_ref().map(|info| format!("; it is now at revision {} (detail.instructions)", json::quote(&info.revision))).unwrap_or_default();
    let message = format!(
        "{} The file changed since that revision was read{now}. Re-read it (get_agent_profile {{agent, instructions: true}}), merge your change, then write again.",
        conflict.message
    );
    let detail = info.map(|info| {
        let mut detail = Map::new();
        set(&mut detail, "instructions", instructions_view(&info));
        Value::Object(detail)
    });
    ToolError { detail, ..ToolError::new("PROFILE_CONFLICT", message) }.into()
}

/// The arguments (`reason` is the executor's: it shows it on the card).
#[derive(Deserialize)]
struct EditArgs {
    agent: Agent,
    changes: Vec<ProfileChange>,
}

fn edit_agent_profile() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "edit_agent_profile".to_owned(),
        title: "Edit agent config".to_owned(),
        description: "Change an agent CLI's global config: ≤ 10 changes per call, run in order, stopping at the first failure (the error's detail.completed lists what was done). Ids and revisions come from get_agent_profile. action: create (with one of mcp, skill, command, hook, plugin, marketplace), update {id + that kind's object, only what changes}, enable/disable/delete/trust_hook (Codex) {id}, copy {id, toAgent}, write_instructions {text}, import_scan {url} → importId, candidates; import_pick {importId, picks}.".to_owned(),
        input: z::shape([
            ("agent", agent_arg()),
            ("changes", z::array(change_schema()).min(1).max(MAX_PROFILE_CHANGES)),
            ("reason", z::string().max(300).optional().describe("Why, shown on the approval card.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::AgentProfileEditing,
        tier: Tier::Admin.into(),
        // The most dangerous action deletes; a create (keep-both) is not idempotent.
        annotations: ToolAnnotations { idempotent_hint: Some(false), ..DESTRUCTIVE },
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: EditArgs, ctx: ScopeContext| {
        // Batch validation before any card (and before anything is read).
        validate_changes(args.agent, &args.changes, &ctx.caller)?;
        Ok(global_scope(true))
    };
    let run = async |args: EditArgs, ctx: CallContext| {
        let EditArgs { agent, changes } = args;
        validate_changes(agent, &changes, &ctx.caller)?;
        // What the user approved is what runs: every pin re-read before the first write. Every carded call re-verifies, a card with
        // no pins too (re-reading must still yield none).
        if let Some(approval) = &ctx.approval {
            verify_pins(&*ctx.api, agent, &changes, approval.pins.as_ref().unwrap_or(&IndexMap::new())).await?;
        }
        let budget = PROFILE_RESULT_BUDGET / changes.len().max(1) as i64;
        let mut results: Vec<Map<String, Value>> = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            match apply_change(agent, change, index, &ctx, budget).await {
                Ok(result) => results.push(result),
                Err(error) => {
                    let Some(refused) = error.downcast_ref::<ToolError>() else { return Err(error) };
                    let done = if results.is_empty() {
                        " Nothing was changed.".to_owned()
                    } else {
                        format!(" Changes 1–{} were made (detail.completed).", results.len())
                    };
                    let mut detail = Map::new();
                    set(&mut detail, "failedIndex", index);
                    set(&mut detail, "completed", &results);
                    if let Some(cause) = &refused.detail {
                        set(&mut detail, "cause", cause);
                    }
                    let message = format!("changes[{index}] ({}): {}{done}", change.action, refused.message);
                    return Err(ToolError::with_detail(refused.code.as_str(), message, detail).into());
                }
            }
        }
        let mut answer = Map::new();
        set(&mut answer, "agent", agent);
        set(&mut answer, "changed", results.len());
        set(&mut answer, "results", results);
        if let Some(approval) = &ctx.approval {
            let mut outcome = Map::new();
            set(&mut outcome, "outcome", approval.outcome);
            set(&mut answer, "approval", outcome);
        }
        Ok(answer)
    };
    define_tool(
        OrquesterTool::new(spec, scope, run)
            .with_chat_note("MCP env/header secrets: pass {ask: true}; the user types the value in the approval card, never in chat.")
            .with_external_note("MCP env/header values are write-only and never returned.")
            .with_admin_family(AdminFamily::AgentProfile)
            .with_approval(async |args: EditArgs, ctx| edit_preview(args.agent, &args.changes, &ctx).await),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_agent_profile(), edit_agent_profile()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn agent_profile_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "agent_profile_test.rs"]
mod agent_profile_test;
