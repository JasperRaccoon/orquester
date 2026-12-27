//! Port of apps/daemon/src/devices/hosts/box/problems.ts: environment problems of the owner's own device hosts that are not their
//! probe's Linux findings (`android_remote.rs` `android_probe_problems`): a machine that is asleep or offline, and a Mac's Xcode path
//! and developer mode (tailnet machines spec §4.4.8, §4.10). Each names the machine and the exact fix; never raw command output.
use orq_api_5::api_pkg::{MachineProblem, MachineProblemCode};

rt::string_enum! {
    /// The system of an unreachable machine.
    pub enum UnreachableOs {
        Linux = "linux",
        Macos = "macos",
    }
}

fn problem(code: MachineProblemCode, message: String, fix: impl Into<String>) -> MachineProblem {
    MachineProblem { code, machine_id: None, message, fix: Some(fix.into()) }
}

/// The machine paired as ready but its orq-agent is not connected: asleep, off, or orq-agent stopped.
pub fn unreachable_problem(machine: &str, os: UnreachableOs) -> MachineProblem {
    match os {
        UnreachableOs::Macos => problem(
            MachineProblemCode::MachineAsleep,
            format!("{machine} is asleep or offline, so its simulators can't be used."),
            "Wake the Mac (open its lid). With the lid closed it sleeps unless it has power and an external display (clamshell mode); after a restart FileVault needs it unlocked once at the Mac.",
        ),
        UnreachableOs::Linux => problem(
            MachineProblemCode::MachineAsleep,
            format!("{machine} is asleep or offline, so its emulators can't be used."),
            format!("Wake {machine} (or turn it on), and check that orq-agent runs there; its devices come back when it reconnects."),
        ),
    }
}

/// What the Mac probe reads for the problems below (`remote.rs` `RemoteProbe`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacEnvironment {
    /// `xcode-select -p`; `None` when unknown.
    pub xcode_path: Option<String>,
    /// `DevToolsSecurity -status` says enabled; `None` when unknown.
    pub dev_tools: Option<bool>,
}

/// The Xcode command-line path must be a full Xcode (simctl lives there), and developer mode on (simulators and agent-device's runner
/// need it without prompts).
pub fn mac_problems(env: &MacEnvironment, machine: &str) -> Vec<MachineProblem> {
    let mut problems = Vec::new();
    if let Some(path) = env.xcode_path.as_ref().filter(|path| !rt::re!(r"\.app\/Contents\/Developer\/?$").test(path)) {
        problems.push(problem(
            MachineProblemCode::XcodePath,
            format!("{machine}'s command-line developer tools point at {path}, not at Xcode, so iOS simulators can't run."),
            "sudo xcode-select -s /Applications/Xcode.app/Contents/Developer",
        ));
    }
    if env.dev_tools == Some(false) {
        problems.push(problem(
            MachineProblemCode::DevtoolsSecurityOff,
            format!("Developer mode is off on {machine}: simulators and their test runner ask for a password there."),
            "sudo DevToolsSecurity -enable",
        ));
    }
    problems
}
