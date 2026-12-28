//! [`create_antigravity_adapter`] over a scripted CLI, for `scripted_test.rs`. The port of
//! apps/daemon/src/agent-host/adapters/antigravity/index.test.ts is in `orq-agent-host-2`, whose `adapter_factory` and recording session tools
//! it uses.
use super::create_antigravity_adapter;
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::CallToolResult;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterLogger, AgentAdapter, Clock, IdGen, LogDetail, SendTurnInput, StartSessionInput,
};
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::SessionToolsListSource;
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    InProcessSessionTools, LiveSessionToolsListener, PreparedSessionTools, PreparedSessionToolsSource, SessionToolsApplied, SessionToolsCallInput,
    SessionToolsGrant, SessionToolsHost, SessionToolsLaunch,
};
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifest;
use orq_agent_host_support_2::agent_host::support::env::{BuildProviderEnvInput, build_provider_env};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, InteractionMode, ModelSelection, default_runtime_mode_for,
};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Promise, Result};
use std::ops::Deref;
use std::rc::Rc;

struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}
struct Now;
impl Clock for Now {
    fn now(&self) -> Date {
        Date::now()
    }
    fn now_iso(&self) -> String {
        Date::now().to_iso_string().unwrap()
    }
}

/// What the adapter asks of a session-tools host: a grant per session.
struct FakeTools;
impl SessionToolsHost for FakeTools {
    fn issue(&self, thread_id: &str, _: SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>> {
        let prepared = PreparedSessionTools {
            thread_id: thread_id.to_owned(),
            tools: Rc::from([]),
            names: IndexSet::new(),
            instructions: "Use the Orquester tools.".to_owned(),
            deny: Vec::new(),
            key: "key".to_owned(),
            seq: None,
            epoch: None,
            source: PreparedSessionToolsSource::Manifest,
        };
        Promise::resolved(Ok(SessionToolsGrant {
            thread_id: thread_id.to_owned(),
            url: "http://127.0.0.1:9/mcp".to_owned(),
            denied_url: "http://127.0.0.1:9/mcp/denied".to_owned(),
            token: "cred".to_owned(),
            authorization: "Bearer cred".to_owned(),
            prepared: Rc::new(prepared),
            revoke: Rc::new(|| {}),
        }))
    }
    fn known_names(&self) -> Rc<IndexSet<String>> {
        Rc::default()
    }
    fn prepare(&self, _: &str, _: SessionToolsLaunch) -> Promise<Result<Rc<PreparedSessionTools>>> {
        Promise::resolved(Err(Error::new("not in this test")))
    }
    fn launch_in_process(&self, _: &str, _: SessionToolsLaunch, _: LiveSessionToolsListener) -> Promise<Result<InProcessSessionTools>> {
        Promise::resolved(Err(Error::new("not in this test")))
    }
    fn current(&self, _: &str) -> Option<Rc<PreparedSessionTools>> {
        None
    }
    fn list_source(&self, _: &str) -> Rc<dyn SessionToolsListSource> {
        panic!("not in this test")
    }
    fn apply_manifest(&self, _: &str, _: SessionToolsManifest) -> Promise<SessionToolsApplied> {
        panic!("not in this test")
    }
    fn needs_restart(&self, _: &str) -> bool {
        false
    }
    fn call(&self, _: SessionToolsCallInput) -> Promise<CallToolResult> {
        panic!("not in this test")
    }
    fn denied_url(&self) -> Promise<Option<String>> {
        Promise::resolved(None)
    }
    fn abort_thread_calls(&self, _: &str) {}
    fn forget_thread(&self, _: &str) {}
    fn stop(&self) -> Promise<()> {
        Promise::resolved(())
    }
}

pub(super) struct Setup {
    adapter: Rc<dyn AgentAdapter>,
    pub(super) cwd: TempDir,
}
impl Deref for Setup {
    type Target = Rc<dyn AgentAdapter>;
    fn deref(&self) -> &Self::Target {
        &self.adapter
    }
}

/// The adapter over `cli`, a Node script.
pub(super) async fn setup_with(cli: &str, ids: Rc<dyn IdGen>) -> Setup {
    let cwd = temp_dir("orq-agy-test-");
    let bin = cwd.write("agy.cjs", cli);
    rt::fs::chmod(&bin, 0o700).await.unwrap();
    let dir = cwd.path().to_owned();
    let session_path = || rt::env::get("PATH").unwrap_or_default();
    let env_dir = dir.clone();
    let (tmp_dir, attachments_dir, image) = (dir.clone(), dir.clone(), cwd.join("image"));
    let adapter = create_antigravity_adapter(AdapterContext {
        logger: Rc::new(Quiet),
        clock: Rc::new(Now),
        ids,
        resolve_bin: Rc::new(move |ref_id| {
            let bin = (ref_id == "agy").then(|| bin.clone());
            Box::pin(async move { Ok(bin) })
        }),
        build_env: Rc::new(move |_| {
            Ok(build_provider_env(BuildProviderEnvInput {
                adapter: AgentAdapterId::Antigravity,
                session_path: session_path(),
                tmp_dir: env_dir.clone(),
                home_dir: env_dir.clone(),
                account_home_dir: None,
                extra_env: IndexMap::new(),
                session_id: "t".to_owned(),
                launch_id: rt::crypto::random_uuid(),
                node_preload_path: None,
            }))
        }),
        signal: AbortSignal::never(),
        session_path: Rc::new(session_path),
        tmp_dir: Rc::new(move || tmp_dir.clone()),
        attachments_dir: Rc::new(move |_| attachments_dir.clone()),
        resolve_attachment_path: Rc::new(move |_, _| {
            let image = image.clone();
            Box::pin(async move { Ok(image) })
        }),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        leftover_work_path: None,
        session_tools: Some(Rc::new(FakeTools)),
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    })
    .await
    .unwrap();
    Setup { adapter, cwd }
}

impl Setup {
    pub(super) fn start(&self) -> StartSessionInput {
        let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: String::new() };
        StartSessionInput::new("t", self.cwd.path(), home, model("first"), default_runtime_mode_for("agy"))
    }
    /// `t.after`.
    pub(super) async fn done(self) {
        self.stop_all().await.unwrap();
    }
}

pub(super) fn model(slug: &str) -> ModelSelection {
    ModelSelection { model: slug.to_owned(), ..Default::default() }
}
pub(super) fn turn(input: &str) -> SendTurnInput {
    SendTurnInput {
        thread_id: "t".to_owned(),
        input: input.to_owned(),
        attachments: Vec::new(),
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    }
}
