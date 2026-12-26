//! Port of apps/daemon/src/boxes/github/workflow-template.ts
//!
//! The Blacksmith control repo's workflows (spec §11.2; Devices phase 2 §5). `orquester-box.yml`: one workflow run = one box, macOS
//! on a Blacksmith M4 runner or Linux on a Blacksmith x64 runner (nested virtualization: KVM for Android emulators). It is
//! dispatched with `workflow_dispatch` inputs (box id, lifetime, daemon URL, runner label, OS, what to prepare: nothing secret),
//! downloads `orq-agent` from the daemon authenticated with the job's GitHub OIDC token, restores the device caches for a device
//! host, and runs `orq-agent` in the foreground until the box is destroyed (`orq-agent` exits, or the run is cancelled) or
//! `timeout-minutes` ends it. `orquester-device-cache.yml` builds and saves the device caches (`device_cache.rs`).
//!
//! Inputs are never interpolated into shell: they reach the steps as env vars and are validated first.
use rt::Result;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

pub use super::device_cache::{BlacksmithOs, BlacksmithPrepare};

/// Name of the private repo created in the owner's org.
pub const BLACKSMITH_CONTROL_REPO_NAME: &str = "orquester-macos-boxes";
pub const BLACKSMITH_WORKFLOW_FILE: &str = "orquester-box.yml";
pub const BLACKSMITH_WORKFLOW_PATH: &str = ".github/workflows/orquester-box.yml";
/// The workflow that builds and saves the device caches (dispatched by the device service).
pub const BLACKSMITH_DEVICE_CACHE_WORKFLOW_FILE: &str = "orquester-device-cache.yml";
pub const BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH: &str = ".github/workflows/orquester-device-cache.yml";
/// GitHub's limit for a job on a self-hosted runner, which Blacksmith runners are (5 days), for macOS and Linux alike (Blacksmith
/// documents no lower limit).
pub const BLACKSMITH_MAX_LIFETIME_MINUTES: i64 = 7200;
/// The cache-warming job's time limit.
const BLACKSMITH_DEVICE_CACHE_TIMEOUT_MINUTES: i64 = 90;

rt::string_enum! {
    pub enum BlacksmithSize { Vcpu6 = "6vcpu", Vcpu12 = "12vcpu" }
}
rt::string_enum! {
    pub enum BlacksmithImage { Macos15 = "macos-15", Macos26 = "macos-26", Macos27 = "macos-27" }
}
rt::string_enum! {
    pub enum BlacksmithLinuxSize { Vcpu2 = "2vcpu", Vcpu4 = "4vcpu", Vcpu8 = "8vcpu", Vcpu16 = "16vcpu", Vcpu32 = "32vcpu" }
}
rt::string_enum! {
    pub enum BlacksmithLinuxImage { Ubuntu2404 = "ubuntu-2404" }
}

/// A runner size. `Id`: [`BlacksmithSize`] or [`BlacksmithLinuxSize`]; `.into()` gives TS's `BlacksmithSizeInfo<string>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlacksmithSizeInfo<Id> {
    pub id: Id,
    pub label: &'static str,
    pub vcpu: i64,
    pub ram_gb: i64,
    pub per_minute_usd: f64,
}
impl<Id> BlacksmithSizeInfo<Id> {
    const fn new(id: Id, label: &'static str, vcpu: i64, ram_gb: i64, per_minute_usd: f64) -> Self {
        Self { id, label, vcpu, ram_gb, per_minute_usd }
    }
}
impl From<BlacksmithSizeInfo<BlacksmithSize>> for BlacksmithSizeInfo<&'static str> {
    fn from(size: BlacksmithSizeInfo<BlacksmithSize>) -> Self {
        Self::new(size.id.as_str(), size.label, size.vcpu, size.ram_gb, size.per_minute_usd)
    }
}
impl From<BlacksmithSizeInfo<BlacksmithLinuxSize>> for BlacksmithSizeInfo<&'static str> {
    fn from(size: BlacksmithSizeInfo<BlacksmithLinuxSize>) -> Self {
        Self::new(size.id.as_str(), size.label, size.vcpu, size.ram_gb, size.per_minute_usd)
    }
}

pub const BLACKSMITH_SIZES: &[BlacksmithSizeInfo<BlacksmithSize>] = &[
    BlacksmithSizeInfo::new(BlacksmithSize::Vcpu6, "6 vCPU M4 · 24 GB", 6, 24, 0.08),
    BlacksmithSizeInfo::new(BlacksmithSize::Vcpu12, "12 vCPU M4 · 48 GB", 12, 48, 0.16),
];

/// Blacksmith's x64 Linux runners (docs.blacksmith.sh, 2026-10: $0.004 per minute per 2 vCPU). x64 only: ARM runners have no nested
/// virtualization, so no KVM for Android emulators.
pub const BLACKSMITH_LINUX_SIZES: &[BlacksmithSizeInfo<BlacksmithLinuxSize>] = &[
    BlacksmithSizeInfo::new(BlacksmithLinuxSize::Vcpu2, "2 vCPU x64 · 8 GB", 2, 8, 0.004),
    BlacksmithSizeInfo::new(BlacksmithLinuxSize::Vcpu4, "4 vCPU x64 · 16 GB", 4, 16, 0.008),
    BlacksmithSizeInfo::new(BlacksmithLinuxSize::Vcpu8, "8 vCPU x64 · 32 GB", 8, 32, 0.016),
    BlacksmithSizeInfo::new(BlacksmithLinuxSize::Vcpu16, "16 vCPU x64 · 64 GB", 16, 64, 0.032),
    BlacksmithSizeInfo::new(BlacksmithLinuxSize::Vcpu32, "32 vCPU x64 · 128 GB", 32, 128, 0.064),
];

/// A runner image and its display name. `Id`: [`BlacksmithImage`] or [`BlacksmithLinuxImage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlacksmithImageInfo<Id> {
    pub id: Id,
    pub label: &'static str,
}

/// Blacksmith's macOS labels (docs.blacksmith.sh, 2026-10): `-latest` is macOS 26; 27 is a public beta.
pub const BLACKSMITH_IMAGES: &[BlacksmithImageInfo<BlacksmithImage>] = &[
    BlacksmithImageInfo { id: BlacksmithImage::Macos26, label: "macOS 26 Tahoe" },
    BlacksmithImageInfo { id: BlacksmithImage::Macos15, label: "macOS 15 Sequoia" },
    BlacksmithImageInfo { id: BlacksmithImage::Macos27, label: "macOS 27 (beta)" },
];
pub const BLACKSMITH_DEFAULT_IMAGE: BlacksmithImage = BlacksmithImage::Macos26;

/// Blacksmith's Ubuntu labels offered for Linux boxes.
pub const BLACKSMITH_LINUX_IMAGES: &[BlacksmithImageInfo<BlacksmithLinuxImage>] =
    &[BlacksmithImageInfo { id: BlacksmithLinuxImage::Ubuntu2404, label: "Ubuntu 24.04" }];
pub const BLACKSMITH_DEFAULT_LINUX_IMAGE: BlacksmithLinuxImage = BlacksmithLinuxImage::Ubuntu2404;

/// Whether it spells a [`BlacksmithSize`] ([`BlacksmithSize::from_name`] gives it).
pub fn is_blacksmith_size(value: &str) -> bool {
    BlacksmithSize::from_name(value).is_some()
}

/// Whether it spells a [`BlacksmithImage`] ([`BlacksmithImage::from_name`] gives it).
pub fn is_blacksmith_image(value: &str) -> bool {
    BlacksmithImage::from_name(value).is_some()
}

/// Whether it spells a [`BlacksmithLinuxSize`] ([`BlacksmithLinuxSize::from_name`] gives it).
pub fn is_blacksmith_linux_size(value: &str) -> bool {
    BlacksmithLinuxSize::from_name(value).is_some()
}

/// Whether it spells a [`BlacksmithLinuxImage`] ([`BlacksmithLinuxImage::from_name`] gives it).
pub fn is_blacksmith_linux_image(value: &str) -> bool {
    BlacksmithLinuxImage::from_name(value).is_some()
}

/// The `runs-on` label for a size and image (their `as_str()`), e.g. `blacksmith-6vcpu-macos-26`, `blacksmith-8vcpu-ubuntu-2404`.
pub fn blacksmith_runner_label(size: &str, image: &str) -> String {
    format!("blacksmith-{size}-{image}")
}

static BLACKSMITH_MACOS_RUNNER_LABELS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let labels = |size: &BlacksmithSizeInfo<BlacksmithSize>| {
        let size = size.id.as_str();
        BLACKSMITH_IMAGES.iter().map(move |image| blacksmith_runner_label(size, image.id.as_str()))
    };
    BLACKSMITH_SIZES.iter().flat_map(labels).collect()
});
pub static BLACKSMITH_LINUX_RUNNER_LABELS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let labels = |size: &BlacksmithSizeInfo<BlacksmithLinuxSize>| {
        let size = size.id.as_str();
        BLACKSMITH_LINUX_IMAGES.iter().map(move |image| blacksmith_runner_label(size, image.id.as_str()))
    };
    BLACKSMITH_LINUX_SIZES.iter().flat_map(labels).collect()
});
/// Every label this build offers: macOS, then Linux.
pub static BLACKSMITH_RUNNER_LABELS: LazyLock<Vec<String>> =
    LazyLock::new(|| BLACKSMITH_MACOS_RUNNER_LABELS.iter().chain(BLACKSMITH_LINUX_RUNNER_LABELS.iter()).cloned().collect());

/// The OS a runner label runs (`None` for a label this build does not offer).
pub fn blacksmith_runner_os(label: &str) -> Option<BlacksmithOs> {
    if BLACKSMITH_MACOS_RUNNER_LABELS.iter().any(|known| known == label) {
        return Some(BlacksmithOs::Macos);
    }
    BLACKSMITH_LINUX_RUNNER_LABELS.iter().any(|known| known == label).then_some(BlacksmithOs::Linux)
}

/// The box workflow's dispatch inputs (all strings: the dispatch API takes strings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlacksmithWorkflowInputs {
    pub box_id: String,
    pub lifetime_minutes: String,
    pub daemon_url: String,
    pub runner: String,
    pub os: BlacksmithOs,
    pub prepare: BlacksmithPrepare,
}

/// The cache-warming workflow's dispatch inputs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlacksmithDeviceCacheInputs {
    /// Names the run (`orq-cache-<os>-<request_id>`), so a dispatch answered without details is found.
    pub request_id: String,
    pub os: BlacksmithOs,
    pub runner: String,
}

/// The federated identity the runs join the tailnet with: no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlacksmithTailscale {
    pub oauth_client_id: String,
    pub audience: String,
}

/// What shapes the box workflow.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlacksmithWorkflowOptions {
    /// Join the tailnet first with Tailscale's GitHub workload identity federation (`tailscale/github-action@v4`: a
    /// federated-identity client id + audience, no secret in the repo). Use when the daemon is reached in `tailscale` mode.
    pub tailscale: Option<BlacksmithTailscale>,
}

/// The box workflow file's content. Deterministic: the control repo client compares it to decide whether to commit. Fails on
/// Tailscale values that are not a plain client id and audience.
pub fn blacksmith_workflow_template(options: &BlacksmithWorkflowOptions) -> Result<String> {
    todo!()
}

/// The cache-warming workflow file's content (`orquester-device-cache.yml`). One run builds and saves the device caches of one OS;
/// caches that already exist are only looked up, not rebuilt. It never talks to the daemon. Deterministic, like
/// [`blacksmith_workflow_template`].
pub fn blacksmith_device_cache_workflow_template() -> String {
    todo!()
}
