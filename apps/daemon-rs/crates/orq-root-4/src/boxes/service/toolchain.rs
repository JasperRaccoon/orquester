//! Port of apps/daemon/src/boxes/service/toolchain.ts
//!
//! The `toolchain` setup step's plan: a devcontainer when the repo has one and Docker works in the box; otherwise mise
//! for the version files it finds, corepack for `packageManager`, then each lockfile's install command. Pure: the step reads the
//! files and runs the commands. Every command is a POSIX shell script run in the project directory; Windows boxes get no plan.
use indexmap::{IndexMap, IndexSet};
use orq_root_1::shell_quote::sh_quote;
use orq_api_5::api_pkg::BoxOs;
use rt::{json, num, re, str16};

/// One of [`TOOLCHAIN_PROBE_FILES`].
pub type ToolchainProbeFile = &'static str;

/// Files the planner looks at, relative to the project root.
pub const TOOLCHAIN_PROBE_FILES: &[ToolchainProbeFile] = &[
    ".devcontainer/devcontainer.json",
    ".devcontainer.json",
    "mise.toml",
    ".mise.toml",
    ".tool-versions",
    ".nvmrc",
    ".node-version",
    ".python-version",
    ".ruby-version",
    ".java-version",
    "go.mod",
    "rust-toolchain.toml",
    "rust-toolchain",
    "package.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "package-lock.json",
    "bun.lock",
    "bun.lockb",
    "uv.lock",
    "poetry.lock",
    "requirements.txt",
    "Cargo.toml",
    "Cargo.lock",
];

/// Small files whose content the planner reads (the rest only need to exist).
pub const TOOLCHAIN_READ_FILES: &[ToolchainProbeFile] = &[
    ".nvmrc",
    ".node-version",
    ".python-version",
    ".ruby-version",
    ".java-version",
    "go.mod",
    "rust-toolchain.toml",
    "rust-toolchain",
    "package.json",
];

/// One command of a [`ToolchainPlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolchainCommand {
    pub label: String,
    pub script: String,
}

rt::string_enum! {
    /// [`ToolchainPlan::mode`].
    pub enum ToolchainPlanMode { Devcontainer = "devcontainer", Native = "native", None = "none", Unsupported = "unsupported" }
}

/// What the `toolchain` step does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolchainPlan {
    pub mode: ToolchainPlanMode,
    pub commands: Vec<ToolchainCommand>,
    /// Log lines about what was found or ignored.
    pub notes: Vec<String>,
}

/// What [`plan_toolchain`] plans from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolchainInput {
    pub os: BoxOs,
    pub docker: bool,
    pub project_dir: String,
    /// Probe files that exist.
    pub present: IndexSet<String>,
    /// Content of the present files in [`TOOLCHAIN_READ_FILES`].
    pub contents: IndexMap<String, String>,
}

/// Where mise puts itself and its shims, and npm's and corepack's global commands; prepended to PATH in every command.
const PATH_PREAMBLE: &str = r#"export PATH="$HOME/.local/bin:$HOME/.local/share/mise/shims:$HOME/.npm-global/bin:$PATH" MISE_YES=1"#;
const ENSURE_MISE: &str = "command -v mise >/dev/null 2>&1 || curl -fsSL https://mise.run | sh";
const SHIMS_MARKER: &str = "# orquester: mise shims";
const SHIMS_LINE: &str = r#"export PATH="$HOME/.local/share/mise/shims:$PATH" # orquester: mise shims"#;
const NPM_GLOBAL_MARKER: &str = "# orquester: npm global bin";
/// Where the box's agent CLI installs put npm's global packages (`ensureBoxAgentCli`).
const NPM_GLOBAL_LINE: &str = r#"export PATH="$HOME/.npm-global/bin:$PATH" # orquester: npm global bin"#;

/// Node.js's LTS lines by codename, as version files name them (nvm's `lts/iron`, fnm's `lts-iron`).
const NODE_LTS_MAJORS: &[(&str, &str)] = &[
    ("argon", "4"),
    ("boron", "6"),
    ("carbon", "8"),
    ("dubnium", "10"),
    ("erbium", "12"),
    ("fermium", "14"),
    ("gallium", "16"),
    ("hydrogen", "18"),
    ("iron", "20"),
    ("jod", "22"),
    ("krypton", "24"),
    ("lithium", "26"),
];

fn script<S: Into<String>>(lines: impl IntoIterator<Item = S>) -> String {
    let lines: Vec<String> = std::iter::once(PATH_PREAMBLE.to_owned()).chain(lines.into_iter().map(Into::into)).collect();
    lines.join("\n")
}

/// Append `line` to the login and interactive shell profiles that lack its marker: terminals opened later get it.
fn persist_line(marker: &str, line: &str) -> impl Iterator<Item = String> {
    let (marker, line) = (sh_quote(marker), sh_quote(line));
    ["~/.profile", "~/.bashrc", "~/.zshrc"]
        .into_iter()
        .map(move |file| format!("grep -qF {marker} {file} 2>/dev/null || printf '%s\\n' {line} >> {file}"))
}

/// `command -v <bin>` or install `<tool>` through mise.
fn ensure_tool(bin: &str, tool: &str) -> String {
    format!("command -v {bin} >/dev/null 2>&1 || {{ {ENSURE_MISE}; mise use -g {tool}; }}")
}

fn first_token(text: Option<&str>) -> Option<String> {
    for raw in re!(r"\r?\n").split(text?) {
        let line = re!(r"#.*$").replace(raw, "");
        let line = str16::trim(&line);
        if !line.is_empty() {
            return re!(r"\s+").split(line).first().map(|token| (*token).to_owned());
        }
    }
    None
}

fn node_version(text: Option<&str>) -> Option<String> {
    let token = first_token(text)?;
    if re!(r"^lts([/-](\*|latest))?$", "i").test(&token) {
        return Some("lts".into());
    }
    if let Some(line) = re!(r"^lts[/-]([a-z]+)$", "i").exec(&token).map(|found| found.str(1).to_lowercase()) {
        // `plan_toolchain` ignores a line this build does not know, with a note.
        let major = NODE_LTS_MAJORS.iter().find(|(codename, _)| *codename == line).map(|(_, major)| (*major).to_owned());
        return Some(major.unwrap_or_else(|| format!("lts/{line}")));
    }
    if token == "node" || token == "stable" || token == "latest" {
        return Some("latest".into());
    }
    Some(re!(r"^v", "i").replace(&token, ""))
}

/// corepack's pnpm and yarn in npm's global dir under the home, which needs no root and is on the PATH of every command here. corepack
/// itself comes from npm where Node.js does not bundle it (25 and later); `--force` replaces a pnpm or yarn installed there, as
/// `corepack enable` does.
fn corepack_script() -> String {
    let mut lines = vec![ensure_tool("node", "node@lts"), r#"mkdir -p "$HOME/.npm-global/bin""#.into()];
    lines.extend(persist_line(NPM_GLOBAL_MARKER, NPM_GLOBAL_LINE));
    lines.push(r#"corepack --version >/dev/null 2>&1 || npm install -g --force --prefix "$HOME/.npm-global" corepack"#.into());
    lines.push(r#"corepack enable --install-directory "$HOME/.npm-global/bin""#.into());
    script(lines)
}

fn go_version(text: Option<&str>) -> Option<String> {
    let text = text?;
    let toolchain = re!(r"^toolchain\s+go(\S+)", "m").exec(text);
    toolchain.or_else(|| re!(r"^go\s+(\d+(?:\.\d+){0,2})\s*$", "m").exec(text)).map(|m| m.str(1).to_owned())
}

fn rust_version(toml: Option<&str>, plain: Option<&str>) -> Option<String> {
    match toml {
        Some(toml) => re!(r#"^\s*channel\s*=\s*"([^"]+)""#, "m").exec(toml).map(|m| m.str(1).to_owned()),
        None => first_token(plain),
    }
}

/// Whether the package.json names a `packageManager`.
fn has_package_manager(text: Option<&str>) -> bool {
    text.and_then(|text| json::parse(text).ok()).is_some_and(|parsed| json::get_str(&parsed, &["packageManager"]).is_some_and(|v| !v.is_empty()))
}

/// Stops what runs through `sudo -n` with the script: a signal sent as the box's user does not reach what root's shell started (sudo
/// passes it to the shell alone), so on SIGTERM/SIGHUP root signals the whole process group, whose leader the script is. The shell runs
/// a trap only while it waits: what runs as root goes to the background, then `wait`.
pub const SUDO_STOP_TRAP: &str = r#"trap 'trap "" TERM HUP; sudo -n /bin/sh -c "kill -TERM -$$"; wait; exit 143' TERM HUP"#;

/// Sets `$SUDO` for the commands after it: empty as root; `as_root` (`sudo -n`, ended with the script) where that works; else the script
/// says `message` and exits. `as_root` hands its stdin over by itself: the shell gives a background command none.
fn sudo_or(message: &str, exit_code: i32) -> String {
    [
        r#"SUDO="""#,
        r#"if [ "$(id -u)" != 0 ]; then"#,
        &format!(
            "  if command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null; then SUDO=as_root; else echo '{message}'; exit {exit_code}; fi"
        ),
        r#"  as_root() { { sudo -n "$@" <&3 3<&- & } 3<&0; wait "$!"; }"#,
        &format!("  {SUDO_STOP_TRAP}"),
        "fi",
    ]
    .join("\n")
}

/// The names of what [`install_packages`] installs, per package manager.
struct PackageNames {
    apt: &'static str,
    rpm: &'static str,
    apk: &'static str,
    zypper: &'static str,
    pacman: &'static str,
}

/// Installs `packages` with the first package manager the box has; `otherwise` runs when it has none.
fn install_packages(packages: PackageNames, otherwise: &str) -> String {
    let PackageNames { apt, rpm, apk, zypper, pacman } = packages;
    let apt = format!("$SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y -q {apt}");
    [
        "if command -v apt-get >/dev/null 2>&1; then",
        &format!("  {apt} || {{ $SUDO apt-get update -q && {apt}; }}"),
        &format!("elif command -v dnf >/dev/null 2>&1; then $SUDO dnf install -y -q {rpm}"),
        &format!("elif command -v yum >/dev/null 2>&1; then $SUDO yum install -y -q {rpm}"),
        &format!("elif command -v apk >/dev/null 2>&1; then $SUDO apk add --no-cache {apk}"),
        &format!("elif command -v zypper >/dev/null 2>&1; then $SUDO zypper --non-interactive install {zypper}"),
        &format!("elif command -v pacman >/dev/null 2>&1; then $SUDO pacman -S --noconfirm --needed {pacman}"),
        &format!("else {otherwise}; fi"),
    ]
    .join("\n")
}

/// Install bubblewrap (Codex's Linux sandbox) where it is missing: as root or through passwordless sudo, with whichever package
/// manager the box has. Exits 0 when it cannot (no root, no package manager: a container): the caller treats a failure as a note,
/// never a failed step.
pub fn bubblewrap_script() -> String {
    [
        "command -v bwrap >/dev/null 2>&1 && { echo 'bubblewrap is installed.'; exit 0; }",
        &sudo_or("No root access: skipped bubblewrap.", 0),
        &install_packages(
            PackageNames { apt: "bubblewrap", rpm: "bubblewrap", apk: "bubblewrap", zypper: "bubblewrap", pacman: "bubblewrap" },
            "echo 'No package manager: skipped bubblewrap.'",
        ),
    ]
    .join("\n")
}

/// The swap a box gets: as much as its memory, from 1 to 8 GiB.
pub fn box_swap_gi_b(mem_bytes: f64) -> i64 {
    num::round(mem_bytes / 1024f64.powi(3)).clamp(1.0, 8.0) as i64
}

/// The TS defaults of [`swap_script`]'s `path` and `fstab`.
pub const SWAP_PATH: &str = "/swapfile";
pub const SWAP_FSTAB: &str = "/etc/fstab";

/// Swap for a box that has none: cloud images ship without, so a test run that exhausts memory meets the OOM killer at once.
/// `size_gib` of swap at `path` (listed in `fstab` so it survives a reboot), as root or through passwordless sudo, and only when the
/// disk has three times that free. Exits 0 when it skips (swap already on, no root, too little disk); 1 when it failed. The TS
/// defaults are [`SWAP_PATH`] and [`SWAP_FSTAB`].
pub fn swap_script(size_gib: i64, path: &str, fstab: &str) -> String {
    let size = size_gib.max(1);
    [
        r#"[ -n "$(swapon --noheadings 2>/dev/null)" ] && { echo 'Swap is already on.'; exit 0; }"#.to_owned(),
        sudo_or("No root access: skipped adding swap.", 0),
        format!(r#"avail=$(df -Pk "$(dirname '{path}')" | awk 'NR==2{{print $4}}')"#),
        format!(
            r#"[ "${{avail:-0}}" -ge {} ] || {{ echo 'Less than {} GiB free on disk: skipped adding swap.'; exit 0; }}"#,
            size * 3 * 1024 * 1024,
            size * 3
        ),
        format!(
            "$SUDO fallocate -l {size}G '{path}' && $SUDO chmod 600 '{path}' && $SUDO mkswap '{path}' >/dev/null && $SUDO swapon '{path}' || {{ echo 'Adding swap failed.'; $SUDO rm -f '{path}'; exit 1; }}"
        ),
        format!("grep -q '^{path} ' '{fstab}' 2>/dev/null || echo '{path} none swap sw 0 0' | $SUDO tee -a '{fstab}' >/dev/null"),
        format!("echo 'Added {size} GiB of swap.'"),
    ]
    .join("\n")
}

/// Node.js 26's builds do not start without libatomic.so.1, which minimal images (Hetzner's Ubuntu) lack. Best effort, in a subshell
/// so its exits end only this part: an image may have it already, and a failed Node.js install says what it missed.
fn libatomic_install() -> String {
    [
        // The script outlives the subshell, whose own trap stops what runs as root.
        "trap 'exit 143' TERM HUP",
        "(",
        &sudo_or("No root access: skipped libatomic.", 0),
        &install_packages(
            PackageNames { apt: "--no-install-recommends libatomic1", rpm: "libatomic", apk: "libatomic", zypper: "libatomic1", pacman: "gcc-libs" },
            "echo 'No package manager: skipped libatomic.'",
        ),
        ")",
    ]
    .join("\n")
}

/// Options of [`node_script`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeScriptOptions {
    /// A Linux box whose system is Orquester's to change, not the owner's own machine.
    pub system_packages: bool,
}

/// Install Node.js LTS through mise where `node` or `npm` is missing, whatever the repo uses: the npm-installed agent CLIs (Codex,
/// Grok, OpenCode) and the `npx` MCP servers synced into the box need it. Puts mise's shims and npm's global bin dir on the PATH of
/// terminals opened later.
pub fn node_script(options: NodeScriptOptions) -> String {
    let mut lines =
        vec!["command -v node >/dev/null 2>&1 && command -v npm >/dev/null 2>&1 && { echo 'Node.js is installed.'; exit 0; }".to_owned()];
    if options.system_packages {
        lines.push(libatomic_install());
    }
    lines.extend(["echo 'Installing Node.js LTS with mise.'".to_owned(), ENSURE_MISE.into(), "mise use -g node@lts".into()]);
    lines.extend(persist_line(SHIMS_MARKER, SHIMS_LINE));
    lines.extend(persist_line(NPM_GLOBAL_MARKER, NPM_GLOBAL_LINE));
    lines.push("command -v node >/dev/null 2>&1 && command -v npm >/dev/null 2>&1".into());
    script(lines)
}

/// Install git and an SSH client (box clones go over SSH) where either is missing: as root or through passwordless sudo,
/// with whichever package manager the box has (minimal images such as Debian 12 ship neither). Exits 0 once both are on PATH, 1 when
/// they are missing and cannot be installed (the message says why).
pub fn git_client_script() -> String {
    [
        "command -v git >/dev/null 2>&1 && command -v ssh >/dev/null 2>&1 && exit 0",
        &sudo_or("git or ssh is missing and there is no root access to install them.", 1),
        "echo 'Installing git and the SSH client.'",
        &install_packages(
            PackageNames {
                apt: "--no-install-recommends git openssh-client",
                rpm: "git openssh-clients",
                apk: "git openssh-client",
                zypper: "git openssh-clients",
                pacman: "git openssh",
            },
            "echo 'git or ssh is missing and the box has no known package manager.'; exit 1",
        ),
        "command -v git >/dev/null 2>&1 && command -v ssh >/dev/null 2>&1 && exit 0",
        "echo 'Installing git and the SSH client failed.'",
        "exit 1",
    ]
    .join("\n")
}

/// The commands that prepare this project's toolchain.
pub fn plan_toolchain(input: &ToolchainInput) -> ToolchainPlan {
    let has = |file: ToolchainProbeFile| input.present.contains(file);
    let contents = |file: ToolchainProbeFile| input.contents.get(file).map(String::as_str);
    let command = |label: &str, script: String| ToolchainCommand { label: label.to_owned(), script };
    let mut notes: Vec<String> = Vec::new();
    if input.os == BoxOs::Win32 {
        let notes = vec!["Automatic toolchain setup is not available on Windows boxes.".into()];
        return ToolchainPlan { mode: ToolchainPlanMode::Unsupported, commands: vec![], notes };
    }

    let devcontainer = has(".devcontainer/devcontainer.json") || has(".devcontainer.json");
    if devcontainer && input.docker {
        let up = format!("npx -y @devcontainers/cli up --workspace-folder {}", sh_quote(&input.project_dir));
        return ToolchainPlan {
            mode: ToolchainPlanMode::Devcontainer,
            commands: vec![command("devcontainer up", script([ensure_tool("npx", "node@lts"), up]))],
            notes: vec!["Found a devcontainer and a working Docker: using the devcontainer.".into()],
        };
    }
    if devcontainer {
        notes.push("Found a devcontainer, but Docker does not work in this box: installing natively.".into());
    }

    let mut commands: Vec<ToolchainCommand> = Vec::new();
    // Tools mise installs globally in the box (a repo's own mise config is installed in place).
    let mut tools: Vec<String> = Vec::new();
    let ruby = first_token(contents(".ruby-version")).map(|token| re!(r"^ruby-").replace(&token, ""));
    let versions = [
        ("node", node_version(contents(".nvmrc").or(contents(".node-version"))), if has(".nvmrc") { ".nvmrc" } else { ".node-version" }),
        ("python", first_token(contents(".python-version")), ".python-version"),
        ("ruby", ruby, ".ruby-version"),
        ("java", first_token(contents(".java-version")), ".java-version"),
        ("go", go_version(contents("go.mod")), "go.mod"),
        ("rust", rust_version(contents("rust-toolchain.toml"), contents("rust-toolchain")), "rust-toolchain"),
    ];
    for (tool, version, file) in versions {
        let Some(version) = version else { continue };
        if !re!(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$").test(&version) {
            notes.push(format!("Ignored the version in {file}: it is not a plain version."));
            continue;
        }
        tools.push(format!("{tool}@{version}"));
    }
    let mise_config = has("mise.toml") || has(".mise.toml") || has(".tool-versions");

    if mise_config || !tools.is_empty() {
        // Terminals opened later find the tools too.
        let lines = std::iter::once(ENSURE_MISE.to_owned()).chain(persist_line(SHIMS_MARKER, SHIMS_LINE));
        commands.push(command("install mise", script(lines)));
    }
    if mise_config {
        commands.push(command("mise install", script(["mise trust", "mise install"])));
    }
    if !tools.is_empty() {
        let install = format!("mise use -g {}", tools.join(" "));
        commands.push(command(&install, script([install.clone()])));
    }

    if has_package_manager(contents("package.json")) || has("pnpm-lock.yaml") || has("yarn.lock") {
        commands.push(command("corepack enable", corepack_script()));
    }
    if has("pnpm-lock.yaml") {
        commands.push(command("pnpm install --frozen-lockfile", script(["pnpm install --frozen-lockfile"])));
    } else if has("yarn.lock") {
        commands.push(command("yarn install", script(["yarn install"])));
    } else if has("bun.lock") || has("bun.lockb") {
        let lines = [ensure_tool("bun", "bun@latest"), "bun install --frozen-lockfile".into()];
        commands.push(command("bun install --frozen-lockfile", script(lines)));
    } else if has("package-lock.json") {
        commands.push(command("npm ci", script([ensure_tool("npm", "node@lts"), "npm ci".into()])));
    } else if has("package.json") {
        notes.push("package.json has no lockfile: skipped the JavaScript install.".into());
    }

    if has("uv.lock") {
        commands.push(command("uv sync --frozen", script([ensure_tool("uv", "uv@latest"), "uv sync --frozen".into()])));
    } else if has("poetry.lock") {
        commands.push(command("poetry install", script([ensure_tool("poetry", "poetry@latest"), "poetry install --no-interaction".into()])));
    } else if has("requirements.txt") {
        let lines = [ensure_tool("python3", "python@3"), "python3 -m venv .venv".into(), ".venv/bin/pip install -r requirements.txt".into()];
        commands.push(command("pip install -r requirements.txt", script(lines)));
    }

    if has("Cargo.toml") || has("Cargo.lock") {
        commands.push(command("cargo fetch", script([ensure_tool("cargo", "rust@stable"), "cargo fetch".into()])));
    }
    if has("go.mod") {
        commands.push(command("go mod download", script([ensure_tool("go", "go@latest"), "go mod download".into()])));
    }

    let mode = if commands.is_empty() { ToolchainPlanMode::None } else { ToolchainPlanMode::Native };
    ToolchainPlan { mode, commands, notes }
}
