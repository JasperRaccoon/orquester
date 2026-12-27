//! Port of apps/daemon/src/secrets/wiring.ts
//!
//! Secrets management in the running daemon: the store (`service.rs`), the run engine (`runs.rs`), the owner's routes (`routes.rs`) and the run port
//! behind `DaemonApi`'s `secret_run_*` (the catalog tools).
//!
//! The plugin switch (`SECRET_FILES_PLUGIN_ID`, shared with the secret-file vaults) is followed live: while it is off every change is refused, no run
//! starts (the port is `None`: the tools answer SECRETS_UNAVAILABLE), and the running runs are stopped. Machines are the owner's paired machines an
//! agent may use for commands: visible to agents, Commands on, paired and connected now.
use super::routes::{SecretsRoutesDeps, agent_project_path, register_secrets_routes};
use super::runs::{SecretRunLinks, SecretRunMachine, SecretRunMachineLookup, SecretRunMachinesPort, SecretRuns, SecretRunsDeps, StartSecretRun};
use super::service::{SecretsError, SecretsLogger, SecretsService, SecretsServiceOptions, to_secrets_error};
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{PluginId, PluginsResponse, SECRETS_CHANGED, SECRETS_CHANNEL, SecretRunSummary, SecretsErrorCode};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHub};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonOutcome, DaemonRefusal, SecretRunStartInput, SecretRunsToolPort};
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_machines_1::machines::registry::{MachineRegistry, MachineViewer};
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::git::GitOriginReader;
use rt::Result;
use rt::abort::AbortSignal;
use rt::console::console;
use rt::events::Subscription;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The machines registry and the box links.
#[derive(Clone)]
pub struct DaemonSecretsMachines {
    pub registry: Rc<MachineRegistry>,
    pub hub: Rc<dyn BoxHub>,
}

/// The argument of [`create_daemon_secrets`].
#[derive(Clone)]
pub struct DaemonSecretsDeps {
    /// `secrets_store_path(base_dir)`.
    pub file: String,
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub fs_root: Rc<dyn Fn() -> String>,
    pub git: Rc<dyn GitOriginReader>,
    pub plugins: Rc<PluginsService>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// Read per call: both exist before any run. Also called by [`create_daemon_secrets`] itself, to follow the links: `None` then means they are never
    /// followed.
    pub machines: Rc<dyn Fn() -> Option<DaemonSecretsMachines>>,
    /// The plugin was turned on or off after `start`: the run tools' advertisement follows.
    pub tools_changed: Option<Rc<dyn Fn()>>,
    /// Default `console`.
    pub logger: Option<Rc<dyn SecretsLogger>>,
}

/// The secrets feature. Shared as `Rc<DaemonSecrets>`.
pub struct DaemonSecrets {
    pub service: Rc<SecretsService>,
    pub runs: Rc<SecretRuns>,
    deps: DaemonSecretsDeps,
    logger: Rc<dyn SecretsLogger>,
    /// The plugin's switch, shared with the service's `enabled`.
    enabled: Rc<Cell<bool>>,
    port: Rc<dyn SecretRunsToolPort>,
    plugins_subscription: RefCell<Option<Subscription>>,
}
impl DaemonSecrets {
    /// The run port behind `DaemonApi`'s `secret_run_*`; `None` while the plugin is off.
    pub fn tool_port(&self) -> Option<Rc<dyn SecretRunsToolPort>> {
        self.enabled.get().then(|| self.port.clone())
    }
    /// Load the store and start following the plugin switch.
    pub async fn start(&self) {
        self.service.load().await;
        let (enabled, runs, tools_changed) = (self.enabled.clone(), self.runs.clone(), self.deps.tools_changed.clone());
        let subscription = self.deps.plugins.events.on(move |response: &PluginsResponse| {
            let now = response.plugins.iter().any(|plugin| plugin.id == PluginId::SecretFiles && plugin.enabled);
            if enabled.get() && !now {
                runs.stop_all("Secrets management was turned off.");
            }
            let changed = enabled.replace(now) != now;
            if changed && let Some(tools_changed) = &tools_changed {
                tools_changed();
            }
        });
        *self.plugins_subscription.borrow_mut() = Some(subscription);
        match self.deps.plugins.get(PluginId::SecretFiles).await {
            Ok(plugin) => self.enabled.set(plugin.enabled),
            Err(error) => self.logger.error(&format!("secrets: the plugin state could not be read ({})", error.name())),
        }
    }
    /// One transport's secrets routes.
    pub fn register_routes(&self, app: &Fastify) {
        let deps = SecretsRoutesDeps {
            service: self.service.clone(),
            workspaces_dir: self.deps.workspaces_dir.clone(),
            logger: Some(self.logger.clone()),
        };
        register_secrets_routes(app, deps);
    }
    /// A chat closed: its running runs stop.
    pub fn chat_closed(&self, thread_id: &str) {
        self.runs.chat_closed(thread_id);
    }
    /// Stop following the plugin switch, stop every run and wait for the store's writes.
    pub async fn stop(&self) {
        if let Some(subscription) = self.plugins_subscription.take() {
            subscription.off();
        }
        self.runs.shutdown().await;
        self.service.flush().await;
    }
}

type Machines = Rc<dyn Fn() -> Option<DaemonSecretsMachines>>;

/// The owner's machines as an agent may use them for commands.
struct MachinesPort {
    machines: Machines,
}
impl SecretRunMachinesPort for MachinesPort {
    fn for_run(&self, machine_id: &str, thread_id: Option<&str>) -> SecretRunMachineLookup {
        let unavailable = |message: String| SecretsError::new(409, SecretsErrorCode::MachineUnavailable, message);
        let wired = (self.machines)().ok_or_else(|| unavailable("Machines are not available right now.".into()))?;
        // As the agent sees it: a Hidden machine is unknown, exactly like one that does not exist.
        let machine = wired.registry.get(machine_id, &MachineViewer::Agent { thread_id: thread_id.map(str::to_owned) });
        let Some(machine) = machine.filter(|machine| machine.self_ != Some(true)) else {
            let message = "No such machine (list_machines shows the ones you may use).";
            return Err(SecretsError::new(404, SecretsErrorCode::MachineNotFound, message));
        };
        let name = machine.name;
        if !machine.capabilities.commands {
            return Err(unavailable(format!("{name} does not allow commands (Settings → Machines → Commands and SSH).")));
        }
        let Some(box_id) = machine.box_id else {
            return Err(unavailable(format!(
                "{name} is not paired with Orquester, so commands cannot run there. The owner pairs it in Settings → Machines."
            )));
        };
        match wired.hub.get(&box_id).filter(|connection| connection.connected()) {
            Some(connection) => Ok(SecretRunMachine { name, connection }),
            None => Err(unavailable(format!(
                "{name} is not connected right now (state {}). wake_machine can turn it on when it is asleep.",
                machine.state.as_str()
            ))),
        }
    }
    fn name(&self, machine_id: &str) -> Option<String> {
        machine_name(&self.machines, machine_id)
    }
}

/// Run processes left on a machine (a stop that could not reach it, an earlier daemon's runs) are stopped when it connects.
struct Links {
    machines: Machines,
}
impl SecretRunLinks for Links {
    fn connected(&self) -> Vec<Rc<dyn BoxConnection>> {
        let Some(wired) = (self.machines)() else { return vec![] };
        let machines = wired.registry.list(&MachineViewer::Owner).machines;
        let connections = machines.iter().filter_map(|machine| wired.hub.get(machine.box_id.as_deref()?));
        connections.filter(|connection| connection.connected()).collect()
    }
    fn on_connect(&self, listener: Rc<dyn Fn(Rc<dyn BoxConnection>)>) -> Subscription {
        let Some(wired) = (self.machines)() else { return Subscription::new(|| {}) };
        let hub = wired.hub.clone();
        wired.hub.on_connection_change(Rc::new(move |box_id, connected| {
            if connected && let Some(connection) = hub.get(box_id) {
                listener(connection);
            }
        }))
    }
}

fn machine_name(machines: &Machines, machine_id: &str) -> Option<String> {
    Some(machines()?.registry.get(machine_id, &MachineViewer::Owner)?.name)
}

struct ToolPort {
    runs: Rc<SecretRuns>,
    workspaces_dir: Rc<dyn Fn() -> String>,
}
#[async_trait(?Send)]
impl SecretRunsToolPort for ToolPort {
    async fn start(&self, input: SecretRunStartInput) -> Result<DaemonOutcome<SecretRunSummary>> {
        let project_path = agent_project_path(&(self.workspaces_dir)(), &input.project_path);
        let run = StartSecretRun { thread_id: Some(input.thread_id), project_path, body: input.body, approved: input.approved };
        outcome(self.runs.start(run).await)
    }
    async fn read(&self, run_id: &str, thread_id: &str, wait_ms: i64, signal: Option<AbortSignal>) -> Result<DaemonOutcome<SecretRunSummary>> {
        outcome(self.runs.read(run_id, Some(thread_id), wait_ms, signal).await)
    }
    async fn cancel(&self, run_id: &str, thread_id: &str) -> Result<DaemonOutcome<SecretRunSummary>> {
        outcome(self.runs.cancel(run_id, Some(thread_id)))
    }
}

/// A failure as the refusal the agent reads.
fn outcome<T>(result: Result<T>) -> Result<DaemonOutcome<T>> {
    Ok(result.map_err(|error| {
        let mapped = to_secrets_error(&error);
        DaemonRefusal::new(mapped.code.as_str(), mapped.message)
    }))
}

/// Build the store, the run engine and the run port; nothing is read before [`DaemonSecrets::start`].
pub fn create_daemon_secrets(deps: DaemonSecretsDeps) -> Rc<DaemonSecrets> {
    let logger = deps.logger.clone().unwrap_or_else(console);
    let enabled = Rc::new(Cell::new(false));
    let (on, named, broadcaster) = (enabled.clone(), deps.machines.clone(), deps.broadcaster.clone());
    let service = SecretsService::new(SecretsServiceOptions {
        file: deps.file.clone(),
        workspaces_dir: deps.workspaces_dir.clone(),
        fs_root: deps.fs_root.clone(),
        git: Some(deps.git.clone()),
        enabled: Rc::new(move || on.get()),
        machine_name: Some(Rc::new(move |machine_id| machine_name(&named, machine_id))),
        publish: Some(Rc::new(move |payload| broadcaster.publish(SECRETS_CHANNEL, SECRETS_CHANGED, rt::json::to_value(&payload)))),
        logger: Some(logger.clone()),
        now: None,
    });
    let port: Rc<dyn SecretRunMachinesPort> = Rc::new(MachinesPort { machines: deps.machines.clone() });
    let runs = SecretRuns::new(SecretRunsDeps {
        links: Some(Rc::new(Links { machines: deps.machines.clone() })),
        logger: Some(logger.clone()),
        ..SecretRunsDeps::new(service.clone(), Rc::new(move || Some(port.clone())))
    });
    let port = Rc::new(ToolPort { runs: runs.clone(), workspaces_dir: deps.workspaces_dir.clone() });
    Rc::new(DaemonSecrets { service, runs, deps, logger, enabled, port, plugins_subscription: RefCell::default() })
}
