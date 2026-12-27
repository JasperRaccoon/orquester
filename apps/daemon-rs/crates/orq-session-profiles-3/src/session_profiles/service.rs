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
use indexmap::IndexMap;
use orq_adapter_claude_1::agent_host::adapters::claude::skills::discover_claude_plugin_skills;
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{FrontmatterYamlOptions, frontmatter_to_json, parse_markdown_document};
use orq_api_5::api_pkg::{
    AddSessionProfilePluginRequest, CopySessionProfileItemsRequest, CreateSessionProfileRequest, DeleteSessionProfileResponse, HookView,
    ImportSessionProfileFromGlobalRequest, ImportSessionProfileResponse, MarkdownDocumentView, McpServerView, McpTransport,
    ProfileImportScanResponse, SESSION_PROFILE_AGENTS, SESSION_PROFILE_ITEM_KINDS, SESSION_PROFILES_CHANNEL, SecretEntryView,
    SessionProfileAgentId, SessionProfileChangedPayload, SessionProfileDeletedPayload, SessionProfileDetail, SessionProfileErrorCode,
    SessionProfileEventType, SessionProfileGlobalSourceResponse, SessionProfileImportResponse, SessionProfileInstructionsResponse,
    SessionProfileItem, SessionProfileItemCount, SessionProfileItemDetail, SessionProfileItemDraft, SessionProfileItemError,
    SessionProfileItemKind, SessionProfileItemUnsupported, SessionProfileListResponse, SessionProfileMutationResponse,
    SessionProfilePluginSource, SessionProfilePluginSourceType, SessionProfilePluginView, SessionProfilePrepareState,
    SessionProfilePrepareStatus, SessionProfilePrepareStatusResponse, SessionProfileSummary, TakeSessionProfileImportRequest,
    UpdateSessionProfileRequest,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{Skill, SlashCommand, SlashCommandInput};
use orq_config_3::config_pkg::{
    SessionProfileHookRecord, SessionProfileItemEntry, SessionProfileItemRecord, SessionProfileItemRecordBody, SessionProfileManifestRecord,
    SessionProfileMcpRecord, SessionProfileMcpTransport, SessionProfilePluginSourceRecord,
    SessionProfilePluginSourceType as StoredPluginSourceType, read_session_profile_plugin_source,
};
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::session_profiles::errors::{SessionProfileError, session_profile_errors};
use orq_root_3::session_profiles::resolve::{
    ResolvedAgentProfile, item_unsupported_reason, resolve_for_agent, resolve_session_profile_settings, wire_scope,
};
use orq_session_profiles_1::session_profiles::store::{
    CreatedStoredItem, DeleteStoredProfileOptions, EnsuredManagedProfile, ManagedProfileSpec, SessionProfileStore, StoredSessionProfile,
    StoredSessionProfileDocument, StoredSessionProfileItem, StoredSessionProfileList, is_managed,
};
use orq_session_profiles_2::session_profiles::imports::{ExportedProfile, ImportedProfile, SessionProfileImports, StoredImportResult};
use rt::events::Emitter;
use rt::intl::locale_compare;
use rt::json::Value;
use rt::str16;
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
        let StoredSessionProfileList { profiles, errors } = self.store.list().await?;
        let mut profiles: Vec<_> = profiles.iter().filter(|profile| !is_managed(&profile.manifest)).map(|profile| self.summary(profile)).collect();
        rt::sort::sort_by(&mut profiles, |a, b| locale_compare(&a.name, &b.name));
        Ok(SessionProfileListResponse { profiles, errors })
    }

    /// One user profile; a managed one answers 404 `PROFILE_NOT_FOUND` like a missing one.
    pub async fn get(&self, profile_id: &str) -> rt::Result<SessionProfileDetail> {
        let profile = self.store.read(profile_id).await?;
        if is_managed(&profile.manifest) {
            return Err(session_profile_errors::not_found(profile_id).into());
        }
        Ok(self.detail(&profile))
    }

    /// Creates or updates a managed profile (`SessionProfileStore::ensure_managed`) and, when it changed, announces it on
    /// [`events`](Self::events) so the preparation lifecycle (re)prepares it.
    pub async fn ensure_managed(&self, spec: &ManagedProfileSpec) -> rt::Result<EnsuredManagedRevision> {
        let (this, spec) = (self.this(), spec.clone());
        rt::spawn(async move {
            let EnsuredManagedProfile { profile, changed } = this.store.ensure_managed(&spec).await?;
            let SessionProfileManifestRecord { id: profile_id, revision, .. } = profile.manifest;
            let revision = revision.to_string();
            if changed {
                this.events.changed.emit(&SessionProfileChangedPayload { profile_id: profile_id.clone(), revision: revision.clone() });
            }
            Ok(EnsuredManagedRevision { profile_id, revision, changed })
        })
        .await
    }

    /// A new, empty profile.
    pub async fn create(&self, request: CreateSessionProfileRequest) -> rt::Result<SessionProfileDetail> {
        self.changing(async move |store| store.create(request.into()).await).await
    }

    /// Changes the named fields only.
    pub async fn update(&self, profile_id: &str, request: UpdateSessionProfileRequest) -> rt::Result<SessionProfileDetail> {
        let (profile_id, revision) = (profile_id.to_owned(), request.revision.clone());
        self.changing(async move |store| store.update(&profile_id, &revision, request.into()).await).await
    }

    /// `options.precondition` (the delete guard) runs in the store's delete step; an error deletes nothing.
    pub async fn remove(&self, profile_id: &str, revision: &str, options: DeleteStoredProfileOptions) -> rt::Result<DeleteSessionProfileResponse> {
        let (this, profile_id, revision) = (self.this(), profile_id.to_owned(), revision.to_owned());
        rt::spawn(async move {
            this.store.delete(&profile_id, &revision, options).await?;
            this.events.deleted.emit(&SessionProfileDeletedPayload { profile_id: profile_id.clone() });
            Ok(DeleteSessionProfileResponse { profile_id, deleted: true })
        })
        .await
    }

    /// The name a deleted profile had (durable across restarts); `None` when unknown. Never fails.
    pub async fn deleted_name(&self, profile_id: &str) -> Option<String> {
        self.store.deleted_name(profile_id).await
    }

    /// A full copy under a new id and name.
    pub async fn duplicate(&self, profile_id: &str, name: Option<&str>) -> rt::Result<SessionProfileDetail> {
        let (profile_id, name) = (profile_id.to_owned(), name.map(str::to_owned));
        self.changing(async move |store| store.duplicate(&profile_id, name.as_deref()).await).await
    }

    /// One item with its content, secret values masked.
    pub async fn read_item(&self, profile_id: &str, item_id: &str) -> rt::Result<SessionProfileItemDetail> {
        self.assert_user_profile(profile_id).await?;
        let StoredSessionProfileItem { record, document, files, cached } = self.store.read_item(profile_id, item_id).await?;
        let Some(item) = to_wire_item(&record, cached == Some(true)) else {
            let message = format!("Item \"{item_id}\" applies to no agent this build knows.");
            return Err(session_profile_errors::invalid_item(message).into());
        };
        let document = || {
            let StoredSessionProfileDocument { frontmatter, body } = document.unwrap_or_default();
            MarkdownDocumentView { frontmatter: frontmatter_to_json(&frontmatter), body }
        };
        Ok(match item.kind {
            SessionProfileItemKind::Skill => {
                SessionProfileItemDetail::Skill { item, document: document(), files: Some(files.unwrap_or_default()) }
            }
            SessionProfileItemKind::Command => SessionProfileItemDetail::Command { item, document: document(), files: None },
            SessionProfileItemKind::Mcp => {
                let mcp = item.mcp.clone().unwrap_or_default();
                SessionProfileItemDetail::Mcp { item, mcp }
            }
            SessionProfileItemKind::Hook => {
                let hook = item.hook.clone().unwrap_or_default();
                SessionProfileItemDetail::Hook { item, hook }
            }
            SessionProfileItemKind::Plugin => {
                let plugin = item.plugin.clone().unwrap_or_default();
                SessionProfileItemDetail::Plugin { item, plugin }
            }
        })
    }

    /// Adds an item.
    pub async fn create_item(&self, profile_id: &str, revision: &str, draft: SessionProfileItemDraft) -> rt::Result<SessionProfileMutationResponse> {
        let (this, profile_id, revision) = (self.this(), profile_id.to_owned(), revision.to_owned());
        rt::spawn(async move {
            let CreatedStoredItem { profile, item_id } = this.store.create_item(&profile_id, &revision, draft).await?;
            Ok(SessionProfileMutationResponse { profile: this.changed(&profile), item_id: Some(item_id) })
        })
        .await
    }

    /// Replaces an item's content; its kind cannot change.
    pub async fn update_item(
        &self,
        profile_id: &str,
        item_id: &str,
        revision: &str,
        draft: SessionProfileItemDraft,
    ) -> rt::Result<SessionProfileMutationResponse> {
        let (profile_id, item, revision) = (profile_id.to_owned(), item_id.to_owned(), revision.to_owned());
        let profile = self.changing(async move |store| store.update_item(&profile_id, &item, &revision, draft).await).await?;
        Ok(SessionProfileMutationResponse { profile, item_id: Some(item_id.to_owned()) })
    }

    /// Turns an item on or off.
    pub async fn set_item_enabled(
        &self,
        profile_id: &str,
        item_id: &str,
        revision: &str,
        enabled: bool,
    ) -> rt::Result<SessionProfileMutationResponse> {
        let (profile_id, item, revision) = (profile_id.to_owned(), item_id.to_owned(), revision.to_owned());
        let profile = self.changing(async move |store| store.set_item_enabled(&profile_id, &item, &revision, enabled).await).await?;
        Ok(SessionProfileMutationResponse { profile, item_id: Some(item_id.to_owned()) })
    }

    /// Removes an item; the answer has no `item_id`.
    pub async fn delete_item(&self, profile_id: &str, item_id: &str, revision: &str) -> rt::Result<SessionProfileMutationResponse> {
        let (profile_id, item_id, revision) = (profile_id.to_owned(), item_id.to_owned(), revision.to_owned());
        let profile = self.changing(async move |store| store.delete_item(&profile_id, &item_id, &revision).await).await?;
        Ok(SessionProfileMutationResponse { profile, item_id: None })
    }

    /// The instructions (`""` when there are none) and the profile's revision.
    pub async fn read_instructions(&self, profile_id: &str) -> rt::Result<SessionProfileInstructionsResponse> {
        self.assert_user_profile(profile_id).await?;
        self.store.read_instructions(profile_id).await
    }

    /// `""` removes the instructions.
    pub async fn write_instructions(&self, profile_id: &str, revision: &str, text: &str) -> rt::Result<SessionProfileDetail> {
        let (profile_id, revision, text) = (profile_id.to_owned(), revision.to_owned(), text.to_owned());
        self.changing(async move |store| store.write_instructions(&profile_id, &revision, &text).await).await
    }

    /// Each agent's preparation state of the profile's current revision.
    pub async fn prepare_status(&self, profile_id: &str) -> rt::Result<SessionProfilePrepareStatusResponse> {
        let StoredSessionProfile { manifest, .. } = self.store.read(profile_id).await?;
        if is_managed(&manifest) {
            return Err(session_profile_errors::not_found(profile_id).into());
        }
        let revision = manifest.revision.to_string();
        let agents = (self.prepare_status_source)(SessionProfileRevisionRef { profile_id, revision: &revision, updated_at: &manifest.updated_at });
        Ok(SessionProfilePrepareStatusResponse { profile_id: profile_id.to_owned(), revision, agents })
    }

    // Filling a profile (spec §4.5; `imports.rs`)

    /// See [`SessionProfileImports::global_source`].
    pub async fn global_source(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<SessionProfileGlobalSourceResponse> {
        let imports = self.require_imports()?;
        self.assert_user_profile(profile_id).await?;
        imports.global_source(profile_id, agent).await
    }

    /// See [`SessionProfileImports::import_from_global`].
    pub async fn import_from_global(
        &self,
        profile_id: &str,
        request: ImportSessionProfileFromGlobalRequest,
    ) -> rt::Result<SessionProfileImportResponse> {
        let id = profile_id.to_owned();
        self.importing(profile_id, None, async move |imports| imports.import_from_global(&id, request).await).await
    }

    /// See [`SessionProfileImports::scan_git`].
    pub async fn scan_git(&self, profile_id: &str, url: &str) -> rt::Result<ProfileImportScanResponse> {
        let imports = self.require_imports()?;
        self.assert_user_profile(profile_id).await?;
        imports.scan_git(profile_id, url).await
    }

    /// `file_path` stays the caller's.
    pub async fn scan_upload(&self, profile_id: &str, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        let imports = self.require_imports()?;
        self.assert_user_profile(profile_id).await?;
        imports.scan_upload(profile_id, name, file_path).await
    }

    /// The refusals an upload gets before its body is read (no imports, no such profile).
    pub async fn assert_can_scan_upload(&self, profile_id: &str) -> rt::Result<()> {
        self.require_imports()?.assert_can_scan(profile_id).await?;
        self.assert_user_profile(profile_id).await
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
        let (id, import_id) = (profile_id.to_owned(), import_id.to_owned());
        self.importing(profile_id, None, async move |imports| imports.take_scan(&id, &import_id, request).await).await
    }

    /// See [`SessionProfileImports::copy_from`]; both profiles must be the user's.
    pub async fn copy_from(&self, profile_id: &str, request: CopySessionProfileItemsRequest) -> rt::Result<SessionProfileImportResponse> {
        let (id, from) = (profile_id.to_owned(), request.from_profile_id.clone());
        self.importing(profile_id, Some(&from), async move |imports| imports.copy_from(&id, request).await).await
    }

    /// See [`SessionProfileImports::add_plugin`].
    pub async fn add_plugin(&self, profile_id: &str, request: AddSessionProfilePluginRequest) -> rt::Result<SessionProfileImportResponse> {
        let id = profile_id.to_owned();
        self.importing(profile_id, None, async move |imports| imports.add_plugin(&id, request.into()).await).await
    }

    /// The profile's portable `.zip`, no secret values (`export.rs`).
    pub async fn export_profile(&self, profile_id: &str) -> rt::Result<ExportedProfile> {
        let imports = self.require_imports()?;
        self.assert_user_profile(profile_id).await?;
        imports.export_profile(profile_id).await
    }

    /// A NEW profile from an export `.zip` at `file_path` (the caller's file).
    pub async fn import_profile(&self, name: &str, file_path: &str) -> rt::Result<ImportSessionProfileResponse> {
        let (this, name, file_path) = (self.this(), name.to_owned(), file_path.to_owned());
        rt::spawn(async move {
            let ImportedProfile { profile, notes } = this.require_imports()?.import_profile(&name, &file_path).await?;
            Ok(ImportSessionProfileResponse { profile: this.changed(&profile), notes })
        })
        .await
    }

    fn this(&self) -> Rc<Self> {
        self.this.upgrade().expect("a service is only used through its Rc")
    }

    /// Runs one store mutation to its end and announces the profile it answers.
    async fn changing(
        &self,
        mutate: impl AsyncFnOnce(Rc<SessionProfileStore>) -> rt::Result<StoredSessionProfile> + 'static,
    ) -> rt::Result<SessionProfileDetail> {
        let this = self.this();
        rt::spawn(async move {
            let profile = mutate(this.store.clone()).await?;
            Ok(this.changed(&profile))
        })
        .await
    }

    /// [`changing`](Self::changing) for an import into the user profile `profile_id` (`from`: another one it reads).
    async fn importing(
        &self,
        profile_id: &str,
        from: Option<&str>,
        import: impl AsyncFnOnce(Rc<SessionProfileImports>) -> rt::Result<StoredImportResult> + 'static,
    ) -> rt::Result<SessionProfileImportResponse> {
        let (this, profile_id, from) = (self.this(), profile_id.to_owned(), from.map(str::to_owned));
        rt::spawn(async move {
            let imports = this.require_imports()?.clone();
            this.assert_user_profile(&profile_id).await?;
            if let Some(from) = from {
                this.assert_user_profile(&from).await?;
            }
            let StoredImportResult { profile, item_ids, notes } = import(imports).await?;
            Ok(SessionProfileImportResponse { profile: this.changed(&profile), item_ids, notes })
        })
        .await
    }

    /// A user route on a managed profile (`manifest.managed`) answers 404, as for a missing one.
    async fn assert_user_profile(&self, profile_id: &str) -> rt::Result<()> {
        if is_managed(&self.store.read(profile_id).await?.manifest) {
            return Err(session_profile_errors::not_found(profile_id).into());
        }
        Ok(())
    }

    fn require_imports(&self) -> rt::Result<&Rc<SessionProfileImports>> {
        self.imports.as_ref().ok_or_else(|| {
            SessionProfileError::new(503, SessionProfileErrorCode::ImportsUnavailable, "Imports are not available in this daemon.").into()
        })
    }

    /// What `agent` gets from the profile now, WITH secret values. For the preparation lifecycle only: never return it from a route, never log it.
    pub async fn resolve_for_agent(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<ResolvedAgentProfile> {
        Ok(resolve_for_agent(&self.store.read_source(profile_id).await?, agent))
    }

    /// The composer's catalog for a profile chat of `agent` whose live session has not reported its own (`GET …/catalog`, source `profile`): the
    /// profile's enabled, in-scope skills and commands as the agent loads them (Codex runs a command as a skill; a Claude plugin's skills are
    /// `plugin:skill`) plus the host's `/compact`. Never a Global item. Fails as [`resolve_for_agent`](Self::resolve_for_agent) does
    /// (`PROFILE_NOT_FOUND`, …).
    pub async fn composer_catalog(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<SessionProfileComposerCatalog> {
        let resolved = self.resolve_for_agent(profile_id, agent).await?;
        let described = |description: &Option<String>| description.as_deref().map(str16::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        let profile_skill = |name: &str, path: &str, description: &Option<String>| Skill {
            name: name.to_owned(),
            path: path.to_owned(),
            enabled: true,
            scope: Some("profile".into()),
            description: described(description),
            ..Default::default()
        };
        let mut skills: Vec<Skill> =
            resolved.skills.iter().map(|skill| profile_skill(&skill.name, &skill.skill_file, &skill.description)).collect();
        let compact = "Compact this conversation's context.".to_owned();
        let mut slash_commands = vec![SlashCommand { name: "compact".to_owned(), description: Some(compact), input: None, origin: rt::Origin::new() }];
        for command in &resolved.commands {
            if agent == SessionProfileAgentId::Codex {
                skills.push(profile_skill(&command.name, &command.file, &command.description));
                continue;
            }
            let input = command_argument_hint(&command.file).await.map(|hint| SlashCommandInput { hint, origin: rt::Origin::new() });
            slash_commands.push(SlashCommand { name: command.name.clone(), description: described(&command.description), input, origin: rt::Origin::new() });
        }
        if agent == SessionProfileAgentId::Claude && !resolved.plugins.is_empty() {
            // The profile's Claude plugins' skills, `plugin:skill` as the session loads them: the cache dir is `plugins/<itemId>` like the
            // prepared copy, so a plugin without a manifest name is named by the same directory in both.
            let cache_dirs: Vec<String> = resolved.plugins.iter().map(|plugin| plugin.cache_dir.clone()).collect();
            let mut plugin_skills = discover_claude_plugin_skills(&cache_dirs).await;
            plugin_skills.retain(|skill| !skills.iter().any(|taken| taken.name == skill.name));
            skills.extend(plugin_skills);
        }
        Ok(SessionProfileComposerCatalog { slash_commands, skills })
    }

    /// Announces a mutated profile and answers it as the wire shows it.
    fn changed(&self, profile: &StoredSessionProfile) -> SessionProfileDetail {
        let detail = self.detail(profile);
        let SessionProfileSummary { id, revision, .. } = &detail.summary;
        self.events.changed.emit(&SessionProfileChangedPayload { profile_id: id.clone(), revision: revision.clone() });
        detail
    }

    fn summary(&self, profile: &StoredSessionProfile) -> SessionProfileSummary {
        let StoredSessionProfile { manifest, items, has_instructions, .. } = profile;
        let mut counts: IndexMap<SessionProfileItemKind, SessionProfileItemCount> =
            SESSION_PROFILE_ITEM_KINDS.iter().map(|kind| (*kind, SessionProfileItemCount::default())).collect();
        for record in items.iter().filter_map(SessionProfileItemEntry::record) {
            let count = counts.entry(item_kind(record)).or_default();
            count.total += 1;
            count.enabled += i64::from(record.enabled);
        }
        let revision = manifest.revision.to_string();
        let preparation =
            (self.prepare_status_source)(SessionProfileRevisionRef { profile_id: &manifest.id, revision: &revision, updated_at: &manifest.updated_at });
        SessionProfileSummary {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            icon: manifest.icon.clone(),
            description: manifest.description.clone(),
            revision,
            created_at: manifest.created_at.clone(),
            updated_at: manifest.updated_at.clone(),
            counts,
            has_instructions: *has_instructions,
            preparation,
        }
    }

    fn detail(&self, profile: &StoredSessionProfile) -> SessionProfileDetail {
        let (mut items, mut item_errors) = (Vec::new(), Vec::new());
        for entry in &profile.items {
            match entry {
                SessionProfileItemEntry::Unreadable { error, id, .. } => {
                    item_errors.push(SessionProfileItemError { item_id: id.clone().filter(|id| !id.is_empty()), message: error.clone() });
                }
                SessionProfileItemEntry::Ok { record } => match to_wire_item(record, profile.cached_plugins.contains(&record.id)) {
                    Some(item) => items.push(item),
                    None => {
                        let message = "It applies to no agent this build knows.".to_owned();
                        item_errors.push(SessionProfileItemError { item_id: Some(record.id.clone()), message });
                    }
                },
            }
        }
        let settings = resolve_session_profile_settings(Some(&profile.manifest.settings));
        SessionProfileDetail { summary: self.summary(profile), settings, items, item_errors }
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

/// The wire's name of a stored record's kind.
fn item_kind(record: &SessionProfileItemRecord) -> SessionProfileItemKind {
    match record.body {
        SessionProfileItemRecordBody::Skill => SessionProfileItemKind::Skill,
        SessionProfileItemRecordBody::Command => SessionProfileItemKind::Command,
        SessionProfileItemRecordBody::Mcp { .. } => SessionProfileItemKind::Mcp,
        SessionProfileItemRecordBody::Hook { .. } => SessionProfileItemKind::Hook,
        SessionProfileItemRecordBody::Plugin { .. } => SessionProfileItemKind::Plugin,
    }
}

/// A stored record as the wire shows it, secret values masked. `None` when its scope names no known agent.
fn to_wire_item(record: &SessionProfileItemRecord, cached: bool) -> Option<SessionProfileItem> {
    let agents = wire_scope(&record.agents)?;
    let unsupported: Vec<_> = agents
        .agents()
        .unwrap_or(SESSION_PROFILE_AGENTS)
        .iter()
        .filter_map(|agent| Some(SessionProfileItemUnsupported { agent: *agent, reason: item_unsupported_reason(record, *agent)? }))
        .collect();
    let mut item = SessionProfileItem {
        id: record.id.clone(),
        kind: item_kind(record),
        name: record.name.clone(),
        enabled: record.enabled,
        agents,
        description: record.description.clone(),
        unsupported: (!unsupported.is_empty()).then_some(unsupported),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        mcp: None,
        hook: None,
        plugin: None,
    };
    match &record.body {
        SessionProfileItemRecordBody::Skill | SessionProfileItemRecordBody::Command => {}
        SessionProfileItemRecordBody::Mcp { mcp } => item.mcp = Some(mcp_view(&record.name, mcp)),
        SessionProfileItemRecordBody::Hook { hook } => {
            let SessionProfileHookRecord { event, matcher, command, timeout_sec, .. } = hook.clone();
            item.hook = Some(HookView { event, matcher, command, timeout_sec });
        }
        SessionProfileItemRecordBody::Plugin { plugin } => {
            item.plugin = Some(SessionProfilePluginView {
                name: record.name.clone(),
                marketplace: plugin.marketplace.clone(),
                version: plugin.version.clone(),
                cached,
                source: read_session_profile_plugin_source(plugin.source.as_ref()).map(plugin_source_view),
            });
        }
    }
    Some(item)
}

/// A stored plugin provenance with only its known fields.
fn plugin_source_view(source: SessionProfilePluginSourceRecord) -> SessionProfilePluginSource {
    let SessionProfilePluginSourceRecord { r#type, marketplace, commit, url, r#ref, copied_at, .. } = source;
    let r#type = match r#type {
        StoredPluginSourceType::Marketplace => SessionProfilePluginSourceType::Marketplace,
        StoredPluginSourceType::Global => SessionProfilePluginSourceType::Global,
    };
    SessionProfilePluginSource { r#type, marketplace, commit, url, r#ref, copied_at }
}

/// The MCP server with its env and header KEYS only (`{key, set: true}`): values never leave the store.
fn mcp_view(name: &str, mcp: &SessionProfileMcpRecord) -> McpServerView {
    let keys = |keys: &Option<Vec<String>>| {
        let keys = keys.as_ref().filter(|keys| !keys.is_empty())?;
        Some(keys.iter().map(|key| SecretEntryView { key: key.clone(), set: true }).collect())
    };
    McpServerView {
        name: name.to_owned(),
        transport: match mcp.transport {
            SessionProfileMcpTransport::Stdio => McpTransport::Stdio,
            SessionProfileMcpTransport::Http => McpTransport::Http,
            SessionProfileMcpTransport::Sse => McpTransport::Sse,
        },
        command: mcp.command.clone(),
        args: mcp.args.clone(),
        cwd: mcp.cwd.clone(),
        env: keys(&mcp.env_keys),
        url: mcp.url.clone(),
        headers: keys(&mcp.header_keys),
        advanced: mcp.advanced.clone(),
        // boxes: "Run in box".
        run_in_box: (mcp.run_in_box == Some(true)).then_some(true),
    }
}

/// A command file's `argument-hint`, when it has one that reads.
async fn command_argument_hint(file: &str) -> Option<String> {
    let text = rt::fs::read_file_to_string(file).await.ok()?;
    let document = parse_markdown_document(&text, FrontmatterYamlOptions::default()).ok()?;
    let hint = str16::trim(document.frontmatter.get("argument-hint")?.as_str()?);
    (!hint.is_empty()).then(|| hint.to_owned())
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

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
