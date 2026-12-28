//! Port of apps/daemon/src/agent-host/orchestration/launch-config.ts
//!
//! The per-thread launch configuration.
//!
//! `CreateHostThreadRequest` carries `launch_env` / `unset_env` / `home_path`: **exactly** what a terminal launch of the same registry
//! entry gets today, composed by the daemon because only the daemon has the sources (the entry's own env, `<appdir>/daemon/env/<id>.env`,
//! and every `resolveExtraEnv` contributor), and `server_pool`, the keyed provider server an OpenCode thread runs on, and `profile`, the
//! Agent Profile the thread launches with ([`HostThreadProfile`], handed to every session start).
//!
//! It has to be **persisted**: the daemon sends it once, at create, and a session is started long afterwards, by lazy recovery or
//! by the reconcile, both of which can run in a host that started after the daemon did. A host that kept this in memory would
//! relaunch a thread without its launcher env (an `opencode.env` proxy, the account home) and talk to the wrong endpoint, or as the wrong
//! identity, without saying so.
//!
//! It is **not** thread-head state: that schema is a shared contract and strips what it does not know, so this lives in its own file
//! beside `meta.json` inside the thread's directory. Deleting the thread removes the directory, so it needs no cascade of its own.
use crate::agent_host::boxes::launch_info::{parse_host_thread_box, string_list, string_record};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::{
    CreateHostThreadRequest, ForkHostThreadRequest, HostThreadBox, HostThreadCreateFields, HostThreadProfile, HostThreadServerPool, SetThreadIdentityRequest,
    ThreadLaunchProfileResponse,
};
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::serde_ext::is_false;
use rt::{Result, path};
use serde::Serialize;
use serde_json::{Value, json};
use std::rc::Rc;

/// `launch.json`. Written as this serialises, read back only through the store's field-wise parse (which is why it has no
/// `Deserialize`): the file outlives the build that wrote it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLaunchConfig {
    /// Layered over the adapter's own extras; the daemon's values win.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_env: Option<IndexMap<String, String>>,
    /// Ambient vars removed from the built env: the `unset` half.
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
    /// The file named a `profile` that does not read, so the session start FAILS rather than quietly launching a profile thread as Global.
    /// Set on load and kept by a rewrite of the same config (a rolled-back switch); a profile switch
    /// writes a fresh config without it. `true` or absent.
    #[serde(skip_serializing_if = "is_false")]
    pub profile_unreadable: bool,
    /// boxes: the box the thread's CLI runs in, handed to the adapter as `StartSessionInput.box`. Omitted: this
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
    /// The thread is left with no launch config; fine when it had none.
    async fn remove(&self, thread_id: &str) -> Result<()>;
}

/// Field-wise with a fallback: the file outlives the build that wrote it, so an unreadable or half-understood one degrades to "no
/// launcher env" rather than failing the thread. Any other field (an older build's `proxyRefId` among them) is ignored.
pub(super) fn parse_thread_launch_config(value: &Value) -> Option<ThreadLaunchConfig> {
    let value = value.as_object()?;
    let named = |key: &str| value.get(key).filter(|named| !named.is_null());
    let marked = |key: &str| value.get(key) == Some(&Value::Bool(true));
    let profile = named("profile").map(parse_host_thread_profile);
    let box_ = named("box").map(parse_host_thread_box);
    Some(ThreadLaunchConfig {
        launch_env: Some(string_record(value.get("launchEnv"))).filter(|env| !env.is_empty()),
        unset_env: Some(string_list(value.get("unsetEnv"))).filter(|names| !names.is_empty()),
        home_path: value.get("homePath").and_then(Value::as_str).filter(|path| !path.is_empty()).map(str::to_owned),
        server_pool: value.get("serverPool").and_then(parse_server_pool),
        profile_unreadable: profile == Some(None) || marked("profileUnreadable"),
        profile: profile.flatten(),
        box_unreadable: box_ == Some(None) || marked("boxUnreadable"),
        box_: box_.flatten(),
    })
}

/// The shape only: a key and string-valued env entries. Whether the pool can APPLY the spec (a reserved key or variable) is the adapter's
/// to decide: it refuses the session rather than quietly running the thread on another server, and dropping the spec here would do
/// exactly that.
fn parse_server_pool(value: &Value) -> Option<HostThreadServerPool> {
    let value = value.as_object()?;
    Some(HostThreadServerPool {
        key: value.get("key")?.as_str().filter(|key| !key.is_empty())?.to_owned(),
        env: Some(string_record(value.get("env"))).filter(|env| !env.is_empty()),
        unset_env: Some(string_list(value.get("unsetEnv"))).filter(|names| !names.is_empty()),
    })
}

/// A [`HostThreadProfile`], or `None` when the value is not one: the three fields non-empty strings and `preparedDir` absolute. Extra
/// fields are dropped. Used for both the persisted file and the requests that carry one.
pub fn parse_host_thread_profile(value: &Value) -> Option<HostThreadProfile> {
    let field = |key: &str| value.as_object()?.get(key)?.as_str().filter(|text| !text.is_empty());
    let (profile_id, revision, prepared_dir) = (field("profileId")?, field("revision")?, field("preparedDir")?);
    path::is_absolute(prepared_dir).then(|| HostThreadProfile {
        profile_id: profile_id.to_owned(),
        revision: revision.to_owned(),
        prepared_dir: prepared_dir.to_owned(),
    })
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
    let request = request.into();
    parse_thread_launch_config(&json!({
        "launchEnv": request.launch_env,
        "unsetEnv": request.unset_env,
        "homePath": request.home_path,
        "serverPool": request.server_pool,
        "profile": profile,
        "box": request.box_,
    }))
    .unwrap_or_default()
}

const LAUNCH_CONFIG_FILE: &str = "launch.json";

struct FileLaunchConfigStore {
    root_dir: String,
}
impl FileLaunchConfigStore {
    fn path_for(&self, thread_id: &str) -> String {
        path::join(&[&self.root_dir, "threads", thread_id, LAUNCH_CONFIG_FILE])
    }
}
#[async_trait(?Send)]
impl LaunchConfigStore for FileLaunchConfigStore {
    async fn load(&self, thread_id: &str) -> Result<Option<ThreadLaunchConfig>> {
        // Missing or unreadable: a thread created before this file existed, or one whose launcher has no env at all.
        let Ok(text) = fs::read_file_to_string(&self.path_for(thread_id)).await else { return Ok(None) };
        Ok(rt::json::parse(&text).ok().and_then(|value| parse_thread_launch_config(&value)))
    }
    async fn save(&self, thread_id: &str, config: &ThreadLaunchConfig) -> Result<()> {
        let path = self.path_for(thread_id);
        fs::mkdir(&path::dirname(&path), MkdirOptions::RECURSIVE).await?;
        let tmp = format!("{path}.tmp");
        fs::write_file_with(&tmp, rt::json::stringify_pretty(config, 2), WriteFileOptions::new().mode(0o600)).await?;
        fs::rename(&tmp, &path).await
    }
    async fn remove(&self, thread_id: &str) -> Result<()> {
        fs::rm(&self.path_for(thread_id), RmOptions::FORCE).await
    }
}

/// `<root_dir>/threads/<threadId>/launch.json`, written atomically (tmp + rename) and 0600: a launcher env can carry a credential.
pub fn create_file_launch_config_store(root_dir: &str) -> Rc<dyn LaunchConfigStore> {
    Rc::new(FileLaunchConfigStore { root_dir: root_dir.to_owned() })
}

#[cfg(test)]
#[path = "launch_config_test.rs"]
mod launch_config_test;
