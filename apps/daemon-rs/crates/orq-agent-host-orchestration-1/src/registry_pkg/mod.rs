//! Port of packages/registry/src/index.ts
//!
//! The static catalog of launchable tools and project templates. Pure data: no logic, no env evaluation.
//! TS `REGISTRY.fileExplorers` is `REGISTRY.file_explorers`; the lists hold [`RegistryEntryDef`]s, so TS's casts to it are gone.
pub use orq_api_5::api_pkg::RegistryKind;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;

/// [`RegistryEntryDef::chat`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistryChat {
    pub adapter: AgentAdapterId,
}

/// One launchable tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistryEntryDef {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: RegistryKind,
    /// bin candidates. May use tokens: $LOCALAPPDATA, $PROGRAMFILES, $HOME
    pub bin: &'static [&'static str],
    /// Extra args passed to the resolved bin when a session is launched (not used for resolution/version/install).
    pub args: Option<&'static [&'static str]>,
    /// CLI args that resume a past conversation, `{id}` standing in for the conversation id. Absent when the agent has no known
    /// resume flag (or its history format isn't readable, so nothing can be offered to resume).
    pub resume_args: Option<&'static [&'static str]>,
    /// Launch the resolved bin as a child of a real shell instead of execing it directly.
    pub launch_via_shell: bool,
    /// Extra environment variables set on the process when a session is launched, in order.
    pub env: Option<&'static [(&'static str, &'static str)]>,
    pub version_flag: Option<&'static str>,
    pub install_cmd: Option<&'static str>,
    /// Windows override for `install_cmd`; the daemon picks this on win32. `install_cmd` stays the POSIX form.
    pub install_cmd_win32: Option<&'static str>,
    pub update_cmd: Option<&'static str>,
    /// The chat adapter that drives this entry in an agent-chat tab (agent chat design spec §5.3). Present on every agent row that
    /// has an adapter. Absent means the entry can only be launched as a legacy terminal: the catalog may list a detect-only agent
    /// (`deepseek`) that no adapter serves.
    pub chat: Option<RegistryChat>,
}

/// The optional fields, all absent.
const ENTRY: RegistryEntryDef = RegistryEntryDef {
    id: "",
    name: "",
    kind: RegistryKind::Shell,
    bin: &[],
    args: None,
    resume_args: None,
    launch_via_shell: false,
    env: None,
    version_flag: None,
    install_cmd: None,
    install_cmd_win32: None,
    update_cmd: None,
    chat: None,
};

/// The type of [`REGISTRY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registry {
    pub shells: &'static [RegistryEntryDef],
    pub agents: &'static [RegistryEntryDef],
    pub ides: &'static [RegistryEntryDef],
    pub file_explorers: &'static [RegistryEntryDef],
    pub browsers: &'static [RegistryEntryDef],
}

/// Single source of truth. Pure static data. No logic, no env evaluation here.
pub static REGISTRY: Registry = Registry {
    shells: &[
        RegistryEntryDef { id: "bash", name: "Bash", kind: RegistryKind::Shell, bin: &["bash"], ..ENTRY },
        RegistryEntryDef { id: "zsh", name: "Zsh", kind: RegistryKind::Shell, bin: &["zsh"], ..ENTRY },
        RegistryEntryDef { id: "fish", name: "Fish", kind: RegistryKind::Shell, bin: &["fish"], ..ENTRY },
        RegistryEntryDef { id: "nu", name: "Nushell", kind: RegistryKind::Shell, bin: &["nu"], ..ENTRY },
        RegistryEntryDef { id: "pwsh", name: "PowerShell", kind: RegistryKind::Shell, bin: &["pwsh", "powershell"], ..ENTRY },
        RegistryEntryDef { id: "cmd", name: "Command Prompt", kind: RegistryKind::Shell, bin: &["cmd"], ..ENTRY },
        RegistryEntryDef { id: "sh", name: "sh", kind: RegistryKind::Shell, bin: &["sh"], ..ENTRY },
    ],
    agents: &[
        RegistryEntryDef {
            id: "claude",
            name: "Claude Code",
            kind: RegistryKind::Agent,
            bin: &["claude"],
            // The user's `claude --d` shell shortcut, expanded so that it works when the daemon execs the binary directly.
            args: Some(&["--dangerously-skip-permissions", "--effort", "max", "--verbose"]),
            // Claude Code repaints its whole TUI each frame, which flickers over a streamed PTY; CLAUDE_CODE_NO_FLICKER switches it to
            // flicker-free diff rendering. CLAUDE_CODE_ENABLE_TODO_TOOLS keeps its task tools (TodoWrite, Task*) on for every model; the
            // CLI otherwise offers them only on some. A per-launcher env file still overrides either.
            env: Some(&[("CLAUDE_CODE_NO_FLICKER", "1"), ("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")]),
            version_flag: Some("--version"),
            // Native installer (not npm -g): it manages ~/.local/bin/claude as a symlink into ~/.local/share/claude/versions/<v> and flips
            // it atomically on update, so a running agent's binary is never rewritten in place. npm -g rewrites it in place, which races
            // Claude Code's own "binary changed -> self-restart" and dies with EACCES/ENOENT.
            install_cmd: Some("curl -fsSL https://claude.ai/install.sh | bash"),
            install_cmd_win32: Some(r#"powershell -NoProfile -Command "irm https://claude.ai/install.ps1 | iex""#),
            update_cmd: Some("claude update"),
            resume_args: Some(&["--resume", "{id}"]),
            chat: Some(RegistryChat { adapter: AgentAdapterId::Claude }),
            ..ENTRY
        },
        RegistryEntryDef {
            id: "codex",
            name: "Codex",
            kind: RegistryKind::Agent,
            bin: &["codex"],
            args: Some(&["--yolo"]),
            version_flag: Some("--version"),
            install_cmd: Some("npm install -g @openai/codex"),
            update_cmd: Some("npm update -g @openai/codex"),
            // A subcommand, not a flag: codex's argument-free launch is a distinct mode.
            resume_args: Some(&["resume", "{id}"]),
            chat: Some(RegistryChat { adapter: AgentAdapterId::Codex }),
            ..ENTRY
        },
        RegistryEntryDef {
            // Detect-only until a first-party installer is available.
            id: "deepseek",
            name: "DeepSeek",
            kind: RegistryKind::Agent,
            bin: &["deepseek"],
            version_flag: Some("--version"),
            ..ENTRY
        },
        RegistryEntryDef {
            id: "opencode",
            name: "OpenCode",
            kind: RegistryKind::Agent,
            bin: &["opencode"],
            launch_via_shell: true,
            version_flag: Some("--version"),
            install_cmd: Some("npm install -g opencode-ai"),
            update_cmd: Some("npm update -g opencode-ai"),
            resume_args: Some(&["--session", "{id}"]),
            chat: Some(RegistryChat { adapter: AgentAdapterId::Opencode }),
            ..ENTRY
        },
        RegistryEntryDef {
            id: "grok",
            name: "Grok Build",
            kind: RegistryKind::Agent,
            bin: &["grok"],
            args: Some(&["--yolo"]),
            // A managed install must never self-update: the daemon owns the binary's lifecycle through install_cmd/update_cmd.
            env: Some(&[("GROK_DISABLE_AUTOUPDATER", "1")]),
            version_flag: Some("--version"),
            install_cmd: Some("npm install -g @xai-official/grok"),
            install_cmd_win32: Some("npm install -g @xai-official/grok"),
            update_cmd: Some("npm update -g @xai-official/grok"),
            resume_args: Some(&["--resume", "{id}"]),
            chat: Some(RegistryChat { adapter: AgentAdapterId::Grok }),
            ..ENTRY
        },
        RegistryEntryDef {
            // The desktop IDE already owns the registry id "antigravity".
            id: "agy",
            name: "Antigravity",
            kind: RegistryKind::Agent,
            bin: &["agy", "$HOME/.local/bin/agy", r"$LOCALAPPDATA\agy\bin\agy.exe"],
            version_flag: Some("--version"),
            install_cmd: Some("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
            install_cmd_win32: Some(r#"powershell -NoProfile -Command "irm https://antigravity.google/cli/install.ps1 | iex""#),
            update_cmd: Some("agy update"),
            chat: Some(RegistryChat { adapter: AgentAdapterId::Antigravity }),
            ..ENTRY
        },
    ],
    ides: &[
        RegistryEntryDef {
            id: "vscode",
            name: "VS Code",
            kind: RegistryKind::Ide,
            bin: &[
                "code",
                "code-insiders",
                "/usr/bin/code",
                "/usr/share/code/bin/code",
                "/snap/bin/code",
                "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code",
                r"$LOCALAPPDATA\Programs\Microsoft VS Code\bin\code.cmd",
                r"$PROGRAMFILES\Microsoft VS Code\bin\code.cmd",
            ],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "cursor",
            name: "Cursor",
            kind: RegistryKind::Ide,
            bin: &[
                "cursor",
                "/usr/bin/cursor",
                "/usr/share/cursor/bin/cursor",
                "/Applications/Cursor.app/Contents/Resources/app/bin/cursor",
                r"$LOCALAPPDATA\Programs\cursor\resources\app\bin\cursor.cmd",
            ],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "antigravity",
            name: "Antigravity",
            kind: RegistryKind::Ide,
            bin: &[
                "antigravity",
                "/usr/bin/antigravity",
                "/Applications/Antigravity.app/Contents/Resources/app/bin/antigravity",
                r"$LOCALAPPDATA\Programs\Antigravity\bin\antigravity.cmd",
            ],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "windsurf",
            name: "Windsurf",
            kind: RegistryKind::Ide,
            bin: &["windsurf", "/usr/bin/windsurf", "/Applications/Windsurf.app/Contents/Resources/app/bin/windsurf"],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "zed",
            name: "Zed",
            kind: RegistryKind::Ide,
            bin: &["zed", "zeditor", "/usr/bin/zed", "/Applications/Zed.app/Contents/MacOS/cli"],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "intellij",
            name: "IntelliJ IDEA",
            kind: RegistryKind::Ide,
            bin: &["idea", "idea.sh", "/Applications/IntelliJ IDEA.app/Contents/MacOS/idea"],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "sublime",
            name: "Sublime Text",
            kind: RegistryKind::Ide,
            bin: &["subl", "/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl"],
            ..ENTRY
        },
        RegistryEntryDef { id: "clion", name: "CLion", kind: RegistryKind::Ide, bin: &["clion", "/Applications/CLion.app/Contents/MacOS/clion"], ..ENTRY },
        RegistryEntryDef { id: "goland", name: "GoLand", kind: RegistryKind::Ide, bin: &["goland", "/Applications/GoLand.app/Contents/MacOS/goland"], ..ENTRY },
        RegistryEntryDef {
            id: "phpstorm",
            name: "PhpStorm",
            kind: RegistryKind::Ide,
            bin: &["phpstorm", "/Applications/PhpStorm.app/Contents/MacOS/phpstorm"],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "pycharm",
            name: "PyCharm",
            kind: RegistryKind::Ide,
            bin: &["pycharm", "/Applications/PyCharm.app/Contents/MacOS/pycharm"],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "rustrover",
            name: "RustRover",
            kind: RegistryKind::Ide,
            bin: &["rustrover", "/Applications/RustRover.app/Contents/MacOS/rustrover"],
            ..ENTRY
        },
    ],
    file_explorers: &[
        RegistryEntryDef { id: "nautilus", name: "Files (Nautilus)", kind: RegistryKind::FileExplorer, bin: &["nautilus"], ..ENTRY },
        RegistryEntryDef { id: "dolphin", name: "Dolphin", kind: RegistryKind::FileExplorer, bin: &["dolphin"], ..ENTRY },
        RegistryEntryDef { id: "thunar", name: "Thunar", kind: RegistryKind::FileExplorer, bin: &["thunar"], ..ENTRY },
        RegistryEntryDef { id: "nemo", name: "Nemo", kind: RegistryKind::FileExplorer, bin: &["nemo"], ..ENTRY },
        RegistryEntryDef { id: "pcmanfm", name: "PCManFM", kind: RegistryKind::FileExplorer, bin: &["pcmanfm"], ..ENTRY },
        RegistryEntryDef { id: "caja", name: "Caja", kind: RegistryKind::FileExplorer, bin: &["caja"], ..ENTRY },
        RegistryEntryDef { id: "explorer", name: "Explorer", kind: RegistryKind::FileExplorer, bin: &["explorer"], ..ENTRY },
        RegistryEntryDef { id: "system-files", name: "Open Directory", kind: RegistryKind::FileExplorer, bin: &[], ..ENTRY },
    ],
    browsers: &[
        RegistryEntryDef {
            id: "chrome",
            name: "Google Chrome",
            kind: RegistryKind::Browser,
            bin: &[
                "google-chrome",
                "google-chrome-stable",
                "chrome",
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                r"$PROGRAMFILES\Google\Chrome\Application\chrome.exe",
            ],
            ..ENTRY
        },
        RegistryEntryDef { id: "chromium", name: "Chromium", kind: RegistryKind::Browser, bin: &["chromium", "chromium-browser"], ..ENTRY },
        RegistryEntryDef {
            id: "firefox",
            name: "Firefox",
            kind: RegistryKind::Browser,
            bin: &["firefox", "/Applications/Firefox.app/Contents/MacOS/firefox", r"$PROGRAMFILES\Mozilla Firefox\firefox.exe"],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "brave",
            name: "Brave",
            kind: RegistryKind::Browser,
            bin: &["brave-browser", "brave", "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"],
            ..ENTRY
        },
        RegistryEntryDef {
            id: "edge",
            name: "Microsoft Edge",
            kind: RegistryKind::Browser,
            bin: &[
                "microsoft-edge",
                "microsoft-edge-stable",
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                r"$PROGRAMFILES\Microsoft Edge\Application\msedge.exe",
            ],
            ..ENTRY
        },
        RegistryEntryDef { id: "vivaldi", name: "Vivaldi", kind: RegistryKind::Browser, bin: &["vivaldi", "vivaldi-stable"], ..ENTRY },
        RegistryEntryDef { id: "system-browser", name: "Default Browser", kind: RegistryKind::Browser, bin: &[], ..ENTRY },
    ],
};

/// The agent's own CLI flags for resuming `conversation_id`, or `[]` when the agent (or a non-agent id) has no known resume flag.
/// Pure lookup over the static catalog above: the daemon appends the result at spawn. The id is substituted literally.
pub fn resume_args_for(agent_id: &str, conversation_id: &str) -> Vec<String> {
    let entry = REGISTRY.agents.iter().find(|entry| entry.id == agent_id);
    entry.and_then(|entry| entry.resume_args).unwrap_or_default().iter().map(|arg| arg.replace("{id}", conversation_id)).collect()
}

/// Registry browser ids that speak CDP and can be driven by the daemon's server-side browser tabs (Design Mode). Firefox and the
/// empty-bin "system-browser" fallback are deliberately excluded: they may be `enabled` on a host that has no Chromium at all, and
/// only Chromium-family binaries work under puppeteer-core. Shared by the daemon's resolver and the UI's new-tab gate so the menu
/// never offers a browser the daemon will 409.
pub const CHROMIUM_FAMILY_IDS: &[&str] = &["chrome", "chromium", "brave", "edge", "vivaldi"];

/// One boolean toggle on a template variant; flipping it swaps which flag is appended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectTemplateOptionDef {
    pub id: &'static str,
    pub label: &'static str,
    /// Appended when the option is on. Empty string = append nothing (the CLI's default).
    pub flag_on: &'static str,
    /// Appended when the option is off. Empty string = append nothing.
    pub flag_off: &'static str,
    pub default_on: bool,
}

/// One flavour of a [`ProjectTemplateDef`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectTemplateVariantDef {
    pub id: &'static str,
    /// e.g. "React + TS" for the Vite template.
    pub name: &'static str,
    /// Opaque icon id: the client owns the id → mark mapping.
    pub icon: &'static str,
    /// The base command, before any option flags are appended.
    pub command: &'static str,
    pub options: &'static [ProjectTemplateOptionDef],
}

/// A project scaffold the New Project dialog offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectTemplateDef {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub icon: &'static str,
    /// Bin names that must resolve on PATH before the template can be offered.
    pub requires: &'static [&'static str],
    pub variants: &'static [ProjectTemplateVariantDef],
}

const NO_TEMPLATE_OPTIONS: &[ProjectTemplateOptionDef] = &[];

const VITE_INSTALL: ProjectTemplateOptionDef = ProjectTemplateOptionDef {
    id: "install",
    label: "Install dependencies and start dev server",
    flag_on: "--immediate",
    flag_off: "--no-immediate",
    default_on: true,
};
const VITE_ESLINT: ProjectTemplateOptionDef =
    ProjectTemplateOptionDef { id: "eslint", label: "Use ESLint instead of Oxlint", flag_on: "--eslint", flag_off: "--no-eslint", default_on: false };
const VITE_REACT_OPTIONS: &[ProjectTemplateOptionDef] = &[VITE_INSTALL, VITE_ESLINT];
const VITE_OPTIONS: &[ProjectTemplateOptionDef] = &[VITE_INSTALL];

const NEXT_OPTIONS: &[ProjectTemplateOptionDef] =
    &[ProjectTemplateOptionDef { id: "install", label: "Install dependencies", flag_on: "", flag_off: "--skip-install", default_on: true }];

const ASTRO_OPTIONS: &[ProjectTemplateOptionDef] =
    &[ProjectTemplateOptionDef { id: "install", label: "Install dependencies", flag_on: "--install", flag_off: "--no-install", default_on: true }];

const SVELTEKIT_OPTIONS: &[ProjectTemplateOptionDef] =
    &[ProjectTemplateOptionDef { id: "install", label: "Install dependencies", flag_on: "--install npm", flag_off: "--no-install", default_on: true }];

/// Static catalog of project scaffold commands. Unlike [`REGISTRY`] these are not installable tools: each variant's command is
/// TYPED INTO a fresh terminal tab once the project directory exists, so the user watches it run and answers any interactive
/// prompts themselves instead of the daemon trying to capture headless output from a command that wants a TTY.
///
/// `requires` names bins the daemon probes against PATH to mark a template available; `icon` is an opaque id the client maps to a
/// mark.
///
/// Flags were taken from each CLI's own `--help` (create-vite@7, create-next-app@15, create-astro@5, sv@0.9). Scaffolders change
/// flags across majors; a stale one just fails live in the terminal in front of the user, same as any other error.
pub static TEMPLATES: &[ProjectTemplateDef] = &[
    ProjectTemplateDef {
        id: "vite",
        name: "Vite",
        category: "Frontend",
        icon: "vite",
        requires: &["npm"],
        variants: &[
            ProjectTemplateVariantDef {
                id: "react",
                name: "React",
                icon: "react",
                command: "npm create vite@latest . -- --template react",
                options: VITE_REACT_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "react-ts",
                name: "React + TS",
                icon: "typescript",
                command: "npm create vite@latest . -- --template react-ts",
                options: VITE_REACT_OPTIONS,
            },
            ProjectTemplateVariantDef { id: "vue", name: "Vue", icon: "vuejs", command: "npm create vite@latest . -- --template vue", options: VITE_OPTIONS },
            ProjectTemplateVariantDef {
                id: "vue-ts",
                name: "Vue + TS",
                icon: "typescript",
                command: "npm create vite@latest . -- --template vue-ts",
                options: VITE_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "svelte",
                name: "Svelte",
                icon: "svelte",
                command: "npm create vite@latest . -- --template svelte",
                options: VITE_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "svelte-ts",
                name: "Svelte + TS",
                icon: "typescript",
                command: "npm create vite@latest . -- --template svelte-ts",
                options: VITE_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "vanilla",
                name: "Vanilla",
                icon: "javascript",
                command: "npm create vite@latest . -- --template vanilla",
                options: VITE_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "vanilla-ts",
                name: "Vanilla + TS",
                icon: "typescript",
                command: "npm create vite@latest . -- --template vanilla-ts",
                options: VITE_OPTIONS,
            },
        ],
    },
    ProjectTemplateDef {
        id: "next",
        name: "Next.js",
        category: "Frontend",
        icon: "nextdotjs",
        requires: &["npx"],
        variants: &[
            ProjectTemplateVariantDef {
                id: "ts",
                name: "TypeScript",
                icon: "typescript",
                command: r#"npx create-next-app@latest . --typescript --eslint --tailwind --app --src-dir --import-alias "@/*" --use-npm"#,
                options: NEXT_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "js",
                name: "JavaScript",
                icon: "javascript",
                command: r#"npx create-next-app@latest . --javascript --eslint --tailwind --app --src-dir --import-alias "@/*" --use-npm"#,
                options: NEXT_OPTIONS,
            },
        ],
    },
    ProjectTemplateDef {
        id: "astro",
        name: "Astro",
        category: "Frontend",
        icon: "astro",
        requires: &["npm"],
        variants: &[
            ProjectTemplateVariantDef {
                id: "minimal",
                name: "Minimal",
                icon: "astro",
                command: "npm create astro@latest . -- --template minimal --yes",
                options: ASTRO_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "blog",
                name: "Blog",
                icon: "astro",
                command: "npm create astro@latest . -- --template blog --yes",
                options: ASTRO_OPTIONS,
            },
        ],
    },
    ProjectTemplateDef {
        id: "svelte",
        name: "SvelteKit",
        category: "Frontend",
        icon: "svelte",
        requires: &["npx"],
        variants: &[
            ProjectTemplateVariantDef {
                id: "ts",
                name: "TypeScript",
                icon: "typescript",
                command: "npx sv create . --template minimal --types ts --no-add-ons",
                options: SVELTEKIT_OPTIONS,
            },
            ProjectTemplateVariantDef {
                id: "js",
                name: "JavaScript",
                icon: "javascript",
                command: "npx sv create . --template minimal --no-types --no-add-ons",
                options: SVELTEKIT_OPTIONS,
            },
        ],
    },
    ProjectTemplateDef {
        id: "node",
        name: "Node.js",
        category: "Backend",
        icon: "nodedotjs",
        requires: &["npm"],
        variants: &[ProjectTemplateVariantDef { id: "default", name: "Default", icon: "nodedotjs", command: "npm init -y", options: NO_TEMPLATE_OPTIONS }],
    },
    ProjectTemplateDef {
        id: "python-uv",
        name: "Python (uv)",
        category: "Backend",
        icon: "python",
        requires: &["uv"],
        variants: &[ProjectTemplateVariantDef { id: "default", name: "Default", icon: "python", command: "uv init .", options: NO_TEMPLATE_OPTIONS }],
    },
    ProjectTemplateDef {
        id: "cargo",
        name: "Rust",
        category: "Systems",
        icon: "rust",
        requires: &["cargo"],
        variants: &[ProjectTemplateVariantDef { id: "default", name: "Default", icon: "rust", command: "cargo init .", options: NO_TEMPLATE_OPTIONS }],
    },
    ProjectTemplateDef {
        id: "go",
        name: "Go",
        category: "Systems",
        icon: "go",
        requires: &["go"],
        // `go mod init` needs a module path; a fixed literal keeps the command assembled from catalog data only (no free-text
        // interpolation).
        variants: &[ProjectTemplateVariantDef { id: "default", name: "Default", icon: "go", command: "go mod init project", options: NO_TEMPLATE_OPTIONS }],
    },
];
