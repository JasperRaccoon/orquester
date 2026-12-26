//! Port of apps/daemon/src/agent-host/boxes/launch-info.ts
//!
//! The box a thread's CLI runs in (spec 2026-10-19 §8.5): the field-wise validation of [`HostThreadBox`] as it arrives on a create,
//! fork or identity request and as `launch.json` keeps it, plus the path mapping every box launch goes through.
//!
//! Pure: the orchestrator's launch-config store and the daemon's tests use it without anything that talks to a box.
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_api_5::api_pkg::{BOX_WINDOWS_PATH_PREFIX, BoxArch, BoxLibc, BoxOs, BoxPathMap, BoxSysInfo, host_to_box_path};
use orq_boxes_1::boxes::contracts::SessionToolingContribution;
use serde_json::Value;

/// The non-empty strings of a list; empty for anything else.
pub(crate) fn string_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter(|entry| !entry.is_empty()).map(str::to_owned).collect()
}

/// The string entries of an object, those without a name left out; empty for anything else.
pub(crate) fn string_record(value: Option<&Value>) -> IndexMap<String, String> {
    let entries = value.and_then(Value::as_object).into_iter().flatten();
    entries.filter(|(key, _)| !key.is_empty()).filter_map(|(key, entry)| Some((key.clone(), entry.as_str()?.to_owned()))).collect()
}

/// A [`BoxPathMap`], or `None` for anything else (a newer build's kind is not guessed at).
pub fn parse_box_path_map(value: &Value) -> Option<BoxPathMap> {
    let value = value.as_object()?;
    match value.get("kind").and_then(Value::as_str) {
        Some("identity") => Some(BoxPathMap::Identity),
        Some("windows-prefix") => {
            let prefix = value.get("prefix").and_then(Value::as_str).filter(|prefix| !prefix.is_empty()).unwrap_or(BOX_WINDOWS_PATH_PREFIX);
            Some(BoxPathMap::WindowsPrefix { prefix: prefix.to_owned() })
        }
        _ => None,
    }
}

/// [`BoxSysInfo`], field-wise: the fields a launch reads must be there (`os`, `arch`, `agentPath`, `home`), the rest default. Unknown
/// fields are dropped: this is the host's own copy, not a tolerant store of somebody else's records.
fn parse_box_sys_info(value: &Value) -> Option<BoxSysInfo> {
    let value = value.as_object()?;
    let string = |key: &str| value.get(key).and_then(Value::as_str);
    let os = BoxOs::from_value(value.get("os")?)?;
    let arch = BoxArch::from_value(value.get("arch")?)?;
    let agent_path = string("agentPath").filter(|path| !path.is_empty())?;
    let home = string("home").filter(|home| !home.is_empty())?;
    let text = |key: &str, fallback: &str| string(key).unwrap_or(fallback).to_owned();
    let flag = |key: &str| value.get(key) == Some(&Value::Bool(true));
    let count = |key: &str| value.get(key).and_then(rt::json::num).map_or(0, |count| count as i64);
    Some(BoxSysInfo {
        os,
        arch,
        libc: value.get("libc").and_then(BoxLibc::from_value),
        hostname: text("hostname", ""),
        os_release: text("osRelease", ""),
        user: text("user", ""),
        is_root: flag("isRoot"),
        can_elevate: flag("canElevate"),
        home: home.to_owned(),
        shell: text("shell", if os == BoxOs::Win32 { "powershell.exe" } else { "/bin/sh" }),
        tmux: flag("tmux"),
        docker: flag("docker"),
        cpus: count("cpus"),
        mem_bytes: count("memBytes"),
        gpus: string_list(value.get("gpus")),
        agent_path: agent_path.to_owned(),
        data_dir: text("dataDir", ""),
        container: flag("container"),
        kvm: None,
        origin: rt::Origin::new(),
    })
}

fn parse_tooling(value: Option<&Value>) -> SessionToolingContribution {
    let field = |key: &str| value.and_then(|value| value.get(key));
    SessionToolingContribution {
        path_prepend: string_list(field("pathPrepend")),
        env: string_record(field("env")),
        node_require: string_list(field("nodeRequire")),
    }
}

/// A [`HostThreadBox`], or `None` when the value is not one. Used for the requests that carry one and for `launch.json`; a box field
/// that does not read is reported by the caller (a box thread must never quietly run on this machine instead). Unknown fields are
/// dropped.
pub fn parse_host_thread_box(value: &Value) -> Option<HostThreadBox> {
    let value = value.as_object()?;
    let box_id = value.get("boxId")?.as_str().filter(|id| rt::re!(r"^[A-Za-z0-9._-]{1,128}$").test(id))?;
    let socket_path = value.get("socketPath")?.as_str().filter(|path| !path.is_empty())?;
    let sys = parse_box_sys_info(value.get("sys")?)?;
    let paths = parse_box_path_map(value.get("paths")?)?;
    Some(HostThreadBox {
        box_id: box_id.to_owned(),
        socket_path: socket_path.to_owned(),
        sys,
        paths,
        tooling: parse_tooling(value.get("tooling")),
        system_packages: (value.get("systemPackages") == Some(&Value::Bool(true))).then_some(true),
    })
}

/// What [`box_path_syntax`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxPathSyntax {
    /// `/` or `\`.
    pub sep: &'static str,
    /// `:` or `;`.
    pub delimiter: &'static str,
}

/// The path separator and PATH delimiter of a box's OS.
pub fn box_path_syntax(os: BoxOs) -> BoxPathSyntax {
    if os == BoxOs::Win32 { BoxPathSyntax { sep: "\\", delimiter: ";" } } else { BoxPathSyntax { sep: "/", delimiter: ":" } }
}

/// Join box path segments with the box's own separator (no normalisation beyond that).
pub fn join_box_path(os: BoxOs, base: &str, segments: &[&str]) -> String {
    let separators = ['\\', '/'];
    let mut parts = vec![base.trim_end_matches(separators)];
    parts.extend(segments.iter().map(|segment| segment.trim_matches(separators)));
    parts.retain(|part| !part.is_empty());
    parts.join(box_path_syntax(os).sep)
}

/// Map a host path into the box (`host_to_box_path`, identity on POSIX boxes). A value that is not an absolute POSIX path is
/// returned unchanged: env values and arguments are passed through this, and only paths move. A PATH-like list of absolute paths
/// maps entry by entry.
pub fn map_host_value(paths: &BoxPathMap, value: &str) -> String {
    if !value.starts_with('/') || value.contains('\n') {
        return value.to_owned();
    }
    // It only refuses a relative path, and each one given to it starts with `/`.
    let map = |path: &str| host_to_box_path(paths, path).unwrap_or_else(|_| path.to_owned());
    if value.contains(':') && value.split(':').all(|part| part.starts_with('/')) {
        if *paths == BoxPathMap::Identity {
            return value.to_owned();
        }
        return value.split(':').map(map).collect::<Vec<_>>().join(";");
    }
    map(value)
}
