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
use fastify::Fastify;
use orq_api_5::api_pkg::{
    AgentProfileAgentId, AgentProfileOverviewResponse, AgentProfileSnapshot, MarketplacePluginEntry, ProfileConflictPolicy, ProfileCopyPreviewResponse,
    ProfileCopyableKind, ProfileImportDetailResponse, ProfileImportScanResponse, ProfileInstructionsResponse, ProfileItemDetail, ProfileItemDraft,
    ProfileItemFilesResponse, ProfileMutationResponse, ProfilePluginPreviewResponse, ProfileTakenNames,
};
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

/// Registers every agent-profile route on `app`, in a scope of its own.
pub fn register_agent_profile_routes(app: &Fastify, deps: AgentProfileRouteDeps) {
    todo!()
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
