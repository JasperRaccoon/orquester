//! Port of apps/daemon/src/workflows/agent/select.test.ts
use super::*;
use orq_api_5::api_pkg::{AgentAccountAgent, AgentAccountDefaults, UsageAggregate, UsageAggregateStrategy};
use orq_config_3::config_pkg::{AccountPolicyScopedRule, AgentModelOption, AgentModelOptionValue};
use std::sync::LazyLock;

/// 2026-09-28T12:00:00.000Z
const NOW: i64 = 1_790_596_800_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

fn at(ms: i64) -> String {
    date::iso(NOW + ms)
}
fn fresh() -> String {
    at(-2 * MIN)
}

fn account(agent: AgentAccountAgent, id: &str, label: &str) -> AgentAccount {
    AgentAccount { id: id.into(), agent, label: label.into(), created_at: at(-DAY), imported_at: at(-DAY), ..Default::default() }
}
fn claude(id: &str) -> AgentAccount {
    account(AgentAccountAgent::Claude, id, id)
}

/// A window: percent, and when it resets (ms from now).
type Window = (f64, i64);

fn window((percent, resets_in): Window) -> UsageWindow {
    UsageWindow { percent, resets_at: Some(at(resets_in)), ..Default::default() }
}
fn row(id: &str, label: &str, session: Option<Window>, weekly: Option<Window>) -> UsageAccount {
    UsageAccount {
        id: id.into(),
        label: Some(label.into()),
        available: true,
        session: session.map(window),
        weekly: weekly.map(window),
        as_of: Some(fresh()),
        ..Default::default()
    }
}
fn scoped(label: &str, spec: Window) -> Option<Vec<ScopedUsageWindow>> {
    Some(vec![ScopedUsageWindow { window: window(spec), label: label.into() }])
}

fn agent_row(id: &str, accounts: Vec<UsageAccount>) -> AgentUsage {
    let aggregate =
        UsageAggregate { strategy: UsageAggregateStrategy::WorstAccount, account_count: accounts.len() as i64, stale_account_count: None };
    AgentUsage {
        id: id.into(),
        available: true,
        as_of: Some(fresh()),
        accounts: Some(accounts),
        aggregate: Some(aggregate),
        ..Default::default()
    }
}
fn usage_of(agents: Vec<AgentUsage>) -> UsageResponse {
    UsageResponse { agents }
}

// The owner's example.
fn claude_accounts() -> Vec<AgentAccount> {
    [
        ("a-jasperclaude", "jasperclaude"),
        ("a-arakuma", "arakuma.panama"),
        ("a-eduard", "therealeduard465"),
        ("a-jasperinuwu", "jasperinuwu"),
    ]
    .map(|(id, label)| account(AgentAccountAgent::Claude, id, label))
    .into()
}
fn claude_usage() -> AgentUsage {
    agent_row(
        "claude",
        vec![
            row("a-jasperclaude", "jasperclaude", Some((15.0, 2 * HOUR)), Some((63.0, 4 * DAY + 2 * HOUR))),
            row("a-arakuma", "arakuma.panama", None, Some((16.0, 5 * DAY + 8 * HOUR))),
            UsageAccount {
                scoped_windows: scoped("Fable", (48.0, DAY + 2 * HOUR)),
                ..row("a-eduard", "therealeduard465", None, Some((90.0, DAY + 2 * HOUR)))
            },
            row("a-jasperinuwu", "jasperinuwu", Some((3.0, 4 * HOUR)), Some((0.0, 6 * DAY + 22 * HOUR))),
        ],
    )
}
static CLAUDE_USAGE: LazyLock<UsageResponse> = LazyLock::new(|| usage_of(vec![claude_usage()]));
static CLAUDE_ACCOUNTS: LazyLock<AgentAccountsResponse> = LazyLock::new(|| accounts_of(claude_accounts()));
static NO_COOLDOWNS: LazyLock<IndexMap<String, AccountCooldown>> = LazyLock::new(IndexMap::new);

fn accounts_of(accounts: Vec<AgentAccount>) -> AgentAccountsResponse {
    AgentAccountsResponse { accounts, defaults: AgentAccountDefaults::default() }
}

fn entry(agent: &str, model: &str, accounts: AccountPolicy) -> AgentChainEntry {
    AgentChainEntry { agent: agent.into(), model: model.into(), accounts, ..Default::default() }
}
fn default_policy() -> AccountPolicy {
    AccountPolicy::default()
}
fn soonest_reset() -> AccountPolicy {
    AccountPolicy { strategy: AccountPolicyStrategy::SoonestReset, ..default_policy() }
}
fn names(names: &[&str]) -> Option<Vec<String>> {
    Some(names.iter().map(|name| (*name).to_owned()).collect())
}
fn keys(keys: &[&str]) -> IndexSet<String> {
    keys.iter().map(|key| (*key).to_owned()).collect()
}

/// The owner's accounts and usage, over `chain`.
fn input(chain: &[AgentChainEntry]) -> SelectAccountInput<'_> {
    SelectAccountInput {
        chain,
        usage: &CLAUDE_USAGE,
        accounts: &CLAUDE_ACCOUNTS,
        cooldowns: &NO_COOLDOWNS,
        now: Date::from_ms(NOW),
        exclude: None,
        unusable: None,
        only_chain_index: None,
    }
}

fn cooldown_set(until_ms: i64, reason: AccountCooldownReason, set_at_ms: i64) -> AccountCooldown {
    AccountCooldown { until: at(until_ms), reason, set_at: at(set_at_ms), detail: None, extra: Default::default() }
}
fn cooldown(until_ms: i64) -> AccountCooldown {
    cooldown_set(until_ms, AccountCooldownReason::UsageLimit, -MIN)
}
fn cooling<const N: usize>(entries: [(&str, AccountCooldown); N]) -> IndexMap<String, AccountCooldown> {
    entries.into_iter().map(|(key, cooldown)| (key.to_owned(), cooldown)).collect()
}

fn chosen_id(decision: &AccountSelectionDecision) -> Option<&str> {
    decision.chosen.as_ref().map(|chosen| chosen.account_id.as_str())
}
fn chosen_label(decision: &AccountSelectionDecision) -> Option<&str> {
    decision.chosen.as_ref()?.account_label.as_deref()
}
/// `[accountId, why]` of every skip.
fn skips(decision: &AccountSelectionDecision) -> Vec<(&str, &str)> {
    decision.skipped.iter().map(|skip| (skip.account_id.as_str(), skip.why.as_str())).collect()
}
/// `[agent, accountId, why]` of every skip.
fn agent_skips(decision: &AccountSelectionDecision) -> Vec<(&str, &str, &str)> {
    decision.skipped.iter().map(|skip| (skip.agent.as_str(), skip.account_id.as_str(), skip.why.as_str())).collect()
}

/// owner's example: soonest weekly reset under 85% picks jasperclaude and skips therealeduard465
#[test]
fn owners_example_soonest_weekly_reset_under_85() {
    assert_eq!(at(0), "2026-09-28T12:00:00.000Z");
    let decision =
        select_account(input(&[entry("claude", "claude-opus-5", AccountPolicy { max_weekly_pct: Some(85.0), ..soonest_reset() })]));
    let chosen = decision.chosen.as_ref().unwrap();
    assert_eq!(chosen.account_id, "a-jasperclaude");
    assert_eq!(chosen.account_label.as_deref(), Some("jasperclaude"));
    assert_eq!(chosen.chain_index, 0);
    assert_eq!(chosen.agent, "claude");
    assert_eq!(decision.usage_as_of, Some(fresh()));
    assert_eq!(skips(&decision), [("a-eduard", "threshold")]);
}

/// soonest-reset without a threshold takes the earliest weekly reset
#[test]
fn soonest_reset_without_a_threshold() {
    let decision = select_account(input(&[entry("claude", "m", soonest_reset())]));
    assert_eq!(chosen_label(&decision), Some("therealeduard465"));
    assert_eq!(decision.skipped, []);
}

/// soonest-reset on the session window: unknown resets go last
#[test]
fn soonest_reset_on_the_session_window() {
    let policy = AccountPolicy { soonest_reset_window: AccountPolicyResetWindow::Session, ..soonest_reset() };
    let decision = select_account(input(&[entry("claude", "m", policy)]));
    assert_eq!(chosen_label(&decision), Some("jasperclaude"), "session resets in 2h, before jasperinuwu's 4h; the others have no session window");
}

/// least-used (max) picks jasperinuwu
#[test]
fn least_used_picks_jasperinuwu() {
    let decision = select_account(input(&[entry("claude", "m", AccountPolicy { max_weekly_pct: Some(85.0), ..default_policy() })]));
    assert_eq!(chosen_label(&decision), Some("jasperinuwu"));
}

/// least-used ties break on the soonest weekly reset, then the label
#[test]
fn least_used_ties_break_on_reset_then_label() {
    let usage = usage_of(vec![agent_row(
        "claude",
        vec![
            row("x", "zeta", None, Some((20.0, 3 * DAY))),
            row("y", "alpha", None, Some((20.0, 5 * DAY))),
            row("z", "beta", None, Some((20.0, 5 * DAY))),
        ],
    )]);
    let labelled = |id: &str, label: &str| account(AgentAccountAgent::Claude, id, label);
    let accounts = accounts_of(vec![labelled("y", "alpha"), labelled("z", "beta"), labelled("x", "zeta")]);
    let chain = [entry("claude", "m", AccountPolicy { least_used_metric: AccountPolicyUsageMetric::Weekly, ..default_policy() })];
    let selection = SelectAccountInput { usage: &usage, accounts: &accounts, ..input(&chain) };
    assert_eq!(chosen_id(&select_account(selection)), Some("x"));
    let exclude = keys(&["claude:x"]);
    assert_eq!(chosen_id(&select_account(SelectAccountInput { exclude: Some(&exclude), ..selection })), Some("y"));
}

/// fixed order [therealeduard465, jasperclaude] under 85% weekly picks jasperclaude — by label or by id
#[test]
fn fixed_order_by_label_or_by_id() {
    let fixed = |accounts: &[&str]| AccountPolicy { strategy: AccountPolicyStrategy::Fixed, accounts: names(accounts), ..default_policy() };
    for accounts in [["therealeduard465", "jasperclaude"], ["a-eduard", "a-jasperclaude"]] {
        let decision = select_account(input(&[entry("claude", "m", AccountPolicy { max_weekly_pct: Some(85.0), ..fixed(&accounts) })]));
        assert_eq!(chosen_id(&decision), Some("a-jasperclaude"));
        assert_eq!(skips(&decision), [("a-eduard", "threshold")]);
    }
    // Without the threshold the fixed order's first wins, however used it is.
    let first = select_account(input(&[entry("claude", "m", fixed(&["therealeduard465", "jasperclaude"]))]));
    assert_eq!(chosen_label(&first), Some("therealeduard465"));
}

/// an allow-list filters the family, and names what it cannot find
#[test]
fn an_allow_list_filters_the_family() {
    let policy = AccountPolicy { accounts: names(&["jasperclaude", "arakuma.panama", "ghost"]), ..default_policy() };
    let decision = select_account(input(&[entry("claude", "m", policy)]));
    assert_eq!(chosen_label(&decision), Some("arakuma.panama"), "least used of the two allowed");
    assert_eq!(skips(&decision), [("ghost", "unavailable")]);
}

/// a scoped threshold applies only to the models it names
#[test]
fn a_scoped_threshold_applies_only_to_its_models() {
    let rule = |label: &str, only_for_models| {
        Some(vec![AccountPolicyScopedRule { label: label.into(), max_pct: 40.0, only_for_models, ..Default::default() }])
    };
    let select = |model: &str, scoped| select_account(input(&[entry("claude", model, AccountPolicy { scoped, ..soonest_reset() })]));
    let opus = select("claude-opus-5", rule("Fable", names(&["claude-fable-5"])));
    assert_eq!(chosen_label(&opus), Some("therealeduard465"));
    let fable = select("claude-fable-5", rule("Fable", names(&["claude-fable-5"])));
    assert_eq!(chosen_label(&fable), Some("jasperclaude"));
    assert_eq!(skips(&fable), [("a-eduard", "threshold")]);
    // No only_for_models: every model.
    let all = select("claude-opus-5", rule("fable", None));
    assert_eq!(chosen_label(&all), Some("jasperclaude"));
}

/// a window at 100% is always burnt; a burnt scoped window stops only the models it covers
#[test]
fn a_window_at_100_is_always_burnt() {
    let usage = usage_of(vec![agent_row(
        "claude",
        vec![
            row("a", "a", Some((100.0, HOUR)), Some((10.0, 3 * DAY))),
            UsageAccount { scoped_windows: scoped("Fable", (100.0, 2 * DAY)), ..row("b", "b", None, Some((30.0, 4 * DAY))) },
        ],
    )]);
    let accounts = accounts_of(vec![claude("a"), claude("b")]);
    let select =
        |model: &str| select_account(SelectAccountInput { usage: &usage, accounts: &accounts, ..input(&[entry("claude", model, default_policy())]) });
    let opus = select("claude-opus-5");
    assert_eq!(chosen_id(&opus), Some("b"));
    assert_eq!(skips(&opus), [("a", "threshold")]);
    let fable = select("claude-fable-5");
    assert_eq!(fable.chosen, None);
    assert_eq!(skips(&fable), [("a", "threshold"), ("b", "threshold")]);
    assert_eq!(fable.earliest_reset_at, Some(at(HOUR)));
}

/// expired windows are ignored: a pre-reset 100% no longer blocks
#[test]
fn expired_windows_are_ignored() {
    let usage = usage_of(vec![agent_row("claude", vec![row("a", "a", Some((100.0, -MIN)), Some((100.0, -HOUR)))])]);
    let accounts = accounts_of(vec![claude("a")]);
    let chain = [entry("claude", "m", AccountPolicy { max_weekly_pct: Some(50.0), ..default_policy() })];
    let decision = select_account(SelectAccountInput { usage: &usage, accounts: &accounts, ..input(&chain) });
    assert_eq!(chosen_id(&decision), Some("a"));
}

/// unknown usage is tried after every known account — or dropped with unknownUsage: exclude
#[test]
fn unknown_usage_is_tried_last_or_dropped() {
    let usage = usage_of(vec![agent_row(
        "claude",
        vec![
            row("known", "known", None, Some((70.0, 3 * DAY))),
            UsageAccount { available: false, ..row("off", "off", None, Some((1.0, 3 * DAY))) },
            UsageAccount { as_of: Some(at(-30 * MIN)), ..row("old", "old", None, Some((2.0, 3 * DAY))) },
            // "missing" has no row at all
        ],
    )]);
    let accounts = accounts_of(["missing", "off", "old", "known"].map(claude).into());
    let select =
        |policy| select_account(SelectAccountInput { usage: &usage, accounts: &accounts, ..input(&[entry("claude", "m", policy)]) });
    assert_eq!(chosen_id(&select(default_policy())), Some("known"));

    // The known one is over the threshold: an unknown one still runs rather than nothing.
    let blocked = select(AccountPolicy { max_weekly_pct: Some(50.0), ..default_policy() });
    assert_eq!(chosen_id(&blocked), Some("missing"));

    let excluded =
        select(AccountPolicy { max_weekly_pct: Some(50.0), unknown_usage: AccountPolicyUnknownUsage::Exclude, ..default_policy() });
    assert_eq!(excluded.chosen, None);
    assert_eq!(
        skips(&excluded),
        [("missing", "unknownUsage"), ("off", "unknownUsage"), ("old", "unknownUsage"), ("known", "threshold")]
    );
    assert_eq!(excluded.earliest_reset_at, Some(at(3 * DAY)));
}

/// needsReauth, cooldowns and the exclude set drop candidates
#[test]
fn reauth_cooldowns_and_exclusions_drop_candidates() {
    let mut accounts = accounts_of(claude_accounts());
    accounts.accounts[1].needs_reauth = true;
    let cooldowns = cooling([("claude:a-jasperinuwu", cooldown(3 * HOUR)), ("codex:a-jasperclaude", cooldown(HOUR))]);
    let exclude = keys(&["claude:a-eduard"]);
    let chain = [entry("claude", "m", default_policy())];
    let decision =
        select_account(SelectAccountInput { accounts: &accounts, cooldowns: &cooldowns, exclude: Some(&exclude), ..input(&chain) });
    assert_eq!(chosen_label(&decision), Some("jasperclaude"), "a codex-keyed cooldown does not touch the claude account");
    let labels: Vec<_> = decision.skipped.iter().map(|skip| (skip.label.as_deref().unwrap(), skip.why.as_str())).collect();
    assert_eq!(labels, [("arakuma.panama", "needsReauth"), ("therealeduard465", "unavailable"), ("jasperinuwu", "cooldown")]);
}

/// a usage-limit cooldown ends once a later usage reading shows the account under its limits again (a banked reset)
#[test]
fn a_later_reading_under_the_limit_ends_a_cooldown() {
    let policy = AccountPolicy { strategy: AccountPolicyStrategy::Fixed, accounts: names(&["a-eduard"]), ..default_policy() };
    let only = [entry("claude", "m", policy)];
    let select = |set_ago_ms: i64, reason, usage: &UsageResponse| {
        let cooldowns = cooling([("claude:a-eduard", cooldown_set(4 * DAY, reason, -set_ago_ms))]);
        select_account(SelectAccountInput { usage, cooldowns: &cooldowns, ..input(&only) })
    };
    // Limited two hours ago; read two minutes ago at 90% weekly: the limit was reset.
    assert_eq!(chosen_id(&select(2 * HOUR, AccountCooldownReason::UsageLimit, &CLAUDE_USAGE)), Some("a-eduard"));
    // The reading predates the rejection: it says nothing about it.
    assert_eq!(select(MIN, AccountCooldownReason::UsageLimit, &CLAUDE_USAGE).chosen, None);
    // A failed sign-in is no usage limit: a reading never ends it.
    assert_eq!(select(2 * HOUR, AccountCooldownReason::Auth, &CLAUDE_USAGE).chosen, None);
    // Still at the limit when read.
    let full = usage_of(vec![agent_row("claude", vec![row("a-eduard", "therealeduard465", None, Some((100.0, DAY)))])]);
    assert_eq!(select(2 * HOUR, AccountCooldownReason::UsageLimit, &full).chosen, None);
}

/// an expired cooldown no longer counts
#[test]
fn an_expired_cooldown_no_longer_counts() {
    let cooldowns = cooling([("claude:a-jasperinuwu", cooldown(-MIN))]);
    let decision = select_account(SelectAccountInput { cooldowns: &cooldowns, ..input(&[entry("claude", "m", default_policy())]) });
    assert_eq!(chosen_label(&decision), Some("jasperinuwu"));
}

/// cross-family fallback: claude (all burnt or cooling) → codex (reauth, burnt) → grok
#[test]
fn cross_family_fallback() {
    let usage = usage_of(vec![
        claude_usage(),
        agent_row("codex", vec![row("c1", "c1", None, Some((100.0, 2 * DAY))), row("c2", "c2", None, Some((5.0, 2 * DAY)))]),
        agent_row("grok", vec![row("g1", "g1", None, Some((40.0, 3 * DAY)))]),
    ]);
    let mut accounts = claude_accounts();
    accounts.push(account(AgentAccountAgent::Codex, "c1", "c1"));
    accounts.push(AgentAccount { needs_reauth: true, ..account(AgentAccountAgent::Codex, "c2", "c2") });
    accounts.push(account(AgentAccountAgent::Grok, "g1", "g1"));
    let accounts = accounts_of(accounts);
    let chain = [
        entry("claude", "claude-opus-5", AccountPolicy { max_weekly_pct: Some(60.0), ..default_policy() }),
        entry("codex", "gpt-5.5", soonest_reset()),
        entry("grok", "grok-build", AccountPolicy { max_session_pct: Some(50.0), ..default_policy() }),
    ];
    let cooldowns = cooling([("claude:a-arakuma", cooldown(5 * HOUR)), ("claude:a-jasperinuwu", cooldown(2 * HOUR))]);
    let selection = SelectAccountInput { usage: &usage, accounts: &accounts, ..input(&chain) };
    let decision = select_account(SelectAccountInput { cooldowns: &cooldowns, ..selection });
    assert_eq!(
        decision.chosen,
        Some(AccountSelectionChoice {
            agent: "grok".into(),
            model: "grok-build".into(),
            options: None,
            account_id: "g1".into(),
            account_label: Some("g1".into()),
            chain_index: 2,
            origin: rt::Origin::new(),
        })
    );
    assert_eq!(
        agent_skips(&decision),
        [
            ("claude", "a-jasperclaude", "threshold"),
            ("claude", "a-arakuma", "cooldown"),
            ("claude", "a-eduard", "threshold"),
            ("claude", "a-jasperinuwu", "cooldown"),
            ("codex", "c1", "threshold"),
            ("codex", "c2", "needsReauth"),
        ]
    );

    assert_eq!(select_account(SelectAccountInput { only_chain_index: Some(1), ..selection }).chosen, None);
}

/// nothing eligible anywhere: chosen null and the earliest instant a candidate frees
#[test]
fn nothing_eligible_names_the_earliest_instant() {
    let chain = [
        entry("claude", "m", AccountPolicy { max_weekly_pct: Some(0.0), ..default_policy() }),
        entry("opencode", "anthropic/claude-sonnet", default_policy()),
    ];
    let cooldowns = cooling([("claude:a-eduard", cooldown(20 * HOUR)), ("opencode:provider:anthropic", cooldown(30 * HOUR))]);
    let decision = select_account(SelectAccountInput { cooldowns: &cooldowns, ..input(&chain) });
    assert_eq!(decision.chosen, None);
    // jasperclaude 4d2h, arakuma 5d8h, jasperinuwu 6d22h (thresholds), therealeduard465 20h (cooldown), opencode 30h.
    assert_eq!(decision.earliest_reset_at, Some(at(20 * HOUR)));
    assert_eq!(
        agent_skips(&decision),
        [
            ("claude", "a-jasperclaude", "threshold"),
            ("claude", "a-arakuma", "threshold"),
            ("claude", "a-eduard", "cooldown"),
            ("claude", "a-jasperinuwu", "threshold"),
            ("opencode", "system", "cooldown"),
        ]
    );
}

/// a threshold breach with an unknown reset contributes no earliest instant
#[test]
fn a_breach_with_an_unknown_reset_names_no_instant() {
    let weekly = Some(UsageWindow { percent: 95.0, ..Default::default() });
    let usage = usage_of(vec![agent_row("claude", vec![UsageAccount { weekly, ..row("a", "a", None, None) }])]);
    let accounts = accounts_of(vec![claude("a")]);
    let chain = [entry("claude", "m", AccountPolicy { max_weekly_pct: Some(90.0), ..default_policy() })];
    let decision = select_account(SelectAccountInput { usage: &usage, accounts: &accounts, ..input(&chain) });
    assert_eq!(decision.chosen, None);
    assert_eq!(decision.earliest_reset_at, None);
}

/// opencode has no accounts: one system candidate, only its cooldown applies
#[test]
fn opencode_has_one_system_candidate() {
    let policy = AccountPolicy { max_weekly_pct: Some(1.0), accounts: names(&["x"]), ..default_policy() };
    let decision = select_account(input(&[entry("opencode", "anthropic/claude-sonnet", policy)]));
    assert_eq!(chosen_id(&decision), Some("system"));
    assert_eq!(chosen_label(&decision), Some("System"));
    assert_eq!(decision.skipped, []);
    let chain = [entry("opencode", "m", default_policy())];
    let cooldowns = cooling([("opencode:model:m", cooldown(HOUR))]);
    let cooled = select_account(SelectAccountInput { cooldowns: &cooldowns, ..input(&chain) });
    assert_eq!(cooled.chosen, None);
    assert_eq!(cooled.earliest_reset_at, Some(at(HOUR)));
    let exclude = keys(&["opencode:model:m"]);
    let tried = select_account(SelectAccountInput { exclude: Some(&exclude), ..input(&chain) });
    assert_eq!(tried.chosen, None);
    assert_eq!(tried.skipped[0].why, AccountSkipReason::Unavailable);
}

/// system: the family's system row, or its head row when it has no managed accounts
#[test]
fn system_reads_the_system_row_or_the_head_row() {
    // Grok with no managed accounts: the head row is the system login's reading; no 5h window, so a session threshold is vacuous rather
    // than unknown.
    let grok_head = AgentUsage {
        id: "grok".into(),
        available: true,
        weekly: Some(window((30.0, 2 * DAY))),
        as_of: Some(fresh()),
        ..Default::default()
    };
    let (usage, none) = (usage_of(vec![grok_head]), accounts_of(vec![]));
    let policy = AccountPolicy {
        include_system: true,
        max_session_pct: Some(10.0),
        unknown_usage: AccountPolicyUnknownUsage::Exclude,
        ..default_policy()
    };
    let solo =
        select_account(SelectAccountInput { usage: &usage, accounts: &none, ..input(&[entry("grok", "grok-build", policy)]) });
    assert_eq!(chosen_id(&solo), Some("system"));
    // That reading, taken after a usage-limit cooldown, ends it too.
    let cooldowns = cooling([("grok:system", cooldown_set(4 * DAY, AccountCooldownReason::UsageLimit, -2 * HOUR))]);
    let chain = [entry("grok", "grok-build", AccountPolicy { include_system: true, ..default_policy() })];
    let reset = select_account(SelectAccountInput { usage: &usage, accounts: &none, cooldowns: &cooldowns, ..input(&chain) });
    assert_eq!(chosen_id(&reset), Some("system"));

    // With managed accounts the system row is `.system`; hidden (`None`): unknown, tried last.
    let managed =
        usage_of(vec![AgentUsage { system: Some(row("system", "System", None, Some((1.0, DAY)))), ..claude_usage() }]);
    let policy = AccountPolicy { include_system: true, ..default_policy() };
    let with_system = select_account(SelectAccountInput { usage: &managed, ..input(&[entry("claude", "m", policy)]) });
    assert_eq!(chosen_id(&with_system), Some("system"));
    let policy = AccountPolicy { accounts: names(&["system"]), unknown_usage: AccountPolicyUnknownUsage::Exclude, ..default_policy() };
    let hidden = select_account(input(&[entry("claude", "m", policy)]));
    assert_eq!(hidden.chosen, None);
    assert_eq!(hidden.skipped[0].why, AccountSkipReason::UnknownUsage);
    // Naming "system" in the allow-list includes it without include_system.
    let policy =
        AccountPolicy { strategy: AccountPolicyStrategy::Fixed, accounts: names(&["system", "jasperclaude"]), ..default_policy() };
    let named = select_account(SelectAccountInput { usage: &managed, ..input(&[entry("claude", "m", policy)]) });
    assert_eq!(chosen_id(&named), Some("system"));
}

/// chosen carries the entry's model options
#[test]
fn chosen_carries_the_entrys_model_options() {
    let effort =
        AgentModelOption { id: "effort".into(), value: AgentModelOptionValue::String("high".into()), extra: Default::default() };
    let chain = [AgentChainEntry { options: Some(vec![effort.clone()]), ..entry("claude", "claude-opus-5", default_policy()) }];
    assert_eq!(select_account(input(&chain)).chosen.unwrap().options, Some(vec![effort]));
}

/// burntWindowResetAt: the latest reset among burnt windows
#[test]
fn burnt_window_reset_is_the_latest_among_burnt_windows() {
    let usage = usage_of(vec![agent_row(
        "claude",
        vec![
            row("a", "a", Some((100.0, 2 * HOUR)), Some((100.0, 3 * DAY))),
            row("b", "b", Some((40.0, 2 * HOUR)), Some((60.0, 3 * DAY))),
            row("c", "c", None, Some((100.0, -HOUR))),
        ],
    )]);
    let reset = |account_id| {
        burnt_window_reset_at(BurntWindowInput {
            usage: &usage,
            family: "claude",
            account_id,
            now: Date::from_ms(NOW),
        })
    };
    assert_eq!(reset("a"), Some(at(3 * DAY)));
    assert_eq!(reset("b"), None);
    assert_eq!(reset("c"), None, "an expired window is no reading");
    assert_eq!(reset("zzz"), None);
}

/// accountless cooldowns are per provider: one provider's limit never cools another's entries
#[test]
fn accountless_cooldowns_are_per_provider() {
    let chain = [
        entry("opencode", "anthropic/claude-sonnet", default_policy()),
        entry("opencode", "openai/gpt-5", default_policy()),
        entry("opencode", "bare-model", default_policy()),
        entry("codex", "gpt-5.5", AccountPolicy { include_system: true, ..default_policy() }),
    ];
    let cooldowns = cooling([("opencode:provider:anthropic", cooldown(HOUR)), ("opencode:model:bare-model", cooldown(HOUR))]);
    let none = accounts_of(vec![]);
    let chosen_at = |index| {
        let selection = SelectAccountInput { cooldowns: &cooldowns, only_chain_index: Some(index), accounts: &none, ..input(&chain) };
        select_account(selection).chosen.map(|chosen| chosen.chain_index)
    };
    assert_eq!(chosen_at(0), None, "anthropic is cooling");
    assert_eq!(chosen_at(1), Some(1), "openai is another provider");
    assert_eq!(chosen_at(2), None, "a prefix-less model is keyed by itself");
    assert_eq!(chosen_at(3), Some(3), "an accountless provider's limit is not codex's system login");
}
