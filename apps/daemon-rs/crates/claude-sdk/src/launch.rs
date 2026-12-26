//! The CLI's command line and environment, and the `initialize` request, out of the options.
use crate::hooks::HookCallback;
use crate::mcp_servers::{Bridges, McpServerConfig};
use crate::options::*;
use crate::permissions::PermissionMode;
use rt::env::Env;
use rt::json::{self, Map, Value};
use rt::{Error, Result, num, process};
use std::path::PathBuf;

/// The `@anthropic-ai/claude-agent-sdk` this crate behaves as; told to the CLI.
pub const SDK_VERSION: &str = "0.3.278";
const PACKAGE: &str = "@anthropic-ai/claude-agent-sdk";

pub(crate) struct Launch {
    pub command: String,
    pub args: Vec<String>,
    pub env: Env,
    /// `path_to_claude_code_executable`, or the bundled one.
    pub path: String,
    /// `path` is a script, not a program.
    pub script: bool,
}

/// The CLI the npm package comes with, from its package for this platform.
fn bundled() -> Result<String> {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let platform = if cfg!(target_os = "macos") { "darwin" } else { "linux" };
    let here = format!("{platform}-{arch}");
    let mut names = vec![format!("{PACKAGE}-{here}")];
    if platform == "linux" {
        names.push(format!("{PACKAGE}-{here}-musl"));
        let glibc = ["/lib64/ld-linux-x86-64.so.2", "/lib/ld-linux-aarch64.so.1"].iter().any(|loader| PathBuf::from(loader).exists());
        if !glibc {
            names.reverse();
        }
    }
    let sdk = rt::npm::package_dir(PACKAGE);
    let find = |name: &String| {
        let dir = sdk.as_deref().and_then(|sdk| rt::npm::package_dir_from(sdk, name)).or_else(|| rt::npm::package_dir(name))?;
        Some(dir.join("claude")).filter(|cli| cli.is_file())
    };
    names.iter().find_map(find).map(|cli| cli.to_string_lossy().into_owned()).ok_or_else(|| {
        Error::new(format!("Native CLI binary for {here} not found. Reinstall {PACKAGE} without --omit=optional, or set options.pathToClaudeCodeExecutable."))
    })
}

fn set(text: &Option<String>) -> Option<&str> {
    json::non_empty(text.as_deref())
}

/// `--settings`, with the sandbox in it.
fn settings(settings: Option<&Value>, sandbox: Option<&Value>) -> Result<Option<String>> {
    let given = match settings {
        Some(Value::String(text)) => text.clone(),
        Some(value) => json::stringify(value),
        None => String::new(),
    };
    let Some(sandbox) = sandbox else { return Ok(Some(given).filter(|s| !s.is_empty())) };
    let mut all = match given.as_str() {
        "" => Map::new(),
        text => match json::parse(text) {
            Ok(Value::Object(all)) => all,
            _ => {
                return Err(Error::new("Cannot use both a settings file path and the sandbox option. Include the sandbox configuration in your settings file instead."));
            }
        },
    };
    let mut sandbox = sandbox.clone();
    if let Value::Object(fields) = &mut sandbox
        && fields.get("enabled") == Some(&Value::Bool(true))
        && !fields.contains_key("failIfUnavailable")
    {
        fields.insert("failIfUnavailable".into(), true.into());
    }
    all.insert("sandbox".into(), sandbox);
    Ok(Some(json::stringify(&all)))
}

/// What `query()` refuses, and what it warns of.
pub(crate) fn check(o: &Options) -> Result<()> {
    if o.can_use_tool.is_some() && set(&o.permission_prompt_tool_name).is_some() {
        return Err(Error::new("canUseTool callback cannot be used with permissionPromptToolName. Please use one or the other."));
    }
    if set(&o.fallback_model).is_some() && o.fallback_model == o.model {
        return Err(Error::new("Fallback model cannot be the same as the main model. Please specify a different model for fallbackModel option."));
    }
    if o.on_user_dialog.is_none() && o.supported_dialog_kinds.as_ref().is_some_and(|kinds| !kinds.is_empty()) {
        return Err(Error::new("supportedDialogKinds requires an onUserDialog callback -- declaring dialog kinds without a handler would park dialogs nothing can answer. Provide onUserDialog, or omit supportedDialogKinds."));
    }
    Ok(())
}
/// Tells of a `can_use_tool` that will not hear of every tool.
pub(crate) fn warn(o: &Options) {
    if o.can_use_tool.is_none() {
        return;
    }
    let message = if o.permission_mode == Some(PermissionMode::BypassPermissions) {
        "canUseTool will not be invoked: permissionMode 'bypassPermissions' auto-approves every tool call (except explicit deny rules) before the callback is consulted. To gate every tool call, use a PreToolUse hook instead.".to_string()
    } else {
        let bare: Vec<&str> = o.allowed_tools.iter().flatten().map(String::as_str).filter(|t| !t.is_empty() && !t.contains('(')).collect();
        if bare.is_empty() {
            return;
        }
        format!(
            "canUseTool will not be invoked for: {}. Bare allowedTools entries auto-approve the whole tool before the callback is consulted. To gate every tool call, use a PreToolUse hook; or remove the bare names from allowedTools so they fall through to canUseTool. Allow rules from settings files can also shadow the callback but are not visible here.",
            bare.join(", ")
        )
    };
    process::emit_warning_with_code(&message, "Warning", "CLAUDE_SDK_CAN_USE_TOOL_SHADOWED");
}

/// The command line and the environment.
pub(crate) fn launch(o: &Options) -> Result<Launch> {
    let mut args: Vec<String> = ["--output-format", "stream-json", "--verbose", "--input-format", "stream-json"].map(String::from).into();
    let mut flag = |name: &str, value: &str| args.extend([format!("--{name}"), value.to_string()]);
    let (budget, display) = match o.thinking {
        Some(ThinkingConfig::Adaptive { display }) => (Err("adaptive"), display),
        Some(ThinkingConfig::Enabled { budget_tokens, display }) => (budget_tokens.ok_or("adaptive"), display),
        Some(ThinkingConfig::Disabled) => (Err("disabled"), None),
        None => (o.max_thinking_tokens.filter(|n| *n != 0).ok_or("disabled"), None),
    };
    match budget {
        Ok(tokens) => flag("max-thinking-tokens", &tokens.to_string()),
        Err(kind) if o.thinking.is_some() || o.max_thinking_tokens.is_some() => flag("thinking", kind),
        Err(_) => {}
    }
    if let Some(display) = display {
        flag("thinking-display", display.as_str());
    }
    if let Some(effort) = o.effort {
        flag("effort", effort.as_str());
    }
    if let Some(turns) = o.max_turns.filter(|n| *n != 0) {
        flag("max-turns", &turns.to_string());
    }
    if let Some(usd) = o.max_budget_usd {
        flag("max-budget-usd", &num::to_string(usd));
    }
    if let Some(budget) = o.task_budget {
        flag("task-budget", &budget.total.to_string());
    }
    if let Some(model) = set(&o.model) {
        flag("model", model);
    }
    if let Some(agent) = set(&o.agent) {
        flag("agent", agent);
    }
    if let Some(betas) = o.betas.as_ref().filter(|b| !b.is_empty()) {
        flag("betas", &betas.join(","));
    }
    if let Some(format) = &o.output_format {
        flag("json-schema", &json::stringify(&format.schema));
    }
    match set(&o.debug_file) {
        Some(file) => flag("debug-file", file),
        None if o.debug == Some(true) => args.push("--debug".into()),
        None => {}
    }
    let mut flag = |name: &str, value: &str| args.extend([format!("--{name}"), value.to_string()]);
    if o.can_use_tool.is_some() {
        flag("permission-prompt-tool", "stdio");
    } else if let Some(tool) = set(&o.permission_prompt_tool_name) {
        flag("permission-prompt-tool", tool);
    }
    if let Some(prompts) = o.permission_prompts {
        flag("permission-prompts", prompts.as_str());
    }
    if o.continue_ == Some(true) {
        args.push("--continue".into());
    }
    if let Some(session) = set(&o.resume) {
        args.push(format!("--resume={session}"));
    }
    let mut flag = |name: &str, value: &str| args.extend([format!("--{name}"), value.to_string()]);
    let user = o.allowed_tools.clone().unwrap_or_default();
    let of_skills = match &o.skills {
        Some(Skills::List(names)) => names.iter().map(|name| format!("Skill({name})")).collect(),
        Some(Skills::All(_)) => vec!["Skill".to_string()],
        None => vec![],
    };
    let allowed: Vec<String> = user.iter().cloned().chain(of_skills.into_iter().filter(|s| !user.contains(s))).collect();
    if !allowed.is_empty() {
        flag("allowedTools", &allowed.join(","));
    }
    if let Some(tools) = o.disallowed_tools.as_ref().filter(|t| !t.is_empty()) {
        flag("disallowedTools", &tools.join(","));
    }
    match &o.tools {
        Some(Tools::List(tools)) => flag("tools", &tools.join(",")),
        Some(Tools::Preset { .. }) => flag("tools", "default"),
        None => {}
    }
    let servers: Map<String, Value> = o.mcp_servers.iter().flatten().filter_map(|(name, s)| match s {
        McpServerConfig::Process(config) => Some((name.clone(), config.clone())),
        McpServerConfig::Sdk(_) => None,
    }).collect();
    if !servers.is_empty() {
        flag("mcp-config", &json::stringify(&serde_json::json!({ "mcpServers": servers })));
    }
    if let Some(sources) = &o.setting_sources {
        let sources: Vec<&str> = sources.iter().map(|s| s.as_str()).collect();
        args.push(format!("--setting-sources={}", sources.join(",")));
    }
    if o.strict_mcp_config == Some(true) {
        args.push("--strict-mcp-config".into());
    }
    let mut flag = |name: &str, value: &str| args.extend([format!("--{name}"), value.to_string()]);
    flag("permission-mode", o.permission_mode.unwrap_or(PermissionMode::Default).as_str());
    if o.allow_dangerously_skip_permissions == Some(true) {
        args.push("--allow-dangerously-skip-permissions".into());
    }
    if let Some(model) = set(&o.fallback_model) {
        args.extend(["--fallback-model".into(), model.into()]);
    }
    if o.include_hook_events == Some(true) {
        args.push("--include-hook-events".into());
    }
    if o.include_partial_messages == Some(true) {
        args.push("--include-partial-messages".into());
    }
    if let Some(root) = &o.project_config_root {
        args.push(format!("--project-config-root={root}"));
    }
    for dir in o.additional_directories.iter().flatten() {
        args.extend(["--add-dir".into(), dir.clone()]);
    }
    let plugins = o.plugins.as_deref().unwrap_or_default();
    if o.plugin_delivery == Some(PluginDelivery::Initialize) {
        if !plugins.is_empty() {
            args.push("--await-initialize".into());
        }
    } else {
        for plugin in plugins {
            if plugin.type_ != "local" {
                return Err(Error::new(format!("Unsupported plugin type: {}", plugin.type_)));
            }
            let name = if plugin.skip_mcp_discovery == Some(true) { "--plugin-dir-no-mcp" } else { "--plugin-dir" };
            args.extend([name.into(), plugin.path.clone()]);
        }
    }
    if o.fork_session == Some(true) {
        args.push("--fork-session".into());
    }
    if let Some(at) = set(&o.resume_session_at) {
        args.push(format!("--resume-session-at={at}"));
    }
    if let Some(turn) = &o.resume_drops_turn {
        args.push(format!("--resume-drops-turn={turn}"));
    }
    if let Some(id) = set(&o.session_id) {
        args.push(format!("--session-id={id}"));
    }
    if o.persist_session == Some(false) {
        args.push("--no-session-persistence".into());
    }
    if let Some(settings) = &o.managed_settings {
        args.extend(["--managed-settings".into(), json::stringify(settings)]);
    }
    let mut extra = o.extra_args.clone().unwrap_or_default();
    let given = o.settings.as_ref().filter(|s| json::truthy(s)).cloned();
    let given = given.or_else(|| extra.get("settings").cloned().flatten().filter(|_| o.sandbox.is_some()).map(Value::String));
    if let Some(settings) = settings(given.as_ref(), o.sandbox.as_ref())? {
        extra.insert("settings".into(), Some(settings));
    }
    for (name, value) in extra {
        args.push(format!("--{name}"));
        args.extend(value);
    }

    let path = match set(&o.path_to_claude_code_executable) {
        Some(path) => path.to_string(),
        None => bundled()?,
    };
    let script = [".js", ".mjs", ".ts", ".tsx", ".jsx"].iter().any(|end| path.ends_with(end));
    let mut all = o.executable_args.clone().unwrap_or_default();
    let command = if script {
        all.push(path.clone());
        o.executable.clone().unwrap_or_else(|| "node".into())
    } else {
        path.clone()
    };
    all.append(&mut args);
    Ok(Launch { command, args: all, env: env(o), path, script })
}

fn env(o: &Options) -> Env {
    rt::env::set("CLAUDE_AGENT_SDK_VERSION", SDK_VERSION);
    let mut env = o.env.clone().unwrap_or_else(rt::env::all);
    env.shift_remove("NODE_OPTIONS");
    let lacks = |env: &Env, name: &str| env.get(name).is_none_or(String::is_empty);
    if lacks(&env, "CLAUDE_CODE_ENTRYPOINT") {
        env.insert("CLAUDE_CODE_ENTRYPOINT".into(), "sdk-ts".into());
    }
    if lacks(&env, "CLAUDE_AGENT_SDK_VERSION") {
        env.insert("CLAUDE_AGENT_SDK_VERSION".into(), SDK_VERSION.into());
    }
    let debug = env.get("DEBUG_CLAUDE_AGENT_SDK").is_some_and(|v| ["1", "true", "yes", "on"].contains(&v.trim().to_lowercase().as_str()));
    if debug {
        env.insert("DEBUG".into(), "1".into());
    } else {
        env.shift_remove("DEBUG");
    }
    if o.enable_file_checkpointing == Some(true) {
        env.insert("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING".into(), "true".into());
    }
    let format = o.tool_config.as_ref().and_then(|c| c.ask_user_question.as_ref()?.preview_format.clone());
    if let Some(format) = format.filter(|f| !f.is_empty()) {
        env.insert("CLAUDE_CODE_QUESTION_PREVIEW_FORMAT".into(), format);
    }
    env
}

/// The hooks as `initialize` names them, and their callbacks by the number in `hook_N`.
pub(crate) fn hooks(o: &Options) -> (Option<Value>, Vec<HookCallback>) {
    let mut callbacks = vec![];
    let Some(events) = &o.hooks else { return (None, callbacks) };
    let mut all = Map::new();
    for (event, matchers) in events.iter().filter(|(_, matchers)| !matchers.is_empty()) {
        let mut listed = vec![];
        for matcher in matchers {
            let mut entry = Map::new();
            if let Some(text) = &matcher.matcher {
                entry.insert("matcher".into(), text.as_str().into());
            }
            let ids = matcher.hooks.iter().map(|hook| {
                callbacks.push(hook.clone());
                Value::from(format!("hook_{}", callbacks.len() - 1))
            });
            entry.insert("hookCallbackIds".into(), ids.collect());
            if let Some(timeout) = matcher.timeout {
                entry.insert("timeout".into(), timeout.into());
            }
            listed.push(Value::Object(entry));
        }
        all.insert(event.as_str().into(), listed.into());
    }
    (Some(all.into()), callbacks)
}

/// The `initialize` request, but for the SDK MCP servers, which may change.
pub(crate) struct Initialize {
    hooks: Option<Value>,
    rest: Map<String, Value>,
}
impl Initialize {
    pub fn new(o: &Options, hooks: Option<Value>) -> Self {
        let mut rest = Map::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                rest.insert(key.into(), value);
            }
        };
        put("jsonSchema", o.output_format.as_ref().map(|f| f.schema.clone()));
        let (mut prompt, mut append, mut sections, mut snapshot) = (None, None, None, None);
        match &o.system_prompt {
            None => prompt = Some(vec![String::new()]),
            Some(SystemPrompt::Plain(text)) => prompt = Some(text.blocks()),
            Some(SystemPrompt::Custom { prompt: text, snapshot: s }) => (prompt, snapshot) = (Some(text.blocks()), *s),
            Some(SystemPrompt::Preset { append: a, exclude_dynamic_sections: e, snapshot: s, .. }) => (append, sections, snapshot) = (a.clone(), *e, *s),
        }
        put("systemPrompt", prompt.map(Value::from));
        put("appendSystemPrompt", append.map(Value::from));
        put("planModeInstructions", o.plan_mode_instructions.clone().map(Value::from));
        put("systemPromptSnapshot", snapshot.map(Value::from));
        put("toolAliases", o.tool_aliases.as_ref().map(json::to_value));
        put("excludeDynamicSections", sections.map(Value::from));
        put("agents", o.agents.as_ref().map(json::to_value));
        put("title", o.title.clone().map(Value::from));
        put("skills", o.skills.as_ref().and_then(|s| match s {
            Skills::List(names) => Some(json::to_value(names)),
            Skills::All(_) => None,
        }));
        put("promptSuggestions", o.prompt_suggestions.map(Value::from));
        put("agentProgressSummaries", o.agent_progress_summaries.map(Value::from));
        put("forwardSubagentText", o.forward_subagent_text.map(Value::from));
        put("supportedDialogKinds", o.supported_dialog_kinds.clone().map(Value::from));
        put("perTaskStopAffordance", o.per_task_stop_affordance.map(Value::from));
        let plugins = o.plugins.as_ref().filter(|p| !p.is_empty() && o.plugin_delivery == Some(PluginDelivery::Initialize));
        put("plugins", plugins.map(json::to_value));
        Self { hooks, rest }
    }
    pub fn request(&self, servers: &Bridges) -> Value {
        let mut all = Map::from_iter([("subtype".to_string(), Value::from("initialize"))]);
        if let Some(hooks) = &self.hooks {
            all.insert("hooks".into(), hooks.clone());
        }
        if !servers.is_empty() {
            all.insert("sdkMcpServers".into(), servers.names().into());
        }
        let timeouts: Map<String, Value> = servers.timeouts().into_iter().map(|(name, t)| (name, serde_json::json!({ "timeout": t }))).collect();
        if !timeouts.is_empty() {
            all.insert("sdkMcpServerConfigs".into(), timeouts.into());
        }
        all.extend(self.rest.clone());
        all.into()
    }
}
