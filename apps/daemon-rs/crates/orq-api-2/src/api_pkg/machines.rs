//! Port of packages/api/src/machines.ts
//!
//! Machines: every tailnet machine and paired bring-your-own machine in one list, with the owner's per-machine policy.
//!
//! - A machine is a tailnet peer read from the daemon host's Tailscale LocalAPI, a paired BYO box (`boxes`,
//!   `provider: "byo"`), or both once matched (by tailnet IP or node key). Its id is [`tailnet_machine_id`] when it has a
//!   peer, else [`box_machine_id`].
//! - The owner sets its [`MachineVisibility`] and [`MachineCapabilities`]; the daemon enforces them in every tool, route
//!   and placement decision. A Hidden machine never appears in an agent-facing result.
//! - [`MachineProblem`] is the cross-cutting "error that names the fix", shared with devices, pairing, agent SSH and the
//!   daemon's own Tailscale setup (`tailnet`).
//!
//! Persisted policy (`machines.json`) and the migration rule live in the config package's `machines`. Nothing here carries
//! a secret: SSH private keys and `orq-agent` credentials stay on the daemon.
use orq_api_1::api_pkg::boxes::{BoxOs, ByoMachineKind};
use rt::string_enum;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub use orq_config_3::config_pkg::machines::{
    is_machine_visibility, migrated_byo_machine_policy, resolve_machine_policy, MachineCapabilities, MachineCapability, MachinePolicy,
    MachineVisibility, MACHINE_CAPABILITIES, MACHINE_VISIBILITIES, NEW_TAILNET_PEER_POLICY,
};

// Ids

/// Prefix of a tailnet peer's machine id: `ts:<StableID>` (Tailscale's stable node id).
pub const TAILNET_MACHINE_ID_PREFIX: &str = "ts:";
/// Prefix of a paired machine with no tailnet peer: `box:<boxId>`.
pub const BOX_MACHINE_ID_PREFIX: &str = "box:";

/// Whether `part` holds only the characters a StableID or box id may hold in a machine id.
fn is_machine_id_part(part: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9._-]{1,128}$").test(part)
}

/// What a machine id names.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MachineIdParts {
    Tailnet { stable_id: String },
    Box { box_id: String },
}

/// A tailnet peer's id; an error for anything that is no StableID. A paired machine matched to a peer takes this id; its
/// `machines.json` record moves from the `box:` key to it on first match (the record's `byoBoxId` keeps the link).
pub fn tailnet_machine_id(stable_id: &str) -> rt::Result<String> {
    if !is_machine_id_part(stable_id) {
        return Err(rt::Error::new(format!("Not a Tailscale StableID: {}", rt::json::stringify(stable_id))));
    }
    Ok(format!("{TAILNET_MACHINE_ID_PREFIX}{stable_id}"))
}

/// A paired machine's id while no tailnet peer matches it; an error for anything that is no box id. Same form as its
/// device-host id.
pub fn box_machine_id(box_id: &str) -> rt::Result<String> {
    if !is_machine_id_part(box_id) {
        return Err(rt::Error::new(format!("Not a box id: {}", rt::json::stringify(box_id))));
    }
    Ok(format!("{BOX_MACHINE_ID_PREFIX}{box_id}"))
}

/// Parse a machine id; `None` for anything else (callers answer `MACHINE_NOT_FOUND`).
pub fn parse_machine_id(id: &str) -> Option<MachineIdParts> {
    if let Some(stable_id) = id.strip_prefix(TAILNET_MACHINE_ID_PREFIX) {
        return is_machine_id_part(stable_id).then(|| MachineIdParts::Tailnet { stable_id: stable_id.to_string() });
    }
    if let Some(box_id) = id.strip_prefix(BOX_MACHINE_ID_PREFIX) {
        return is_machine_id_part(box_id).then(|| MachineIdParts::Box { box_id: box_id.to_string() });
    }
    None
}

// Facts and states

string_enum! {
    /// A machine's operating system, from Tailscale's `OS` or `orq-agent`'s `sys.os`.
    #[derive(Default)]
    pub enum MachineOs {
        Linux = "linux",
        Macos = "macos",
        Windows = "windows",
        #[default]
        Other = "other",
    }
}

/// The type of [`MACHINE_OS_LABELS`]: `MACHINE_OS_LABELS[os]`.
pub struct MachineOsLabels(());
/// `Record<MachineOs, string>`: `MACHINE_OS_LABELS.get(MachineOs::Macos)`, or `&MACHINE_OS_LABELS[MachineOs::Macos]`.
pub static MACHINE_OS_LABELS: MachineOsLabels = MachineOsLabels(());
impl MachineOsLabels {
    /// An OS's label.
    pub const fn get(&self, os: MachineOs) -> &'static str {
        match os {
            MachineOs::Linux => "Linux",
            MachineOs::Macos => "macOS",
            MachineOs::Windows => "Windows",
            MachineOs::Other => "Other",
        }
    }
}
impl std::ops::Index<MachineOs> for MachineOsLabels {
    type Output = str;
    fn index(&self, os: MachineOs) -> &str {
        self.get(os)
    }
}

/// [`MachineOs`] of a Tailscale status `OS` string (`linux`, `macOS`, `windows`, `iOS`, …).
pub fn machine_os_of_tailscale(os: Option<&str>) -> MachineOs {
    match rt::str16::trim(os.unwrap_or("")).to_lowercase().as_str() {
        "linux" => MachineOs::Linux,
        "macos" | "darwin" => MachineOs::Macos,
        "windows" => MachineOs::Windows,
        _ => MachineOs::Other,
    }
}

/// [`MachineOs`] of an `orq-agent`-reported [`BoxOs`].
pub const fn machine_os_of_box(os: BoxOs) -> MachineOs {
    match os {
        BoxOs::Darwin => MachineOs::Macos,
        BoxOs::Win32 => MachineOs::Windows,
        BoxOs::Linux => MachineOs::Linux,
    }
}

/// The BYO kind a machine of this OS pairs as; `None` when it cannot be paired.
pub const fn byo_kind_of_machine_os(os: MachineOs) -> Option<ByoMachineKind> {
    match os {
        MachineOs::Linux => Some(ByoMachineKind::Linux),
        MachineOs::Macos => Some(ByoMachineKind::Macos),
        MachineOs::Windows => Some(ByoMachineKind::Windows),
        MachineOs::Other => None,
    }
}

string_enum! {
    /// One state per machine.
    #[derive(Default)]
    pub enum MachineState {
        /// A tailnet peer with no `orq-agent` pairing.
        #[default]
        NotPaired = "not-paired",
        /// A pairing (by command or over SSH) is under way.
        Pairing = "pairing",
        /// Paired and `orq-agent` is connected.
        Ready = "ready",
        /// Paired, the peer is online but `orq-agent` is not connected.
        Offline = "offline",
        /// Paired, and its tailnet peer is offline (asleep or off; Wake may be offered).
        Asleep = "asleep",
    }
}
pub const MACHINE_STATES: &[MachineState] = MachineState::ALL;

/// Whether and how a machine can be woken.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineWakeInfo {
    /// A magic packet can be sent: WoL details are known and a sender is on its subnet.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub can_wake: bool,
    /// The machine id that would send it (the daemon's own machine is listed with `self: true`).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// What the probes know about elevation on a paired machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineSudoInfo {
    /// Passwordless sudo (Administrator on Windows): a chat with SSH there is effectively root. Absent: unknown.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub passwordless: Option<bool>,
}

fn hidden() -> MachineVisibility {
    MachineVisibility::Hidden
}
/// An unreadable visibility is `Hidden`: never more open than the owner chose.
fn visibility_or_hidden<'de, D: Deserializer<'de>>(d: D) -> Result<MachineVisibility, D::Error> {
    Ok(rt::serde_ext::lenient::<D, Option<MachineVisibility>>(d)?.unwrap_or_else(hidden))
}
/// A capability that is missing or no boolean is off; the others are kept.
fn capabilities_or_off<'de, D: Deserializer<'de>>(d: D) -> Result<MachineCapabilities, D::Error> {
    let value = Value::deserialize(d)?;
    let mut out = MachineCapabilities::default();
    for capability in MACHINE_CAPABILITIES {
        out.set(*capability, value.get(capability.as_str()) == Some(&Value::Bool(true)));
    }
    Ok(out)
}

/// One machine as the Machines list, `list_machines` and the approval flow see it. The daemon's answers are only cast when
/// a tool reads them back, so no missing or odd field refuses the machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineSummary {
    /// [`tailnet_machine_id`] or [`box_machine_id`].
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// The owner's name for a paired machine, else the tailnet hostname.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// The tailnet hostname (`jasper`); null for a paired machine with no peer.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub hostname: Option<String>,
    /// MagicDNS name without the trailing dot (`jasper.tail1234.ts.net`); null when none.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub dns_name: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub os: MachineOs,
    /// Tailscale IPs (IPv4 first), empty for a machine with no peer.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub tailnet_ips: Vec<String>,
    /// The tailnet peer is online (no peer: `orq-agent` is connected).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub online: bool,
    /// ISO time last seen on the tailnet or by `orq-agent`; null when never.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub last_seen_at: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub state: MachineState,
    #[serde(default = "hidden", deserialize_with = "visibility_or_hidden")]
    pub visibility: MachineVisibility,
    #[serde(default, deserialize_with = "capabilities_or_off")]
    pub capabilities: MachineCapabilities,
    /// The paired BYO box record; null when not paired.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub box_id: Option<String>,
    /// TS `self`. The daemon's own machine (Tailscale `Self`): listed, never pairable or removable.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", rename = "self", skip_serializing_if = "Option::is_none")]
    pub self_: Option<bool>,
    /// The `orq-<name>` alias the caller may `ssh` to right now; absent when none.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub ssh_alias: Option<String>,
    /// The owner's saved "Pair over SSH" settings (owner only; absent when none are saved).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub ssh_overrides: Option<MachineSshOverrides>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub wake: MachineWakeInfo,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub sudo: MachineSudoInfo,
    /// Probe, pairing and reachability problems, each with its fix; empty when none.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub problems: Vec<MachineProblem>,
}

// Problems: errors that name the fix

string_enum! {
    /// Stable classification of every failure. The [`MachineProblem`] carrying it names the machine and the exact fix.
    pub enum MachineProblemCode {
        /// Neither the LocalAPI socket nor `tailscale status --json` works on the daemon host.
        TailscaleUnavailable = "tailscale-unavailable",
        /// The daemon's user may not change `tailscale serve` (fix: `tailscale set --operator=<user>`).
        TailscaleNotOperator = "tailscale-not-operator",
        /// HTTPS certificates are off for the tailnet (fix: enable them in the tailnet admin console).
        TailscaleHttpsDisabled = "tailscale-https-disabled",
        /// Pairing over SSH met an unknown host key: confirm its fingerprint.
        SshHostKeyUnknown = "ssh-host-key-unknown",
        /// The host key differs from the pinned or known one: pairing is blocked.
        SshHostKeyChanged = "ssh-host-key-changed",
        /// SSH authentication was refused (wrong user or key).
        SshAuthRefused = "ssh-auth-refused",
        /// The SSH port could not be reached (timeout, refused, no route).
        SshUnreachable = "ssh-unreachable",
        /// The host name or `~/.ssh/config` alias did not resolve.
        SshResolveFailed = "ssh-resolve-failed",
        /// A step needed `sudo -n` and it is not available (Orquester never prompts).
        SudoUnavailable = "sudo-unavailable",
        /// `/dev/kvm` is not usable by the account (fix: add the user to the `kvm` group).
        KvmPermission = "kvm-permission",
        /// systemd linger is off, so user services die on logout (fix: `loginctl enable-linger <user>`).
        LingerOff = "linger-off",
        /// `xcode-select` does not point at Xcode (fix: `sudo xcode-select -s /Applications/Xcode.app`).
        XcodePath = "xcode-path",
        /// macOS developer mode / DevToolsSecurity is off (fix: `DevToolsSecurity -enable`).
        DevtoolsSecurityOff = "devtools-security-off",
        /// The machine's tailnet peer is offline: asleep or off (a Mac with its lid closed).
        MachineAsleep = "machine-asleep",
        /// Windows: no interactive desktop session is logged in for the desktop-session helper.
        NoDesktopSession = "no-desktop-session",
        /// Windows: Windows Hypervisor Platform is off or unusable (`emulator -accel-check`).
        WhpxOff = "whpx-off",
        /// Linux: `tailscaled`, `sshd` or `orq-agent` lacks its `OOMScoreAdjust` drop-in.
        OomProtectionMissing = "oom-protection-missing",
        /// The `tailscale serve` port Orquester wants is owned by another live app (never taken over).
        ServePortTaken = "serve-port-taken",
        /// No connected machine (nor the daemon host) can send a magic packet to it, or WoL is off on its NICs.
        WakeUnavailable = "wake-unavailable",
        /// The pairing bootstrap ran over SSH but failed; the message carries its last meaningful line (never secrets).
        PairBootstrapFailed = "pair-bootstrap-failed",
        /// The restart command on a paired machine failed; the message carries its last line.
        RestartFailed = "restart-failed",
        /// A `tailscale serve` change on the daemon host failed for another reason; the message carries Tailscale's line.
        TailscaleServeFailed = "tailscale-serve-failed",
        /// A machine was removed, but the reset of its settings is not in `machines.json`; the message says why.
        SettingsNotSaved = "settings-not-saved",
    }
}
pub const MACHINE_PROBLEM_CODES: &[MachineProblemCode] = MachineProblemCode::ALL;

/// Whether an unknown value is a [`MachineProblemCode`] ([`MachineProblemCode::from_name`] gives it).
pub fn is_machine_problem_code(value: &Value) -> bool {
    value.as_str().and_then(MachineProblemCode::from_name).is_some()
}

/// A classified failure: which machine, what is wrong, and the exact fix. Never raw stderr or a secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineProblem {
    pub code: MachineProblemCode,
    /// The machine that needs the fix; absent for the daemon host itself.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    /// One line naming the machine: "jasper can't open /dev/kvm".
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub message: String,
    /// The fix, a command or a place to click: "sudo usermod -aG kvm jasper, then log out and in".
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

// Requests and responses

/// `GET machine_routes::LIST`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachinesResponse {
    pub machines: Vec<MachineSummary>,
    /// Daemon-wide problems (Tailscale unavailable on the daemon host); empty when none.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub problems: Vec<MachineProblem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineResponse {
    pub machine: MachineSummary,
}

/// Per-machine SSH overrides for "Pair over SSH" (persisted; `null`, `Some(None)`, clears a field).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineSshOverrides {
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub user: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub port: Option<Option<i64>>,
    /// Absolute path of a private key on the daemon's machine.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<Option<String>>,
    /// An existing `~/.ssh/config` host alias to connect through.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub ssh_alias: Option<Option<String>>,
}

/// TS `Partial<MachineCapabilities>`: only the named capabilities change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialMachineCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devices: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commands: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chats: Option<bool>,
}
impl PartialMachineCapabilities {
    /// `capabilities[capability]`.
    pub const fn get(&self, capability: MachineCapability) -> Option<bool> {
        match capability {
            MachineCapability::Devices => self.devices,
            MachineCapability::Commands => self.commands,
            MachineCapability::Chats => self.chats,
        }
    }
    /// `capabilities[capability] = on`.
    pub fn set(&mut self, capability: MachineCapability, on: bool) {
        match capability {
            MachineCapability::Devices => self.devices = Some(on),
            MachineCapability::Commands => self.commands = Some(on),
            MachineCapability::Chats => self.chats = Some(on),
        }
    }
}

/// `PATCH machine_routes::machine(id)`: the fields to change. Owner only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMachineRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<MachineVisibility>,
    /// Only the named capabilities change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<PartialMachineCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh: Option<MachineSshOverrides>,
}

/// `POST machine_routes::pair_ssh(id)` (owner only). The first call omits `accept_host_key_fingerprint`. An unknown host
/// key reached straight over the tailnet is trusted (Tailscale authenticated the peer); one reached any other way answers
/// `confirm-host-key`, and the owner's second call passes the shown fingerprint. The overrides given here replace the saved
/// ones: a field left out clears its saved value (blank means this server's SSH setup).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairMachineOverSshRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_alias: Option<String>,
    /// The SHA256 fingerprint the owner confirmed (`SHA256:…`); must equal the key the daemon then sees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accept_host_key_fingerprint: Option<String>,
    /// The machine's name in Orquester; default its tailnet hostname.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The host key "Pair over SSH" asks the owner to confirm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineSshHostKey {
    /// `ssh-ed25519`, `ecdsa-sha2-nistp256`, …
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub key_type: String,
    /// `SHA256:…`, as `ssh-keygen -lf` prints it.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub fingerprint: String,
    /// The host or alias it was read from.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub host: String,
}

/// `POST machine_routes::pair_ssh(id)`. Request errors (unknown machine, not owner, already paired) are HTTP errors with
/// [`MachineErrorCode`].
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum PairMachineOverSshResponse {
    /// Nothing ran; confirm [`MachineSshHostKey::fingerprint`] and call again.
    ConfirmHostKey { host_key: MachineSshHostKey },
    /// The bootstrap ran; the machine is `pairing` and becomes `ready` when `orq-agent` connects (follow
    /// [`MACHINES_CHANGED_EVENT`]); gaps it could not fix are in `machine.problems`.
    Pairing { machine: MachineSummary },
    /// A classified failure (`ssh-*`, `sudo-unavailable`, `pair-bootstrap-failed`).
    Failed { problem: MachineProblem },
}

/// `DELETE machine_routes::machine(id)` (owner only): a paired machine's `orq-agent` uninstalls, its credential is revoked
/// and every key or alias Orquester added for it is removed; an unpaired peer's policy resets to
/// [`NEW_TAILNET_PEER_POLICY`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveMachineResponse {
    /// False when the machine was not connected: `orq-agent uninstall-service` must be run on it by hand.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub uninstalled: bool,
    /// Cleanup that could not be done (e.g. an `authorized_keys` line on an offline machine).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub problems: Vec<MachineProblem>,
}

/// `wake_machine`'s input (the route takes the id in its path).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeMachineRequest {
    pub machine_id: String,
}

/// `POST machine_routes::wake(id)`: the magic packet was handed to a sender. The machine's state then follows its tailnet
/// peer and `orq-agent` reconnecting; `sent` is not "it woke up".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeMachineResponse {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub sent: bool,
    /// The sending machine's id; null when nothing was sent.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub via: Option<String>,
    /// Why nothing was sent (`wake-unavailable`, …).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub problem: Option<MachineProblem>,
}

/// `POST machine_routes::restart(id)` (owner only): `orq-agent` ran the OS's restart command (Administrator on Windows,
/// root or `sudo -n` elsewhere). The machine then drops off and comes back Ready on its own; `restarting` is not "it is
/// back". Not paired, not connected or no passwordless elevation answers `restarting: false` with the problem and its fix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartMachineResponse {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub restarting: bool,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub problem: Option<MachineProblem>,
}

// Routes, events, errors

/// TS `machineRoutes`, on both transports: a constant for the fixed path, a function per path with an id (which it
/// percent-encodes). An agent principal (`list_machines`, `wake_machine` through `DaemonApi`) gets only machines visible to
/// its chat (never Hidden, capability-filtered) and may only wake; a person gets every machine. Pairing, policy changes,
/// restart and removal are owner-only (403 `MACHINE_OWNER_ONLY`). A machine hidden from the caller answers 404
/// `MACHINE_NOT_FOUND`, exactly like an unknown id.
pub mod machine_routes {
    use rt::uri::encode_uri_component;

    /// `GET` → `MachinesResponse`.
    pub const LIST: &str = "/api/machines";
    /// `GET` → `MachineResponse`; `PATCH` `UpdateMachineRequest` → `MachineResponse`; `DELETE` → `RemoveMachineResponse`.
    pub fn machine(id: &str) -> String {
        format!("/api/machines/{}", encode_uri_component(id))
    }
    /// `POST` `PairMachineOverSshRequest` → `PairMachineOverSshResponse`.
    pub fn pair_ssh(id: &str) -> String {
        format!("{}/pair-ssh", machine(id))
    }
    /// `POST` (no body) → `WakeMachineResponse`.
    pub fn wake(id: &str) -> String {
        format!("{}/wake", machine(id))
    }
    /// `POST` (no body), owner only → `RestartMachineResponse`.
    pub fn restart(id: &str) -> String {
        format!("{}/restart", machine(id))
    }
}

/// The `/events` channel machine changes go out on.
pub const MACHINES_CHANNEL: &str = "machines";
/// Payload: [`MachinesResponse`] (the owner's full list).
pub const MACHINES_CHANGED_EVENT: &str = "machines.changed";

string_enum! {
    pub enum MachineErrorCode {
        MachineNotFound = "MACHINE_NOT_FOUND",
        MachineInvalidRequest = "MACHINE_INVALID_REQUEST",
        /// 403: pairing, policy changes and removal are for the owner, never an agent.
        MachineOwnerOnly = "MACHINE_OWNER_ONLY",
        /// 403: an agent asked the route to wake an Ask-first machine. Only Free-use machines wake from the route; an
        /// Ask-first one wakes through `wake_machine`, after the owner approves its card.
        MachineApprovalRequired = "MACHINE_APPROVAL_REQUIRED",
        /// 409: a pairing is already running.
        MachinePairingInProgress = "MACHINE_PAIRING_IN_PROGRESS",
        /// 409: the machine is paired already.
        MachineAlreadyPaired = "MACHINE_ALREADY_PAIRED",
        /// 409: the machine is used by a project or a chat (release it first).
        MachineInUse = "MACHINE_IN_USE",
        /// 409: the daemon's own machine, or an OS that cannot be paired.
        MachineUnsupported = "MACHINE_UNSUPPORTED",
    }
}

#[cfg(test)]
#[path = "machines_test.rs"]
mod machines_test;
