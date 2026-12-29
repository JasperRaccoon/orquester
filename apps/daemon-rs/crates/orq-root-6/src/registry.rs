//! Port of apps/daemon/src/registry.ts
use indexmap::IndexMap;
use orq_agent_host_orchestration_1::registry_pkg::{REGISTRY, RegistryEntryDef};
use orq_api_5::api_pkg::{OpenResult, RegistryActionResult, RegistryEntry, RegistryEntryChat, RegistryInstallState, RegistryKind, RegistryResponse};
use rt::events::Emitter;
use rt::fs::{self, constants, sync};
use rt::json::{self, Map, Value};
use rt::path;
use rt::process::{self, ExecFileOptions, SpawnOptions, Stdio};
use rt::str16;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Runtime shape after token expansion.
#[derive(Clone, Debug)]
struct RegistryDef {
    id: String,
    name: String,
    kind: RegistryKind,
    bin: Vec<String>,
    args: Option<Vec<String>>,
    launch_via_shell: Option<bool>,
    env: Option<IndexMap<String, String>>,
    env_file: Option<String>,
    enabled: Option<bool>,
    version_flag: Option<String>,
    install_cmd: Option<String>,
    update_cmd: Option<String>,
    /// The adapter this agent opens a chat tab with.
    chat: Option<RegistryEntryChat>,
}

/// True when `name` resolves to an executable on PATH (PATHEXT-aware on Windows). Availability-only callers (the project-template catalog's
/// `requires` gate) reuse this one probe instead of shelling out to `which`.
///
/// `path` overrides which PATH is searched. Availability answers that describe what a TERMINAL TAB can run must pass `session_path()`: the
/// daemon's own PATH is deliberately narrow under systemd and excludes the per-user bin dirs (~/.local/bin, ~/.cargo/bin, ~/go/bin, …)
/// that sessions get.
pub fn is_bin_on_path(name: &str, path: Option<&str>) -> bool {
    resolve_bin(&[name.to_owned()], path).is_some()
}

fn is_win32() -> bool {
    process::platform() == "win32"
}

/// `process.env[name] || ""`.
fn env_or_empty(name: &str) -> String {
    rt::env::get(name).unwrap_or_default()
}

fn expand(tokens: &[&str]) -> Vec<String> {
    let first = |names: [&str; 2]| names.into_iter().find_map(rt::env::truthy).unwrap_or_default();
    let home = first(["HOME", "USERPROFILE"]);
    let local = env_or_empty("LOCALAPPDATA");
    let program_files = first(["ProgramFiles", "ProgramFiles(x86)"]);
    let expanded = |token: &str| {
        let token = str16::replace_all(token, "$LOCALAPPDATA", &local);
        let token = str16::replace_all(&token, "$PROGRAMFILES", &program_files);
        str16::replace_all(&token, "$HOME", &home)
    };
    tokens.iter().filter(|token| !token.is_empty()).map(|token| expanded(token)).collect()
}

fn is_executable(path: &str) -> bool {
    sync::access(path, if is_win32() { constants::F_OK } else { constants::X_OK }).is_ok()
}

fn resolve_bin(candidates: &[String], path: Option<&str>) -> Option<String> {
    let non_empty = |text: &str, separator: char| text.split(separator).filter(|part| !part.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    let dirs = non_empty(&path.map_or_else(|| env_or_empty("PATH"), str::to_owned), path::DELIMITER);
    let extensions = if is_win32() { non_empty(&rt::env::get("PATHEXT").unwrap_or_else(|| ".EXE;.CMD;.BAT".to_owned()), ';') } else { vec![String::new()] };
    for candidate in candidates {
        if path::is_absolute(candidate) && is_executable(candidate) {
            return Some(candidate.clone());
        }
        for dir in &dirs {
            for extension in &extensions {
                let file = path::join(&[dir, &format!("{candidate}{extension}")]);
                if is_executable(&file) {
                    return Some(file);
                }
            }
        }
    }
    None
}

/// Chromium binaries that puppeteer/playwright tooling drops into the daemon user's caches
/// (~/.cache/puppeteer/chrome/<ver>/chrome-linux64/chrome, ~/.cache/ms-playwright/chromium-<rev>/chrome-linux[64]/chrome). They are not on
/// PATH, but puppeteer-core drives them fine, and on a VPS they're often the ONLY Chromium present. Probed as fallback candidates for the
/// "chromium" registry entry so browser tabs (Design Mode) light up on such hosts. [`resolve_bin`] filters by executability, so listing
/// paths that don't exist is harmless.
fn chromium_cache_candidates() -> Vec<String> {
    if is_win32() {
        return vec![];
    }
    let home = env_or_empty("HOME");
    if home.is_empty() {
        return vec![];
    }
    let puppeteer = path::join(&[&home, ".cache", "puppeteer", "chrome"]);
    let playwright = path::join(&[&home, ".cache", "ms-playwright"]);
    let mac_leaf = &["chrome-mac-arm64", "Google Chrome for Testing.app", "Contents", "MacOS", "Google Chrome for Testing"][..];
    let layouts = [
        (&puppeteer, rt::re!(r"^linux-"), &["chrome-linux64", "chrome"][..]),
        (&puppeteer, rt::re!(r"^mac-"), mac_leaf),
        (&playwright, rt::re!(r"^chromium-\d+$"), &["chrome-linux64", "chrome"]),
        (&playwright, rt::re!(r"^chromium-\d+$"), &["chrome-linux", "chrome"]),
    ];
    let mut out = vec![];
    for (root, matches, leaf) in layouts {
        let Ok(mut names) = sync::readdir(root) else { continue };
        names.retain(|name| matches.test(name));
        // Descending name sort ≈ newest version first (good enough for a fallback).
        rt::sort::sort(&mut names);
        out.extend(names.iter().rev().map(|name| path::join(&[&[root, name.as_str()], leaf].concat())));
    }
    out
}

fn os_opener() -> Vec<String> {
    let opener = match process::platform() {
        "win32" => "explorer",
        "darwin" => "open",
        _ => "xdg-open",
    };
    vec![opener.to_owned()]
}

/// Materialize static defs (from the registry package) into runtime defs.
fn materialize(list: &[RegistryEntryDef]) -> impl Iterator<Item = RegistryDef> {
    let owned = |text: Option<&str>| json::non_empty(text).map(str::to_owned);
    list.iter().map(move |s| {
        let opened = s.bin.is_empty() && matches!(s.kind, RegistryKind::FileExplorer | RegistryKind::Browser);
        RegistryDef {
            id: s.id.to_owned(),
            name: s.name.to_owned(),
            kind: s.kind,
            bin: if opened { os_opener() } else { expand(s.bin) },
            args: s.args.filter(|args| !args.is_empty()).map(|args| args.iter().map(|&arg| arg.to_owned()).collect()),
            launch_via_shell: s.launch_via_shell.then_some(true),
            env: s.env.filter(|env| !env.is_empty()).map(|env| env.iter().map(|&(key, value)| (key.to_owned(), value.to_owned())).collect()),
            env_file: None,
            enabled: None,
            version_flag: owned(s.version_flag),
            install_cmd: owned(json::non_empty(s.install_cmd_win32).filter(|_| is_win32()).or(s.install_cmd)),
            update_cmd: owned(s.update_cmd),
            chat: s.chat.map(|chat| RegistryEntryChat { adapter: chat.adapter }),
        }
    })
}

/// The answer of [`RegistryService::install`] and [`RegistryService::update`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryActionStarted {
    pub started: bool,
}

/// Owns the catalog of launchable shells, agents, IDEs, file explorers and browsers. Resolves each entry's binary against PATH (and common
/// install paths) once and caches it; an entry is `enabled` only when a candidate bin was found (and it was not explicitly disabled).
pub struct RegistryService {
    /// For the background installs and version probes.
    me: Weak<RegistryService>,
    daemon_dir: String,
    entries: RefCell<IndexMap<String, RegistryEntry>>,
    /// Runtime defs, keyed by id: retained so an install can re-resolve its bin.
    defs: RefCell<IndexMap<String, RegistryDef>>,
    /// The version detections [`Self::init`] started, by entry.
    detecting: RefCell<IndexMap<String, rt::Promise<()>>>,
    /// Its "changed": the updated entry, without its `env` (broadcast to clients).
    pub events: Emitter<RegistryEntry>,
}
impl RegistryService {
    /// An empty catalog until [`Self::init`]. `daemon_dir` holds the user's overrides and env files.
    pub fn new(daemon_dir: impl Into<String>) -> Rc<Self> {
        let daemon_dir = daemon_dir.into();
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            daemon_dir,
            entries: RefCell::default(),
            defs: RefCell::default(),
            detecting: RefCell::default(),
            events: Emitter::new(),
        })
    }
    /// Load the static catalog and the overrides and resolve every binary. Installed agent versions are detected in the background; each
    /// result patches the entry and emits "changed".
    pub async fn init(&self) {
        let static_defs = [REGISTRY.shells, REGISTRY.agents, REGISTRY.ides, REGISTRY.file_explorers, REGISTRY.browsers];
        let mut defs: Vec<RegistryDef> = static_defs.into_iter().flat_map(materialize).collect();
        for (file, kind) in [
            ("shells.json", RegistryKind::Shell),
            ("agents.json", RegistryKind::Agent),
            ("ides.json", RegistryKind::Ide),
            ("file-explorers.json", RegistryKind::FileExplorer),
            ("browsers.json", RegistryKind::Browser),
        ] {
            defs.extend(self.load_overrides(file, kind).await);
        }

        self.entries.borrow_mut().clear();
        self.defs.borrow_mut().clear();
        for def in defs {
            self.defs.borrow_mut().insert(def.id.clone(), def.clone());
            let entry = self.resolve_def(&def).await;
            self.entries.borrow_mut().insert(def.id, entry);
        }
        // Detect installed agent versions in the background (cached); each result patches the entry and emits "changed".
        if let Some(this) = self.me.upgrade() {
            this.detect_versions();
        }
    }
    /// Settles when the detection [`Self::init`] started for this entry is over, whatever it found, or [`VERSION_DETECTION_WAIT_MS`] after
    /// its start; at once when there was none. TS has no such answer: its boot takes long enough that the versions are known by the time they
    /// are read, this one's does not.
    pub fn version_detected(&self, id: &str) -> rt::Promise<()> {
        self.detecting.borrow().get(id).cloned().unwrap_or_else(|| rt::Promise::resolved(()))
    }
    /// The catalog as the API sends it (no `env`).
    pub fn list(&self) -> RegistryResponse {
        let entries = self.entries.borrow();
        let by_kind = |kind| entries.values().filter(|entry| entry.kind == kind).map(public_entry).collect();
        RegistryResponse {
            shells: by_kind(RegistryKind::Shell),
            agents: by_kind(RegistryKind::Agent),
            ides: by_kind(RegistryKind::Ide),
            file_explorers: by_kind(RegistryKind::FileExplorer),
            browsers: by_kind(RegistryKind::Browser),
        }
    }
    /// An entry with its `env`, as it is now (TS gives the live object).
    pub fn get(&self, id: &str) -> Option<RegistryEntry> {
        self.entries.borrow().get(id).cloned()
    }
    /// Launch an ide/file-explorer/browser on a path (fire-and-forget).
    pub fn open_target(&self, target_id: &str, path: &str) -> OpenResult {
        let entry = self.get(target_id).filter(|entry| entry.enabled);
        let Some((entry, bin)) = entry.and_then(|entry| resolved_bin(&entry).map(|bin| (entry, bin))) else {
            return OpenResult { ok: false, message: Some(format!("Target \"{target_id}\" is not available.")) };
        };

        let arg = if entry.kind == RegistryKind::Browser { rt::url::path_to_file_url(path).href().to_owned() } else { path.to_owned() };
        match process::spawn(&bin, &[arg], SpawnOptions { detached: true, stdio: Stdio::Ignore.into(), ..Default::default() }) {
            Ok(child) => {
                // A program that cannot start has no pid, and its reason comes as an `error` event.
                child.on_error(|_| {});
                child.unref();
                let ok = child.pid.is_some();
                OpenResult { ok, message: (!ok).then(|| format!("Could not start {bin}.")) }
            }
            Err(error) => OpenResult { ok: false, message: Some(error.message().to_owned()) },
        }
    }
    /// Start an install (background); status flows via `events`. Returns immediately.
    pub fn install(&self, id: &str) -> RegistryActionStarted {
        self.start(id, |entry| entry.install_cmd)
    }
    /// Start an update (background); same semantics as install.
    pub fn update(&self, id: &str) -> RegistryActionStarted {
        self.start(id, |entry| entry.update_cmd)
    }
    /// Run the live version flag for an entry (manual endpoint).
    pub async fn version(&self, id: &str) -> RegistryActionResult {
        match self.version_command(id) {
            Some(command) => run(&command).await,
            None => RegistryActionResult { ok: false, exit_code: -1, output: "No bin or version flag for this entry.".to_owned() },
        }
    }

    fn start(&self, id: &str, command: fn(RegistryEntry) -> Option<String>) -> RegistryActionStarted {
        let entry = self.get(id).filter(|entry| entry.install_state != RegistryInstallState::Installing);
        let Some(command) = entry.and_then(command).filter(|command| !command.is_empty()) else {
            return RegistryActionStarted { started: false };
        };
        self.run_managed(id, &command);
        RegistryActionStarted { started: true }
    }

    /// The live version flag's command line, when the entry has a bin and a flag.
    fn version_command(&self, id: &str) -> Option<String> {
        let entry = self.get(id)?;
        let version_flag = json::non_empty(entry.version_flag.as_deref())?;
        Some(format!("\"{}\" {version_flag}", resolved_bin(&entry)?))
    }

    /// Run an install/update command, broadcasting status; re-resolve on success.
    fn run_managed(&self, id: &str, command: &str) {
        self.patch(id, |entry| {
            entry.install_state = RegistryInstallState::Installing;
            entry.install_error = None;
        });
        let Some(this) = self.me.upgrade() else { return };
        let (id, command) = (id.to_owned(), command.to_owned());
        rt::spawn(async move {
            let result = run(&command).await;
            if !result.ok {
                let output = str16::slice_from(&result.output, -4000).into_owned();
                this.patch(&id, |entry| {
                    entry.install_state = RegistryInstallState::Error;
                    entry.install_error = Some(output);
                });
                return;
            }
            let def = this.defs.borrow().get(&id).cloned();
            let bin = def.as_ref().and_then(|def| resolve_bin(&candidates_for(def), None));
            let enabled = def.is_some_and(|def| compute_enabled(&def, bin.as_deref()));
            this.patch(&id, |entry| {
                entry.resolved_bin = bin;
                entry.enabled = enabled;
                entry.install_state = RegistryInstallState::Idle;
                entry.install_error = None;
                entry.version = None;
            });
            this.detect_version(id).await;
        })
        .detach();
    }

    fn patch(&self, id: &str, change: impl FnOnce(&mut RegistryEntry)) {
        let changed = {
            let mut entries = self.entries.borrow_mut();
            let Some(entry) = entries.get_mut(id) else { return };
            change(entry);
            public_entry(entry)
        };
        self.events.emit(&changed);
    }

    fn detect_versions(self: Rc<Self>) {
        let installed: Vec<String> = {
            let entries = self.entries.borrow();
            let detected = |entry: &&RegistryEntry| entry.kind == RegistryKind::Agent && entry.enabled && json::non_empty(entry.version_flag.as_deref()).is_some();
            entries.values().filter(detected).map(|entry| entry.id.clone()).collect()
        };
        let detect = |id: String| {
            let detection = rt::spawn(self.clone().detect_version(id.clone()));
            let waited = rt::spawn(async move {
                rt::time::timeout(VERSION_DETECTION_WAIT_MS, detection).await;
            });
            (id, waited)
        };
        let detecting = installed.into_iter().map(detect).collect();
        *self.detecting.borrow_mut() = detecting;
    }

    async fn detect_version(self: Rc<Self>, id: String) {
        let Some(command) = self.version_command(&id) else { return };
        let result = run(&command).await;
        if result.ok {
            let line = result.output.split('\n').map(str16::trim).find(|line| !line.is_empty());
            let version = line.map(|line| str16::slice(line, 0, 80).into_owned());
            self.patch(&id, |entry| entry.version = version);
        }
    }

    async fn resolve_def(&self, def: &RegistryDef) -> RegistryEntry {
        let bin = resolve_bin(&candidates_for(def), None);
        let env_from_file = self.load_env_file(&def.id, def.env_file.as_deref()).await;
        RegistryEntry {
            id: def.id.clone(),
            name: def.name.clone(),
            kind: def.kind,
            bin: def.bin.clone(),
            args: def.args.clone(),
            launch_via_shell: def.launch_via_shell,
            env: merge_env([def.env.clone(), env_from_file]),
            enabled: compute_enabled(def, bin.as_deref()),
            resolved_bin: bin,
            version_flag: def.version_flag.clone(),
            version: None,
            install_cmd: def.install_cmd.clone(),
            update_cmd: def.update_cmd.clone(),
            install_state: RegistryInstallState::Idle,
            install_error: None,
            // The adapter an agent row opens a chat tab with, carried verbatim from the static catalog: an agent WITHOUT it cannot open a
            // chat tab, which is how `deepseek` stays detect-only.
            chat: def.chat.clone(),
        }
    }

    async fn load_env_file(&self, id: &str, explicit_path: Option<&str>) -> Option<IndexMap<String, String>> {
        let path = match json::non_empty(explicit_path) {
            Some(path) => env_file_path(&self.daemon_dir, path),
            None => default_env_file_path(&self.daemon_dir, id)?,
        };
        Some(parse_env_file(&fs::read_file_to_string(&path).await.ok()?))
    }

    /// Load and normalize `<daemon_dir>/<file>` (array of partial defs), if present.
    async fn load_overrides(&self, file: &str, kind: RegistryKind) -> Vec<RegistryDef> {
        let raw = fs::read_file_to_string(&path::join(&[&self.daemon_dir, file])).await;
        match raw.and_then(|raw| json::parse(&raw)) {
            Ok(Value::Array(items)) => items.iter().filter_map(|item| normalize_def(item, kind)).collect(),
            _ => vec![],
        }
    }
}

/// How long [`RegistryService::version_detected`] waits for a CLI that does not answer: a hung one holds nothing back, as in TS.
const VERSION_DETECTION_WAIT_MS: i64 = 10_000;

/// `entry.resolvedBin`, when it has one.
fn resolved_bin(entry: &RegistryEntry) -> Option<String> {
    json::non_empty(entry.resolved_bin.as_deref()).map(str::to_owned)
}

/// Bin candidates for an entry (chromium gets extra cache-path fallbacks).
fn candidates_for(def: &RegistryDef) -> Vec<String> {
    let mut candidates = def.bin.clone();
    if def.id == "chromium" && def.kind == RegistryKind::Browser {
        candidates.extend(chromium_cache_candidates());
    }
    candidates
}

/// The single source of truth for effective `enabled`, used by init and install success alike: an entry is enabled only when its bin
/// resolved and it is not statically disabled.
fn compute_enabled(def: &RegistryDef, resolved_bin: Option<&str>) -> bool {
    json::non_empty(resolved_bin).is_some() && def.enabled != Some(false)
}

/// `KINDS`, and anything else is the file's own kind.
fn kind_of(value: Option<&Value>) -> Option<RegistryKind> {
    value.and_then(Value::as_str).and_then(RegistryKind::from_name).filter(|kind| *kind != RegistryKind::AgentChat)
}

fn normalize_def(item: &Value, default_kind: RegistryKind) -> Option<RegistryDef> {
    let empty = Map::new();
    // An array is an object without these keys.
    let obj = match item {
        Value::Object(obj) => obj,
        Value::Array(_) => &empty,
        _ => return None,
    };
    let text = |key: &str| obj.get(key).and_then(Value::as_str).map(str::to_owned);
    let texts = |key: &str| match obj.get(key) {
        Some(Value::String(one)) => Some(vec![one.clone()]),
        Some(Value::Array(list)) => Some(list.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>()),
        _ => None,
    };
    let env = obj.get("env").and_then(Value::as_object).map(|env| {
        env.iter().filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned()))).collect::<IndexMap<_, _>>()
    });
    Some(RegistryDef {
        id: text("id").filter(|id| !id.is_empty())?,
        name: text("name").filter(|name| !name.is_empty())?,
        kind: kind_of(obj.get("kind")).unwrap_or(default_kind),
        bin: texts("bin").filter(|bin| !bin.is_empty())?,
        args: texts("args").filter(|args| !args.is_empty()),
        launch_via_shell: (obj.get("launchViaShell") == Some(&Value::Bool(true))).then_some(true),
        env: env.filter(|env| !env.is_empty()),
        env_file: text("envFile"),
        enabled: obj.get("enabled").and_then(Value::as_bool),
        version_flag: text("versionFlag"),
        install_cmd: text("installCmd"),
        update_cmd: text("updateCmd"),
        chat: None,
    })
}

fn default_env_file_path(daemon_dir: &str, id: &str) -> Option<String> {
    rt::re!(r"^[A-Za-z0-9._-]+$").test(id).then(|| path::join(&[daemon_dir, "env", &format!("{id}.env")]))
}

fn env_file_path(daemon_dir: &str, path: &str) -> String {
    if path::is_absolute(path) { path.to_owned() } else { path::join(&[daemon_dir, path]) }
}

fn merge_env(parts: [Option<IndexMap<String, String>>; 2]) -> Option<IndexMap<String, String>> {
    let merged: IndexMap<String, String> = parts.into_iter().flatten().flatten().collect();
    (!merged.is_empty()).then_some(merged)
}

fn public_entry(entry: &RegistryEntry) -> RegistryEntry {
    RegistryEntry { env: None, ..entry.clone() }
}

/// `KEY=value` lines (`export`, comments and quotes understood); what is not one is skipped.
pub fn parse_env_file(raw: &str) -> IndexMap<String, String> {
    rt::re!(r"\r?\n").split(raw).into_iter().filter_map(parse_env_line).collect()
}

fn parse_env_line(line: &str) -> Option<(String, String)> {
    let trimmed = str16::trim(line);
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let assignment = trimmed.strip_prefix("export ").map_or(trimmed, str16::trim_start);
    let (key, value) = assignment.split_once('=')?;
    let key = str16::trim(key);
    rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(key).then(|| (key.to_owned(), parse_env_value(str16::trim(value))))
}

fn parse_env_value(value: &str) -> String {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        let unescaped = |found: &rt::regex::Match| match found.str(1) {
            "n" => "\n".to_owned(),
            "r" => "\r".to_owned(),
            "t" => "\t".to_owned(),
            character => character.to_owned(),
        };
        return rt::re!(r#"\\([nrt"\\])"#, "g").replace_with(&value[1..value.len() - 1], unescaped);
    }
    if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        return value[1..value.len() - 1].to_owned();
    }
    value.to_owned()
}

/// Run a shell command to completion, capturing combined output (capped).
async fn run(command: &str) -> RegistryActionResult {
    let options = ExecFileOptions { timeout: 10 * 60_000, max_buffer: Some(8 * 1024 * 1024), ..Default::default() };
    let capped = |stdout: &str, stderr: &str| str16::slice(&format!("{stdout}{stderr}"), 0, 64_000).into_owned();
    match process::exec(command, options).await {
        Ok(done) => RegistryActionResult { ok: true, exit_code: 0, output: capped(&done.stdout, &done.stderr) },
        Err(error) => {
            let text = |key: &str| error.prop(key).and_then(Value::as_str).unwrap_or("").to_owned();
            let exit_code = error.prop("code").and_then(Value::as_i64).unwrap_or(1);
            RegistryActionResult { ok: false, exit_code, output: capped(&text("stdout"), &text("stderr")) }
        }
    }
}

#[cfg(test)]
#[path = "registry_env_test.rs"]
mod registry_env_test;
