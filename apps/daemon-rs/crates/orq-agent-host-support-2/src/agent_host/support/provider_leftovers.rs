//! Port of apps/daemon/src/agent-host/support/provider-leftovers.ts
//!
//! The sweep every provider session runs when it ends, natural exits included: what one launch of a provider CLI left running is
//! stopped, by the scope rule of `leftover_processes.rs`.
//!
//! Adapted from T3 Code (MIT): `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts` (`spawnClaudeProcessGroup`: once
//! the CLI exits for any reason, the rest of its group gets SIGKILL, #3089) and `apps/server/src/process/agentScope.ts` (`stop`,
//! #21299). T3 reaps the agent's whole systemd scope; a sweep here is narrower, because one agent-browser daemon and its
//! Chromium are shared by every chat on a host.
//!
//! **The rule.** A process is stopped when, and only when:
//! 1. its environment carries `ORQUESTER_AGENT_LAUNCH=<this launch>` exactly;
//! 2. it is in this launch's recorded scope:
//!    - the CLI's own process group ([`ProviderLeftovers::watch_group`]), when the CLI leads one (Codex, OpenCode). The Claude CLI
//!      leads a group too, but its session does not record it: its scope is its helpers;
//!    - the CLI's helper processes ([`ProviderLeftovers::record_helpers`]): its children once its session opened, before any of
//!      the user's work ran (its MCP servers), and their descendants that stayed in their session;
//! 3. it is not the CLI's lifeline watcher, which ends by itself, nor a shared daemon (agent-browser's, a tmux server);
//! 4. it is still the process the recording saw (pid AND `/proc` starttime).
//!
//! SIGTERM first, SIGKILL past the grace to what a fresh scan still finds.
//!
//! What that leaves running, on purpose: the user's work a Claude chat started in its CLI's group (its background shells: new
//! children of the CLI, never helpers), anything that daemonized, and anything a launch started without the marker. Settings →
//! System lists every marked orphan. Linux-only; elsewhere a no-op.
use super::leftover_processes::{
    AGENT_LAUNCH_ENV_VAR, LeftoverScope, RecordedGroup, RecordedProcess, StopLeftoversOptions, find_launch_root, record_helper_processes,
    record_own_group, stop_leftover_processes,
};
use rt::console::inspect_fields;
use rt::{Deferred, Env, Promise};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// `{ debug, warn }`: a detail (an object, an error) is part of the line, as `rt::console` prints it.
pub use rt::console::Logger as ProviderLeftoversLogger;

/// What a [`ProviderLeftovers`] is made for.
#[derive(Clone)]
pub struct ProviderLeftoversOptions {
    /// The launch's environment: its [`AGENT_LAUNCH_ENV_VAR`] names what the sweep may take.
    pub env: Env,
    /// The adapter's name, for the log lines.
    pub label: String,
    pub logger: Rc<dyn ProviderLeftoversLogger>,
    /// SIGTERM, then SIGKILL this long after. Defaults to `spawn.rs`'s grace.
    pub grace_ms: Option<i64>,
}

/// One launch's leftovers: what it recorded while the CLI lived, and the sweep at its end. Shared as `Rc<ProviderLeftovers>`.
/// Every method starts its work at once, awaited or not.
pub struct ProviderLeftovers {
    options: ProviderLeftoversOptions,
    launch_id: String,
    group: Cell<Option<RecordedGroup>>,
    cli: Cell<Option<RecordedProcess>>,
    helpers: RefCell<Vec<RecordedProcess>>,
    /// The first recording ran: the CLI's children are never taken as helpers again.
    rooted: Cell<bool>,
    /// Recordings and sweeps run one at a time, in call order: a sweep sees every recording asked before it.
    queue: RefCell<Promise<()>>,
}

impl ProviderLeftovers {
    /// Nothing recorded yet.
    pub fn new(options: ProviderLeftoversOptions) -> Rc<Self> {
        let launch_id = options.env.get(AGENT_LAUNCH_ENV_VAR).cloned().unwrap_or_default();
        Rc::new(Self {
            options,
            launch_id,
            group: Cell::default(),
            cli: Cell::default(),
            helpers: RefCell::default(),
            rooted: Cell::default(),
            queue: RefCell::new(Promise::resolved(())),
        })
    }

    /// The CLI was spawned as `pid`: its own process group joins the scope, if it leads one. Never fails.
    pub fn watch_group(self: &Rc<Self>, pid: Option<i64>) -> Promise<()> {
        let this = self.clone();
        self.enqueue(async move {
            if this.group.get().is_none() {
                this.group.set(record_own_group(pid).await);
            }
        })
    }

    /// Record the CLI's helpers. The first call, once the session opened and before any of the user's work ran, takes the CLI's
    /// children; a later one only follows what they started since. The CLI is found among the host's children by the launch
    /// marker (the Claude SDK spawns it, and keeps its pid). Never fails.
    pub fn record_helpers(self: &Rc<Self>) -> Promise<()> {
        let this = self.clone();
        self.enqueue(async move {
            if this.launch_id.is_empty() {
                return;
            }
            let Some(cli) = this.cli.get() else {
                if this.rooted.replace(true) {
                    return;
                }
                let Some(cli) = find_launch_root(&this.launch_id, None).await else { return };
                this.cli.set(Some(cli));
                let helpers = record_helper_processes(cli, &[]).await;
                this.helpers.replace(helpers);
                return;
            };
            // Only what the first recording's helpers started since: never a new child of the CLI.
            let known = this.helpers.borrow().clone();
            if !known.is_empty() {
                let helpers = record_helper_processes(cli, &known).await;
                this.helpers.replace(helpers);
            }
        })
    }

    /// Stop what the launch left in its scope (the module doc's rule). Repeatable; never fails.
    pub fn sweep(self: &Rc<Self>) -> Promise<()> {
        let this = self.clone();
        self.enqueue(async move {
            let scope = LeftoverScope { sessions: Vec::new(), group: this.group.get(), processes: this.helpers.borrow().clone() };
            if this.launch_id.is_empty() || (scope.group.is_none() && scope.processes.is_empty()) {
                return;
            }
            let options = StopLeftoversOptions { scope, launch_id: this.launch_id.clone(), grace_ms: this.options.grace_ms };
            let result = stop_leftover_processes(options).await;
            if result.found > 0 {
                let fields = [("found", result.found.into()), ("terminated", result.terminated.into()), ("killed", result.killed.into())];
                let line = format!("{}: stopped what the agent left running {}", this.options.label, inspect_fields(&fields));
                this.options.logger.debug(&line);
            }
        })
    }

    /// Runs `step` once what was asked before it has ended. TS's `could not …` warning has no line here: no step can fail.
    fn enqueue(&self, step: impl Future<Output = ()> + 'static) -> Promise<()> {
        let done = Deferred::new();
        let next = done.promise();
        let previous = self.queue.replace(next.clone());
        rt::spawn(async move {
            previous.await;
            step.await;
            done.resolve(());
        })
        .detach();
        next
    }
}

#[cfg(test)]
#[path = "provider_leftovers_test.rs"]
mod provider_leftovers_test;
