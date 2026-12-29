use super::*;
use orq_config_3::config_pkg::SecretVaultCloneRecordConfig;
use rt::fs::RmOptions;
use rt::promise::Deferred;
use rt::testing::{TempDir, temp_dir};
use rt::{date, sort};
use serde_json::json;

const WS: &str = "acme";
const RK: &str = "github.com/acme/site";
const SECRET: &str = "API_KEY=sk_test_FAKE_DO_NOT_USE_123";

fn sha(text: impl AsRef<[u8]>) -> String {
    crypto::sha256_hex(text)
}
async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}
async fn text(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
fn sorted<S: AsRef<str>>(mut names: Vec<S>) -> Vec<S> {
    sort::sort(&mut names);
    names
}

#[derive(Default)]
struct Logs(RefCell<Vec<String>>);
impl Logger for Logs {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(format!("W {line}"));
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(format!("E {line}"));
    }
}

struct Harness {
    /// Removed when dropped.
    _root: TempDir,
    dir: String,
    store: Rc<SecretVaultStore>,
    logs: Rc<Logs>,
    index: String,
    blobs: String,
    clock: Rc<Cell<i64>>,
}
impl Harness {
    async fn new() -> Self {
        let root = temp_dir("orq-vault-store-");
        let dir = root.join("daemon/secret-files");
        let (logs, clock) = (Rc::new(Logs::default()), Rc::new(Cell::new(date::parse_ms("2026-10-19T10:00:00.000Z").unwrap())));
        let store = open(&dir, &logs, &clock).await;
        let (index, blobs) = (path::join(&[&dir, "vaults.json"]), path::join(&[&dir, "blobs"]));
        Self { _root: root, dir, store, logs, index, blobs, clock }
    }
    /// A fresh store on the same directory, loaded.
    async fn open(&self) -> Rc<SecretVaultStore> {
        open(&self.dir, &self.logs, &self.clock).await
    }
    async fn blob_names(&self) -> Vec<String> {
        sorted(fs::readdir(&self.blobs).await.unwrap())
    }
    async fn moved_aside(&self) -> Vec<String> {
        let names = fs::readdir(&self.dir).await.unwrap();
        names.into_iter().filter(|name| name.starts_with("vaults.json.corrupt-")).collect()
    }
}
async fn open(dir: &str, logs: &Rc<Logs>, clock: &Rc<Cell<i64>>) -> Rc<SecretVaultStore> {
    let clock = clock.clone();
    let now = move || {
        clock.set(clock.get() + 1000);
        Date::from_ms(clock.get())
    };
    let store = SecretVaultStore::new(SecretVaultStoreOptions { dir: dir.into(), now: Some(Rc::new(now)), logger: Some(logs.clone()) });
    store.load().await;
    store
}

fn empty() -> VaultRecord {
    VaultRecord { workspace: WS.into(), repo_key: RK.into(), ..Default::default() }
}
fn user() -> SecretFileUpdatedBy {
    SecretFileUpdatedBy { kind: SecretFileUpdatedByKind::User, thread_id: None, project_name: None }
}

/// `current` with `version` as `path`'s newest version.
fn with_version(current: Option<VaultRecord>, path: &str, version: VaultFileVersion) -> VaultRecord {
    let mut record = current.unwrap_or_else(empty);
    let mut versions = vec![version];
    if let Some(at) = record.files.iter().position(|file| file.path == path) {
        versions.extend(record.files.remove(at).versions);
    }
    record.files.push(VaultFileRecord { path: path.into(), versions, extra: Map::new() });
    record
}

/// An update whose `mutate` awaits nothing.
fn change(f: impl FnOnce(Option<VaultRecord>) -> Option<VaultRecord> + 'static) -> VaultMutate {
    Box::new(move |current, _| {
        let next = f(current);
        Box::pin(async move { Ok(next) })
    })
}
fn edit(f: impl FnOnce(&mut VaultRecord) + 'static) -> VaultMutate {
    change(move |current| {
        let mut record = current.unwrap();
        f(&mut record);
        Some(record)
    })
}

fn putting(path: &str, content: impl AsRef<[u8]>, by: SecretFileUpdatedBy) -> VaultMutate {
    let (path, content) = (path.to_string(), content.as_ref().to_vec());
    Box::new(move |current, tx| {
        Box::pin(async move {
            let version = tx.put_content(&content, &by).await?;
            Ok(Some(with_version(current, &path, version)))
        })
    })
}
async fn try_put(store: &Rc<SecretVaultStore>, path: &str, text: impl AsRef<[u8]>) -> rt::Result<Option<VaultRecord>> {
    store.update(WS, RK, putting(path, text, SecretFileUpdatedBy { project_name: Some("site".into()), ..user() })).await
}
async fn put(store: &Rc<SecretVaultStore>, path: &str, text: impl AsRef<[u8]>) -> VaultRecord {
    try_put(store, path, text).await.unwrap().expect("the update returned a record")
}

#[track_caller]
fn fails<T: std::fmt::Debug>(result: rt::Result<T>, code: SecretVaultStoreErrorCode) {
    let error = result.unwrap_err();
    assert_eq!(error.downcast_ref::<SecretVaultStoreError>().map(|error| error.code), Some(code), "{error:?}");
}
const FAILED: SecretVaultStoreErrorCode = SecretVaultStoreErrorCode::SecretFilesError;
const UNAVAILABLE: SecretVaultStoreErrorCode = SecretVaultStoreErrorCode::SecretFilesUnavailable;

/// create, update and delete a vault; modes are 0700 / 0600
#[rt::test]
async fn create_update_and_delete() {
    let h = Harness::new().await;
    assert!(h.store.writable());
    assert_eq!(mode(&h.dir).await, 0o700);
    assert_eq!(mode(&h.blobs).await, 0o700);
    assert_eq!(h.store.list(), []);

    let created = put(&h.store, ".env", SECRET).await;
    assert_eq!(created.files.len(), 1);
    let version = &created.files[0].versions[0];
    assert!(re!(r"^v_[A-Za-z0-9_-]{8,64}$").test(&version.id), "{}", version.id);
    assert_eq!(version.sha256, sha(SECRET));
    assert_eq!(json::to_value(&version.updated_by), json!({ "kind": "user", "projectName": "site" }));
    assert_eq!(created.created_at, created.updated_at);
    assert_eq!(mode(&h.index).await, 0o600);
    assert_eq!(mode(&path::join(&[&h.blobs, &sha(SECRET)])).await, 0o600);
    assert_eq!(h.store.get(WS, RK).as_ref(), Some(&created));

    let updated = h.store.update(WS, RK, edit(|record| record.excluded = vec![".env.test".into()])).await.unwrap().unwrap();
    assert_eq!(updated.excluded, [".env.test"]);
    assert_eq!(updated.created_at, created.created_at);
    assert!(updated.updated_at > created.updated_at, "updatedAt advanced");

    // Persisted: a fresh store reads the same record.
    let reopened = h.open().await;
    assert_eq!(reopened.list(), [updated]);
    assert_eq!(reopened.read_content(&sha(SECRET)).await.unwrap(), SECRET.as_bytes());

    assert_eq!(h.store.update(WS, RK, change(|_| None)).await.unwrap(), None);
    assert_eq!(h.store.get(WS, RK), None);
    assert!(h.blob_names().await.is_empty(), "the deleted vault's content is swept");
    assert_eq!(json::parse(&text(&h.index).await).unwrap(), json!({ "version": 1, "vaults": [] }));
    // Deleting a vault that does not exist writes nothing and answers null.
    assert_eq!(h.store.update(WS, RK, change(|_| None)).await.unwrap(), None);
}

/// mutate gets a deep copy, and callers get copies
#[rt::test]
async fn mutate_and_callers_get_copies() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    let spoil: VaultMutate = Box::new(|current, _| {
        Box::pin(async move {
            let mut record = current.unwrap();
            record.files[0].versions[0].updated_by.kind = SecretVaultUpdatedByKind::Agent;
            record.excluded.push("x".into());
            record.clones.insert("/p".into(), Default::default());
            Err(Error::new("changed my mind"))
        })
    });
    assert_eq!(h.store.update(WS, RK, spoil).await.unwrap_err().message(), "changed my mind");
    let mut stored = h.store.get(WS, RK).unwrap();
    assert_eq!(stored.files[0].versions[0].updated_by.kind, SecretVaultUpdatedByKind::User);
    assert!(stored.excluded.is_empty());
    assert!(stored.clones.is_empty());

    stored.files.clear();
    h.store.list()[0].excluded.push("y".into());
    assert_eq!(h.store.get(WS, RK).unwrap().files.len(), 1);
    assert!(h.store.get(WS, RK).unwrap().excluded.is_empty());

    // Changing what an update answered cannot reach the store either.
    let mut leaked = h.store.update(WS, RK, edit(|record| record.excluded = vec!["a".into()])).await.unwrap().unwrap();
    leaked.excluded.push("b".into());
    assert_eq!(h.store.get(WS, RK).unwrap().excluded, ["a"]);
}

/// history is trimmed to SECRET_FILE_HISTORY_MAX and the dropped content is swept
#[rt::test]
async fn history_is_trimmed() {
    let h = Harness::new().await;
    let total = SECRET_FILE_HISTORY_MAX + 2;
    for i in 0..total {
        put(&h.store, ".env", format!("{SECRET}_{i}")).await;
    }
    let versions = &h.store.get(WS, RK).unwrap().files[0].versions;
    assert_eq!(versions.len(), SECRET_FILE_HISTORY_MAX);
    assert_eq!(versions[0].sha256, sha(format!("{SECRET}_{}", total - 1)), "newest first");
    let kept = sorted((2..total).map(|i| sha(format!("{SECRET}_{i}"))).collect());
    assert_eq!(h.blob_names().await, kept);
}

/// a retired file's history keeps its content: it counts as a reference, is capped, survives a reload
#[rt::test]
async fn retired_history_keeps_its_content() {
    let h = Harness::new().await;
    let total = SECRET_FILE_HISTORY_MAX + 1;
    for i in 0..total {
        put(&h.store, ".env", format!("{SECRET}_{i}")).await;
    }
    put(&h.store, "other/.env", format!("{SECRET}_other")).await;
    // Retire .env (the service's unmanage), with one version too many: the store caps it.
    let retire: VaultMutate = Box::new(|current, tx| {
        Box::pin(async move {
            let mut record = current.unwrap();
            let older = tx.put_content(format!("{SECRET}_older").as_bytes(), &user()).await?;
            let at = record.files.iter().position(|file| file.path == ".env").unwrap();
            let mut file = record.files.remove(at);
            file.versions.push(older);
            file.extra.insert("note".into(), "kept".into());
            record.retired = Some(vec![file]);
            Ok(Some(record))
        })
    });
    let record = h.store.update(WS, RK, retire).await.unwrap().unwrap();
    let retired = &record.retired.as_ref().unwrap()[0];
    assert_eq!(retired.versions.len(), SECRET_FILE_HISTORY_MAX, "capped like a managed file");
    assert_eq!(retired.extra.get("note"), Some(&json!("kept")), "unknown fields kept");
    let kept: Vec<String> = retired.versions.iter().map(|version| version.sha256.clone()).collect();
    // A later write sweeps unreferenced blobs: the retired ones stay.
    put(&h.store, "other/.env", format!("{SECRET}_other_2")).await;
    let names = h.blob_names().await;
    assert!(kept.iter().all(|sha256| names.contains(sha256)), "a retired version's blob survives the sweep");
    assert!(!names.contains(&sha(format!("{SECRET}_older"))), "the version past the cap is swept");
    // A reload (and its sweep) keeps them too.
    let reopened = h.open().await;
    let record = reopened.get(WS, RK).unwrap();
    let reread: Vec<&String> = record.retired.as_ref().unwrap()[0].versions.iter().map(|version| &version.sha256).collect();
    assert_eq!(reread, kept.iter().collect::<Vec<_>>());
    for sha256 in &kept {
        assert!(!reopened.read_content(sha256).await.unwrap().is_empty());
    }
    // Dropping the retired history lets them go.
    h.store.update(WS, RK, edit(|record| record.retired = Some(vec![]))).await.unwrap();
    assert_eq!(h.blob_names().await, sorted(vec![sha(format!("{SECRET}_other")), sha(format!("{SECRET}_other_2"))]));
}

/// the same content is stored once; every put still mints its own version
#[rt::test]
async fn the_same_content_is_stored_once() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    let record = put(&h.store, "apps/web/.env", SECRET).await;
    let newest = |path: &str| record.files.iter().find(|file| file.path == path).unwrap().versions[0].clone();
    let (a, b) = (newest(".env"), newest("apps/web/.env"));
    assert_eq!(a.sha256, b.sha256);
    assert_ne!(a.id, b.id);
    assert_eq!(h.blob_names().await, [sha(SECRET)]);
}

/// content is durable before the index names it; a failed index write leaves the old record
#[rt::test]
async fn content_is_durable_before_the_index() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    let next = format!("{SECRET}_next");

    let (blobs, index, content) = (h.blobs.clone(), h.index.clone(), next.clone());
    let checking: VaultMutate = Box::new(move |current, tx| {
        Box::pin(async move {
            let by = SecretFileUpdatedBy { kind: SecretFileUpdatedByKind::Agent, thread_id: Some("t-1".into()), project_name: None };
            let version = tx.put_content(content.as_bytes(), &by).await?;
            // The blob is on disk; the index on disk does not point at it yet.
            assert_eq!(text(&path::join(&[&blobs, &version.sha256])).await, content);
            assert!(!text(&index).await.contains(&version.id));
            Ok(Some(with_version(current, ".env", version)))
        })
    });
    h.store.update(WS, RK, checking).await.unwrap();
    assert_eq!(h.store.get(WS, RK).unwrap().files[0].versions.len(), 2);

    // Make the index unwritable: a directory where the file goes (rename onto it fails).
    let saved = format!("{}.saved", h.index);
    let before = h.store.get(WS, RK);
    fs::rename(&h.index, &saved).await.unwrap();
    fs::mkdir(&h.index, MkdirOptions::new()).await.unwrap();
    fails(try_put(&h.store, ".env", format!("{SECRET}_lost")).await, FAILED);
    assert_eq!(h.store.get(WS, RK), before, "memory keeps the old record");
    assert!(h.store.writable());

    fs::rmdir(&h.index).await.unwrap();
    fs::rename(&saved, &h.index).await.unwrap();
    let reopened = h.open().await;
    assert_eq!(reopened.get(WS, RK), before, "the file keeps the old record");
    assert_eq!(h.blob_names().await, sorted(vec![sha(SECRET), sha(next)]), "the orphaned content is swept at the next load");
}

/// a version must point at stored content
#[rt::test]
async fn a_version_must_point_at_stored_content() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    let forged = VaultFileVersion {
        id: "v_forged0000".into(),
        sha256: sha("never stored"),
        updated_at: "2026-10-19T10:00:00.000Z".into(),
        updated_by: copy_updated_by(&user()),
        extra: Map::new(),
    };
    fails(h.store.update(WS, RK, change(move |current| Some(with_version(current, ".env", forged)))).await, FAILED);
    assert_eq!(h.store.get(WS, RK).unwrap().files[0].versions.len(), 1);
}

/// updates are serialized across the whole store
#[rt::test]
async fn updates_are_serialized() {
    let h = Harness::new().await;
    let gate = Deferred::<()>::new();
    let order: Rc<RefCell<Vec<String>>> = Rc::default();

    let (released, log) = (gate.promise(), order.clone());
    let first = h.store.update(
        WS,
        RK,
        Box::new(move |current, tx| {
            Box::pin(async move {
                log.borrow_mut().push("first:start".into());
                released.await;
                let version = tx.put_content(SECRET.as_bytes(), &user()).await?;
                log.borrow_mut().push("first:end".into());
                Ok(Some(with_version(current, ".env", version)))
            })
        }),
    );
    assert!(order.borrow().is_empty(), "never on the caller's stack");
    let log = order.clone();
    let second = h.store.update(
        WS,
        RK,
        Box::new(move |current, tx| {
            Box::pin(async move {
                let paths = |record: &VaultRecord| record.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>().join(",");
                log.borrow_mut().push(format!("second:start:{}", current.as_ref().map_or("none".into(), paths)));
                let version = tx.put_content(format!("{SECRET}_2").as_bytes(), &user()).await?;
                Ok(Some(with_version(current, ".env.local", version)))
            })
        }),
    );
    let log = order.clone();
    let other = h.store.update(
        "other",
        RK,
        change(move |current| {
            log.borrow_mut().push("other".into());
            Some(current.unwrap_or_else(|| VaultRecord { workspace: "other".into(), ..empty() }))
        }),
    );
    gate.resolve(());
    promise::all([first, second, other]).await.unwrap();
    assert_eq!(*order.borrow(), ["first:start", "first:end", "second:start:.env", "other"]);
    let paths: Vec<String> = h.store.get(WS, RK).unwrap().files.into_iter().map(|file| file.path).collect();
    assert_eq!(paths, [".env", ".env.local"]);
    assert_eq!(h.store.list().len(), 2);
}

/// a no-op result writes nothing
#[rt::test]
async fn a_no_op_writes_nothing() {
    let h = Harness::new().await;
    // Two unknown keys, whose order the no-op changes (a struct's own keys have a fixed one).
    put(&h.store, ".env", SECRET).await;
    let unknown = |keys: [&'static str; 2]| edit(move |record| record.extra = keys.map(|key| (key.to_string(), json!(1))).into_iter().collect());
    let record = h.store.update(WS, RK, unknown(["a", "b"])).await.unwrap();
    let before = text(&h.index).await;
    assert_eq!(h.store.update(WS, RK, unknown(["b", "a"])).await.unwrap(), record);
    assert_eq!(text(&h.index).await, before);
}

/// invalid results are refused and nothing is written
#[rt::test]
async fn invalid_results_are_refused() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    let before = text(&h.index).await;
    let attempts: Vec<fn(&mut VaultRecord)> = vec![
        |record| record.workspace = "elsewhere".into(),
        |record| record.repo_key = "github.com/acme/other".into(),
        |record| record.files[0].path = "../.env".into(),
        |record| record.excluded = vec!["/etc/passwd".into()],
        |record| {
            let baselines = IndexMap::from([(".env".to_string(), "not-a-version".to_string())]);
            record.clones = IndexMap::from([("/p".to_string(), SecretVaultCloneRecordConfig { baselines, ..Default::default() })]);
        },
        |record| record.files.extend(record.files.clone()),
    ];
    for attempt in attempts {
        fails(h.store.update(WS, RK, edit(attempt)).await, FAILED);
    }
    fails(h.store.update(".hidden", RK, change(|_| None)).await, FAILED);
    fails(h.store.update(WS, "/srv/acme/site", change(|_| None)).await, FAILED);
    fails(h.store.update(WS, RK, putting(".env", vec![0; SECRET_FILE_MAX_BYTES + 1], user())).await, FAILED);
    assert_eq!(text(&h.index).await, before);
}

/// a corrupt index is moved aside; no content is swept while it exists
#[rt::test]
async fn a_corrupt_index_is_moved_aside() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    fs::write_file(&h.index, "{ not json").await.unwrap();
    let corrupt = h.open().await;
    assert!(corrupt.writable());
    assert_eq!(corrupt.list(), []);
    let aside = h.moved_aside().await;
    assert_eq!(aside.len(), 1);
    assert_eq!(text(&path::join(&[&h.dir, &aside[0]])).await, "{ not json");
    assert_eq!(h.blob_names().await, [sha(SECRET)], "kept at load");

    // New writes still never sweep while the moved-aside index exists.
    put(&corrupt, ".env", format!("{SECRET}_new")).await;
    corrupt.update(WS, RK, change(|_| None)).await.unwrap();
    assert_eq!(h.blob_names().await, sorted(vec![sha(SECRET), sha(format!("{SECRET}_new"))]));

    // A wrong outer shape is moved aside too (a second one beside the first).
    fs::write_file(&h.index, r#"{"version":2,"vaults":[]}"#).await.unwrap();
    h.open().await;
    assert_eq!(h.moved_aside().await.len(), 2);

    // Once the moved-aside files are gone, the next write cleans up.
    for name in h.moved_aside().await {
        fs::rm(&path::join(&[&h.dir, &name]), RmOptions::new()).await.unwrap();
    }
    let fresh = h.open().await;
    assert!(h.blob_names().await.is_empty());
    put(&fresh, ".env", SECRET).await;
    assert_eq!(h.blob_names().await, [sha(SECRET)]);
    assert!(h.logs.0.borrow().iter().any(|line| line.contains("moved it to")), "the move-aside is logged");
}

/// an unreadable index makes the store read-only and leaves it alone
#[rt::test]
async fn an_unreadable_index_makes_it_read_only() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    fs::rename(&h.index, &format!("{}.saved", h.index)).await.unwrap();
    fs::mkdir(&h.index, MkdirOptions::new()).await.unwrap(); // reading it: EISDIR
    let blocked = h.open().await;
    assert!(!blocked.writable());
    assert_eq!(blocked.list(), []);
    fails(try_put(&blocked, ".env", SECRET).await, UNAVAILABLE);
    fails(blocked.update(WS, RK, change(|_| None)).await, UNAVAILABLE);
    assert!(fs::stat(&h.index).await.unwrap().is_directory());
    assert_eq!(h.blob_names().await, [sha(SECRET)], "nothing swept");
    assert!(h.moved_aside().await.is_empty());
}

/// updating before load is refused
#[rt::test]
async fn updating_before_load_is_refused() {
    let h = Harness::new().await;
    let unloaded = SecretVaultStore::new(SecretVaultStoreOptions { dir: h.dir.clone(), ..Default::default() });
    assert!(!unloaded.writable());
    fails(try_put(&unloaded, ".env", SECRET).await, UNAVAILABLE);
}

/// unknown fields and records this build cannot read survive a rewrite, and so does their content
#[rt::test]
async fn unknown_fields_and_records_survive() {
    let h = Harness::new().await;
    let kept = format!("{SECRET}_newer_build");
    put(&h.store, ".env", &kept).await; // puts the blob on disk
    let blob = sha(&kept);
    let good = json!({
        "workspace": WS,
        "repoKey": RK,
        "color": "teal",
        "files": [{
            "path": ".env",
            "pinned": true,
            "versions": [{
                "id": "v_known00000",
                "sha256": blob,
                "updatedAt": "2026-10-19T09:00:00.000Z",
                "updatedBy": { "kind": "user", "device": "x" },
                "note": 1,
            }],
        }],
        "excluded": [],
        "clones": { "/srv/ws/acme/site": { "baselines": { ".env": "v_known00000" }, "seenAt": "x" } },
        "createdAt": "2026-10-19T09:00:00.000Z",
        "updatedAt": "2026-10-19T09:00:00.000Z",
    });
    let rejected = json!({
        "workspace": WS,
        "repoKey": "github.com/acme/api",
        "files": [{ "path": ".env", "versions": [{ "id": "v_newer00000", "sha256": blob, "updatedAt": "x", "updatedBy": { "kind": "workflow" } }] }],
    });
    let index = json!({ "version": 1, "vaults": [good, rejected], "later": { "a": 1 } });
    fs::write_file(&h.index, json::stringify(&index)).await.unwrap();
    let store = h.open().await;
    assert_eq!(store.list().len(), 1);

    // The good record no longer references the blob; the rejected one still does.
    let replace: VaultMutate = Box::new(|current, tx| {
        Box::pin(async move {
            let mut record = current.unwrap();
            record.files[0].versions = vec![tx.put_content(SECRET.as_bytes(), &user()).await?];
            Ok(Some(record))
        })
    });
    let result = store.update(WS, RK, replace).await.unwrap().unwrap();
    let file = json::parse(&text(&h.index).await).unwrap();
    assert_eq!(file["later"], json!({ "a": 1 }));
    assert_eq!(file["vaults"][1], rejected);
    let written = &file["vaults"][0];
    assert_eq!(written["color"], "teal");
    assert_eq!(written["files"][0]["pinned"], true);
    assert_eq!(written["clones"]["/srv/ws/acme/site"]["seenAt"], "x");
    assert_eq!(written["createdAt"], good["createdAt"]);
    assert_ne!(good["updatedAt"], result.updated_at);
    assert_eq!(h.blob_names().await, sorted(vec![blob, sha(SECRET)]), "a rejected record's content is not swept");
}

/// readContent validates the id and verifies the content
#[rt::test]
async fn read_content_validates_and_verifies() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    let id = sha(SECRET);
    assert_eq!(h.store.read_content(&id).await.unwrap(), SECRET.as_bytes());
    for bad in ["../vaults.json", "", &id.to_uppercase(), &format!("{id}/x"), &format!("../{}", &id[3..])] {
        fails(h.store.read_content(bad).await, FAILED);
    }
    fails(h.store.read_content(&sha("never stored")).await, FAILED);

    let blob = path::join(&[&h.blobs, &id]);
    fs::write_file(&blob, "tampered").await.unwrap();
    fails(h.store.read_content(&id).await, FAILED);
    // Storing the same content again repairs the damaged blob.
    put(&h.store, ".env.local", SECRET).await;
    assert_eq!(h.store.read_content(&id).await.unwrap(), SECRET.as_bytes());
    assert_eq!(mode(&blob).await, 0o600);
}

/// existing directories are tightened to 0700, crash leftovers cleared, and nothing logs content
#[rt::test]
async fn load_tightens_modes_and_clears_leftovers() {
    let h = Harness::new().await;
    put(&h.store, ".env", SECRET).await;
    fs::chmod(&h.dir, 0o755).await.unwrap();
    fs::chmod(&h.blobs, 0o755).await.unwrap();
    let leftover = format!(".{}.00000000-0000-4000-8000-000000000000.tmp", sha("x"));
    fs::write_file(&path::join(&[&h.blobs, &leftover]), "partial").await.unwrap();
    fs::write_file(&path::join(&[&h.blobs, "README"]), "not ours").await.unwrap();
    h.open().await;
    assert_eq!(mode(&h.dir).await, 0o700);
    assert_eq!(mode(&h.blobs).await, 0o700);
    assert_eq!(h.blob_names().await, sorted(vec!["README".to_string(), sha(SECRET)]), "only our own temp file is removed");
    assert!(!h.logs.0.borrow().iter().any(|line| line.contains(SECRET) || line.contains(&sha(SECRET))));
}

/// Not in the TS suite: every text a user or the log gets, as TS words it.
#[rt::test]
async fn messages_and_log_lines() {
    let h = Harness::new().await;
    let logged = |h: &Harness| h.logs.0.take().into_iter().map(|line| line.replace(&h.dir, "DIR")).collect::<Vec<_>>();
    // Content nothing points at, so that a load after a move-aside has something not to sweep.
    fs::write_file(&path::join(&[&h.blobs, &sha("x")]), "x").await.unwrap();
    let clock = h.clock.get();
    let mut asides = vec![];
    for (index, why) in [
        ("{ nope", "not valid JSON"),
        ("\u{FEFF}{}", "not valid JSON"),
        ("[]", "Not a version-1 secret vaults file (the file: Expected object, received array)"),
        ("null", "Not a version-1 secret vaults file (the file: Expected object, received null)"),
        (r#"{"version":2}"#, "Not a version-1 secret vaults file (version: Invalid literal value, expected 1)"),
        (r#"{"vaults":3}"#, "Not a version-1 secret vaults file (vaults: Expected array, received number)"),
    ] {
        fs::write_file(&h.index, index).await.unwrap();
        // The same moment for every one of them: from the second on, the name is taken.
        h.clock.set(clock);
        h.open().await;
        let known = std::mem::replace(&mut asides, h.moved_aside().await);
        let aside = asides.iter().find(|name| !known.contains(name)).unwrap();
        let rest = aside.strip_prefix("vaults.json.corrupt-2026-10-19T10-00-01-000Z").unwrap_or_else(|| panic!("{aside}"));
        assert!(if known.is_empty() { rest.is_empty() } else { re!("^-[0-9a-f]{8}$").test(rest) }, "{aside}");
        assert_eq!(logged(&h), [format!("W vaults.json is corrupt ({why}); moved it to DIR/{aside} and started with no vaults.")]);
    }
    // An index beside a moved-aside one: the unused content stays, and the log says so.
    fs::write_file(&h.index, r#"{"vaults":[{"workspace":"x"},5],"z":1,"7":2}"#).await.unwrap();
    let store = h.open().await;
    assert_eq!(
        logged(&h),
        [
            "W vaults.json: 2 vault(s) this build cannot read (malformed, a newer shape, or a repeated workspace and repo) are not \
             listed; they stay in the file untouched, and so does their content.",
            "W Not deleting unused secret file content while a moved-aside vaults.json exists in DIR; restore or delete it to let the \
             vault clean up.",
        ]
    );

    let refused = |mutate: VaultMutate| {
        let store = store.clone();
        async move { store.update(WS, RK, mutate).await.unwrap_err().message().to_string() }
    };
    let file = |versions| VaultFileRecord { path: "a".into(), versions, extra: Map::new() };
    let clone = |project: &str, baselines| {
        IndexMap::from([(project.to_string(), SecretVaultCloneRecordConfig { baselines, ..Default::default() })])
    };
    let forged = VaultFileVersion {
        id: "v_12345678".into(),
        sha256: sha("never stored"),
        updated_at: "2026-01-01T00:00:00Z".into(),
        updated_by: copy_updated_by(&user()),
        extra: Map::new(),
    };
    for (next, message) in [
        (VaultRecord { workspace: "q".into(), ..empty() }, "A vault update may not change the vault's workspace or repo."),
        (
            VaultRecord { excluded: vec!["/x".into()], ..empty() },
            "The vault record is invalid (excluded.0: The path must be relative to the project folder.).",
        ),
        (VaultRecord { clones: clone("", IndexMap::new()), ..empty() }, "The vault record is invalid (clones.: not a project path)."),
        (
            VaultRecord { clones: clone("/p", IndexMap::from([("a".into(), "z".into())])), ..empty() },
            "The vault record is invalid (clones./p: not a vault version id).",
        ),
        (
            VaultRecord { files: vec![file(vec![])], ..empty() },
            "The vault record is invalid (files.0.versions: Array must contain at least 1 element(s)).",
        ),
        (VaultRecord { files: vec![file(vec![forged])], ..empty() }, "A version points at content the vault does not have."),
    ] {
        assert_eq!(refused(change(move |_| Some(next))).await, message);
    }
    let elsewhere = store.update("a/b", RK, change(|_| None)).await.unwrap_err();
    assert_eq!(elsewhere.message(), "Not a vault's workspace and repo.");
    assert_eq!(elsewhere.code(), Some("SECRET_FILES_ERROR"));
    assert_eq!(elsewhere.name(), "SecretVaultStoreError");

    // The transaction outlives its update, but stores nothing any more.
    let kept: Rc<RefCell<Option<Rc<dyn VaultTransaction>>>> = Rc::default();
    let keep = kept.clone();
    let record = store.update(
        WS,
        RK,
        Box::new(move |_, tx| {
            *keep.borrow_mut() = Some(tx);
            Box::pin(async { Ok(Some(empty())) })
        }),
    );
    record.await.unwrap();
    let late = kept.take().unwrap().put_content(b"late", &user()).await.unwrap_err();
    assert_eq!(late.message(), "The vault update is already over.");
    assert_eq!(store.read_content(&sha("late")).await.unwrap_err().message(), "The stored content could not be read (ENOENT).");
    assert_eq!(store.read_content("x").await.unwrap_err().message(), "Not a stored content id.");
    // What was there and not understood is still there, in JS's key order.
    let index = json::parse(&text(&h.index).await).unwrap();
    assert_eq!(index.as_object().unwrap().keys().collect::<Vec<_>>(), ["7", "version", "vaults", "z"]);
    assert_eq!(index["vaults"].as_array().unwrap()[1..], [json!({ "workspace": "x" }), json!(5)]);
    assert!(logged(&h).is_empty());

    // An index that cannot be read.
    fs::unlink(&h.index).await.unwrap();
    fs::mkdir(&h.index, MkdirOptions::new()).await.unwrap();
    let blocked = h.open().await;
    assert_eq!(logged(&h), ["E vaults.json could not be read (EISDIR). Secret files are read-only until it is fixed and the daemon restarts."]);
    let error = blocked.update(WS, RK, change(|_| None)).await.unwrap_err();
    assert_eq!(
        error.message(),
        "Secret files are read-only: vaults.json could not be read (EISDIR). Nothing is saved until it is fixed and the daemon restarts."
    );
    assert_eq!(error.code(), Some("SECRET_FILES_UNAVAILABLE"));
}
