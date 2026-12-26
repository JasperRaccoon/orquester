//! Port of apps/daemon/src/boxes/service/toolchain.ts
//!
//! The `toolchain` setup step's plan (spec §8.2.6): a devcontainer when the repo has one and Docker works in the box; otherwise mise
//! for the version files it finds, corepack for `packageManager`, then each lockfile's install command. Pure: the step reads the
//! files and runs the commands. Every command is a POSIX shell script run in the project directory; Windows boxes get no plan.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::BoxOs;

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

/// Install bubblewrap (Codex's Linux sandbox) where it is missing: as root or through passwordless sudo, with whichever package
/// manager the box has. Exits 0 when it cannot (no root, no package manager: a container): the caller treats a failure as a note,
/// never a failed step.
pub fn bubblewrap_script() -> String {
    todo!()
}

/// The swap a box gets: as much as its memory, from 1 to 8 GiB.
pub fn box_swap_gi_b(mem_bytes: f64) -> i64 {
    todo!()
}

/// The TS defaults of [`swap_script`]'s `path` and `fstab`.
pub const SWAP_PATH: &str = "/swapfile";
pub const SWAP_FSTAB: &str = "/etc/fstab";

/// Swap for a box that has none: cloud images ship without, so a test run that exhausts memory meets the OOM killer at once.
/// `size_gib` of swap at `path` (listed in `fstab` so it survives a reboot), as root or through passwordless sudo, and only when the
/// disk has three times that free. Exits 0 when it skips (swap already on, no root, too little disk); 1 when it failed. The TS
/// defaults are [`SWAP_PATH`] and [`SWAP_FSTAB`].
pub fn swap_script(size_gib: i64, path: &str, fstab: &str) -> String {
    todo!()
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
    todo!()
}

/// Install git and an SSH client (box clones go over SSH, spec §7) where either is missing: as root or through passwordless sudo,
/// with whichever package manager the box has (minimal images such as Debian 12 ship neither). Exits 0 once both are on PATH, 1 when
/// they are missing and cannot be installed (the message says why).
pub fn git_client_script() -> String {
    todo!()
}

/// The commands that prepare this project's toolchain.
pub fn plan_toolchain(input: &ToolchainInput) -> ToolchainPlan {
    todo!()
}
