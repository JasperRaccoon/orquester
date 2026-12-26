//! Port of apps/daemon/src/secret-files/service.integration.test.ts
//!
//! End to end over the REAL vault store, on-disk helpers and git, in temp dirs: clones of one repo get the vault's files, a push
//! from one updates the others, a clone with its own copy stays flagged. Watchers are a no-op and timers never fire: every pass
//! here is driven explicitly.
use super::*;
use orq_api_5::api_pkg::SecretFileCompare;
use orq_secret_files_1::secret_files::vault_store::SecretVaultStoreOptions;
use rt::console::silent;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

const WS: &str = "acme";
const REPO: &str = "github.com/acme/engine";

async fn git(cwd: &str, args: &[&str]) {
    exec_file("git", args, ExecFileOptions { cwd: Some(cwd.into()), ..Default::default() }).await.unwrap();
}

async fn git_clone(path: &str) {
    fs::mkdir(path, fs::MkdirOptions { recursive: true, ..Default::default() }).await.unwrap();
    git(path, &["-c", "init.defaultBranch=main", "init", "-q"]).await;
    write(&format!("{path}/.gitignore"), ".env\n.env.*\n").await;
}

async fn write(path: &str, content: &str) {
    fs::write_file(path, content).await.unwrap();
}
async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

fn state_of(detail: &SecretVaultDetail, name: &str) -> SecretFileState {
    let clone = detail.clones.iter().find(|clone| clone.project_name == name).unwrap();
    clone.files.iter().find(|file| file.path == ".env").unwrap().state
}

struct NoWatch;
impl SecretFilesWatchHandle for NoWatch {
    fn close(&self) {}
}
struct NoTimers;
impl SecretFilesTimers for NoTimers {
    fn set_timeout(&self, _f: Rc<dyn Fn()>, _ms: i64) -> SecretFilesTimerHandle {
        Rc::new(())
    }
    fn clear_timeout(&self, _handle: &SecretFilesTimerHandle) {}
    fn set_interval(&self, _f: Rc<dyn Fn()>, _ms: i64) -> SecretFilesTimerHandle {
        Rc::new(())
    }
    fn clear_interval(&self, _handle: &SecretFilesTimerHandle) {}
}

struct Host {
    dir: TempDir,
    projects: Rc<RefCell<Vec<SecretFilesProject>>>,
}
impl Host {
    fn new() -> Self {
        Self { dir: temp_dir("orquester-secret-files-e2e-"), projects: Rc::default() }
    }
    fn list(&self, name: &str) -> String {
        let path = self.dir.join(&format!("workspaces/{WS}/{name}"));
        let repo_key = Some(REPO.to_string());
        self.projects.borrow_mut().push(SecretFilesProject { workspace: WS.into(), name: name.into(), path: path.clone(), repo_key, is_archived: None });
        path
    }
    async fn clone(&self, name: &str) -> String {
        let path = self.list(name);
        git_clone(&path).await;
        path
    }
    fn store_dir(&self) -> String {
        self.dir.join("appdir/daemon/secret-files")
    }
    async fn store(&self) -> Rc<SecretVaultStore> {
        let store = SecretVaultStore::new(SecretVaultStoreOptions { dir: self.store_dir(), logger: Some(silent()), ..Default::default() });
        store.load().await;
        store
    }
    /// Started, idle; without watches or timers.
    async fn service(&self, store: Rc<SecretVaultStore>) -> (Rc<SecretFilesService>, Rc<RefCell<Vec<SecretFilesChangedPayload>>>) {
        let quiet = |options: &mut SecretFilesServiceOptions| {
            options.watch = Some(Rc::new(|_, _, _| Ok(Rc::new(NoWatch))));
            options.timers = Some(Rc::new(NoTimers));
        };
        self.service_with(store, quiet).await
    }
    async fn service_with(
        &self,
        store: Rc<SecretVaultStore>,
        set: impl FnOnce(&mut SecretFilesServiceOptions),
    ) -> (Rc<SecretFilesService>, Rc<RefCell<Vec<SecretFilesChangedPayload>>>) {
        let events = Rc::new(RefCell::new(Vec::new()));
        let (projects, published, root) = (self.projects.clone(), events.clone(), self.dir.join("workspaces"));
        let list_projects = move || -> LocalBoxFuture<'static, rt::Result<Vec<SecretFilesProject>>> {
            let projects = projects.borrow().clone();
            Box::pin(async move { Ok(projects) })
        };
        let publish = move |payload| {
            published.borrow_mut().push(payload);
            Ok(())
        };
        let enabled = Rc::new(|| -> LocalBoxFuture<'static, rt::Result<bool>> { Box::pin(async { Ok(true) }) });
        let mut options =
            SecretFilesServiceOptions::new(store, Rc::new(list_projects), enabled, Rc::new(|_| Subscription::new(|| {})), Rc::new(publish));
        set(&mut options);
        options.workspaces_root = Some(Rc::new(move || root.clone()));
        options.logger = Some(silent());
        let service = SecretFilesService::new(options);
        service.start().await;
        service.idle().await;
        (service, events)
    }
}

fn of_vault(fields: Value) -> Value {
    let mut request = json!({ "workspace": WS, "repoKey": REPO });
    json::spread(request.as_object_mut().unwrap(), &fields);
    request
}

/// two clones stay in sync through setup and push; a modified third stays flagged; git-tracked copies are refused
#[rt::test]
async fn clones_stay_in_sync_through_setup_and_push() {
    use SecretFileState::{Modified, Refused, Synced};
    let user = SecretFilesActor::User;
    let host = Host::new();
    let (a, b, c, d) = (host.clone("a").await, host.clone("b").await, host.clone("c").await, host.clone("d").await);
    let outside = host.dir.join("outside");
    git_clone(&outside).await;
    let escaped = host.list("escaped");
    fs::symlink(&outside, &escaped).await.unwrap();
    let env = |clone: &str| format!("{clone}/.env");
    write(&env(&a), "API_KEY=fake-one\nDB=fake-db\n").await;
    fs::chmod(&env(&a), 0o640).await.unwrap();
    write(&env(&c), "API_KEY=fake-c-own\n").await;
    write(&env(&d), "API_KEY=fake-tracked\n").await;
    git(&d, &["add", "-f", ".env"]).await;

    let (service, events) = host.service(host.store().await).await;

    let scan = service.candidates(&of_vault(json!({}))).await.unwrap();
    let candidate = scan.candidates.iter().find(|candidate| candidate.path == ".env").expect("the gitignored .env is a candidate");
    assert_eq!(candidate.refused, [SecretFileCandidateRefusal { project_path: d, refusal: SecretFileRefusal::Tracked }]);
    assert_eq!(candidate.variants.len(), 2);

    let request = of_vault(json!({ "files": [{ "path": ".env", "source": { "projectPath": a } }], "excluded": [] }));
    let setup = service.setup(&request, user.clone()).await.unwrap();
    assert_eq!(["a", "b", "c", "d"].map(|name| state_of(&setup, name)), [Synced, Synced, Modified, Refused]);
    let escape = fs::read_file(&env(&outside)).await.unwrap_err();
    assert_eq!(escape.code(), Some("ENOENT"), "automatic sync never writes outside the workspaces root");
    assert_eq!(read(&env(&b)).await, "API_KEY=fake-one\nDB=fake-db\n");
    assert_eq!(mode(&env(&b)).await, 0o600);

    // Edit one clone, push it: the other synced clone updates (keeping its mode), c stays flagged.
    let two = "API_KEY=fake-two\nDB=fake-db\nNEW=fake-new\n";
    write(&env(&a), two).await;
    service.reconcile(true).await;
    assert_eq!(state_of(&service.get_vault(WS, REPO).await.unwrap(), "a"), Modified);
    let pushed = service.push(&of_vault(json!({ "projectPath": a })), user.clone()).await.unwrap();
    assert_eq!(["a", "b", "c"].map(|name| state_of(&pushed, name)), [Synced, Synced, Modified]);
    assert_eq!(read(&env(&b)).await, two);
    assert_eq!(mode(&env(&b)).await, 0o600);
    assert_eq!(read(&env(&c)).await, "API_KEY=fake-c-own\n");
    write(&env(&outside), "USER=outside\n").await;
    let refused = service.reset(&of_vault(json!({ "projectPath": escaped })), user).await.unwrap_err();
    assert_eq!(refused.downcast_ref::<SecretFilesError>().map(|error| error.code), Some(SecretFilesErrorCode::SecretFilesError));
    assert_eq!(read(&env(&outside)).await, "USER=outside\n", "reset never overwrites an outside clone");

    let compare = service.compare(&of_vault(json!({ "projectPath": c, "path": ".env" }))).await.unwrap();
    assert!(matches!(compare.compare, SecretFileCompare::Env { .. }));

    // A new clone gets the files when it is created.
    let e = host.clone("e").await;
    service.notify_project_created(&e).await;
    assert_eq!(read(&env(&e)).await, two);

    // The store persisted it: a fresh store reads the same vault back.
    let reread = host.store().await;
    assert_eq!(reread.get(WS, REPO).unwrap().files[0].versions.len(), 2);
    assert!(!json::stringify(&*events.borrow()).contains("fake-"));
    service.stop();
}

/// over the real store: an unmanaged file keeps its history and its content on disk; expect pins the pushed bytes
#[rt::test]
async fn an_unmanaged_file_keeps_its_history_on_disk_and_expect_pins_the_bytes() {
    let user = SecretFilesActor::User;
    let host = Host::new();
    let (a, b) = (host.clone("a").await, host.clone("b").await);
    write(&format!("{a}/.env"), "API_KEY=fake-one\n").await;
    write(&format!("{a}/.env.local"), "LOCAL=fake-local\n").await;
    let store = host.store().await;
    let (service, _events) = host.service(store.clone()).await;
    let from_a = |path: &str| json!({ "path": path, "source": { "projectPath": a } });
    let request = of_vault(json!({ "files": [from_a(".env"), from_a(".env.local")], "excluded": [] }));
    service.setup(&request, user.clone()).await.unwrap();
    write(&format!("{a}/.env"), "API_KEY=fake-two\n").await;
    service.reconcile(true).await;
    service.push(&of_vault(json!({ "projectPath": a })), user.clone()).await.unwrap();
    let env_of = |files: Vec<VaultFileRecord>| files.into_iter().find(|file| file.path == ".env").map(|file| file.versions);
    let history = env_of(store.get(WS, REPO).unwrap().files).unwrap();
    assert_eq!(history.len(), 2);

    // Unmanage: the history is retired, and every version's blob survives this write's sweep and the next.
    service.update_files(&of_vault(json!({ "unmanage": [".env"] })), user.clone()).await.unwrap();
    write(&format!("{a}/.env.local"), "LOCAL=fake-local-2\n").await;
    service.reconcile(true).await;
    service.push(&of_vault(json!({ "projectPath": a })), user.clone()).await.unwrap();
    let reread = host.store().await;
    let retired = env_of(reread.get(WS, REPO).unwrap().retired.unwrap()).unwrap();
    let ids = |versions: &[orq_secret_files_1::secret_files::vault_store::VaultFileVersion]| -> Vec<String> {
        versions.iter().map(|version| version.id.clone()).collect()
    };
    assert_eq!(ids(&retired), ids(&history));
    for version in &history {
        let blob = fs::stat(&format!("{}/blobs/{}", host.store_dir(), version.sha256)).await.unwrap();
        assert!(blob.is_file(), "a retired version's content is kept");
        assert!(!reread.read_content(&version.sha256).await.unwrap().is_empty());
    }
    assert_eq!(read(&format!("{b}/.env")).await, "API_KEY=fake-two\n", "clones keep the file");

    // expect: the token of the copy the user saw; an edit after it refuses the push, nothing moves.
    write(&format!("{b}/.env.local"), "LOCAL=fake-b\n").await;
    service.reconcile(true).await;
    let seen = service.compare(&of_vault(json!({ "projectPath": b, "path": ".env.local" }))).await.unwrap().content_token;
    assert!(seen.is_some());
    write(&format!("{b}/.env.local"), "LOCAL=fake-b-later\n").await;
    let refused = service.push(&of_vault(json!({ "projectPath": b, "expect": { ".env.local": seen } })), user).await.unwrap_err();
    assert_eq!(refused.code(), Some("CONTENT_CHANGED"));
    assert_eq!(read(&format!("{a}/.env.local")).await, "LOCAL=fake-local-2\n");
    service.stop();
}

/// Not in the TS suite: the defaults (`fs.watch`, `stat`, the clock's timers) notice an edit, a directory that goes and the one that
/// takes its place.
#[rt::test]
async fn the_hosts_own_watches_and_timers_drive_the_checks() {
    let host = Host::new();
    let a = host.clone("a").await;
    let api = format!("{a}/api");
    let conf = format!("{api}/.env");
    fs::mkdir(&api, fs::MkdirOptions::default()).await.unwrap();
    write(&conf, "API=one\n").await;
    let published: Rc<RefCell<Deferred<()>>> = Rc::new(RefCell::new(Deferred::new()));
    let next = published.clone();
    let set = move |options: &mut SecretFilesServiceOptions| {
        options.debounce_ms = Some(5);
        let publish = options.publish.clone();
        options.publish = Rc::new(move |payload| {
            publish(payload)?;
            next.replace(Deferred::new()).resolve(());
            Ok(())
        });
    };
    let (service, events) = host.service_with(host.store().await, set).await;
    let request = of_vault(json!({ "files": [{ "path": "api/.env", "source": { "projectPath": a } }], "excluded": [] }));
    service.setup(&request, SecretFilesActor::User).await.unwrap();
    let state = || match events.borrow().last() {
        Some(SecretFilesChangedPayload::Changed { vault }) => vault.clones[0].files.first().map(|file| file.state),
        _ => None,
    };
    let until = async |wanted: SecretFileState| {
        while state() != Some(wanted) {
            let next = published.borrow().promise();
            next.await;
        }
        // The watches are armed after the change is published.
        service.idle().await;
    };
    write(&conf, "API=two\n").await;
    until(SecretFileState::Modified).await;
    fs::rm(&api, fs::RmOptions { recursive: true, ..Default::default() }).await.unwrap();
    until(SecretFileState::MissingDir).await;
    fs::mkdir(&api, fs::MkdirOptions::default()).await.unwrap();
    until(SecretFileState::Deleted).await;
    write(&conf, "API=one\n").await;
    until(SecretFileState::Synced).await;
    service.stop();
}
