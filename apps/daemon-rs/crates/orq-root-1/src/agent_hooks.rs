//! Port of apps/daemon/src/agent-hooks.ts: the managed status hooks installed into the agents' own configs, and the daemon's atomic file write.
use indexmap::IndexMap;
use rt::console::{Logger, console};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Map, Value};
use rt::{Env, Error, Promise, crypto, path, process, sort, str16};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// Bump when the script body changes so existing installs get rewritten.
macro_rules! script_version {
    () => {
        "2"
    };
}

/// POSIX single-quote: safe against every shell metacharacter, embedded quotes included.
fn shell_quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// How long a session launch waits for hook installation at most. The install keeps running (and stays coalesced in the
/// in-flight map); this only stops a wedged filesystem on a config home from blocking session creation.
const INSTALL_LAUNCH_TIMEOUT_MS: i64 = 5000;

fn with_launch_timeout(run: Promise<()>) -> Promise<()> {
    rt::spawn(async move {
        rt::time::timeout(INSTALL_LAUNCH_TIMEOUT_MS, run).await;
    })
}

/// Command strings of a Claude/Codex-shaped hook group (`{ hooks: [{ command }] }`).
fn group_commands(group: &Value) -> impl Iterator<Item = &str> {
    json::get_array(group, &["hooks"]).into_iter().flatten().filter_map(|hook| json::get_str(hook, &["command"]))
}

/// Whether a hook group is Orquester's: matched by the managed script's file name in its handlers' `command` strings, not as
/// a substring of the JSON. Shell quoting and JSON escaping would break a raw-path match, and a moved appdir must still
/// sweep its stale entries.
pub fn is_managed_group(group: &Value) -> bool {
    group_commands(group).any(|command| command.contains("agent-hook.sh"))
}

/// POSIX hook transport: no-op without a session id (agent launched outside Orquester), otherwise POSTs the stdin payload to
/// the daemon's unix socket. Always exits 0: a hook failure must never surface inside the agent.
pub fn agent_hook_script() -> &'static str {
    concat!(
        r##"#!/bin/sh
# orquester-managed agent hook v"##,
        script_version!(),
        r##" — do not edit (rewritten by the daemon)
[ -n "$ORQUESTER_SESSION_ID" ] || exit 0
[ -n "$ORQUESTER_DAEMON_SOCK" ] || exit 0
command -v curl >/dev/null 2>&1 || exit 0
source="$1"
event="$2"
payload=$(cat 2>/dev/null || printf '{}')
[ -n "$payload" ] || payload='{}'
printf '{"source":"%s","event":"%s","payload":%s}' "$source" "$event" "$payload" | \
  curl -sS -X POST --unix-socket "$ORQUESTER_DAEMON_SOCK" \
    --connect-timeout 0.5 --max-time 1.5 \
    -H "Content-Type: application/json" \
    --data-binary @- \
    "http://localhost/api/sessions/$ORQUESTER_SESSION_ID/agent-event" >/dev/null 2>&1
exit 0
"##
    )
}

/// The managed hook script every agent's managed hooks run (`<daemonDir>/hooks/agent-hook.sh`).
pub fn agent_hook_script_path(daemon_dir: &str) -> String {
    path::join(&[daemon_dir, "hooks", "agent-hook.sh"])
}

/// Writes (or rewrites) the managed hook script; idempotent.
pub async fn ensure_agent_hook_script(daemon_dir: &str) -> rt::Result<()> {
    write_file_atomic(&agent_hook_script_path(daemon_dir), agent_hook_script(), 0o755, false, Default::default()).await
}

/// One Codex event the managed hooks listen to: its `hooks.json` name, its state-key label, its matcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodexManagedHookEvent {
    pub name: &'static str,
    pub label: &'static str,
    pub matcher: Option<&'static str>,
}

const fn codex_event(name: &'static str, label: &'static str, matcher: Option<&'static str>) -> CodexManagedHookEvent {
    CodexManagedHookEvent { name, label, matcher }
}

/// The Codex events Orquester's managed hooks are installed for.
pub const CODEX_MANAGED_HOOK_EVENTS: &[CodexManagedHookEvent] = &[
    codex_event("SessionStart", "session_start", None),
    codex_event("UserPromptSubmit", "user_prompt_submit", None),
    codex_event("PreToolUse", "pre_tool_use", Some("*")),
    codex_event("PermissionRequest", "permission_request", Some("*")),
    codex_event("PostToolUse", "post_tool_use", Some("*")),
    codex_event("Stop", "stop", None),
];

/// One handler of a [`CodexManagedHookGroup`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexManagedHookHandler {
    /// Always `command`.
    pub r#type: String,
    pub command: String,
    /// Seconds.
    #[serde(with = "rt::serde_ext::int")]
    pub timeout: i64,
}

/// A `hooks.json` group, as [`codex_managed_hook_group`] makes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexManagedHookGroup {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    /// Always one.
    pub hooks: Vec<CodexManagedHookHandler>,
}

/// The managed `hooks.json` group of one event (what account homes and prepared profile homes carry).
pub fn codex_managed_hook_group(script_path: &str, event: &CodexManagedHookEvent) -> CodexManagedHookGroup {
    CodexManagedHookGroup {
        matcher: event.matcher.map(str::to_owned),
        hooks: vec![CodexManagedHookHandler { r#type: "command".into(), command: format!("{} codex {}", shell_quote_posix(script_path), event.name), timeout: 10 }],
    }
}

/// The last argument of [`write_file_atomic`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteFileAtomicOptions {
    /// On disk before the rename, so a power cut leaves the old file or the new one, never an empty one.
    pub durable: bool,
}

/// Temp file and rename, THROUGH symlinks (users link agent configs into dotfiles repos), creating the parent directories.
///
/// TS defaults: `preserve_existing_mode` true, `options` `{}`. An existing target keeps its permission bits (user configs can
/// be 0600 and hold secrets); `default_mode` is for new files, or for every write with `preserve_existing_mode` false.
pub async fn write_file_atomic(path: &str, content: &str, default_mode: u32, preserve_existing_mode: bool, options: WriteFileAtomicOptions) -> rt::Result<()> {
    // rename() onto a link would replace the link with a regular file. realpath fails for a new file or a broken link: write
    // at the given path.
    let target = fs::realpath(path).await.unwrap_or_else(|_| path.to_owned());
    let mut mode = i64::from(default_mode);
    if preserve_existing_mode && let Ok(stats) = fs::stat(&target).await {
        mode = stats.mode & 0o777;
    }
    fs::mkdir(&path::dirname(&target), MkdirOptions::RECURSIVE).await?;
    // Unique per write: concurrent installers share agent-hook.sh, and with a fixed name the loser's rename would fail.
    let tmp = format!("{target}.{}.tmp", crypto::random_uuid());
    if let Err(error) = write_and_rename(&tmp, &target, content, mode, options).await {
        let _ = fs::rm(&tmp, RmOptions::FORCE).await;
        return Err(error);
    }
    if !options.durable {
        return Ok(());
    }
    // The rename itself is only durable once the directory is; the file is already in place either way.
    if let Ok(directory) = fs::open(&path::dirname(&target), "r").await {
        let _ = directory.sync().await;
        let _ = directory.close().await;
    }
    Ok(())
}

async fn write_and_rename(tmp: &str, target: &str, content: &str, mode: i64, options: WriteFileAtomicOptions) -> rt::Result<()> {
    let file = fs::open_with_mode(tmp, "w", mode).await?;
    let written: rt::Result<()> = async {
        file.write_file(content).await?;
        if options.durable {
            file.sync().await?;
        }
        Ok(())
    }
    .await;
    // As in a `finally`: a failing close hides the write's own error.
    file.close().await?;
    written?;
    let _ = fs::chmod(tmp, mode).await;
    fs::rename(tmp, target).await
}

/// The file's text, `None` when it does not exist.
async fn read_if_present(path: &str) -> rt::Result<Option<String>> {
    match fs::read_file_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.code() == Some("ENOENT") => Ok(None),
        Err(error) => Err(error),
    }
}

/// `launchEnv[name] || undefined`.
fn env_or(launch_env: &Env, name: &str, default: impl FnOnce() -> String) -> String {
    launch_env.get(name).filter(|value| !value.is_empty()).cloned().unwrap_or_else(default)
}

/// `document.hooks`, refusing any shape but an object: a user file whose shape is not known is left untouched, not replaced.
fn hooks_member(document: &Map<String, Value>, file: &str) -> rt::Result<Map<String, Value>> {
    match document.get("hooks") {
        None => Ok(Map::new()),
        Some(Value::Object(hooks)) => Ok(hooks.clone()),
        Some(_) => Err(Error::new(format!("{file} has an unrecognized hooks shape; leaving it untouched"))),
    }
}

/// An error when an event the managed hooks go into holds anything but an array.
fn require_group_arrays<'e>(hooks: &Map<String, Value>, events: impl Iterator<Item = &'e str>, file: &str) -> rt::Result<()> {
    for event in events {
        if hooks.get(event).is_some_and(|groups| !groups.is_array()) {
            return Err(Error::new(format!("{file} hooks.{event} is not an array; leaving it untouched")));
        }
    }
    Ok(())
}

/// The groups of `event` split for an install: every group, those that are not ours, and whether ours is `managed` exactly.
fn sweep_groups(hooks: &Map<String, Value>, event: &str, managed: &Value) -> (Vec<Value>, Vec<Value>, bool) {
    let groups = hooks.get(event).and_then(Value::as_array).cloned().unwrap_or_default();
    let without_ours = groups.iter().filter(|group| !is_managed_group(group)).cloned().collect();
    let current = groups.iter().find(|group| is_managed_group(group)).is_some_and(|current| json::stringify(current) == json::stringify(managed));
    (groups, without_ours, current)
}

/// Installs managed status hooks into agent configs at launch time. Best-effort: any failure logs and the session stays on
/// the bell/quiescence fallback. Never fails the session-create path.
pub struct AgentHooks {
    daemon_dir: String,
    home_dir: String,
    logger: Rc<dyn Logger>,
    /// One in-flight install per entry+target; concurrent launches share it.
    inflight: RefCell<IndexMap<String, Promise<()>>>,
}

impl AgentHooks {
    /// `logger`: `console` when `None`; only `error` is used.
    pub fn new(daemon_dir: impl Into<String>, home_dir: impl Into<String>, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new(Self { daemon_dir: daemon_dir.into(), home_dir: home_dir.into(), logger: logger.unwrap_or_else(console), inflight: RefCell::default() })
    }

    /// Install (or revalidate) the managed hooks for one agent + config-dir target. It starts now; the session managers await
    /// it before the agent spawns, so a first launch can't read its config before the hooks are on disk. Runs on every launch,
    /// which also repairs hooks removed or edited meanwhile; concurrent launches of the same target share one install.
    ///
    /// `launch_env` is the session's resolved addon env: account-bound sessions run with `CLAUDE_CONFIG_DIR` / `CODEX_HOME`
    /// pointing at a per-account home, and the hooks must land where THAT agent process reads its config.
    pub fn ensure_for_entry(self: &Rc<Self>, entry_id: &str, launch_env: &Env) -> Promise<()> {
        if process::platform() == "win32" {
            return Promise::resolved(());
        }
        let Some(target) = self.config_target(entry_id, launch_env) else {
            return Promise::resolved(());
        };
        let key = format!("{entry_id}:{target}");
        let existing = self.inflight.borrow().get(&key).cloned();
        if let Some(existing) = existing {
            return with_launch_timeout(existing);
        }
        let run = rt::spawn({
            let (this, entry_id, key) = (self.clone(), entry_id.to_owned(), key.clone());
            async move {
                if let Err(error) = this.install(&entry_id, &target).await {
                    this.logger.error(&format!("agent-hooks: install failed for {entry_id} ({target}) {error:?}"));
                }
                this.inflight.borrow_mut().shift_remove(&key);
            }
        });
        if !run.is_settled() {
            self.inflight.borrow_mut().insert(key, run.clone());
        }
        with_launch_timeout(run)
    }

    fn script_path(&self) -> String {
        agent_hook_script_path(&self.daemon_dir)
    }

    /// The directory the launched agent process reads its config from.
    fn config_target(&self, entry_id: &str, launch_env: &Env) -> Option<String> {
        let home = |name: &str| path::join(&[&self.home_dir, name]);
        match entry_id {
            "claude" => Some(env_or(launch_env, "CLAUDE_CONFIG_DIR", || home(".claude"))),
            "codex" => Some(env_or(launch_env, "CODEX_HOME", || home(".codex"))),
            // OpenCode's GLOBAL config dir, which it always loads. `OPENCODE_CONFIG_DIR` does NOT replace it: OpenCode loads
            // that directory in addition, and every `plugin/*.js` of each directory it reads, so installing into it as well
            // would load the plugin twice.
            "opencode" => Some(path::join(&[&env_or(launch_env, "XDG_CONFIG_HOME", || home(".config")), "opencode"])),
            "grok" => Some(env_or(launch_env, "GROK_HOME", || home(".grok"))),
            _ => None,
        }
    }

    async fn install(&self, entry_id: &str, target_dir: &str) -> rt::Result<()> {
        ensure_agent_hook_script(&self.daemon_dir).await?;
        match entry_id {
            "claude" => self.install_claude(target_dir).await,
            "codex" => self.install_codex(target_dir).await,
            "opencode" => self.install_open_code(target_dir).await,
            "grok" => self.install_grok(target_dir).await,
            _ => Ok(()),
        }
    }

    // --- claude: managed hooks block in ~/.claude/settings.json ---------------

    async fn install_claude(&self, config_dir: &str) -> rt::Result<()> {
        let settings_path = path::join(&[config_dir, "settings.json"]);
        // A malformed user file is an error: never clobber it.
        let mut settings = match read_if_present(&settings_path).await? {
            None => Map::new(),
            Some(text) => match json::parse(&text)? {
                Value::Object(settings) => settings,
                _ => return Err(Error::new("settings.json is not an object")),
            },
        };
        let mut hooks = hooks_member(&settings, "settings.json")?;
        const EVENTS: &[(&str, Option<&str>)] =
            &[("UserPromptSubmit", None), ("PreToolUse", Some("*")), ("PostToolUse", Some("*")), ("PermissionRequest", Some("*")), ("Notification", None), ("Stop", None)];
        require_group_arrays(&hooks, EVENTS.iter().map(|(event, _)| *event), "settings.json")?;
        let mut changed = false;
        for (event, matcher) in EVENTS {
            let mut managed = Map::new();
            if let Some(matcher) = matcher {
                managed.insert("matcher".into(), (*matcher).into());
            }
            let command = format!("{} claude {event}", shell_quote_posix(&self.script_path()));
            managed.insert("hooks".into(), json!([{ "type": "command", "command": command, "timeout": 10 }]));
            let managed = Value::Object(managed);
            // Replace stale managed versions; append when absent; leave user hooks untouched.
            let (_, mut next, current) = sweep_groups(&hooks, event, &managed);
            if !current {
                next.push(managed);
                hooks.insert((*event).into(), next.into());
                changed = true;
            }
        }
        if changed {
            settings.insert("hooks".into(), hooks.into());
            // 0600 for a NEW file: settings can hold secrets.
            write_file_atomic(&settings_path, &format!("{}\n", json::stringify_pretty(&settings, 2)), 0o600, true, Default::default()).await?;
        }
        Ok(())
    }

    // --- codex: hooks.json + config.toml trust entries ------------------------
    //
    // Codex >= 0.129 silently drops any hook without a matching [hooks.state."<key>"] trust block whose trusted_hash equals
    // Codex's own canonical-JSON sha256 of the hook definition. We replicate that hash (codex-rs command_hook_hash).
    // Accepted risk: if the algorithm drifts, hooks stop firing and sessions degrade to quiescence; the log hint tells the
    // user to run /hooks in Codex.

    async fn install_codex(&self, codex_home: &str) -> rt::Result<()> {
        let hooks_json_path = path::join(&[codex_home, "hooks.json"]);
        let config_toml_path = path::join(&[codex_home, "config.toml"]);

        // config.toml FIRST, and multiline strings refused before hooks.json is touched: the line-based trust upsert can't
        // parse them (their content can look like a table header), and this leaves BOTH files untouched.
        let toml = read_if_present(&config_toml_path).await?.unwrap_or_default();
        if toml.contains("\"\"\"") || toml.contains("'''") {
            return Err(Error::new("config.toml contains multiline strings; skipping managed hooks (run /hooks in Codex to approve manually)"));
        }

        // 1) hooks.json: Claude-shaped { hooks: { Event: [group…] } }. The user's document is kept (Codex documents top-level
        // metadata like `description`); only `hooks` changes.
        let mut doc = match read_if_present(&hooks_json_path).await? {
            None => Map::new(),
            Some(text) => match json::parse(&text)? {
                Value::Object(doc) => doc,
                _ => return Err(Error::new("hooks.json is not an object; leaving it untouched")),
            },
        };
        let mut hooks = hooks_member(&doc, "hooks.json")?;
        require_group_arrays(&hooks, CODEX_MANAGED_HOOK_EVENTS.iter().map(|event| event.name), "hooks.json")?;

        struct TrustTarget {
            label: &'static str,
            matcher: Option<&'static str>,
            group_index: i64,
            command: String,
        }
        let mut changed = false;
        let mut trust_targets = Vec::new();
        for event in CODEX_MANAGED_HOOK_EVENTS {
            let group = codex_managed_hook_group(&self.script_path(), event);
            let managed = json::to_value(&group);
            let (groups, mut next, current) = sweep_groups(&hooks, event.name, &managed);
            next.push(managed); // append: user group indices stay stable
            let final_groups = if !current || groups.len() != next.len() {
                changed = true;
                next
            } else {
                groups
            };
            // Trust identity depends on the group's ACTUAL position in the final array: an unchanged array keeps the user's
            // order, where ours can sit anywhere, and Codex silently drops a hook trusted under the wrong index.
            trust_targets.push(TrustTarget {
                label: event.label,
                matcher: event.matcher,
                group_index: final_groups.iter().position(is_managed_group).map_or(-1, |index| index as i64),
                command: group.hooks.into_iter().next().map(|handler| handler.command).unwrap_or_default(),
            });
            hooks.insert(event.name.into(), final_groups.into());
        }
        if changed {
            doc.insert("hooks".into(), hooks.into());
            write_file_atomic(&hooks_json_path, &format!("{}\n", json::stringify_pretty(&doc, 2)), 0o600, true, Default::default()).await?;
        }

        // 2) config.toml trust blocks, written LAST so a half-write can't point at a nonexistent hook.
        let mut toml_next = toml.clone();
        for target in &trust_targets {
            let key = format!("{hooks_json_path}:{}:{}:0", target.label, target.group_index);
            let hash = codex_trust_hash(target.label, &target.command, target.matcher);
            toml_next = upsert_codex_trust_block(&toml_next, &key, &hash);
        }
        if toml_next != toml {
            write_file_atomic(&config_toml_path, &toml_next, 0o600, true, Default::default()).await?;
        }
        Ok(())
    }

    // --- opencode: status plugin in the global plugin dir ---------------------

    async fn install_open_code(&self, config_dir: &str) -> rt::Result<()> {
        write_if_different(&path::join(&[config_dir, "plugin", OPENCODE_STATUS_PLUGIN_FILE]), open_code_status_plugin_source()).await
    }

    // --- grok: solely-owned hook file in <grokHome>/hooks -------------------
    //
    // Grok discovers every JSON file under <GROK_HOME>/hooks; orquester.json is ours alone, so it is rewritten wholesale.
    // Grok can also read ~/.claude/settings.json, deliberately NOT used: those events would arrive labelled `claude`.

    async fn install_grok(&self, grok_home: &str) -> rt::Result<()> {
        write_if_different(&path::join(&[grok_home, "hooks", "orquester.json"]), &grok_hook_document(&self.script_path())).await
    }
}

/// Writes a file that is ours alone when it does not hold `content` already.
async fn write_if_different(path: &str, content: &str) -> rt::Result<()> {
    if read_if_present(path).await?.unwrap_or_default() != content {
        write_file_atomic(path, content, 0o644, true, Default::default()).await?;
    }
    Ok(())
}

/// The managed Grok hooks for a home Orquester builds itself (an Agent Profile's prepared `GROK_HOME`, which no launch
/// installs into): writes the shared hook script and answers the `hooks/orquester.json` content [`AgentHooks`] would install
/// there, for the caller to write into its own staging directory. An error when the script can't be written.
pub async fn prepare_grok_managed_hooks(daemon_dir: &str) -> rt::Result<String> {
    ensure_agent_hook_script(daemon_dir).await?;
    Ok(grok_hook_document(&agent_hook_script_path(daemon_dir)))
}

/// Events Grok emits that map onto an activity class.
const GROK_EVENTS: &[&str] = &["Stop", "Notification", "PermissionDenied", "UserPromptSubmit", "PreToolUse"];

/// Grok's native hook file: the same event-keyed group shape as Claude's `settings.hooks`. The handlers are pure notifiers
/// (agent-hook.sh prints nothing and exits 0), so the `Stop` one can never return a block decision.
fn grok_hook_document(script_path: &str) -> String {
    let mut hooks = Map::new();
    for event in GROK_EVENTS {
        let command = format!("{} grok {event}", shell_quote_posix(script_path));
        hooks.insert((*event).into(), json!([{ "hooks": [{ "type": "command", "command": command, "timeout": 10 }] }]));
    }
    format!("{}\n", json::stringify_pretty(&json!({ "hooks": hooks }), 2))
}

/// Recursively sorted object keys (Codex's canonical_json); arrays keep their order.
fn canonicalize(value: &Value) -> Value {
    match value {
        Value::Array(list) => list.iter().map(canonicalize).collect(),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            sort::sort(&mut keys);
            keys.into_iter().map(|key| (key.clone(), canonicalize(&map[key]))).collect::<Map<_, _>>().into()
        }
        _ => value.clone(),
    }
}

/// Codex's `command_hook_hash`: sha256 over the canonical JSON of `{ event_name, hooks: [handler], matcher? }`. Codex drops
/// matchers on `user_prompt_submit` and `stop` before hashing, so one there is ignored.
pub fn codex_trust_hash(event_label: &str, command: &str, matcher: Option<&str>) -> String {
    let mut identity = json!({
        "event_name": event_label,
        "hooks": [{ "type": "command", "command": command, "timeout": 10, "async": false }],
    });
    if let Some(matcher) = matcher.filter(|_| event_label != "user_prompt_submit" && event_label != "stop") {
        identity["matcher"] = matcher.into();
    }
    format!("sha256:{}", crypto::sha256_hex(json::stringify(&canonicalize(&identity))))
}

fn escape_toml_string(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\u{8}', "\\b")
        .replace('\u{c}', "\\f")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

/// Upsert one `[hooks.state."<key>"]` block (enabled + trusted_hash), replacing an existing block for the same key. A block
/// ends at the next table header or EOF. Preserves a user-set `enabled = false`.
fn upsert_codex_trust_block(content: &str, key: &str, hash: &str) -> String {
    let header = format!("[hooks.state.\"{}\"]", escape_toml_string(key));
    let trusted_hash = format!("trusted_hash = \"{}\"", escape_toml_string(hash));
    let lines: Vec<&str> = if content.is_empty() { Vec::new() } else { content.split('\n').collect() };
    let Some(header_idx) = lines.iter().position(|line| str16::trim(line) == header) else {
        let mut out = lines;
        if out.last().is_some_and(|last| !str16::trim(last).is_empty()) {
            out.push("");
        }
        out.extend([header.as_str(), "enabled = true", &trusted_hash, ""]);
        return out.join("\n");
    };
    let mut end = header_idx + 1;
    while end < lines.len() && !rt::re!(r"^\s*\[").test(lines[end]) {
        end += 1;
    }
    // The blank separator / trailing EOF line before the next header stays in the tail, so a second run is byte-identical.
    let mut block_end = end;
    while block_end > header_idx + 1 && str16::trim(lines[block_end - 1]).is_empty() {
        block_end -= 1;
    }
    let disabled = lines[header_idx..end].iter().any(|line| rt::re!(r"^\s*enabled\s*=\s*false\s*$").test(line));
    let enabled = format!("enabled = {}", !disabled);
    let mut out = lines[..header_idx].to_vec();
    out.extend([header.as_str(), &enabled, &trusted_hash]);
    out.extend_from_slice(&lines[block_end..]);
    out.join("\n")
}

/// The status plugin's file name in a `plugin/` dir. An Agent Profile's OpenCode config dir carries its own copy: a profile
/// server never reads `$XDG_CONFIG_HOME/opencode` of the real config home.
pub const OPENCODE_STATUS_PLUGIN_FILE: &str = "orquester-status.js";

/// OpenCode status plugin. Runs inside OpenCode's own runtime, so transport is `node:http` over the daemon's unix socket:
///  - no-ops without `ORQUESTER_SESSION_ID`/`ORQUESTER_DAEMON_SOCK` (runs outside Orquester);
///  - opaque ctx, no destructuring: OpenCode may invoke the factory with undefined during startup;
///  - child-session guard: a tool-spawned child session's busy/idle must not flip the pane; the parent lookup fails CLOSED;
///  - no message-part subscription at all (state transitions only).
pub fn open_code_status_plugin_source() -> &'static str {
    concat!(
        r##"// orquester-managed status plugin v"##,
        script_version!(),
        r##" — do not edit (rewritten by the daemon)
import http from "node:http";

const SESSION_ID = process.env.ORQUESTER_SESSION_ID || "";
const SOCK = process.env.ORQUESTER_DAEMON_SOCK || "";

function post(event, payload) {
  if (!SESSION_ID || !SOCK) return;
  try {
    const body = JSON.stringify({ source: "opencode", event, payload: payload || {} });
    const req = http.request(
      {
        socketPath: SOCK,
        path: "/api/sessions/" + SESSION_ID + "/agent-event",
        method: "POST",
        headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) },
        timeout: 1500
      },
      (res) => res.resume()
    );
    req.on("error", () => {});
    req.on("timeout", () => req.destroy());
    req.end(body);
  } catch {
    // never let status reporting break the agent
  }
}

export const OrquesterStatusPlugin = async (ctx) => {
  const client = ctx && ctx.client ? ctx.client : null;
  const childCache = new Map();

  async function isChildSession(sessionID) {
    if (!sessionID) return true; // fail closed
    if (childCache.has(sessionID)) return childCache.get(sessionID);
    try {
      if (client && client.session && typeof client.session.get === "function") {
        const info = await client.session.get({ path: { id: sessionID } });
        const data = info && (info.data || info);
        if (data && typeof data === "object") {
          const child = Boolean(data.parentID);
          childCache.set(sessionID, child); // cache SUCCESSFUL lookups only
          return child;
        }
      }
    } catch {
      // fall through: fail closed for this event, but retry on the next one —
      // a cached transient failure would suppress the session's status forever
    }
    return true;
  }

  let lastStatus = "";

  return {
    event: async (input) => {
      const event = input && input.event ? input.event : null;
      if (!event || !event.type) return;
      const props = event.properties || {};
      if (event.type === "permission.asked") {
        post("PermissionRequest", {});
        return;
      }
      if (event.type === "question.asked") {
        post("AskUserQuestion", {});
        return;
      }
      if (event.type === "session.status" || event.type === "session.idle" || event.type === "session.error") {
        const sessionID = props.sessionID || (props.status && props.status.sessionID) || "";
        if (await isChildSession(sessionID)) return;
        const statusType =
          event.type === "session.status" && props.status && props.status.type
            ? props.status.type
            : "idle";
        const busy = statusType === "busy" || statusType === "retry";
        const next = busy ? "SessionBusy" : "SessionIdle";
        if (next === lastStatus) return;
        lastStatus = next;
        post(next, {});
      }
    }
  };
};
"##
    )
}

#[cfg(test)]
#[path = "agent_hooks_test.rs"]
mod agent_hooks_test;
