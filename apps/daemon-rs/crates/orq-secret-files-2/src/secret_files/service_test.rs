//! Port of apps/daemon/src/secret-files/service.test.ts
//!
//! The sync engine over in-memory fakes (`test_fakes`): every row, the automatic actions, push / reset / setup, the plugin
//! switch, the reconcile triggers, the watchers (fired by hand), events, and that no secret value or content hash ever leaves the
//! service.
use super::*;
use crate::secret_files::test_fakes::*;
use orq_api_5::api_pkg::{SecretFileCompare, SecretFileCompareKey, SecretKeyChange};
use orq_secret_files_1::secret_files::vault_store::{VaultFileVersion, VaultTransaction};
use serde_json::json;

async fn refused<T>(outcome: impl Future<Output = rt::Result<T>>, code: SecretFilesErrorCode) -> SecretFilesError {
    let Err(caught) = outcome.await else { panic!("expected {code:?}") };
    let own = caught.downcast_ref::<SecretFilesError>().unwrap_or_else(|| panic!("expected a SecretFilesError, got {caught:?}"));
    assert_eq!(own.code, code, "{}", own.message);
    own.clone()
}

fn state_of(detail: &SecretVaultDetail, clone_name: &str, path: &str) -> Option<String> {
    let clone = detail.clones.iter().find(|candidate| candidate.project_name == clone_name)?;
    let file = clone.files.iter().find(|candidate| candidate.path == path)?;
    Some(match file.refusal {
        Some(refusal) => format!("{}:{}", file.state.as_str(), refusal.as_str()),
        None => file.state.as_str().into(),
    })
}

#[track_caller]
fn assert_state(detail: &SecretVaultDetail, clone_name: &str, path: &str, state: &str) {
    assert_eq!(state_of(detail, clone_name, path).as_deref(), Some(state), "{path} in {clone_name}");
}

/// Per clone, in order: `path`'s state there.
#[track_caller]
fn assert_states(detail: &SecretVaultDetail, path: &str, expected: &[(&str, &str)]) {
    let states: Vec<_> = detail.clones.iter().map(|clone| (clone.project_name.clone(), state_of(detail, &clone.project_name, path))).collect();
    let expected: Vec<_> = expected.iter().map(|(name, state)| (name.to_string(), Some(state.to_string()))).collect();
    assert_eq!(states, expected);
}

/// Fire debounced checks until nothing is pending (bounded: a feedback loop fails the test).
async fn drain(h: &Harness) -> usize {
    let mut rounds = 0;
    h.settle().await;
    while !h.timers.pending(FakeTimerKind::Timeout, None).is_empty() {
        rounds += 1;
        assert!(rounds <= 5, "debounced checks keep re-arming themselves (a feedback loop)");
        h.timers.fire_timeouts(None);
        h.settle().await;
    }
    rounds
}

async fn setup_env(h: &Harness, source: &str, files: &[&str]) -> SecretVaultDetail {
    let files: Vec<Value> = files.iter().map(|path| from_clone(path, &root(source))).collect();
    let detail = setup(h, json!(files), json!([])).await.unwrap();
    drain(h).await;
    detail
}

fn last_vault(h: &Harness) -> SecretVaultDetail {
    let vault = |event: &SecretFilesChangedPayload| match event {
        SecretFilesChangedPayload::Changed { vault } => Some(vault.clone()),
        SecretFilesChangedPayload::Deleted { .. } => None,
    };
    h.events.borrow().iter().rev().find_map(vault).expect("no vault event")
}

/// `{ workspace: WS, repoKey: REPO, …fields }`.
fn of_vault(fields: Value) -> Value {
    let mut request = json!({ "workspace": WS, "repoKey": REPO });
    json::spread(request.as_object_mut().unwrap(), &fields);
    request
}
fn from_clone(path: &str, project_path: &str) -> Value {
    json!({ "path": path, "source": { "projectPath": project_path } })
}
fn merged(path: &str, primary: &str) -> Value {
    json!({ "path": path, "source": { "merge": true, "primary": primary } })
}
async fn setup(h: &Harness, files: Value, excluded: Value) -> rt::Result<SecretVaultDetail> {
    h.service.setup(&of_vault(json!({ "files": files, "excluded": excluded })), SecretFilesActor::User).await
}
async fn update_files(h: &Harness, fields: Value) -> rt::Result<SecretVaultDetail> {
    h.service.update_files(&of_vault(fields), SecretFilesActor::User).await
}
async fn push(h: &Harness, fields: Value) -> rt::Result<SecretVaultDetail> {
    h.service.push(&of_vault(fields), SecretFilesActor::User).await
}
async fn reset(h: &Harness, fields: Value) -> rt::Result<SecretVaultDetail> {
    h.service.reset(&of_vault(fields), SecretFilesActor::User).await
}
async fn compare(h: &Harness, fields: Value) -> rt::Result<SecretFileCompareResponse> {
    h.service.compare(&of_vault(fields)).await
}
async fn candidates(h: &Harness, fields: Value) -> rt::Result<SecretFileCandidatesResponse> {
    h.service.candidates(&of_vault(fields)).await
}
async fn vault(h: &Harness) -> SecretVaultDetail {
    h.service.get_vault(WS, REPO).await.unwrap()
}

async fn harness() -> Harness {
    make_harness(HarnessOptions::default()).await
}
async fn harness_with(overrides: impl FnOnce(&mut SecretFilesServiceOptions) + 'static) -> Harness {
    make_harness(HarnessOptions { overrides: Some(Box::new(overrides)), ..Default::default() }).await
}
impl Harness {
    fn add(&self, name: &str) -> String {
        self.clone(name, HarnessCloneOptions::default())
    }
    /// Without an event.
    fn put(&self, path: &str, content: &str) {
        self.fs.put(path, content, FakePutOptions::default());
    }
    /// As a user's edit the watches see.
    fn edit(&self, path: &str, content: &str) {
        self.fs.put(path, content, FakePutOptions { notify: true, ..Default::default() });
    }
    fn put_mode(&self, path: &str, content: &str, mode: u32) {
        self.fs.put(path, content, FakePutOptions { mode: Some(mode), ..Default::default() });
    }
    fn remove(&self, path: &str) {
        self.fs.remove(path, FakeRemoveOptions::default());
    }
    fn delete(&self, path: &str) {
        self.fs.remove(path, FakeRemoveOptions { notify: true });
    }
    #[track_caller]
    fn holds(&self, path: &str, content: &str) {
        assert_eq!(self.fs.read(path).as_deref(), Some(content), "{path}");
    }
    #[track_caller]
    fn lacks(&self, path: &str) {
        assert_eq!(self.fs.read(path), None, "{path}");
    }
    fn record(&self) -> VaultRecord {
        self.store.get(WS, REPO).expect("no vault")
    }
    fn writes(&self) -> usize {
        self.fs.writes.borrow().len()
    }
    fn event_count(&self) -> usize {
        self.events.borrow().len()
    }
    fn pending(&self, kind: FakeTimerKind) -> usize {
        self.timers.pending(kind, None).len()
    }
    fn unlist(&self, path: &str) -> SecretFilesProject {
        let index = self.projects.borrow().iter().position(|project| project.path == path).unwrap();
        self.projects.borrow_mut().remove(index)
    }
    async fn forget_clones(&self) {
        let forget: VaultMutate = Box::new(|current, _tx| Box::pin(async move { Ok(current.map(|record| VaultRecord { clones: IndexMap::new(), ..record })) }));
        self.store.clone().update(WS, REPO, forget).await.unwrap();
    }
    fn open_watch(&self, dir: &str) -> Option<Rc<FakeWatch>> {
        self.fs.open_watches().into_iter().find(|watch| watch.dir == dir)
    }
    /// The open watches of `dir` report `name`.
    fn report(&self, dir: &str, name: &str) {
        for watch in self.fs.open_watches() {
            if watch.dir == dir {
                (watch.on_change)(Some(name));
            }
        }
    }
    /// `user` writes `content` at `path` right before the service would.
    fn race(&self, path: &str, content: &'static str) {
        let (fs, path) = (self.fs.clone(), path.to_string());
        *self.fs.on_before_write.borrow_mut() = Some(Rc::new(move |abs| {
            if abs == path {
                fs.put(abs, content, FakePutOptions::default());
            }
        }));
    }
}

fn file<'a>(record: &'a VaultRecord, path: &str) -> &'a VaultFileRecord {
    record.files.iter().find(|file| file.path == path).unwrap()
}
fn retired<'a>(record: &'a VaultRecord, path: &str) -> Option<&'a VaultFileRecord> {
    record.retired.iter().flatten().find(|file| file.path == path)
}
fn baseline<'a>(record: &'a VaultRecord, clone: &str, path: &str) -> Option<&'a String> {
    record.clones.get(clone)?.baselines.get(path)
}
fn ids(file: &VaultFileRecord) -> Vec<String> {
    file.versions.iter().map(|version| version.id.clone()).collect()
}
fn file_paths(detail: &SecretVaultDetail) -> Vec<&str> {
    detail.files.iter().map(|file| file.path.as_str()).collect()
}
fn clone_names(detail: &SecretVaultDetail) -> Vec<&str> {
    detail.clones.iter().map(|clone| clone.project_name.as_str()).collect()
}
fn token_in(detail: &SecretVaultDetail, clone_name: &str, path: &str) -> Option<String> {
    let clone = detail.clones.iter().find(|clone| clone.project_name == clone_name)?;
    clone.files.iter().find(|file| file.path == path)?.content_token.clone()
}
fn user(project_name: &str) -> SecretFileUpdatedBy {
    updated_by_of(&SecretFilesActor::User, project_name)
}

// table, row by row

/// cloneFileState: every row of the table
#[test]
fn clone_file_state_every_row_of_the_table() {
    use SecretFileState as S;
    let version = |id: &str, content: &str, second: u32| -> VaultFileVersion {
        let updated_at = format!("2026-10-19T00:00:0{second}.000Z");
        json::from_value(json!({ "id": id, "sha256": sha(content), "updatedAt": updated_at, "updatedBy": { "kind": "user" } })).unwrap()
    };
    let versions = vec![version("v_00000002", "A=2\n", 1), version("v_00000001", "A=1\n", 0)];
    let file = VaultFileRecord { path: ".env".into(), versions, extra: Map::new() };
    let read = |content: &str| CloneFileRead::File { content: bytes(content), mode: 0o600, mtime_ms: 1.0 };
    let missing = |parent_exists| CloneFileRead::Missing { parent_exists };
    let v1 = Some("v_00000001");
    let rows = [
        (read("A=2\n"), None, S::Synced),
        (read("A=2\n"), v1, S::Synced),
        (missing(true), None, S::Missing),
        (missing(false), None, S::MissingDir),
        (missing(true), v1, S::Deleted),
        (read("A=1\n"), v1, S::Outdated),
        (read("A=3\n"), v1, S::Modified),
        // First setup: no baseline, a copy that isn't the vault's.
        (read("A=1\n"), None, S::Modified),
        // A baseline evicted from the history is unknown.
        (read("A=1\n"), Some("v_evicted0"), S::Modified),
    ];
    for (read, baseline, state) in rows {
        assert_eq!(clone_file_state(&file, &read, baseline, None), CloneFileState { state, refusal: None }, "{read:?} {baseline:?}");
    }
    assert_eq!(
        clone_file_state(&file, &CloneFileRead::Refused { refusal: CloneFileRefusal::Symlink }, v1, None),
        CloneFileState { state: S::Refused, refusal: Some(SecretFileRefusal::Symlink) }
    );
}

/// setup: missing copies land, other copies are flagged, refused / tracked / missing-dir stay untouched
#[rt::test]
async fn setup_missing_copies_land_and_the_rest_stays_untouched() {
    let h = harness().await;
    let [a, b, c, d, e, f] = ["a", "b", "c", "d", "e", "f"].map(|name| h.add(name));
    let archived = h.clone("g", HarnessCloneOptions { is_archived: true, ..Default::default() });
    let elsewhere = h.clone("a", HarnessCloneOptions { workspace: Some("other".into()), ..Default::default() });
    let unrelated = h.clone("u", HarnessCloneOptions { repo_key: Some("github.com/acme/other".into()), ..Default::default() });
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{a}/api/.env"), "API=one\n");
    h.fs.mkdir(&format!("{b}/api"));
    h.put(&format!("{d}/.env"), "KEY=two\n");
    h.put(&format!("{e}/.env"), "KEY=one\n");
    h.fs.tracked.borrow_mut().insert(e, IndexSet::from([".env".into()]));
    h.fs.refusals.borrow_mut().insert(format!("{f}/.env"), CloneFileRefusal::Symlink);

    let detail = setup_env(&h, "a", &[".env", "api/.env"]).await;

    let env = [("a", "synced"), ("b", "synced"), ("c", "synced"), ("d", "modified"), ("e", "refused:tracked"), ("f", "refused:symlink")];
    assert_states(&detail, ".env", &env);
    let api = [("a", "synced"), ("b", "synced"), ("c", "missing-dir"), ("d", "missing-dir"), ("e", "missing-dir"), ("f", "missing-dir")];
    assert_states(&detail, "api/.env", &api);
    h.holds(&format!("{b}/.env"), "KEY=one\n");
    h.holds(&format!("{b}/api/.env"), "API=one\n");
    assert_eq!(h.fs.mode(&format!("{b}/.env")), Some(0o600), "a new file is 0600");
    h.holds(&format!("{c}/.env"), "KEY=one\n");
    // A differing copy is never overwritten.
    h.holds(&format!("{d}/.env"), "KEY=two\n");
    assert!(!h.fs.dirs.borrow().contains(&format!("{c}/api")), "no directory is created");
    for untouched in [archived, elsewhere, unrelated] {
        h.lacks(&format!("{untouched}/.env"));
    }
    assert_eq!(clone_names(&detail), ["a", "b", "c", "d", "e", "f"]);
    assert_eq!(detail.clones_needing_attention, 4, "c (missing-dir), d, e and f");
    assert_eq!(detail.file_count, 2);

    // Every written or matching clone has the vault version as its baseline; the flagged ones none.
    let record = h.record();
    let current = &file(&record, ".env").versions[0].id;
    for clone in [a, b, c] {
        assert_eq!(baseline(&record, &clone, ".env"), Some(current), "{clone}");
    }
    assert_eq!(baseline(&record, &d, ".env"), None);
    assert_eq!(detail.files[0].updated_by, user("a"));
}

/// deleted: a clone's file removed after it had it is flagged, never restored nor pushed; reset restores it
#[rt::test]
async fn deleted_is_flagged_never_restored_nor_pushed_until_a_reset() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    let b_env = format!("{b}/.env");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.delete(&b_env);
    drain(&h).await;
    assert_state(&last_vault(&h), "b", ".env", "deleted");
    // A deletion is not undone automatically.
    h.lacks(&b_env);
    refused(push(&h, json!({ "projectPath": b })), SecretFilesErrorCode::NothingToPush).await;

    h.service.reconcile(true).await;
    // Nor by a reconcile.
    h.lacks(&b_env);

    let detail = reset(&h, json!({ "projectPath": b })).await.unwrap();
    assert_state(&detail, "b", ".env", "synced");
    h.holds(&b_env, "KEY=one\n");
}

// Push and reset

/// push: the vault moves on, synced and outdated clones update (keeping their mode), modified ones stay flagged
#[rt::test]
async fn push_updates_synced_and_outdated_clones_and_leaves_modified_ones_flagged() {
    let h = harness().await;
    let (a, b, c) = (h.add("a"), h.add("b"), h.add("c"));
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{c}/.env"), "KEY=c-own\n");
    setup_env(&h, "a", &[".env"]).await;
    h.put_mode(&format!("{b}/.env"), "KEY=one\n", 0o640);

    h.edit(&format!("{a}/.env"), "KEY=one\nNEW=1\n");
    drain(&h).await;
    assert_state(&last_vault(&h), "a", ".env", "modified");

    let pushed = push(&h, json!({ "projectPath": a })).await.unwrap();
    assert_states(&pushed, ".env", &[("a", "synced"), ("b", "synced"), ("c", "modified")]);
    h.holds(&format!("{b}/.env"), "KEY=one\nNEW=1\n");
    assert_eq!(h.fs.mode(&format!("{b}/.env")), Some(0o640), "an update keeps the clone file's mode");
    h.holds(&format!("{c}/.env"), "KEY=c-own\n");
    let record = h.record();
    let env = &record.files[0];
    assert_eq!(env.versions.len(), 2);
    assert_eq!(env.versions[0].sha256, sha("KEY=one\nNEW=1\n"));
    assert_eq!(baseline(&record, &a, ".env"), Some(&env.versions[0].id));
    assert_eq!(pushed.files[0].version, env.versions[0].id);
    drain(&h).await;

    // A second, divergent push from c: compared against the new version, it wins only by being pushed.
    let second = push(&h, json!({ "projectPath": c, "files": [".env"] })).await.unwrap();
    assert_states(&second, ".env", &[("a", "synced"), ("b", "synced"), ("c", "synced")]);
    h.holds(&format!("{a}/.env"), "KEY=c-own\n");
    assert_eq!(h.record().files[0].versions.len(), 3, "the first push stays in the history");
    assert_eq!(second.files[0].updated_by, user("c"));
}

/// push: an outdated clone that also edited stays modified; refusals and selection rules
#[rt::test]
async fn push_refusals_and_selection_rules() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{a}/.env.local"), "LOCAL=1\n");
    setup_env(&h, "a", &[".env", ".env.local"]).await;
    refused(push(&h, json!({ "projectPath": a })), SecretFilesErrorCode::NothingToPush).await;
    refused(push(&h, json!({ "projectPath": a, "files": ["nope/.env"] })), SecretFilesErrorCode::FileNotManaged).await;
    refused(push(&h, json!({ "projectPath": "/ws/acme/zzz" })), SecretFilesErrorCode::InvalidClone).await;
    refused(push(&h, json!({ "projectPath": a, "files": ["../x"] })), SecretFilesErrorCode::InvalidPath).await;

    h.edit(&format!("{a}/.env"), "KEY=two\n");
    h.edit(&format!("{b}/.env.local"), "LOCAL=b\n");
    drain(&h).await;
    // Only the selected modified file is pushed.
    let pushed = push(&h, json!({ "projectPath": a, "files": [".env", ".env.local"] })).await.unwrap();
    assert_state(&pushed, "b", ".env", "synced");
    assert_state(&pushed, "b", ".env.local", "modified");
    assert_eq!(file(&h.record(), ".env.local").versions.len(), 1);
    // The project may be named through a symlinked path that resolves to the listed clone.
    let via_alias = push(&h, json!({ "projectPath": "/alias/acme/b" })).await.unwrap();
    assert_state(&via_alias, "a", ".env.local", "synced");
    h.holds(&format!("{a}/.env.local"), "LOCAL=b\n");
}

/// reset: modified, outdated and missing files take the vault's copy; refused and missing-dir stay
#[rt::test]
async fn reset_takes_the_vaults_copy_and_leaves_missing_dir() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{a}/api/.env"), "API=1\n");
    h.put_mode(&format!("{b}/.env"), "KEY=b\n", 0o640);
    setup_env(&h, "a", &[".env", "api/.env"]).await;
    assert_state(&last_vault(&h), "b", "api/.env", "missing-dir");

    let detail = reset(&h, json!({ "projectPath": b })).await.unwrap();
    assert_state(&detail, "b", ".env", "synced");
    assert_state(&detail, "b", "api/.env", "missing-dir");
    h.holds(&format!("{b}/.env"), "KEY=one\n");
    assert_eq!(h.fs.mode(&format!("{b}/.env")), Some(0o640), "reset keeps the mode");
    let record = h.record();
    assert_eq!(baseline(&record, &b, ".env"), Some(&record.files[0].versions[0].id));

    // A reset with nothing to do changes nothing.
    let writes = h.writes();
    reset(&h, json!({ "projectPath": b })).await.unwrap();
    assert_eq!(h.writes(), writes);
}

// Setup sources, files list

/// setup: merge takes the union of keys, the primary's values winning; bad sources are refused
#[rt::test]
async fn setup_merges_and_refuses_bad_sources() {
    let h = harness().await;
    let (a, b, c) = (h.add("a"), h.add("b"), h.add("c"));
    h.put(&format!("{a}/.env"), "A=1\nB=2\n");
    h.put(&format!("{b}/.env"), "A=9\nC=3\n");
    h.put(&format!("{a}/notes.txt"), "plain text\nnot env\n");
    h.put(&format!("{b}/notes.txt"), "other\n");
    h.fs.tracked.borrow_mut().insert(c.clone(), IndexSet::from([".env".into()]));
    h.put(&format!("{c}/.env"), "TRACKED=1\n");

    refused(setup(&h, json!([merged("notes.txt", &a)]), json!([])), SecretFilesErrorCode::NotEnvFormat).await;
    refused(setup(&h, json!([from_clone(".env", &c)]), json!([])), SecretFilesErrorCode::FileRefused).await;
    refused(setup(&h, json!([from_clone(".env.x", &a)]), json!([])), SecretFilesErrorCode::SourceMissing).await;
    h.fs.refusals.borrow_mut().insert(format!("{b}/big.env"), CloneFileRefusal::TooLarge);
    refused(setup(&h, json!([from_clone("big.env", &b)]), json!([])), SecretFilesErrorCode::FileRefused).await;
    refused(setup(&h, json!([from_clone(".env", "/ws/other/a")]), json!([])), SecretFilesErrorCode::InvalidClone).await;
    let many: Vec<Value> = (0..=SECRET_FILES_MAX_PER_VAULT).map(|index| from_clone(&format!("f{index}.env"), &a)).collect();
    refused(setup(&h, json!(many), json!([])), SecretFilesErrorCode::TooManyFiles).await;
    assert_eq!(h.store.list().len(), 0, "nothing was created");

    let detail = setup(&h, json!([merged(".env", &a)]), json!([".env.local"])).await.unwrap();
    let content = h.store.read_content(&h.record().files[0].versions[0].sha256).await.unwrap();
    let parsed: Vec<_> = parse_env(&content).unwrap().into_iter().collect();
    assert_eq!(parsed, [("A", "1"), ("B", "2"), ("C", "3")].map(|(key, value)| (key.to_string(), value.to_string())));
    assert_states(&detail, ".env", &[("a", "modified"), ("b", "modified"), ("c", "refused:tracked")]);
    assert_eq!(detail.excluded, [".env.local"]);
    assert_eq!(detail.files[0].updated_by, user("a"));
}

/// files inside agent-tool folders can't be added, scanned or set up, but can still be removed
#[rt::test]
async fn files_inside_agent_tool_folders_cant_be_added() {
    let h = harness().await;
    let a = h.add("a");
    let leftover = ".claude/worktrees/wf_1/app/.env";
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{a}/{leftover}"), "KEY=leftover\n");
    refused(setup(&h, json!([from_clone(leftover, &a)]), json!([])), SecretFilesErrorCode::InvalidPath).await;
    refused(candidates(&h, json!({ "path": leftover })), SecretFilesErrorCode::InvalidPath).await;
    refused(candidates(&h, json!({ "path": "web/node_modules/x/.env" })), SecretFilesErrorCode::InvalidPath).await;
    setup_env(&h, "a", &[".env"]).await;
    refused(update_files(&h, json!({ "add": [from_clone(leftover, &a)] })), SecretFilesErrorCode::InvalidPath).await;
    // Removing still validates as a path (an older build may have added one): not managed here, so FILE_NOT_MANAGED.
    refused(update_files(&h, json!({ "unmanage": [leftover] })), SecretFilesErrorCode::FileNotManaged).await;
}

/// files: add, exclude (stops managing), include and unmanage; the per-vault limit holds
#[rt::test]
async fn files_add_exclude_include_and_unmanage() {
    let h = harness().await;
    let a = h.add("a");
    h.add("b");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{a}/.env.local"), "LOCAL=1\n");
    h.put(&format!("{a}/deploy/targets.conf"), "host a\n");
    setup_env(&h, "a", &[".env"]).await;
    assert_eq!(last_vault(&h).candidates, [".env.local"]);
    assert_eq!(last_vault(&h).new_candidates, 1);

    refused(update_files(&h, json!({})), SecretFilesErrorCode::InvalidRequest).await;
    refused(update_files(&h, json!({ "unmanage": ["deploy/targets.conf"] })), SecretFilesErrorCode::FileNotManaged).await;
    refused(update_files(&h, json!({ "exclude": [".env"], "unmanage": [".env"] })), SecretFilesErrorCode::InvalidRequest).await;
    refused(update_files(&h, json!({ "workspace": "other", "exclude": [".env.local"] })), SecretFilesErrorCode::VaultNotFound).await;

    let detail = update_files(&h, json!({ "add": [from_clone("deploy/targets.conf", &a)], "exclude": [".env.local"] })).await.unwrap();
    assert_eq!(file_paths(&detail), [".env", "deploy/targets.conf"]);
    assert_eq!(detail.excluded, [".env.local"]);
    assert_eq!(detail.candidates, [""; 0]);
    assert_state(&detail, "b", "deploy/targets.conf", "missing-dir");

    let detail = update_files(&h, json!({ "include": [".env.local"], "unmanage": ["deploy/targets.conf"] })).await.unwrap();
    assert_eq!(file_paths(&detail), [".env"]);
    assert_eq!(detail.excluded, [""; 0]);
    assert_eq!(detail.candidates, [".env.local"]);
    // Clone files stay.
    h.holds(&format!("{a}/deploy/targets.conf"), "host a\n");
    for clone in h.record().clones.values() {
        assert_eq!(clone.baselines.get("deploy/targets.conf"), None);
    }

    let detail = update_files(&h, json!({ "exclude": [".env"] })).await.unwrap();
    assert_eq!(file_paths(&detail), [""; 0]);
    assert_eq!(detail.excluded, [".env"]);

    // Up to the limit, and a file that goes makes room for another.
    let mut add = Vec::new();
    for index in 0..=SECRET_FILES_MAX_PER_VAULT {
        h.put(&format!("{a}/f{index}.env"), "KEY=one\n");
        add.push(from_clone(&format!("f{index}.env"), &a));
    }
    let last = add.pop().unwrap();
    let detail = update_files(&h, json!({ "add": add })).await.unwrap();
    assert_eq!(detail.files.len(), SECRET_FILES_MAX_PER_VAULT);
    refused(update_files(&h, json!({ "add": [last] })), SecretFilesErrorCode::TooManyFiles).await;
    let detail = update_files(&h, json!({ "add": [last], "unmanage": ["f0.env"] })).await.unwrap();
    assert_eq!(detail.files.len(), SECRET_FILES_MAX_PER_VAULT);
}

// Plugin switch, store availability

/// plugin off: no watcher, no timer, no write; mutations 409, reads answer; turning it on reconciles
#[rt::test]
async fn plugin_off_reads_answer_and_nothing_is_written() {
    let h = harness().await;
    let a = h.add("a");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    assert!(!h.fs.open_watches().is_empty());
    assert_eq!(h.pending(FakeTimerKind::Interval), 1);

    h.plugin.set(false);
    h.settle().await;
    assert_eq!(h.fs.open_watches().len(), 0, "every watcher stops");
    assert_eq!(h.pending(FakeTimerKind::Interval), 0);
    assert!(!h.service.is_enabled());

    let b = h.add("b");
    let b_env = format!("{b}/.env");
    let writes = h.writes();
    h.service.notify_projects_listed();
    h.service.notify_project_created(&b).await;
    h.service.reconcile(true).await;
    assert_eq!(h.pending(FakeTimerKind::Timeout), 0);

    assert_state(&vault(&h).await, "b", ".env", "missing");
    assert_eq!(h.service.list().await.unwrap().vaults.len(), 1);
    assert_eq!(candidates(&h, json!({})).await.unwrap().candidates.len(), 1);
    let compared = compare(&h, json!({ "projectPath": b, "path": ".env" })).await.unwrap();
    assert!(matches!(compared.compare, SecretFileCompare::Missing { .. }));

    let disabled = SecretFilesErrorCode::SecretFilesDisabled;
    refused(setup(&h, json!([]), json!([])), disabled).await;
    refused(update_files(&h, json!({ "exclude": [".env.local"] })), disabled).await;
    refused(push(&h, json!({ "projectPath": a })), disabled).await;
    refused(reset(&h, json!({ "projectPath": b })), disabled).await;
    refused(h.service.delete_vault(WS, REPO), disabled).await;
    assert_eq!(h.writes(), writes, "nothing was touched");
    h.lacks(&b_env);

    h.plugin.set(true);
    h.settle().await;
    // Turning the plugin on reconciles.
    h.holds(&b_env, "KEY=one\n");
    assert_eq!(h.pending(FakeTimerKind::Interval), 1);
}

/// a read made while the plugin was off is not served once it is on, also when the reconcile can't list the projects
#[rt::test]
async fn a_read_made_while_off_is_not_served_once_on() {
    let listing_fails = Rc::new(Cell::new(false));
    let fails = listing_fails.clone();
    let overrides = move |options: &mut SecretFilesServiceOptions| {
        let list_projects = options.list_projects.clone();
        options.list_projects = Rc::new(move || {
            if fails.get() {
                return Box::pin(async { Err(rt::Error::new("no listing").with_code("EIO")) });
            }
            list_projects()
        });
    };
    let h = make_harness(HarnessOptions { enabled: Some(false), overrides: Some(Box::new(overrides)) }).await;
    let a = h.add("a");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.plugin.set(true);
    setup_env(&h, "a", &[".env"]).await;
    h.plugin.set(false);
    assert_state(&vault(&h).await, "a", ".env", "synced");
    h.put(&format!("{a}/.env"), "KEY=two\n");

    listing_fails.set(true);
    h.plugin.set(true);
    h.settle().await;
    listing_fails.set(false);
    assert_state(&vault(&h).await, "a", ".env", "modified");
}

/// list: a vault deleted while the list is being built is left out
#[rt::test]
async fn list_leaves_out_a_vault_deleted_meanwhile() {
    const OTHER: &str = "github.com/acme/other";
    let h = harness().await;
    let a = h.add("a");
    let a_env = format!("{a}/.env");
    h.put(&a_env, "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    let x = h.clone("x", HarnessCloneOptions { repo_key: Some(OTHER.into()), ..Default::default() });
    h.put(&format!("{x}/.env"), "KEY=x\n");
    let request = json!({ "workspace": WS, "repoKey": OTHER, "files": [from_clone(".env", &x)], "excluded": [] });
    h.service.setup(&request, SecretFilesActor::User).await.unwrap();
    let listed = async || h.service.list().await.unwrap().vaults.into_iter().map(|vault| vault.repo_key).collect::<Vec<_>>();
    assert_eq!(listed().await, [REPO, OTHER]);

    // While off every read evaluates: the second vault goes as the first one's clone is read.
    h.plugin.set(false);
    let store = h.store.clone();
    *h.fs.on_read.borrow_mut() = Some(Rc::new(move |abs| {
        if abs == a_env {
            store.records.borrow_mut().shift_remove(&format!("{WS}\0{OTHER}"));
        }
    }));
    assert_eq!(listed().await, [REPO]);
}

/// a plugin that is off at start arms nothing; an unreadable store answers 503 on mutations
#[rt::test]
async fn off_at_start_arms_nothing_and_an_unreadable_store_is_unavailable() {
    let h = make_harness(HarnessOptions { enabled: Some(false), ..Default::default() }).await;
    assert_eq!(h.timers.timers.borrow().len(), 0);
    h.store.writable.set(false);
    h.plugin.set(true);
    h.settle().await;
    h.add("a");
    let error = refused(setup(&h, json!([]), json!([])), SecretFilesErrorCode::SecretFilesUnavailable).await;
    assert_eq!(error.status, 503);
}

// Reconcile triggers

/// reconcile triggers: a projects listing (debounced), a created project (immediate), the interval
#[rt::test]
async fn reconcile_triggers_listing_created_project_and_interval() {
    let h = harness().await;
    let a = h.add("a");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;

    // Listing: debounced into one pass.
    let b = h.add("b");
    h.service.notify_projects_listed();
    h.service.notify_projects_listed();
    assert_eq!(h.timers.pending(FakeTimerKind::Timeout, Some(1000)).len(), 1);
    h.lacks(&format!("{b}/.env"));
    h.timers.fire_timeouts(Some(1000));
    h.settle().await;
    h.holds(&format!("{b}/.env"), "KEY=one\n");

    // A server clone gets its files before the create route answers.
    let c = h.add("c");
    h.service.notify_project_created(&c).await;
    h.holds(&format!("{c}/.env"), "KEY=one\n");
    // An unrelated or archived project: nothing.
    let other = h.clone("x", HarnessCloneOptions { repo_key: Some("github.com/acme/other".into()), ..Default::default() });
    h.service.notify_project_created(&other).await;
    h.lacks(&format!("{other}/.env"));

    // The 5-minute safety net (a clone made by hand in a terminal).
    let d = h.add("d");
    assert_eq!(h.timers.pending(FakeTimerKind::Interval, Some(5 * 60_000)).len(), 1);
    h.timers.fire_intervals();
    h.settle().await;
    h.holds(&format!("{d}/.env"), "KEY=one\n");
}

/// A harness whose `now` is the returned clock.
async fn harness_with_clock(unlisted_grace_ms: Option<i64>) -> (Harness, Rc<Cell<i64>>) {
    let clock = Rc::new(Cell::new(date::utc(2026, 9, 19, 12, 0, 0, 0)));
    let now = clock.clone();
    let h = harness_with(move |options| {
        options.now = Some(Rc::new(move || Date::from_ms(now.get())));
        options.unlisted_grace_ms = unlisted_grace_ms;
    })
    .await;
    (h, clock)
}

/// an unlisted clone keeps its baselines through the grace period, then is pruned; an archived clone keeps its baseline
#[rt::test]
async fn an_unlisted_clone_is_pruned_after_the_grace_period() {
    const HOUR: i64 = 60 * 60_000;
    let (h, clock) = harness_with_clock(Some(24 * HOUR)).await;
    let (a, b, c) = (h.add("a"), h.add("b"), h.add("c"));
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    let kept = baseline(&h.record(), &b, ".env").cloned();
    assert!(kept.is_some());
    let b_project = h.unlist(&b);
    h.projects.borrow_mut().iter_mut().find(|project| project.path == c).unwrap().is_archived = Some(true);
    h.service.reconcile(true).await;
    let record = h.record();
    assert_eq!(baseline(&record, &b, ".env"), kept.as_ref(), "kept while unlisted");
    assert_eq!(record.clones[&b].unlisted_at, Some(date::iso(clock.get())));
    assert!(baseline(&record, &c, ".env").is_some());
    assert_eq!(record.clones[&c].unlisted_at, None, "an archived clone is still listed");
    assert_eq!(clone_names(&last_vault(&h)), ["a"]);

    // b drops out briefly, its .env is deleted meanwhile, and it comes back: still `deleted` (flagged), never copied back in.
    h.remove(&format!("{b}/.env"));
    clock.set(clock.get() + HOUR);
    h.service.reconcile(true).await;
    h.projects.borrow_mut().push(b_project);
    h.service.reconcile(true).await;
    assert_eq!(h.record().clones[&b].unlisted_at, None, "listed again");
    assert_state(&last_vault(&h), "b", ".env", "deleted");
    h.lacks(&format!("{b}/.env"));

    // Unlisted past the grace period: pruned.
    h.unlist(&b);
    h.service.reconcile(true).await;
    clock.set(clock.get() + 24 * HOUR + 1);
    h.service.reconcile(true).await;
    assert_eq!(h.record().clones.get(&b), None);
}

// Watchers, feedback, events

/// watchers: per directory with a managed file plus the root, filtered by name, debounced per clone
#[rt::test]
async fn watchers_per_directory_filtered_by_name_and_debounced_per_clone() {
    let h = harness().await;
    let a = h.add("a");
    h.add("b");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{a}/api/.env"), "API=1\n");
    setup_env(&h, "a", &[".env", "api/.env"]).await;
    let mut dirs: Vec<_> = h.fs.open_watches().iter().map(|watch| watch.dir.clone()).collect();
    dirs.sort();
    // b has no api/ directory: only its root is watched (the root sees api/ appear).
    assert_eq!(dirs, [a.clone(), format!("{a}/api"), root("b")]);

    // An unrelated name: nothing scheduled.
    h.edit(&format!("{a}/README.md"), "x");
    assert_eq!(h.pending(FakeTimerKind::Timeout), 0);
    // A burst of events: one debounced check.
    let events = h.event_count();
    h.edit(&format!("{a}/.env"), "KEY=two\n");
    h.edit(&format!("{a}/.env"), "KEY=three\n");
    h.edit(&format!("{a}/api/.env"), "API=2\n");
    assert_eq!(h.timers.pending(FakeTimerKind::Timeout, Some(500)).len(), 1);
    assert_eq!(h.event_count(), events, "nothing happens before the debounce fires");
    h.timers.fire_timeouts(Some(500));
    h.settle().await;
    assert_eq!(h.event_count(), events + 1);
    assert_state(&last_vault(&h), "a", ".env", "modified");
    assert_state(&last_vault(&h), "a", "api/.env", "modified");

    // A watch that errors is re-armed by the next check of that clone.
    (h.open_watch(&a).unwrap().on_error)(&rt::Error::new("EIO"));
    h.fs.emit(&format!("{a}/api/.env"));
    h.timers.fire_timeouts(Some(500));
    h.settle().await;
    assert!(h.open_watch(&a).is_some(), "the root watch is back");

    // A parent directory that appears: the root sees it, the check copies the file in.
    let c = h.add("c");
    h.service.reconcile(false).await;
    assert_state(&last_vault(&h), "c", "api/.env", "missing-dir");
    h.fs.mkdir(&format!("{c}/api"));
    h.report(&c, "api");
    h.timers.fire_timeouts(Some(500));
    h.settle().await;
    h.holds(&format!("{c}/api/.env"), "API=1\n");
}

/// the service's own writes settle: no feedback loop, no extra write, store write or event
#[rt::test]
async fn the_services_own_writes_settle() {
    let h = harness().await;
    let a = h.add("a");
    h.add("b");
    h.add("c");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.edit(&format!("{a}/.env"), "KEY=two\n");
    drain(&h).await;
    push(&h, json!({ "projectPath": a })).await.unwrap();
    // Writes into b and c fired their watches.
    assert!(h.pending(FakeTimerKind::Timeout) > 0);
    let before = (h.writes(), h.store.updates.get(), h.event_count());
    assert_eq!(drain(&h).await, 1);
    assert_eq!((h.writes(), h.store.updates.get(), h.event_count()), before);
}

/// events go out only when a vault's detail changed; deleting the vault announces it and leaves clone files
#[rt::test]
async fn events_go_out_only_on_a_change_and_a_delete_is_announced() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    let count = h.event_count();
    assert!(count >= 1);
    vault(&h).await;
    h.service.list().await.unwrap();
    h.service.reconcile(true).await;
    h.fs.emit(&format!("{a}/.env"));
    drain(&h).await;
    assert_eq!(h.event_count(), count, "nothing changed, nothing published");

    h.service.delete_vault(WS, REPO).await.unwrap();
    let deleted = SecretFilesChangedPayload::Deleted { workspace: WS.into(), repo_key: REPO.into(), deleted: true };
    assert_eq!(h.events.borrow().last(), Some(&deleted));
    h.holds(&format!("{b}/.env"), "KEY=one\n");
    assert_eq!(h.fs.open_watches().len(), 0);
    refused(h.service.get_vault(WS, REPO), SecretFilesErrorCode::VaultNotFound).await;
    refused(h.service.delete_vault(WS, REPO), SecretFilesErrorCode::VaultNotFound).await;
}

// Reads: candidates, compare

/// candidates: variants grouped by content, newest first, value classes without values, refusals
#[rt::test]
async fn candidates_group_variants_newest_first_with_value_classes() {
    let h = harness().await;
    let (a, b, c, d) = (h.add("a"), h.add("b"), h.add("c"), h.add("d"));
    let put_at = |path: String, content: &str, ms: f64| h.fs.put(&path, content, FakePutOptions { mtime_ms: Some(ms), ..Default::default() });
    put_at(format!("{a}/.env"), "A=1\nB=2\n", 1000.0);
    put_at(format!("{b}/.env"), "A=1\nB=3\nC=4\n", 3000.0);
    put_at(format!("{c}/.env"), "A=1\nB=2\n", 2000.0);
    h.put(&format!("{d}/.env"), "A=1\n");
    h.fs.tracked.borrow_mut().insert(d.clone(), IndexSet::from([".env".into()]));
    h.put(&format!("{d}/.env.local"), "L=1\n");
    h.put(&format!("{a}/deploy/targets.conf"), "one\ntwo\n");

    let scan = candidates(&h, json!({})).await.unwrap();
    assert_eq!(scan.clones.iter().map(|clone| clone.project_name.as_str()).collect::<Vec<_>>(), ["a", "b", "c", "d"]);
    assert_eq!(scan.candidates.iter().map(|candidate| candidate.path.as_str()).collect::<Vec<_>>(), [".env", ".env.local"]);
    assert_eq!(
        json::to_value(&scan.candidates[0]),
        json!({
            "path": ".env",
            "conventional": true,
            "managed": false,
            "excluded": false,
            "format": "env",
            "variants": [
                { "variantId": "v1", "projectPaths": [b], "modifiedAt": "1970-01-01T00:00:03.000Z", "keyCount": 3 },
                { "variantId": "v2", "projectPaths": [a, c], "modifiedAt": "1970-01-01T00:00:02.000Z", "keyCount": 2 }
            ],
            "defaultVariantId": "v1",
            "keys": [
                { "key": "A", "byVariant": { "v1": 0, "v2": 0 } },
                { "key": "B", "byVariant": { "v1": 0, "v2": 1 } },
                { "key": "C", "byVariant": { "v1": 0, "v2": null } }
            ],
            "refused": [{ "projectPath": d, "refusal": "tracked" }]
        })
    );

    let single = candidates(&h, json!({ "path": "deploy/targets.conf" })).await.unwrap();
    assert_eq!(single.candidates.len(), 1);
    assert_eq!(single.candidates[0].format, SecretFileCandidateFormat::Lines);
    assert!(!single.candidates[0].conventional);
    assert_eq!(single.candidates[0].variants.iter().map(|variant| variant.line_count).collect::<Vec<_>>(), [Some(2)]);
    refused(candidates(&h, json!({ "path": "/etc/passwd" })), SecretFilesErrorCode::InvalidPath).await;
    refused(candidates(&h, json!({ "workspace": "../x" })), SecretFilesErrorCode::InvalidRequest).await;
    refused(candidates(&h, json!({ "repoKey": "Not/A/Key" })), SecretFilesErrorCode::InvalidRequest).await;
}

/// compare: names only, the clone on the left; unmanaged or refused files are refused
#[rt::test]
async fn compare_names_only_with_the_clone_on_the_left() {
    let h = harness().await;
    let (a, b, c) = (h.add("a"), h.add("b"), h.add("c"));
    h.put(&format!("{a}/.env"), "A=1\nB=2\n");
    h.put(&format!("{b}/.env"), "A=1\nB=9\nC=3\n");
    setup_env(&h, "a", &[".env"]).await;
    let compared = compare(&h, json!({ "projectPath": b, "path": ".env" })).await.unwrap();
    let b_token = token_in(&last_vault(&h), "b", ".env");
    assert!(b_token.is_some());
    let key = |key: &str, change| SecretFileCompareKey { key: key.into(), change };
    let keys = vec![key("A", SecretKeyChange::Same), key("B", SecretKeyChange::Changed), key("C", SecretKeyChange::Added)];
    let expected = SecretFileCompareResponse { path: ".env".into(), compare: SecretFileCompare::Env { keys }, content_token: b_token };
    assert_eq!(compared, expected);
    refused(compare(&h, json!({ "projectPath": b, "path": ".env.other" })), SecretFilesErrorCode::FileNotManaged).await;
    h.fs.refusals.borrow_mut().insert(format!("{c}/.env"), CloneFileRefusal::Symlink);
    refused(compare(&h, json!({ "projectPath": c, "path": ".env" })), SecretFilesErrorCode::FileRefused).await;
    refused(compare(&h, json!({ "projectPath": "/ws/acme/none", "path": ".env" })), SecretFilesErrorCode::InvalidClone).await;
}

/// an agent's push is stamped with its thread
#[rt::test]
async fn an_agents_push_is_stamped_with_its_thread() {
    let h = harness().await;
    let a = h.add("a");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.put(&format!("{a}/.env"), "KEY=two\n");
    let actor = SecretFilesActor::Agent { thread_id: "thread-1".into() };
    let pushed = h.service.push(&of_vault(json!({ "projectPath": a })), actor).await.unwrap();
    assert_eq!(
        pushed.files[0].updated_by,
        SecretFileUpdatedBy { kind: SecretFileUpdatedByKind::Agent, thread_id: Some("thread-1".into()), project_name: Some("a".into()) }
    );
}

// Secrets never leak

/// no secret value or content hash ever appears in a result, an error, an event or a log line
#[rt::test]
async fn no_secret_value_or_content_hash_ever_leaks() {
    const SECRET_A: &str = "sk_live_SUPERSECRET_alpha_7f3k";
    const SECRET_B: &str = "sk_live_SUPERSECRET_bravo_9q2z";
    const SECRET_C: &str = "hunter2-SUPERSECRET-charlie";
    let h = harness().await;
    let (a, b, c) = (h.add("a"), h.add("b"), h.add("c"));
    let contents = [
        format!("API_KEY={SECRET_A}\nDB={SECRET_B}\n"),
        format!("API_KEY={SECRET_B}\nOTHER={SECRET_C}\n"),
        format!("just a {SECRET_C} line\n"),
        format!("API_KEY={SECRET_C}\n"),
    ];
    h.put(&format!("{a}/.env"), &contents[0]);
    h.put(&format!("{b}/.env"), &contents[1]);
    h.put(&format!("{a}/deploy/targets.conf"), &contents[2]);
    h.put(&format!("{b}/deploy/targets.conf"), &format!("host {SECRET_B}\n"));
    h.fs.mkdir(&format!("{c}/deploy"));
    h.fs.refusals.borrow_mut().insert(format!("{c}/.env"), CloneFileRefusal::Symlink);

    fn output<T: serde::Serialize>(outcome: rt::Result<T>) -> Value {
        match outcome {
            Ok(value) => json::to_value(&value),
            Err(error) => json!({ "name": error.name(), "message": error.message(), "code": error.code() }),
        }
    }
    let conf = "deploy/targets.conf";
    let mut outputs = vec![
        output(candidates(&h, json!({})).await),
        output(candidates(&h, json!({ "path": conf })).await),
        output(setup(&h, json!([merged(conf, &a)]), json!([])).await),
        output(setup(&h, json!([from_clone(".env", &c)]), json!([])).await),
        output(setup(&h, json!([merged(".env", &a), from_clone(conf, &a)]), json!([])).await),
    ];
    drain(&h).await;
    h.edit(&format!("{b}/.env"), &contents[3]);
    drain(&h).await;
    outputs.push(output(compare(&h, json!({ "projectPath": b, "path": ".env" })).await));
    outputs.push(output(compare(&h, json!({ "projectPath": b, "path": conf })).await));
    outputs.push(output(compare(&h, json!({ "projectPath": c, "path": ".env" })).await));
    outputs.push(output(push(&h, json!({ "projectPath": b })).await));
    outputs.push(output(push(&h, json!({ "projectPath": b })).await));
    // A write that fails logs a line; its error quotes the content.
    h.edit(&format!("{a}/{conf}"), &contents[2]);
    drain(&h).await;
    let failure = format!("could not write {} (sha256 {})", contents[2], sha(&contents[2]));
    h.fs.write_fails.borrow_mut().insert(format!("{a}/{conf}"), failure);
    outputs.push(output(reset(&h, json!({ "projectPath": a })).await));
    outputs.push(output(h.service.get_vault(WS, REPO).await));
    outputs.push(output(h.service.list().await));
    drain(&h).await;

    assert!(h.event_count() > 0 && outputs.len() > 10);
    assert_eq!(*h.logs.borrow(), ["secret-files: could not reset deploy/targets.conf in a (EIO)"]);
    let everything = json::stringify(&json!({ "outputs": outputs, "events": *h.events.borrow(), "logs": *h.logs.borrow() }));
    assert!(!everything.contains("SUPERSECRET"));
    let mut hashes: IndexSet<String> = h.store.blobs.borrow().keys().cloned().chain(contents.iter().map(sha)).collect();
    for record in h.store.list() {
        hashes.extend(record.files.into_iter().flat_map(|file| file.versions).map(|version| version.sha256));
    }
    for hash in &hashes {
        assert!(!everything.contains(hash), "a content hash leaked");
    }
    // Content tokens are out there, and none is (or holds) a content hash, in hex or base64url.
    let tokens: Vec<&str> = everything.split("\"contentToken\":\"").skip(1).filter_map(|rest| rest.split('"').next()).collect();
    assert!(!tokens.is_empty(), "details and compares carry content tokens");
    for token in tokens {
        for hash in &hashes {
            assert!(!hash.contains(token) && !token.contains(&hash[..16]), "a token is a content hash");
            let raw: Vec<u8> = (0..32).map(|index| u8::from_str_radix(&hash[index * 2..index * 2 + 2], 16).unwrap()).collect();
            assert!(!base64::encode_url(raw).starts_with(token), "a token is a content hash");
        }
    }
}

// Review fixes: retired history, content tokens and expect, revisions

/// unmanage and exclude retire a file with its history; adding it again starts a new history
#[rt::test]
async fn a_file_no_longer_managed_is_retired_with_its_history() {
    let h = harness().await;
    let a = h.add("a");
    h.add("b");
    let a_env = format!("{a}/.env");
    h.put(&a_env, "KEY=one\n");
    h.put(&format!("{a}/.env.local"), "LOCAL=1\n");
    setup_env(&h, "a", &[".env", ".env.local"]).await;
    h.put(&a_env, "KEY=two\n");
    push(&h, json!({ "projectPath": a })).await.unwrap();
    let before = ids(file(&h.record(), ".env"));
    assert_eq!(before.len(), 2);

    let detail = update_files(&h, json!({ "unmanage": [".env"], "exclude": [".env.local"] })).await.unwrap();
    assert_eq!(file_paths(&detail), [""; 0]);
    let record = h.record();
    assert_eq!(retired(&record, ".env").map(ids), Some(before.clone()));
    assert_eq!(retired(&record, ".env.local").map(|file| file.versions.len()), Some(1));
    for version in record.retired.iter().flatten().flat_map(|file| &file.versions) {
        assert!(h.store.blobs.borrow().contains_key(&version.sha256));
    }
    // Clone files stay.
    h.holds(&a_env, "KEY=two\n");

    // Re-adding starts a fresh history from its source; the retired one stays for recovery.
    h.put(&a_env, "KEY=three\n");
    update_files(&h, json!({ "add": [from_clone(".env", &a)] })).await.unwrap();
    let record = h.record();
    assert_eq!(file(&record, ".env").versions.len(), 1);
    assert_eq!(retired(&record, ".env").map(|file| file.versions.len()), Some(2));
    // Retired again: both histories merged, newest first.
    update_files(&h, json!({ "unmanage": [".env"] })).await.unwrap();
    let record = h.record();
    let both = ids(retired(&record, ".env").unwrap());
    assert_eq!(both.len(), 3);
    assert_eq!(both[1..], before);
    assert_eq!(record.retired.unwrap()[0].path, ".env", "the latest retirement first");
}

/// content tokens: per clone copy, stable for the same content, changing with it, absent without a copy
#[rt::test]
async fn content_tokens_are_per_clone_copy_and_follow_the_content() {
    let h = harness().await;
    let a = h.add("a");
    h.add("b");
    let c = h.add("c");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.fs.mkdir(&format!("{c}/api"));
    h.put(&format!("{a}/api/.env"), "API=1\n");
    h.fs.tracked.borrow_mut().insert(c, IndexSet::from([".env".into()]));
    let detail = setup_env(&h, "a", &[".env", "api/.env"]).await;
    let (ta, tb) = (token_in(&detail, "a", ".env"), token_in(&detail, "b", ".env"));
    assert!(ta.is_some() && tb.is_some());
    assert_ne!(ta, tb, "same content in two clones: two tokens");
    assert_eq!(token_in(&detail, "b", "api/.env"), None, "missing-dir: no copy, no token");
    assert_eq!(token_in(&detail, "c", ".env"), None, "refused: no token");
    assert_eq!(token_in(&last_vault(&h), "a", ".env"), ta);
    h.edit(&format!("{a}/.env"), "KEY=two\n");
    drain(&h).await;
    let changed = token_in(&last_vault(&h), "a", ".env");
    assert!(changed.is_some() && changed != ta);
    h.edit(&format!("{a}/.env"), "KEY=one\n");
    drain(&h).await;
    assert_eq!(token_in(&last_vault(&h), "a", ".env"), ta, "the same content again: the same token");
}

/// push / reset with expect: a copy that changed since it was shown is CONTENT_CHANGED and nothing is written
#[rt::test]
async fn expect_refuses_a_copy_that_changed_since_it_was_shown() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    let (a_env, b_env) = (format!("{a}/.env"), format!("{b}/.env"));
    h.put(&a_env, "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.edit(&a_env, "KEY=seen\n");
    drain(&h).await;
    let shown = compare(&h, json!({ "projectPath": a, "path": ".env" })).await.unwrap().content_token.unwrap();
    // Edited again after the card / the UI showed it.
    h.put(&a_env, "KEY=unseen\n");
    let (updates, writes) = (h.store.updates.get(), h.writes());
    let expecting = |expect: Value| push(&h, json!({ "projectPath": a, "expect": expect }));
    let with_files = json!({ "projectPath": a, "files": [".env"], "expect": { ".env": shown } });
    refused(push(&h, with_files.clone()), SecretFilesErrorCode::ContentChanged).await;
    assert_eq!(h.store.updates.get(), updates, "the vault did not move");
    assert_eq!(h.writes(), writes, "no clone was written");
    h.holds(&b_env, "KEY=one\n");
    refused(expecting(json!({ ".env": null })), SecretFilesErrorCode::ContentChanged).await;
    refused(expecting(json!({ "nope/.env": null })), SecretFilesErrorCode::FileNotManaged).await;
    refused(expecting(json!({ ".env": 5 })), SecretFilesErrorCode::InvalidRequest).await;
    refused(expecting(json!([".env"])), SecretFilesErrorCode::InvalidRequest).await;

    // The content the caller saw: pushed.
    h.put(&a_env, "KEY=seen\n");
    let pushed = push(&h, with_files).await.unwrap();
    assert_state(&pushed, "b", ".env", "synced");
    h.holds(&b_env, "KEY=seen\n");

    // Reset: the copy about to be overwritten must still be the one shown.
    h.edit(&b_env, "KEY=b-edit\n");
    drain(&h).await;
    let b_shown = token_in(&last_vault(&h), "b", ".env").unwrap();
    h.put(&b_env, "KEY=b-edit-2\n");
    refused(reset(&h, json!({ "projectPath": b, "expect": { ".env": b_shown } })), SecretFilesErrorCode::ContentChanged).await;
    h.holds(&b_env, "KEY=b-edit-2\n");
    h.remove(&b_env);
    reset(&h, json!({ "projectPath": b, "expect": { ".env": null } })).await.unwrap();
    h.holds(&b_env, "KEY=seen\n");
}

/// revisions: one boot, seq grows on every published change (clone states included); reads carry the current one
#[rt::test]
async fn revisions_grow_on_every_published_change() {
    let h = harness().await;
    let a = h.add("a");
    h.add("b");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    let first = setup_env(&h, "a", &[".env"]).await;
    let boot = first.revision.unwrap().boot;
    let revision = |event: &SecretFilesChangedPayload| match event {
        SecretFilesChangedPayload::Changed { vault } => vault.revision.clone(),
        SecretFilesChangedPayload::Deleted { .. } => None,
    };
    let published: Vec<SecretVaultRevision> = h.events.borrow().iter().map(|event| revision(event).unwrap()).collect();
    assert!(published.iter().all(|revision| revision.boot == boot));
    assert!(published.windows(2).all(|pair| pair[0].seq < pair[1].seq), "strictly increasing");
    let latest = last_vault(&h).revision.unwrap();
    // A read with nothing changed: the current revision, no event.
    let events = h.event_count();
    assert_eq!(vault(&h).await.revision.as_ref(), Some(&latest));
    assert_eq!(h.event_count(), events);
    // A clone-state-only change (the vault record doesn't move): a new seq.
    h.edit(&format!("{a}/.env"), "KEY=two\n");
    drain(&h).await;
    let after = last_vault(&h);
    assert_eq!(after.updated_at, first.updated_at);
    assert!(after.revision.as_ref().unwrap().seq > latest.seq);
    assert_eq!(vault(&h).await.revision, after.revision);
    // Another service (a daemon restart): another boot.
    let other = harness().await;
    let oa = other.add("a");
    other.put(&format!("{oa}/.env"), "KEY=one\n");
    assert_ne!(setup_env(&other, "a", &[".env"]).await.revision.unwrap().boot, boot);
}

// Review fixes: shutdown, watchers, create-only copies, plugin off, git failures, runtimes

/// Lets `h`'s pass run until `runs` git calls hang.
async fn until_git_hangs(h: &Harness, runs: usize) {
    let mut spins = 0;
    while h.fs.git_signals.borrow().len() < runs {
        assert!(spins < 10_000, "the pass never reached git");
        spins += 1;
        tick().await;
    }
}

/// stop() returns at once with git in flight: the git run is aborted, nothing is written, idle() settles
#[rt::test]
async fn stop_aborts_git_in_flight_and_nothing_is_written() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.remove(&format!("{b}/.env"));
    // b looks new again (no baseline): a full pass would copy it in, but git never answers.
    h.forget_clones().await;
    h.fs.git_hangs.set(true);
    h.fs.git_signals.borrow_mut().clear();
    let pass = h.service.reconcile(true);
    // Let the pass reach git (it then hangs there until aborted).
    until_git_hangs(&h, 1).await;
    let writes = h.writes();
    h.service.stop();
    assert!(!pass.is_settled(), "stop() does not wait");
    assert!(h.fs.git_signals.borrow().iter().all(AbortSignal::aborted), "every git run in flight is aborted");
    assert_eq!(h.fs.open_watches().len(), 0);
    assert_eq!(h.pending(FakeTimerKind::Interval) + h.pending(FakeTimerKind::Timeout), 0);
    pass.await;
    h.service.idle().await;
    assert_eq!(h.writes(), writes, "nothing was written after stop");
    h.lacks(&format!("{b}/.env"));
    refused(push(&h, json!({ "projectPath": a })), SecretFilesErrorCode::SecretFilesDisabled).await;
}

/// a watched directory deleted and recreated is re-armed: by an event naming it, or by its new identity
#[rt::test]
async fn a_watched_directory_deleted_and_recreated_is_re_armed() {
    let h = harness().await;
    let a = h.add("a");
    let api = format!("{a}/api");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.put(&format!("{api}/.env"), "API=1\n");
    setup_env(&h, "a", &[".env", "api/.env"]).await;
    let first = h.open_watch(&api).unwrap();

    // 1. The watch reports its own directory (inotify's delete-self): closed, re-armed by the check.
    h.fs.rmdir(&api, FakeRemoveOptions::default());
    h.fs.mkdir(&api);
    (first.on_change)(Some("api"));
    assert!(first.closed.get());
    drain(&h).await;
    let second = h.open_watch(&api).unwrap();
    assert!(!Rc::ptr_eq(&second, &first), "a new watch on the new directory");
    // The deleted file is not copied back (it had a baseline).
    h.lacks(&format!("{api}/.env"));
    assert_state(&last_vault(&h), "a", "api/.env", "deleted");

    // 2. Only the root sees it (the old watch says nothing): the new inode is noticed and re-armed.
    h.fs.rmdir(&api, FakeRemoveOptions { notify: true });
    h.fs.mkdir(&api);
    h.report(&a, "api");
    drain(&h).await;
    assert!(second.closed.get());
    let third = h.open_watch(&api).unwrap();
    assert!(!Rc::ptr_eq(&third, &second));
    // The new watch works: an edit there is checked.
    h.edit(&format!("{api}/.env"), "API=new\n");
    assert_eq!(h.timers.pending(FakeTimerKind::Timeout, Some(500)).len(), 1);
    drain(&h).await;
    assert_state(&last_vault(&h), "a", "api/.env", "modified");
}

/// a missing copy is create-only: a file that appears right before the write is never clobbered
#[rt::test]
async fn a_missing_copy_is_create_only() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    let b_env = format!("{b}/.env");
    h.put(&format!("{a}/.env"), "KEY=vault\n");
    h.race(&b_env, "KEY=users-own\n");
    setup_env(&h, "a", &[".env"]).await;
    h.holds(&b_env, "KEY=users-own\n");
    assert_eq!(baseline(&h.record(), &b, ".env"), None, "no baseline for a copy that never landed");
    *h.fs.on_before_write.borrow_mut() = None;
    h.service.reconcile(true).await;
    assert_state(&last_vault(&h), "b", ".env", "modified");
    h.holds(&b_env, "KEY=users-own\n");
    assert!(h.fs.writes.borrow().iter().all(|write| write.path != b_env || write.options.create_only));
}

/// plugin turned off during a pass: the remaining writes and the vault write don't happen
#[rt::test]
async fn plugin_off_during_a_pass_stops_the_remaining_writes() {
    let h = harness().await;
    let (a, b, c) = (h.add("a"), h.add("b"), h.add("c"));
    let b_env = format!("{b}/.env");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.remove(&b_env);
    h.remove(&format!("{c}/.env"));
    h.forget_clones().await;
    let updates = h.store.updates.get();
    // The plugin goes off as the pass re-reads b's file right before writing it (its 2nd read).
    let (plugin, watched, b_reads) = (h.plugin.clone(), b_env.clone(), Cell::new(0));
    *h.fs.on_read.borrow_mut() = Some(Rc::new(move |abs| {
        if abs == watched {
            b_reads.set(b_reads.get() + 1);
            if b_reads.get() == 2 {
                plugin.set(false);
            }
        }
    }));
    h.service.reconcile(true).await;
    h.settle().await;
    assert!(!h.service.is_enabled());
    h.lacks(&b_env);
    h.lacks(&format!("{c}/.env"));
    assert_eq!(h.store.updates.get(), updates, "no baseline / housekeeping write");
}

/// plugin off: a read never prunes or rewrites vaults.json
#[rt::test]
async fn plugin_off_a_read_never_rewrites_the_vault() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.plugin.set(false);
    h.settle().await;
    h.unlist(&b);
    let updates = h.store.updates.get();
    vault(&h).await;
    h.service.list().await.unwrap();
    h.service.reconcile(true).await;
    assert_eq!(h.store.updates.get(), updates);
    let record = h.record();
    assert!(baseline(&record, &b, ".env").is_some());
    assert_eq!(record.clones[&b].unlisted_at, None);
}

/// git failing in a clone fails closed: unknown paths refused unreadable and never written; a known answer is kept
#[rt::test]
async fn git_failing_in_a_clone_fails_closed() {
    let h = harness().await;
    let (a, b, c) = (h.add("a"), h.add("b"), h.add("c"));
    let b_env = format!("{b}/.env");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.fs.git_fails.borrow_mut().insert(b.clone());
    setup_env(&h, "a", &[".env"]).await;
    // b: git never answered, so it is refused and nothing copied in.
    assert_state(&last_vault(&h), "b", ".env", "refused:unreadable");
    h.lacks(&b_env);
    assert_state(&last_vault(&h), "c", ".env", "synced");
    // c: git answered once, then fails; its last answer still holds (it keeps syncing).
    h.fs.git_fails.borrow_mut().insert(c.clone());
    h.put(&format!("{a}/.env"), "KEY=two\n");
    push(&h, json!({ "projectPath": a })).await.unwrap();
    h.holds(&format!("{c}/.env"), "KEY=two\n");
    h.fs.git_fails.borrow_mut().shift_remove(&c);
    // b: still refused by push and reset.
    reset(&h, json!({ "projectPath": b })).await.unwrap();
    h.lacks(&b_env);
    // The setup scan shows it refused there too; a source there is refused.
    let scan = candidates(&h, json!({})).await.unwrap();
    let env = scan.candidates.iter().find(|candidate| candidate.path == ".env").unwrap();
    assert_eq!(env.refused, [SecretFileCandidateRefusal { project_path: b.clone(), refusal: SecretFileRefusal::Unreadable }]);
    h.put(&format!("{b}/.env.b"), "B=1\n");
    refused(update_files(&h, json!({ "add": [from_clone(".env.b", &b)] })), SecretFilesErrorCode::FileRefused).await;
    // Git works again: the next full pass copies the file in.
    h.fs.git_fails.borrow_mut().shift_remove(&b);
    h.service.reconcile(true).await;
    h.holds(&b_env, "KEY=two\n");
}

// Re-review fixes: fresh evaluations on 409, tracked retry, abort listeners, reset re-check

/// a 409 CONTENT_CHANGED keeps the evaluation it made: a refetch shows the new token and a retry with it succeeds
#[rt::test]
async fn a_content_changed_refusal_keeps_its_evaluation() {
    struct Deaf;
    impl SecretFilesWatchHandle for Deaf {
        fn close(&self) {}
    }
    // Watchers that never fire: only the actions themselves can notice the edits.
    let h = harness_with(|options| options.watch = Some(Rc::new(|_, _, _| Ok(Rc::new(Deaf))))).await;
    let (a, b) = (h.add("a"), h.add("b"));
    let b_env = format!("{b}/.env");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    let stale = token_in(&vault(&h).await, "a", ".env").unwrap();
    h.put(&format!("{a}/.env"), "KEY=two\n");
    assert_eq!(token_in(&vault(&h).await, "a", ".env").as_ref(), Some(&stale), "the cached evaluation is stale");

    // Push: refused, and the evaluation it made is now what reads (and events) show.
    let expecting = |token: &str| push(&h, json!({ "projectPath": a, "files": [".env"], "expect": { ".env": token } }));
    refused(expecting(&stale), SecretFilesErrorCode::ContentChanged).await;
    let refetched = vault(&h).await;
    let fresh = token_in(&refetched, "a", ".env").unwrap();
    assert_ne!(fresh, stale);
    assert_state(&refetched, "a", ".env", "modified");
    assert_eq!(token_in(&last_vault(&h), "a", ".env").as_ref(), Some(&fresh), "published");
    let pushed = expecting(&fresh).await.unwrap();
    h.holds(&b_env, "KEY=two\n");

    // Reset: likewise.
    let b_stale = token_in(&pushed, "b", ".env").unwrap();
    h.put(&b_env, "KEY=b-edit\n");
    refused(reset(&h, json!({ "projectPath": b, "expect": { ".env": b_stale } })), SecretFilesErrorCode::ContentChanged).await;
    h.holds(&b_env, "KEY=b-edit\n");
    let b_fresh = token_in(&vault(&h).await, "b", ".env").unwrap();
    assert_ne!(b_fresh, b_stale);
    reset(&h, json!({ "projectPath": b, "expect": { ".env": b_fresh } })).await.unwrap();
    h.holds(&b_env, "KEY=two\n");
}

/// git failing where it never answered: a later light check asks again after a backoff (not only the full pass)
#[rt::test]
async fn a_light_check_asks_git_again_after_a_backoff() {
    let (h, clock) = harness_with_clock(None).await;
    let (a, b) = (h.add("a"), h.add("b"));
    let b_env = format!("{b}/.env");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    h.fs.git_fails.borrow_mut().insert(b.clone());
    setup_env(&h, "a", &[".env"]).await;
    assert_state(&last_vault(&h), "b", ".env", "refused:unreadable");
    h.fs.git_fails.borrow_mut().shift_remove(&b);

    // Right after the failure (inside the backoff): a check doesn't run git again.
    let calls = h.fs.git_calls.get();
    h.fs.emit(&b_env);
    drain(&h).await;
    assert_eq!(h.fs.git_calls.get(), calls);
    assert_state(&last_vault(&h), "b", ".env", "refused:unreadable");

    // Once the backoff has passed: the next check asks git, which answers, and the file is copied in.
    clock.set(clock.get() + TRACKED_RETRY_MS);
    h.fs.emit(&b_env);
    drain(&h).await;
    assert_state(&last_vault(&h), "b", ".env", "synced");
    h.holds(&b_env, "KEY=one\n");
    // Known now: checks are back to no git at all.
    let after = h.fs.git_calls.get();
    clock.set(clock.get() + TRACKED_RETRY_MS);
    h.fs.emit(&b_env);
    drain(&h).await;
    assert_eq!(h.fs.git_calls.get(), after);
}

/// twenty git runs at once on the shared abort signal emit no MaxListenersExceededWarning
///
/// `rt::abort` has no listener cap, so what is left to check here is that all twenty hang on the one signal, all end with it, and
/// no process warning comes of it.
#[rt::test]
async fn twenty_git_runs_at_once_on_the_shared_abort_signal() {
    let h = harness().await;
    let names: Vec<String> = (0..20).map(|index| format!("c{index:02}")).collect();
    let paths: Vec<String> = names.iter().map(|name| h.add(name)).collect();
    h.put(&format!("{}/.env", paths[0]), "KEY=one\n");
    setup_env(&h, &names[0], &[".env"]).await;
    let warnings = Rc::new(RefCell::new(Vec::new()));
    let seen = warnings.clone();
    let listening = rt::process::on_warning(move |warning| seen.borrow_mut().push(warning.name().to_string()));
    h.fs.git_hangs.set(true);
    h.fs.git_signals.borrow_mut().clear();
    let pass = h.service.reconcile(true);
    until_git_hangs(&h, names.len()).await;
    tick().await;
    h.service.stop();
    pass.await;
    h.service.idle().await;
    listening.off();
    assert!(h.fs.git_signals.borrow().iter().all(AbortSignal::aborted));
    assert_eq!(*warnings.borrow(), Vec::<String>::new());
}

/// The harness's store, with something that happens once as it is asked for a content.
struct RacedStore {
    inner: Rc<dyn SecretVaultStoreLike>,
    edit: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}
#[async_trait(?Send)]
impl SecretVaultStoreLike for RacedStore {
    fn writable(&self) -> bool {
        self.inner.writable()
    }
    fn list(&self) -> Vec<VaultRecord> {
        self.inner.list()
    }
    fn get(&self, workspace: &str, repo_key: &str) -> Option<VaultRecord> {
        self.inner.get(workspace, repo_key)
    }
    fn update(self: Rc<Self>, workspace: &str, repo_key: &str, mutate: VaultMutate) -> Promise<rt::Result<Option<VaultRecord>>> {
        self.inner.clone().update(workspace, repo_key, mutate)
    }
    async fn read_content(&self, sha256: &str) -> rt::Result<Vec<u8>> {
        let edit = self.edit.borrow_mut().take();
        if let Some(edit) = edit {
            edit();
        }
        self.inner.read_content(sha256).await
    }
}

/// reset re-reads each copy right before overwriting it: an edit after the evaluation is never overwritten
#[rt::test]
async fn reset_re_reads_each_copy_right_before_overwriting_it() {
    let edit = Rc::new(RefCell::new(None::<Box<dyn FnOnce()>>));
    let hook = edit.clone();
    let h = harness_with(move |options| options.store = Rc::new(RacedStore { inner: options.store.clone(), edit: hook })).await;
    let (a, b) = (h.add("a"), h.add("b"));
    let b_env = format!("{b}/.env");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    setup_env(&h, "a", &[".env"]).await;
    h.edit(&b_env, "KEY=b-edit\n");
    drain(&h).await;
    let shown = token_in(&last_vault(&h), "b", ".env").unwrap();

    // The user edits again between the reset's evaluation and its write (as it reads the vault's copy).
    let edit_with = |content: &'static str| {
        let (fs, path) = (h.fs.clone(), b_env.clone());
        *edit.borrow_mut() = Some(Box::new(move || fs.put(&path, content, FakePutOptions::default())));
    };
    edit_with("KEY=b-edit-2\n");
    refused(reset(&h, json!({ "projectPath": b, "expect": { ".env": shown } })), SecretFilesErrorCode::ContentChanged).await;
    h.holds(&b_env, "KEY=b-edit-2\n");
    let now = token_in(&last_vault(&h), "b", ".env").unwrap();
    assert_ne!(now, shown, "the copy it has now is published");
    // Without `expect` too.
    edit_with("KEY=b-edit-3\n");
    refused(reset(&h, json!({ "projectPath": b })), SecretFilesErrorCode::ContentChanged).await;
    h.holds(&b_env, "KEY=b-edit-3\n");

    // A deleted copy is restored create-only: a file made right before the write is kept.
    let no_copy = json!({ "projectPath": b, "expect": { ".env": null } });
    h.delete(&b_env);
    drain(&h).await;
    assert_state(&last_vault(&h), "b", ".env", "deleted");
    h.race(&b_env, "KEY=users-own\n");
    refused(reset(&h, no_copy.clone()), SecretFilesErrorCode::ContentChanged).await;
    h.holds(&b_env, "KEY=users-own\n");
    assert_state(&last_vault(&h), "b", ".env", "modified");
    *h.fs.on_before_write.borrow_mut() = None;
    h.delete(&b_env);
    drain(&h).await;
    reset(&h, no_copy).await.unwrap();
    h.holds(&b_env, "KEY=one\n");
    let writes = h.fs.writes.borrow();
    let last = writes.last().unwrap();
    assert_eq!((last.path.as_str(), last.options.create_only), (b_env.as_str(), true));
}

// What the TS suite does not cover

/// A field that is `null` is not one left out: TS defaults only `undefined`.
#[rt::test]
async fn a_null_field_is_refused_not_defaulted() {
    let h = harness().await;
    let a = h.add("a");
    h.put(&format!("{a}/.env"), "KEY=one\n");
    let source = || json!([from_clone(".env", &a)]);
    refused(candidates(&h, json!({ "path": null })), SecretFilesErrorCode::InvalidPath).await;
    refused(setup(&h, source(), json!(null)), SecretFilesErrorCode::InvalidRequest).await;
    setup_env(&h, "a", &[".env"]).await;
    refused(update_files(&h, json!({ "add": null, "exclude": [".env.x"] })), SecretFilesErrorCode::InvalidRequest).await;
    refused(push(&h, json!({ "projectPath": a, "files": null })), SecretFilesErrorCode::InvalidRequest).await;
    refused(push(&h, json!({ "projectPath": a, "expect": null })), SecretFilesErrorCode::InvalidRequest).await;
}

/// A reset stopped by an edit half way names what it already reset, and those keep their new baseline.
#[rt::test]
async fn a_reset_stopped_half_way_names_what_was_reset() {
    let h = harness().await;
    let (a, b) = (h.add("a"), h.add("b"));
    let paths = [".env", ".env.one", ".env.two"];
    for path in paths {
        h.put(&format!("{a}/{path}"), "KEY=vault\n");
        h.put(&format!("{b}/{path}"), "KEY=b\n");
    }
    setup_env(&h, "a", &paths).await;
    // The last file is edited as the one before it is written.
    let edit = |on: String, target: String, content: &'static str| {
        let fs = h.fs.clone();
        *h.fs.on_before_write.borrow_mut() = Some(Rc::new(move |abs| {
            if abs == on {
                fs.put(&target, content, FakePutOptions::default());
            }
        }));
    };
    edit(format!("{b}/.env.one"), format!("{b}/.env.two"), "KEY=edited\n");
    let error = refused(reset(&h, json!({ "projectPath": b })), SecretFilesErrorCode::ContentChanged).await;
    assert_eq!(error.message, ".env.two changed in b while it was being reset; it was left as it is (.env, .env.one were reset).");
    let record = h.record();
    for path in [".env", ".env.one"] {
        h.holds(&format!("{b}/{path}"), "KEY=vault\n");
        assert_eq!(baseline(&record, &b, path), Some(&file(&record, path).versions[0].id));
    }
    h.holds(&format!("{b}/.env.two"), "KEY=edited\n");
    assert_eq!(baseline(&record, &b, ".env.two"), None);
    assert_state(&last_vault(&h), "b", ".env.two", "modified");

    h.put(&format!("{b}/.env"), "KEY=b\n");
    edit(format!("{b}/.env"), format!("{b}/.env.two"), "KEY=again\n");
    let error = refused(reset(&h, json!({ "projectPath": b, "files": [".env.two", ".env"] })), SecretFilesErrorCode::ContentChanged).await;
    assert_eq!(error.message, ".env.two changed in b while it was being reset; it was left as it is (.env was reset).");
}
