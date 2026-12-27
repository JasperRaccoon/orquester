//! Port of apps/daemon/src/boxes/providers/blacksmith.ts
//!
//! Blacksmith boxes (spec §11.2; Devices phase 2 §2 goal 1): a box is one run of the workflow in
//! the owner's private control repo — macOS on a Blacksmith M4 runner, or Linux on a Blacksmith x64
//! runner (nested virtualization: `/dev/kvm` for Android emulators). There is no provider API key:
//! the service passes the Git hosting account chosen in the Blacksmith setup as credentials
//! `{ githubToken, org, repo }` (repo = `owner/name`; default `<org>/orquester-macos-boxes`), plus
//! the Tailscale identity the runs join with, when they do. The token stays on the host; the run
//! receives only the box id, lifetime, daemon URL, runner label, OS and what to prepare, and
//! authenticates to the daemon with its GitHub OIDC token (`github/oidc.ts`).
//!
//! Each create first re-commits the control repo's workflows whose template changed (phase 2 §5),
//! so orgs set up by an older build pick up new inputs. `dispatch_device_cache_warm` starts the
//! device-cache workflow for the device service.
//!
//! Instance ref: `{ repository, runId, workflowFile, runner, htmlUrl }`.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxImageOffer, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers, ProviderPrepare,
};
use orq_boxes_github_1::boxes::github::control_repo::{
    ControlRepo, DispatchBoxRunRequest, DispatchWorkflowRunRequest, GithubCallOptions, RunWaitOutcome, WorkflowRun, cancel_run, check_github_account,
    dispatch_box_run, dispatch_workflow_run, ensure_control_workflows, force_cancel_run, get_control_repo, get_run, get_run_jobs, list_recent_runs,
    wait_run_completed,
};
use orq_boxes_github_1::boxes::github::workflow_template::{
    BLACKSMITH_CONTROL_REPO_NAME, BLACKSMITH_DEFAULT_IMAGE, BLACKSMITH_DEFAULT_LINUX_IMAGE, BLACKSMITH_DEVICE_CACHE_WORKFLOW_FILE,
    BLACKSMITH_IMAGES, BLACKSMITH_LINUX_IMAGES, BLACKSMITH_LINUX_SIZES, BLACKSMITH_MAX_LIFETIME_MINUTES, BLACKSMITH_SIZES, BLACKSMITH_WORKFLOW_FILE,
    BlacksmithDeviceCacheInputs, BlacksmithOs, BlacksmithPrepare, BlacksmithSizeInfo, BlacksmithTailscale, BlacksmithWorkflowInputs,
    BlacksmithWorkflowOptions, blacksmith_runner_label, blacksmith_runner_os, is_blacksmith_image, is_blacksmith_linux_image,
};
use orq_boxes_providers_1::boxes::providers::http::{box_id_from_instance_name, is_auth_error};
use orq_boxes_providers_1::boxes::providers::vm_common::instance_ref;
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::ORQ_AGENT_ENV;
use rt::date::Date;
use rt::{Error, Result, json, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::rc::Rc;

const KINDS: &[BoxKind] = &[BoxKind::Macos, BoxKind::Linux];

/// The type of [`BLACKSMITH_CREDENTIAL_KEYS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlacksmithCredentialKeys {
    pub github_token: &'static str,
    pub org: &'static str,
    pub repo: &'static str,
    /// The Tailscale federated identity the runs join the tailnet with (both set, or neither).
    pub tailscale_client_id: &'static str,
    pub tailscale_audience: &'static str,
}
/// Credential keys the service passes (from the Blacksmith setup and the chosen Git hosting account).
pub const BLACKSMITH_CREDENTIAL_KEYS: BlacksmithCredentialKeys = BlacksmithCredentialKeys {
    github_token: "githubToken",
    org: "org",
    repo: "repo",
    tailscale_client_id: "tailscaleClientId",
    tailscale_audience: "tailscaleAudience",
};

/// Blacksmith runners run in one place; the offers show one region.
pub const BLACKSMITH_REGION: &str = "blacksmith";

/// How long a cancel may take before force-cancel, and how long force-cancel may take.
const CANCEL_WAIT_MS: i64 = 90_000;
const FORCE_CANCEL_WAIT_MS: i64 = 120_000;

/// How long GitHub may take to accept a dispatch.
const DISPATCH_DEADLINE_MS: i64 = 60_000;

/// The runner the cache-warming run uses when the device service names none.
fn device_cache_default_size(os: BlacksmithOs) -> &'static str {
    match os {
        BlacksmithOs::Linux => "8vcpu",
        BlacksmithOs::Macos => "6vcpu",
    }
}

/// The trimmed value of a credential the service passes; `None` when empty.
fn credential<'a>(credentials: &'a ProviderCredentials, key: &str) -> Option<&'a str> {
    credentials.get(key).map(|value| str16::trim(value)).filter(|value| !value.is_empty())
}

/// The GitHub call options for these credentials, and the org and control repo they name.
struct BlacksmithAccess {
    call: GithubCallOptions,
    org: String,
    /// `owner/name`.
    repository: String,
}

fn github(credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<BlacksmithAccess> {
    let (Some(token), Some(org)) =
        (credential(credentials, BLACKSMITH_CREDENTIAL_KEYS.github_token), credential(credentials, BLACKSMITH_CREDENTIAL_KEYS.org))
    else {
        return Err(Error::new("Blacksmith: finish the macOS setup (Git hosting account and GitHub org) first"));
    };
    let repository = credential(credentials, BLACKSMITH_CREDENTIAL_KEYS.repo)
        .map_or_else(|| format!("{org}/{BLACKSMITH_CONTROL_REPO_NAME}"), str::to_owned);
    let call = GithubCallOptions { signal: options.signal.clone(), token: token.to_owned(), api_url: None };
    Ok(BlacksmithAccess { call, org: org.to_owned(), repository })
}

/// The template options the setup committed the workflow with (the Tailscale join).
fn workflow_options(credentials: &ProviderCredentials) -> BlacksmithWorkflowOptions {
    let client_id = credential(credentials, BLACKSMITH_CREDENTIAL_KEYS.tailscale_client_id);
    let audience = credential(credentials, BLACKSMITH_CREDENTIAL_KEYS.tailscale_audience);
    let tailscale = client_id
        .zip(audience)
        .map(|(oauth_client_id, audience)| BlacksmithTailscale { oauth_client_id: oauth_client_id.to_owned(), audience: audience.to_owned() });
    BlacksmithWorkflowOptions { tailscale }
}

/// The control repo with its workflows as this build writes them (re-committed when stale).
async fn ready_control_repo(credentials: &ProviderCredentials, access: &BlacksmithAccess) -> Result<ControlRepo> {
    let Some(repo) = get_control_repo(&access.repository, &access.call).await? else {
        return Err(Error::new(format!("Blacksmith: the control repo {} is missing; run the Blacksmith setup again", access.repository)));
    };
    ensure_control_workflows(&repo, &workflow_options(credentials), &access.call).await?;
    Ok(repo)
}

type SizeInfo = BlacksmithSizeInfo<&'static str>;

fn hourly(size: &SizeInfo) -> f64 {
    rt::num::round(size.per_minute_usd * 60.0 * 100.0) / 100.0
}

/// The sizes an OS's runners come in.
fn sizes_of(os: BlacksmithOs) -> Vec<SizeInfo> {
    match os {
        BlacksmithOs::Linux => BLACKSMITH_LINUX_SIZES.iter().map(|size| (*size).into()).collect(),
        BlacksmithOs::Macos => BLACKSMITH_SIZES.iter().map(|size| (*size).into()).collect(),
    }
}

/// The runner label for a kind, size and image (defaults: the OS's default image); fails on unknown values.
fn runner_for(os: BlacksmithOs, size: &str, image: Option<&str>) -> Result<(String, SizeInfo)> {
    let info = sizes_of(os).into_iter().find(|candidate| candidate.id == size);
    let (info, chosen) = match os {
        BlacksmithOs::Linux => {
            let info = info.ok_or_else(|| Error::new(format!("Blacksmith: unknown Linux size {size}")))?;
            let chosen = image.unwrap_or(BLACKSMITH_DEFAULT_LINUX_IMAGE.as_str());
            if !is_blacksmith_linux_image(chosen) {
                return Err(Error::new(format!("Blacksmith: unknown Linux image {chosen}")));
            }
            (info, chosen)
        }
        BlacksmithOs::Macos => {
            let info = info.ok_or_else(|| Error::new(format!("Blacksmith: unknown size {size}")))?;
            let chosen = image.unwrap_or(BLACKSMITH_DEFAULT_IMAGE.as_str());
            if !is_blacksmith_image(chosen) {
                return Err(Error::new(format!("Blacksmith: unknown macOS version {chosen}")));
            }
            (info, chosen)
        }
    };
    Ok((blacksmith_runner_label(info.id, chosen), info))
}

/// "macOS" or "Linux" for a box's run (its runner label; macOS for refs without one).
fn run_os_label(ref_: &ProviderInstanceRef) -> &'static str {
    let os = ref_.get("runner").and_then(Value::as_str).and_then(blacksmith_runner_os);
    if os == Some(BlacksmithOs::Linux) { "Linux" } else { "macOS" }
}

/// The ref's repository and run id.
fn ref_fields(ref_: &ProviderInstanceRef) -> Result<(String, String)> {
    match (ref_.get("repository"), ref_.get("runId")) {
        (Some(Value::String(repository)), Some(run_id @ (Value::String(_) | Value::Number(_)))) => Ok((repository.clone(), json::string(run_id))),
        _ => Err(Error::new("Blacksmith: the box record has no workflow run reference")),
    }
}

fn run_state(run: &WorkflowRun) -> ProviderInstanceState {
    match run.status.as_str() {
        "completed" => ProviderInstanceState::Gone,
        "in_progress" => ProviderInstanceState::Running,
        _ => ProviderInstanceState::Pending,
    }
}

fn completed_detail(run: &WorkflowRun, os: &str) -> String {
    match run.conclusion.as_deref() {
        Some("cancelled") => format!("The {os} run was cancelled"),
        Some("timed_out") => format!("{os} time limit reached"),
        Some("success") => format!("The {os} run ended"),
        Some("failure") => format!("The {os} run failed"),
        conclusion => format!("The {os} run ended ({})", conclusion.unwrap_or("unknown")),
    }
}

/// GitHub answers 404 for a private repo the token cannot see as for a missing one: a run's 404 means it was deleted only while its
/// control repo is still visible. Fails otherwise.
async fn assert_repo_visible(repository: &str, call: &GithubCallOptions, os: &str) -> Result<()> {
    if get_control_repo(repository, call).await?.is_some() {
        return Ok(());
    }
    Err(Error::new(format!(
        "Blacksmith: the control repo {repository} is not visible to the Git hosting account (deleted, renamed, or access removed), so the {os} run's state cannot be confirmed; check it on GitHub"
    )))
}

/// A status without IP or price.
fn status_of(state: ProviderInstanceState, detail: Option<String>) -> ProviderInstanceStatus {
    ProviderInstanceStatus { state, detail, public_ip: None, hourly_usd: None }
}

/// [`blacksmith_adapter`].
struct BlacksmithAdapter;

/// TS `BLACKSMITH_ADAPTER`. It holds no state.
pub fn blacksmith_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(BlacksmithAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for BlacksmithAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Blacksmith
    }
    fn label(&self) -> &str {
        "Blacksmith"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.blacksmith.sh"
    }
    fn credentials_url(&self) -> &str {
        "https://app.blacksmith.sh"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &[]
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "macOS and Linux (x64, with KVM) boxes run as GitHub Actions jobs on Blacksmith in a private repo of your GitHub org. Set it up here with a connected Git hosting account; Blacksmith bills the org.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        Some(BLACKSMITH_MAX_LIFETIME_MINUTES)
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        let access = match github(credentials, options) {
            Ok(access) => access,
            Err(error) => return Ok(Err(error.message().to_owned())),
        };
        let check = async {
            let account = check_github_account(&access.org, &access.call).await?;
            if let Some(problem) = account.problem {
                return Ok(Err(problem));
            }
            if get_control_repo(&access.repository, &access.call).await?.is_none() {
                return Ok(Err(format!("The control repo {} does not exist yet; run the macOS setup", access.repository)));
            }
            Ok(Ok(()))
        };
        match check.await {
            Ok(answer) => Ok(answer),
            Err(error) => {
                options.signal.throw_if_aborted()?;
                if is_auth_error(&error) {
                    return Ok(Err("GitHub rejected the Git hosting account's token".into()));
                }
                Ok(Err(error.message().to_owned()))
            }
        }
    }

    async fn offers(&self, _credentials: &ProviderCredentials, kind: BoxKind, _options: &ProviderCallOptions) -> Result<ProviderOffers> {
        let (os, images): (BlacksmithOs, Vec<(&str, &str)>) = match kind {
            BoxKind::Linux => (BlacksmithOs::Linux, BLACKSMITH_LINUX_IMAGES.iter().map(|image| (image.id.as_str(), image.label)).collect()),
            BoxKind::Macos => (BlacksmithOs::Macos, BLACKSMITH_IMAGES.iter().map(|image| (image.id.as_str(), image.label)).collect()),
            _ => return Ok(ProviderOffers { sizes: Vec::new(), regions: Vec::new(), images: Vec::new(), price_source: BoxPriceSource::Table }),
        };
        Ok(ProviderOffers {
            sizes: sizes_of(os)
                .iter()
                .map(|size| BoxSizeOffer {
                    id: size.id.to_owned(),
                    label: size.label.to_owned(),
                    vcpu: size.vcpu as f64,
                    ram_gb: size.ram_gb as f64,
                    disk_gb: None,
                    gpu: None,
                    hourly_usd: Some(hourly(size)),
                    regions: Vec::new(),
                })
                .collect(),
            regions: vec![BoxRegionOffer { id: BLACKSMITH_REGION.into(), label: "Blacksmith".into(), country: None }],
            images: images.into_iter().map(|(id, label)| BoxImageOffer { id: id.to_owned(), label: label.to_owned() }).collect(),
            price_source: BoxPriceSource::Table,
        })
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        let os = match request.kind {
            BoxKind::Macos => BlacksmithOs::Macos,
            BoxKind::Linux => BlacksmithOs::Linux,
            _ => return Err(Error::new("Blacksmith rents macOS and Linux boxes only")),
        };
        let access = github(credentials, options)?;
        let (runner, size) = runner_for(os, &request.size, request.image.as_deref())?;
        let Some(daemon_url) = request.bootstrap.env.get(ORQ_AGENT_ENV.daemon_url).filter(|url| !url.is_empty()) else {
            return Err(Error::new("Blacksmith: the bootstrap has no daemon URL"));
        };
        let lifetime = request.lifetime_minutes.unwrap_or(BLACKSMITH_MAX_LIFETIME_MINUTES).clamp(1, BLACKSMITH_MAX_LIFETIME_MINUTES);

        let repo = ready_control_repo(credentials, &access).await?;
        let started_at = rt::time::now_ms();
        // The run is named orq-<boxId> by the workflow's run-name, so the reconciler finds it even if this call fails after GitHub
        // accepted the dispatch.
        let dispatch = DispatchBoxRunRequest {
            repository: repo.repository.clone(),
            workflow_file: BLACKSMITH_WORKFLOW_FILE.to_owned(),
            ref_: repo.default_branch,
            inputs: BlacksmithWorkflowInputs {
                box_id: request.box_id.clone(),
                lifetime_minutes: lifetime.to_string(),
                daemon_url: daemon_url.clone(),
                runner: runner.clone(),
                os,
                prepare: match request.prepare {
                    Some(ProviderPrepare::Devices) => BlacksmithPrepare::Devices,
                    Some(ProviderPrepare::None) | None => BlacksmithPrepare::None,
                },
            },
        };
        let run = dispatch_box_run(dispatch, &access.call, Some(DISPATCH_DEADLINE_MS)).await?;
        Ok(ProviderCreateResult {
            ref_: instance_ref([
                ("repository", Some(repo.repository.into())),
                ("runId", Some(run.run_id.to_string().into())),
                ("workflowFile", Some(BLACKSMITH_WORKFLOW_FILE.into())),
                ("runner", Some(runner.into())),
                ("htmlUrl", Some(run.html_url.into())),
            ]),
            hourly_usd: Some(hourly(&size)),
            deadline_at: Some(rt::date::iso(started_at + lifetime * 60_000)),
            ..Default::default()
        })
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        let BlacksmithAccess { call, .. } = github(credentials, options)?;
        let (repository, run_id) = ref_fields(ref_)?;
        let run = get_run(&repository, &run_id, &call).await?;
        let os = run_os_label(ref_);
        let Some(run) = run else {
            assert_repo_visible(&repository, &call, os).await?;
            return Ok(status_of(ProviderInstanceState::Gone, Some(format!("The {os} run was deleted on GitHub"))));
        };
        if run.status == "completed" {
            return Ok(status_of(ProviderInstanceState::Gone, Some(completed_detail(&run, os))));
        }
        // A run is in_progress as soon as GitHub schedules it; the box exists once its job has a runner.
        let jobs = get_run_jobs(&repository, &run_id, &call).await?;
        if jobs.iter().any(|job| job.status == "in_progress") {
            return Ok(status_of(ProviderInstanceState::Running, None));
        }
        Ok(status_of(ProviderInstanceState::Pending, Some(format!("Waiting for a Blacksmith {os} runner"))))
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        let BlacksmithAccess { call, .. } = github(credentials, options)?;
        let (repository, run_id) = ref_fields(ref_)?;
        let Some(run) = get_run(&repository, &run_id, &call).await? else {
            return assert_repo_visible(&repository, &call, run_os_label(ref_)).await;
        };
        if run.status == "completed" {
            return Ok(());
        }
        // A plain cancel first (orq-agent may already be exiting on the service's request), then force.
        cancel_run(&repository, &run_id, &call).await?;
        if wait_run_completed(&repository, &run_id, &call, CANCEL_WAIT_MS).await? != RunWaitOutcome::Timeout {
            return Ok(());
        }
        force_cancel_run(&repository, &run_id, &call).await?;
        if wait_run_completed(&repository, &run_id, &call, FORCE_CANCEL_WAIT_MS).await? == RunWaitOutcome::Timeout {
            return Err(Error::new(format!("Blacksmith: the {} run {run_id} did not stop after a force-cancel", run_os_label(ref_))));
        }
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        let access = github(credentials, options)?;
        // A box run lives at most BLACKSMITH_MAX_LIFETIME_MINUTES plus its queue time.
        let since = Date::from_ms(rt::time::now_ms() - (BLACKSMITH_MAX_LIFETIME_MINUTES + 24 * 60) * 60_000);
        let runs = list_recent_runs(&access.repository, BLACKSMITH_WORKFLOW_FILE, &access.call, since).await?;
        Ok(runs
            .into_iter()
            .filter(|run| run.status != "completed" && run.display_title.starts_with("orq-"))
            .map(|run| ProviderManagedInstance {
                state: run_state(&run),
                ref_: instance_ref([
                    ("repository", Some(access.repository.as_str().into())),
                    ("runId", Some(run.id.to_string().into())),
                    ("workflowFile", Some(BLACKSMITH_WORKFLOW_FILE.into())),
                    ("htmlUrl", Some(run.html_url.into())),
                ]),
                box_id: box_id_from_instance_name(&run.display_title),
                name: run.display_title,
                created_at: Some(run.created_at),
            })
            .collect())
    }
}

// Device caches (Devices phase 2 §2 goal 6)

/// What [`dispatch_device_cache_warm`] builds the caches for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmRequest {
    pub os: BlacksmithOs,
    /// A size id of the OS (default: `8vcpu` on Linux, `6vcpu` on macOS).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// An image id of the OS (default: the OS's default image, the one device hosts use).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// A dispatched device-cache run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmRun {
    /// The workflow run id ([`device_cache_warm_status`] takes it).
    pub run_id: String,
    pub html_url: Option<String>,
    pub runner: String,
}

rt::string_enum! {
    /// [`DeviceCacheWarmStatus::state`]: `queued` until a runner picks the job up; `gone` when the run no longer exists.
    pub enum DeviceCacheWarmState { Queued = "queued", Running = "running", Completed = "completed", Gone = "gone" }
}

/// How a device-cache run stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmStatus {
    pub run_id: String,
    pub state: DeviceCacheWarmState,
    /// GitHub's conclusion once completed: `success` means the caches exist now.
    pub conclusion: Option<String>,
    pub html_url: Option<String>,
}

/// Start the device-cache workflow for one OS (re-committing the control repo's workflows first when they are stale). Builds and
/// saves what is missing; caches that exist are only looked up. Bills the org for the run's minutes.
pub async fn dispatch_device_cache_warm(
    credentials: &ProviderCredentials,
    request: &DeviceCacheWarmRequest,
    options: &ProviderCallOptions,
) -> Result<DeviceCacheWarmRun> {
    let access = github(credentials, options)?;
    let size = request.size.as_deref().unwrap_or(device_cache_default_size(request.os));
    let (runner, _) = runner_for(request.os, size, request.image.as_deref())?;
    let repo = ready_control_repo(credentials, &access).await?;
    let inputs = BlacksmithDeviceCacheInputs { request_id: rt::crypto::random_uuid(), os: request.os, runner: runner.clone() };
    let dispatch = DispatchWorkflowRunRequest {
        repository: repo.repository,
        workflow_file: BLACKSMITH_DEVICE_CACHE_WORKFLOW_FILE.to_owned(),
        ref_: repo.default_branch,
        inputs: json::from_value(json::to_value(&inputs))?,
        run_name: format!("orq-cache-{}-{}", inputs.os, inputs.request_id),
    };
    let run = dispatch_workflow_run(dispatch, &access.call, Some(DISPATCH_DEADLINE_MS)).await?;
    Ok(DeviceCacheWarmRun { run_id: run.run_id.to_string(), html_url: run.html_url, runner })
}

/// A device-cache run's state (one GitHub call).
pub async fn device_cache_warm_status(credentials: &ProviderCredentials, run_id: &str, options: &ProviderCallOptions) -> Result<DeviceCacheWarmStatus> {
    let BlacksmithAccess { call, repository, .. } = github(credentials, options)?;
    let Some(run) = get_run(&repository, run_id, &call).await? else {
        assert_repo_visible(&repository, &call, "device cache").await?;
        return Ok(DeviceCacheWarmStatus { run_id: run_id.to_owned(), state: DeviceCacheWarmState::Gone, conclusion: None, html_url: None });
    };
    let (state, conclusion) = match run.status.as_str() {
        "completed" => (DeviceCacheWarmState::Completed, run.conclusion),
        "in_progress" => (DeviceCacheWarmState::Running, None),
        _ => (DeviceCacheWarmState::Queued, None),
    };
    Ok(DeviceCacheWarmStatus { run_id: run_id.to_owned(), state, conclusion, html_url: Some(run.html_url) })
}

#[cfg(test)]
#[path = "blacksmith_test.rs"]
mod blacksmith_test;
