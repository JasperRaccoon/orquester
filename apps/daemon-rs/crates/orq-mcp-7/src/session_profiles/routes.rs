//! Port of apps/daemon/src/session-profiles/routes.ts
//!
//! Agent Profiles, the REST surface: every path in `session_profile_routes`. Registered on BOTH transports by `create_server`: the unix
//! socket, and the HTTP app whose bearer hook gates every `/api/*` path. Nothing here is socket-only.
//!
//! Every request is parsed by hand into its exact wire shape before the service sees it: a malformed one is 400 `INVALID_REQUEST` naming the
//! field. Every refusal is `{error: {code, message}}`; an unexpected error is logged and answered 500 `SESSION_PROFILE_ERROR` with a generic
//! message. No message quotes a secret value, and a body Fastify cannot parse is refused without quoting it.
//!
//! The two uploads (`…/imports/upload?name=`, a `.zip` or `.md` to scan, and `import?name=`, a profile export) take the file as a raw
//! `application/octet-stream` body (never base64 in JSON) in their own encapsulated scope, exactly like Agent config's upload: every refusal
//! decidable before the body is read is answered with `Connection: close` before a byte is read; the body streams to a temp file under
//! `imports_dir`, capped at `MAX_UPLOAD_BYTES`, deleted as soon as the service returns. `…/export` answers the `.zip` bytes as an attachment.
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_api_5::api_pkg::{
    AddSessionProfilePluginRequest, CopySessionProfileItemsRequest, CreateSessionProfileRequest, DeleteSessionProfileResponse, HookDraft, ImportSessionProfileFromGlobalRequest,
    MAX_UPLOAD_BYTES, MarkdownDocumentDraft, McpServerDraft, McpTransport, SESSION_PROFILE_AGENTS, SESSION_PROFILE_ITEM_KINDS,
    SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN, SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX, SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX,
    SecretEntryDraft, SessionProfileAgentId, SessionProfileAgentScope, SessionProfileErrorCode, SessionProfileImportConflictPolicy,
    SessionProfileInstructionsMode, SessionProfileItemDraft, SessionProfileItemKind, SessionProfilePluginConflictPolicy, SessionProfilePluginDraft,
    SessionProfilePluginSourceRequest, SessionProfileSettingsDraft, TakeSessionProfileImportRequest, UpdateSessionProfileRequest,
    session_profile_routes, session_profile_scope_problem,
};
use orq_root_3::session_profiles::errors::{SessionProfileError, session_profile_errors};
use orq_root_5::upload_stream::{
    accept_raw_body, declared_length_exceeds_cap, discard_upload, is_upload_too_large, receive_upload, upload_temp_path,
};
use orq_session_profiles_1::session_profiles::store::DeleteStoredProfileOptions;
use orq_session_profiles_3::session_profiles::service::SessionProfileService;
use orq_workflows_1::workflows::reference_index::WorkflowReferenceIndex;
use rt::fs::MkdirOptions;
use rt::json::{Map, Value};
use rt::{sort, str16};
use serde::Serialize;
use serde_json::json;
use std::rc::Rc;

/// What [`register_session_profile_routes`] needs.
#[derive(Clone)]
pub struct SessionProfileRouteDeps {
    pub service: Rc<SessionProfileService>,
    /// Where an upload is streamed before the service reads it (`agent_profile_imports_dir(appdir)`).
    pub imports_dir: String,
    /// The workflow store's reference index, read per delete: a delete's `expectWorkflowUses` (the delete guard, spec §5.5) is checked
    /// against its `profile_uses` in the delete's own step. Absent or answering `None`: no index; a delete that names the precondition is
    /// refused (never read as "no uses").
    pub workflow_references: Option<Rc<dyn Fn() -> Option<Rc<WorkflowReferenceIndex>>>>,
}

/// A JSON body carrying a skill, a command or the instructions: room for large markdown.
const BODY_LIMIT: i64 = 4 * 1024 * 1024;
const TEXT_MAX: usize = BODY_LIMIT as usize;
const NAME_MAX: usize = 256;
const ID_MAX: usize = 128;
const URL_MAX: usize = 4096;
const LIST_MAX: usize = 500;

/// A fastify route pattern, derived from the shared builders so they cannot drift.
fn pattern(path: impl AsRef<str>) -> String {
    path.as_ref().replacen("/PID", "/:profileId", 1).replacen("/IID", "/:itemId", 1).replacen("/imports/IMPORT", "/imports/:importId", 1)
}

/// The delete guard's precondition (spec §5.5; the saved-prompt `expectWorkflowUses` pattern): `?expectWorkflowUses=a,b` (empty: none), the
/// workflows the caller showed as using the profile. Re-read from the reference index when the delete runs; unknown uses, or no index, refuse.
fn workflow_uses_precondition(
    profile_id: &str,
    value: Option<&Value>,
    references: Option<Rc<dyn Fn() -> Option<Rc<WorkflowReferenceIndex>>>>,
) -> rt::Result<Option<Box<dyn FnOnce() -> rt::Result<()>>>> {
    let Some(value) = value else { return Ok(None) };
    let Some(value) = value.as_str().filter(|value| str16::len(value) <= LIST_MAX * (ID_MAX + 1)) else {
        return Err(invalid("expectWorkflowUses must be a comma-separated list of workflow ids."));
    };
    let wanted = uses_key(value.split(',').filter(|id| !id.is_empty()));
    let profile_id = profile_id.to_owned();
    Ok(Some(Box::new(move || {
        let changed = |message: String| Err(session_profile_errors::workflow_uses_changed(message).into());
        let Some(index) = references.and_then(|references| references()) else {
            return changed("Orquester cannot check which workflows use this profile (no workflow index); nothing was deleted.".to_owned());
        };
        let now = index.profile_uses(&profile_id);
        if let Some(reason) = rt::json::non_empty(now.unknown_reason.as_deref()) {
            return changed(format!("Orquester cannot tell which workflows use this profile ({reason}); nothing was deleted."));
        }
        if uses_key(now.workflows.iter().map(|usage| usage.reference.workflow_id.as_str())) != wanted {
            let names = now.workflows.iter().map(|usage| format!("\"{}\"", usage.reference.name)).collect::<Vec<_>>().join(", ");
            let names = if names.is_empty() { "none" } else { &names };
            return changed(format!(
                "The workflows that use this profile changed (now: {names}); nothing was deleted. Review them and delete again."
            ));
        }
        Ok(())
    })))
}

fn uses_key<'i>(ids: impl Iterator<Item = &'i str>) -> String {
    let mut ids: Vec<&str> = ids.collect::<IndexSet<_>>().into_iter().collect();
    sort::sort(&mut ids);
    ids.join(",")
}

/// Every Agent Profiles route, in an encapsulated scope with its own error handler.
pub fn register_session_profile_routes(app: &Fastify, deps: SessionProfileRouteDeps) {
    app.register(move |scope| async move {
        register_scope(&scope, &deps);
        Ok(())
    });
}

fn register_scope(scope: &Fastify, deps: &SessionProfileRouteDeps) {
    use session_profile_routes as routes;

    scope.set_error_handler(|error, request, reply| async move { send_error(&request, &reply, &error) });

    /// A handler: `$service` is a clone of the service for each request; the block answers a `rt::Result<impl Serialize>`.
    macro_rules! run {
        (|$service:ident, $request:ident| $handler:expr) => {
            run!(200, |$service, $request| $handler)
        };
        ($status:literal, |$service:ident, $request:ident| $handler:expr) => {{
            let service = deps.service.clone();
            move |$request: Request, reply: Reply| {
                let $service = service.clone();
                async move {
                    let result = async { $handler }.await;
                    run(&$request, &reply, result, $status)
                }
            }
        }};
    }
    let large = || RouteOptions::body_limit(BODY_LIMIT);

    scope.get(routes::LIST, run!(|service, request| service.list().await));

    scope.post(routes::LIST, run!(201, |service, request| service.create(parse_create_profile(&request)?).await));

    let profile = pattern(routes::profile("PID"));
    scope.get(&profile, run!(|service, request| service.get(profile_param(&request)?).await));

    scope.put(
        &profile,
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            service.update(profile_id, parse_update_profile(&request)?).await
        }),
    );

    let remove_deps = deps.clone();
    scope.delete(&profile, move |request, reply| {
        let deps = remove_deps.clone();
        async move { run(&request, &reply, remove(&deps, &request).await, 200) }
    });

    scope.post(
        &pattern(routes::duplicate("PID")),
        run!(201, |service, request| {
            let body = match request.body_value() {
                None | Some(Value::Null) => Record::new(),
                Some(_) => object_body(&request)?,
            };
            let profile_id = profile_param(&request)?;
            let name = optional_string(body.get("name"), "name", StringRule::max(NAME_MAX))?;
            service.duplicate(profile_id, name.as_deref()).await
        }),
    );

    scope.post_with(
        &pattern(routes::items("PID")),
        large(),
        run!(201, |service, request| {
            let profile_id = profile_param(&request)?;
            let body = object_body(&request)?;
            let revision = revision_field(body.get("revision"), "revision")?;
            let draft = parse_draft(body.get("draft"), "draft")?;
            if draft.kind() == SessionProfileItemKind::Plugin {
                let message = "Plugins are added from an agent's marketplace, not created by hand.";
                return Err(session_profile_errors::kind_not_supported(message).into());
            }
            service.create_item(profile_id, revision, draft).await
        }),
    );

    let item = pattern(routes::item("PID", "IID"));
    scope.get(
        &item,
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            service.read_item(profile_id, item_param(&request)?).await
        }),
    );

    scope.put_with(
        &item,
        large(),
        run!(|service, request| {
            let body = object_body(&request)?;
            let profile_id = profile_param(&request)?;
            let item_id = item_param(&request)?;
            let revision = revision_field(body.get("revision"), "revision")?;
            service.update_item(profile_id, item_id, revision, parse_draft(body.get("draft"), "draft")?).await
        }),
    );

    scope.delete(
        &item,
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            let item_id = item_param(&request)?;
            let query = request.query().to_value();
            service.delete_item(profile_id, item_id, revision_field(query.get("revision"), "revision query parameter")?).await
        }),
    );

    scope.post(
        &pattern(routes::item_enabled("PID", "IID")),
        run!(|service, request| {
            let body = object_body(&request)?;
            let revision = revision_field(body.get("revision"), "revision")?;
            let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else { return Err(invalid("enabled must be true or false.")) };
            let profile_id = profile_param(&request)?;
            service.set_item_enabled(profile_id, item_param(&request)?, revision, enabled).await
        }),
    );

    let instructions = pattern(routes::instructions("PID"));
    scope.get(&instructions, run!(|service, request| service.read_instructions(profile_param(&request)?).await));

    scope.put_with(
        &instructions,
        large(),
        run!(|service, request| {
            let body = object_body(&request)?;
            let revision = revision_field(body.get("revision"), "revision")?;
            let text = string_field(body.get("text"), "text", StringRule::max(TEXT_MAX).or_empty().multiline())?;
            service.write_instructions(profile_param(&request)?, revision, text).await
        }),
    );

    scope.get(&pattern(routes::prepare_status("PID")), run!(|service, request| service.prepare_status(profile_param(&request)?).await));

    // --- Filling a profile (spec §4.5) ---

    let import_global = pattern(routes::import_global("PID"));
    scope.get(
        &import_global,
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            service.global_source(profile_id, agent_field(request.query().to_value().get("agent"), "agent query parameter")?).await
        }),
    );

    scope.post(
        &import_global,
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            service.import_from_global(profile_id, parse_global_import(&request)?).await
        }),
    );

    scope.post(
        &pattern(routes::import_git("PID")),
        run!(|service, request| {
            let body = object_body(&request)?;
            let profile_id = profile_param(&request)?;
            service.scan_git(profile_id, string_field(body.get("url"), "url", StringRule::max(URL_MAX))?).await
        }),
    );

    scope.post(
        &pattern(routes::import_scan("PID", "IMPORT")),
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            let import_id = param(&request, "importId", "import id")?;
            service.take_scan(profile_id, import_id, parse_take_scan(&request)?).await
        }),
    );

    scope.post(
        &pattern(routes::copy_from("PID")),
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            service.copy_from(profile_id, parse_copy_from(&request)?).await
        }),
    );

    scope.post(
        &pattern(routes::plugins("PID")),
        run!(|service, request| {
            let profile_id = profile_param(&request)?;
            service.add_plugin(profile_id, parse_add_plugin(&request)?).await
        }),
    );

    let service = deps.service.clone();
    scope.get(&pattern(routes::export_profile("PID")), move |request, reply| {
        let service = service.clone();
        async move { export(&service, &request, &reply).await.or_else(|error| send_error(&request, &reply, &error)) }
    });

    // The uploads, in their own scope: only they accept a raw octet-stream body.
    let deps = deps.clone();
    scope.register(move |upload| async move {
        accept_raw_body(&upload);
        let scan_deps = deps.clone();
        upload.post(&pattern(routes::import_upload("PID")), move |request, reply| {
            let deps = scan_deps.clone();
            async move { import_upload(&deps, &request, &reply).await }
        });
        upload.post(routes::IMPORT_PROFILE, move |request, reply| {
            let deps = deps.clone();
            async move { import_profile(&deps, &request, &reply).await }
        });
        Ok(())
    });
}

async fn remove(deps: &SessionProfileRouteDeps, request: &Request) -> rt::Result<DeleteSessionProfileResponse> {
    let profile_id = profile_param(request)?;
    let query = request.query().to_value();
    let revision = revision_field(query.get("revision"), "revision query parameter")?;
    let precondition = workflow_uses_precondition(profile_id, query.get("expectWorkflowUses"), deps.workflow_references.clone())?;
    deps.service.remove(profile_id, revision, DeleteStoredProfileOptions { precondition }).await
}

async fn export(service: &SessionProfileService, request: &Request, reply: &Reply) -> rt::Result<Payload> {
    let exported = service.export_profile(profile_param(request)?).await?;
    reply
        .code(200)
        .header("content-type", "application/zip")
        .header("content-disposition", format!("attachment; filename=\"{}\"", exported.file_name))
        .header("cache-control", "no-store")
        .send(exported.data)
}

async fn import_upload(deps: &SessionProfileRouteDeps, request: &Request, reply: &Reply) -> rt::Result<Payload> {
    let accepted = async {
        let profile_id = profile_param(request)?;
        let name = upload_name(request.query().to_value().get("name"))?;
        assert_octet_stream(request)?;
        deps.service.assert_can_scan_upload(profile_id).await?;
        assert_declared_length(request)?;
        Ok((profile_id, name))
    };
    match accepted.await {
        Ok((profile_id, name)) => {
            receive_then(request, reply, &deps.imports_dir, async |path| deps.service.scan_upload(profile_id, &name, path).await, 200).await
        }
        Err(error) => refuse_unread(request, reply, &error),
    }
}

async fn import_profile(deps: &SessionProfileRouteDeps, request: &Request, reply: &Reply) -> rt::Result<Payload> {
    let accepted = || {
        let name = upload_name(request.query().to_value().get("name"))?;
        assert_octet_stream(request)?;
        deps.service.assert_can_import_profile()?;
        assert_declared_length(request)?;
        Ok(name)
    };
    match accepted() {
        Ok(name) => receive_then(request, reply, &deps.imports_dir, async |path| deps.service.import_profile(&name, path).await, 201).await,
        Err(error) => refuse_unread(request, reply, &error),
    }
}

/// Streams the body to a temp file, hands it to `handle`, and deletes it BEFORE answering, whatever happens.
async fn receive_then<T: Serialize>(
    request: &Request,
    reply: &Reply,
    dir: &str,
    handle: impl AsyncFnOnce(&str) -> rt::Result<T>,
    status: i64,
) -> rt::Result<Payload> {
    if let Err(error) = rt::fs::mkdir(dir, MkdirOptions { recursive: true, mode: 0o700 }).await {
        return send_error(request, reply, &error);
    }
    let tmp = upload_temp_path(dir);
    if let Err(error) = receive_upload(request.raw(), &tmp, Some(0o600)).await {
        // `receive_upload` already removed the partial file; the body may be partly unread.
        let error = if is_upload_too_large(&error) { too_large() } else { error };
        return refuse_unread(request, reply, &error);
    }
    let result = handle(&tmp).await;
    discard_upload(&tmp).await;
    match result {
        Ok(result) => reply.code(status).send_json(&result),
        Err(error) => send_error(request, reply, &error),
    }
}

fn too_large() -> rt::Error {
    let message = format!("The file is larger than {} MB.", MAX_UPLOAD_BYTES / 1024 / 1024);
    SessionProfileError::new(413, SessionProfileErrorCode::UploadTooLarge, message).into()
}

/// A refusal while the upload body may still be unread: `Connection: close`.
fn refuse_unread(request: &Request, reply: &Reply, error: &rt::Error) -> rt::Result<Payload> {
    reply.header("connection", "close");
    send_error(request, reply, error)
}

fn assert_declared_length(request: &Request) -> rt::Result<()> {
    if declared_length_exceeds_cap(&request.headers()) { Err(too_large()) } else { Ok(()) }
}

fn assert_octet_stream(request: &Request) -> rt::Result<()> {
    let content_type = request.header("content-type").unwrap_or_default();
    let kind = content_type.split(';').next().unwrap_or("");
    if str16::trim(kind).to_lowercase() != "application/octet-stream" {
        let message = "Send the file as an application/octet-stream body.";
        return Err(SessionProfileError::new(415, SessionProfileErrorCode::InvalidRequest, message).into());
    }
    Ok(())
}

fn upload_name(value: Option<&Value>) -> rt::Result<String> {
    let name = owned_string(value, "name query parameter", StringRule::max(NAME_MAX))?;
    if name.contains(['\\', '/']) || name == "." || name == ".." {
        return Err(invalid("name must be a file name, not a path."));
    }
    Ok(name)
}

// --- Responses ---

fn run<T: Serialize>(request: &Request, reply: &Reply, result: rt::Result<T>, status: i64) -> rt::Result<Payload> {
    result.and_then(|result| reply.code(status).send_json(&result)).or_else(|error| send_error(request, reply, &error))
}

/// Any error → `{error: {code, message}}`; an unexpected one's text goes to the log only.
fn send_error(request: &Request, reply: &Reply, error: &rt::Error) -> rt::Result<Payload> {
    let answer = |status: i64, code: &str, message: &str| reply.code(status).send(json!({ "error": { "code": code, "message": message } }));
    if let Some(error) = error.downcast_ref::<SessionProfileError>() {
        return answer(error.status, error.code.as_str(), &error.message);
    }
    if let Some(error) = error.downcast_ref::<AgentProfileError>() {
        return answer(error.status, error.code.as_str(), &error.message);
    }
    let framework_code = error.code();
    let status_code = error.prop("statusCode").and_then(Value::as_f64);
    if framework_code == Some("FST_ERR_CTP_BODY_TOO_LARGE") || status_code == Some(413.0) {
        return answer(413, "INVALID_REQUEST", &format!("The request body is larger than {} MiB.", BODY_LIMIT / 1024 / 1024));
    }
    if framework_code == Some("FST_ERR_CTP_INVALID_MEDIA_TYPE") || status_code == Some(415.0) {
        return answer(415, "INVALID_REQUEST", "Send the request body as application/json.");
    }
    if status_code.is_some_and(|status| (400.0..500.0).contains(&status)) {
        // A body Fastify could not parse. Its message can quote the body: never echo it.
        return answer(400, "INVALID_REQUEST", "The request body is not valid JSON.");
    }
    request.log().error_with(error, "session profile route failed");
    answer(500, "SESSION_PROFILE_ERROR", "The Agent Profiles request failed; see the daemon log.")
}

// --- Parsing ---
// A value is an `Option<&Value>`: `None` is TS's `undefined`.

type Record = Map<String, Value>;

fn invalid(message: impl Into<String>) -> rt::Error {
    session_profile_errors::invalid(message).into()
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
    const fn or_empty(self) -> Self {
        Self { allow_empty: true, ..self }
    }
    const fn multiline(self) -> Self {
        Self { multiline: true, ..self }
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

fn param<'r>(request: &'r Request, name: &str, field: &str) -> rt::Result<&'r str> {
    let value = request.param(name);
    check_string(value, field, StringRule::max(ID_MAX))?;
    Ok(value)
}

fn profile_param(request: &Request) -> rt::Result<&str> {
    param(request, "profileId", "profile id")
}

fn item_param(request: &Request) -> rt::Result<&str> {
    param(request, "itemId", "item id")
}

fn revision_field<'v>(value: Option<&'v Value>, field: &str) -> rt::Result<&'v str> {
    let value = value.filter(|value| !value.is_null()).ok_or_else(|| invalid(format!("{field} is required.")))?;
    string_field(Some(value), field, StringRule::max(ID_MAX))
}

fn body_revision(body: &Record) -> rt::Result<String> {
    revision_field(body.get("revision"), "revision").map(str::to_owned)
}

/// `rule` is the entries' (which may each be empty).
fn string_list(value: Option<&Value>, field: &str, allow_empty_list: bool, rule: StringRule) -> rt::Result<Vec<String>> {
    let list = value.and_then(Value::as_array).ok_or_else(|| invalid(format!("{field} must be an array of strings.")))?;
    if !allow_empty_list && list.is_empty() {
        return Err(invalid(format!("{field} must not be empty.")));
    }
    if list.len() > LIST_MAX {
        return Err(invalid(format!("{field} has more than {LIST_MAX} entries.")));
    }
    list.iter().enumerate().map(|(index, entry)| owned_string(Some(entry), &format!("{field}[{index}]"), rule)).collect()
}

const LIST_ENTRY: StringRule = StringRule::max(URL_MAX).or_empty();

/// At most `max` ids of knowledge collections or graphs (`what`).
fn knowledge_ids(value: &Value, field: &str, max: usize, what: &str) -> rt::Result<Vec<String>> {
    let ids = value.as_array().filter(|ids| ids.len() <= max);
    let ids = ids.ok_or_else(|| invalid(format!("{field} must be an array of at most {max} {what} ids.")))?;
    let id = |(index, id): (usize, &Value)| {
        let id = id.as_str().filter(|id| SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN.test(id));
        id.map(str::to_owned).ok_or_else(|| invalid(format!("{field}[{index}] is not a {what} id.")))
    };
    ids.iter().enumerate().map(id).collect()
}

fn parse_settings(raw: &Value, field: &str) -> rt::Result<SessionProfileSettingsDraft> {
    let raw = record(Some(raw), field)?;
    let mut settings = SessionProfileSettingsDraft::default();
    if let Some(entries) = raw.get("hideBuiltinSkills") {
        let entries =
            entries.as_object().ok_or_else(|| invalid(format!("{field}.hideBuiltinSkills must be an object of agent → true/false.")))?;
        let mut hide = IndexMap::new();
        for (agent, value) in entries {
            let Some(agent) = SessionProfileAgentId::from_name(agent) else {
                return Err(invalid(format!("{field}.hideBuiltinSkills: agents are {}.", join(SESSION_PROFILE_AGENTS))));
            };
            let value = value.as_bool().ok_or_else(|| invalid(format!("{field}.hideBuiltinSkills.{agent} must be true or false.")))?;
            hide.insert(agent, value);
        }
        settings.hide_builtin_skills = Some(hide);
    }
    if let Some(value) = raw.get("claudeWorkflowTool") {
        let value = value.as_bool().ok_or_else(|| invalid(format!("{field}.claudeWorkflowTool must be true or false.")))?;
        settings.claude_workflow_tool = Some(value);
    }
    if let Some(ids) = raw.get("knowledgeCollections") {
        let (field, max) = (format!("{field}.knowledgeCollections"), SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX);
        settings.knowledge_collections = Some(knowledge_ids(ids, &field, max, "collection")?);
    }
    if let Some(ids) = raw.get("knowledgeGraphs") {
        let (field, max) = (format!("{field}.knowledgeGraphs"), SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX);
        settings.knowledge_graphs = Some(knowledge_ids(ids, &field, max, "graph")?);
    }
    Ok(settings)
}

fn icon_field(body: &Record) -> rt::Result<Option<String>> {
    optional_string(body.get("icon"), "icon", StringRule::max(NAME_MAX).or_empty())
}

fn description_field(body: &Record) -> rt::Result<Option<String>> {
    optional_string(body.get("description"), "description", StringRule::max(TEXT_MAX).or_empty().multiline())
}

fn settings_field(body: &Record) -> rt::Result<Option<SessionProfileSettingsDraft>> {
    body.get("settings").map(|settings| parse_settings(settings, "settings")).transpose()
}

fn parse_create_profile(request: &Request) -> rt::Result<CreateSessionProfileRequest> {
    let body = object_body(request)?;
    Ok(CreateSessionProfileRequest {
        name: owned_string(body.get("name"), "name", StringRule::max(NAME_MAX))?,
        icon: icon_field(&body)?,
        description: description_field(&body)?,
        settings: settings_field(&body)?,
    })
}

fn parse_update_profile(request: &Request) -> rt::Result<UpdateSessionProfileRequest> {
    let body = object_body(request)?;
    Ok(UpdateSessionProfileRequest {
        revision: body_revision(&body)?,
        name: optional_string(body.get("name"), "name", StringRule::max(NAME_MAX))?,
        icon: if body.get("icon") == Some(&Value::Null) { Some(None) } else { icon_field(&body)?.map(Some) },
        description: description_field(&body)?,
        settings: settings_field(&body)?,
    })
}

fn agent_field(value: Option<&Value>, field: &str) -> rt::Result<SessionProfileAgentId> {
    let agent = value.and_then(Value::as_str).and_then(SessionProfileAgentId::from_name);
    agent.ok_or_else(|| invalid(format!("{field} must be one of {}.", join(SESSION_PROFILE_AGENTS))))
}

fn conflict_field(body: &Record) -> rt::Result<Option<SessionProfileImportConflictPolicy>> {
    let Some(value) = body.get("onConflict") else { return Ok(None) };
    let policy = value.as_str().and_then(SessionProfileImportConflictPolicy::from_name);
    let refused = || invalid(format!("onConflict must be one of {}.", join(SessionProfileImportConflictPolicy::ALL)));
    policy.map(Some).ok_or_else(refused)
}

fn instructions_field(body: &Record) -> rt::Result<Option<SessionProfileInstructionsMode>> {
    let Some(value) = body.get("instructions") else { return Ok(None) };
    let mode = value.as_str().and_then(SessionProfileInstructionsMode::from_name);
    mode.map(Some).ok_or_else(|| invalid("instructions must be \"replace\" or \"append\"."))
}

/// A target scope for skills, commands and MCP servers (any non-empty agent list, or "all").
fn import_scope_field(body: &Record) -> rt::Result<Option<SessionProfileAgentScope>> {
    let Some(value) = body.get("agents") else { return Ok(None) };
    let scope = parse_scope(value, "agents")?;
    match session_profile_scope_problem(SessionProfileItemKind::Skill, value) {
        Some(problem) => Err(invalid(format!("agents: {problem}"))),
        None => Ok(Some(scope)),
    }
}

/// `itemIds`; absent or `null`: none.
fn item_ids_field(body: &Record, allow_empty: bool) -> rt::Result<Vec<String>> {
    let none = Value::Array(vec![]);
    let value = body.get("itemIds").filter(|value| !value.is_null()).unwrap_or(&none);
    let ids = string_list(Some(value), "itemIds", allow_empty, LIST_ENTRY)?;
    match ids.iter().position(|id| id.is_empty() || str16::len(id) > NAME_MAX * 4) {
        Some(index) => Err(invalid(format!("itemIds[{index}] is not an id."))),
        None => Ok(ids),
    }
}

fn parse_global_import(request: &Request) -> rt::Result<ImportSessionProfileFromGlobalRequest> {
    let body = object_body(request)?;
    let instructions = instructions_field(&body)?;
    Ok(ImportSessionProfileFromGlobalRequest {
        revision: body_revision(&body)?,
        agent: agent_field(body.get("agent"), "agent")?,
        item_ids: item_ids_field(&body, instructions.is_some())?,
        agents: import_scope_field(&body)?,
        instructions,
        on_conflict: conflict_field(&body)?,
    })
}

fn parse_take_scan(request: &Request) -> rt::Result<TakeSessionProfileImportRequest> {
    let body = object_body(request)?;
    Ok(TakeSessionProfileImportRequest {
        revision: body_revision(&body)?,
        picks: string_list(body.get("picks"), "picks", false, LIST_ENTRY)?,
        agents: import_scope_field(&body)?,
        on_conflict: conflict_field(&body)?,
    })
}

fn parse_copy_from(request: &Request) -> rt::Result<CopySessionProfileItemsRequest> {
    let body = object_body(request)?;
    let instructions = instructions_field(&body)?;
    Ok(CopySessionProfileItemsRequest {
        revision: body_revision(&body)?,
        from_profile_id: owned_string(body.get("fromProfileId"), "fromProfileId", StringRule::max(ID_MAX))?,
        item_ids: item_ids_field(&body, instructions.is_some())?,
        instructions,
        on_conflict: conflict_field(&body)?,
    })
}

fn parse_add_plugin(request: &Request) -> rt::Result<AddSessionProfilePluginRequest> {
    let body = object_body(request)?;
    let from = record(body.get("source"), "source")?;
    let source = match from.get("type").and_then(Value::as_str) {
        Some("marketplace") => SessionProfilePluginSourceRequest::Marketplace {
            marketplace: owned_string(from.get("marketplace"), "source.marketplace", StringRule::default())?,
            plugin: owned_string(from.get("plugin"), "source.plugin", StringRule::default())?,
        },
        Some("global") => SessionProfilePluginSourceRequest::Global {
            item_id: owned_string(from.get("itemId"), "source.itemId", StringRule::max(NAME_MAX * 4))?,
        },
        _ => return Err(invalid("source.type must be \"marketplace\" or \"global\".")),
    };
    let revision = body_revision(&body)?;
    let agent = agent_field(body.get("agent"), "agent")?;
    let on_conflict = match conflict_field(&body)? {
        Some(SessionProfileImportConflictPolicy::KeepBoth) => {
            return Err(invalid("A plugin cannot be kept twice: use fail, replace or skip."));
        }
        Some(SessionProfileImportConflictPolicy::Fail) => Some(SessionProfilePluginConflictPolicy::Fail),
        Some(SessionProfileImportConflictPolicy::Replace) => Some(SessionProfilePluginConflictPolicy::Replace),
        Some(SessionProfileImportConflictPolicy::Skip) => Some(SessionProfilePluginConflictPolicy::Skip),
        None => None,
    };
    Ok(AddSessionProfilePluginRequest { revision, agent, source, on_conflict })
}

fn parse_scope(raw: &Value, field: &str) -> rt::Result<SessionProfileAgentScope> {
    if raw.as_str() == Some("all") {
        return Ok(SessionProfileAgentScope::All);
    }
    let agent = |agent: &Value| agent.as_str().and_then(SessionProfileAgentId::from_name);
    let agents: Option<Vec<_>> = raw.as_array().filter(|raw| !raw.is_empty()).and_then(|raw| raw.iter().map(agent).collect());
    let refused = || invalid(format!("{field} must be \"all\" or a non-empty list of {}.", join(SESSION_PROFILE_AGENTS)));
    agents.map(SessionProfileAgentScope::Agents).ok_or_else(refused)
}

/// A [`SessionProfileItemDraft`] with only its known fields, each checked.
fn parse_draft(raw: Option<&Value>, field: &str) -> rt::Result<SessionProfileItemDraft> {
    use SessionProfileItemKind as Kind;
    let raw = record(raw, field)?;
    let agents = raw.get("agents").map(|agents| parse_scope(agents, &format!("{field}.agents"))).transpose()?;
    let enabled = raw.get("enabled").map(|enabled| flag(enabled, &format!("{field}.enabled"))).transpose()?;
    let document = || parse_document(raw.get("document"), &format!("{field}.document"));
    match raw.get("kind").and_then(Value::as_str).and_then(Kind::from_name) {
        Some(Kind::Skill) => Ok(SessionProfileItemDraft::Skill { agents, enabled, document: document()? }),
        Some(Kind::Command) => Ok(SessionProfileItemDraft::Command { agents, enabled, document: document()? }),
        Some(Kind::Mcp) => Ok(SessionProfileItemDraft::Mcp { agents, enabled, mcp: parse_mcp(raw.get("mcp"), &format!("{field}.mcp"))? }),
        Some(Kind::Hook) => {
            let name = optional_string(raw.get("name"), &format!("{field}.name"), StringRule::max(NAME_MAX).or_empty())?;
            Ok(SessionProfileItemDraft::Hook { agents, enabled, name, hook: parse_hook(raw.get("hook"), &format!("{field}.hook"))? })
        }
        Some(Kind::Plugin) => {
            Ok(SessionProfileItemDraft::Plugin { agents, enabled, plugin: parse_plugin(raw.get("plugin"), &format!("{field}.plugin"))? })
        }
        None => Err(invalid(format!("{field}.kind must be one of {}.", join(SESSION_PROFILE_ITEM_KINDS)))),
    }
}

fn flag(value: &Value, field: &str) -> rt::Result<bool> {
    value.as_bool().ok_or_else(|| invalid(format!("{field} must be true or false.")))
}

fn parse_document(raw: Option<&Value>, field: &str) -> rt::Result<MarkdownDocumentDraft> {
    let raw = record(raw, field)?;
    let frontmatter = match raw.get("frontmatter") {
        None => Record::new(),
        frontmatter => record(frontmatter, &format!("{field}.frontmatter"))?.clone(),
    };
    Ok(MarkdownDocumentDraft {
        name: owned_string(raw.get("name"), &format!("{field}.name"), StringRule::default())?,
        frontmatter,
        body: owned_string(raw.get("body"), &format!("{field}.body"), StringRule::max(TEXT_MAX).or_empty().multiline())?,
    })
}

fn parse_mcp(raw: Option<&Value>, field: &str) -> rt::Result<McpServerDraft> {
    let raw = record(raw, field)?;
    let name = owned_string(raw.get("name"), &format!("{field}.name"), StringRule::default())?;
    let Some(transport) = raw.get("transport").and_then(Value::as_str).and_then(McpTransport::from_name) else {
        return Err(invalid(format!("{field}.transport must be one of {}.", join(McpTransport::ALL))));
    };
    let text = |key: &str| optional_string(raw.get(key), &format!("{field}.{key}"), StringRule::max(URL_MAX));
    let secrets = |key: &str| raw.get(key).map(|entries| parse_secret_entries(entries, &format!("{field}.{key}"))).transpose();
    let args = |args: &Value| string_list(Some(args), &format!("{field}.args"), true, LIST_ENTRY.multiline());
    Ok(McpServerDraft {
        name,
        transport,
        command: text("command")?,
        args: raw.get("args").map(args).transpose()?,
        cwd: text("cwd")?,
        env: secrets("env")?,
        url: text("url")?,
        headers: secrets("headers")?,
        advanced: raw.get("advanced").map(|advanced| record(Some(advanced), &format!("{field}.advanced")).cloned()).transpose()?,
        // boxes: "Run in box" (absent: unchanged on update, off on create).
        run_in_box: raw.get("runInBox").map(|run_in_box| flag(run_in_box, &format!("{field}.runInBox"))).transpose()?,
    })
}

/// `{key, value}` (set or replace) or `{key, keep: true}`; an absent key is removed. Messages name the key, NEVER the value.
fn parse_secret_entries(raw: &Value, field: &str) -> rt::Result<Vec<SecretEntryDraft>> {
    let list = raw.as_array().ok_or_else(|| invalid(format!("{field} must be an array of {{key, value}} or {{key, keep: true}}.")))?;
    if list.len() > LIST_MAX {
        return Err(invalid(format!("{field} has more than {LIST_MAX} entries.")));
    }
    let parse = |(index, entry): (usize, &Value)| {
        let at = format!("{field}[{index}]");
        let entry = entry.as_object().ok_or_else(|| invalid(format!("{at} must be {{key, value}} or {{key, keep: true}}.")))?;
        let key = owned_string(entry.get("key"), &format!("{at}.key"), StringRule::default())?;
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

fn parse_hook(raw: Option<&Value>, field: &str) -> rt::Result<HookDraft> {
    let raw = record(raw, field)?;
    let event = owned_string(raw.get("event"), &format!("{field}.event"), StringRule::default())?;
    let command = owned_string(raw.get("command"), &format!("{field}.command"), StringRule::max(TEXT_MAX).multiline())?;
    let matcher = optional_string(raw.get("matcher"), &format!("{field}.matcher"), StringRule::max(URL_MAX).or_empty())?;
    let seconds = |value: &Value| {
        let seconds = value.as_f64().filter(|seconds| seconds.is_finite() && *seconds > 0.0);
        seconds.ok_or_else(|| invalid(format!("{field}.timeoutSec must be a positive number of seconds.")))
    };
    Ok(HookDraft { event, matcher, command, timeout_sec: raw.get("timeoutSec").map(seconds).transpose()? })
}

fn parse_plugin(raw: Option<&Value>, field: &str) -> rt::Result<SessionProfilePluginDraft> {
    let raw = record(raw, field)?;
    let text = |key: &str, rule: StringRule| optional_string(raw.get(key), &format!("{field}.{key}"), rule);
    Ok(SessionProfilePluginDraft {
        name: owned_string(raw.get("name"), &format!("{field}.name"), StringRule::default())?,
        marketplace: text("marketplace", StringRule::default())?,
        version: text("version", StringRule::default())?,
        description: text("description", StringRule::max(TEXT_MAX).multiline())?,
    })
}
