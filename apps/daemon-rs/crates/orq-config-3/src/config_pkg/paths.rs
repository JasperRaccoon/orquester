//! Port of packages/config/src/index.ts: the appdir layout, one helper per path, and the daily log names.
//!
//!   <appdir>/                 (~/.orquester by default, or e.g. ./.stage)
//!     app/     app.json, remotes.json, logs/<yyyy-mm-dd>.log
//!     daemon/  daemon.json, daemon.sock, sessions.json, todos.json, saved-prompts.json, desktops.json,
//!              desktops/<id>/ (per-desktop runtime dir, 0700), plugins.json, plugins/<id>/ (built-in plugin
//!              runtime files), logs/<yyyy-mm-dd>.log
//!     bin/     optional tool binaries the daemon looks for before PATH (voxl)
//!
//! Workspaces live wherever daemon.json `workspacesDir` points (default `$userhome/workspaces`). A trailing optional TS
//! parameter is explicit here: `graph_dir: None` is the root graph, `generation` 0 the default generation, `part` 0 the first.
use super::KNOWLEDGE_ROOT_GRAPH_ID;
use orq_config_1::config_pkg::secret_files::SECRET_BLOBS_DIR_NAME;
use rt::date::Date;
use rt::{Error, num, re, str16};

pub const ORQUESTER_DIR_NAME: &str = ".orquester";
pub const DEFAULT_HTTP_HOST: &str = "127.0.0.1";
pub const DEFAULT_HTTP_PORT: i64 = 47831;
pub const LOCAL_CONNECTION_ID: &str = "local";

/// `"win32" | "darwin" | "linux" | string` (Node's `process.platform`). Functions take it as `&str`.
pub type RuntimePlatform = String;

const SLASHES: [char; 2] = ['\\', '/'];

/// POSIX-style join used for config locations (keeps `/` separators). Empty segments are left out.
pub fn join_path(segments: &[&str]) -> String {
    let mut out = String::new();
    for (i, segment) in segments.iter().filter(|s| !s.is_empty()).enumerate() {
        if i == 0 {
            out.push_str(segment.trim_end_matches(SLASHES));
        } else {
            out.push('/');
            out.push_str(segment.trim_matches(SLASHES));
        }
    }
    out
}

/// What `expand_vars` puts for each variable of a config path.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ConfigVars {
    /// `$user`: the OS username.
    pub user: String,
    /// `$userhome`: the OS home directory.
    pub userhome: String,
    /// `$cwd`: the process working directory.
    pub cwd: String,
    /// `$appdir`: the resolved base config dir.
    pub appdir: String,
}

/// Replace `$userhome`/`$user`/`$cwd`/`$appdir` in a string. (`replaceAll` also expands `$&`-style patterns of a value.)
pub fn expand_vars(value: &str, vars: &ConfigVars) -> String {
    // `$userhome` is expanded before `$user` so the longer token wins.
    [("$userhome", &vars.userhome), ("$appdir", &vars.appdir), ("$cwd", &vars.cwd), ("$user", &vars.user)]
        .into_iter()
        .fold(value.to_owned(), |text, (token, with)| str16::replace_all(&text, token, with))
}

/// Resolve the base config dir. `appdir` (if given) must already be absolute.
pub fn resolve_base_dir(home_dir: &str, appdir: Option<&str>) -> String {
    match appdir {
        Some(appdir) if !appdir.is_empty() => appdir.to_owned(),
        _ => join_path(&[home_dir, ORQUESTER_DIR_NAME]),
    }
}

/// `<appdir>/app`: the desktop app's files.
pub fn app_config_dir(base_dir: &str) -> String {
    join_path(&[base_dir, "app"])
}

/// `<appdir>/daemon`: the daemon's files.
pub fn daemon_config_dir(base_dir: &str) -> String {
    join_path(&[base_dir, "daemon"])
}

/// `<appdir>/daemon/update-request`: the daemon creates it to ask the host for a self-update; the root
/// `orquester-update.path` unit (deploy/) watches this exact path, so it must not move.
pub fn self_update_request_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "update-request"])
}

/// `<appdir>/tmp`: the scratch directory the agent host and its agent processes get as `TMPDIR` when the daemon
/// itself was started without one (`/tmp` may be unavailable under systemd).
pub fn app_tmp_dir(base_dir: &str) -> String {
    join_path(&[base_dir, "tmp"])
}

/// `app/app.json`: the desktop app's config.
pub fn app_config_path(base_dir: &str) -> String {
    join_path(&[&app_config_dir(base_dir), "app.json"])
}

/// `app/remotes.json`: the servers the user added.
pub fn remotes_config_path(base_dir: &str) -> String {
    join_path(&[&app_config_dir(base_dir), "remotes.json"])
}

/// `daemon/daemon.json`.
pub fn daemon_config_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "daemon.json"])
}

/// The remote transport's login sessions and API tokens (digests only, never a token). 0600, read tolerantly
/// (`parse_auth_sessions_file`).
pub fn auth_sessions_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "auth-sessions.json"])
}

/// The remote login's second factor: the authenticator secret and recovery-code digests. 0600, read tolerantly
/// (`parse_auth_second_factor_file`); absent means the factor is off.
pub fn auth_second_factor_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "auth-second-factor.json"])
}

/// `daemon/accounts.json`: the git-hosting accounts.
pub fn accounts_config_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "accounts.json"])
}

/// Per-account SSH keys live here (created mode 0700 by the daemon).
pub fn keys_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "keys"])
}

/// `daemon/workspaces.json`: extra data per workspace name.
pub fn workspaces_meta_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "workspaces.json"])
}

/// The daemon's local control socket (a named pipe on Windows).
pub fn default_socket_path(base_dir: &str, platform: &str) -> String {
    if platform == "win32" {
        return r"\\.\pipe\orquester-daemon".to_owned();
    }
    join_path(&[&daemon_config_dir(base_dir), "daemon.sock"])
}

/// Unix socket of the dedicated tmux server that owns session PTYs. Lives beside the daemon socket under
/// <appdir>/daemon so it inherits the same perms/backup and is reachable across daemon restarts (PrivateTmp=false).
pub fn tmux_socket_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "tmux.sock"])
}

/// On-disk index of sessions (for reattach on boot); see SessionManager.
pub fn sessions_index_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "sessions.json"])
}

/// `daemon/browsers.json`: the browser tabs.
pub fn browsers_index_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "browsers.json"])
}

/// The browser tabs' Chromium profiles.
pub fn browser_profiles_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "browser-profiles"])
}

/// `daemon/desktops.json`.
pub fn desktops_index_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "desktops.json"])
}

/// Built-in plugin state (enabled workspaces, installed versions); see plugins.json below.
pub fn plugins_config_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "plugins.json"])
}

/// Per-plugin runtime dirs (downloaded binaries, the tsc-rs preload).
pub fn plugins_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "plugins"])
}

/// `<appdir>/daemon/storage`: the latest saved storage scan of each volume (the pruned tree as JSON) and the
/// scanner's temporary export while a scan runs.
pub fn storage_scans_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "storage"])
}

/// The downloaded speech models.
pub fn speech_models_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "speech-models"])
}

/// `<appdir>/daemon/plugins/ts-rust`: holds preload.cjs, and tsc-rs's versions/<version>/ and .tmp/.
pub fn ts_rust_plugin_dir(base_dir: &str) -> String {
    join_path(&[&plugins_dir(base_dir), "ts-rust"])
}

/// `<appdir>/daemon/plugins/ts-rust/tsrs`: the tsrs engine's versions/<version>/ and .tmp/.
pub fn tsrs_engine_dir(base_dir: &str) -> String {
    join_path(&[&ts_rust_plugin_dir(base_dir), "tsrs"])
}

/// The tsc-rs preload every Orquester session loads through NODE_OPTIONS while the plugin is on.
pub fn ts_rust_preload_path(base_dir: &str) -> String {
    join_path(&[&ts_rust_plugin_dir(base_dir), "preload.cjs"])
}

/// `<appdir>/daemon/plugins/knowledge-graph`: entries/ (durable record), collections.json, index/ (disposable search
/// cache), mykg/ (generated config, input/ mirror, myKG sessions), state.json (linking state), runtime/ (uv, the myKG
/// venv versions, the embedding model).
pub fn knowledge_graph_plugin_dir(base_dir: &str) -> String {
    join_path(&[&plugins_dir(base_dir), "knowledge-graph"])
}

/// Where the graphs other than the root graph live: `graphs/<graphId>/`, each with the layout the plugin directory
/// has for the root graph.
pub fn knowledge_graphs_dir(base_dir: &str) -> String {
    join_path(&[&knowledge_graph_plugin_dir(base_dir), "graphs"])
}

/// One graph's own directory: the plugin directory itself for the root graph (the knowledge base from before graphs
/// existed, never moved), else `graphs/<graphId>`. Every per-graph helper below takes it as `graphDir`; left out,
/// they answer the root graph's paths.
pub fn knowledge_graph_dir(base_dir: &str, graph_id: &str) -> String {
    if graph_id == KNOWLEDGE_ROOT_GRAPH_ID { knowledge_graph_plugin_dir(base_dir) } else { join_path(&[&knowledge_graphs_dir(base_dir), graph_id]) }
}

/// The default of every `graph_dir` below: the root graph's directory.
fn graph_or_root(base_dir: &str, graph_dir: Option<&str>) -> String {
    graph_dir.map_or_else(|| knowledge_graph_plugin_dir(base_dir), str::to_owned)
}

/// A graph file being imported or exported (`knowledge-graph-export.ts`): a file or directory in `graphs/` whose name
/// starts with this is never read as a graph and is removed at the next start.
pub const KNOWLEDGE_GRAPH_TRANSFER_PREFIX: &str = ".transfer-";

/// A fresh scratch path in `graphs/` for a graph file's upload, its unpacked contents or an export being written.
pub fn knowledge_graph_transfer_path(base_dir: &str, name: &str) -> String {
    join_path(&[&knowledge_graphs_dir(base_dir), &format!("{KNOWLEDGE_GRAPH_TRANSFER_PREFIX}{name}")])
}

/// A copy's baseline (`knowledge-graph-baseline.ts`), inside its own directory.
pub fn knowledge_graph_baseline_path(graph_dir: &str) -> String {
    join_path(&[graph_dir, "origin.json"])
}

/// A graph's record (`knowledge-graphs.ts`), inside its own directory.
pub fn knowledge_graph_record_path(graph_dir: &str) -> String {
    join_path(&[graph_dir, "graph.json"])
}

/// A graph's entry files (`<entryId>.md`).
pub fn knowledge_entries_dir(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "entries"])
}

/// A graph's `collections.json`.
pub fn knowledge_collections_path(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "collections.json"])
}

/// A graph's search cache (disposable).
pub fn knowledge_index_dir(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "index"])
}

/// A graph's myKG config, input and sessions.
pub fn knowledge_mykg_dir(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "mykg"])
}

/// What myKG reads: one generated `<entryId>.md` per entry, no frontmatter, no collections.
pub fn knowledge_mykg_input_dir(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&knowledge_mykg_dir(base_dir, graph_dir), "input"])
}

/// A graph's linking state (`state.json`).
pub fn knowledge_state_path(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "state.json"])
}

/// The automatic concept merges overlaid on myKG's graph (`knowledge-concept-merges.ts`).
pub fn knowledge_concept_merges_path(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "concept-merges.json"])
}

/// uv, the myKG venvs and the embedding model, shared by every graph.
pub fn knowledge_runtime_dir(base_dir: &str) -> String {
    join_path(&[&knowledge_graph_plugin_dir(base_dir), "runtime"])
}

/// The empty directory the indexer's worker chats run in (no project files, no CLAUDE.md).
pub fn knowledge_workers_dir(base_dir: &str) -> String {
    join_path(&[&knowledge_graph_plugin_dir(base_dir), "workers"])
}

/// `HOME` of the myKG child, so it writes nothing into the user's real home.
pub fn knowledge_mykg_home_dir(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "mykg-home"])
}

/// LLM pair checks of two entries (schema in `knowledge-linking.ts`).
pub fn knowledge_pair_checks_path(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "pair-checks.json"])
}

/// Topic names an LLM gave similarity clusters (`knowledge-cluster-labels.ts`).
pub fn knowledge_cluster_labels_path(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "cluster-labels.json"])
}

/// Neutral, attributed summaries an LLM wrote of concepts (`knowledge-concept-summaries.ts`).
pub fn knowledge_concept_summaries_path(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "concept-summaries.json"])
}

/// Names and neutral summaries an LLM wrote of concept families (`knowledge-concept-families.ts`).
pub fn knowledge_concept_families_path(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "concept-families.json"])
}

/// The pair checks' own inbox (`agent_inbox/`, `agent_outbox/`), answered by worker chats between linking runs.
pub fn knowledge_pair_checks_inbox_dir(base_dir: &str, graph_dir: Option<&str>) -> String {
    join_path(&[&graph_or_root(base_dir, graph_dir), "pair-checks"])
}

/// Ephemeral AI VMs: box records and plugin settings (`boxes.ts`).
pub fn boxes_store_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "boxes.json"])
}

/// Ephemeral AI VMs: provider and Tailscale credentials; mode 0600, never sent to clients.
pub fn box_secrets_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "box-secrets.json"])
}

/// `<appdir>/daemon/boxes`: per-box sockets, setup logs, orq-agent builds; mode 0700.
pub fn boxes_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "boxes"])
}

/// Local relay socket for one connected box: the agent host (and other local processes) open box channels through it
/// with the same protocol as the box link.
pub fn box_socket_path(base_dir: &str, box_id: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "sockets", &format!("{box_id}.sock")])
}

/// One box's setup log (plain text, no secrets).
pub fn box_setup_log_path(base_dir: &str, box_id: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "logs", &format!("{box_id}.log")])
}

/// Built `orq-agent` executables, one per platform (`<platform>/orq-agent[.exe]`).
pub fn box_agent_builds_dir(base_dir: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "agent-builds"])
}

/// Verified plugin tooling archives for boxes, keyed by (tool, version, platform).
pub fn box_tooling_cache_dir(base_dir: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "tooling-cache"])
}

/// One verified archive in the box tooling cache: `<boxToolingCacheDir>/<tool>/<version>/<os>-<arch>[-<libc>].tgz`.
/// Callers pass plain names (no separators, no `..`); the daemon checks them before use.
pub fn box_tooling_archive_path(base_dir: &str, key: &BoxToolingArchiveKey) -> String {
    let BoxToolingArchiveKey { tool, version, os, arch, libc } = key;
    let platform = match libc.as_deref() {
        Some(libc) if !libc.is_empty() => format!("{os}-{arch}-{libc}"),
        _ => format!("{os}-{arch}"),
    };
    join_path(&[&box_tooling_cache_dir(base_dir), tool, version, &format!("{platform}.tgz")])
}

/// The `key` of `box_tooling_archive_path`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct BoxToolingArchiveKey {
    pub tool: String,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub libc: Option<String>,
}

/// Box → host config-change sets waiting for approval.
pub fn box_config_changes_path(base_dir: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "config-changes.json"])
}

/// boxes (sync): what config sync last agreed with one box (per-file hashes), so a restart can tell a box-made change
/// from a host-made one. A disposable cache: losing it only makes the host win.
pub fn box_sync_baseline_path(base_dir: &str, box_id: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "sync", &format!("{box_id}.json")])
}

/// boxes (remote/exec): box terminals closed while their box was away, whose shells are still owed an end when it
/// reconnects (`{ version: 1, kills: [{ boxId, procId }] }`), so a restart keeps them.
pub fn box_pending_terminal_kills_path(base_dir: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "pending-terminal-kills.json"])
}

/// boxes (remote/exec): the host ports of the dev-server forwards that box projects' Browser tabs point at
/// (`{ version: 1, forwards: [{ boxId, boxPort, hostPort }] }`), so the tabs work after a restart.
pub fn box_dev_forwards_path(base_dir: &str) -> String {
    join_path(&[&boxes_dir(base_dir), "dev-forwards.json"])
}

/// boxes: the Agent config servers that run inside a box chat's box (`box-mcp.ts`).
pub fn box_mcp_settings_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "box-mcp.json"])
}

/// `<appdir>/daemon/devices`: tools, the Android SDK, AVDs, runtime files and screenshots (0700).
pub fn devices_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "devices"])
}

/// Pinned npm tool installs: `<devicesToolsDir>/<name>@<version>` (expo-device-hub, agent-device).
pub fn devices_tools_dir(base_dir: &str) -> String {
    join_path(&[&devices_dir(base_dir), "tools"])
}

/// The Android SDK root (`ANDROID_HOME`): cmdline-tools, platform-tools, emulator, system images.
pub fn android_sdk_dir(base_dir: &str) -> String {
    join_path(&[&devices_dir(base_dir), "android-sdk"])
}

/// The AVD home (`ANDROID_AVD_HOME`): one AVD per Android profile, each with its golden snapshot.
pub fn android_avd_dir(base_dir: &str) -> String {
    join_path(&[&devices_dir(base_dir), "avd"])
}

/// `XDG_RUNTIME_DIR` of the hub and its emulators (gRPC tokens live here); mode 0700.
pub fn devices_runtime_dir(base_dir: &str) -> String {
    join_path(&[&devices_dir(base_dir), "runtime"])
}

/// The local hub's pid and port (`hub.json`), so a restarted daemon reattaches or reaps it.
pub fn devices_hub_state_path(base_dir: &str) -> String {
    join_path(&[&devices_dir(base_dir), "hub.json"])
}

/// Screenshots kept per lease (`<dir>/<leaseId>/<screenshotId>.<ext>`, the last 20 of each).
pub fn device_screenshots_dir(base_dir: &str) -> String {
    join_path(&[&devices_dir(base_dir), "screenshots"])
}

/// Settings → Devices (`devices.json`).
pub fn devices_settings_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "devices.json"])
}

/// The live leases (`device-leases.json`).
pub fn device_leases_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "device-leases.json"])
}

/// The device pool's record (`device-pool.json`): rented hosts, learned capacity, drains, cache warms.
pub fn device_pool_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "device-pool.json"])
}

/// The owner's policy per tailnet or paired machine (`machines.json`, `parse_machines_file`).
pub fn machines_store_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "machines.json"])
}

/// Orquester's own `tailscale serve` routes on the daemon host (`tailnet.json`, `parse_tailnet_file`): the daemon's
/// HTTPS route and the shared dev-server previews. Ports and targets only, no secret.
pub fn tailnet_store_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "tailnet.json"])
}

/// `<appdir>/daemon/ssh` (0700): machine-level SSH keys, one per Free-use machine alias that every chat may use
/// (`<dir>/<alias>`, private key 0600, `.pub` beside it). Per-chat keys live in `agent_chat_thread_ssh_dir`.
pub fn machine_ssh_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "ssh"])
}

/// A machine-level alias's private key (`<alias>.pub` beside it); `alias` is an `orq-<name>` slug.
pub fn machine_ssh_key_path(base_dir: &str, alias: &str) -> String {
    join_path(&[&machine_ssh_dir(base_dir), alias])
}

/// The Unix socket the ProxyCommand helper of every `orq-<name>` alias connects to (`@orquester/api` `agent-ssh.ts`:
/// one JSON request line, one JSON answer line, then raw SSH bytes). Like the box relay sockets it is unauthenticated
/// local control.
pub fn ssh_proxy_socket_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "ssh-proxy.sock"])
}

/// The directory under `~/.ssh` Orquester owns: one `<name>.conf` per alias, and `known_hosts`.
pub const MANAGED_SSH_CONFIG_DIR_NAME: &str = "orquester";

/// `<home>/.ssh/orquester`: Orquester's ssh config files (0700). Nothing else in `~/.ssh` is written, save the opt-in
/// Include.
pub fn managed_ssh_config_dir(home_dir: &str) -> String {
    join_path(&[home_dir, ".ssh", MANAGED_SSH_CONFIG_DIR_NAME])
}

/// `<home>/.ssh/orquester/<name>.conf`: the `Host orq-<name>` block; `name` is the alias without `orq-`.
pub fn managed_ssh_config_path(home_dir: &str, name: &str) -> String {
    join_path(&[&managed_ssh_config_dir(home_dir), &format!("{name}.conf")])
}

/// Pinned host keys of every alias, under `HostKeyAlias orq-<name>` (the configs' `UserKnownHostsFile`).
pub fn managed_ssh_known_hosts_path(home_dir: &str) -> String {
    join_path(&[&managed_ssh_config_dir(home_dir), "known_hosts"])
}

/// The one line `~/.ssh/config` gets when the owner opts in (`agentPrefs.sshConfigInclude`). Without it agents use
/// `ssh -F ~/.ssh/orquester/<name>.conf orq-<name>`.
pub const SSH_CONFIG_INCLUDE_LINE: &str = "Include ~/.ssh/orquester/*.conf";

/// Parent of every desktop's runtime dir (sockets, cookies, logs); mode 0700.
pub fn desktops_runtime_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "desktops"])
}

/// One desktop's runtime dir.
pub fn desktop_runtime_dir(base_dir: &str, desktop_id: &str) -> String {
    join_path(&[&desktops_runtime_dir(base_dir), desktop_id])
}

/// `<appdir>/bin`: optional tool binaries the daemon prefers over PATH.
pub fn app_bin_dir(base_dir: &str) -> String {
    join_path(&[base_dir, "bin"])
}

/// `<appdir>/bin/voxl`: the voxl H.264 streamer, looked for after `ORQUESTER_VOXL_BIN` and before PATH.
pub fn voxl_binary_path(base_dir: &str) -> String {
    join_path(&[&app_bin_dir(base_dir), "voxl"])
}

/// A desktop's kept automation screenshots (`<id>.<png|jpg>` + `<id>.json`; 0700), on the daemon's host for every
/// desktop. Outside `desktop_runtime_dir`, which a stop clears: chat thumbnails outlive a stop and go only when the
/// desktop closes.
pub fn desktop_screenshots_dir(base_dir: &str, desktop_id: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "desktop-screenshots", desktop_id])
}

/// `daemon/todos.json`.
pub fn todos_index_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "todos.json"])
}

/// Daemon-owned "recently interacted with" project list (shared by all clients).
pub fn recent_projects_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "recent-projects.json"])
}

/// Daemon-owned saved-prompt library, global and per project (shared by all clients).
pub fn saved_prompts_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "saved-prompts.json"])
}

/// Daemon-owned repo identities: a label and icon per git repository.
pub fn repo_identities_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "repo-identities.json"])
}

/// The repo identities' image icons, each under a generated file name; mode 0700.
pub fn repo_icons_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "repo-icons"])
}

/// Automated workflow definitions.
pub fn workflows_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "workflows.json"])
}

/// Workflow runtime state: schedule/git cursors, account cooldowns.
pub fn workflow_state_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "workflow-state.json"])
}

/// Workflow secret values; 0600 — values never leave the daemon.
pub fn workflow_secrets_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "workflow-secrets.json"])
}

/// The Secrets management plugin's named secrets and their allowed commands; 0600 — values never leave the daemon.
pub fn secrets_store_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "secrets.json"])
}

/// The Secret files vaults: the index and the content blobs; mode 0700.
pub fn secret_files_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "secret-files"])
}

/// Secret file contents, each named by its sha256; files 0600.
pub fn secret_blobs_dir(base_dir: &str) -> String {
    join_path(&[&secret_files_dir(base_dir), SECRET_BLOBS_DIR_NAME])
}

/// Parent of every `<runId>/` run directory.
pub fn workflow_runs_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "workflow-runs"])
}

/// Agent profile state: stash + backups.
pub fn agent_profile_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-profile"])
}

/// Items turned off where the agent has no native "off": `<agent>/<kind>/<id>/`.
pub fn agent_profile_stash_dir(base_dir: &str) -> String {
    join_path(&[&agent_profile_dir(base_dir), "stash"])
}

/// The previous version of every file the agent profile rewrote: `<agent>/…`, a ring per agent.
pub fn agent_profile_backups_dir(base_dir: &str) -> String {
    join_path(&[&agent_profile_dir(base_dir), "backups"])
}

/// Import scans in flight: a git clone or an extracted upload per `<importId>/`.
pub fn agent_profile_imports_dir(base_dir: &str) -> String {
    join_path(&[base_dir, "tmp", "agent-profile-imports"])
}

/// The Agent Profiles root.
pub fn session_profiles_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "session-profiles"])
}

/// Parent of every profile's source directory.
pub fn session_profile_sources_dir(base_dir: &str) -> String {
    join_path(&[&session_profiles_dir(base_dir), "profiles"])
}

/// One profile's source directory (manifest, instructions, items, secrets).
pub fn session_profile_dir(base_dir: &str, profile_id: &str) -> rt::Result<String> {
    Ok(join_path(&[&session_profile_sources_dir(base_dir), &assert_session_profile_segment(profile_id)?]))
}

/// Parent of every prepared directory.
pub fn session_profile_prepared_root_dir(base_dir: &str) -> String {
    join_path(&[&session_profiles_dir(base_dir), "prepared"])
}

/// Every prepared version of one profile, for every agent and account.
pub fn session_profile_prepared_profile_dir(base_dir: &str, profile_id: &str) -> rt::Result<String> {
    Ok(join_path(&[&session_profile_prepared_root_dir(base_dir), &assert_session_profile_segment(profile_id)?]))
}

/// The directory of the KEY `(profileId, agent, accountKey)`: its `SESSION_PROFILE_PREPARED_CURRENT_FILE` pointer and
/// its immutable version directories (`session_profile_prepared_dir`). `accountKey` comes from
/// `session_profile_account_key`; an agent whose prepared files do not depend on the account uses
/// `SESSION_PROFILE_SHARED_ACCOUNT_KEY`. Never launch from it.
pub fn session_profile_prepared_key_dir(base_dir: &str, profile_id: &str, agent: &str, account_key: &str) -> rt::Result<String> {
    Ok(join_path(&[
        &session_profile_prepared_profile_dir(base_dir, profile_id)?,
        &assert_session_profile_segment(agent)?,
        &assert_session_profile_segment(account_key)?,
    ]))
}

/// The key's pointer file inside `session_profile_prepared_key_dir`: `{"schema": 1, "version": "<version>"}`.
pub const SESSION_PROFILE_PREPARED_CURRENT_FILE: &str = "current.json";

/// One published preparation of the key — what a profile chat of that agent launches from and keeps using
/// until its agent restarts. Never modified after it is published; a version name is never reused.
pub fn session_profile_prepared_dir(base_dir: &str, profile_id: &str, agent: &str, account_key: &str, version: &str) -> rt::Result<String> {
    Ok(join_path(&[&session_profile_prepared_key_dir(base_dir, profile_id, agent, account_key)?, &assert_session_profile_segment(version)?]))
}

/// The names of deleted profiles, by id (`deleted.json`): what a chat's fallback notice names.
pub fn session_profile_deleted_file(base_dir: &str) -> String {
    join_path(&[&session_profiles_dir(base_dir), "deleted.json"])
}

/// Where preparations are built before they are renamed into `prepared/` (same filesystem).
pub fn session_profile_staging_dir(base_dir: &str) -> String {
    join_path(&[&session_profiles_dir(base_dir), "staging"])
}

/// The account key of the daemon user's own login (no managed account).
pub const SESSION_PROFILE_SYSTEM_ACCOUNT_KEY: &str = "system";

/// The account key of a prepared directory that is the same for every account of its agent.
pub const SESSION_PROFILE_SHARED_ACCOUNT_KEY: &str = "shared";

/// A managed account id as-is; the system identity (`""`, `"system"`, absent) as
/// `SESSION_PROFILE_SYSTEM_ACCOUNT_KEY`.
pub fn session_profile_account_key(account_id: Option<&str>) -> rt::Result<String> {
    match account_id {
        Some(id) if !id.is_empty() && id != SESSION_PROFILE_SYSTEM_ACCOUNT_KEY => assert_session_profile_segment(id),
        _ => Ok(SESSION_PROFILE_SYSTEM_ACCOUNT_KEY.to_owned()),
    }
}

/// `segment` when it is safe as ONE path segment (letters, digits, `_`, `-`, `.` inside; ≤ 128); otherwise throws.
pub fn assert_session_profile_segment(segment: &str) -> rt::Result<String> {
    if !re!(r"^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$").test(segment) || segment.contains("..") {
        return Err(Error::new(format!("\"{}\" is not a valid Agent Profiles path segment.", str16::slice(segment, 0, 40))));
    }
    Ok(segment.to_owned())
}

/// Web Push state (VAPID keypair + browser subscriptions); 0600 — holds the private key.
pub fn push_config_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "push.json"])
}

/// Merge-backs waiting for a busy parent thread: each is delivered as an ordinary `/turn` once the parent is idle.
/// 0600, the daemon's own file, read tolerantly (`parse_merge_outbox`).
pub fn agent_chat_merge_outbox_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-merge-outbox.json"])
}

/// Reply subscriptions and their deliveries: a `send_message`/`create_session` with `reply: "wait" | "notify"` is
/// written here BEFORE its turn is posted or queued. 0600, the daemon's own file, read tolerantly
/// (`parse_reply_outbox`).
pub fn agent_chat_reply_outbox_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-reply-outbox.json"])
}

/// The in-chat Orquester tools' settings, chat toolset overrides, toolset declines and approval grants. 0600, read
/// tolerantly (`parse_agent_tools_file`).
pub fn agent_tools_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-tools.json"])
}

/// The ids of Orquester approval cards open right now, so a daemon that died with cards pending resolves each
/// as `cancelled` at its next boot. Only ids, kinds and times — never a title, preview, argument or value. 0600,
/// beside `agent-tools.json`.
pub fn agent_tool_approvals_journal_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-tool-approvals.json"])
}

/// Cached token/cost scan (Claude JSONL + Codex sessions); 0600.
pub fn usage_tokens_cache_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "usage-tokens.json"])
}

/// The Claude usage sources' persisted state — each account's last reading and when its rate-limited usage endpoint
/// was last asked; 0600.
pub fn usage_state_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "usage-state.json"])
}

/// The user's model prices for usage estimates (overrides and "map to" aliases); 0600.
pub fn usage_pricing_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "usage-pricing.json"])
}

/// The hourly usage ledger the Usage view reads (outlives deleted transcripts); 0600.
pub fn usage_history_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "usage-history.json"])
}

/// Auto mode's current subagent prompt-cache decision and when it is next checked; 0600.
pub fn subagent_cache_ttl_state_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "subagent-cache-ttl.json"])
}

/// Root of the agent host's own state.
pub fn agent_chat_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent"])
}

/// Parent of every per-thread directory.
pub fn agent_chat_threads_dir(base_dir: &str) -> String {
    join_path(&[&agent_chat_dir(base_dir), "threads"])
}

/// Chat uploads made before their thread existed (the agent host's store sweeps them after 24 h).
pub fn agent_chat_pending_attachments_dir(base_dir: &str) -> String {
    join_path(&[&agent_chat_dir(base_dir), "pending-attachments"])
}

/// One thread's directory. `threadId` equals the session id.
pub fn agent_chat_thread_dir(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_threads_dir(base_dir), thread_id])
}

/// The thread head. Rewritten atomically (tmp + rename), never appended to.
pub fn agent_chat_thread_meta_path(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_thread_dir(base_dir, thread_id), "meta.json"])
}

/// The durable domain-event log. Not rotated — it is the record.
pub fn agent_chat_thread_events_path(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_thread_dir(base_dir, thread_id), "events.ndjson"])
}

/// Agent SSH: the chat's SSH keys, one per box or machine it may reach (`ssh/<alias>`, private key 0600,
/// `<alias>.pub` beside it; the directory 0700). Deleted when the chat closes.
pub fn agent_chat_thread_ssh_dir(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_thread_dir(base_dir, thread_id), "ssh"])
}

/// One chat's private key for `alias` (an `orq-<name>` slug); the public key is `<path>.pub`.
pub fn agent_chat_thread_ssh_key_path(base_dir: &str, thread_id: &str, alias: &str) -> String {
    join_path(&[&agent_chat_thread_ssh_dir(base_dir, thread_id), alias])
}

/// Attachment bytes. Never in an event and never inline on the wire.
pub fn agent_chat_thread_attachments_dir(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_thread_dir(base_dir, thread_id), "attachments"])
}

/// The user's work a provider's earlier launches of the thread left running — each launch's task sessions, under its
/// launch marker — kept until the user ends the thread's session, which sweeps them (0600, rewritten atomically; the
/// adapter's own file, never `binding.json`).
pub fn agent_chat_thread_leftover_work_path(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_thread_dir(base_dir, thread_id), "leftover-work.json"])
}

/// A transcript-handoff fork's context: the parent's conversation up to the fork point, which the host hands the
/// provider together with the child's first ordinary message. The record is kept for the child's lifetime
/// (`deliveredTurnId` says which turn carried it): that turn failing, or a rewind dropping it, re-arms the handoff
/// for the next message. 0600, written atomically; only a provider without a native fork has one.
pub fn agent_chat_thread_fork_handoff_path(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_thread_dir(base_dir, thread_id), "fork-handoff.json"])
}

/// The fold snapshot: the thread's folded state as of one `seq`, rewritten atomically every N events so a cold load
/// folds only the log's tail. A cache of the log, never an authority — a missing, corrupt or older-version file is
/// simply ignored and the log is folded from the top.
pub fn agent_chat_thread_state_path(base_dir: &str, thread_id: &str) -> String {
    join_path(&[&agent_chat_thread_dir(base_dir, thread_id), "state.json"])
}

/// The host-wide thread index (SQLite): turn boundaries, item positions and full text, all derived from the
/// per-thread logs. Disposable by construction — it is deleted and rebuilt on any schema or corruption problem, so it
/// is outside every deploy rollback boundary.
pub fn agent_chat_index_path(base_dir: &str) -> String {
    join_path(&[&agent_chat_dir(base_dir), "index.sqlite"])
}

/// The agent host's control socket (named pipe on Windows). Every host instance has a
/// **generation**; generation 0 keeps the legacy names so a host started before generations existed stays adoptable,
/// and a retiring host and its replacement never share a socket.
pub fn agent_host_socket_path(base_dir: &str, platform: &str, generation: i64) -> String {
    match (platform == "win32", generation) {
        (true, 0) => r"\\.\pipe\orquester-agent-host".to_owned(),
        (true, n) => format!(r"\\.\pipe\orquester-agent-host-{n}"),
        (false, 0) => join_path(&[&daemon_config_dir(base_dir), "agent-host.sock"]),
        (false, n) => join_path(&[&daemon_config_dir(base_dir), &format!("agent-host-{n}.sock")]),
    }
}

/// The 0600 token file the daemon and the host authenticate with. Regenerated only when no host of that generation is
/// alive — a live host's token must keep working across a daemon restart, which is the whole point of
/// adoption. One file per generation.
pub fn agent_host_token_path(base_dir: &str, generation: i64) -> String {
    let name = if generation == 0 { "agent-host.token".to_owned() } else { format!("agent-host-{generation}.token") };
    join_path(&[&daemon_config_dir(base_dir), &name])
}

/// The daemon's record of every live agent host generation and its role. A missing file means
/// "generation 0 is the primary", the single-host layout from before generations existed.
pub fn agent_host_registry_path(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-hosts.json"])
}

/// The `{ "threadIds": string[] }` file a host of `generation` boots with, naming the threads
/// other live hosts own — threads it must never touch until it adopts them.
pub fn agent_host_foreign_threads_path(base_dir: &str, generation: i64) -> String {
    join_path(&[&daemon_config_dir(base_dir), &format!("agent-host-{generation}.foreign.json")])
}

/// `yyyy-mm-dd` in local time. TS's default argument is `Date::now()`.
pub fn local_date_stamp(date: &Date) -> String {
    format!("{}-{:02}-{:02}", date.get_full_year(), date.get_month() + 1, date.get_date())
}

/// Days of daemon logs kept besides today's: older daily files are deleted.
pub const DAILY_LOG_RETENTION_DAYS: i64 = 14;

/// The daemon log for a local day: `<yyyy-mm-dd>.log`, then `<yyyy-mm-dd>.<part>.log` (part ≥ 1) for each later file of the
/// same day once one reaches its size cap.
pub fn daily_log_file(logs_dir: &str, date: &Date, part: i64) -> String {
    let suffix = if part > 0 { format!(".{part}") } else { String::new() };
    join_path(&[logs_dir, &format!("{}{suffix}.log", local_date_stamp(date))])
}

/// The local day and part a daily log file name stands for.
#[derive(Clone, Debug, PartialEq)]
pub struct DailyLogFileName {
    pub day: String,
    pub part: i64,
}

/// What a daily log file name stands for, or `None` for any other file.
pub fn parse_daily_log_file_name(name: &str) -> Option<DailyLogFileName> {
    let found = re!(r"^(\d{4}-\d{2}-\d{2})(?:\.([1-9]\d{0,5}))?\.log$").exec(name)?;
    let part = found.get(2).map_or(0, |part| num::number(part) as i64);
    Some(DailyLogFileName { day: found.str(1).to_owned(), part })
}

/// Reject names that would escape the workspaces directory (`undefined` in TS: pass `""`, which is refused too).
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(SLASHES)
}
