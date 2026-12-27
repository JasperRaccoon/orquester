//! Port of apps/daemon/src/boxes/service/git-setup.ts
//!
//! The box's git configuration for a project box (spec §7 "Git"): git in a box is SSH only. Every HTTPS URL of the workspace account's
//! host is rewritten to its SSH form (`box_git_config` in `remote/git_auth.rs`), SSH authenticates through the restricted ssh-agent
//! `orq-agent` forwards to the host (`SSH_AUTH_SOCK` in every process it starts) and trusts only the host keys the daemon wrote, and the
//! workspace's git identity is the box user's global identity. No git hosting token and no private key ever reaches the box; credential
//! helpers are reset to none.
use orq_api_5::api_pkg::BoxOs;
use indexmap::IndexSet;
use orq_boxes_remote_2::boxes::remote::git_auth::BoxGitConfigEntry;
use orq_root_4::boxes::service::box_exec::sh_quote;

/// A git `user.name` and `user.email`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxGitIdentity {
    pub name: String,
    pub email: String,
}

/// What [`box_git_config_commands`] configures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxGitConfigInput {
    pub os: BoxOs,
    /// Box path of the known_hosts file the daemon wrote.
    pub known_hosts_path: String,
    /// Whether that file holds the git host's keys: SSH then refuses any other key (else accept-new).
    pub strict_host_keys: bool,
    /// `git config --global --add` entries (`BoxGitConfig::entries`: the `url.<ssh>.insteadOf` rewrites).
    pub entries: Vec<BoxGitConfigEntry>,
    pub identity: Option<BoxGitIdentity>,
}

/// Box path of the daemon-written known_hosts (inside the box user's `~/.ssh`).
pub fn box_known_hosts_path(os: BoxOs, home: &str) -> String {
    if os == BoxOs::Win32 {
        format!("{}\\.ssh\\orquester_known_hosts", home.trim_end_matches(['\\', '/']))
    } else {
        format!("{}/.ssh/orquester_known_hosts", home.trim_end_matches('/'))
    }
}

/// A path as git's (sh-parsed) config values expect it: forward slashes on Windows, quoted.
fn config_path(os: BoxOs, path: &str) -> String {
    if os == BoxOs::Win32 { format!("\"{}\"", path.replace('\\', "/")) } else { sh_quote(path) }
}

/// One `git` invocation of the setup; `may_be_missing`: exit 5 (nothing to unset) is fine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxGitConfigCommand {
    pub args: Vec<String>,
    pub may_be_missing: bool,
}

/// The `git` argument lists that configure the box, in order. The empty helper entry resets helpers from system config (Git for Windows'
/// credential manager, a distro's): git never asks anything for a password. Each rewrite key is cleared before it is added, so a setup
/// that runs again (a resume) leaves one copy.
pub fn box_git_config_commands(input: &BoxGitConfigInput) -> Vec<BoxGitConfigCommand> {
    fn global(args: &[&str], may_be_missing: bool) -> BoxGitConfigCommand {
        BoxGitConfigCommand { args: ["config", "--global"].iter().chain(args).map(|&arg| arg.to_owned()).collect(), may_be_missing }
    }
    let ssh_command = format!(
        "ssh -o UserKnownHostsFile={} -o StrictHostKeyChecking={}",
        config_path(input.os, &input.known_hosts_path),
        if input.strict_host_keys { "yes" } else { "accept-new" }
    );
    let mut commands = vec![
        global(&["--unset-all", "credential.helper"], true),
        global(&["--add", "credential.helper", ""], false),
        global(&["core.sshCommand", &ssh_command], false),
    ];
    for key in input.entries.iter().map(|entry| entry.key.as_str()).collect::<IndexSet<_>>() {
        commands.push(global(&["--unset-all", key], true));
    }
    for entry in &input.entries {
        commands.push(global(&["--add", &entry.key, &entry.value], false));
    }
    if let Some(identity) = &input.identity {
        commands.push(global(&["user.name", &identity.name], false));
        commands.push(global(&["user.email", &identity.email], false));
    }
    commands
}

#[cfg(test)]
#[path = "git_setup_test.rs"]
mod git_setup_test;
