//! Port of apps/daemon/src/mcp/tools/desktop-preview.ts
//!
//! The approval card of `control_desktop` (unified MCP design 2026-10-15 §7.1: "desktop open/launch: command, cwd, env keys"; values
//! too, per final review F2). Pure: built from the frozen arguments and the desktop as `/api/desktops` lists it. Every env value is
//! shown in full beside its key (the agent wrote them, so masking would hide nothing from it and everything from the user), and a key
//! that changes which code runs (loader paths, the search path, runtime preloads, shell startup files, git's ssh/exec hooks) is named
//! in a warning, because it can make the command run something else.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{ApprovalPreviewSection, DesktopAppSummary, DesktopSize, DesktopSummary, DesktopWindow};
use orq_mcp_catalog_1::mcp::catalog::contract::ApprovalPreview;

/// The agent's display name for card titles ("An agent" for external callers, who never see a card).
pub fn agent_label(agent_id: Option<&str>) -> String {
    match agent_id {
        None | Some("") => "An agent".into(),
        Some("claude") => "Claude".into(),
        Some("codex") => "Codex".into(),
        Some("grok") => "Grok".into(),
        Some("opencode") => "OpenCode".into(),
        Some(other) => other.into(),
    }
}

/// Environment keys that change which code runs: dynamic-loader paths and preloads, the search path, language runtime preloads and
/// module paths, shell startup files, git's ssh/exec/config hooks, and GUI toolkit / graphics driver plugin paths (a desktop runs GUI
/// apps).
#[rustfmt::skip]
const LOADER_KEYS: &[&str] = &[
    "PATH",
    // Shells: files sourced or commands run at startup / every prompt.
    "BASH_ENV", "ENV", "ZDOTDIR", "PROMPT_COMMAND", "SHELLOPTS", "BASHOPTS", "IFS",
    // Node / Electron.
    "NODE_OPTIONS", "NODE_PATH", "ELECTRON_RUN_AS_NODE",
    // Python, Perl, Ruby.
    "PYTHONPATH", "PYTHONSTARTUP", "PYTHONHOME", "PYTHONUSERBASE", "PERL5LIB", "PERLLIB", "PERL5OPT", "RUBYOPT", "RUBYLIB",
    // JVM, .NET.
    "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "CLASSPATH", "DOTNET_STARTUP_HOOKS", "DOTNET_ADDITIONAL_DEPS",
    // git: commands it runs and config it reads.
    "GIT_SSH", "GIT_SSH_COMMAND", "GIT_EXEC_PATH", "GIT_ASKPASS", "SSH_ASKPASS", "GIT_EDITOR", "GIT_PAGER", "GIT_EXTERNAL_DIFF",
    "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_TEMPLATE_DIR",
    // Programs other programs start.
    "EDITOR", "VISUAL", "PAGER", "BROWSER", "LESSOPEN", "LESSCLOSE",
    // GUI toolkits and graphics drivers: plugins loaded into every app.
    "GTK_MODULES", "GTK3_MODULES", "GTK_PATH", "QT_PLUGIN_PATH", "QT_QPA_PLATFORM_PLUGIN_PATH", "LIBGL_DRIVERS_PATH",
    "VK_ICD_FILENAMES", "VK_DRIVER_FILES", "VK_LAYER_PATH", "VK_ADD_LAYER_PATH", "VK_INSTANCE_LAYERS", "__EGL_VENDOR_LIBRARY_FILENAMES",
    "GCONV_PATH",
];
/// Key prefixes with the same effect: the dynamic loaders, git's numbered config entries, .NET/CLR profilers.
const LOADER_PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_", "CORECLR_", "COR_PROFILER"];

/// Whether setting `key` can change which program, library or startup code a command runs.
pub fn is_loader_env_key(key: &str) -> bool {
    LOADER_KEYS.contains(&key) || LOADER_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

rt::string_enum! {
    /// [`DesktopPreviewInput::action`]: `control_desktop`'s actions.
    #[derive(Default)]
    pub enum DesktopPreviewAction {
        #[default]
        Open = "open",
        LaunchApp = "launch_app",
        StopApp = "stop_app",
        CloseWindow = "close_window",
        Close = "close",
    }
}

/// [`DesktopPreviewInput::desktop`]: what the card reads of a [`DesktopSummary`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopPreviewTarget {
    pub id: String,
    pub title: String,
    pub apps: Vec<DesktopAppSummary>,
    pub windows: Vec<DesktopWindow>,
}

impl From<&DesktopSummary> for DesktopPreviewTarget {
    fn from(desktop: &DesktopSummary) -> Self {
        Self { id: desktop.id.clone(), title: desktop.title.clone(), apps: desktop.apps.clone(), windows: desktop.windows.clone() }
    }
}

/// One `control_desktop` call, as [`desktop_preview`] reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopPreviewInput {
    pub action: DesktopPreviewAction,
    pub agent_id: Option<String>,
    /// `ws/p` of the project the desktop is (or opens) in.
    pub project_label: String,
    /// The desktop acted on (every action but `open`).
    pub desktop: Option<DesktopPreviewTarget>,
    pub title: Option<String>,
    pub size: Option<DesktopSize>,
    pub render_threads: Option<i64>,
    pub command: Option<String>,
    /// The working directory as it will be used (absolute), when given.
    pub cwd: Option<String>,
    pub env: Option<IndexMap<String, String>>,
    pub app_id: Option<String>,
    pub window_id: Option<String>,
    pub force: Option<bool>,
}

fn launch_sections(input: &DesktopPreviewInput) -> Vec<ApprovalPreviewSection> {
    todo!()
}

/// The card's content for one `control_desktop` call.
pub fn desktop_preview(input: &DesktopPreviewInput) -> ApprovalPreview {
    todo!()
}
