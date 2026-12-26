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
use super::device_cache::{
    ANDROID_AVD_STEP_SCRIPT, ANDROID_CACHE_KEY, ANDROID_CACHE_PATHS, ANDROID_SDK_STEP_SCRIPT, APPLE_RUNNER_CACHE_PATHS, APPLE_RUNNER_STEP_SCRIPT, BLACKSMITH_OSES,
    BLACKSMITH_PREPARES, DEVICE_NODE_VERSION, DEVICE_TOOLS_CACHE_PATHS, DEVICE_TOOLS_STEP_SCRIPT, KVM_STEP_SCRIPT, XCODE_BUILD_STEP_SCRIPT,
    apple_runner_cache_key, device_tools_cache_key,
};
use rt::{Error, Result, str16};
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

/// The step that downloads `orq-agent` (bash).
const DOWNLOAD_STEP_SCRIPT: &str = r##"set +x
set -eu
umask 077
case "$AGENT_PLATFORM" in darwin-arm64 | linux-x64) ;; *) echo "::error::invalid orq-agent platform"; exit 1 ;; esac
URL=${DAEMON_URL%/}
AUD=$(printf '%s' "$URL" | sed -E 's#^(https?://[^/]+).*#\1#')
AUD_Q=$(printf '%s' "$AUD" | sed -e 's/:/%3A/g' -e 's#/#%2F#g')
D="$HOME/.orq-agent/bin"
mkdir -p "$D"
end=$(($(date +%s) + 300))
n=0
while :; do
  # A fresh OIDC token (audience = the daemon origin) per attempt; secrets go to curl on stdin.
  printf 'header = "Authorization: Bearer %s"\n' "$ACTIONS_ID_TOKEN_REQUEST_TOKEN" |
    curl -K - -sSf --retry 3 -o "$RUNNER_TEMP/orq-oidc.json" "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=$AUD_Q"
  JWT=$(sed -n 's/.*"value"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$RUNNER_TEMP/orq-oidc.json")
  rm -f "$RUNNER_TEMP/orq-oidc.json"
  [ -n "$JWT" ] || { echo "::error::GitHub returned no OIDC token"; exit 1; }
  code=$(printf 'header = "Authorization: GitHubOIDC %s"\nheader = "X-Orq-Box-Id: %s"\n' "$JWT" "$BOX_ID" |
    curl -K - -sS -o "$D/orq-agent.download" -w '%{http_code}' --connect-timeout 20 --max-time 600 \
      "$URL/api/boxes/agent/$AGENT_PLATFORM") || code=000
  JWT=
  case "$code" in
    200) break ;;
    401 | 403 | 404) echo "::error::the Orquester daemon refused the download (HTTP $code)"; exit 1 ;;
  esac
  [ "$(date +%s)" -lt "$end" ] || { echo "::error::could not download orq-agent (HTTP $code)"; exit 1; }
  n=$((n + 1))
  echo "download failed (HTTP $code); retrying"
  sleep $((n * 3))
done
chmod 755 "$D/orq-agent.download"
"$D/orq-agent.download" --version
mv -f "$D/orq-agent.download" "$D/orq-agent"
"##;

/// The runner label must run the requested OS (choice inputs already limit both to known values).
const RUNNER_CHECK: &str = r#"case "$OS:$RUNNER" in
  macos:blacksmith-*-macos-* | linux:blacksmith-*-ubuntu-*) ;;
  *) echo "::error::the runner does not match os"; exit 1 ;;
esac
"#;

/// The input check step (bash).
fn check_step_script() -> String {
    format!(
r#"set -eu
printf '%s' "$BOX_ID" | grep -Eq '^[A-Za-z0-9-]{{8,64}}$' || {{ echo "::error::invalid box_id"; exit 1; }}
printf '%s' "$DAEMON_URL" | grep -Eq '^https://[A-Za-z0-9.-]+(:[0-9]+)?(/[A-Za-z0-9._~/-]*)?$' || {{ echo "::error::invalid daemon_url"; exit 1; }}
case "$LIFETIME" in '' | *[!0-9]*) echo "::error::invalid lifetime_minutes"; exit 1 ;; esac
if [ "$LIFETIME" -lt 1 ] || [ "$LIFETIME" -gt {BLACKSMITH_MAX_LIFETIME_MINUTES} ]; then echo "::error::lifetime_minutes must be 1-{BLACKSMITH_MAX_LIFETIME_MINUTES}"; exit 1; fi
{RUNNER_CHECK}case "$PREPARE" in none | devices) ;; *) echo "::error::invalid prepare"; exit 1 ;; esac
"#
)
}

/// The cache-warming workflow's input check (bash).
fn cache_check_step_script() -> String {
    format!(
r#"set -eu
printf '%s' "$REQUEST_ID" | grep -Eq '^[A-Za-z0-9-]{{8,64}}$' || {{ echo "::error::invalid request_id"; exit 1; }}
{RUNNER_CHECK}"#
)
}

/// Box host paths (spec §8.6) live under the daemon's appdir; orq-agent creates the rest itself. The runner user owns
/// /var/lib/orquester (user and group: on Linux the group is not `staff`), so the device caches restore into it without sudo.
const PATHS_STEP_SCRIPT: &str = r#"set -eu
sudo mkdir -p /var/lib/orquester
sudo chown "$(id -un):$(id -gn)" /var/lib/orquester
if [ "${PREPARE:-none}" = devices ]; then mkdir -p /var/lib/orquester/devices; fi
"#;

fn indent(text: &str, spaces: usize) -> String {
    let pad = " ".repeat(spaces);
    let lines = str16::trim_end(text).split('\n').map(|line| if line.is_empty() { String::new() } else { format!("{pad}{line}") });
    lines.collect::<Vec<_>>().join("\n")
}

#[derive(Clone, Copy)]
enum CacheAction {
    Restore,
    Save,
}

struct CacheStep<'a> {
    name: &'a str,
    id: Option<&'a str>,
    /// Its `if:`.
    condition: Option<&'a str>,
    action: CacheAction,
    paths: &'a [&'a str],
    key: &'a str,
    lookup_only: bool,
    /// Restores in a box run: a slow or failing cache never keeps orq-agent from starting.
    best_effort: bool,
}
impl<'a> CacheStep<'a> {
    fn new(name: &'a str, action: CacheAction, paths: &'a [&'a str], key: &'a str) -> Self {
        Self { name, id: None, condition: None, action, paths, key, lookup_only: false, best_effort: false }
    }
}

/// A step's `- name:`, `id:` and `if:` lines (8-space step indent).
fn step_head(name: &str, id: Option<&str>, condition: Option<&str>) -> Vec<String> {
    let mut lines = vec![format!("      - name: {name}")];
    lines.extend(id.map(|id| format!("        id: {id}")));
    lines.extend(condition.map(|condition| format!("        if: {condition}")));
    lines
}

/// An `actions/cache/restore@v4` or `actions/cache/save@v4` step.
fn cache_step(step: CacheStep) -> String {
    let mut lines = step_head(step.name, step.id, step.condition);
    if step.best_effort {
        lines.extend(["        continue-on-error: true".to_owned(), "        timeout-minutes: 8".to_owned()]);
    }
    let action = match step.action {
        CacheAction::Restore => "restore",
        CacheAction::Save => "save",
    };
    lines.extend([format!("        uses: actions/cache/{action}@v4"), "        with:".to_owned(), "          path: |".to_owned()]);
    lines.extend(step.paths.iter().map(|path| format!("            {path}")));
    lines.push(format!("          key: {}", step.key));
    if step.lookup_only {
        lines.push("          lookup-only: true".to_owned());
    }
    lines.join("\n")
}

#[derive(Default)]
struct RunStep<'a> {
    name: &'a str,
    id: Option<&'a str>,
    /// Its `if:`.
    condition: Option<&'a str>,
    /// Empty: no `env:`.
    env: &'a [(&'a str, &'a str)],
    script: &'a str,
}

fn run_step(step: RunStep) -> String {
    let mut lines = step_head(step.name, step.id, step.condition);
    if !step.env.is_empty() {
        lines.push("        env:".to_owned());
        lines.extend(step.env.iter().map(|(key, value)| format!("          {key}: {value}")));
    }
    lines.push("        run: |".to_owned());
    lines.push(indent(step.script, 10));
    lines.join("\n")
}

fn setup_node_step(condition: Option<&str>) -> String {
    let mut lines = step_head("Set up Node for the device tools", None, condition);
    lines.extend([
        "        uses: actions/setup-node@v4".to_owned(),
        "        with:".to_owned(),
        format!("          node-version: \"{DEVICE_NODE_VERSION}\""),
    ]);
    lines.join("\n")
}

const DEVICES: &str = "inputs.prepare == 'devices'";
const DEVICES_LINUX: &str = "inputs.prepare == 'devices' && inputs.os == 'linux'";
const DEVICES_MACOS: &str = "inputs.prepare == 'devices' && inputs.os == 'macos'";
const XCODE_BUILD: &str = "${{ steps.xcode.outputs.build }}";

/// The box run's device-cache restores (only when `prepare=devices`; restores only, see `device_cache.rs`).
fn device_restore_steps() -> String {
    let tools_key =
        format!("${{{{ inputs.os == 'linux' && '{}' || '{}' }}}}", device_tools_cache_key(BlacksmithOs::Linux), device_tools_cache_key(BlacksmithOs::Macos));
    let runner_condition = format!("{DEVICES_MACOS} && steps.xcode.outputs.build != ''");
    let runner_key = apple_runner_cache_key(XCODE_BUILD);
    let restore = |name, condition, paths, key| CacheStep {
        condition: Some(condition),
        best_effort: true,
        ..CacheStep::new(name, CacheAction::Restore, paths, key)
    };
    [
        setup_node_step(Some(DEVICES)),
        run_step(RunStep {
            name: "Find the Xcode build",
            id: Some("xcode"),
            condition: Some(DEVICES_MACOS),
            script: XCODE_BUILD_STEP_SCRIPT,
            ..Default::default()
        }),
        cache_step(restore("Restore the Android SDK and AVDs", DEVICES_LINUX, ANDROID_CACHE_PATHS, &ANDROID_CACHE_KEY)),
        cache_step(restore("Restore the device tools", DEVICES, DEVICE_TOOLS_CACHE_PATHS, &tools_key)),
        cache_step(restore("Restore agent-device's iOS runner", &runner_condition, APPLE_RUNNER_CACHE_PATHS, &runner_key)),
    ]
    .join("\n")
}

fn check_tailscale(options: &BlacksmithWorkflowOptions) -> Result<Option<&BlacksmithTailscale>> {
    let valid = |value: &str| rt::re!(r"^[A-Za-z0-9._:/-]{1,200}$").test(value);
    match &options.tailscale {
        Some(tailscale) if !valid(&tailscale.oauth_client_id) || !valid(&tailscale.audience) => {
            Err(Error::new("Invalid Tailscale workload identity settings"))
        }
        tailscale => Ok(tailscale.as_ref()),
    }
}

/// `- <item>` lines of a choice input's `options:`.
fn choices<T: std::fmt::Display>(items: &[T]) -> String {
    items.iter().map(|item| format!("          - {item}")).collect::<Vec<_>>().join("\n")
}

/// The box workflow file's content. Deterministic: the control repo client compares it to decide whether to commit. Fails on
/// Tailscale values that are not a plain client id and audience.
pub fn blacksmith_workflow_template(options: &BlacksmithWorkflowOptions) -> Result<String> {
    let tailscale_step = match check_tailscale(options)? {
        None => String::new(),
        Some(BlacksmithTailscale { oauth_client_id, audience }) => format!(
r#"      - name: Join the tailnet
        uses: tailscale/github-action@v4
        with:
          oauth-client-id: "{oauth_client_id}"
          audience: "{audience}"
          tags: tag:orq-box
          hostname: orq-${{{{ inputs.box_id }}}}
"#
),
    };
    let check_inputs = run_step(RunStep {
        name: "Check inputs",
        env: &[
            ("BOX_ID", "${{ inputs.box_id }}"),
            ("DAEMON_URL", "${{ inputs.daemon_url }}"),
            ("LIFETIME", "${{ inputs.lifetime_minutes }}"),
            ("RUNNER", "${{ inputs.runner }}"),
            ("OS", "${{ inputs.os }}"),
            ("PREPARE", "${{ inputs.prepare }}"),
        ],
        script: &check_step_script(),
        ..Default::default()
    });
    let enable_kvm = run_step(RunStep { name: "Enable KVM", condition: Some("inputs.os == 'linux'"), script: KVM_STEP_SCRIPT, ..Default::default() });
    let download = run_step(RunStep {
        name: "Download orq-agent",
        env: &[
            ("BOX_ID", "${{ inputs.box_id }}"),
            ("DAEMON_URL", "${{ inputs.daemon_url }}"),
            ("AGENT_PLATFORM", "${{ inputs.os == 'linux' && 'linux-x64' || 'darwin-arm64' }}"),
        ],
        script: DOWNLOAD_STEP_SCRIPT,
        ..Default::default()
    });
    let prepare_paths =
        run_step(RunStep { name: "Prepare paths", env: &[("PREPARE", "${{ inputs.prepare }}")], script: PATHS_STEP_SCRIPT, ..Default::default() });
    Ok(format!(
r#"# Orquester boxes (Ephemeral AI VMs) on Blacksmith. Managed by Orquester: edits are overwritten.
# Each run is one macOS or Linux box. It downloads orq-agent from the Orquester
# daemon, authenticated with this job's GitHub OIDC token, and runs it until the
# box is destroyed or the time limit ends. Device hosts restore the device caches
# that orquester-device-cache.yml saves. No secrets are stored in this repository.
name: Orquester box
run-name: orq-${{{{ inputs.box_id }}}}

on:
  workflow_dispatch:
    inputs:
      box_id:
        description: Orquester box id
        required: true
        type: string
      lifetime_minutes:
        description: Time limit in minutes (1-{BLACKSMITH_MAX_LIFETIME_MINUTES})
        required: true
        type: string
      daemon_url:
        description: Orquester daemon URL
        required: true
        type: string
      runner:
        description: Blacksmith runner
        required: true
        type: choice
        options:
{runners}
      os:
        description: The runner's OS
        required: false
        type: choice
        default: macos
        options:
{oses}
      prepare:
        description: What to prepare before orq-agent starts
        required: false
        type: choice
        default: none
        options:
{prepares}

permissions:
  id-token: write
  contents: read

jobs:
  box:
    name: orq-${{{{ inputs.box_id }}}}
    runs-on: ${{{{ inputs.runner }}}}
    timeout-minutes: ${{{{ fromJSON(inputs.lifetime_minutes) }}}}
    steps:
{check_inputs}
{enable_kvm}
{tailscale_step}{download}
{prepare_paths}
{restores}
      - name: Run orq-agent
        env:
          ORQ_DAEMON_URL: ${{{{ inputs.daemon_url }}}}
          ORQ_BOX_ID: ${{{{ inputs.box_id }}}}
          ORQ_GITHUB_OIDC: "1"
        run: exec "$HOME/.orq-agent/bin/orq-agent" run
"#,
    runners = choices(&BLACKSMITH_RUNNER_LABELS),
    oses = choices(BLACKSMITH_OSES),
    prepares = choices(BLACKSMITH_PREPARES),
    restores = device_restore_steps()
))
}

const ANDROID_MISS: &str = "steps.android.outputs.cache-hit != 'true'";
const TOOLS_MISS: &str = "steps.tools.outputs.cache-hit != 'true'";
const RUNNER_MISS: &str = "steps.xcode.outputs.build != '' && steps.runner.outputs.cache-hit != 'true'";

/// Restore the tools cache (the Linux job's AVD script pre-installs agent-device's helper APKs from it), install on a miss, save.
fn tools_steps(os: BlacksmithOs) -> String {
    let key = device_tools_cache_key(os);
    [
        setup_node_step(None),
        cache_step(CacheStep { id: Some("tools"), ..CacheStep::new("Restore the device tools", CacheAction::Restore, DEVICE_TOOLS_CACHE_PATHS, &key) }),
        run_step(RunStep { name: "Install the device tools", condition: Some(TOOLS_MISS), script: &DEVICE_TOOLS_STEP_SCRIPT, ..Default::default() }),
        cache_step(CacheStep { condition: Some(TOOLS_MISS), ..CacheStep::new("Save the device tools", CacheAction::Save, DEVICE_TOOLS_CACHE_PATHS, &key) }),
    ]
    .join("\n")
}

fn cache_job_head(os: BlacksmithOs) -> String {
    let check_inputs = run_step(RunStep {
        name: "Check inputs",
        env: &[("REQUEST_ID", "${{ inputs.request_id }}"), ("RUNNER", "${{ inputs.runner }}"), ("OS", "${{ inputs.os }}")],
        script: &cache_check_step_script(),
        ..Default::default()
    });
    format!(
r#"  {os}:
    name: orq-cache-{os}
    if: inputs.os == '{os}'
    runs-on: ${{{{ inputs.runner }}}}
    timeout-minutes: {BLACKSMITH_DEVICE_CACHE_TIMEOUT_MINUTES}
    steps:
{check_inputs}"#
)
}

/// The cache-warming workflow file's content (`orquester-device-cache.yml`). One run builds and saves the device caches of one OS;
/// caches that already exist are only looked up, not rebuilt. It never talks to the daemon. Deterministic, like
/// [`blacksmith_workflow_template`].
pub fn blacksmith_device_cache_workflow_template() -> String {
    let android = |name| CacheStep::new(name, CacheAction::Restore, ANDROID_CACHE_PATHS, &ANDROID_CACHE_KEY);
    let runner_key = apple_runner_cache_key(XCODE_BUILD);
    let runner = |name| CacheStep::new(name, CacheAction::Restore, APPLE_RUNNER_CACHE_PATHS, &runner_key);
    let on_miss = |name, condition, script| run_step(RunStep { name, condition: Some(condition), script, ..Default::default() });
    let prepare_paths = run_step(RunStep { name: "Prepare paths", env: &[("PREPARE", "devices")], script: PATHS_STEP_SCRIPT, ..Default::default() });
    format!(
r#"# Orquester device caches on Blacksmith. Managed by Orquester: edits are overwritten.
# Builds and saves what device-host boxes restore before orq-agent starts:
# Linux: the Android SDK, system image and AVDs with golden snapshots; macOS:
# agent-device's iOS runner; both: the pinned device tools. No secrets are
# stored in this repository.
name: Orquester device cache
run-name: orq-cache-${{{{ inputs.os }}}}-${{{{ inputs.request_id }}}}

on:
  workflow_dispatch:
    inputs:
      request_id:
        description: Orquester request id
        required: true
        type: string
      os:
        description: Which caches to build
        required: true
        type: choice
        options:
{oses}
      runner:
        description: Blacksmith runner
        required: true
        type: choice
        options:
{runners}

permissions:
  contents: read

jobs:
{linux_head}
{enable_kvm}
{prepare_paths}
{linux_tools}
{android_lookup}
      - name: Set up Java for the Android SDK tools
        if: {ANDROID_MISS}
        uses: actions/setup-java@v4
        with:
          distribution: temurin
          java-version: "17"
{android_sdk}
{android_avds}
{android_save}

{macos_head}
{prepare_paths}
{macos_tools}
{xcode}
{runner_lookup}
{runner_build}
{runner_save}
"#,
    oses = choices(BLACKSMITH_OSES),
    runners = choices(&BLACKSMITH_RUNNER_LABELS),
    linux_head = cache_job_head(BlacksmithOs::Linux),
    enable_kvm = run_step(RunStep { name: "Enable KVM", script: KVM_STEP_SCRIPT, ..Default::default() }),
    linux_tools = tools_steps(BlacksmithOs::Linux),
    android_lookup = cache_step(CacheStep { id: Some("android"), lookup_only: true, ..android("Look up the Android cache") }),
    android_sdk = on_miss("Install the Android SDK", ANDROID_MISS, &ANDROID_SDK_STEP_SCRIPT),
    android_avds = on_miss("Create the AVDs and their golden snapshots", ANDROID_MISS, &ANDROID_AVD_STEP_SCRIPT),
    android_save = cache_step(CacheStep { condition: Some(ANDROID_MISS), action: CacheAction::Save, ..android("Save the Android cache") }),
    macos_head = cache_job_head(BlacksmithOs::Macos),
    macos_tools = tools_steps(BlacksmithOs::Macos),
    xcode = run_step(RunStep { name: "Find the Xcode build", id: Some("xcode"), script: XCODE_BUILD_STEP_SCRIPT, ..Default::default() }),
    runner_lookup = cache_step(CacheStep {
        id: Some("runner"),
        condition: Some("steps.xcode.outputs.build != ''"),
        lookup_only: true,
        ..runner("Look up agent-device's iOS runner")
    }),
    runner_build = on_miss("Build agent-device's iOS runner", RUNNER_MISS, &APPLE_RUNNER_STEP_SCRIPT),
    runner_save = cache_step(CacheStep { condition: Some(RUNNER_MISS), action: CacheAction::Save, ..runner("Save agent-device's iOS runner") })
)
}

#[cfg(test)]
#[path = "workflow_template_test.rs"]
mod workflow_template_test;
