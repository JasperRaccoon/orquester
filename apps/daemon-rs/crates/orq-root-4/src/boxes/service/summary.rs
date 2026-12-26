//! Port of apps/daemon/src/boxes/service/summary.ts
//!
//! Box records → the [`BoxSummary`]/[`BoxesTotals`] views (spec §8.10). Costs are estimates: uptime (creation to destruction, or now)
//! × the hourly price recorded at creation.
use orq_api_5::api_pkg::{
    BOX_SETUP_STEP_IDS, BoxDestroyedReason, BoxLentAccount, BoxLentAccountStatus, BoxPurpose, BoxSetupStepId, BoxState, BoxSummary, BoxesTotals,
};
use orq_boxes_1::boxes::contracts::BoxProviderRegistry;
use orq_config_3::config_pkg::{StoredAccountLend, StoredBox, StoredBoxSetupStep};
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

/// Uptime × hourly price, in USD. A box with no price, or no instance, costs 0 in the estimate.
pub fn estimated_cost_usd(record: &StoredBox, now: i64) -> f64 {
    todo!()
}

/// Start of the UTC calendar month `now` falls in (epoch ms).
pub fn utc_month_start(now: i64) -> i64 {
    todo!()
}

/// The part of the box's uptime inside this UTC month × its hourly price.
pub fn month_cost_usd(record: &StoredBox, now: i64) -> f64 {
    todo!()
}

/// The counts and costs of all the records.
pub fn boxes_totals(records: &[Rc<StoredBox>], now: i64) -> BoxesTotals {
    todo!()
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
    todo!()
}

/// The record's active lends as the API shows them: ended ones wait only for their cleanup.
pub fn lent_accounts_of(record: &StoredBox, runtime: &BoxLendRuntimeLookup) -> Vec<BoxLentAccount> {
    todo!()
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
    todo!()
}
