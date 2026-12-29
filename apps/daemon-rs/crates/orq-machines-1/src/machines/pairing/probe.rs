//! Port of apps/daemon/src/machines/pairing/probe.ts
//!
//! The pairing run's probe lines (`orq-probe: key=value`, printed by the unattended pairing script, `boxes/bootstrap/bootstrap.rs`
//! `posix_machine_fixes` and the Windows script) as the machine's [`MachineProbeResult`]: passwordless sudo, and a `MachineProblem` with the exact fix
//! for every gap the run could not close. Only known keys and plain values are read; nothing else from the output is kept.
//!
//! Windows: `sudo=yes` is an administrator whose SSH session is elevated without a prompt (the script refuses to pair otherwise; orq-agent itself runs
//! as LocalSystem). `whpx`, `autologon`, `desktop` and `desktop-helper` become `whpx-off` and `no-desktop-session` problems. The fixes never involve
//! reading or printing a password.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{MachineProblem, MachineProblemCode, MachineSudoInfo};
use orq_boxes_service_2::machines::ports::MachineProbeResult;
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::PAIRING_PROBE_PREFIX;
use rt::{re, str16};

/// The probe facts in an output (later lines win).
pub fn parse_probe_lines(output: &str) -> IndexMap<String, String> {
    let mut facts = IndexMap::new();
    for line in output.split('\n') {
        let Some(fact) = str16::trim(line).strip_prefix(PAIRING_PROBE_PREFIX) else { continue };
        if let Some(found) = re!(r"^([a-z][a-z.-]{0,40})=([A-Za-z0-9_.:,-]{1,80})$").exec(str16::trim(fact)) {
            facts.insert(found.str(1).to_owned(), found.str(2).to_owned());
        }
    }
    facts
}

/// Whom the probe's messages name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeContext {
    pub machine_id: String,
    pub machine_name: String,
    /// The login user the run used.
    pub user: String,
}

/// What the facts mean for the owner; `facts` empty means the run never got as far as the probes.
pub fn probe_result(facts: &IndexMap<String, String>, context: &ProbeContext) -> MachineProbeResult {
    let ProbeContext { machine_id, machine_name, user } = context;
    let fact = |name: &str| facts.get(name).map(String::as_str);
    // The user in a command to paste: a shell would drop the backslash of a domain account (`CORP\bob`).
    let shell_user = if re!(r"^[\w.@-]+$").test(user) { user.clone() } else { format!("'{}'", user.replace('\'', r"'\''")) };
    let mut problems: Vec<MachineProblem> = vec![];
    let problem = |code: MachineProblemCode, message: String, fix: String| MachineProblem {
        code,
        machine_id: Some(machine_id.clone()),
        message,
        fix: Some(fix),
    };
    let sudo = MachineSudoInfo {
        passwordless: match fact("sudo") {
            Some("yes") => Some(true),
            Some("no") => Some(false),
            _ => None,
        },
    };
    let no_sudo = sudo.passwordless == Some(false);

    if fact("linger") == Some("off") {
        problems.push(problem(
            MachineProblemCode::LingerOff,
            format!("Linger is off for {user} on {machine_name}, so orq-agent stops when {user} logs out and doesn't start at boot."),
            format!("On {machine_name}: sudo loginctl enable-linger {shell_user}"),
        ));
    }
    match fact("kvm") {
        Some("added" | "pending") => problems.push(problem(
            MachineProblemCode::KvmPermission,
            format!(
                "{user} is now in the kvm group on {machine_name}, but orq-agent gets /dev/kvm only after {machine_name} restarts (until then only while {user} is logged in at its desktop)."
            ),
            format!("Restart {machine_name}."),
        )),
        Some(kvm) if kvm.starts_with("missing") => {
            let named = re!(r"^missing:([a-z_][a-z0-9_-]{0,31})$").exec(kvm);
            let group = named.as_ref().map_or("kvm", |named| named.str(1));
            problems.push(problem(
                MachineProblemCode::KvmPermission,
                format!(
                    "orq-agent on {machine_name} can't open /dev/kvm: {user} isn't in the {group} group, so Android emulators get no acceleration once {user} logs out."
                ),
                if group == "root" {
                    format!("On {machine_name}: give the {user} account read-write access to /dev/kvm (a udev rule), then restart it.")
                } else {
                    format!("On {machine_name}: sudo usermod -aG {group} {shell_user}, then restart {machine_name}.")
                },
            ));
        }
        _ => {}
    }

    let mut unprotected: Vec<&str> = vec![];
    let mut fixes: Vec<String> = vec![];
    if fact("oom.tailscaled") == Some("missing") {
        unprotected.push("tailscaled");
        fixes.push("sudo systemctl edit tailscaled (add [Service] OOMScoreAdjust=-900)".to_owned());
    }
    if fact("oom.sshd") == Some("missing") {
        unprotected.push("sshd");
        fixes.push("sudo systemctl edit ssh (add [Service] OOMScoreAdjust=-900; its login sessions inherit it)".to_owned());
    }
    match fact("oom.orq-agent") {
        Some("missing") => {
            unprotected.push("orq-agent");
            fixes.push(if no_sudo {
                format!("allow passwordless sudo for {user} and pair again (orq-agent's protection is set up by pairing)")
            } else {
                "pair again (orq-agent's protection is set up by pairing)".to_owned()
            });
        }
        Some("unsupported") => {
            unprotected.push("orq-agent");
            fixes.push("upgrade to systemd 250 or later (a user service can't be protected before that), then pair again".to_owned());
        }
        _ => {}
    }
    if !unprotected.is_empty() {
        let verb = if unprotected.len() == 1 { "isn't" } else { "aren't" };
        problems.push(problem(
            MachineProblemCode::OomProtectionMissing,
            format!(
                "{} on {machine_name} {verb} protected from the kernel's OOM killer, so running out of memory can take {machine_name} off the network.",
                unprotected.join(", ")
            ),
            format!("On {machine_name}: {}.", fixes.join("; ")),
        ));
    }

    if fact("devtools") == Some("off") {
        problems.push(problem(
            MachineProblemCode::DevtoolsSecurityOff,
            format!("Developer mode is off on {machine_name}, so simulators and debugging ask for an administrator password."),
            format!("On {machine_name}: sudo DevToolsSecurity -enable"),
        ));
    }
    match fact("xcode") {
        Some("cli") => problems.push(problem(
            MachineProblemCode::XcodePath,
            format!("xcode-select on {machine_name} points at the Command Line Tools, not Xcode, so iOS simulators aren't available."),
            format!("On {machine_name}: sudo xcode-select -s /Applications/Xcode.app"),
        )),
        Some("none") => problems.push(problem(
            MachineProblemCode::XcodePath,
            format!("Xcode isn't installed on {machine_name}, so it can't run iOS simulators."),
            format!("Install Xcode from the App Store on {machine_name}, open it once, then run sudo xcode-select -s /Applications/Xcode.app"),
        )),
        _ => {}
    }

    match fact("whpx") {
        Some("off") => problems.push(problem(
            MachineProblemCode::WhpxOff,
            format!("The Windows Hypervisor Platform is off on {machine_name}, so Android emulators there get no hardware acceleration."),
            format!(
                "On {machine_name}, in an administrator PowerShell: Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform, then restart {machine_name}."
            ),
        )),
        Some("pending") => problems.push(problem(
            MachineProblemCode::WhpxOff,
            format!("The Windows Hypervisor Platform is turned on on {machine_name} but isn't running yet, so Android emulators get no acceleration."),
            format!("Restart {machine_name}."),
        )),
        _ => {}
    }
    let (autologon, desktop) = (fact("autologon"), fact("desktop"));
    let desktop_user = if autologon == Some("on") { "the automatic sign-in user" } else { user };
    if fact("desktop-helper") == Some("failed") {
        problems.push(problem(
            MachineProblemCode::NoDesktopSession,
            format!(
                "Orquester couldn't register its desktop-session helper on {machine_name}, so programs that need the desktop or the GPU (Android emulators) can't run there."
            ),
            format!("Pair {machine_name} again; if it fails again, pair it with the copy-paste command in an administrator PowerShell on {machine_name} to see why."),
        ));
    } else if autologon == Some("off") {
        problems.push(problem(
            MachineProblemCode::NoDesktopSession,
            format!(
                "Automatic sign-in is off on {machine_name}, so after a restart nothing runs in its desktop session (Android emulators need it) until {user} signs in there."
            ),
            format!(
                "Turn on automatic sign-in for {user} on {machine_name}: run Sysinternals Autologon (autologon.exe, which keeps the password encrypted), or, for an account without a password, set AutoAdminLogon=1 and DefaultUserName={user} under HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon. Then restart {machine_name}."
            ),
        ));
    } else if desktop == Some("none") {
        problems.push(problem(
            MachineProblemCode::NoDesktopSession,
            format!("Nobody is signed in at {machine_name}'s screen right now, so programs that need its desktop can't start there."),
            format!("Restart {machine_name} (automatic sign-in then signs {desktop_user} in), or sign in at it."),
        ));
    } else if desktop == Some("other") {
        problems.push(problem(
            MachineProblemCode::NoDesktopSession,
            format!(
                "Someone other than {desktop_user} is signed in at {machine_name}'s screen, so the desktop-session helper (which runs as {desktop_user}) isn't running."
            ),
            format!("Sign the other user out on {machine_name} and sign in as {desktop_user}."),
        ));
    }

    if no_sudo && !problems.is_empty() {
        let first = problem(
            MachineProblemCode::SudoUnavailable,
            format!("sudo on {machine_name} asks {user} for a password, so Orquester couldn't fix these itself (it never prompts)."),
            format!("Run the fixes below on {machine_name}, or allow passwordless sudo for {user} and pair again."),
        );
        problems.insert(0, first);
    }
    MachineProbeResult { sudo, problems }
}

/// The bootstrap's own last error (`orq-bootstrap: error: …`, fixed text written by the script) for a `pair-bootstrap-failed` message; `None` when it
/// printed none. Anything token-like is masked.
pub fn bootstrap_error_line(output: &str) -> Option<String> {
    const PREFIX: &str = "orq-bootstrap: error: ";
    let last = re!(r"\r?\n").split(output).into_iter().rev().find_map(|line| line.strip_prefix(PREFIX))?;
    // Secrets that must never leave in a message, even from our own script's output.
    let masked = re!(r"tskey-[A-Za-z0-9-]+|obt_[A-Za-z0-9._~+/=-]+|Bearer\s+\S+", "g").replace(last, "[hidden]");
    let line = re!(r"[\u0000-\u001f\u007f]", "g").replace(&masked, "");
    Some(str16::slice(&line, 0, 200).into_owned())
}
