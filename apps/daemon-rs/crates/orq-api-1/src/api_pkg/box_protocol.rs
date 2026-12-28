//! Port of packages/api/src/box-protocol.ts
//!
//! The wire protocol between the daemon and `orq-agent`, the program Orquester runs in every box.
//!
//! **Transport.** One WebSocket per box, opened BY THE BOX. Text frames: one JSON [`BoxControlMessage`] each. Binary
//! frames: `[u32 BE channel id][u8 stream][payload…]`. The first frame is the box's [`BoxHello`]; the daemon answers
//! [`BoxWelcome`] or [`BoxReject`] and closes on reject. No other frame may precede `welcome`.
//!
//! **Requests.** Either side may send `req`; the other answers `res` with the same `id`. Ids are per sender, from 1.
//! Unknown methods answer `UNKNOWN_METHOD`. Methods are namespaced ([`BOX_RPC_NAMESPACES`]); typed core methods are
//! [`BoxHostToBoxMethods`] and [`BoxBoxToHostMethods`]; features type theirs where they live.
//!
//! **Channels.** `open` → `opened` | `open-failed`, then data frames, `eof` (half-close of one stream), `exit` (exec
//! only, after all its output) and `close` (either side; frees the id). The daemon opens EVEN ids, the box ODD ids.
//! `close` is not answered; data for a closed id is dropped, ids are never reused within one connection. The side
//! that finishes sends it: the box after `exit` (exec/attach) or after its last stream-1 `eof` (file-read, tar-read,
//! tcp). For `file-write` and `tar-write` the box confirms success with `eof` on stream 1 and then `close`; a `close`
//! that carries `error` (or arrives without that `eof`) means the write failed and nothing was replaced.
//!
//! **Flow control.** Each side may send at most [`BOX_CHANNEL_WINDOW_BYTES`] of unacknowledged data per channel per
//! direction; the receiver returns `credit` as it consumes.
//!
//! **Detached processes.** An `exec` with `detach` keeps running if the connection drops; `orq-agent` keeps its
//! output in a ring buffer and reports it in the next `hello.procs`. The daemon reattaches with an `attach` channel
//! from the byte offset it last saw; what the buffer lost is `droppedBytes`. Offsets count stdout and stderr together.
//!
//! **Capabilities.** The daemon uses a feature only when `hello.capabilities` lists it: an older agent decodes
//! leniently, so it would silently ignore a new field rather than refuse it.
//!
//! **Secrets.** Tokens travel only inside `hello`/`welcome`, `token.*` and `git.credential` results, and `exec` env.
//! Neither side logs a control frame's params, env or results.
use super::boxes::{BoxArch, BoxLibc, BoxOs, BoxTokenAgent};
use indexmap::IndexMap;
use rt::Regex;
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::LazyLock;

/// Bumped on any incompatible change. Both sides refuse a different major.
pub const BOX_PROTOCOL_VERSION: i64 = 1;

/// Per-channel, per-direction unacknowledged-bytes window.
pub const BOX_CHANNEL_WINDOW_BYTES: i64 = 1024 * 1024;

/// Largest payload in one binary frame (the 5-byte header comes on top).
pub const BOX_MAX_FRAME_PAYLOAD: usize = 256 * 1024;

/// How often each side pings; a peer silent for 3 intervals is considered gone.
pub const BOX_HEARTBEAT_MS: i64 = 15_000;

/// Default ring buffer for detached process output.
pub const BOX_DETACH_BUFFER_BYTES: i64 = 4 * 1024 * 1024;

/// A stream within a channel: `0`, `1` or `2` on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
#[repr(u8)]
pub enum BoxStream {
    /// Data toward the box (stdin, upload bytes, tcp bytes from host).
    ToBox = 0,
    /// Data from the box (stdout, download bytes, tcp bytes from box).
    FromBox = 1,
    /// Exec only.
    Stderr = 2,
}
pub const BOX_STREAM_TO_BOX: BoxStream = BoxStream::ToBox;
pub const BOX_STREAM_FROM_BOX: BoxStream = BoxStream::FromBox;
pub const BOX_STREAM_STDERR: BoxStream = BoxStream::Stderr;
impl From<BoxStream> for u8 {
    fn from(stream: BoxStream) -> u8 {
        stream as u8
    }
}
impl TryFrom<u8> for BoxStream {
    type Error = String;
    fn try_from(stream: u8) -> Result<BoxStream, String> {
        match stream {
            0 => Ok(BoxStream::ToBox),
            1 => Ok(BoxStream::FromBox),
            2 => Ok(BoxStream::Stderr),
            _ => Err(format!("Bad stream {stream}")),
        }
    }
}

// Box facts

/// What `orq-agent` reports about its machine in `hello`. TS only casts it, so a missing or odd field reads as its
/// [`Default`] (a Linux x64 machine that reported nothing else) instead of refusing the box.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", remote = "Self")]
pub struct BoxSysInfo {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub os: BoxOs,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub arch: BoxArch,
    /// Linux only; null elsewhere or when undetectable.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub libc: Option<BoxLibc>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub hostname: String,
    /// e.g. "Ubuntu 24.04.1 LTS", "macOS 15.5", "Windows Server 2022".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub os_release: String,
    /// The account `orq-agent` runs as.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub user: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub is_root: bool,
    /// Passwordless sudo (or Administrator on Windows).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub can_elevate: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub home: String,
    /// Default shell: "/bin/bash", "/bin/zsh", "powershell.exe".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub shell: String,
    /// Whether tmux ≥ 3.2 is available for persistent terminals.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tmux: bool,
    /// Whether a working Docker daemon is reachable.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub docker: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cpus: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mem_bytes: i64,
    /// GPU names from nvidia-smi or the OS, empty when none.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub gpus: Vec<String>,
    /// Absolute path of the running `orq-agent` executable.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub agent_path: String,
    /// `orq-agent`'s own state dir (buffers, tool installs).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub data_dir: String,
    /// Running inside a container (no systemd, limited kernel features).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub container: bool,
    /// Linux: `/dev/kvm` can be opened read-write. Absent from `orq-agent` builds that predate it.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub kvm: Option<bool>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(BoxSysInfo);

/// How host paths map to box paths. POSIX boxes use the host's absolute paths unchanged; Windows boxes put them
/// under a drive prefix: host `/var/lib/orquester/x` → `C:\orq\var\lib\orquester\x`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BoxPathMap {
    Identity,
    WindowsPrefix { prefix: String },
}

pub const BOX_WINDOWS_PATH_PREFIX: &str = "C:\\orq";

/// The path map of a box with that OS.
pub fn box_path_map_for(os: BoxOs) -> BoxPathMap {
    if os == BoxOs::Win32 { BoxPathMap::WindowsPrefix { prefix: BOX_WINDOWS_PATH_PREFIX.to_owned() } } else { BoxPathMap::Identity }
}

/// `prefix.replace(/[\\/]+$/, "")`.
fn trim_trailing_separators(prefix: &str) -> &str {
    prefix.trim_end_matches(['\\', '/'])
}

/// Map an absolute POSIX host path to the box's path. Errors on a relative path.
pub fn host_to_box_path(map: &BoxPathMap, host_path: &str) -> rt::Result<String> {
    if !host_path.starts_with('/') {
        return Err(rt::Error::new(format!("Not an absolute host path: {host_path}")));
    }
    let BoxPathMap::WindowsPrefix { prefix } = map else { return Ok(host_path.to_owned()) };
    let mut path = trim_trailing_separators(prefix).to_owned();
    for segment in host_path.split('/').filter(|segment| !segment.is_empty()) {
        path.push('\\');
        path.push_str(segment);
    }
    Ok(path)
}

/// Inverse of [`host_to_box_path`]; `None` when the box path is outside the mapping.
pub fn box_to_host_path(map: &BoxPathMap, box_path: &str) -> Option<String> {
    let BoxPathMap::WindowsPrefix { prefix } = map else { return box_path.starts_with('/').then(|| box_path.to_owned()) };
    let prefix = trim_trailing_separators(prefix);
    let normalized = box_path.replace('/', "\\");
    let (lower, lower_prefix) = (normalized.to_lowercase(), prefix.to_lowercase());
    if lower == lower_prefix {
        return Some("/".to_owned());
    }
    if !lower.starts_with(&format!("{lower_prefix}\\")) {
        return None;
    }
    let rest = rt::str16::slice_from(&normalized, rt::str16::len(prefix) as i64 + 1);
    Some(format!("/{}", rest.split('\\').filter(|segment| !segment.is_empty()).collect::<Vec<_>>().join("/")))
}

/// The executable name for a platform in `box_routes::agent_binary`: `linux-x64`, `linux-arm64-musl`, `win32-x64`, …
pub fn box_agent_platform(os: BoxOs, arch: BoxArch, libc: Option<BoxLibc>) -> String {
    if os == BoxOs::Linux && libc == Some(BoxLibc::Musl) { format!("{os}-{arch}-musl") } else { format!("{os}-{arch}") }
}

pub const BOX_AGENT_PLATFORMS: &[&str] = &["linux-x64", "linux-arm64", "linux-x64-musl", "linux-arm64-musl", "darwin-arm64", "darwin-x64", "win32-x64"];

// Handshake

/// How a box proves who it is. A field of the wrong shape reads as `""`, as the hub reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum BoxAuth {
    /// The single-use token minted at creation (first connect only).
    Bootstrap {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        token: String,
    },
    /// The per-box credential issued in the first `welcome`.
    Credential {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        box_id: String,
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        credential: String,
    },
    /// A GitHub Actions OIDC JWT (macOS runners); the daemon checks repository, run id and audience against the
    /// dispatch it made.
    GithubOidc {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        box_id: String,
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        jwt: String,
    },
    /// Anything else a peer sent (null when absent): authentication refuses it.
    #[serde(untagged)]
    Other(Value),
}
impl BoxAuth {
    /// `auth?.kind`.
    pub fn kind(&self) -> Option<&str> {
        match self {
            BoxAuth::Bootstrap { .. } => Some("bootstrap"),
            BoxAuth::Credential { .. } => Some("credential"),
            BoxAuth::GithubOidc { .. } => Some("github-oidc"),
            BoxAuth::Other(value) => value.get("kind").and_then(Value::as_str),
        }
    }
}
impl Default for BoxAuth {
    /// An absent `auth`.
    fn default() -> Self {
        BoxAuth::Other(Value::Null)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", remote = "Self")]
pub struct BoxDetachedProcInfo {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub proc_id: String,
    /// OS pid, when running.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub pid: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub running: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub exit_code: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub signal: Option<String>,
    /// Total output bytes emitted so far (stdout+stderr).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub output_bytes: i64,
    /// Offset of the first byte still in the ring buffer.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub buffer_start: i64,
    /// Set when a previous `orq-agent` started the process and this one could not follow it after a restart: why,
    /// and whether it was stopped. Such a process is not running, refuses an attach (`LOST`), and is released like
    /// any ended one.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub lost: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(BoxDetachedProcInfo);

/// Optional `orq-agent` features. Receivers ignore values they do not know.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BoxAgentCapability {
    /// The built-in SSH server: it serves `ssh` channels, takes `ssh.keys`, and `hello.sshHostKey` is its host key.
    SshServer,
    /// Windows: the desktop-session helper is installed (`exec` with `session: "desktop"`).
    DesktopSession,
    /// `net.wake` sends a Wake-on-LAN magic packet onto one of the box's own LANs.
    WakeSender,
    /// One this build does not know.
    #[serde(untagged)]
    Other(String),
}
pub const BOX_AGENT_CAPABILITIES: &[BoxAgentCapability] = &[BoxAgentCapability::SshServer, BoxAgentCapability::DesktopSession, BoxAgentCapability::WakeSender];
impl BoxAgentCapability {
    /// The wire string.
    pub fn as_str(&self) -> &str {
        match self {
            BoxAgentCapability::SshServer => "ssh-server",
            BoxAgentCapability::DesktopSession => "desktop-session",
            BoxAgentCapability::WakeSender => "wake-sender",
            BoxAgentCapability::Other(text) => text,
        }
    }
}

/// One network interface for Wake-on-LAN: those with a hardware address that are up or wired.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxNic {
    /// OS interface name (`enp5s0`, `en0`, `Ethernet`).
    pub name: String,
    /// `aa:bb:cc:dd:ee:ff`, lowercase.
    pub mac: String,
    /// Its first IPv4 address; null when it has none.
    pub ipv4: Option<String>,
    /// The IPv4 subnet's prefix length (24); null with no IPv4.
    pub prefix_length: Option<i64>,
    /// The IPv4 broadcast address; null with no IPv4.
    pub broadcast: Option<String>,
    /// Ethernet rather than Wi-Fi (only wired NICs wake reliably).
    pub wired: bool,
    /// Wake-on-magic-packet is enabled; null when unknown.
    pub wol_enabled: Option<bool>,
}

/// `sys.nics` event payload: the whole NIC list, sent when it changes after `hello`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxNicsEvent {
    pub nics: Vec<BoxNic>,
}

/// Box → host event name of [`BoxNicsEvent`].
pub const BOX_NICS_EVENT: &str = "sys.nics";

/// A MAC address as [`BoxNic::mac`] spells it: six lowercase hex pairs joined by `:`.
pub static BOX_NIC_MAC_PATTERN: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^[0-9a-f]{2}(?::[0-9a-f]{2}){5}$"));

const BOX_NIC_IPV4_PATTERN: &str = r"^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$";

/// A NIC list from `hello.nics` or a [`BOX_NICS_EVENT`], read leniently: malformed entries are dropped; an address
/// with a malformed companion field reads as no address. `None` when `value` is not a list (not reported).
pub fn parse_box_nics(value: &Value) -> Option<Vec<BoxNic>> {
    let entries = value.as_array()?;
    let is_ipv4 = |text: &&str| rt::re!(BOX_NIC_IPV4_PATTERN).test(text);
    let mut nics = Vec::new();
    for raw in entries {
        let Some(raw) = raw.as_object() else { continue };
        let text = |key: &str| raw.get(key).and_then(Value::as_str);
        let mac = text("mac").unwrap_or_default().to_lowercase();
        if !BOX_NIC_MAC_PATTERN.test(&mac) {
            continue;
        }
        let ipv4 = text("ipv4").filter(is_ipv4);
        let prefix = raw.get("prefixLength").and_then(rt::json::int).filter(|prefix| (0..=32).contains(prefix));
        let (ipv4, prefix_length) = ipv4.zip(prefix).unzip();
        let broadcast = text("broadcast").filter(|broadcast| ipv4.is_some() && is_ipv4(broadcast));
        nics.push(BoxNic {
            name: rt::str16::slice(text("name").unwrap_or_default(), 0, 64).into_owned(),
            mac,
            ipv4: ipv4.map(str::to_owned),
            prefix_length,
            broadcast: broadcast.map(str::to_owned),
            wired: raw.get("wired") == Some(&Value::Bool(true)),
            wol_enabled: raw.get("wolEnabled").and_then(Value::as_bool),
        });
    }
    Some(nics)
}

/// `net.wake` params (`wake-sender` capability): send the standard magic packet as an IPv4 UDP broadcast.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxNetWakeParams {
    /// The machine to wake, `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    /// Must be the broadcast address of one of the box's own IPv4 interfaces (the box refuses any other).
    pub broadcast: String,
    /// 9 or 7, absent: both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// The box's first frame. Its `t: "hello"` is [`BoxControlMessage`]'s tag: send it as `BoxControlMessage::Hello(..)`.
/// Everything is read leniently (only a `sys` that is no object refuses it), so a peer of another protocol still gets its reject.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxHello {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub protocol: i64,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub agent_version: String,
    #[serde(default)]
    pub auth: BoxAuth,
    pub sys: BoxSysInfo,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub procs: Vec<BoxDetachedProcInfo>,
    /// Optional features this build supports; entries that are no string are dropped. Absent: none.
    #[serde(default, deserialize_with = "capabilities", skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<BoxAgentCapability>>,
    /// With `ssh-server`: the built-in server's persistent host public key (`ssh-ed25519 AAAA…`); the daemon pins it
    /// for the box's `orq-<name>` alias.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub ssh_host_key: Option<String>,
    /// NICs for Wake-on-LAN at connect (`BoxNic[]`), as sent: read them with [`parse_box_nics`]. Absent: not reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nics: Option<Value>,
}
fn capabilities<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<BoxAgentCapability>>, D::Error> {
    Ok(match Value::deserialize(d)? {
        list @ Value::Array(_) => Some(rt::serde_ext::lenient_vec(list).unwrap_or_default()),
        _ => None,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxAgentConfig {
    pub paths: BoxPathMap,
    pub heartbeat_ms: i64,
    /// Ports `orq-agent` should listen on in the box (127.0.0.1) and pipe to host targets (re-established on every
    /// connect).
    pub forwards: Vec<BoxForwardSpec>,
    /// The GitHub CLI login the host brokers for this box (decided again on every connect). `orq-agent` writes a `gh`
    /// config that holds no token and sends `gh`'s API requests to a local socket; each connection to it is a
    /// `gh-api` channel. Absent: `orq-agent` removes that config and leaves `gh` in the box alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gh: Option<BoxGhConfig>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxGhConfig {
    /// The host `gh` is logged in to ("github.com").
    pub host: String,
    /// The account's login there, as `gh auth status` shows it.
    pub user: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxForwardSpec {
    /// Box-local port to listen on (127.0.0.1 only).
    pub box_port: u16,
    /// Opaque daemon-side target id passed back in `host-tcp` channel opens.
    pub target: String,
}

/// Send it as `BoxControlMessage::Welcome(..)`, which writes `t: "welcome"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxWelcome {
    pub box_id: String,
    /// Issued once, on a `bootstrap` hello: `orq-agent` stores it (mode 0600) and uses it for every later connect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    pub config: BoxAgentConfig,
}

string_enum! {
    BoxRejectCode {
        AuthFailed = "AUTH_FAILED",
        ProtocolMismatch = "PROTOCOL_MISMATCH",
        AgentOutdated = "AGENT_OUTDATED",
        BoxDestroyed = "BOX_DESTROYED",
        BoxesDisabled = "BOXES_DISABLED",
        Duplicate = "DUPLICATE",
    }
}

/// Send it as `BoxControlMessage::Reject(..)`, which writes `t: "reject"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxReject {
    pub code: BoxRejectCode,
    pub message: String,
    /// `AGENT_OUTDATED`: where to download the matching build (box-authenticated).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upgrade_url: Option<String>,
}

// Requests

/// A field of the wrong shape reads as `""`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxRpcError {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub code: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub message: String,
}

/// `t: "req"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxRequestMessage {
    pub id: i64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// `t: "res"`; `ok` on the wire tells the two apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "ResponseWire", into = "ResponseWire")]
pub enum BoxResponseMessage {
    /// `ok: true`. An absent `result` reads as null.
    Ok { id: i64, result: Value },
    /// `ok: false`. `error` is `None` only when the peer sent none.
    Err { id: i64, error: Option<BoxRpcError> },
}
impl BoxResponseMessage {
    /// The request it answers.
    pub fn id(&self) -> i64 {
        match self {
            BoxResponseMessage::Ok { id, .. } | BoxResponseMessage::Err { id, .. } => *id,
        }
    }
}
#[derive(Serialize, Deserialize)]
struct ResponseWire {
    id: i64,
    #[serde(default)]
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<BoxRpcError>,
}
impl From<ResponseWire> for BoxResponseMessage {
    fn from(wire: ResponseWire) -> Self {
        if wire.ok { BoxResponseMessage::Ok { id: wire.id, result: wire.result.unwrap_or_default() } } else { BoxResponseMessage::Err { id: wire.id, error: wire.error } }
    }
}
impl From<BoxResponseMessage> for ResponseWire {
    fn from(message: BoxResponseMessage) -> Self {
        match message {
            BoxResponseMessage::Ok { id, result } => ResponseWire { id, ok: true, result: Some(result), error: None },
            BoxResponseMessage::Err { id, error } => ResponseWire { id, ok: false, result: None, error },
        }
    }
}

/// `t: "event"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxEventMessage {
    pub name: String,
    #[serde(default)]
    pub data: Value,
}

/// Reserved method namespaces; a feature adds methods only under its own.
pub const BOX_RPC_NAMESPACES: &[&str] = &[
    "fs",      // file system (host → box)
    "sys",     // machine info, ports, stats (host → box)
    "proc",    // detached processes (host → box)
    "forward", // port forwards (host → box)
    "agent",   // orq-agent self-management (host → box)
    "token",   // agent access tokens (box → host)
    "git",     // git credentials (box → host)
    "sync",    // config and transcript sync (both)
    "tooling", // plugin tooling installs (host → box)
    "mcp",     // MCP bridge bookkeeping (both)
    "ssh",     // the built-in SSH server's authorized keys (host → box)
    "net",     // sending onto the box's LAN: Wake-on-LAN (host → box)
];

string_enum! {
    /// `BoxFsStat.kind`, `BoxFsDirEntry.kind`.
    #[derive(Default)]
    BoxFsKind { File = "file", Dir = "dir", Symlink = "symlink", #[default] Other = "other" }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoxFsStat {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: BoxFsKind,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub size: i64,
    /// Fractional milliseconds.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mtime_ms: f64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mode: i64,
    /// Device + inode as a string, for rename conflict checks; null on Windows when unavailable.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub identity: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoxFsDirEntry {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: BoxFsKind,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub size: i64,
    /// Fractional milliseconds.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mtime_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoxListeningPort {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub port: u16,
    /// "127.0.0.1", "0.0.0.0", "::" …
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub address: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub pid: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoxStats {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cpu_percent: f64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mem_used_bytes: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mem_total_bytes: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub disk_used_bytes: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub disk_total_bytes: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub uptime_seconds: f64,
}

/// A key the built-in SSH server accepts: held in memory only, never written to disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSshAuthorizedKey {
    /// `authorized_keys` form: `ssh-ed25519 AAAA…` (no options, no comment).
    pub public_key: String,
    /// The `agentSshKeyComment` tag.
    pub comment: String,
    /// Epoch ms after which the server refuses it; null: until replaced.
    pub expires_at: Option<i64>,
}

// The method tables. TS indexes an interface by method name (`BoxMethodParams<BoxHostToBoxMethods, "fs.stat">`); here
// a method is a marker type of `box_methods`: `BoxMethodParams<BoxHostToBoxMethods, box_methods::FsStat>`.

/// The table of core host → box methods.
pub struct BoxHostToBoxMethods;
/// The table of core box → host methods.
pub struct BoxBoxToHostMethods;

/// A method of table `M`, with the types TS gives its name. Generic over it: `fn request<K: BoxMethodName<BoxHostToBoxMethods>>`.
pub trait BoxMethodName<M>: 'static {
    /// The wire name.
    const NAME: &'static str;
    type Params: Serialize + DeserializeOwned + Clone + 'static;
    type Result: Serialize + DeserializeOwned + 'static;
    /// The answer of a `res`; a method that answers nothing accepts any value, as TS does.
    fn read_result(value: Value) -> rt::Result<Self::Result>;
}
/// The params of method `K` of table `M`.
pub type BoxMethodParams<M, K> = <K as BoxMethodName<M>>::Params;
/// The result of method `K` of table `M`.
pub type BoxMethodResult<M, K> = <K as BoxMethodName<M>>::Result;

macro_rules! box_methods {
    ($($table:ident { $($(#[$meta:meta])* $marker:ident = $name:literal: $params:ty => $result:tt $(<$inner:ty>)?;)+ })+) => {
        /// The methods of [`BoxHostToBoxMethods`] and [`BoxBoxToHostMethods`].
        pub mod box_methods {
            use super::*;
            $($(
                $(#[$meta])*
                #[derive(Clone, Copy, Debug)]
                pub struct $marker;
                impl BoxMethodName<$table> for $marker {
                    const NAME: &'static str = $name;
                    type Params = $params;
                    type Result = $result $(<$inner>)?;
                    box_methods!(@read $result);
                }
            )+)+
        }
    };
    (@read ()) => {
        fn read_result(_: Value) -> rt::Result<()> {
            Ok(())
        }
    };
    (@read $result:ident) => {
        fn read_result(value: Value) -> rt::Result<Self::Result> {
            rt::json::from_value(value)
        }
    };
}
box_methods! {
    BoxHostToBoxMethods {
        FsStat = "fs.stat": BoxFsStatParams => Option<BoxFsStat>;
        FsReaddir = "fs.readdir": BoxPathParams => Vec<BoxFsDirEntry>;
        FsRealpath = "fs.realpath": BoxPathParams => String;
        FsMkdir = "fs.mkdir": BoxFsMkdirParams => ();
        FsRename = "fs.rename": BoxFsRenameParams => ();
        FsRm = "fs.rm": BoxFsRmParams => ();
        FsChmod = "fs.chmod": BoxFsChmodParams => ();
        FsSymlink = "fs.symlink": BoxFsSymlinkParams => ();
        /// Watch a tree; changes arrive as `fs.change` events tagged with `watchId`.
        FsWatch = "fs.watch": BoxFsWatchParams => ();
        FsUnwatch = "fs.unwatch": BoxFsUnwatchParams => ();
        SysInfo = "sys.info": BoxNoParams => BoxSysInfo;
        SysPorts = "sys.ports": BoxNoParams => Vec<BoxListeningPort>;
        SysStats = "sys.stats": BoxNoParams => BoxStats;
        ProcList = "proc.list": BoxNoParams => Vec<BoxDetachedProcInfo>;
        ProcSignal = "proc.signal": BoxProcSignalParams => ();
        /// Forget a finished detached process and its buffer.
        ProcRelease = "proc.release": BoxProcReleaseParams => ();
        /// Listen on box 127.0.0.1:`boxPort` and pipe each connection to host `target` (a `host-tcp` channel).
        ForwardListen = "forward.listen": BoxForwardSpec => ();
        ForwardUnlisten = "forward.unlisten": BoxForwardUnlistenParams => ();
        /// Create directories (with parents) owned by the box's working user.
        AgentEnsurePaths = "agent.ensurePaths": BoxAgentEnsurePathsParams => ();
        /// Replace the executable with the build at `url` (sha256-checked) and restart; the connection drops and returns.
        AgentUpdate = "agent.update": BoxAgentUpdateParams => ();
        /// Exit for good (the box is being destroyed, or the macOS job should end successfully).
        AgentShutdown = "agent.shutdown": BoxAgentShutdownParams => ();
        /// With `ssh-server`: replace the built-in SSH server's whole set of authorized keys (an empty list revokes
        /// every key at once). Sent after every `welcome` and on every change.
        SshKeys = "ssh.keys": BoxSshKeysParams => ();
        /// With `wake-sender`: send a Wake-on-LAN magic packet onto one of the box's LANs.
        NetWake = "net.wake": BoxNetWakeParams => ();
    }
    BoxBoxToHostMethods {
        /// An agent CLI in the box needs its access token. Never returns a refresh token.
        TokenGet = "token.get": BoxTokenGetParams => BoxTokenGetResult;
        /// `git credential <operation>` protocol. Only `get` returns credentials; `store`/`erase` are accepted and ignored.
        GitCredential = "git.credential": BoxGitCredentialParams => BoxGitCredentialResult;
    }
}

/// Params `Record<string, never>`: `{}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxNoParams {}
/// `fs.readdir`, `fs.realpath` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxPathParams {
    pub path: String,
}
/// `fs.stat` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsStatParams {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_symlinks: Option<bool>,
}
/// `fs.mkdir` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsMkdirParams {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recursive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<i64>,
}
/// `fs.rename` params: replaces a file at `to`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsRenameParams {
    pub from: String,
    pub to: String,
    /// Fail with `EEXIST` on anything at `to` (files only); an older agent ignores it, so the caller also checks `to` first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_replace: Option<bool>,
}
/// `fs.rm` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsRmParams {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recursive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}
/// `fs.chmod` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsChmodParams {
    pub path: String,
    pub mode: i64,
}
/// `fs.symlink` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsSymlinkParams {
    pub target: String,
    pub path: String,
}
/// `fs.watch` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsWatchParams {
    pub watch_id: String,
    pub path: String,
    pub recursive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore: Option<Vec<String>>,
}
/// `fs.unwatch` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFsUnwatchParams {
    pub watch_id: String,
}
/// `proc.signal` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProcSignalParams {
    pub proc_id: String,
    pub signal: String,
}
/// `proc.release` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProcReleaseParams {
    pub proc_id: String,
}
/// `forward.unlisten` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxForwardUnlistenParams {
    pub box_port: u16,
}
/// `agent.ensurePaths` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxAgentEnsurePathsParams {
    pub paths: Vec<String>,
}
/// `agent.update` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxAgentUpdateParams {
    pub url: String,
    pub sha256: String,
}
/// `agent.shutdown` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxAgentShutdownParams {
    pub reason: String,
    /// A bring-your-own machine being removed: first remove the stored credential and the installed service.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uninstall: Option<bool>,
}
/// `ssh.keys` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSshKeysParams {
    pub keys: Vec<BoxSshAuthorizedKey>,
}
/// `token.get` params. A box is untrusted: the broker validates the raw params itself, so register its handler with
/// the hub's raw form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTokenGetParams {
    /// The CLI.
    pub agent: BoxTokenAgent,
    /// The managed account the session was launched with.
    pub account_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_valid_seconds: Option<i64>,
    /// The token the CLI was just refused with (renewed when still current).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected_access_token: Option<String>,
}
/// `token.get` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTokenGetResult {
    pub access_token: String,
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<IndexMap<String, String>>,
}
string_enum! {
    /// `git.credential`'s `operation`.
    BoxGitCredentialOperation { Get = "get", Store = "store", Erase = "erase" }
}
/// `git.credential` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxGitCredentialParams {
    pub operation: BoxGitCredentialOperation,
    /// The helper's stdin (key=value lines).
    pub input: String,
}
/// `git.credential` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxGitCredentialResult {
    /// The helper's stdout.
    pub output: String,
}

string_enum! {
    /// `BoxFsChange.type`.
    #[derive(Default)]
    BoxFsChangeType { Create = "create", #[default] Update = "update", Delete = "delete" }
}
/// One entry of [`BoxFsChangeEvent`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoxFsChange {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#type: BoxFsChangeType,
}
/// `fs.change` event payload.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoxFsChangeEvent {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub watch_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub changes: Vec<BoxFsChange>,
}

// Channels

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxPtySpec {
    pub cols: i64,
    pub rows: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub term: Option<String>,
}

/// `BoxExecSpec.detach`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxDetachSpec {
    /// Chosen by the daemon.
    pub proc_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_bytes: Option<i64>,
}

string_enum! {
    /// `BoxExecSpec.session`.
    BoxExecSession { Desktop = "desktop" }
}
string_enum! {
    /// `tar-write`'s `compression`.
    BoxTarCompression { Gzip = "gzip" }
}

/// The `exec` channel's fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxExecSpec {
    pub command: String,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Merged over `orq-agent`'s own environment (with `envUnset` removed first).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_unset: Option<Vec<String>>,
    /// With it, stdout carries the terminal and stderr is unused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pty: Option<BoxPtySpec>,
    /// Keep running across disconnects (see the module doc).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detach: Option<BoxDetachSpec>,
    /// Run inside a shell (`sh -c` / `powershell -Command`): `command` is the whole command line, `args` must be empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<bool>,
    /// `desktop` (Windows, `desktop-session` capability): run in the interactive desktop session through the helper,
    /// as the signed-in desktop user. No helper connected: `orq-agent` starts its logon task and waits up to 20 s,
    /// then the open fails with `NO_DESKTOP_SESSION`. A `detach`ed one survives daemon disconnects but not an
    /// `orq-agent` restart. Absent: the service session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<BoxExecSession>,
}

/// What an `open` asks for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum BoxChannelSpec {
    /// Host → box: run a process.
    Exec(BoxExecSpec),
    /// Host → box: reattach to a detached process, replaying output from `fromOffset`. Input works as for `exec`.
    Attach { proc_id: String, from_offset: i64 },
    /// Host → box: TCP connection to `host:port` as seen from the box (default: loopback, 127.0.0.1 then ::1).
    Tcp {
        #[serde(skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        port: u16,
    },
    /// Host → box: a stream connection to the Unix socket at `path` (absolute) in the box.
    Unix { path: String },
    /// Box → host: a connection accepted on a `forward.listen` port, for daemon target `target`.
    HostTcp { target: String, box_port: u16 },
    /// Host → box: stream a file's bytes (stream 1).
    FileRead {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        offset: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        length: Option<i64>,
    },
    /// Host → box: write a file from stream 0; atomic (temp + rename) unless `append`.
    FileWrite {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mkdirs: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        append: Option<bool>,
    },
    /// Host → box: a directory (or file) as a tar stream (stream 1).
    TarRead {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        exclude: Option<Vec<String>>,
    },
    /// Host → box: extract a tar stream (stream 0) into directory `path`. With `gzip`, `orq-agent` inflates it first
    /// (one older than the field fails on the gzip bytes, so a sender falls back to plain).
    TarWrite {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        compression: Option<BoxTarCompression>,
    },
    /// Box → host: an SSH agent connection (OpenSSH agent protocol bytes); the daemon answers with host keys.
    SshAgent,
    /// Box → host: one connection of `gh` in the box (plain HTTP/1.1); the daemon forwards it to GitHub with the
    /// account's token, which stays on the host.
    GhApi,
    /// Box → host: a stdio MCP server bridged to the host (`orq-agent mcp-bridge <serverId>`).
    McpBridge { server_id: String },
    /// Host → box (`ssh-server` capability): one SSH connection's raw bytes to `orq-agent`'s built-in SSH server.
    /// The box closes after its last stream-1 `eof`, like `tcp`.
    Ssh,
    /// A kind this build does not know, or a malformed spec: kept as sent, refused by whoever has no handler for it.
    #[serde(untagged)]
    Other(Value),
}
impl BoxChannelSpec {
    /// `spec.kind`; `None` for one this build does not know.
    pub fn kind(&self) -> Option<BoxChannelKind> {
        self.kind_str().and_then(BoxChannelKind::parse)
    }
    /// `spec?.kind` as sent.
    pub fn kind_str(&self) -> Option<&str> {
        Some(match self {
            BoxChannelSpec::Exec(_) => "exec",
            BoxChannelSpec::Attach { .. } => "attach",
            BoxChannelSpec::Tcp { .. } => "tcp",
            BoxChannelSpec::Unix { .. } => "unix",
            BoxChannelSpec::HostTcp { .. } => "host-tcp",
            BoxChannelSpec::FileRead { .. } => "file-read",
            BoxChannelSpec::FileWrite { .. } => "file-write",
            BoxChannelSpec::TarRead { .. } => "tar-read",
            BoxChannelSpec::TarWrite { .. } => "tar-write",
            BoxChannelSpec::SshAgent => "ssh-agent",
            BoxChannelSpec::GhApi => "gh-api",
            BoxChannelSpec::McpBridge { .. } => "mcp-bridge",
            BoxChannelSpec::Ssh => "ssh",
            BoxChannelSpec::Other(value) => return value.get("kind").and_then(Value::as_str),
        })
    }
}

string_enum! {
    /// `BoxChannelSpec["kind"]`.
    BoxChannelKind {
        Exec = "exec",
        Attach = "attach",
        Tcp = "tcp",
        Unix = "unix",
        HostTcp = "host-tcp",
        FileRead = "file-read",
        FileWrite = "file-write",
        TarRead = "tar-read",
        TarWrite = "tar-write",
        SshAgent = "ssh-agent",
        GhApi = "gh-api",
        McpBridge = "mcp-bridge",
        Ssh = "ssh",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoxChannelOpenedInfo {
    /// exec/attach: OS pid.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    /// attach: bytes lost before `fromOffset` because the buffer had moved on.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub dropped_bytes: Option<i64>,
    /// file-read: total file size.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
}

/// One text frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "kebab-case")]
pub enum BoxControlMessage {
    Hello(BoxHello),
    Welcome(BoxWelcome),
    Reject(BoxReject),
    Ping {
        id: i64,
    },
    Pong {
        id: i64,
    },
    Req(BoxRequestMessage),
    Res(BoxResponseMessage),
    Event(BoxEventMessage),
    Open {
        ch: i64,
        #[serde(default)]
        spec: BoxChannelSpec,
    },
    Opened {
        ch: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        info: Option<BoxChannelOpenedInfo>,
    },
    OpenFailed {
        ch: i64,
        #[serde(default)]
        error: BoxRpcError,
    },
    Eof {
        ch: i64,
        stream: BoxStream,
    },
    Exit {
        ch: i64,
        code: Option<i64>,
        signal: Option<String>,
    },
    Resize {
        ch: i64,
        cols: i64,
        rows: i64,
    },
    Signal {
        ch: i64,
        signal: String,
    },
    Credit {
        ch: i64,
        bytes: i64,
    },
    /// `error`: why the sender gave up on the channel (a failed write, a broken transfer).
    Close {
        ch: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<BoxRpcError>,
    },
    /// An object with a string `t` this build does not know, or whose fields are malformed: receivers ignore it.
    #[serde(untagged)]
    Other(Map<String, Value>),
}
impl BoxControlMessage {
    /// The message `frame` is: `Other` when it does not read as its kind.
    pub fn from_frame(frame: Map<String, Value>) -> Self {
        rt::json::from_value(Value::Object(frame.clone())).unwrap_or(BoxControlMessage::Other(frame))
    }
    /// `t`.
    pub fn kind(&self) -> &str {
        use BoxControlMessage::*;
        match self {
            Hello(_) => "hello",
            Welcome(_) => "welcome",
            Reject(_) => "reject",
            Ping { .. } => "ping",
            Pong { .. } => "pong",
            Req(_) => "req",
            Res(_) => "res",
            Event(_) => "event",
            Open { .. } => "open",
            Opened { .. } => "opened",
            OpenFailed { .. } => "open-failed",
            Eof { .. } => "eof",
            Exit { .. } => "exit",
            Resize { .. } => "resize",
            Signal { .. } => "signal",
            Credit { .. } => "credit",
            Close { .. } => "close",
            Other(frame) => frame.get("t").and_then(Value::as_str).unwrap_or_default(),
        }
    }
    /// `message.ch`, of the channel frames.
    pub fn ch(&self) -> Option<i64> {
        use BoxControlMessage::*;
        match self {
            Open { ch, .. } | Opened { ch, .. } | OpenFailed { ch, .. } | Eof { ch, .. } | Exit { ch, .. } | Resize { ch, .. } | Signal { ch, .. } | Credit { ch, .. } | Close { ch, .. } => Some(*ch),
            Other(map) => map.get("ch").and_then(Value::as_i64),
            Hello(_) | Welcome(_) | Reject(_) | Ping { .. } | Pong { .. } | Req(_) | Res(_) | Event(_) => None,
        }
    }
    /// `{ ...message, ch }` for a channel frame; any other message as it is.
    pub fn with_ch(mut self, id: i64) -> Self {
        use BoxControlMessage::*;
        match &mut self {
            Open { ch, .. } | Opened { ch, .. } | OpenFailed { ch, .. } | Eof { ch, .. } | Exit { ch, .. } | Resize { ch, .. } | Signal { ch, .. } | Credit { ch, .. } | Close { ch, .. } => *ch = id,
            Other(map) => {
                map.insert("ch".into(), id.into());
            }
            Hello(_) | Welcome(_) | Reject(_) | Ping { .. } | Pong { .. } | Req(_) | Res(_) | Event(_) => {}
        }
        self
    }
}
impl Default for BoxChannelSpec {
    /// An absent `spec`.
    fn default() -> Self {
        BoxChannelSpec::Other(Value::Null)
    }
}

// Binary frames

pub const BOX_DATA_FRAME_HEADER_BYTES: usize = 5;

/// A decoded binary frame; `payload` borrows from it (`Bytes::slice_ref` makes it owned without a copy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxDataFrame<'a> {
    pub channel: i64,
    pub stream: BoxStream,
    pub payload: &'a [u8],
}

/// Encode a binary frame. `RangeError` on a channel id that is no u32, or a payload over [`BOX_MAX_FRAME_PAYLOAD`].
pub fn encode_data_frame(channel: i64, stream: BoxStream, payload: &[u8]) -> rt::Result<Vec<u8>> {
    let Ok(id) = u32::try_from(channel) else { return Err(rt::Error::range_error(format!("Bad channel id {channel}"))) };
    if payload.len() > BOX_MAX_FRAME_PAYLOAD {
        return Err(rt::Error::range_error(format!("Frame payload of {} bytes exceeds {BOX_MAX_FRAME_PAYLOAD}", payload.len())));
    }
    let mut frame = Vec::with_capacity(BOX_DATA_FRAME_HEADER_BYTES + payload.len());
    frame.extend_from_slice(&id.to_be_bytes());
    frame.push(stream.into());
    frame.extend_from_slice(payload);
    Ok(frame)
}

/// Decode a binary frame. `RangeError` when it is shorter than its header or names a bad stream.
pub fn decode_data_frame(frame: &[u8]) -> rt::Result<BoxDataFrame<'_>> {
    let Some((&[a, b, c, d, stream], payload)) = frame.split_first_chunk::<BOX_DATA_FRAME_HEADER_BYTES>() else {
        return Err(rt::Error::range_error("Data frame shorter than its header"));
    };
    let stream = BoxStream::try_from(stream).map_err(rt::Error::range_error)?;
    Ok(BoxDataFrame { channel: u32::from_be_bytes([a, b, c, d]).into(), stream, payload })
}

/// Parse a text frame; `None` when it is not a well-formed control message (the peer then closes with 1002): only not
/// JSON, no object, or no string `t`. An unknown or malformed one is [`BoxControlMessage::Other`].
pub fn parse_control_message(text: &str) -> Option<BoxControlMessage> {
    let Ok(Value::Object(object)) = rt::json::parse(text) else { return None };
    if !object.get("t").is_some_and(Value::is_string) {
        return None;
    }
    let message = BoxControlMessage::from_frame(object.clone());
    let kept = message.ch().is_none() || rt::json::stringify(&message) == rt::json::stringify(&object);
    Some(if kept { message } else { BoxControlMessage::Other(object) })
}

#[cfg(test)]
#[path = "box_protocol_test.rs"]
mod box_protocol_test;
