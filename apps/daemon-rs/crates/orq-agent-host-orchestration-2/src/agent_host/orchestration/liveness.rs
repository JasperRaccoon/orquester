//! Port of apps/daemon/src/agent-host/orchestration/liveness.ts
//!
//! Agent host: the background-liveness registry (spec §3.1, §6.4).
//!
//! Ported from T3 Code (MIT): `apps/server/src/orchestration/ThreadBackgroundLiveness.ts`.
//!
//! Subagent fleets, background shells and watch loops keep running inside the provider process after the turn that launched them has
//! settled. This is what stops a thread reading `idle` with a "finished" attention stamp (and firing a push) while an agent is still working
//! in it, and what a deploy's drain-restart waits on: a restart kills every one of them.
//!
//! In memory only, on purpose: after a host restart the registry is empty, which is correct, because orphaned background work is not live.
//!
//! **A row is live until its work ends, never until it falls silent.** A task leaves on its own terminal row, when its provider process goes
//! (`session.exited`), or when the adapter that owns it says its work is gone ([`TaskLivenessProbe`]: Claude's own live-task set, which the
//! CLI's level signal keeps; a Grok shell's own process, by its pid). Silence proves nothing: a test suite with its output sent to a file
//! runs for twenty minutes without a line. Only a task whose adapter can answer nothing about it (no probe, or an answer of `None`) is
//! bounded by time, and generously ([`UNCHECKED_BACKGROUND_TTL_MS`]), as the guard against a provider that never reports an end. An agent
//! row that carries its own `liveness_ttl_ms` (Grok's subagents, which run inside the CLI and report a heartbeat about every ten seconds)
//! keeps that bound while its adapter cannot answer for it.
use super::runtime_seams::{Clock, system_clock};
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{LiveBackgroundTask, LiveBackgroundTaskKind, LivenessRegistry, TaskLivenessProbe};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    BackgroundLiveness, INERT_TASK_TYPES, MONITOR_TASK_TYPES, RuntimeEvent, RuntimeEventBody, RuntimeTaskStatus, TaskAgentLinkage,
};
use rt::str16;
use std::cell::RefCell;
use std::rc::Rc;

/// How long a watch loop or shell whose adapter cannot say whether it still runs ([`TaskLivenessProbe`] answers `None`) counts as live after
/// its last transition. Long on purpose: it only guards against a provider that never reports an end, and a shorter bound killed real work.
const UNCHECKED_BACKGROUND_TTL_MS: i64 = 6 * 60 * 60_000;

/// *T3: `ThreadBackgroundLiveness.ts:35-41`.*
const TERMINAL_STATUSES: &[&str] = &["completed", "failed", "stopped", "cancelled", "interrupted"];

/// What [`create_liveness_registry`] runs on; the default is production's.
#[derive(Clone, Default)]
pub struct LivenessRegistryOptions {
    /// `None`: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// The adapters' answer to "is this task's work still running?"; settable later ([`LivenessRegistry::set_probe`]).
    pub probe: Option<TaskLivenessProbe>,
}

/// An empty registry. It calls the probe with no borrow of its own state held, so a probe may read the registry back.
pub fn create_liveness_registry(options: LivenessRegistryOptions) -> Rc<dyn LivenessRegistry> {
    Rc::new(Registry {
        clock: options.clock.unwrap_or_else(system_clock),
        probe: RefCell::new(options.probe),
        state_by_thread_id: RefCell::default(),
    })
}

struct TaskEntry {
    /// When the task was first seen live (epoch ms).
    since: i64,
    /// Its last transition (epoch ms), for [`UNCHECKED_BACKGROUND_TTL_MS`].
    last_seen_at: i64,
    /// An agent's own bound: when it stops counting unless re-armed (`liveness_ttl_ms`), or `None`.
    expires_at: Option<i64>,
    task_type: Option<String>,
    title: Option<String>,
}

#[derive(Default)]
struct ThreadLivenessState {
    agents: IndexMap<String, TaskEntry>,
    /// Watch loops and background shells ([`MONITOR_TASK_TYPES`]).
    monitors: IndexMap<String, TaskEntry>,
}

impl ThreadLivenessState {
    fn bucket(&mut self, kind: LiveBackgroundTaskKind) -> &mut IndexMap<String, TaskEntry> {
        match kind {
            LiveBackgroundTaskKind::Agent => &mut self.agents,
            LiveBackgroundTaskKind::Background => &mut self.monitors,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TaskTransitionKind {
    Started,
    Progress,
    Updated,
    Completed,
}

struct TaskTransition<'a> {
    thread_id: &'a str,
    task_id: &'a str,
    task_type: Option<&'a str>,
    status: Option<&'static str>,
    kind: TaskTransitionKind,
    agent_id: Option<&'a str>,
    title: Option<&'a str>,
    /// The row's `liveness_ttl_ms`, when it is positive.
    liveness_ttl_ms: Option<i64>,
}

/// Only the four `task.*` arms feed the registry. `session.exited` clears the thread; everything else is ignored.
fn transition_for(event: &RuntimeEvent) -> Option<TaskTransition<'_>> {
    type Parts<'a> = (&'a str, &'a TaskAgentLinkage, Option<&'static str>, TaskTransitionKind, Option<&'a str>);
    let (task_id, linkage, status, kind, description): Parts<'_> = match &event.body {
        RuntimeEventBody::TaskStarted(p) => (&p.task_id, &p.linkage, None, TaskTransitionKind::Started, p.description.as_deref()),
        RuntimeEventBody::TaskProgress(p) => {
            (&p.task_id, &p.linkage, p.status.map(RuntimeTaskStatus::as_str), TaskTransitionKind::Progress, Some(&p.description))
        }
        RuntimeEventBody::TaskUpdated(p) => {
            (&p.task_id, &p.linkage, p.status.map(RuntimeTaskStatus::as_str), TaskTransitionKind::Updated, p.description.as_deref())
        }
        RuntimeEventBody::TaskCompleted(p) => (&p.task_id, &p.linkage, Some(p.status.as_str()), TaskTransitionKind::Completed, None),
        _ => return None,
    };
    if task_id.is_empty() {
        return None;
    }
    Some(TaskTransition {
        thread_id: &event.thread_id,
        task_id,
        task_type: linkage.task_type.as_deref(),
        status,
        kind,
        // The task's own `agent_id` marks work launched from inside a subagent; it is on the payload linkage, and the envelope carries
        // it too.
        agent_id: linkage.agent_id.as_deref().or(event.agent_id.as_deref()),
        title: non_blank(linkage.title.as_deref()).or_else(|| non_blank(description)),
        liveness_ttl_ms: linkage.liveness_ttl_ms.filter(|ttl| *ttl > 0),
    })
}

struct Registry {
    clock: Rc<dyn Clock>,
    probe: RefCell<Option<TaskLivenessProbe>>,
    state_by_thread_id: RefCell<IndexMap<String, ThreadLivenessState>>,
}

impl Registry {
    fn now(&self) -> i64 {
        self.clock.now().ms().unwrap_or(0)
    }

    /// Classification is per transition, not sticky: a task first seen without a task type may later reveal itself as a shell, become inert,
    /// or turn out to be agent-owned. Every path drops any prior entry for the task so a stale bucket assignment cannot pin the thread's
    /// status.
    fn drop_task(&self, thread_id: &str, task_id: &str) -> Option<TaskEntry> {
        let mut threads = self.state_by_thread_id.borrow_mut();
        let state = threads.get_mut(thread_id)?;
        let agent = state.agents.shift_remove(task_id);
        let monitor = state.monitors.shift_remove(task_id);
        drop_if_empty(&mut threads, thread_id);
        agent.or(monitor)
    }

    /// The adapter's answer for one task.
    fn ask(&self, thread_id: &str, task_id: &str) -> Option<bool> {
        let probe = self.probe.borrow().clone()?;
        probe(thread_id, task_id)
    }

    /// Evaluated on every read and write, so no timer can leak. A task its adapter says is gone leaves; one it says runs stays, however
    /// quiet; one it cannot answer for is bounded: an agent by its own `liveness_ttl_ms`, a watch loop or shell by
    /// [`UNCHECKED_BACKGROUND_TTL_MS`].
    fn settle(&self, thread_id: &str) {
        let now = self.now();
        for kind in [LiveBackgroundTaskKind::Agent, LiveBackgroundTaskKind::Background] {
            let task_ids: Vec<String> = match self.state_by_thread_id.borrow_mut().get_mut(thread_id) {
                Some(state) => state.bucket(kind).keys().cloned().collect(),
                None => return,
            };
            for task_id in task_ids {
                let answer = self.ask(thread_id, &task_id);
                if answer == Some(true) {
                    continue;
                }
                let mut threads = self.state_by_thread_id.borrow_mut();
                let Some(entries) = threads.get_mut(thread_id).map(|state| state.bucket(kind)) else { return };
                let gone = entries.get(&task_id).is_some_and(|entry| {
                    answer == Some(false)
                        || entry.expires_at.is_some_and(|at| at <= now)
                        || (kind == LiveBackgroundTaskKind::Background && entry.last_seen_at <= now - UNCHECKED_BACKGROUND_TTL_MS)
                });
                if gone {
                    entries.shift_remove(&task_id);
                }
            }
        }
    }

    /// `read` of the thread's settled state, or `None` when nothing of it is live.
    fn read_state<T>(&self, thread_id: &str, read: impl FnOnce(&ThreadLivenessState) -> T) -> Option<T> {
        if !self.state_by_thread_id.borrow().contains_key(thread_id) {
            return None;
        }
        self.settle(thread_id);
        let mut threads = self.state_by_thread_id.borrow_mut();
        drop_if_empty(&mut threads, thread_id);
        threads.get(thread_id).map(read)
    }

    fn record(&self, input: &TaskTransition<'_>) {
        // A gone entry must read as gone to the status-free check below.
        self.read_state(input.thread_id, |_| ());
        let task_type = input.task_type;
        if task_type.is_some_and(|t| INERT_TASK_TYPES.contains(&t)) {
            self.drop_task(input.thread_id, input.task_id);
            return;
        }
        // A subagent's own non-agent work (its shells and monitors) is background work like the parent's: while its agent runs the agent's
        // entry already reads "working", and once the agent finishes the shell may run on (Claude keeps it in its live set, the finished
        // agent its `parent_task_id`), so it must keep the thread "monitoring" until its own end, never vanish with its owner. Nested agents
        // keep their own type: they can outlive their parent and must keep the thread working.
        //
        // An `agent_id` equal to the task's OWN id names no owner: Grok stamps every row of a background shell with the shell itself
        // (`adapters/grok/background_tasks`). Such a row is the task's own, classified by its type like any other. Codex and OpenCode type
        // every live row `subagent` (Codex's Stop/exit closer carries no type, but it is terminal either way), so none of them reads
        // differently.
        let monitor_type = task_type.is_some_and(|t| MONITOR_TASK_TYPES.contains(&t));
        let owned_work =
            input.agent_id.is_some_and(|id| !str16::trim(id).is_empty() && id != input.task_id) && (task_type.is_none() || monitor_type);

        // `idle` counts as not live: a resting (resumable) child is not doing anything, and an all-idle fleet must not pin "working".
        let terminal = input.kind == TaskTransitionKind::Completed
            || input.status == Some("idle")
            || input.status.is_some_and(|status| TERMINAL_STATUSES.contains(&status));
        if terminal {
            self.drop_task(input.thread_id, input.task_id);
            return;
        }

        // Status-free progress and metadata updates are not restarts. A delayed row after `idle` must not put the task back in the live set.
        if matches!(input.kind, TaskTransitionKind::Progress | TaskTransitionKind::Updated) && input.status.is_none() {
            let threads = self.state_by_thread_id.borrow();
            let still_live = threads
                .get(input.thread_id)
                .is_some_and(|state| state.agents.contains_key(input.task_id) || state.monitors.contains_key(input.task_id));
            if !still_live {
                return;
            }
        }

        let previous = self.drop_task(input.thread_id, input.task_id);
        let now = self.now();
        let (since, previous_type, previous_title) = previous.map_or((now, None, None), |p| (p.since, p.task_type, p.title));
        let monitor = owned_work || monitor_type;
        let entry = TaskEntry {
            since,
            last_seen_at: now,
            expires_at: if monitor { None } else { input.liveness_ttl_ms.map(|ttl| now.saturating_add(ttl)) },
            task_type: task_type.map(str::to_owned).or(previous_type),
            title: input.title.map(str::to_owned).or(previous_title),
        };
        let kind = if monitor { LiveBackgroundTaskKind::Background } else { LiveBackgroundTaskKind::Agent };
        let mut threads = self.state_by_thread_id.borrow_mut();
        threads.entry(input.thread_id.to_owned()).or_default().bucket(kind).insert(input.task_id.to_owned(), entry);
    }
}

impl LivenessRegistry for Registry {
    fn observe(&self, event: &RuntimeEvent) {
        if matches!(event.body, RuntimeEventBody::SessionExited(_)) {
            // The provider process that ran every task of the thread is gone.
            self.clear(&event.thread_id);
            return;
        }
        if let Some(transition) = transition_for(event) {
            self.record(&transition);
        }
    }

    fn liveness(&self, thread_id: &str) -> Option<BackgroundLiveness> {
        self.read_state(thread_id, |state| {
            if !state.agents.is_empty() {
                Some(BackgroundLiveness::Working)
            } else if !state.monitors.is_empty() {
                Some(BackgroundLiveness::Monitoring)
            } else {
                None
            }
        })?
    }

    fn live_agent_count(&self, thread_id: &str) -> i64 {
        self.read_state(thread_id, |state| state.agents.len() as i64).unwrap_or(0)
    }

    fn live_tasks(&self, thread_id: &str) -> Vec<LiveBackgroundTask> {
        self.read_state(thread_id, |state| {
            let agents = state.agents.iter().map(|row| (LiveBackgroundTaskKind::Agent, row));
            let monitors = state.monitors.iter().map(|row| (LiveBackgroundTaskKind::Background, row));
            agents
                .chain(monitors)
                .map(|(kind, (task_id, entry))| LiveBackgroundTask {
                    task_id: task_id.clone(),
                    kind,
                    since: rt::date::iso(entry.since),
                    task_type: entry.task_type.clone(),
                    title: entry.title.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
    }

    fn set_probe(&self, probe: Option<TaskLivenessProbe>) {
        // The old probe is dropped after the borrow: what it captured may reach back here.
        let _previous = self.probe.replace(probe);
    }

    fn clear(&self, thread_id: &str) {
        self.state_by_thread_id.borrow_mut().shift_remove(thread_id);
    }
}

fn drop_if_empty(threads: &mut IndexMap<String, ThreadLivenessState>, thread_id: &str) {
    if threads.get(thread_id).is_some_and(|state| state.agents.is_empty() && state.monitors.is_empty()) {
        threads.shift_remove(thread_id);
    }
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !str16::trim(text).is_empty())
}

#[cfg(test)]
#[path = "liveness_test.rs"]
mod liveness_test;
