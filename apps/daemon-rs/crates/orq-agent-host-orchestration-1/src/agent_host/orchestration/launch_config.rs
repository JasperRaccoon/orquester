//! Port of apps/daemon/src/agent-host/orchestration/launch-config.ts
//!
//! The per-thread launch configuration (spec §3.1 "Launch environment for provider children", §6.1).
//!
//! `CreateHostThreadRequest` carries `launch_env` / `unset_env` / `home_path`: **exactly** what a terminal launch of the same registry
//! entry gets today, composed by the daemon because only the daemon has the sources (the entry's own env, `<appdir>/daemon/env/<id>.env`,
//! and every `resolveExtraEnv` contributor), and `server_pool`, the keyed provider server an OpenCode thread runs on, and `profile`, the
//! Agent Profile the thread launches with ([`HostThreadProfile`], handed to every session start).
//!
//! It has to be **persisted**: the daemon sends it once, at create, and a session is started long afterwards, by lazy recovery (§4.1) or
//! by the §3.3 reconcile, both of which can run in a host that started after the daemon did. A host that kept this in memory would
//! relaunch a thread without its launcher env (an `opencode.env` proxy, the account home) and talk to the wrong endpoint, or as the wrong
//! identity, without saying so.
//!
//! It is **not** thread-head state: that schema is a shared contract and strips what it does not know, so this lives in its own file
//! beside `meta.json` inside the thread's directory. Deleting the thread removes the directory, so it needs no cascade of its own.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::{
    CreateHostThreadRequest, ForkHostThreadRequest, HostThreadBox, HostThreadCreateFields, HostThreadProfile, HostThreadServerPool, SetThreadIdentityRequest,
    ThreadLaunchProfileResponse,
};
use rt::Result;
use rt::serde_ext::is_false;
use serde::Serialize;
use serde_json::Value;
use std::rc::Rc;

/// `launch.json`. Written as this serialises, read back only through the store's field-wise parse (which is why it has no
/// `Deserialize`): the file outlives the build that wrote it (§8).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLaunchConfig {
    /// Layered over the adapter's own extras; the daemon's values win.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_env: Option<IndexMap<String, String>>,
    /// Ambient vars removed from the built env: the `unset` half of §3.1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unset_env: Option<Vec<String>>,
    /// The daemon's resolved absolute home dir. Never on a client wire.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_path: Option<String>,
    /// The keyed provider server the thread runs on (OpenCode), handed to the adapter as `StartSessionInput.serverPool`. Omitted: the
    /// global server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_pool: Option<HostThreadServerPool>,
    /// The Agent Profile the thread launches with, handed to the adapter as `StartSessionInput.profile`. Omitted: Global.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<HostThreadProfile>,
    /// The file named a `profile` that does not read, so the session start FAILS rather than quietly launching a profile thread as Global
    /// (spec 2026-10-18 §2 anti-goals). Set on load and kept by a rewrite of the same config (a rolled-back switch); a profile switch
    /// writes a fresh config without it. `true` or absent.
    #[serde(skip_serializing_if = "is_false")]
    pub profile_unreadable: bool,
    /// boxes: the box the thread's CLI runs in (spec 2026-10-19 §8.5), handed to the adapter as `StartSessionInput.box`. Omitted: this
    /// machine.
    #[serde(rename = "box", skip_serializing_if = "Option::is_none")]
    pub box_: Option<HostThreadBox>,
    /// boxes: the file named a `box` that does not read, so the session start FAILS rather than running the CLI on this machine in the
    /// project's empty stub directory. `true` or absent.
    #[serde(skip_serializing_if = "is_false")]
    pub box_unreadable: bool,
}

/// Where the launch configurations are kept.
#[async_trait(?Send)]
pub trait LaunchConfigStore {
    /// The thread's configuration, or `None` when it has none or the file does not read.
    async fn load(&self, thread_id: &str) -> Result<Option<ThreadLaunchConfig>>;
    async fn save(&self, thread_id: &str, config: &ThreadLaunchConfig) -> Result<()>;
}

/// A [`HostThreadProfile`], or `None` when the value is not one: the three fields non-empty strings and `preparedDir` absolute. Extra
/// fields are dropped. Used for both the persisted file and the requests that carry one.
pub fn parse_host_thread_profile(value: &Value) -> Option<HostThreadProfile> {
    todo!()
}

/// The launch fields of a create, fork or identity request, or of the daemon's profile answer: each converts into it by reference.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaunchConfigRequest {
    pub launch_env: Option<IndexMap<String, String>>,
    pub unset_env: Option<Vec<String>>,
    pub home_path: Option<String>,
    pub server_pool: Option<HostThreadServerPool>,
    /// boxes: unvalidated JSON, checked like the persisted copy; one that does not read marks the config.
    pub box_: Option<Value>,
}
impl From<&HostThreadCreateFields> for LaunchConfigRequest {
    fn from(request: &HostThreadCreateFields) -> Self {
        Self {
            launch_env: request.launch_env.clone(),
            unset_env: request.unset_env.clone(),
            home_path: request.home_path.clone(),
            server_pool: request.server_pool.clone(),
            box_: request.box_.as_ref().map(rt::json::to_value),
        }
    }
}
impl From<&CreateHostThreadRequest> for LaunchConfigRequest {
    fn from(request: &CreateHostThreadRequest) -> Self {
        (&request.fields).into()
    }
}
impl From<&ForkHostThreadRequest> for LaunchConfigRequest {
    fn from(request: &ForkHostThreadRequest) -> Self {
        (&request.fields).into()
    }
}
impl From<&SetThreadIdentityRequest> for LaunchConfigRequest {
    fn from(request: &SetThreadIdentityRequest) -> Self {
        Self {
            launch_env: request.launch_env.clone(),
            unset_env: request.unset_env.clone(),
            home_path: request.home_path.clone(),
            server_pool: request.server_pool.clone(),
            box_: request.box_.as_ref().map(rt::json::to_value),
        }
    }
}
impl From<&ThreadLaunchProfileResponse> for LaunchConfigRequest {
    /// It carries no box: a project never leaves the one it is in.
    fn from(answer: &ThreadLaunchProfileResponse) -> Self {
        Self {
            launch_env: answer.launch_env.clone(),
            unset_env: answer.unset_env.clone(),
            home_path: answer.home_path.clone(),
            server_pool: answer.server_pool.clone(),
            box_: None,
        }
    }
}

/// Pick the launch fields off a create, fork or identity request, dropping empty ones. `profile` is the one the caller RESOLVED (a fork's
/// inherited one, an identity switch's unchanged one), already validated with [`parse_host_thread_profile`]; `None`, Global.
pub fn launch_config_from_request(request: impl Into<LaunchConfigRequest>, profile: Option<HostThreadProfile>) -> ThreadLaunchConfig {
    todo!()
}

const LAUNCH_CONFIG_FILE: &str = "launch.json";

/// `<root_dir>/threads/<threadId>/launch.json`, written atomically (tmp + rename) and 0600: a launcher env can carry a credential.
pub fn create_file_launch_config_store(root_dir: &str) -> Rc<dyn LaunchConfigStore> {
    todo!()
}
