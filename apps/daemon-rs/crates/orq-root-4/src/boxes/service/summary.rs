//! Port of apps/daemon/src/boxes/service/summary.ts
//!
//! Box records → the [`BoxSummary`]/[`BoxesTotals`] views (spec §8.10). Costs are estimates: uptime (creation to destruction, or now)
//! × the hourly price recorded at creation.
use crate::agent_account_paths::ACCOUNT_ID_PATTERN;
use orq_api_5::api_pkg::{
    BOX_SETUP_STEP_IDS, BoxArch, BoxByoInfo, BoxDestroyedReason, BoxKind, BoxLendAgent, BoxLentAccount, BoxLentAccountStatus, BoxOs, BoxProjectRef,
    BoxProviderId, BoxPurpose, BoxSetupStep, BoxSetupStepId, BoxSetupStepState, BoxState, BoxSummary, BoxesTotals,
};
use orq_boxes_1::boxes::contracts::BoxProviderRegistry;
use orq_config_3::config_pkg::{StoredAccountLend, StoredBox, StoredBoxSetupStep, parse_stored_account_lends};
use rt::{date, json, num};
use serde_json::Value;
use std::rc::Rc;

const HOUR_MS: f64 = 3_600_000.0;

/// The type of [`SETUP_STEP_LABELS`]: `SETUP_STEP_LABELS[id]`.
pub struct SetupStepLabels(());
/// `Record<BoxSetupStepId, string>`: `SETUP_STEP_LABELS[BoxSetupStepId::Create]`.
pub static SETUP_STEP_LABELS: SetupStepLabels = SetupStepLabels(());
impl SetupStepLabels {
    /// A step's label.
    pub const fn get(&self, id: BoxSetupStepId) -> &'static str {
        match id {
            BoxSetupStepId::Create => "Create the machine",
            BoxSetupStepId::Connect => "Wait for orq-agent to connect",
            BoxSetupStepId::Devices => "Prepare the device tools",
            BoxSetupStepId::Paths => "Create the host paths",
            BoxSetupStepId::Config => "Sync agent configuration",
            BoxSetupStepId::Tooling => "Install plugin tooling",
            BoxSetupStepId::Clone => "Clone the repository",
            BoxSetupStepId::Toolchain => "Install the toolchain",
            BoxSetupStepId::Agents => "Install the agent CLIs",
            BoxSetupStepId::Ready => "Ready",
        }
    }
}
impl std::ops::Index<BoxSetupStepId> for SetupStepLabels {
    type Output = str;
    fn index(&self, id: BoxSetupStepId) -> &str {
        self.get(id)
    }
}

/// The steps a box runs: create/connect/ready for a temporary one, create/connect/devices/ready for a device host (devices spec
/// §6.3), none for an idle bring-your-own machine (pairing is its state, not a setup), every other step for a project box.
pub fn setup_step_ids(purpose: BoxPurpose) -> Vec<BoxSetupStepId> {
    use BoxSetupStepId::{Connect, Create, Devices, Ready};
    match purpose {
        BoxPurpose::Machine => vec![],
        BoxPurpose::Temporary => vec![Create, Connect, Ready],
        BoxPurpose::DeviceHost => vec![Create, Connect, Devices, Ready],
        BoxPurpose::Project => BOX_SETUP_STEP_IDS.iter().copied().filter(|id| *id != Devices).collect(),
    }
}

/// A record's purpose as the API names it: one this build does not know reads as `project`.
fn purpose_of(record: &StoredBox) -> BoxPurpose {
    BoxPurpose::parse(&record.purpose).unwrap_or(BoxPurpose::Project)
}
/// The steps of a new record, all pending.
pub fn initial_stored_setup(purpose: BoxPurpose) -> Vec<StoredBoxSetupStep> {
    let step = |id: BoxSetupStepId| StoredBoxSetupStep {
        id: id.as_str().into(),
        label: SETUP_STEP_LABELS[id].into(),
        state: "pending".into(),
        started_at: Some(None),
        finished_at: Some(None),
        message: Some(None),
        extra: Default::default(),
    };
    setup_step_ids(purpose).into_iter().map(step).collect()
}

/// Whether an unknown value is a [`BoxState`] (`BoxState::parse` gives a string's).
pub fn is_box_state(value: &Value) -> bool {
    BoxState::from_value(value).is_some()
}

/// Whether an unknown value is a [`BoxDestroyedReason`] (`BoxDestroyedReason::parse` gives a string's).
pub fn is_destroyed_reason(value: &Value) -> bool {
    BoxDestroyedReason::from_value(value).is_some()
}

/// Whether the box may still exist at its provider (anything but `destroyed`; unknown states count as live).
pub fn is_active_record(record: &StoredBox) -> bool {
    record.state != "destroyed"
}

fn epoch(iso: Option<&str>) -> Option<i64> {
    json::non_empty(iso).and_then(date::parse_ms)
}

fn destroyed_at(record: &StoredBox) -> Option<i64> {
    epoch(record.destroyed_at.as_ref().and_then(Option::as_deref))
}

/// A destroyed box with no `provider_ref` never had an instance: its create call failed (an unconfirmed create the destroy found an
/// instance for records that instance's ref), so nothing was billed.
fn never_created(record: &StoredBox) -> bool {
    record.state == "destroyed" && record.provider_ref.is_none()
}

fn round_usd(value: f64) -> f64 {
    num::round(value * 10_000.0) / 10_000.0
}
/// Uptime × hourly price, in USD. A box with no price, or no instance, costs 0 in the estimate.
pub fn estimated_cost_usd(record: &StoredBox, now: i64) -> f64 {
    if never_created(record) {
        return 0.0;
    }
    let (Some(hourly), Some(start)) = (record.hourly_usd.flatten(), epoch(Some(&record.created_at))) else { return 0.0 };
    let end = destroyed_at(record).unwrap_or(now);
    round_usd((end - start).max(0) as f64 / HOUR_MS * hourly)
}

/// Start of the UTC calendar month `now` falls in (epoch ms).
pub fn utc_month_start(now: i64) -> i64 {
    let fields = date::fields(now as f64);
    date::utc(fields.year, fields.month, 1, 0, 0, 0, 0)
}

/// The part of the box's uptime inside this UTC month × its hourly price.
pub fn month_cost_usd(record: &StoredBox, now: i64) -> f64 {
    if never_created(record) {
        return 0.0;
    }
    let (Some(hourly), Some(created)) = (record.hourly_usd.flatten(), epoch(Some(&record.created_at))) else { return 0.0 };
    let start = created.max(utc_month_start(now));
    let end = destroyed_at(record).unwrap_or(now).min(now);
    if end > start { (end - start) as f64 / HOUR_MS * hourly } else { 0.0 }
}

/// The counts and costs of all the records.
pub fn boxes_totals(records: &[Rc<StoredBox>], now: i64) -> BoxesTotals {
    let mut active_count = 0;
    let mut hourly_usd = 0.0;
    let mut month = 0.0;
    for record in records {
        // An idle machine of the owner's is not a box running for anything.
        if is_active_record(record) && record.purpose != "machine" {
            active_count += 1;
            hourly_usd += record.hourly_usd.flatten().unwrap_or(0.0);
        }
        month += month_cost_usd(record, now);
    }
    BoxesTotals { active_count, hourly_usd: round_usd(hourly_usd), month_estimated_usd: round_usd(month) }
}

fn setup_of(record: &StoredBox) -> Vec<BoxSetupStep> {
    let step = |id: BoxSetupStepId| {
        let stored = record.setup.iter().flatten().rev().find(|step| step.id == id.as_str());
        BoxSetupStep {
            id,
            label: stored.map_or_else(|| SETUP_STEP_LABELS[id].to_owned(), |step| step.label.clone()),
            state: stored.and_then(|step| BoxSetupStepState::parse(&step.state)).unwrap_or(BoxSetupStepState::Pending),
            started_at: stored.and_then(|step| step.started_at.clone().flatten()),
            finished_at: stored.and_then(|step| step.finished_at.clone().flatten()),
            message: stored.and_then(|step| step.message.clone().flatten()),
        }
    };
    setup_step_ids(purpose_of(record)).into_iter().map(step).collect()
}

fn project_ref(record: &StoredBox) -> Option<BoxProjectRef> {
    let project = record.project.as_ref()?.as_ref()?;
    Some(BoxProjectRef { workspace: project.workspace.clone(), name: project.name.clone(), path: project.path.clone() })
}

/// What a lend's record does not hold: its state right now (`boxes/lends`). Never a token.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxLendRuntime {
    pub status: BoxLentAccountStatus,
    pub status_message: Option<String>,
    pub token_expires_at: Option<String>,
    pub home: String,
}

/// Asks the lends module about one lend of a record.
pub type BoxLendRuntimeLookup = Rc<dyn Fn(&StoredBox, &StoredAccountLend) -> BoxLendRuntime>;

/// The lends of a record this build acts on. One that does not parse, of an agent it does not know, or whose ids are not the shape
/// they are made in stays in the record, unread: its ids become paths on a box, so nothing else ever reaches a file or a keeper.
pub fn usable_lends(record: Option<&StoredBox>) -> Vec<StoredAccountLend> {
    let usable = |lend: &StoredAccountLend| {
        BoxLendAgent::parse(&lend.agent).is_some() && ACCOUNT_ID_PATTERN.test(&lend.id) && ACCOUNT_ID_PATTERN.test(&lend.account_id)
    };
    parse_stored_account_lends(record.and_then(|record| record.account_lends.as_ref())).into_iter().filter(usable).collect()
}

/// The record's active lends as the API shows them: ended ones wait only for their cleanup.
pub fn lent_accounts_of(record: &StoredBox, runtime: &BoxLendRuntimeLookup) -> Vec<BoxLentAccount> {
    let mut lent = Vec::new();
    for lend in usable_lends(Some(record)) {
        let ended = lend.ended_at.as_ref().and_then(Option::as_deref).is_some_and(|at| !at.is_empty());
        let Some(agent) = BoxLendAgent::parse(&lend.agent).filter(|_| !ended) else { continue };
        let now = runtime(record, &lend);
        lent.push(BoxLentAccount {
            id: lend.id,
            account_id: lend.account_id,
            agent,
            label: lend.label,
            thread_id: lend.thread_id.flatten(),
            purpose_note: lend.purpose_note.unwrap_or_default(),
            created_at: lend.created_at,
            expires_at: lend.expires_at,
            token_expires_at: now.token_expires_at,
            status: now.status,
            status_message: now.status_message,
            home: now.home,
        });
    }
    lent
}

/// What [`to_box_summary`] needs besides the record.
#[derive(Clone)]
pub struct BoxSummaryOptions {
    pub providers: BoxProviderRegistry,
    pub connected: bool,
    /// Epoch ms.
    pub now: i64,
    /// Without it the summary lists no lends.
    pub lend_runtime: Option<BoxLendRuntimeLookup>,
}

/// The summary of one record, or `None` when the record names a kind, provider or state this build does not know (it is kept in the
/// store, just not shown).
pub fn to_box_summary(record: &StoredBox, options: &BoxSummaryOptions) -> Option<BoxSummary> {
    let kind = BoxKind::parse(&record.kind)?;
    let provider = BoxProviderId::parse(&record.provider)?;
    let state = BoxState::parse(&record.state)?;
    let adapter = options.providers.get(&provider);
    let lent_accounts = options.lend_runtime.as_ref().map_or_else(Vec::new, |runtime| lent_accounts_of(record, runtime));
    let text = |field: &Option<Option<String>>| field.clone().flatten();
    let pairing = state == BoxState::Pairing && record.pairing_code_hash.as_deref().is_some_and(|hash| !hash.is_empty());
    Some(BoxSummary {
        id: record.id.clone(),
        purpose: purpose_of(record),
        kind,
        provider,
        provider_label: adapter.map_or(record.provider.as_str(), |adapter| adapter.label()).to_owned(),
        region: record.region.clone(),
        region_label: record.region_label.as_ref().unwrap_or(&record.region).clone(),
        size: record.size.clone(),
        size_label: record.size_label.as_ref().unwrap_or(&record.size).clone(),
        image: text(&record.image),
        os: text(&record.os).and_then(|os| BoxOs::parse(&os)),
        arch: text(&record.arch).and_then(|arch| BoxArch::parse(&arch)),
        kvm: record.kvm,
        state,
        state_reason: text(&record.state_reason),
        destroyed_reason: text(&record.destroyed_reason).and_then(|reason| BoxDestroyedReason::parse(&reason)),
        hourly_usd: record.hourly_usd.flatten(),
        estimated_cost_usd: estimated_cost_usd(record, options.now),
        created_at: record.created_at.clone(),
        ready_at: text(&record.ready_at),
        deadline_at: text(&record.deadline_at),
        destroyed_at: text(&record.destroyed_at),
        connected: state != BoxState::Destroyed && options.connected,
        last_seen_at: text(&record.last_seen_at),
        project: project_ref(record),
        thread_id: text(&record.thread_id),
        purpose_note: text(&record.purpose_note),
        setup: setup_of(record),
        device_host: record.device_host,
        byo: (provider == BoxProviderId::Byo).then(|| BoxByoInfo {
            name: record.machine_name.as_ref().unwrap_or(&record.name).clone(),
            pairing_expires_at: record.pairing_expires_at.clone().filter(|_| pairing),
        }),
        lent_accounts: if lent_accounts.is_empty() { None } else { Some(lent_accounts) },
        ssh_alias: None,
        ssh_command: None,
    })
}
