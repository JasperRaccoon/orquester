//! Port of apps/daemon/src/agent-profile/routes.ts
//!
//! Agent profile: the REST surface (spec §8), every path in `agent_profile_routes`. Registered on BOTH transports (the unix socket and the
//! HTTP app, whose global bearer hook gates `/api/*`).
//!
//! Every request is parsed by hand into the exact wire shape before the service sees it: a malformed one is 400 `INVALID_REQUEST` naming the
//! field. Every refusal is `{error: {code, message}}`: an `AgentProfileError` answers its own status and code; anything else is logged and
//! answered 500 `AGENT_PROFILE_ERROR` with a generic message. No message ever quotes a secret value (an MCP env/header value, a git URL that
//! may carry a token), and a body Fastify cannot parse is refused without quoting it.
//!
//! `POST …/imports/upload?name=` takes the file as a raw `application/octet-stream` body, in its own encapsulated scope: every refusal that
//! can be decided before the body is read is answered with `Connection: close` before a byte is read; the body streams to a temp file under
//! `agent_profile_imports_dir(appdir)`, capped at `MAX_UPLOAD_BYTES`. The temp file is the ROUTE's: it is deleted as soon as `scan_upload`
//! returns or fails; the import seam copies or extracts what it keeps during the scan.
use super::service::{AgentProfileService, ImportDetailOrder};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENTS, AgentProfileAgentId, AgentProfileErrorBody, AgentProfileErrorCode, AgentProfileErrorDetail, AgentProfileOverviewResponse,
    AgentProfileSnapshot, HookDraft, MAX_UPLOAD_BYTES, MarkdownDocumentDraft, MarketplaceDraft, MarketplacePluginEntry, MarketplacePluginsResponse,
    MarketplaceSource, McpServerDraft, McpTransport, PROFILE_ITEM_KINDS, PluginInstallDraft, ProfileConflictPolicy, ProfileCopyPreviewResponse,
    ProfileCopyableKind, ProfileImportDetailResponse, ProfileImportPicks, ProfileImportScanResponse, ProfileInstructionsResponse, ProfileItemDetail,
    ProfileItemDraft, ProfileItemFilesResponse, ProfileItemKind, ProfileKeepBothNameResponse, ProfileMutationResponse, ProfilePluginPreviewResponse,
    ProfileTakenNames, SecretEntryDraft, agent_profile_preview_routes, agent_profile_routes,
};
use orq_root_5::upload_stream::{
    accept_raw_body, declared_length_exceeds_cap, discard_upload, is_upload_too_large, receive_upload, upload_temp_path,
};
use rt::fs::MkdirOptions;
use rt::json::{Map, Value};
use rt::str16;
use serde::Serialize;
use std::collections::HashSet;
use std::rc::Rc;

/// TS `Pick<AgentProfileService, …>`: what the routes call. Each method is the [`AgentProfileService`] one of its name; tests put a fake here.
#[async_trait(?Send)]
pub trait AgentProfileRouteService {
    /// See [`AgentProfileService::overview`].
    async fn overview(&self) -> rt::Result<AgentProfileOverviewResponse>;
    /// See [`AgentProfileService::snapshot`].
    async fn snapshot(&self, agent: AgentProfileAgentId) -> rt::Result<AgentProfileSnapshot>;
    /// See [`AgentProfileService::read_item`].
    async fn read_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemDetail>;
    /// See [`AgentProfileService::create`].
    async fn create(
        &self,
        agent: AgentProfileAgentId,
        draft: ProfileItemDraft,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::create_from_import`].
    async fn create_from_import(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        picks: &[String],
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::update`].
    async fn update(&self, agent: AgentProfileAgentId, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::set_enabled`].
    async fn set_enabled(&self, agent: AgentProfileAgentId, id: &str, revision: &str, enabled: bool) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::remove`].
    async fn remove(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::trust`].
    async fn trust(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::copy`].
    async fn copy(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::read_instructions`].
    async fn read_instructions(&self, agent: AgentProfileAgentId) -> rt::Result<ProfileInstructionsResponse>;
    /// See [`AgentProfileService::write_instructions`].
    async fn write_instructions(&self, agent: AgentProfileAgentId, text: &str, revision: &str) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::migrate_legacy_instructions`].
    async fn migrate_legacy_instructions(&self, agent: AgentProfileAgentId, revision: &str) -> rt::Result<ProfileMutationResponse>;
    /// See [`AgentProfileService::scan_git`].
    async fn scan_git(&self, agent: AgentProfileAgentId, url: &str) -> rt::Result<ProfileImportScanResponse>;
    /// See [`AgentProfileService::scan_upload`].
    async fn scan_upload(&self, agent: AgentProfileAgentId, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse>;
    /// See [`AgentProfileService::assert_can_scan_upload`].
    fn assert_can_scan_upload(&self, agent: AgentProfileAgentId) -> rt::Result<()>;
    /// See [`AgentProfileService::list_marketplace_plugins`].
    async fn list_marketplace_plugins(&self, agent: AgentProfileAgentId, marketplace: &str) -> rt::Result<Vec<MarketplacePluginEntry>>;
}

/// TS's `Partial<Pick<AgentProfileService, …>>`: the approval-card reads (unified MCP design 2026-10-15 §7.1).
#[async_trait(?Send)]
pub trait AgentProfilePreviewReads {
    /// See [`AgentProfileService::item_files`].
    async fn item_files(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemFilesResponse>;
    /// See [`AgentProfileService::import_detail`].
    async fn import_detail(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        on_conflict: ProfileConflictPolicy,
        order: ImportDetailOrder,
    ) -> rt::Result<ProfileImportDetailResponse>;
    /// See [`AgentProfileService::plugin_preview`].
    async fn plugin_preview(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<ProfilePluginPreviewResponse>;
    /// See [`AgentProfileService::keep_both_name`].
    async fn keep_both_name(
        &self,
        agent: AgentProfileAgentId,
        kind: ProfileCopyableKind,
        name: &str,
        also_taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<String>;
    /// See [`AgentProfileService::copy_preview`].
    async fn copy_preview(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
        taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<ProfileCopyPreviewResponse>;
}

/// What [`register_agent_profile_routes`] needs.
#[derive(Clone)]
pub struct AgentProfileRouteDeps {
    pub service: Rc<dyn AgentProfileRouteService>,
    /// The approval-card reads (in TS, optional methods of `service`); their routes answer 503 without them.
    pub previews: Option<Rc<dyn AgentProfilePreviewReads>>,
    /// `agent_profile_imports_dir(appdir)`: where an upload is streamed before its scan.
    pub imports_dir: String,
}
impl AgentProfileRouteDeps {
    /// The daemon's own: `service` answers everything.
    pub fn new(service: Rc<AgentProfileService>, imports_dir: impl Into<String>) -> Self {
        Self { service: service.clone(), previews: Some(service), imports_dir: imports_dir.into() }
    }
}

/// A JSON body carrying a skill, a command or an instruction file: room for large markdown.
const AGENT_PROFILE_BODY_LIMIT: i64 = 4 * 1024 * 1024;

const TEXT_MAX: usize = AGENT_PROFILE_BODY_LIMIT as usize;
const NAME_MAX: usize = 256;
const ID_MAX: usize = 1024;
const URL_MAX: usize = 4096;
const LIST_MAX: usize = 500;

/// A fastify route pattern, derived from the shared builders so they cannot drift: `/api/agent-profile/claude/items/ID` →
/// `/api/agent-profile/:agent/items/:id`.
fn pattern(path: impl AsRef<str>) -> String {
    rt::re!(r"^\/api\/agent-profile\/claude(?=\/|$)")
        .replace(path.as_ref(), "/api/agent-profile/:agent")
        .replacen("/items/ID", "/items/:id", 1)
        .replacen("/marketplaces/NAME", "/marketplaces/:name", 1)
        .replacen("/imports/IMPORT", "/imports/:importId", 1)
        .replacen("/plugins/PLUGIN", "/plugins/:plugin", 1)
}

/// Registers every agent-profile route on `app`, in a scope of its own.
pub fn register_agent_profile_routes(app: &Fastify, deps: AgentProfileRouteDeps) {
    app.register(move |scope| async move {
        register_scope(&scope, &deps);
        Ok(())
    });
}

fn register_scope(scope: &Fastify, deps: &AgentProfileRouteDeps) {
    use AgentProfileAgentId::Claude;
    use agent_profile_preview_routes as preview;
    use agent_profile_routes as routes;

    // Framework refusals (a body that is not JSON, over the limit, a media type with no parser) in this module's shape, never quoting the body.
    scope.set_error_handler(|error, request, reply| async move { send_error(&request, &reply, &error) });

    /// A handler: `$service` is a clone of `$source` for each request; the block answers a `rt::Result<impl Serialize>`.
    macro_rules! run {
        ($source:expr, |$service:ident, $request:ident| $handler:expr) => {
            run!($source, 200, |$service, $request| $handler)
        };
        ($source:expr, $status:literal, |$service:ident, $request:ident| $handler:expr) => {{
            let source = $source.clone();
            move |$request: Request, reply: Reply| {
                let $service = source.clone();
                async move {
                    let result = async { $handler }.await;
                    run(&$request, &reply, result, $status)
                }
            }
        }};
    }
    let service = &deps.service;
    let large = || RouteOptions::body_limit(AGENT_PROFILE_BODY_LIMIT);

    scope.get(routes::OVERVIEW, run!(service, |service, request| service.overview().await));

    scope.get(&pattern(routes::snapshot(Claude)), run!(service, |service, request| service.snapshot(agent_param(&request)?).await));

    scope.get(
        &pattern(routes::item(Claude, "ID")),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            service.read_item(agent, id_param(&request)?).await
        }),
    );

    scope.post_with(
        &pattern(routes::items(Claude)),
        large(),
        run!(service, 201, |service, request| {
            let agent = agent_param(&request)?;
            match parse_create_body(&object_body(&request)?)? {
                CreateBody::Draft { draft, on_conflict } => service.create(agent, draft, on_conflict).await,
                CreateBody::Import { import, on_conflict } => service.create_from_import(agent, &import.import_id, &import.picks, on_conflict).await,
            }
        }),
    );

    scope.put_with(
        &pattern(routes::item(Claude, "ID")),
        large(),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let id = id_param(&request)?;
            let body = object_body(&request)?;
            let revision = revision_field(body.get("revision"), "revision")?;
            let draft = parse_draft(body.get("draft"), "draft")?;
            service.update(agent, id, revision, draft).await
        }),
    );

    scope.delete(
        &pattern(routes::item(Claude, "ID")),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let id = id_param(&request)?;
            let query = request.query().to_value();
            let revision = revision_field(query.get("revision"), "revision query parameter")?;
            service.remove(agent, id, revision).await
        }),
    );

    scope.post(
        &pattern(routes::item_enabled(Claude, "ID")),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let id = id_param(&request)?;
            let body = object_body(&request)?;
            let revision = revision_field(body.get("revision"), "revision")?;
            let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else { return Err(invalid("enabled must be true or false.")) };
            service.set_enabled(agent, id, revision, enabled).await
        }),
    );

    scope.post(
        &pattern(routes::item_trust(Claude, "ID")),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let id = id_param(&request)?;
            let body = object_body(&request)?;
            service.trust(agent, id, revision_field(body.get("revision"), "revision")?).await
        }),
    );

    scope.post(
        &pattern(routes::item_copy(Claude, "ID")),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let id = id_param(&request)?;
            let body = object_body(&request)?;
            let Some(to_agent) = agent_id(body.get("toAgent")) else {
                return Err(invalid(format!("toAgent must be one of {}.", join(AGENT_PROFILE_AGENTS))));
            };
            service.copy(agent, id, to_agent, conflict_policy(body.get("onConflict"))?).await
        }),
    );

    scope.get(&pattern(routes::instructions(Claude)), run!(service, |service, request| service.read_instructions(agent_param(&request)?).await));

    scope.put_with(
        &pattern(routes::instructions(Claude)),
        large(),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let body = object_body(&request)?;
            let text = string_field(body.get("text"), "text", StringRule { allow_empty: true, multiline: true, ..StringRule::max(TEXT_MAX) })?;
            // `""` is a real value here: "the file must not exist yet".
            let revision = string_field(body.get("revision"), "revision", StringRule { allow_empty: true, ..StringRule::max(ID_MAX) })?;
            service.write_instructions(agent, text, revision).await
        }),
    );

    scope.post(
        &pattern(routes::instructions_migrate_legacy(Claude)),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let body = object_body(&request)?;
            let revision = string_field(body.get("revision"), "revision", StringRule { allow_empty: true, ..StringRule::max(ID_MAX) })?;
            service.migrate_legacy_instructions(agent, revision).await
        }),
    );

    scope.post(
        &pattern(routes::import_git(Claude)),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let body = object_body(&request)?;
            // The URL may carry a token: validated for shape only and never quoted back.
            let url = body.get("url").and_then(Value::as_str).filter(|url| !str16::trim(url).is_empty()).ok_or_else(|| invalid("url is required."))?;
            if str16::len(url) > URL_MAX {
                return Err(invalid(format!("url is longer than {URL_MAX} characters.")));
            }
            service.scan_git(agent, str16::trim(url)).await
        }),
    );

    scope.get(
        &pattern(routes::marketplace_plugins(Claude, "NAME")),
        run!(service, |service, request| {
            let agent = agent_param(&request)?;
            let name = param(&request, "name", "marketplace name", NAME_MAX)?;
            Ok(MarketplacePluginsResponse { plugins: service.list_marketplace_plugins(agent, name).await? })
        }),
    );

    // The approval-card reads (unified MCP design 2026-10-15 §7.1): whole files with hashes.
    let previews = &deps.previews;
    let unavailable = || AgentProfileError::new(503, AgentProfileErrorCode::AgentProfileError, "This read is not available.");
    scope.get(
        &pattern(preview::item_files(Claude, "ID")),
        run!(previews, |previews, request| {
            let previews = previews.ok_or_else(unavailable)?;
            let agent = agent_param(&request)?;
            previews.item_files(agent, id_param(&request)?).await
        }),
    );

    scope.get(
        &pattern(preview::import_detail(Claude, "IMPORT")),
        run!(previews, |previews, request| {
            let previews = previews.ok_or_else(unavailable)?;
            let query = request.query().to_value();
            let import_id = param(&request, "importId", "importId", ID_MAX)?;
            let on_conflict = conflict_policy(query.get("onConflict"))?;
            let picks = query.get("picks").map(|picks| json_string_list(Some(picks), "picks")).transpose()?;
            let agent = agent_param(&request)?;
            let taken = query.get("taken").map(taken_names).transpose()?;
            previews.import_detail(agent, import_id, on_conflict, ImportDetailOrder { picks, taken }).await
        }),
    );

    scope.get(
        &pattern(preview::keep_both_name(Claude)),
        run!(previews, |previews, request| {
            let previews = previews.ok_or_else(unavailable)?;
            let query = request.query().to_value();
            let kind = query.get("kind").and_then(Value::as_str).and_then(ProfileCopyableKind::from_name);
            let kind = kind.ok_or_else(|| invalid("kind must be mcp, skill or command."))?;
            let name = string_field(query.get("name"), "name", StringRule::max(NAME_MAX))?;
            let taken = query.get("taken").map(taken_names).transpose()?;
            let agent = agent_param(&request)?;
            Ok(ProfileKeepBothNameResponse { name: previews.keep_both_name(agent, kind, name, taken.as_ref()).await? })
        }),
    );

    scope.get(
        &pattern(preview::copy_preview(Claude, "ID")),
        run!(previews, |previews, request| {
            let previews = previews.ok_or_else(unavailable)?;
            let query = request.query().to_value();
            let to_agent = agent_id(query.get("toAgent")).ok_or_else(|| invalid("toAgent must be an agent."))?;
            let on_conflict = conflict_policy(query.get("onConflict"))?;
            let taken = query.get("taken").map(taken_names).transpose()?;
            let agent = agent_param(&request)?;
            previews.copy_preview(agent, id_param(&request)?, to_agent, on_conflict, taken.as_ref()).await
        }),
    );

    scope.get(
        &pattern(preview::plugin_preview(Claude, "NAME", "PLUGIN")),
        run!(previews, |previews, request| {
            let previews = previews.ok_or_else(unavailable)?;
            let name = param(&request, "name", "marketplace name", NAME_MAX)?;
            let plugin = param(&request, "plugin", "plugin name", NAME_MAX)?;
            previews.plugin_preview(agent_param(&request)?, name, plugin).await
        }),
    );

    // The upload, in its own scope: only it accepts a raw octet-stream body.
    let deps = deps.clone();
    scope.register(move |upload| async move {
        accept_raw_body(&upload);
        upload.post(&pattern(routes::import_upload(Claude)), move |request, reply| {
            let deps = deps.clone();
            async move { import_upload(&deps, &request, &reply).await }
        });
        Ok(())
    });
}

async fn import_upload(deps: &AgentProfileRouteDeps, request: &Request, reply: &Reply) -> rt::Result<Payload> {
    let accepted = || -> rt::Result<(AgentProfileAgentId, String)> {
        let agent = agent_param(request)?;
        let name = upload_name(request.query().to_value().get("name"))?;
        if !is_octet_stream(request.header("content-type").as_deref()) {
            return Err(AgentProfileError::new(415, AgentProfileErrorCode::InvalidRequest, "Send the file as an application/octet-stream body.").into());
        }
        deps.service.assert_can_scan_upload(agent)?;
        if declared_length_exceeds_cap(&request.headers()) {
            return Err(profile_errors::upload_too_large(MAX_UPLOAD_BYTES).into());
        }
        Ok((agent, name))
    };
    let (agent, name) = match accepted() {
        Ok(accepted) => accepted,
        Err(error) => return refuse_unread(request, reply, &error),
    };

    if let Err(error) = rt::fs::mkdir(&deps.imports_dir, MkdirOptions { recursive: true, mode: 0o700 }).await {
        return send_error(request, reply, &error);
    }
    let tmp = upload_temp_path(&deps.imports_dir);
    if let Err(error) = receive_upload(request.raw(), &tmp, Some(0o600)).await {
        // `receive_upload` already removed the partial file; the body may be partly unread.
        let error = if is_upload_too_large(&error) { profile_errors::upload_too_large(MAX_UPLOAD_BYTES).into() } else { error };
        return refuse_unread(request, reply, &error);
    }
    let scanned = deps.service.scan_upload(agent, &name, &tmp).await;
    // Deleted BEFORE any answer is sent: a client acting on it never finds the temp file.
    discard_upload(&tmp).await;
    match scanned {
        Ok(scan) => Ok(Payload::json(&scan)),
        Err(error) => send_error(request, reply, &error),
    }
}

// --- Responses ---

fn run<T: Serialize>(request: &Request, reply: &Reply, result: rt::Result<T>, status: i64) -> rt::Result<Payload> {
    result.and_then(|result| reply.code(status).send_json(&result)).or_else(|error| send_error(request, reply, &error))
}

/// Maps any error to `{error: {code, message}}`; the real text of an unexpected one goes to the log only.
fn send_error(request: &Request, reply: &Reply, error: &rt::Error) -> rt::Result<Payload> {
    let answer = |status: i64, code: AgentProfileErrorCode, message: &str| {
        reply.code(status).send_json(&AgentProfileErrorBody { error: AgentProfileErrorDetail { code, message: message.to_owned() } })
    };
    if let Some(error) = error.downcast_ref::<AgentProfileError>() {
        return answer(error.status, error.code, &error.message);
    }
    let framework_code = error.code();
    let status_code = error.prop("statusCode").and_then(Value::as_f64);
    if framework_code == Some("FST_ERR_CTP_BODY_TOO_LARGE") || status_code == Some(413.0) {
        let limit = AGENT_PROFILE_BODY_LIMIT / 1024 / 1024;
        return answer(413, AgentProfileErrorCode::InvalidRequest, &format!("The request body is larger than {limit} MiB."));
    }
    if framework_code == Some("FST_ERR_CTP_INVALID_MEDIA_TYPE") || status_code == Some(415.0) {
        return answer(415, AgentProfileErrorCode::InvalidRequest, "Send the request body as application/json.");
    }
    if status_code.is_some_and(|status| (400.0..500.0).contains(&status)) {
        // A body fastify could not parse. Its message can quote the body: never echo it.
        return answer(400, AgentProfileErrorCode::InvalidRequest, "The request body is not valid JSON.");
    }
    request.log().error_with(error, "agent profile route failed");
    answer(500, AgentProfileErrorCode::AgentProfileError, "The agent config request failed; see the daemon log.")
}

/// A refusal while the upload body may still be unread: `Connection: close` (see `refuse_upload`).
fn refuse_unread(request: &Request, reply: &Reply, error: &rt::Error) -> rt::Result<Payload> {
    reply.header("connection", "close");
    send_error(request, reply, error)
}

// --- Parsing ---
// A value is an `Option<&Value>`: `None` is TS's `undefined`.

type Record = Map<String, Value>;

fn invalid(message: impl Into<String>) -> rt::Error {
    profile_errors::invalid(message).into()
}

fn join<T: ToString>(names: &[T]) -> String {
    names.iter().map(T::to_string).collect::<Vec<_>>().join(", ")
}

fn record<'v>(value: Option<&'v Value>, field: &str) -> rt::Result<&'v Record> {
    value.and_then(Value::as_object).ok_or_else(|| invalid(format!("{field} must be an object.")))
}

fn object_body(request: &Request) -> rt::Result<Record> {
    match request.body_value() {
        Some(Value::Object(body)) => Ok(body),
        _ => Err(invalid("The request body must be a JSON object.")),
    }
}

fn agent_id(value: Option<&Value>) -> Option<AgentProfileAgentId> {
    AgentProfileAgentId::from_name(value?.as_str()?)
}

fn agent_param(request: &Request) -> rt::Result<AgentProfileAgentId> {
    let agent = request.param("agent");
    AgentProfileAgentId::from_name(agent).ok_or_else(|| {
        let shown = if str16::len(agent) > 40 { format!("{}…", str16::slice(agent, 0, 40)) } else { agent.to_owned() };
        profile_errors::unknown_agent(&shown).into()
    })
}

fn id_param(request: &Request) -> rt::Result<&str> {
    param(request, "id", "item id", ID_MAX)
}

/// A path parameter, checked as [`string_field`] checks a field.
fn param<'r>(request: &'r Request, name: &str, field: &str, max: usize) -> rt::Result<&'r str> {
    let value = request.param(name);
    check_string(value, field, StringRule::max(max))?;
    Ok(value)
}

/// `stringField`'s options.
#[derive(Clone, Copy)]
struct StringRule {
    allow_empty: bool,
    max: usize,
    multiline: bool,
}
impl Default for StringRule {
    fn default() -> Self {
        Self::max(NAME_MAX)
    }
}
impl StringRule {
    const fn max(max: usize) -> Self {
        Self { allow_empty: false, max, multiline: false }
    }
}

fn check_string(value: &str, field: &str, rule: StringRule) -> rt::Result<()> {
    if !rule.allow_empty && str16::trim(value).is_empty() {
        return Err(invalid(format!("{field} is required.")));
    }
    if str16::len(value) > rule.max {
        return Err(invalid(format!("{field} is longer than {} characters.", rule.max)));
    }
    if !rule.multiline && value.contains(|c: char| c.is_ascii_control()) {
        return Err(invalid(format!("{field} must not contain control characters.")));
    }
    Ok(())
}

fn string_field<'v>(value: Option<&'v Value>, field: &str, rule: StringRule) -> rt::Result<&'v str> {
    let value = value.and_then(Value::as_str).ok_or_else(|| invalid(format!("{field} must be a string.")))?;
    check_string(value, field, rule)?;
    Ok(value)
}

fn owned_string(value: Option<&Value>, field: &str, rule: StringRule) -> rt::Result<String> {
    string_field(value, field, rule).map(str::to_owned)
}

fn optional_string(value: Option<&Value>, field: &str, rule: StringRule) -> rt::Result<Option<String>> {
    value.map(|value| owned_string(Some(value), field, rule)).transpose()
}

/// An item revision: required and non-empty (every listed item has one).
fn revision_field<'v>(value: Option<&'v Value>, field: &str) -> rt::Result<&'v str> {
    let value = value.filter(|value| !value.is_null()).ok_or_else(|| invalid(format!("{field} is required.")))?;
    string_field(Some(value), field, StringRule::max(ID_MAX))
}

/// The JSON in a query parameter; `None` when it is not one string holding JSON.
fn json_param(value: Option<&Value>) -> Option<Value> {
    rt::json::parse(value?.as_str()?).ok()
}

fn checked_string_list(parsed: Option<&Value>, field: &str) -> rt::Result<Vec<String>> {
    let entry = |entry: &Value| entry.as_str().filter(|text| str16::len(text) <= URL_MAX).map(str::to_owned);
    let list = parsed.and_then(Value::as_array).filter(|list| list.len() <= LIST_MAX);
    list.and_then(|list| list.iter().map(entry).collect()).ok_or_else(|| invalid(format!("{field} must be a JSON list of strings.")))
}

/// A JSON-encoded list of strings in a query parameter (bounded).
fn json_string_list(value: Option<&Value>, field: &str) -> rt::Result<Vec<String>> {
    checked_string_list(json_param(value).as_ref(), field)
}

/// `taken`: JSON `{mcp?: [...], skill?: [...], command?: [...]}` ([`ProfileTakenNames`]).
fn taken_names(value: &Value) -> rt::Result<ProfileTakenNames> {
    let Some(Value::Object(parsed)) = json_param(Some(value)) else { return Err(invalid("taken must be a JSON object of name lists.")) };
    let mut out = ProfileTakenNames::new();
    for (kind, names) in &parsed {
        let kind = ProfileCopyableKind::from_name(kind).ok_or_else(|| invalid("taken lists mcp, skill or command names."))?;
        out.insert(kind, checked_string_list(Some(names), &format!("taken.{kind}"))?);
    }
    Ok(out)
}

/// Absent: `Fail`.
fn conflict_policy(value: Option<&Value>) -> rt::Result<ProfileConflictPolicy> {
    let Some(value) = value else { return Ok(ProfileConflictPolicy::Fail) };
    let policy = value.as_str().and_then(ProfileConflictPolicy::from_name);
    policy.ok_or_else(|| invalid(format!("onConflict must be one of {}.", join(ProfileConflictPolicy::ALL))))
}

/// `stringList`; `rule` is its entries' (`allow_empty`: the list may be empty too).
fn string_list(value: Option<&Value>, field: &str, rule: StringRule) -> rt::Result<Vec<String>> {
    let list = value.and_then(Value::as_array).ok_or_else(|| invalid(format!("{field} must be an array of strings.")))?;
    if !rule.allow_empty && list.is_empty() {
        return Err(invalid(format!("{field} must not be empty.")));
    }
    if list.len() > LIST_MAX {
        return Err(invalid(format!("{field} has more than {LIST_MAX} entries.")));
    }
    list.iter().enumerate().map(|(index, entry)| owned_string(Some(entry), &format!("{field}[{index}]"), rule)).collect()
}

fn upload_name(value: Option<&Value>) -> rt::Result<String> {
    let name = owned_string(value, "name query parameter", StringRule::max(NAME_MAX))?;
    if name.contains(['\\', '/']) || name == "." || name == ".." {
        return Err(invalid("name must be a file name, not a path."));
    }
    Ok(name)
}

fn is_octet_stream(content_type: Option<&str>) -> bool {
    let kind = content_type.unwrap_or("").split(';').next().unwrap_or("");
    str16::trim(kind).to_lowercase() == "application/octet-stream"
}

enum CreateBody {
    Draft { draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy },
    Import { import: ProfileImportPicks, on_conflict: ProfileConflictPolicy },
}

fn parse_create_body(body: &Record) -> rt::Result<CreateBody> {
    let (draft, import) = (body.get("draft"), body.get("import"));
    if draft.is_some() == import.is_some() {
        return Err(invalid("Send exactly one of draft or import."));
    }
    let on_conflict = conflict_policy(body.get("onConflict"))?;
    if draft.is_some() {
        return Ok(CreateBody::Draft { draft: parse_draft(draft, "draft")?, on_conflict });
    }
    let import = record(import, "import")?;
    let import_id = owned_string(import.get("importId"), "import.importId", StringRule::max(ID_MAX))?;
    let picks = string_list(import.get("picks"), "import.picks", StringRule::max(URL_MAX))?;
    Ok(CreateBody::Import { import: ProfileImportPicks { import_id, picks }, on_conflict })
}

/// A [`ProfileItemDraft`] with only its known fields, each checked.
fn parse_draft(raw: Option<&Value>, field: &str) -> rt::Result<ProfileItemDraft> {
    let raw = record(raw, field)?;
    let document = || parse_document_draft(raw.get("document"), &format!("{field}.document"));
    match raw.get("kind").and_then(Value::as_str).and_then(ProfileItemKind::from_name) {
        Some(ProfileItemKind::Mcp) => Ok(ProfileItemDraft::Mcp { mcp: parse_mcp_draft(raw.get("mcp"), &format!("{field}.mcp"))? }),
        Some(ProfileItemKind::Skill) => Ok(ProfileItemDraft::Skill { document: document()? }),
        Some(ProfileItemKind::Command) => Ok(ProfileItemDraft::Command { document: document()? }),
        Some(ProfileItemKind::Hook) => Ok(ProfileItemDraft::Hook { hook: parse_hook_draft(raw.get("hook"), &format!("{field}.hook"))? }),
        Some(ProfileItemKind::Plugin) => {
            Ok(ProfileItemDraft::Plugin { plugin: parse_plugin_draft(raw.get("plugin"), &format!("{field}.plugin"))? })
        }
        Some(ProfileItemKind::Marketplace) => {
            let marketplace = parse_marketplace_draft(raw.get("marketplace"), &format!("{field}.marketplace"))?;
            Ok(ProfileItemDraft::Marketplace { marketplace })
        }
        None => Err(invalid(format!("{field}.kind must be one of {}.", join(PROFILE_ITEM_KINDS)))),
    }
}

fn parse_mcp_draft(raw: Option<&Value>, field: &str) -> rt::Result<McpServerDraft> {
    let raw = record(raw, field)?;
    let name = owned_string(raw.get("name"), &format!("{field}.name"), StringRule::default())?;
    let Some(transport) = raw.get("transport").and_then(Value::as_str).and_then(McpTransport::from_name) else {
        return Err(invalid(format!("{field}.transport must be one of {}.", join(McpTransport::ALL))));
    };
    let mut draft = McpServerDraft { name, transport, ..Default::default() };
    let only_for = |keys: &[&str], transports: &str| match keys.iter().find(|key| raw.contains_key(**key)) {
        Some(key) => Err(invalid(format!("{field}.{key} is only for {transports} servers."))),
        None => Ok(()),
    };
    if transport == McpTransport::Stdio {
        only_for(&["url", "headers"], "http and sse")?;
        draft.command = Some(owned_string(raw.get("command"), &format!("{field}.command"), StringRule::max(URL_MAX))?);
        if let Some(args) = raw.get("args") {
            let rule = StringRule { allow_empty: true, multiline: true, ..StringRule::max(URL_MAX) };
            draft.args = Some(string_list(Some(args), &format!("{field}.args"), rule)?);
        }
        draft.cwd = optional_string(raw.get("cwd"), &format!("{field}.cwd"), StringRule::max(URL_MAX))?;
        draft.env = raw.get("env").map(|env| parse_secret_entries(env, &format!("{field}.env"))).transpose()?;
    } else {
        only_for(&["command", "args", "cwd", "env"], "stdio")?;
        draft.url = Some(owned_string(raw.get("url"), &format!("{field}.url"), StringRule::max(URL_MAX))?);
        draft.headers = raw.get("headers").map(|headers| parse_secret_entries(headers, &format!("{field}.headers"))).transpose()?;
    }
    if let Some(advanced) = raw.get("advanced") {
        draft.advanced = Some(record(Some(advanced), &format!("{field}.advanced"))?.clone());
    }
    Ok(draft)
}

/// `{key, value}` (set or replace) or `{key, keep: true}` (unchanged); an absent key is removed (spec §8). Messages name the key and the
/// index, NEVER the value.
fn parse_secret_entries(raw: &Value, field: &str) -> rt::Result<Vec<SecretEntryDraft>> {
    let list = raw.as_array().ok_or_else(|| invalid(format!("{field} must be an array of {{key, value}} or {{key, keep: true}}.")))?;
    if list.len() > LIST_MAX {
        return Err(invalid(format!("{field} has more than {LIST_MAX} entries.")));
    }
    let mut seen = HashSet::new();
    let parse = |(index, entry): (usize, &Value)| {
        let at = format!("{field}[{index}]");
        let entry = entry.as_object().ok_or_else(|| invalid(format!("{at} must be {{key, value}} or {{key, keep: true}}.")))?;
        let key = owned_string(entry.get("key"), &format!("{at}.key"), StringRule::default())?;
        if !seen.insert(key.clone()) {
            return Err(invalid(format!("{field} names the key \"{key}\" twice.")));
        }
        let keep = entry.get("keep");
        if let Some(value) = entry.get("value") {
            if keep.is_some() {
                return Err(invalid(format!("{at} must carry either value or keep, not both.")));
            }
            let value = value.as_str().ok_or_else(|| invalid(format!("{at}.value must be a string.")))?;
            if str16::len(value) > URL_MAX * 4 {
                return Err(invalid(format!("{at}.value is too long.")));
            }
            return Ok(SecretEntryDraft::Value { key, value: value.to_owned() });
        }
        if keep != Some(&Value::Bool(true)) {
            return Err(invalid(format!("{at} must carry a value or keep: true.")));
        }
        Ok(SecretEntryDraft::Keep { key, keep: true })
    };
    list.iter().enumerate().map(parse).collect()
}

fn parse_document_draft(raw: Option<&Value>, field: &str) -> rt::Result<MarkdownDocumentDraft> {
    let raw = record(raw, field)?;
    let name = owned_string(raw.get("name"), &format!("{field}.name"), StringRule::default())?;
    let frontmatter = match raw.get("frontmatter") {
        None => Record::new(),
        frontmatter => record(frontmatter, &format!("{field}.frontmatter"))?.clone(),
    };
    let rule = StringRule { allow_empty: true, multiline: true, ..StringRule::max(TEXT_MAX) };
    Ok(MarkdownDocumentDraft { name, frontmatter, body: owned_string(raw.get("body"), &format!("{field}.body"), rule)? })
}

fn parse_hook_draft(raw: Option<&Value>, field: &str) -> rt::Result<HookDraft> {
    let raw = record(raw, field)?;
    let event = owned_string(raw.get("event"), &format!("{field}.event"), StringRule::default())?;
    let rule = StringRule { multiline: true, ..StringRule::max(TEXT_MAX) };
    let command = owned_string(raw.get("command"), &format!("{field}.command"), rule)?;
    let rule = StringRule { allow_empty: true, ..StringRule::max(URL_MAX) };
    let matcher = optional_string(raw.get("matcher"), &format!("{field}.matcher"), rule)?;
    let timeout_sec = match raw.get("timeoutSec") {
        None => None,
        Some(value) => {
            let seconds = value.as_f64().filter(|seconds| seconds.is_finite() && *seconds > 0.0);
            Some(seconds.ok_or_else(|| invalid(format!("{field}.timeoutSec must be a positive number of seconds.")))?)
        }
    };
    Ok(HookDraft { event, matcher, command, timeout_sec })
}

fn parse_plugin_draft(raw: Option<&Value>, field: &str) -> rt::Result<PluginInstallDraft> {
    let raw = record(raw, field)?;
    let (spec, plugin, marketplace) = (raw.get("spec"), raw.get("plugin"), raw.get("marketplace"));
    if spec.is_some() == (plugin.is_some() || marketplace.is_some()) {
        return Err(invalid(format!("{field} must be {{plugin, marketplace}} or {{spec}}.")));
    }
    if spec.is_some() {
        return Ok(PluginInstallDraft::Spec { spec: owned_string(spec, &format!("{field}.spec"), StringRule::max(URL_MAX))? });
    }
    Ok(PluginInstallDraft::Marketplace {
        plugin: owned_string(plugin, &format!("{field}.plugin"), StringRule::default())?,
        marketplace: owned_string(marketplace, &format!("{field}.marketplace"), StringRule::default())?,
    })
}

fn parse_marketplace_draft(raw: Option<&Value>, field: &str) -> rt::Result<MarketplaceDraft> {
    let raw = record(raw, field)?;
    let source = parse_marketplace_source(raw.get("source"), &format!("{field}.source"))?;
    Ok(MarketplaceDraft { name: optional_string(raw.get("name"), &format!("{field}.name"), StringRule::default())?, source })
}

fn parse_marketplace_source(raw: Option<&Value>, field: &str) -> rt::Result<MarketplaceSource> {
    let raw = record(raw, field)?;
    let ref_ = optional_string(raw.get("ref"), &format!("{field}.ref"), StringRule::default())?;
    match raw.get("type").and_then(Value::as_str) {
        Some("github") => {
            let repo = owned_string(raw.get("repo"), &format!("{field}.repo"), StringRule::default())?;
            if !rt::re!(r"^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$").test(&repo) {
                return Err(invalid(format!("{field}.repo must be owner/repo.")));
            }
            Ok(MarketplaceSource::Github { repo, ref_ })
        }
        // May carry a token: never quoted back.
        Some("git") => Ok(MarketplaceSource::Git { url: owned_string(raw.get("url"), &format!("{field}.url"), StringRule::max(URL_MAX))?, ref_ }),
        Some("path") => {
            if ref_.is_some() {
                return Err(invalid(format!("{field}.ref is only for github and git sources.")));
            }
            Ok(MarketplaceSource::Path { path: owned_string(raw.get("path"), &format!("{field}.path"), StringRule::max(URL_MAX))? })
        }
        _ => Err(invalid(format!("{field}.type must be one of github, git, path."))),
    }
}

// `AgentProfileService::x(self, …)` is the inherent method, which has precedence over the trait's.
#[async_trait(?Send)]
impl AgentProfileRouteService for AgentProfileService {
    async fn overview(&self) -> rt::Result<AgentProfileOverviewResponse> {
        Ok(AgentProfileService::overview(self).await)
    }
    async fn snapshot(&self, agent: AgentProfileAgentId) -> rt::Result<AgentProfileSnapshot> {
        AgentProfileService::snapshot(self, agent).await
    }
    async fn read_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemDetail> {
        AgentProfileService::read_item(self, agent, id).await
    }
    async fn create(
        &self,
        agent: AgentProfileAgentId,
        draft: ProfileItemDraft,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::create(self, agent, draft, on_conflict).await
    }
    async fn create_from_import(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        picks: &[String],
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::create_from_import(self, agent, import_id, picks, on_conflict).await
    }
    async fn update(&self, agent: AgentProfileAgentId, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::update(self, agent, id, revision, draft).await
    }
    async fn set_enabled(&self, agent: AgentProfileAgentId, id: &str, revision: &str, enabled: bool) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::set_enabled(self, agent, id, revision, enabled).await
    }
    async fn remove(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::remove(self, agent, id, revision).await
    }
    async fn trust(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::trust(self, agent, id, revision).await
    }
    async fn copy(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::copy(self, from_agent, id, to_agent, on_conflict).await
    }
    async fn read_instructions(&self, agent: AgentProfileAgentId) -> rt::Result<ProfileInstructionsResponse> {
        AgentProfileService::read_instructions(self, agent).await
    }
    async fn write_instructions(&self, agent: AgentProfileAgentId, text: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::write_instructions(self, agent, text, revision).await
    }
    async fn migrate_legacy_instructions(&self, agent: AgentProfileAgentId, revision: &str) -> rt::Result<ProfileMutationResponse> {
        AgentProfileService::migrate_legacy_instructions(self, agent, revision).await
    }
    async fn scan_git(&self, agent: AgentProfileAgentId, url: &str) -> rt::Result<ProfileImportScanResponse> {
        AgentProfileService::scan_git(self, agent, url).await
    }
    async fn scan_upload(&self, agent: AgentProfileAgentId, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        AgentProfileService::scan_upload(self, agent, name, file_path).await
    }
    fn assert_can_scan_upload(&self, agent: AgentProfileAgentId) -> rt::Result<()> {
        AgentProfileService::assert_can_scan_upload(self, agent)
    }
    async fn list_marketplace_plugins(&self, agent: AgentProfileAgentId, marketplace: &str) -> rt::Result<Vec<MarketplacePluginEntry>> {
        AgentProfileService::list_marketplace_plugins(self, agent, marketplace).await
    }
}

#[async_trait(?Send)]
impl AgentProfilePreviewReads for AgentProfileService {
    async fn item_files(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemFilesResponse> {
        AgentProfileService::item_files(self, agent, id).await
    }
    async fn import_detail(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        on_conflict: ProfileConflictPolicy,
        order: ImportDetailOrder,
    ) -> rt::Result<ProfileImportDetailResponse> {
        AgentProfileService::import_detail(self, agent, import_id, on_conflict, order).await
    }
    async fn plugin_preview(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<ProfilePluginPreviewResponse> {
        AgentProfileService::plugin_preview(self, agent, marketplace, plugin).await
    }
    async fn keep_both_name(
        &self,
        agent: AgentProfileAgentId,
        kind: ProfileCopyableKind,
        name: &str,
        also_taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<String> {
        AgentProfileService::keep_both_name(self, agent, kind, name, also_taken).await
    }
    async fn copy_preview(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
        taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<ProfileCopyPreviewResponse> {
        AgentProfileService::copy_preview(self, from_agent, id, to_agent, on_conflict, taken).await
    }
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
