//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! What a chat launch is composed of: the account's environment, the Agent Profile over it, the project's box, the prepared home.
use super::{AgentChatService, ChatBoxes, ChatLaunchEnv, ChatSessionError, ChatSessionProfiles, as_chat_error};
use crate::agent_chat::home_prep::mark_claude_project_trusted;
use orq_agent_host_support_1::agent_host::host_protocol::{AgentHostCapability, HostThreadBox, HostThreadCreateFields};
use orq_agent_host_support_2::agent_host::support::env::{account_home_env_var, ambient_credential_env_vars};
use orq_api_5::api_pkg::{BoxOs, BoxPathMap, RegistryEntry, box_path_map_for};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHomeKind, AgentAdapterId};
use orq_boxes_1::boxes::contracts::ProjectLocation;
use orq_config_3::config_pkg::{AgentChatHome, box_socket_path};
use orq_root_3::session_profiles::errors::SessionProfileError;
use orq_root_6::sessions::SessionExtraEnvContext;
use orq_session_profiles_3::session_profiles::launch::{ChatLaunchFields, ProfileLaunchRequest, ResolvedProfileLaunch};
use rt::Result;

/// The installed, enabled registry entry, or `None`.
pub(super) fn available(entry: Option<RegistryEntry>) -> Option<RegistryEntry> {
    entry.filter(|entry| entry.enabled && entry.resolved_bin.as_ref().is_some_and(|bin| !bin.is_empty()))
}

/// Which HOME the thread's provider child runs under (the §5.2 `home` field): a managed account's home, else the system one.
pub(super) fn resolve_home_kind(account_id: &str) -> AgentChatHome {
    if account_id.is_empty() { AgentChatHome::System } else { AgentChatHome::Account }
}
/// [`resolve_home_kind`] as the host's requests spell it.
pub(super) fn host_home_kind(account_id: &str) -> AccountHomeKind {
    if account_id.is_empty() { AccountHomeKind::System } else { AccountHomeKind::Account }
}

/// `account_id || SYSTEM_ACCOUNT_ID`.
pub(super) fn explicit_account(account_id: &str) -> String {
    if account_id.is_empty() { orq_api_5::api_pkg::SYSTEM_ACCOUNT_ID } else { account_id }.to_owned()
}

/// A profile refusal as the chat routes answer it (the profile's own code and message).
pub(super) fn profile_refusal(error: rt::Error) -> rt::Error {
    match error.downcast_ref::<SessionProfileError>() {
        Some(refusal) => ChatSessionError::with_code(&refusal.message, refusal.code.as_str()).into(),
        None => error,
    }
}

/// `...launchFields, ...boxField` over a host request.
pub(super) fn lay_launch(fields: &mut HostThreadCreateFields, launch: ChatLaunchFields, box_: Option<HostThreadBox>) {
    let ChatLaunchFields { launch_env, unset_env, home_path, server_pool } = launch;
    fields.launch_env = Some(launch_env);
    fields.unset_env = unset_env;
    fields.home_path = home_path;
    fields.server_pool = server_pool;
    fields.box_ = box_;
}

impl AgentChatService {
    pub(super) fn profiles(&self) -> Option<ChatSessionProfiles> {
        self.session_profiles.borrow().clone().or_else(|| self.opts.session_profiles.clone())
    }

    /// Where a project lives, with the box seam that says so; `None` without one, or for no project.
    fn located(&self, project_path: &str) -> Option<(ChatBoxes, ProjectLocation)> {
        let boxes = self.boxes.borrow().clone().or_else(|| self.opts.boxes.clone())?;
        if project_path.is_empty() {
            return None;
        }
        let location = (boxes.locate)(project_path);
        Some((boxes, location))
    }

    /// A chat whose project's box was destroyed: why no agent can run in it (its transcript stays readable).
    pub(super) fn destroyed_box_refusal(&self, id: &str) -> Option<String> {
        let project_path = self.chat.get(id)?.project_path;
        match self.located(&project_path)?.1 {
            ProjectLocation::Box { record, .. } if record.state == "destroyed" => {
                Some("This project's box was destroyed, so no agent can run in it. Its transcript stays readable here.".to_owned())
            }
            _ => None,
        }
    }

    /// The `box` launch field of a chat in `project_path`, or `None` for a host project. Refused (a [`ChatSessionError`] the chat shows) when the
    /// project's box cannot take a chat: the agent host predates boxes (it would run the CLI here, in the empty stub), the chat runs as the System
    /// account (its logins are refreshed outside Orquester, spec §7), or the box is destroyed or has never connected.
    pub(super) fn box_launch_for(&self, project_path: &str, adapter: AgentAdapterId, account_id: &str) -> Result<Option<HostThreadBox>> {
        let Some((boxes, ProjectLocation::Box { box_id, record, connection })) = self.located(project_path) else { return Ok(None) };
        let refuse = |message: &str, code: &str| Err(ChatSessionError::with_code(message, code).into());
        if record.state == "destroyed" {
            return refuse("This project's box was destroyed, so no agent can run in it.", "BOX_DESTROYED");
        }
        if !self.supervisor.host_supports(AgentHostCapability::Boxes, 1) {
            return refuse("Chats in a box project need the updated agent host, which starts once no turn is running. Try again then.", "COMMAND_REJECTED");
        }
        if adapter == AgentAdapterId::Antigravity {
            return refuse("Antigravity requires the CLI login on this host and cannot run in a box.", "COMMAND_REJECTED");
        }
        // OpenCode has no managed accounts: it runs as the System identity with API-key providers.
        if adapter != AgentAdapterId::Opencode && account_id.is_empty() {
            return refuse(
                "Chats in a box project run with an Orquester-managed account, not the System login. Pick an account for this chat.",
                "BOX_SYSTEM_ACCOUNT",
            );
        }
        let Some(connection) = connection else {
            return refuse("This project's box has not connected yet. Try again once it shows ready.", "BOX_NOT_READY");
        };
        Ok(Some(HostThreadBox {
            socket_path: box_socket_path(&self.opts.base_dir, &box_id),
            sys: (*connection.sys()).clone(),
            paths: connection.paths(),
            tooling: boxes.tooling.map(|tooling| tooling(&box_id)).unwrap_or_default(),
            system_packages: Some(record.provider != "byo"),
            box_id,
        }))
    }

    /// The box a chat in `project_path` runs its CLI in ([`Self::box_launch_for`]); `None` for a host project or a destroyed box.
    pub(super) fn project_box_id_of(&self, project_path: &str) -> Option<String> {
        match self.located(project_path)?.1 {
            ProjectLocation::Box { box_id, record, .. } if record.state != "destroyed" => Some(box_id).filter(|id| !id.is_empty()),
            _ => None,
        }
    }

    /// The path map a chat in `project_path` runs its CLI with ([`Self::box_launch_for`]: the box connection's), or `None` for a host project or a
    /// POSIX box (identity). A box not connected now answers from its record: the OS it reported at its last connect, else its kind.
    pub(super) fn box_paths_of(&self, project_path: &str) -> Option<BoxPathMap> {
        let ProjectLocation::Box { record, connection, .. } = self.located(project_path)?.1 else { return None };
        let windows = match record.os.as_ref().and_then(Option::as_deref) {
            Some(os) => os == "win32",
            None => record.kind.starts_with("windows"),
        };
        let paths = connection.map(|connection| connection.paths()).or_else(|| windows.then(|| box_path_map_for(BoxOs::Win32)));
        paths.filter(|paths| *paths != BoxPathMap::Identity)
    }

    /// `resolve_launch_env`, its failure a [`ChatSessionError`].
    pub(super) async fn resolve_launch(&self, entry: &RegistryEntry, account_id: Option<String>) -> Result<Option<ChatLaunchEnv>> {
        (self.opts.resolve_launch_env)(entry.clone(), SessionExtraEnvContext { account_id }).await.map_err(as_chat_error)
    }

    /// The account's launch fields, EXACTLY as a terminal launch composes them: the registry entry's own env (which already carries
    /// `<appdir>/daemon/env/<id>.env`) under the `resolve_extra_env` contributors, which win a collision: the same order the terminal wrapper
    /// script's `export` has over `tmux -e`. The adapter's home variable is the one authority on the home dir.
    pub(super) fn account_launch_fields(entry: &RegistryEntry, adapter: AgentAdapterId, launch: Option<&ChatLaunchEnv>) -> ChatLaunchFields {
        let mut launch_env = entry.env.clone().unwrap_or_default();
        launch_env.extend(launch.iter().flat_map(|launch| launch.env.clone()));
        if adapter == AgentAdapterId::Antigravity {
            // The ACP process owns its Google login. Keep credentials and home overrides out of launch.json too.
            launch_env.retain(|key, _| !ambient_credential_env_vars(adapter).contains(&key.to_uppercase().as_str()));
        }
        ChatLaunchFields {
            home_path: launch_env.get(account_home_env_var(adapter)).filter(|home| !home.is_empty()).cloned(),
            launch_env,
            unset_env: launch.map(|launch| launch.unset.clone()).filter(|unset| !unset.is_empty()),
            server_pool: launch.and_then(|launch| launch.server_pool.clone()),
        }
    }

    /// The launch with a profile on top (spec 2026-10-18 §7 "One seam"): refused unless the host runs profile threads with their profile (an older
    /// host would launch them Global), then the profile's current prepared version for this agent and account and its agent's contribution over
    /// `base`. Fails with a [`ChatSessionError`]: a profile refusal keeps its own code (`PROFILE_NOT_FOUND`, `PROFILE_NOT_READY`,
    /// `PROFILE_UNSUPPORTED_AGENT`) and message.
    pub(super) async fn profile_launch(
        &self,
        profile_id: String,
        adapter: AgentAdapterId,
        account_id: &str,
        project_path: &str,
        base: ChatLaunchFields,
    ) -> Result<ResolvedProfileLaunch> {
        let Some(profiles) = self.profiles() else {
            return Err(ChatSessionError::with_code("Agent Profiles are not available yet. Try again in a moment.", "COMMAND_REJECTED").into());
        };
        self.require_session_profiles()?;
        let request = ProfileLaunchRequest {
            profile_id,
            agent: adapter.as_str().to_owned(),
            account_id: account_id.to_owned(),
            project_path: project_path.to_owned(),
            base,
        };
        (profiles.resolve)(request).await.map_err(profile_refusal)
    }

    pub(super) fn require_session_profiles(&self) -> Result<()> {
        if self.host_supports_session_profiles() {
            return Ok(());
        }
        let message = "Agent Profiles need the updated agent host, which starts once no turn is running. Try again then.";
        Err(ChatSessionError::with_code(message, "COMMAND_REJECTED").into())
    }

    /// A deleted profile's name, for the fallback notice; `None` when it is not known.
    pub(super) async fn deleted_profile_name(&self, profile_id: &str) -> Option<String> {
        let name = self.profiles()?.profile_name?;
        name(profile_id.to_owned()).await.ok().flatten()
    }

    /// Claude project trust for the home this thread will run under.
    ///
    /// The trusted path is **the daemon's, not the client's**: `project_path` is run through `resolve_trusted_project_dir`, which realpaths it and
    /// refuses anything outside `fsRoot`. `cwd` off the create request is never trusted: accepting it would let a client permanently enable an
    /// arbitrary directory's Claude hooks (arbitrary shell as the daemon user) host-wide, including for every future terminal tab on that path.
    ///
    /// No other adapter is prepared here (see `home_prep.rs`).
    pub(super) async fn prepare_home(&self, adapter: AgentAdapterId, fields: &ChatLaunchFields, project_path: &str) {
        if adapter != AgentAdapterId::Claude {
            return;
        }
        let project_dir = match (self.opts.resolve_trusted_project_dir)(project_path.to_owned()).await {
            Ok(project_dir) => project_dir.filter(|dir| !dir.is_empty()),
            // Never block a launch on home preparation.
            Err(error) => return self.warn(&format!("agent chat home preparation failed {error:?}")),
        };
        let Some(project_dir) = project_dir else {
            return self.warn(&format!("agent chat: not granting Claude project trust for {project_path} (outside the workspaces sandbox)"));
        };
        let file = match fields.launch_env.get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => rt::path::join(&[dir, ".claude.json"]),
            None => (self.opts.system_claude_config_file)(),
        };
        mark_claude_project_trusted(&file, &project_dir, self.opts.logger.as_deref()).await;
    }
}
