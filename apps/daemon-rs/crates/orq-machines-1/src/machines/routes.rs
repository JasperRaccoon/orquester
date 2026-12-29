//! Port of apps/daemon/src/machines/routes.ts
//!
//! The machines routes (`machine_routes`), on both transports (the bearer hook gates remote HTTP like every
//! other route).
//!
//! Who asks is the request's server-stamped principal: `user` is the owner and sees every machine; any other principal (an agent chat's tools, an
//! external MCP client) sees only machines visible to agents (never Hidden, never the daemon host, never one with every use off) — a machine hidden
//! from it answers 404 `MACHINE_NOT_FOUND` exactly like an unknown id — and may only wake, and only a Free-use machine (an Ask-first one is 403
//! `MACHINE_APPROVAL_REQUIRED`: `wake_machine` wakes it after the owner's card, through [`wake_approved_for_agent`], which no HTTP route reaches).
//! Policy changes, pairing and removal are the owner's (403 `MACHINE_OWNER_ONLY`).
use super::registry::{MachineRegistry, MachineViewer};
use super::store::MachineStoreError;
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    MachineCapability, MachineErrorCode, MachineProblem, MachineProblemCode, MachineResponse, MachineSshOverrides, MachineState, MachineSummary,
    MachineVisibility, PairMachineOverSshRequest, PairMachineOverSshResponse, PartialMachineCapabilities, RemoveByoMachineResponse,
    RemoveMachineResponse, RestartMachineResponse, UpdateMachineRequest, WakeMachineResponse, byo_kind_of_machine_os, machine_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::CallerPrincipal;
use orq_boxes_service_2::machines::ports::MachineWakeOptions;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonOutcome, DaemonRefusal};
use rt::console::{Logger, console};
use rt::json::{Map, Value};
use rt::{ErrorClass, LocalBoxFuture, Result, json, num, path, re, str16};
use serde::Serialize;
use serde_json::json;
use std::borrow::Cow;
use std::rc::Rc;

/// What removal needs from the box service.
#[async_trait(?Send)]
pub trait MachineRemoval {
    /// Unpair a paired machine (`ByoMachines::remove`): uninstall, revoke, delete the record.
    async fn remove_box(&self, box_id: &str) -> Result<RemoveByoMachineResponse>;
    /// Whether the Ephemeral AI VMs plugin is on (pairing needs it).
    fn pairing_enabled(&self) -> bool;
}

/// What [`register_machine_routes`] serves.
#[derive(Clone)]
pub struct MachineRoutesDeps {
    pub registry: Rc<MachineRegistry>,
    pub boxes: Rc<dyn MachineRemoval>,
    /// Restart a paired machine through its `orq-agent` (`restart.rs`); absent: restart is unavailable.
    pub restart: Option<Rc<dyn Fn(MachineSummary) -> LocalBoxFuture<'static, Result<RestartMachineResponse>>>>,
    /// Only `error` is used (default: `console`).
    pub logger: Option<Rc<dyn Logger>>,
}

/// A refusal a route answers with its own status.
#[derive(Clone, Debug)]
struct MachineRouteError {
    status: i64,
    code: MachineErrorCode,
    message: String,
}
impl MachineRouteError {
    fn new(status: i64, code: MachineErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for MachineRouteError {
    // The class sets no `name` of its own.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
    fn class_name(&self) -> Cow<'static, str> {
        "MachineRouteError".into()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code"]
    }
}

fn not_found() -> MachineRouteError {
    MachineRouteError::new(404, MachineErrorCode::MachineNotFound, "No such machine.")
}
fn invalid(message: impl Into<String>) -> MachineRouteError {
    MachineRouteError::new(400, MachineErrorCode::MachineInvalidRequest, message)
}
fn unsupported(message: impl Into<String>) -> MachineRouteError {
    MachineRouteError::new(409, MachineErrorCode::MachineUnsupported, message)
}

/// An `~/.ssh/config` host alias or SSH user: one token, no options, no shell.
fn is_ssh_token(value: &str) -> bool {
    re!(r"^[A-Za-z0-9][A-Za-z0-9._@-]{0,127}$").test(value)
}
fn is_fingerprint(value: &str) -> bool {
    re!(r"^SHA256:[A-Za-z0-9+/=]{20,100}$").test(value)
}
const MAX_NAME_CHARS: usize = 60;

fn principal_of(request: &Request) -> CallerPrincipal {
    request.get::<CallerPrincipal>("principal").unwrap_or_default()
}
fn viewer_of(principal: &CallerPrincipal) -> MachineViewer {
    match principal {
        CallerPrincipal::User => MachineViewer::Owner,
        CallerPrincipal::Agent(agent) => MachineViewer::Agent { thread_id: Some(agent.thread_id.clone()) },
        CallerPrincipal::External { .. } => MachineViewer::Agent { thread_id: None },
    }
}
fn require_owner(principal: &CallerPrincipal, what: &str) -> std::result::Result<(), MachineRouteError> {
    if *principal != CallerPrincipal::User {
        return Err(MachineRouteError::new(403, MachineErrorCode::MachineOwnerOnly, format!("Only the owner {what}, in Settings → Machines.")));
    }
    Ok(())
}

/// Validate `UpdateMachineRequest`.
fn parse_update(body: Option<&Value>) -> std::result::Result<UpdateMachineRequest, MachineRouteError> {
    let Some(Value::Object(body)) = body else { return Err(invalid("Send the fields to change.")) };
    let mut out = UpdateMachineRequest::default();
    if let Some(visibility) = body.get("visibility") {
        let known = visibility.as_str().and_then(MachineVisibility::from_name);
        out.visibility = Some(known.ok_or_else(|| invalid("`visibility` must be \"hidden\", \"ask\" or \"free\"."))?);
    }
    if let Some(capabilities) = body.get("capabilities") {
        let Value::Object(capabilities) = capabilities else { return Err(invalid("`capabilities` must be an object.")) };
        let mut changed = PartialMachineCapabilities::default();
        for (key, value) in capabilities {
            let Some(capability) = MachineCapability::from_name(key) else {
                return Err(invalid(format!("Unknown capability \"{}\".", str16::slice(key, 0, 40))));
            };
            let Value::Bool(on) = value else { return Err(invalid(format!("`capabilities.{key}` must be true or false."))) };
            changed.set(capability, *on);
        }
        out.capabilities = Some(changed);
    }
    if let Some(ssh) = body.get("ssh") {
        let Value::Object(ssh) = ssh else { return Err(invalid("`ssh` must be an object.")) };
        out.ssh = Some(parse_ssh_overrides(ssh, true)?);
    }
    if out == UpdateMachineRequest::default() {
        return Err(invalid("Nothing to change."));
    }
    Ok(out)
}

/// SSH overrides; `null` (or an empty string) clears a field when `nullable`, and names none otherwise.
fn parse_ssh_overrides(value: &Map<String, Value>, nullable: bool) -> std::result::Result<MachineSshOverrides, MachineRouteError> {
    fn field<T>(
        raw: Option<&Value>,
        nullable: bool,
        message: &str,
        check: impl FnOnce(&Value) -> Option<T>,
    ) -> std::result::Result<Option<Option<T>>, MachineRouteError> {
        let Some(raw) = raw else { return Ok(None) };
        if raw.is_null() || raw.as_str() == Some("") {
            return Ok(nullable.then_some(None));
        }
        check(raw).map(|value| Some(Some(value))).ok_or_else(|| invalid(message))
    }
    let token = |raw: &Value| raw.as_str().filter(|raw| is_ssh_token(raw)).map(str::to_owned);
    let port = |raw: &Value| json::num(raw).filter(|port| num::is_integer(*port) && (1.0..=65535.0).contains(port)).map(|port| port as i64);
    let file = |raw: &Value| {
        let file = raw.as_str()?;
        let fits = path::is_absolute(file) && str16::len(file) <= 4096 && !re!(r"[\u0000-\u001f]").test(file);
        fits.then(|| file.to_owned())
    };
    Ok(MachineSshOverrides {
        user: field(value.get("user"), nullable, "The SSH user must be one word of letters, digits, '.', '_', '@' or '-'.", token)?,
        port: field(value.get("port"), nullable, "The SSH port must be a number from 1 to 65535.", port)?,
        identity_file: field(value.get("identityFile"), nullable, "The identity file must be an absolute path on the Orquester host.", file)?,
        ssh_alias: field(
            value.get("sshAlias"),
            nullable,
            "The SSH alias must be a Host name from ~/.ssh/config (letters, digits, '.', '_', '@', '-').",
            token,
        )?,
    })
}

fn parse_pair_request(body: Option<&Value>) -> std::result::Result<PairMachineOverSshRequest, MachineRouteError> {
    let raw = match body {
        None | Some(Value::Null) => &Map::new(),
        Some(Value::Object(raw)) => raw,
        Some(_) => return Err(invalid("Send the pairing options as an object.")),
    };
    let MachineSshOverrides { user, port, identity_file, ssh_alias } = parse_ssh_overrides(raw, false)?;
    let mut request = PairMachineOverSshRequest {
        user: user.flatten(),
        port: port.flatten(),
        identity_file: identity_file.flatten(),
        ssh_alias: ssh_alias.flatten(),
        ..Default::default()
    };
    if let Some(fingerprint) = raw.get("acceptHostKeyFingerprint") {
        let Some(fingerprint) = fingerprint.as_str().filter(|fingerprint| is_fingerprint(fingerprint)) else {
            return Err(invalid("`acceptHostKeyFingerprint` must be a SHA256 fingerprint as shown (SHA256:…)."));
        };
        request.accept_host_key_fingerprint = Some(fingerprint.to_owned());
    }
    if let Some(name) = raw.get("name") {
        let Some(name) = name.as_str() else { return Err(invalid("`name` must be text.")) };
        let name = re!(r"\s+", "g").replace(str16::trim(name), " ").to_string();
        if name.is_empty() || str16::len(&name) > MAX_NAME_CHARS || re!(r"[\u0000-\u001f\u007f]").test(&name) {
            return Err(invalid(format!("The name must be one line of 1–{MAX_NAME_CHARS} characters.")));
        }
        request.name = Some(name);
    }
    Ok(request)
}

fn problem(code: MachineProblemCode, machine: &MachineSummary, message: String, fix: impl Into<String>) -> MachineProblem {
    MachineProblem { code, machine_id: Some(machine.id.clone()), message, fix: Some(fix.into()) }
}

/// Wake a machine `viewer` may see (not the daemon's own). An agent's wake is never sent by a Hidden machine.
async fn wake_as(registry: &MachineRegistry, machine: &MachineSummary, viewer: &MachineViewer) -> Result<WakeMachineResponse> {
    let Some(port) = registry.wake_port() else {
        return Ok(WakeMachineResponse {
            sent: false,
            via: None,
            problem: Some(problem(
                MachineProblemCode::WakeUnavailable,
                machine,
                format!("Orquester can't wake {} in this version.", machine.name),
                format!("Turn {} on by hand.", machine.name),
            )),
        });
    };
    let result = port.wake(&machine.id, MachineWakeOptions { agent: *viewer != MachineViewer::Owner }).await?;
    registry.refresh().detach();
    Ok(result)
}

/// The wake `wake_machine` runs after the owner approved its card for an Ask-first machine: a daemon-internal call
/// (`DaemonApi::machine_wake_approved`, in-process only), never an HTTP route, so no caller can skip the card by calling the route. The machine must
/// still be one the chat may see.
pub async fn wake_approved_for_agent(registry: &MachineRegistry, machine_id: &str, thread_id: &str) -> Result<DaemonOutcome<WakeMachineResponse>> {
    let viewer = MachineViewer::Agent { thread_id: Some(thread_id.to_owned()) };
    let Some(machine) = registry.get(machine_id, &viewer) else {
        return Ok(Err(DaemonRefusal::new(MachineErrorCode::MachineNotFound.as_str(), "No such machine.")));
    };
    Ok(Ok(wake_as(registry, &machine, &viewer).await?))
}

impl MachineRoutesDeps {
    fn answer<T: Serialize>(&self, reply: &Reply, result: Result<T>) -> Result<Payload> {
        let error = match result {
            Ok(value) => return reply.send_json(&value),
            Err(error) => error,
        };
        if let Some(MachineRouteError { status, code, message }) = error.downcast_ref::<MachineRouteError>() {
            return reply.code(*status).send_json(&json!({ "code": code, "message": message }));
        }
        if let Some(MachineStoreError { read_only, message }) = error.downcast_ref::<MachineStoreError>() {
            return if *read_only {
                reply.code(409).send_json(&json!({ "code": MachineErrorCode::MachineInvalidRequest, "message": message }))
            } else {
                reply.code(500).send_json(&json!({ "code": "MACHINES_ERROR", "message": message }))
            };
        }
        if error.code() == Some("BOX_IN_USE") {
            return reply.code(409).send_json(&json!({ "code": MachineErrorCode::MachineInUse, "message": error.message() }));
        }
        let message = format!("[machines] a route failed {}", error.message());
        match &self.logger {
            Some(logger) => logger.error(&message),
            None => console().error(&message),
        }
        reply.code(500).send_json(&json!({ "code": "MACHINES_ERROR", "message": "The machine operation failed." }))
    }

    /// The machine `viewer` may see, or 404.
    fn machine_for(&self, id: &str, viewer: &MachineViewer) -> std::result::Result<MachineSummary, MachineRouteError> {
        self.registry.get(id, viewer).ok_or_else(not_found)
    }

    /// An owner-only action: a machine hidden from the caller is 404 first (its existence is not told), then 403.
    fn owner_machine(&self, request: &Request, what: &str) -> std::result::Result<MachineSummary, MachineRouteError> {
        let principal = principal_of(request);
        self.machine_for(request.param("id"), &viewer_of(&principal))?;
        require_owner(&principal, what)?;
        self.machine_for(request.param("id"), &MachineViewer::Owner)
    }

    async fn update(&self, request: &Request) -> Result<MachineResponse> {
        let machine = self.owner_machine(request, "changes a machine's settings")?;
        if machine.self_ == Some(true) {
            return Err(unsupported("This is the machine Orquester runs on: agents always work here, so it has no settings.").into());
        }
        let updated = self.registry.update_policy(&machine.id, parse_update(request.body_value().as_ref())?).await?;
        Ok(MachineResponse { machine: updated.ok_or_else(not_found)? })
    }

    async fn remove(&self, request: &Request) -> Result<RemoveMachineResponse> {
        let machine = self.owner_machine(request, "removes a machine")?;
        if machine.self_ == Some(true) {
            return Err(unsupported("The machine Orquester runs on can't be removed.").into());
        }
        let Some(box_id) = &machine.box_id else {
            self.registry.reset_machine(&machine.id).await?;
            return Ok(RemoveMachineResponse { uninstalled: false, problems: vec![] });
        };
        let RemoveByoMachineResponse { uninstalled, leftovers } = self.boxes.remove_box(box_id).await?;
        // The machine is unpaired whatever else fails: what is left to do is reported, not an error.
        let mut problems = vec![];
        let name = &machine.name;
        if let Some(leftovers) = leftovers {
            let message = format!(
                "{name} could not delete files Orquester added, because its account has no passwordless sudo: {}.",
                leftovers.join(", ")
            );
            problems.push(problem(MachineProblemCode::SudoUnavailable, &machine, message, format!("Delete them on {name} with sudo.")));
        }
        if let Err(error) = self.registry.reset_machine(&machine.id).await {
            if !error.is::<MachineStoreError>() {
                return Err(error);
            }
            problems.push(MachineProblem {
                code: MachineProblemCode::SettingsNotSaved,
                machine_id: Some(machine.id.clone()),
                message: format!("{name} was removed, but the reset of its settings was not saved. {}", error.message()),
                fix: None,
            });
        }
        Ok(RemoveMachineResponse { uninstalled, problems })
    }

    async fn pair_ssh(&self, request: &Request) -> Result<PairMachineOverSshResponse> {
        let machine = self.owner_machine(request, "pairs a machine")?;
        let name = &machine.name;
        if machine.self_ == Some(true) {
            return Err(unsupported("Orquester already runs on this machine; there is nothing to pair.").into());
        }
        if byo_kind_of_machine_os(machine.os).is_none() {
            return Err(unsupported(format!("{name} runs an OS Orquester can't pair (Linux, macOS and Windows can be).")).into());
        }
        if machine.box_id.is_some() && machine.state != MachineState::Pairing {
            return Err(MachineRouteError::new(409, MachineErrorCode::MachineAlreadyPaired, format!("{name} is paired already.")).into());
        }
        let pair_request = parse_pair_request(request.body_value().as_ref())?;
        // The overrides given replace the saved ones, whatever the outcome: a field left blank means this server's SSH setup, so a
        // value saved by an earlier attempt is cleared.
        let overrides = MachineSshOverrides {
            user: Some(pair_request.user.clone()),
            port: Some(pair_request.port),
            identity_file: Some(pair_request.identity_file.clone()),
            ssh_alias: Some(pair_request.ssh_alias.clone()),
        };
        self.registry.update_policy(&machine.id, UpdateMachineRequest { ssh: Some(overrides), ..Default::default() }).await?;
        let failed = |message: String, fix: &str| {
            Ok(PairMachineOverSshResponse::Failed { problem: problem(MachineProblemCode::PairBootstrapFailed, &machine, message, fix) })
        };
        if !self.boxes.pairing_enabled() {
            return failed(
                "Pairing needs the Ephemeral AI VMs plugin, which is turned off.".to_owned(),
                "Turn on Ephemeral AI VMs in Settings → Plugins, then pair again.",
            );
        }
        let Some(port) = self.registry.pairing_port() else {
            return failed(
                format!("Orquester can't pair {name} over SSH in this version."),
                "Use Settings → Plugins → Ephemeral AI VMs → Add your machine, and run the command it shows on the machine.",
            );
        };
        if !self.registry.begin_pairing(&machine.id) {
            let message = format!("{name} is being paired already.");
            return Err(MachineRouteError::new(409, MachineErrorCode::MachinePairingInProgress, message).into());
        }
        let pair = async {
            let target = self.registry.target(&machine.id).ok_or_else(not_found)?;
            let paired = match port.pair_over_ssh(target, pair_request).await? {
                PairMachineOverSshResponse::Pairing { machine } => machine,
                outcome => return Ok(outcome),
            };
            Ok(PairMachineOverSshResponse::Pairing { machine: self.registry.get(&machine.id, &MachineViewer::Owner).unwrap_or(paired) })
        };
        let outcome = pair.await;
        self.registry.end_pairing(&machine.id);
        self.registry.refresh().detach();
        outcome
    }

    async fn restart(&self, request: &Request) -> Result<RestartMachineResponse> {
        let machine = self.owner_machine(request, "restarts a machine")?;
        if machine.self_ == Some(true) {
            return Err(unsupported("This is the machine Orquester runs on; restart it from its own console.").into());
        }
        let Some(restart) = self.restart.as_ref().filter(|_| machine.box_id.is_some()) else {
            let name = &machine.name;
            return Ok(RestartMachineResponse {
                restarting: false,
                problem: Some(problem(
                    MachineProblemCode::RestartFailed,
                    &machine,
                    format!("{name} isn't paired, so Orquester can't restart it."),
                    format!("Pair {name}, or restart it by hand."),
                )),
            });
        };
        restart(machine).await
    }

    async fn wake(&self, request: &Request) -> Result<WakeMachineResponse> {
        let viewer = viewer_of(&principal_of(request));
        let machine = self.machine_for(request.param("id"), &viewer)?;
        if machine.self_ == Some(true) {
            return Err(unsupported("This is the machine Orquester runs on; it is awake.").into());
        }
        if viewer != MachineViewer::Owner && machine.visibility != MachineVisibility::Free {
            let message =
                format!("{} is set to Ask first: waking it needs the owner's approval, which wake_machine asks for on a card.", machine.name);
            return Err(MachineRouteError::new(403, MachineErrorCode::MachineApprovalRequired, message).into());
        }
        wake_as(&self.registry, &machine, &viewer).await
    }
}

/// Register every machines route.
pub fn register_machine_routes(app: &Fastify, deps: MachineRoutesDeps) {
    let deps = Rc::new(deps);
    macro_rules! route {
        ($method:ident, $path:expr, |$deps:ident, $request:ident| $run:expr) => {{
            let deps = deps.clone();
            app.$method($path, move |request, reply| {
                let deps = deps.clone();
                async move {
                    let ($deps, $request) = (&deps, &request);
                    let result = $run;
                    deps.answer(&reply, result)
                }
            });
        }};
    }
    route!(get, machine_routes::LIST, |deps, request| {
        deps.registry.ensure_fresh().await;
        Ok(deps.registry.list(&viewer_of(&principal_of(request))))
    });
    route!(get, "/api/machines/:id", |deps, request| {
        let machine = deps.machine_for(request.param("id"), &viewer_of(&principal_of(request)));
        machine.map(|machine| MachineResponse { machine }).map_err(Into::into)
    });
    route!(patch, "/api/machines/:id", |deps, request| deps.update(request).await);
    route!(delete, "/api/machines/:id", |deps, request| deps.remove(request).await);
    route!(post, "/api/machines/:id/pair-ssh", |deps, request| deps.pair_ssh(request).await);
    route!(post, "/api/machines/:id/restart", |deps, request| deps.restart(request).await);
    route!(post, "/api/machines/:id/wake", |deps, request| deps.wake(request).await);
}
