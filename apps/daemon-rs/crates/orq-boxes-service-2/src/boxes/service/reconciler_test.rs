//! Port of apps/daemon/src/boxes/service/reconciler.test.ts
use super::*;

fn now() -> i64 {
    rt::date::parse_ms("2026-10-20T12:00:00.000Z").unwrap()
}

fn ref_(id: &str) -> ProviderInstanceRef {
    ProviderInstanceRef::from_iter([("id".to_string(), format!("i-{id}").into())])
}

/// TS `box(id, extra)`: a ready project box.
fn stored(id: &str, extra: impl FnOnce(&mut StoredBox)) -> Rc<StoredBox> {
    let mut record = StoredBox {
        id: id.into(),
        purpose: "project".into(),
        kind: "linux".into(),
        provider: "hetzner".into(),
        region: "fsn1".into(),
        size: "small".into(),
        name: format!("orq-{id}"),
        created_at: "2026-10-20T10:00:00.000Z".into(),
        state: "ready".into(),
        provider_ref: Some(ref_(id)),
        ..Default::default()
    };
    extra(&mut record);
    Rc::new(record)
}

fn plain(id: &str) -> Rc<StoredBox> {
    stored(id, |_| {})
}

fn in_state(id: &str, state: &str) -> Rc<StoredBox> {
    stored(id, |record| record.state = state.into())
}

fn pending_reason(record: &mut StoredBox, reason: &str) {
    record.extra.insert(PENDING_DESTROY_REASON.into(), reason.into());
}

fn instance(box_id: &str) -> ProviderManagedInstance {
    named(box_id, &format!("orq-{box_id}"))
}

fn named(box_id: &str, name: &str) -> ProviderManagedInstance {
    ProviderManagedInstance { ref_: ref_(box_id), name: name.into(), box_id: Some(box_id.into()), created_at: None, state: ProviderInstanceState::Running }
}

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";
const C: &str = "cccccccccccc";
const D: &str = "dddddddddddd";
const INSTALL: &str = "1a2b3c4d";
const OTHER_INSTALL: &str = "99999999";
const HETZNER: BoxProviderId = BoxProviderId::Hetzner;

/// An instance of a box made since installation ids: `orq-<installation>-<box>`, the box id from a tag.
fn installed(box_id: &str, installation: &str) -> ProviderManagedInstance {
    named(box_id, &format!("orq-{installation}-{box_id}"))
}

type Listings = IndexMap<BoxProviderId, Option<Vec<ProviderManagedInstance>>>;

fn listing(instances: &[ProviderManagedInstance]) -> Listings {
    [(HETZNER, Some(instances.to_vec()))].into()
}
fn unlisted() -> Listings {
    [(HETZNER, None)].into()
}
fn seen_at(instances: &[&ProviderManagedInstance], at: i64) -> IndexMap<String, i64> {
    instances.iter().map(|instance| (orphan_key(HETZNER, instance), at)).collect()
}
fn status(state: ProviderInstanceState, detail: Option<&str>) -> ProviderInstanceStatus {
    ProviderInstanceStatus { state, detail: detail.map(str::to_owned), public_ip: None, hourly_usd: None }
}

fn input(records: Vec<Rc<StoredBox>>, listings: Listings) -> ReconcileInput {
    ReconcileInput {
        now: now(),
        known_ids: records.iter().map(|record| record.id.clone()).collect(),
        records,
        installation_id: Some(INSTALL.into()),
        orphan_sweep_paused_until: None,
        listings,
        statuses: IndexMap::new(),
        connected: Rc::new(|_| true),
        disconnected_since: Rc::new(|_| None),
        busy: Rc::new(|_| false),
        resume_allowed: true,
        first_seen: IndexMap::new(),
        error_since: IndexMap::new(),
        retries: IndexMap::new(),
    }
}

fn orphan(instance: &ProviderManagedInstance) -> ReconcileAction {
    ReconcileAction::DestroyOrphan { provider: HETZNER, instance: instance.clone() }
}
fn destroy(box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> ReconcileAction {
    ReconcileAction::Destroy { box_id: box_id.into(), reason, message: message.map(str::to_owned), ref_: None }
}
fn mark_gone(box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> ReconcileAction {
    ReconcileAction::MarkGone { box_id: box_id.into(), reason, message: message.map(str::to_owned) }
}
fn target_ids(input: &ReconcileInput) -> Vec<String> {
    status_targets(input).iter().map(|record| record.id.clone()).collect()
}

/// an orphan is destroyed only after the grace period this process has seen it
#[rt::test]
async fn an_orphan_is_destroyed_only_after_the_grace_period() {
    let left = installed(B, INSTALL);
    let first = decide_reconcile(&input(vec![], listing(std::slice::from_ref(&left))));
    assert_eq!(first.actions, []);
    assert_eq!(first.first_seen.get(&orphan_key(HETZNER, &left)), Some(&now()));

    let later = decide_reconcile(&ReconcileInput {
        now: now() + ORPHAN_GRACE_MS,
        first_seen: first.first_seen,
        ..input(vec![], listing(std::slice::from_ref(&left)))
    });
    assert_eq!(later.actions, [orphan(&left)]);
}

/// a destroyed record's leftover instance is an orphan; a live record's is not
#[rt::test]
async fn a_destroyed_records_leftover_is_an_orphan() {
    let records = vec![in_state(A, "destroyed"), plain(B)];
    let first_seen = seen_at(&[&instance(A)], now() - ORPHAN_GRACE_MS);
    let decision = decide_reconcile(&ReconcileInput { first_seen, ..input(records, listing(&[instance(A), instance(B)])) });
    assert_eq!(decision.actions, [orphan(&instance(A))]);
}

/// instances without this build's box id, or of a record it cannot parse, are left alone
#[rt::test]
async fn unknown_ids_and_unparsed_records_are_left_alone() {
    let foreign = ProviderManagedInstance { ref_: ref_("null"), box_id: None, ..named("null", "orq-test-t2-123") };
    let newer = instance(B);
    let decision = decide_reconcile(&ReconcileInput {
        known_ids: [B.to_owned()].into(),
        first_seen: seen_at(&[&foreign, &newer], now() - ORPHAN_GRACE_MS * 2),
        ..input(vec![], listing(&[foreign.clone(), newer.clone()]))
    });
    assert_eq!(decision.actions, []);
}

/// a live record whose instance is gone becomes destroyed; one the provider keeps reporting failed is destroyed
#[rt::test]
async fn gone_is_marked_and_a_lasting_error_is_destroyed() {
    let base = ReconcileInput { connected: Rc::new(|_| false), ..input(vec![plain(A), plain(B)], listing(&[])) };
    assert_eq!(target_ids(&base), [A, B]);
    let statuses: IndexMap<String, ProviderInstanceStatus> = [
        (A.to_owned(), status(ProviderInstanceState::Gone, Some("Deleted in the dashboard"))),
        (B.to_owned(), status(ProviderInstanceState::Error, Some("Host failure"))),
    ]
    .into();
    let first = decide_reconcile(&ReconcileInput { statuses: statuses.clone(), ..base.clone() });
    assert_eq!(first.actions, [mark_gone(A, BoxDestroyedReason::ProviderGone, Some("Deleted in the dashboard"))]);
    assert_eq!(first.error_since.get(B), Some(&now()));
    let later = decide_reconcile(&ReconcileInput {
        records: vec![plain(B)],
        now: now() + PROVIDER_ERROR_GRACE_MS,
        statuses,
        error_since: first.error_since,
        ..base
    });
    assert_eq!(later.actions, [destroy(B, BoxDestroyedReason::ProviderError, Some("Host failure"))]);
}

/// one error reading never destroys a box, nor does any while orq-agent is connected
#[rt::test]
async fn one_error_reading_never_destroys_a_box() {
    let records = vec![plain(A)];
    let failed = listing(&[ProviderManagedInstance { state: ProviderInstanceState::Error, ..instance(A) }]);
    let running = listing(&[instance(A)]);
    let away: Rc<dyn Fn(&str) -> bool> = Rc::new(|_| false);
    let first = decide_reconcile(&ReconcileInput { connected: away.clone(), ..input(records.clone(), failed.clone()) });
    assert_eq!(first.actions, []);
    // It reads running again: the error clock starts over.
    let recovered = decide_reconcile(&ReconcileInput {
        now: now() + 60_000,
        error_since: first.error_since.clone(),
        connected: away.clone(),
        ..input(records.clone(), running)
    });
    assert_eq!(recovered.error_since.len(), 0);
    let again = decide_reconcile(&ReconcileInput {
        now: now() + PROVIDER_ERROR_GRACE_MS,
        error_since: recovered.error_since,
        connected: away,
        ..input(records.clone(), failed.clone())
    });
    assert_eq!(again.actions, []);
    // Long in error, but its orq-agent is connected: it is alive, whatever the provider says.
    let connected = decide_reconcile(&ReconcileInput {
        now: now() + PROVIDER_ERROR_GRACE_MS,
        error_since: first.error_since.clone(),
        ..input(records.clone(), failed)
    });
    assert_eq!(connected.actions, []);
    // A listing that failed keeps the clock.
    let kept = decide_reconcile(&ReconcileInput { error_since: first.error_since, ..input(records, unlisted()) });
    assert_eq!(kept.error_since.get(A), Some(&now()));
}

fn due(record: &mut StoredBox) {
    record.purpose = "temporary".into();
    record.deadline_at = Some(Some("2026-10-20T11:59:00.000Z".into()));
}

/// deadlines hold when the provider cannot be listed or is not connected
#[rt::test]
async fn deadlines_hold_without_a_listing() {
    let records = vec![
        stored(A, due),
        stored(B, |record| {
            due(record);
            record.provider = "vultr".into();
        }),
        stored(C, |record| {
            due(record);
            record.state = "provisioning".into();
        }),
    ];
    let decision = decide_reconcile(&input(records, unlisted()));
    assert_eq!(decision.actions, [A, B, C].map(|id| destroy(id, BoxDestroyedReason::TimeLimit, None)));
}

/// a failed destroy is retried with a growing backoff, also when the listing fails
#[rt::test]
async fn a_failed_destroy_is_retried_with_a_growing_backoff() {
    let failed = stored(A, |record| {
        record.state = "destroy-failed".into();
        pending_reason(record, "agent");
    });
    let base = || input(vec![failed.clone()], unlisted());
    let first = decide_reconcile(&base());
    assert_eq!(first.actions, [], "the destroy that failed just ran");
    assert_eq!(first.retries.get(A), Some(&DestroyRetry { attempt: 0, at: now() + DESTROY_RETRY_MS[0] }));
    let early = decide_reconcile(&ReconcileInput { now: now() + DESTROY_RETRY_MS[0] - 1, retries: first.retries, ..base() });
    assert_eq!(early.actions, []);
    let due = now() + DESTROY_RETRY_MS[0];
    let retried = decide_reconcile(&ReconcileInput { now: due, retries: early.retries, ..base() });
    assert_eq!(retried.actions, [destroy(A, BoxDestroyedReason::Agent, None)]);
    assert_eq!(retried.retries.get(A), Some(&DestroyRetry { attempt: 1, at: due + DESTROY_RETRY_MS[1] }));
    // While the retry runs (busy, `destroying`) its backoff carries over to the next failure.
    let destroying = Rc::new(StoredBox { state: "destroying".into(), ..StoredBox::clone(&failed) });
    let running = decide_reconcile(&ReconcileInput {
        records: vec![destroying],
        busy: Rc::new(|_| true),
        retries: retried.retries.clone(),
        ..base()
    });
    assert_eq!(running.retries.get(A), retried.retries.get(A));
    // Gone at the provider: the record is closed instead.
    let gone = decide_reconcile(&ReconcileInput {
        statuses: [(A.to_owned(), status(ProviderInstanceState::Gone, None))].into(),
        retries: retried.retries,
        ..input(vec![failed], listing(&[]))
    });
    assert_eq!(gone.actions, [mark_gone(A, BoxDestroyedReason::Agent, None)]);
}

/// a destroying record resumes its destroy even when the listing fails
#[rt::test]
async fn a_destroying_record_resumes_its_destroy() {
    let record = stored(A, |record| {
        record.state = "destroying".into();
        pending_reason(record, "chat-closed");
    });
    let decision = decide_reconcile(&input(vec![record], unlisted()));
    assert_eq!(decision.actions, [destroy(A, BoxDestroyedReason::ChatClosed, None)]);
}

/// with the plugin off, interrupted project setups are not resumed
#[rt::test]
async fn with_the_plugin_off_setups_are_not_resumed() {
    let base = input(vec![in_state(A, "provisioning")], listing(&[instance(A)]));
    let decision = decide_reconcile(&ReconcileInput { resume_allowed: false, ..base });
    assert_eq!(decision.actions, []);
}

/// only this installation's boxes are swept: another appdir's, and older unrecorded ones, are left alone
#[rt::test]
async fn only_this_installations_boxes_are_swept() {
    let ours = installed(A, INSTALL);
    let theirs = installed(B, OTHER_INSTALL);
    // Made before installation ids: one has a (destroyed) record here, one has none.
    let legacy_recorded = instance(C);
    let legacy_unknown = instance(D);
    let all = [ours.clone(), theirs.clone(), legacy_recorded.clone(), legacy_unknown];
    let first_seen = seen_at(&all.iter().collect::<Vec<_>>(), now() - ORPHAN_GRACE_MS);
    let decision = decide_reconcile(&ReconcileInput { first_seen, ..input(vec![in_state(C, "destroyed")], listing(&all)) });
    assert_eq!(decision.actions, [orphan(&ours), orphan(&legacy_recorded)]);
    // Another installation's instance never matches this installation's record either.
    let own = stored(B, |record| record.name = format!("orq-{INSTALL}-{B}"));
    let theirs = listing(&[theirs]);
    let lookalike = decide_reconcile(&ReconcileInput { connected: Rc::new(|_| false), ..input(vec![own], theirs.clone()) });
    assert_eq!(target_ids(&input(vec![plain(B)], theirs)), [B]);
    assert_eq!(lookalike.actions, []);
}

/// instance markers: tag or name box ids, the installation from the name
#[rt::test]
async fn instance_markers() {
    let marker = |name: &str, box_id: Option<&str>| instance_marker(name, box_id).map(|marker| (marker.box_id, marker.installation_id));
    let with = |installation: Option<&str>| Some((A.to_owned(), installation.map(str::to_owned)));
    // Tag providers report the tag's box id; name-only providers the name's `<installation>-<box>`.
    assert_eq!(marker(&format!("orq-{INSTALL}-{A}"), Some(A)), with(Some(INSTALL)));
    assert_eq!(marker(&format!("orq-{INSTALL}-{A}"), Some(&format!("{INSTALL}-{A}"))), with(Some(INSTALL)));
    assert_eq!(marker(&format!("orq-{A}"), Some(A)), with(None));
    assert_eq!(marker("renamed-by-hand", Some(A)), with(None));
    assert_eq!(marker("orq-test-t2-123", None), None);
    assert_eq!(marker(&format!("orq-{A}"), Some("box-0123abcd")), None);
}

/// while the orphan sweep is paused, unrecorded boxes are kept; recorded leftovers still go
#[rt::test]
async fn while_the_sweep_is_paused_unrecorded_boxes_are_kept() {
    let unrecorded = installed(A, INSTALL);
    let leftover = installed(B, INSTALL);
    let base = ReconcileInput {
        first_seen: seen_at(&[&unrecorded, &leftover], now() - ORPHAN_GRACE_MS),
        ..input(vec![in_state(B, "destroyed")], listing(&[unrecorded.clone(), leftover.clone()]))
    };
    let paused = decide_reconcile(&ReconcileInput { orphan_sweep_paused_until: Some(now() + 1), ..base.clone() });
    assert_eq!(paused.actions, [orphan(&leftover)]);
    assert_eq!(paused.kept, [KeptOrphan { provider: HETZNER, instance: unrecorded }]);
    let after = decide_reconcile(&ReconcileInput { orphan_sweep_paused_until: Some(now()), ..base });
    assert_eq!(after.actions.len(), 2);
}

/// a box past its deadline is destroyed for its time limit
#[rt::test]
async fn a_box_past_its_deadline_is_destroyed() {
    let decision = decide_reconcile(&input(vec![stored(A, due)], listing(&[instance(A)])));
    assert_eq!(decision.actions, [destroy(A, BoxDestroyedReason::TimeLimit, None)]);
}

/// ready but disconnected for the window while running → unreachable; not before
#[rt::test]
async fn disconnected_for_the_window_is_unreachable() {
    let since = |at: i64| ReconcileInput {
        connected: Rc::new(|_| false),
        disconnected_since: Rc::new(move |_| Some(at)),
        ..input(vec![plain(A)], listing(&[instance(A)]))
    };
    assert_eq!(decide_reconcile(&since(now() - UNREACHABLE_AFTER_MS + 1)).actions, []);
    assert_eq!(decide_reconcile(&since(now() - UNREACHABLE_AFTER_MS)).actions, [ReconcileAction::MarkUnreachable { box_id: A.into() }]);
}

/// crash leftovers: provisioning records resume or are torn down, destroying records resume their destroy
#[rt::test]
async fn crash_leftovers_resume_or_are_torn_down() {
    let provisioning = |record: &mut StoredBox| record.state = "provisioning".into();
    let records = vec![
        // Project box whose create landed but whose ref was never written: resume with the found instance.
        stored(A, |record| {
            provisioning(record);
            record.provider_ref = None;
        }),
        // Temporary box mid-setup: nobody waits for it, tear it down.
        stored(B, |record| {
            provisioning(record);
            record.purpose = "temporary".into();
        }),
        // Never reached the provider.
        stored(C, |record| {
            provisioning(record);
            record.provider_ref = None;
        }),
        stored(D, |record| {
            record.state = "destroying".into();
            pending_reason(record, "deleted");
        }),
    ];
    let decision = decide_reconcile(&input(records, listing(&[instance(A), instance(B), instance(D)])));
    let failed = BoxDestroyedReason::ProvisioningFailed;
    assert_eq!(
        decision.actions,
        [
            ReconcileAction::Resume { box_id: A.into(), ref_: Some(ref_(A)) },
            destroy(B, failed, Some("Setup was interrupted by a restart.")),
            mark_gone(C, failed, Some("Setup was interrupted before the provider created the machine.")),
            destroy(D, BoxDestroyedReason::Deleted, None),
        ]
    );
}

/// busy boxes and providers whose listing failed are not judged
#[rt::test]
async fn busy_boxes_and_failed_listings_are_not_judged() {
    let records = vec![in_state(A, "provisioning"), stored(B, |record| record.provider = "vultr".into())];
    let mut listings = listing(&[]);
    listings.insert(BoxProviderId::Vultr, None);
    let decision = decide_reconcile(&ReconcileInput { busy: Rc::new(|id| id == A), ..input(records, listings) });
    assert_eq!(decision.actions, []);
}

/// bring-your-own machines are never destroyed, marked gone or unreachable; only a chat's expired lease is released
#[rt::test]
async fn own_machines_are_only_released() {
    const E: &str = "eeeeeeeeeeee";
    const F: &str = "ffffffffffff";
    let machine = |id: &str, purpose: &str, state: &str, deadline: bool| {
        stored(id, |record| {
            record.provider = "byo".into();
            record.purpose = purpose.into();
            record.region = "own".into();
            record.size = "machine".into();
            record.provider_ref = None;
            record.state = state.into();
            if deadline {
                record.deadline_at = Some(Some(rt::date::iso(now() - 60_000)));
            }
        })
    };
    let records = vec![
        machine(A, "machine", "ready", false),
        machine(B, "machine", "offline", true),
        machine(C, "machine", "pairing", false),
        machine(D, "temporary", "ready", true),
        machine(E, "project", "provisioning", false),
        machine(F, "project", "ready", false),
    ];
    // Disconnected for long, an (impossible) empty byo listing, and gone statuses: none of it touches a machine.
    let decision = decide_reconcile(&ReconcileInput {
        statuses: records.iter().map(|record| (record.id.clone(), status(ProviderInstanceState::Gone, None))).collect(),
        connected: Rc::new(|_| false),
        disconnected_since: Rc::new(|_| Some(now() - 10 * UNREACHABLE_AFTER_MS)),
        ..input(records.clone(), [(BoxProviderId::Byo, Some(vec![]))].into())
    });
    assert_eq!(
        decision.actions,
        [
            ReconcileAction::Release { box_id: D.into(), reason: BoxDestroyedReason::TimeLimit },
            ReconcileAction::Resume { box_id: E.into(), ref_: None },
        ]
    );
    // With the plugin off an interrupted setup waits; a busy machine is not judged at all.
    let off = decide_reconcile(&ReconcileInput { resume_allowed: false, busy: Rc::new(|id| id == D), ..input(records, IndexMap::new()) });
    assert_eq!(off.actions, []);
}
