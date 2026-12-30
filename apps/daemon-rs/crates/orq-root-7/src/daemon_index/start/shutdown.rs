//! Stopping the daemon: stop serving and flush every store, in order. Sessions under tmux and the agent host keep running.
use super::http::{HttpTransport, close_now, publish_daemon_stopping};
use fastify::Fastify;
use orq_agent_chat_1::agent_chat::delegates::DelegateStopCascade;
use orq_agent_chat_1::agent_chat::lineage::LineageService;
use orq_agent_chat_3::agent_chat::busy_switch::ChatBusySwitch;
use orq_agent_chat_3::agent_chat::idle_compaction::ChatIdleCompaction;
use orq_agent_chat_3::agent_chat::limit_recovery::ChatLimitRecovery;
use orq_agent_chat_3::agent_chat::session_router::ChatAwareSessionManager;
use orq_agent_chat_5::agent_chat::service::AgentChatService;
use orq_agent_chat_6::agent_chat::scheduled_prompts::ChatScheduledPrompts;
use orq_agent_profile_1::agent_profile::import::ProfileImportStore;
use orq_agent_profile_2::agent_profile::service::AgentProfileService;
use orq_api_5::api_pkg::connection::DaemonStoppingReason;
use orq_auth_1::agent_tools::approval_port::AgentToolsRuntime;
use orq_auth_1::session_tools::session_tools_refresh::SessionToolsRefresher;
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_providers_1::boxes::temporary::TemporaryBoxTools;
use orq_boxes_service_2::self_update::service::SelfUpdateService;
use orq_desktops_1::desktops::audio::DesktopAudioHub;
use orq_desktops_1::desktops::manager::DesktopManager;
use orq_devices_hosts_2::tailnet::service::TailnetService;
use orq_devices_hosts_4::devices::wiring::DaemonDevices;
use orq_html_preview_1::gpt_image::service::GptImageService;
use orq_html_preview_1::html_preview::HtmlPreviewBrowser;
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_knowledge_1::knowledge::service::KnowledgeService;
use orq_machines_1::machines::wiring::DaemonMachines;
use orq_root_2::browsers::BrowserManager;
use orq_root_2::usage_history::UsageHistory;
use orq_root_3::broadcaster::{Broadcaster, Sink};
use orq_root_3::composer_drafts::ComposerDraftsService;
use orq_root_3::git::GitWatcher;
use orq_root_3::speech::engine::SpeechEngine;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_root_4::usage_state::UsageStateFile;
use orq_root_5::daily_log::DailyLogStream;
use orq_root_5::usage::UsageService;
use orq_root_6::sessions::ISessionManager;
use orq_secret_files_2::secret_files::service::SecretFilesService;
use orq_secrets_1::secrets::wiring::DaemonSecrets;
use orq_session_profiles_3::session_profiles::lifecycle::SessionProfileLifecycle;
use orq_storage_1::storage::scan_service::StorageScanService;
use orq_workflows_2::workflows::run_store::FileRunStore;
use orq_workflows_2::workflows::secrets::WorkflowSecretsService;
use orq_workflows_2::workflows::service::WorkflowService;
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use orq_workflows_4::workflows::daemon_wiring::WorkflowDaemon;
use rt::time::{Timer, timeout};
use rt::{Result, console, spawn};
use std::cell::RefCell;
use std::rc::Rc;

/// What stops with the daemon.
pub(super) struct Shutdown {
    pub broadcaster: Rc<Broadcaster>,
    pub storage_scans: Rc<StorageScanService>,
    pub usage: Rc<UsageService>,
    pub self_update: Rc<SelfUpdateService>,
    pub live_recompute: Rc<RefCell<Option<Timer>>>,
    pub usage_state: Rc<UsageStateFile>,
    pub usage_history: Rc<UsageHistory>,
    pub composer_drafts: Rc<ComposerDraftsService>,
    pub workflow_daemon: Rc<WorkflowDaemon>,
    pub workflows: Rc<WorkflowService>,
    pub workflow_secrets: Rc<WorkflowSecretsService>,
    pub workflow_runs: Rc<FileRunStore>,
    pub workflow_state: Rc<WorkflowStateStore>,
    pub knowledge: Rc<KnowledgeService>,
    pub devices: Rc<dyn DaemonDevices>,
    pub machines: Rc<DaemonMachines>,
    pub gpt_image: Rc<GptImageService>,
    pub tailnet: Rc<dyn TailnetService>,
    pub plugins: Rc<PluginsService>,
    pub secret_files: Rc<SecretFilesService>,
    pub secrets: Rc<DaemonSecrets>,
    pub agent_profile: Rc<AgentProfileService>,
    pub agent_profile_imports: Rc<ProfileImportStore>,
    pub agent_accounts: Rc<AgentAccountsService>,
    pub session_profile_lifecycle: Rc<SessionProfileLifecycle>,
    pub git_watcher: Rc<GitWatcher>,
    pub sessions: Rc<ChatAwareSessionManager>,
    pub delegate_stops: Rc<DelegateStopCascade>,
    pub lineage: Rc<LineageService>,
    pub limit_recovery: Rc<ChatLimitRecovery>,
    pub busy_switch: Rc<ChatBusySwitch>,
    pub scheduled_prompts: Rc<ChatScheduledPrompts>,
    pub idle_compaction: Rc<ChatIdleCompaction>,
    pub disconnect_executor: Box<dyn Fn()>,
    pub agent_tools_runtime: Rc<AgentToolsRuntime>,
    pub temporary_box_tools: Rc<TemporaryBoxTools>,
    pub boxes: Rc<DaemonBoxes>,
    pub agent_profile_sink: Rc<dyn Sink>,
    pub session_tools_refresher: Rc<SessionToolsRefresher>,
    pub html_preview: Rc<HtmlPreviewBrowser>,
    pub agent_chat: Rc<AgentChatService>,
    pub browsers: Rc<BrowserManager>,
    pub desktops: Rc<DesktopManager>,
    pub desktop_audio: Rc<DesktopAudioHub>,
    pub speech: Rc<SpeechEngine>,
    pub http: Rc<HttpTransport>,
    pub unix_server: Fastify,
    pub log_stream: Rc<DailyLogStream>,
}

impl Shutdown {
    pub async fn run(self: Rc<Self>) -> Result<()> {
        // First, while the event streams still flow: clients show "restarting" instead of a bare network error for the gap that follows.
        publish_daemon_stopping(&self.broadcaster, DaemonStoppingReason::Shutdown);
        // The nightly timer stops and a running gdu scan's process group is signalled at once, so the CLI's 3 s backstop cannot cut it off.
        // Awaited with the agent profile below.
        let scans = self.storage_scans.clone();
        let storage_stopped = spawn(async move { scans.dispose().await });
        self.usage.stop();
        self.self_update.stop();
        if let Some(timer) = &*self.live_recompute.borrow() {
            timer.clear();
        }
        self.usage_state.flush().await;
        self.usage_history.flush().await;
        self.composer_drafts.flush().await;
        // Workflows first: the engine stops its timers, triggers and sweepers (never a sandbox child: those are detached and survive), then
        // every workflow store's write chain is flushed.
        if let Err(error) = self.workflow_daemon.stop().await {
            console::error(&format!("Workflow engine stop failed {error:?}"));
        }
        let (workflows, secrets) = (self.workflows.clone(), self.workflow_secrets.clone());
        let (runs, state) = (self.workflow_runs.clone(), self.workflow_state.clone());
        let flushes = [
            spawn(async move { workflows.flush().await }),
            spawn(async move { secrets.flush().await }),
            spawn(async move { runs.flush().await }),
            spawn(async move { state.flush().await }),
        ];
        for flushed in flushes {
            flushed.await;
        }
        // Knowledge Graph: linking (its child and worker sessions), search and the embedder stop, and the store's queued writes land. Started
        // here, before the plugins and the agent host stop; awaited last, bounded, with the secret files below.
        let knowledge_stopped = self.knowledge.stop();
        // Before the plugins (no switch is followed any more). Setups and boots in flight are cancelled; devices keep running and a restart
        // reattaches.
        self.devices.stop().await;
        // Polling stops and queued machines.json writes land.
        self.machines.stop().await;
        self.gpt_image.stop();
        // The 30 s check stops (serve routes stay as they are). Not awaited: a `tailscale serve` change in flight may take its 30 s timeout,
        // longer than the shutdown backstop.
        let tailnet = self.tailnet.clone();
        spawn(async move { tailnet.stop().await }).detach();
        // The hourly timer, and a running download or smoke test cancelled (its staging dir is emptied at the next start); queued plugins.json
        // writes land.
        self.plugins.stop().await;
        // Watchers, timers and git children stop at once (nothing new starts or writes a clone); an operation already in flight is awaited
        // last, bounded, below.
        self.secret_files.stop();
        // Running runs stop (host processes with Orquester); queued secrets.json writes land.
        self.secrets.stop().await;
        let secret_files = self.secret_files.clone();
        let secret_files_idle = spawn(async move { secret_files.idle().await });
        // The agent profile's watchers and debounce timers, each adapter's long-lived helpers (a codex app-server may take its whole kill
        // grace to exit) and the import trees. Started here, awaited last: it must not hold up the session and agent-host shutdown below
        // within the CLI's 3 s backstop.
        let (agent_profile, imports) = (self.agent_profile.clone(), self.agent_profile_imports.clone());
        let agent_profile_stopped = [spawn(async move { agent_profile.stop().await }), spawn(async move { imports.stop().await })];
        self.agent_accounts.stop_refresher();
        // Aborts preparations in flight (their staging dirs are emptied at the next start).
        self.session_profile_lifecycle.stop();
        self.git_watcher.stop();
        // Detach (don't kill) sessions: the tmux backend leaves its server running so the next boot reattaches; the local backend has no
        // server, so its shutdown() terminates the child PTYs (they'd die with the daemon regardless).
        self.sessions.shutdown();
        // Stops supervising only: under tmux the agent host is deliberately left running so in-flight turns survive the deploy.
        self.delegate_stops.stop();
        self.lineage.stop().await?;
        self.limit_recovery.stop();
        self.busy_switch.stop();
        self.scheduled_prompts.stop();
        self.idle_compaction.stop();
        // Disconnect FIRST, while the transports may still serve: new calls get no card or grant (PERMISSION_DENIED). Then pending cards end
        // `cancelled` ("restarting"), and a call already past the port lookup is cancelled the same way.
        (self.disconnect_executor)();
        self.agent_tools_runtime.shutdown().await;
        // Host-side port forwards close; detached jobs keep running in their boxes.
        self.temporary_box_tools.shutdown().await;
        // Timers, setup runs, watchers and box links stop (boxes and their processes keep running).
        self.boxes.stop().await;
        self.broadcaster.remove(&self.agent_profile_sink);
        self.session_tools_refresher.stop();
        self.html_preview.stop().await;
        self.agent_chat.stop().await;
        self.browsers.shutdown().await;
        // Desktops keep running in tmux; only their watchers, window trackers and audio encoders (daemon children) stop.
        self.desktops.shutdown().await;
        self.desktop_audio.shutdown();
        self.speech.shutdown();
        self.http.stop().await;
        close_now(&self.unix_server).await;
        self.log_stream.close().await;
        for stopped in agent_profile_stopped {
            stopped.await;
        }
        storage_stopped.await;
        // Last, and bounded: a secret-files vault write in flight lands, a stuck one never holds the exit; the same for the knowledge base's
        // last writes.
        timeout(1000, async {
            secret_files_idle.await;
            knowledge_stopped.await;
        })
        .await;
        Ok(())
    }
}
