//! Port of apps/daemon/src/session-profiles/service.ts
//!
//! Agent Profiles, the CRUD service behind `routes.rs` (and the MCP tools and the preparation lifecycle). It maps the store's records to the
//! wire shapes of `session_profiles.rs` (orq-api-5), masking every MCP secret value, and announces every change on
//! [`SessionProfileService::events`] ([`publish_session_profile_events`] puts them on `/events`).
//!
//! Serialization and the revision check live in the store (its per-profile queue), so every writer shares them. Preparation state comes from the
//! `prepare_status` option, which the preparation lifecycle supplies; without it every agent reads `not-prepared`.
use super::launch::SessionProfileNamesSource;
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    AddSessionProfilePluginRequest, CopySessionProfileItemsRequest, CreateSessionProfileRequest, DeleteSessionProfileResponse,
    ImportSessionProfileFromGlobalRequest, ImportSessionProfileResponse, ProfileImportScanResponse, SESSION_PROFILE_AGENTS, SESSION_PROFILES_CHANNEL,
    SessionProfileAgentId, SessionProfileChangedPayload, SessionProfileDeletedPayload, SessionProfileDetail, SessionProfileErrorCode,
    SessionProfileEventType, SessionProfileGlobalSourceResponse, SessionProfileImportResponse, SessionProfileInstructionsResponse,
    SessionProfileItemDetail, SessionProfileItemDraft, SessionProfileListResponse, SessionProfileMutationResponse, SessionProfilePrepareState,
    SessionProfilePrepareStatus, SessionProfilePrepareStatusResponse, TakeSessionProfileImportRequest, UpdateSessionProfileRequest,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{Skill, SlashCommand};
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::session_profiles::errors::SessionProfileError;
use orq_root_3::session_profiles::resolve::ResolvedAgentProfile;
use orq_session_profiles_1::session_profiles::store::{DeleteStoredProfileOptions, ManagedProfileSpec, SessionProfileStore};
use orq_session_profiles_2::session_profiles::imports::{ExportedProfile, SessionProfileImports};
use rt::events::Emitter;
use rt::json::Value;
use serde::{Deserialize, Serialize};
use std::rc::{Rc, Weak};

/// The profile revision a [`SessionProfilePrepareStatusSource`] is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionProfileRevisionRef<'a> {
    pub profile_id: &'a str,
    pub revision: &'a str,
    pub updated_at: &'a str,
}

/// Answers each agent's preparation state of a profile's current revision (the lifecycle's job).
pub type SessionProfilePrepareStatusSource = Rc<dyn Fn(SessionProfileRevisionRef<'_>) -> Vec<SessionProfilePrepareStatus>>;

/// Built with [`SessionProfileServiceOptions::new`], then the optional fields by struct update.
#[derive(Clone)]
pub struct SessionProfileServiceOptions {
    pub store: Rc<SessionProfileStore>,
    /// Default: every agent `not-prepared`.
    pub prepare_status: Option<SessionProfilePrepareStatusSource>,
    /// Import from Global, git / zip / md, copy, plugins, export and import (`imports.rs`); absent: those routes answer 503.
    pub imports: Option<Rc<SessionProfileImports>>,
}
impl SessionProfileServiceOptions {
    /// The required field; every optional one `None`.
    pub fn new(store: Rc<SessionProfileStore>) -> Self {
        Self { store, prepare_status: None, imports: None }
    }
}

/// The service's emitters (a clone shares them).
#[derive(Clone, Default)]
pub struct SessionProfileServiceEvents {
    pub changed: Emitter<SessionProfileChangedPayload>,
    pub deleted: Emitter<SessionProfileDeletedPayload>,
}

/// [`SessionProfileService::ensure_managed`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnsuredManagedRevision {
    pub profile_id: String,
    pub revision: String,
    pub changed: bool,
}

/// [`SessionProfileService::composer_catalog`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionProfileComposerCatalog {
    pub slash_commands: Vec<SlashCommand>,
    pub skills: Vec<Skill>,
}

fn not_prepared(profile: SessionProfileRevisionRef<'_>) -> Vec<SessionProfilePrepareStatus> {
    let status = |agent: &SessionProfileAgentId| SessionProfilePrepareStatus {
        agent: *agent,
        state: SessionProfilePrepareState::NotPrepared,
        reason: None,
        updated_at: profile.updated_at.to_owned(),
    };
    SESSION_PROFILE_AGENTS.iter().map(status).collect()
}

/// The profile service, shared as the `Rc` [`new`](Self::new) answers. A mutation is spawned with its own `Rc`, so its change is announced even
/// when the caller drops the future.
pub struct SessionProfileService {
    pub events: SessionProfileServiceEvents,
    store: Rc<SessionProfileStore>,
    prepare_status_source: SessionProfilePrepareStatusSource,
    imports: Option<Rc<SessionProfileImports>>,
    this: Weak<Self>,
}
impl SessionProfileService {
    /// `new SessionProfileService(options)`. Does no I/O.
    pub fn new(options: SessionProfileServiceOptions) -> Rc<Self> {
        let SessionProfileServiceOptions { store, prepare_status, imports } = options;
        Rc::new_cyclic(|this| Self {
            events: SessionProfileServiceEvents::default(),
            store,
            prepare_status_source: prepare_status.unwrap_or_else(|| Rc::new(not_prepared)),
            imports,
            this: this.clone(),
        })
    }

    /// Prepares the store's root and sweeps leftovers of an interrupted write.
    pub async fn init(&self) -> rt::Result<()> {
        self.store.init().await
    }

    /// Every user profile, by name; managed ones (`manifest.managed`) are never listed.
    pub async fn list(&self) -> rt::Result<SessionProfileListResponse> {
        todo!()
    }

    /// One user profile; a managed one answers 404 `PROFILE_NOT_FOUND` like a missing one.
    pub async fn get(&self, profile_id: &str) -> rt::Result<SessionProfileDetail> {
        todo!()
    }

    /// Creates or updates a managed profile (`SessionProfileStore::ensure_managed`) and, when it changed, announces it on
    /// [`events`](Self::events) so the preparation lifecycle (re)prepares it.
    pub async fn ensure_managed(&self, spec: &ManagedProfileSpec) -> rt::Result<EnsuredManagedRevision> {
        todo!()
    }

    /// A new, empty profile.
    pub async fn create(&self, request: CreateSessionProfileRequest) -> rt::Result<SessionProfileDetail> {
        todo!()
    }

    /// Changes the named fields only.
    pub async fn update(&self, profile_id: &str, request: UpdateSessionProfileRequest) -> rt::Result<SessionProfileDetail> {
        todo!()
    }

    /// `options.precondition` (the delete guard) runs in the store's delete step; an error deletes nothing.
    pub async fn remove(&self, profile_id: &str, revision: &str, options: DeleteStoredProfileOptions) -> rt::Result<DeleteSessionProfileResponse> {
        todo!()
    }

    /// The name a deleted profile had (durable across restarts); `None` when unknown. Never fails.
    pub async fn deleted_name(&self, profile_id: &str) -> Option<String> {
        self.store.deleted_name(profile_id).await
    }

    /// A full copy under a new id and name.
    pub async fn duplicate(&self, profile_id: &str, name: Option<&str>) -> rt::Result<SessionProfileDetail> {
        todo!()
    }

    /// One item with its content, secret values masked.
    pub async fn read_item(&self, profile_id: &str, item_id: &str) -> rt::Result<SessionProfileItemDetail> {
        todo!()
    }

    /// Adds an item.
    pub async fn create_item(&self, profile_id: &str, revision: &str, draft: SessionProfileItemDraft) -> rt::Result<SessionProfileMutationResponse> {
        todo!()
    }

    /// Replaces an item's content; its kind cannot change.
    pub async fn update_item(
        &self,
        profile_id: &str,
        item_id: &str,
        revision: &str,
        draft: SessionProfileItemDraft,
    ) -> rt::Result<SessionProfileMutationResponse> {
        todo!()
    }

    /// Turns an item on or off.
    pub async fn set_item_enabled(
        &self,
        profile_id: &str,
        item_id: &str,
        revision: &str,
        enabled: bool,
    ) -> rt::Result<SessionProfileMutationResponse> {
        todo!()
    }

    /// Removes an item; the answer has no `item_id`.
    pub async fn delete_item(&self, profile_id: &str, item_id: &str, revision: &str) -> rt::Result<SessionProfileMutationResponse> {
        todo!()
    }

    /// The instructions (`""` when there are none) and the profile's revision.
    pub async fn read_instructions(&self, profile_id: &str) -> rt::Result<SessionProfileInstructionsResponse> {
        todo!()
    }

    /// `""` removes the instructions.
    pub async fn write_instructions(&self, profile_id: &str, revision: &str, text: &str) -> rt::Result<SessionProfileDetail> {
        todo!()
    }

    /// Each agent's preparation state of the profile's current revision.
    pub async fn prepare_status(&self, profile_id: &str) -> rt::Result<SessionProfilePrepareStatusResponse> {
        todo!()
    }

    // Filling a profile (spec §4.5; `imports.rs`)

    /// See [`SessionProfileImports::global_source`].
    pub async fn global_source(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<SessionProfileGlobalSourceResponse> {
        todo!()
    }

    /// See [`SessionProfileImports::import_from_global`].
    pub async fn import_from_global(
        &self,
        profile_id: &str,
        request: ImportSessionProfileFromGlobalRequest,
    ) -> rt::Result<SessionProfileImportResponse> {
        todo!()
    }

    /// See [`SessionProfileImports::scan_git`].
    pub async fn scan_git(&self, profile_id: &str, url: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// `file_path` stays the caller's.
    pub async fn scan_upload(&self, profile_id: &str, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// The refusals an upload gets before its body is read (no imports, no such profile).
    pub async fn assert_can_scan_upload(&self, profile_id: &str) -> rt::Result<()> {
        todo!()
    }

    /// The refusals a profile import gets before its body is read.
    pub fn assert_can_import_profile(&self) -> rt::Result<()> {
        self.require_imports().map(drop)
    }

    /// See [`SessionProfileImports::take_scan`].
    pub async fn take_scan(
        &self,
        profile_id: &str,
        import_id: &str,
        request: TakeSessionProfileImportRequest,
    ) -> rt::Result<SessionProfileImportResponse> {
        todo!()
    }

    /// See [`SessionProfileImports::copy_from`]; both profiles must be the user's.
    pub async fn copy_from(&self, profile_id: &str, request: CopySessionProfileItemsRequest) -> rt::Result<SessionProfileImportResponse> {
        todo!()
    }

    /// See [`SessionProfileImports::add_plugin`].
    pub async fn add_plugin(&self, profile_id: &str, request: AddSessionProfilePluginRequest) -> rt::Result<SessionProfileImportResponse> {
        todo!()
    }

    /// The profile's portable `.zip`, no secret values (`export.rs`).
    pub async fn export_profile(&self, profile_id: &str) -> rt::Result<ExportedProfile> {
        todo!()
    }

    /// A NEW profile from an export `.zip` at `file_path` (the caller's file).
    pub async fn import_profile(&self, name: &str, file_path: &str) -> rt::Result<ImportSessionProfileResponse> {
        todo!()
    }

    fn require_imports(&self) -> rt::Result<&Rc<SessionProfileImports>> {
        self.imports.as_ref().ok_or_else(|| {
            SessionProfileError::new(503, SessionProfileErrorCode::ImportsUnavailable, "Imports are not available in this daemon.").into()
        })
    }

    /// What `agent` gets from the profile now, WITH secret values. For the preparation lifecycle only: never return it from a route, never log it.
    pub async fn resolve_for_agent(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<ResolvedAgentProfile> {
        todo!()
    }

    /// The composer's catalog for a profile chat of `agent` whose live session has not reported its own (`GET …/catalog`, source `profile`): the
    /// profile's enabled, in-scope skills and commands as the agent loads them (Codex runs a command as a skill; a Claude plugin's skills are
    /// `plugin:skill`) plus the host's `/compact`. Never a Global item. Fails as [`resolve_for_agent`](Self::resolve_for_agent) does
    /// (`PROFILE_NOT_FOUND`, …).
    pub async fn composer_catalog(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<SessionProfileComposerCatalog> {
        todo!()
    }
}

#[async_trait(?Send)]
impl SessionProfileNamesSource for SessionProfileService {
    async fn list(&self) -> rt::Result<SessionProfileListResponse> {
        SessionProfileService::list(self).await
    }
    fn events(&self) -> SessionProfileServiceEvents {
        self.events.clone()
    }
}

/// An event's payload as the bus carries it.
pub(super) fn payload_value(payload: &impl Serialize) -> Value {
    serde_json::to_value(payload).unwrap_or_default()
}

/// Every change to the `/events` bus on `SESSION_PROFILES_CHANNEL`: `sessionProfile.changed {profileId, revision}` and
/// `sessionProfile.deleted {profileId}`. (`sessionProfile.prepareStatus` is the preparation lifecycle's to publish.)
pub fn publish_session_profile_events(service: &SessionProfileService, broadcaster: Rc<dyn EventPublisher>) {
    let publisher = broadcaster.clone();
    service.events.changed.on(move |payload| {
        publisher.publish(SESSION_PROFILES_CHANNEL, SessionProfileEventType::SessionProfileChanged.as_str(), payload_value(payload));
    });
    service.events.deleted.on(move |payload| {
        broadcaster.publish(SESSION_PROFILES_CHANNEL, SessionProfileEventType::SessionProfileDeleted.as_str(), payload_value(payload));
    });
}
