//! Port of apps/daemon/src/machines/pairing/classify.test.ts
use super::*;
use MachineProblemCode::{SshAuthRefused, SshHostKeyChanged, SshHostKeyUnknown, SshResolveFailed, SshUnreachable};

fn context() -> SshFailureContext {
    SshFailureContext {
        machine_id: "ts:nJasper".into(),
        machine_name: "jasper".into(),
        destination: "100.92.198.117".into(),
        user: Some("jasper".into()),
        port: None,
        identity_file: Some("/home/orquester/.ssh/id_ed25519".into()),
    }
}
fn failure(stderr: &str) -> SshRunResult {
    SshRunResult { code: Some(255), stderr: stderr.into(), ..Default::default() }
}

/// OpenSSH 9.x stderr (LC_ALL=C, LogLevel=ERROR) for each failure pairing meets. Last: which of the failures with one
/// code it is, by what its problem says.
const CASES: &[(&str, &str, MachineProblemCode, &str)] = &[
    (
        "changed host key",
        "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
The fingerprint for the ED25519 key sent by the remote host is
SHA256:jDUWHfSCT09ftdjDyqdZjIJqXXbSih8YbxSd+b/N60A.
Offending ED25519 key in /home/orquester/.ssh/known_hosts:12
Host key for 100.92.198.117 has changed and you have requested strict checking.
Host key verification failed.
",
        SshHostKeyChanged,
        "",
    ),
    (
        "unknown host key",
        "No ED25519 host key is known for 100.92.198.117 and you have requested strict checking.\r\nHost key verification failed.\r\n",
        SshHostKeyUnknown,
        "",
    ),
    ("key refused", "jasper@100.92.198.117: Permission denied (publickey).\r\n", SshAuthRefused, ""),
    ("key refused, password offered", "jasper@100.92.198.117: Permission denied (publickey,password).\r\n", SshAuthRefused, ""),
    (
        "unreadable key",
        "Load key \"/home/orquester/.ssh/id_ed25519\": bad permissions\r\njasper@100.92.198.117: Permission denied (publickey).\r\n",
        SshAuthRefused,
        "",
    ),
    ("unknown name", "ssh: Could not resolve hostname jasper.tail1234.ts.net: Name or service not known\r\n", SshResolveFailed, ""),
    ("DNS down", "ssh: Could not resolve hostname jasper: Temporary failure in name resolution\r\n", SshResolveFailed, ""),
    ("macOS resolver", "ssh: Could not resolve hostname jasper: nodename nor servname provided, or not known\r\n", SshResolveFailed, ""),
    ("no sshd", "ssh: connect to host 100.92.198.117 port 22: Connection refused\r\n", SshUnreachable, "Remote Login"),
    ("asleep", "ssh: connect to host 100.124.210.7 port 22: Connection timed out\r\n", SshUnreachable, "Wake jasper"),
    ("no route", "ssh: connect to host 100.92.198.117 port 22: No route to host\r\n", SshUnreachable, "Wake jasper"),
    (
        "dropped before banner",
        "kex_exchange_identification: read: Connection reset by peer\r\nConnection reset by 100.92.198.117 port 22\r\n",
        SshUnreachable,
        "MaxStartups",
    ),
    (
        "ProxyJump down",
        "channel 0: open failed: connect failed: Connection refused\r\nstdio forwarding failed\r\nConnection closed by UNKNOWN port 65535\r\n",
        SshUnreachable,
        "jump host or ProxyCommand",
    ),
];

/// ssh's own failures map to the problem code that names their fix, never echoing stderr
#[test]
fn sshs_own_failures_map_to_their_problem() {
    for (label, stderr, code, says) in CASES {
        let problem = classify_ssh_failure(&failure(stderr), &context()).unwrap();
        assert_eq!(problem.code, *code, "{label}");
        assert_eq!(problem.machine_id.as_deref(), Some("ts:nJasper"), "{label}");
        assert!(problem.message.contains("jasper"), "{label}: the message names the machine");
        let fix = problem.fix.unwrap();
        assert!(!fix.is_empty(), "{label}: a fix is given");
        assert!(format!("{} {fix}", problem.message).contains(says), "{label}: {} {fix}", problem.message);
        assert!(!format!("{} {fix}", problem.message).contains("SHA256:jDUW"), "{label}: nothing from stderr is repeated");
    }
    let auth = classify_ssh_failure(&failure(CASES[2].1), &context()).unwrap();
    assert!(auth.message.contains("must log in without a password"));
    assert!(re!(r"\/home\/orquester\/\.ssh\/id_ed25519\.pub.*jasper's ~\/\.ssh\/authorized_keys").test(&auth.fix.unwrap()));
}

/// a timeout is an unreachable machine; a remote command's own exit status is not an ssh failure
#[test]
fn a_timeout_is_unreachable_and_a_remote_exit_is_not_classified() {
    let code_of = |result: SshRunResult| classify_ssh_failure(&result, &context()).map(|problem| problem.code);
    assert_eq!(code_of(SshRunResult { timed_out: true, ..Default::default() }), Some(SshUnreachable));
    // The script's stderr may hold anything (here a key-like value): with exit 1 it is not classified at all.
    assert_eq!(code_of(SshRunResult { code: Some(1), stderr: "Permission denied (publickey) tskey-auth-x".into(), ..Default::default() }), None);
    assert_eq!(code_of(SshRunResult { spawn_error: Some("ENOENT".into()), ..Default::default() }), Some(SshUnreachable));
}

/// the commands to paste quote a user name ending in $, which a shell would expand with the @ after it
#[test]
fn commands_to_paste_quote_a_user_name_ending_in_a_dollar() {
    let context = SshFailureContext { user: Some("svc$".into()), ..context() };
    let auth = classify_ssh_failure(&failure("svc$@100.92.198.117: Permission denied (publickey).\r\n"), &context).unwrap();
    assert!(auth.message.contains("and svc$@100.92.198.117 refused"), "{}", auth.message);
    let fix = auth.fix.unwrap();
    assert!(fix.contains("id_ed25519.pub 'svc$@100.92.198.117'`"), "{fix}");
    for stderr in ["stdio forwarding failed\r\n", "something else\r\n"] {
        let fix = classify_ssh_failure(&failure(stderr), &context).unwrap().fix.unwrap();
        assert!(fix.contains("`ssh 'svc$@100.92.198.117' true`"), "{fix}");
    }
}
