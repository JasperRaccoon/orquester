//! Port of apps/daemon/src/session-profiles/knowledge.test.ts
//!
//! Agent Profiles × Knowledge Graph: `settings.knowledgeCollections` (and `knowledgeGraphs`), created, replaced, validated, shown on the wire,
//! kept by duplicate and export/import, tolerated when missing, stale or unreadable, and the plugin's reads of it.
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject};
use orq_agent_profile_1::agent_profile::import::ProfileImportTake;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PluginSourceLocation, PortableItem};
use orq_api_5::api_pkg::{
    AgentProfileSnapshot, CreateSessionProfileRequest, KnowledgeProfileRef, ProfileImportScanResponse, ProfileInstructionsResponse, ProfileItemDetail,
    SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX, SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX, SessionProfileAgentId, SessionProfileDetail,
    SessionProfileSettingsDraft, UpdateSessionProfileRequest, session_profile_routes as routes,
};
use orq_config_3::config_pkg::session_profile_dir;
use orq_mcp_7::session_profiles::routes::{SessionProfileRouteDeps, register_session_profile_routes};
use orq_root_3::session_profiles::errors::SessionProfileError;
use orq_root_3::session_profiles::layout::profile_layout;
use orq_session_profiles_1::session_profiles::knowledge::{
    ProfileKnowledgeSelection, profile_knowledge_collections, profile_knowledge_selection, profiles_for_collection,
};
use orq_session_profiles_1::session_profiles::store::{
    CreateStoredProfileInput, SessionProfileStore, SessionProfileStoreOptions, UpdateStoredProfileInput,
};
use orq_session_profiles_2::session_profiles::imports::{
    SessionProfileGlobalConfig, SessionProfileImports, SessionProfileImportsOptions, SessionProfileScanner,
};
use orq_session_profiles_3::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions};
use rt::date::Date;
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs, json, sort};
use serde_json::{Value, json};
use std::cell::Cell;
use std::fmt::Debug;
use std::rc::Rc;

/// The Global config and the scanner nothing here reaches: export / import only use the store and the work dir.
struct Unreached;
#[async_trait(?Send)]
impl SessionProfileGlobalConfig for Unreached {
    async fn snapshot(&self, _agent: SessionProfileAgentId) -> Result<AgentProfileSnapshot> {
        unreachable!()
    }
    async fn read_item(&self, _agent: SessionProfileAgentId, _id: &str) -> Result<ProfileItemDetail> {
        unreachable!()
    }
    async fn read_instructions(&self, _agent: SessionProfileAgentId) -> Result<ProfileInstructionsResponse> {
        unreachable!()
    }
    async fn export_item(&self, _agent: SessionProfileAgentId, _id: &str) -> Result<PortableItem> {
        unreachable!()
    }
    async fn plugin_source(&self, _agent: SessionProfileAgentId, _marketplace: &str, _plugin: &str) -> Result<PluginSourceLocation> {
        unreachable!()
    }
}
#[async_trait(?Send)]
impl SessionProfileScanner for Unreached {
    async fn scan_git(&self, _url: &str) -> Result<ProfileImportScanResponse> {
        unreachable!()
    }
    async fn scan_upload(&self, _name: &str, _file_path: &str) -> Result<ProfileImportScanResponse> {
        unreachable!()
    }
    async fn take(&self, _import_id: &str, _picks: &[String]) -> Result<ProfileImportTake> {
        unreachable!()
    }
}

struct Setup {
    appdir: TempDir,
    store: Rc<SessionProfileStore>,
    service: Rc<SessionProfileService>,
}
impl Setup {
    async fn new() -> Self {
        let appdir = temp_dir("orq-profile-knowledge-");
        let n = Cell::new(0);
        let store = SessionProfileStore::new(SessionProfileStoreOptions {
            appdir: appdir.path().to_owned(),
            now: Some(Rc::new(|| Date::parse("2026-10-23T12:00:00.000Z"))),
            new_id: Some(Rc::new(move || {
                n.set(n.get() + 1);
                format!("id-{}", n.get())
            })),
        });
        store.init().await.unwrap();
        let unreached = Rc::new(Unreached);
        let options = SessionProfileImportsOptions::new(store.clone(), unreached.clone(), unreached, appdir.join("imports"));
        let imports = Some(SessionProfileImports::new(options));
        let service = SessionProfileService::new(SessionProfileServiceOptions { imports, ..SessionProfileServiceOptions::new(store.clone()) });
        Self { appdir, store, service }
    }
    async fn create(&self, name: &str, settings: Option<SessionProfileSettingsDraft>) -> SessionProfileDetail {
        self.service.create(CreateSessionProfileRequest { name: name.into(), settings, ..Default::default() }).await.unwrap()
    }
    async fn update(&self, from: &SessionProfileDetail, settings: SessionProfileSettingsDraft) -> Result<SessionProfileDetail> {
        let request = UpdateSessionProfileRequest { revision: from.revision.clone(), settings: Some(settings), ..Default::default() };
        self.service.update(&from.id, request).await
    }
    /// The stored profile's id.
    async fn stored(&self, name: &str, settings: Option<SessionProfileSettingsDraft>) -> String {
        self.store.create(CreateStoredProfileInput { name: name.into(), settings, ..Default::default() }).await.unwrap().manifest.id.clone()
    }
    fn manifest(&self, id: &str) -> String {
        profile_layout(&session_profile_dir(self.appdir.path(), id).unwrap()).manifest
    }
    async fn ticked(&self, id: &str) -> Option<Vec<String>> {
        profile_knowledge_collections(&*self.store, id).await.unwrap()
    }
    async fn selection(&self, id: &str) -> Option<ProfileKnowledgeSelection> {
        profile_knowledge_selection(&*self.store, id).await.unwrap()
    }
}

const SEO: &str = "kc_seo0000000";
const ADS: &str = "kc_ads0000000";

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|&id| id.to_owned()).collect()
}
fn collections(list: &[&str]) -> SessionProfileSettingsDraft {
    SessionProfileSettingsDraft { knowledge_collections: Some(ids(list)), ..Default::default() }
}
fn graphs(list: &[&str]) -> SessionProfileSettingsDraft {
    SessionProfileSettingsDraft { knowledge_graphs: Some(ids(list)), ..Default::default() }
}
fn numbered(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|index| format!("{prefix}_{index}")).collect()
}

/// `assert.rejects(…, error => error.code === "INVALID_REQUEST")`.
#[track_caller]
fn invalid_request<T: Debug>(result: Result<T>) {
    let error = result.unwrap_err();
    assert_eq!(error.downcast_ref::<SessionProfileError>().map(|error| error.code.as_str()), Some("INVALID_REQUEST"), "{error}");
}

/// Whether the wire shape of the profile's settings has `key`.
fn has_setting(profile: &SessionProfileDetail, key: &str) -> bool {
    json::to_value(profile)["settings"].get(key).is_some()
}

async fn read_json(path: &str) -> Value {
    json::parse(&fs::read_file_to_string(path).await.unwrap()).unwrap()
}
async fn write_json(path: &str, value: &Value) {
    fs::write_file(path, json::stringify(value)).await.unwrap();
}

// settings.knowledgeCollections

/// absent is none ticked; create and update replace the list (deduplicated); the wire shows it
#[rt::test]
async fn collections_absent_is_none_and_updates_replace() {
    let h = Setup::new().await;
    let bare = h.create("Plain", None).await;
    assert!(!has_setting(&bare, "knowledgeCollections"), "never set: absent on the wire (none ticked)");
    assert_eq!(h.ticked(&bare.id).await, Some(vec![]));

    let created = h.create("SaaS expert", Some(collections(&[SEO, ADS, SEO]))).await;
    assert_eq!(created.settings.knowledge_collections, Some(ids(&[SEO, ADS])));
    assert!(created.settings.claude_workflow_tool, "the other settings keep their defaults");

    let updated = h.update(&created, collections(&[ADS])).await.unwrap();
    assert_eq!(updated.settings.knowledge_collections, Some(ids(&[ADS])));
    // Another setting changed alone leaves the list as it was.
    let other = h.update(&updated, SessionProfileSettingsDraft { claude_workflow_tool: Some(false), ..Default::default() }).await.unwrap();
    assert_eq!(other.settings.knowledge_collections, Some(ids(&[ADS])));
    let cleared = h.update(&other, collections(&[])).await.unwrap();
    assert_eq!(cleared.settings.knowledge_collections, Some(vec![]));
    assert_eq!(h.ticked(&created.id).await, Some(vec![]));
}

/// refuses what is not a list of collection ids, or too many
#[rt::test]
async fn collections_refuses_bad_ids_and_too_many() {
    let h = Setup::new().await;
    let profile = h.store.create(CreateStoredProfileInput { name: "P".into(), ..Default::default() }).await.unwrap();
    for bad in [ids(&["../x"]), ids(&["has space"]), ids(&[""]), numbered("kc", SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX + 1)] {
        let settings = Some(SessionProfileSettingsDraft { knowledge_collections: Some(bad), ..Default::default() });
        let patch = UpdateStoredProfileInput { settings, ..Default::default() };
        invalid_request(h.store.update(&profile.manifest.id, &profile.manifest.revision.to_string(), patch).await);
    }
}

/// the route validates the field (400) and saves a good one
#[rt::test]
async fn collections_route_validates_and_saves() {
    let h = Setup::new().await;
    let app = Fastify::new(FastifyOptions::default());
    let deps = SessionProfileRouteDeps { service: h.service.clone(), imports_dir: h.appdir.join("uploads"), workflow_references: None };
    register_session_profile_routes(&app, deps);
    app.ready().await.unwrap();
    let request = Inject::post(routes::LIST).payload(json!({"name": "Mobile", "settings": {"knowledgeCollections": [SEO]}}));
    let created: SessionProfileDetail = app.inject(request).await.unwrap().json_as().unwrap();
    assert_eq!(created.settings.knowledge_collections, Some(ids(&[SEO])));
    let put = async |knowledge_collections: Value| {
        let payload = json!({"revision": created.revision, "settings": {"knowledgeCollections": knowledge_collections}});
        app.inject(Inject::put(routes::profile(&created.id)).payload(payload)).await.unwrap()
    };
    for bad in [json!("kc_seo0000000"), json!([1]), json!(["a/b"])] {
        assert_eq!(put(bad.clone()).await.status_code, 400, "{bad}");
    }
    let ok = put(json!([ADS, SEO])).await;
    assert_eq!(ok.status_code, 200, "{}", ok.body());
    assert_eq!(ok.json().unwrap()["settings"]["knowledgeCollections"], json!([ADS, SEO]));
    app.close().await.unwrap();
}

/// duplicate and export/import keep the ticked ids (stale ones too: they are ignored where used)
#[rt::test]
async fn collections_duplicate_and_export_keep_the_ids() {
    let h = Setup::new().await;
    let kept = Some(ids(&[SEO, "kc_deleted000"]));
    let profile = h.create("Growth", Some(collections(&[SEO, "kc_deleted000"]))).await;
    let copy = h.service.duplicate(&profile.id, None).await.unwrap();
    assert_eq!(copy.settings.knowledge_collections, kept);
    let exported = h.service.export_profile(&profile.id).await.unwrap();
    let zip_path = h.appdir.join(&exported.file_name);
    fs::write_file(&zip_path, &exported.data).await.unwrap();
    let imported = h.service.import_profile(&exported.file_name, &zip_path).await.unwrap();
    assert_eq!(imported.profile.settings.knowledge_collections, kept);
    assert_eq!(h.ticked(&imported.profile.id).await, kept);
}

/// a hand-edited or newer value is kept through a rewrite and reads as none ticked (or its ids only)
#[rt::test]
async fn collections_hand_edited_value_is_kept() {
    let h = Setup::new().await;
    let id = h.stored("Edited", None).await;
    let file = h.manifest(&id);
    let mut raw = read_json(&file).await;
    raw["settings"] = json!({"knowledgeCollections": "all", "futureSetting": 1});
    write_json(&file, &raw).await;
    assert_eq!(h.ticked(&id).await, Some(vec![]));
    assert_eq!(h.service.get(&id).await.unwrap().settings.knowledge_collections, Some(vec![]));
    let touched = UpdateStoredProfileInput { description: Some("touched".into()), ..Default::default() };
    h.store.update(&id, &raw["revision"].to_string(), touched).await.unwrap();
    assert_eq!(read_json(&file).await["settings"], json!({"knowledgeCollections": "all", "futureSetting": 1}));

    raw["settings"] = json!({"knowledgeCollections": [SEO, 7, "bad id", SEO]});
    raw["revision"] = json!(raw["revision"].as_i64().unwrap() + 1);
    write_json(&file, &raw).await;
    assert_eq!(h.ticked(&id).await, Some(ids(&[SEO])));
}

// settings.knowledgeGraphs

const LEGAL: &str = "kg_legal00000";

fn selection(collections: &[&str], graphs: &[&str]) -> Option<ProfileKnowledgeSelection> {
    Some(ProfileKnowledgeSelection { collections: ids(collections), graphs: ids(graphs) })
}

/// graphs seen whole are stored beside the ticked collections, replaced, validated and read by the plugin
#[rt::test]
async fn graphs_are_stored_replaced_validated_and_read() {
    let h = Setup::new().await;
    let bare = h.create("Bare", None).await;
    assert!(!has_setting(&bare, "knowledgeGraphs"), "never set: absent on the wire");
    assert_eq!(h.selection(&bare.id).await, selection(&[], &[]));

    let both = SessionProfileSettingsDraft { knowledge_collections: Some(ids(&[SEO])), ..graphs(&[LEGAL, LEGAL]) };
    let created = h.create("Legal", Some(both)).await;
    assert_eq!(created.settings.knowledge_graphs, Some(ids(&[LEGAL])));
    assert_eq!(h.selection(&created.id).await, selection(&[SEO], &[LEGAL]));

    // Changing the collections leaves the graphs alone; `[]` clears them.
    let kept = h.update(&created, collections(&[ADS])).await.unwrap();
    assert_eq!(kept.settings.knowledge_graphs, Some(ids(&[LEGAL])));
    let cleared = h.update(&kept, graphs(&[])).await.unwrap();
    assert_eq!(h.selection(&created.id).await, selection(&[ADS], &[]));

    for bad in [ids(&["../x"]), ids(&[""]), numbered("kg", SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX + 1)] {
        invalid_request(h.update(&cleared, SessionProfileSettingsDraft { knowledge_graphs: Some(bad), ..Default::default() }).await);
    }
}

/// a duplicate keeps the graphs, and the plugin lists the profiles that see a graph whole
#[rt::test]
async fn graphs_duplicate_keeps_them_and_the_plugin_lists_the_profiles() {
    let h = Setup::new().await;
    let profile = h.create("Legal", Some(graphs(&[LEGAL]))).await;
    let copy = h.service.duplicate(&profile.id, None).await.unwrap();
    assert_eq!(copy.settings.knowledge_graphs, Some(ids(&[LEGAL])));
    let mut listed: Vec<String> = profiles_for_collection(&*h.store).await.unwrap()[LEGAL].iter().map(|entry| entry.id.clone()).collect();
    let mut expected = vec![copy.id.clone(), profile.id.clone()];
    sort::sort(&mut listed);
    sort::sort(&mut expected);
    assert_eq!(listed, expected);
}

// the plugin's reads

/// profilesForCollection: per collection id, the profiles ticking it, by name
#[rt::test]
async fn profiles_for_collection_lists_by_name() {
    let h = Setup::new().await;
    h.stored("SaaS expert", Some(collections(&[SEO, ADS]))).await;
    h.stored("Mobile expert", Some(collections(&[SEO]))).await;
    h.stored("Global-ish", None).await;
    let map = profiles_for_collection(&*h.store).await.unwrap();
    let profile = |id: &str, name: &str| KnowledgeProfileRef { id: id.into(), name: name.into() };
    assert_eq!(map[SEO], [profile("id-2", "Mobile expert"), profile("id-1", "SaaS expert")]);
    assert_eq!(map[ADS], [profile("id-1", "SaaS expert")]);
    assert_eq!(map.len(), 2);
}

/// profileKnowledgeCollections: a deleted profile is missing; an unreadable one throws (the caller fails closed)
#[rt::test]
async fn profile_knowledge_collections_missing_and_unreadable() {
    let h = Setup::new().await;
    assert_eq!(h.ticked("nope").await, None);
    let id = h.stored("Broken", None).await;
    fs::write_file(&h.manifest(&id), "{ not json").await.unwrap();
    assert!(profile_knowledge_collections(&*h.store, &id).await.is_err());
}
