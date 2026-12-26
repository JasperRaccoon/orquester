//! Port of apps/daemon/src/boxes/tooling/types.ts
//!
//! Per-target plugin tooling (Ephemeral AI VMs spec §10): what a built-in plugin that contributes per-session tooling declares for one target,
//! so the box tooling provisioner (`provisioner.rs`) can install it in any box. A plugin implements [`ToolingPlugin`]; Better TS Typecheck's
//! is `plugins/ts_rust/box_tooling.rs`.
use async_trait::async_trait;
use orq_boxes_1::boxes::contracts::{SessionToolingContribution, ToolTarget};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::path::{posix, win32};
use rt::{ErrorClass, Result};
use std::borrow::Cow;
use std::rc::Rc;

rt::string_enum! {
    /// Archive layout. npm tarballs are gzip-compressed tar.
    pub enum ToolArchive { TarGz = "tar.gz" }
}

/// Run in the box before the release is moved into place; must exit 0 and print a line starting with `expect_line_prefix`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolSmokeTest {
    pub args: Vec<String>,
    pub expect_line_prefix: String,
    /// Default `TOOLING_SMOKE_TEST_TIMEOUT_MS`.
    pub timeout_ms: Option<i64>,
}

/// One release archive of one tool, for one target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolArtifact {
    /// Tool id: part of the host cache key and the box install dir (`tooling/<tool>/versions/<version>`).
    pub tool: String,
    pub version: String,
    /// Where the daemon downloads it (https). Only the daemon downloads; the box gets the verified bytes.
    pub url: String,
    /// SRI string with at least one sha512 digest (npm's `dist.integrity`); anything else is refused.
    pub integrity: String,
    pub archive: ToolArchive,
    /// The directory inside the archive that becomes the version dir (`package/lib`), `/`-separated.
    pub strip_prefix: String,
    /// The entry binary, relative to the version dir (`tsc.exe`).
    pub entry: String,
    pub smoke_test: ToolSmokeTest,
}

/// A small text file the plugin needs in the box (its preload, its state file).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolingFile {
    /// Box path, in the box's syntax.
    pub path: String,
    pub content: String,
    pub mode: Option<i64>,
}

/// TS `typeof posix`: a box's path rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolingPathRules {
    Posix,
    /// Windows boxes.
    Win32,
}
impl ToolingPathRules {
    /// `path.join(...parts)`.
    pub fn join(self, parts: &[&str]) -> String {
        match self {
            Self::Posix => posix::join(parts),
            Self::Win32 => win32::join(parts),
        }
    }
    /// `path.dirname(path)`.
    pub fn dirname(self, path: &str) -> String {
        match self {
            Self::Posix => posix::dirname(path),
            Self::Win32 => win32::dirname(path),
        }
    }
    /// `path.isAbsolute(path)`.
    pub fn is_absolute(self, path: &str) -> bool {
        match self {
            Self::Posix => posix::is_absolute(path),
            Self::Win32 => win32::is_absolute(path),
        }
    }
}

/// Box paths a plugin renders its files and contribution with (all in the box's path syntax).
#[derive(Clone)]
pub struct ToolingTargetContext {
    pub box_id: String,
    pub target: ToolTarget,
    /// The box's path rules.
    pub path: ToolingPathRules,
    /// `<dataDir>/tooling/<pluginId>`: the plugin's own files.
    pub plugin_dir: String,
    /// Behind [`ToolingTargetContext::version_dir`].
    pub version_dir: Rc<dyn Fn(&str, &str) -> String>,
    /// Behind [`ToolingTargetContext::versions_dir`].
    pub versions_dir: Rc<dyn Fn(&str) -> String>,
    /// The workspaces root(s) as box paths: real and configured, when they differ.
    pub workspaces_roots: Vec<String>,
}
impl ToolingTargetContext {
    /// `<dataDir>/tooling/<tool>/versions/<version>`: where an artifact is installed.
    pub fn version_dir(&self, tool: &str, version: &str) -> String {
        (self.version_dir)(tool, version)
    }
    /// `<dataDir>/tooling/<tool>/versions`.
    pub fn versions_dir(&self, tool: &str) -> String {
        (self.versions_dir)(tool)
    }
}

/// What one box gets from one plugin right now.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolingPlan {
    /// The artifacts are installed (or found already installed), then `files` are written in order, then new sessions get `contribution`.
    Install {
        artifacts: Vec<ToolArtifact>,
        files: Vec<ToolingFile>,
        contribution: SessionToolingContribution,
        /// One line for the status ("tsrs 0.16.0").
        summary: String,
    },
    /// The plugin is off. `files` are still written (a state file saying off, so sessions already running stop using the tooling); nothing is
    /// installed and new sessions get nothing.
    Off { files: Vec<ToolingFile> },
    /// No build for the target; nothing is written.
    Unsupported { message: String },
}

/// A plugin that contributes per-session tooling.
#[async_trait(?Send)]
pub trait ToolingPlugin {
    /// The plugin id (`PluginId`): the session-env key and the box dir name.
    fn id(&self) -> &str;
    /// Resolve what the box gets now (may query a registry). Fails with a [`ToolingStepError`] or any error.
    async fn plan(&self, context: &ToolingTargetContext, signal: AbortSignal) -> Result<ToolingPlan>;
    /// Fires when what boxes get may have changed (on/off, engine, a newly installed version): every box it was provisioned to is provisioned
    /// again.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

rt::string_enum! {
    /// Which provisioning step failed; shown in the box's status line.
    pub enum ToolingStep {
        Resolve = "resolve",
        Download = "download",
        Integrity = "integrity",
        Upload = "upload",
        Extract = "extract",
        SmokeTest = "smoke-test",
        Install = "install",
        Files = "files",
    }
}

/// A provisioning step that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolingStepError {
    pub step: ToolingStep,
    pub message: String,
}
impl ToolingStepError {
    /// `new ToolingStepError(step, message)`.
    pub fn new(step: ToolingStep, message: impl Into<String>) -> Self {
        Self { step, message: message.into() }
    }
}
impl ErrorClass for ToolingStepError {
    fn name(&self) -> Cow<'static, str> {
        "ToolingStepError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::from_iter([("step".to_owned(), self.step.as_str().into())])
    }
}
