//! The git-setup test of apps/daemon/src/boxes/service/toolchain.test.ts; the rest of that file is in `toolchain_test.rs`.
use super::*;

/// the box's git is SSH only: no credential helper, the daemon's known_hosts, the URL rewrites and the workspace identity
#[test]
fn the_boxs_git_is_ssh_only() {
    let commands = box_git_config_commands(&BoxGitConfigInput {
        os: BoxOs::Linux,
        known_hosts_path: "/root/.ssh/orquester_known_hosts".into(),
        strict_host_keys: true,
        entries: vec![BoxGitConfigEntry { key: "url.git@github.com:.insteadOf".into(), value: "https://github.com/".into() }],
        identity: Some(BoxGitIdentity { name: "Octo Cat".into(), email: "octo@example.com".into() }),
    });
    let command = |args: &[&str], may_be_missing| BoxGitConfigCommand { args: args.iter().map(|&arg| arg.to_owned()).collect(), may_be_missing };
    let expected = [
        command(&["config", "--global", "--unset-all", "credential.helper"], true),
        command(&["config", "--global", "--add", "credential.helper", ""], false),
        command(
            &["config", "--global", "core.sshCommand", "ssh -o UserKnownHostsFile='/root/.ssh/orquester_known_hosts' -o StrictHostKeyChecking=yes"],
            false,
        ),
        command(&["config", "--global", "--unset-all", "url.git@github.com:.insteadOf"], true),
        command(&["config", "--global", "--add", "url.git@github.com:.insteadOf", "https://github.com/"], false),
        command(&["config", "--global", "user.name", "Octo Cat"], false),
        command(&["config", "--global", "user.email", "octo@example.com"], false),
    ];
    assert_eq!(commands, expected);
    assert!(!format!("{commands:?}").contains("git-credential"), "no orq-agent credential helper");
    let windows = box_git_config_commands(&BoxGitConfigInput {
        os: BoxOs::Win32,
        known_hosts_path: r"C:\Users\a\.ssh\k".into(),
        strict_host_keys: false,
        entries: Vec::new(),
        identity: None,
    });
    assert_eq!(windows[2].args[3], r#"ssh -o UserKnownHostsFile="C:/Users/a/.ssh/k" -o StrictHostKeyChecking=accept-new"#);
    assert_eq!(windows.len(), 3, "no rewrites and no identity without a git account");
}
