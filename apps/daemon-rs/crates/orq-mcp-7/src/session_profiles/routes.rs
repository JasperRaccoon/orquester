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
use fastify::Fastify;
use orq_session_profiles_3::session_profiles::service::SessionProfileService;
use orq_workflows_1::workflows::reference_index::WorkflowReferenceIndex;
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

/// Every Agent Profiles route, in an encapsulated scope with its own error handler.
pub fn register_session_profile_routes(app: &Fastify, deps: SessionProfileRouteDeps) {
    todo!()
}
