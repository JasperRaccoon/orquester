//! Port of apps/daemon/src/auth/sessions.test.ts: minting, constant-time verify, sliding expiry, throttled `lastUsedAt` writes, revocation, the
//! password binding and the tolerant file.
use super::*;
use rt::console::silent;
use serde_json::{Value, json};
use rt::testing::{TempDir, temp_dir};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn temp_file() -> (TempDir, String) {
    let dir = temp_dir("orquester-auth-sessions-");
    let file = dir.join("auth-sessions.json");
    (dir, file)
}

/// A clock a test moves.
#[derive(Clone)]
struct Clock(Rc<Cell<i64>>);
impl Clock {
    fn new() -> Self {
        Self(Rc::new(Cell::new(date::parse_ms("2026-10-22T10:00:00.000Z").unwrap())))
    }
    fn advance(&self, ms: i64) {
        self.0.set(self.0.get() + ms);
    }
    fn now(&self) -> Option<Rc<dyn Fn() -> i64>> {
        let time = self.0.clone();
        Some(Rc::new(move || time.get()))
    }
}

fn in_memory(clock: Option<&Clock>) -> Rc<AuthSessionStore> {
    AuthSessionStore::new(AuthSessionStoreOptions { now: clock.and_then(Clock::now), ..Default::default() })
}

async fn on_disk(file: &str) -> Rc<AuthSessionStore> {
    on_disk_at(file, None).await
}

async fn on_disk_at(file: &str, clock: Option<&Clock>) -> Rc<AuthSessionStore> {
    let store = AuthSessionStore::new(AuthSessionStoreOptions { file: Some(file.into()), now: clock.and_then(Clock::now), logger: Some(silent()) });
    store.load().await;
    store
}

async fn device(store: &Rc<AuthSessionStore>, label: &str) -> AuthIssuedTokenResponse {
    store.create(AuthSessionKind::Device, label, None).await.unwrap()
}

async fn api(store: &Rc<AuthSessionStore>, label: &str) -> AuthIssuedTokenResponse {
    store.create(AuthSessionKind::Api, label, None).await.unwrap()
}

async fn read_json(file: &str) -> Value {
    json::parse(&fs::read_file_to_string(file).await.unwrap()).unwrap()
}

/// a minted token verifies; the file holds only its digest, at 0600
#[rt::test]
async fn a_minted_token_verifies() {
    let (_dir, file) = temp_file();
    let store = on_disk(&file).await;
    let AuthIssuedTokenResponse { token, session } = device(&store, "Chrome on macOS").await;
    assert!(re!(r"^orq_[A-Za-z0-9_-]{43}$").test(&token));
    assert_eq!(json::to_value(&session)["kind"], "device");
    assert!(session.current);
    assert_eq!(store.verify(Some(&token)), Some(VerifiedAuthSession { id: session.id, kind: AuthSessionKind::Device }));

    let text = fs::read_file_to_string(&file).await.unwrap();
    assert!(!text.contains(&token), "the token never reaches the disk");
    assert!(!text.contains(&token[4..]), "nor its random part");
    assert_eq!(fs::stat(&file).await.unwrap().mode & 0o777, 0o600);
    assert!(re!(r"^[0-9a-f]{64}$").test(read_json(&file).await["sessions"][0]["tokenDigest"].as_str().unwrap()));
}

/// verify refuses anything but a live token
#[rt::test]
async fn verify_refuses_anything_else() {
    let store = in_memory(None);
    let token = device(&store, "x").await.token;
    assert_eq!(store.verify(None), None);
    assert_eq!(store.verify(Some("")), None);
    assert_eq!(store.verify(Some(&format!("{token}x"))), None);
    assert_eq!(store.verify(Some(&format!("orq_{}", "A".repeat(43)))), None, "the right shape is not enough");
    // The old wire credential base64("<user>:<bcrypt hash>").
    let old = base64::encode("admin:$2a$12$0123456789012345678901uFAKEfakeFAKEfakeFAKEfa");
    assert_eq!(store.verify(Some(&old)), None);
}

/// device sessions lapse after 30 idle days; each use slides the expiry; API tokens never lapse
#[rt::test]
async fn device_sessions_lapse() {
    let idle_window = 30 * DAY_MS;
    let clock = Clock::new();
    let store = in_memory(Some(&clock));
    let phone = device(&store, "phone").await;
    let ci = api(&store, "ci").await;
    assert_eq!(ci.session.expires_at, None);

    clock.advance(idle_window - 1000);
    assert!(store.verify(Some(&phone.token)).is_some(), "still live just before the idle window ends");
    clock.advance(idle_window - 1000);
    assert!(store.verify(Some(&phone.token)).is_some(), "the use above slid the expiry");
    clock.advance(idle_window + 1);
    assert_eq!(store.verify(Some(&phone.token)), None, "lapsed after a full idle window");
    assert!(store.verify(Some(&ci.token)).is_some(), "an API token lasts until revoked");
    let ids: Vec<_> = store.list(None).into_iter().map(|session| session.id).collect();
    assert_eq!(ids, [ci.session.id], "a lapsed session is no longer listed");
}

/// a peek (touch=false) neither stamps the use nor slides the expiry
#[rt::test]
async fn a_peek_stamps_nothing() {
    let clock = Clock::new();
    let store = in_memory(Some(&clock));
    let AuthIssuedTokenResponse { token, session } = device(&store, "x").await;
    clock.advance(60_000);
    assert!(store.verify_with(Some(&token), false).is_some());
    assert_eq!(store.list(None)[0].last_used_at, session.last_used_at);
    clock.advance(30 * DAY_MS - 60_000);
    assert_eq!(store.verify_with(Some(&token), false), None, "a peek did not extend the original expiry");
}

/// lastUsedAt reaches the disk at most every few minutes per session
#[rt::test]
async fn last_used_at_is_written_rarely() {
    let clock = Clock::new();
    let (_dir, file) = temp_file();
    let store = on_disk_at(&file, Some(&clock)).await;
    let AuthIssuedTokenResponse { token, session } = device(&store, "x").await;

    clock.advance(60_000);
    store.verify(Some(&token));
    store.flush().await;
    assert_eq!(read_json(&file).await["sessions"][0]["lastUsedAt"], json!(session.last_used_at), "a use a minute later stays in memory");
    assert_ne!(store.list(None)[0].last_used_at, session.last_used_at);

    clock.advance(10 * 60_000);
    store.verify(Some(&token));
    store.flush().await;
    assert_eq!(read_json(&file).await["sessions"][0]["lastUsedAt"], json!(date::iso(clock.0.get())));
}

/// revoke one, revoke all but the current, and listeners hear each revocation
#[rt::test]
async fn revocations_are_heard() {
    let store = in_memory(None);
    let heard: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let hearing = heard.clone();
    let _subscription = store.on_revoked(Rc::new(move |ids| {
        hearing.borrow_mut().push(ids.to_vec());
        Ok(())
    }));
    let a = device(&store, "a").await;
    let b = device(&store, "b").await;
    let t = api(&store, "t").await;

    assert!(!store.revoke("missing").await.unwrap());
    assert!(store.revoke(&b.session.id).await.unwrap());
    assert_eq!(store.verify(Some(&b.token)), None);
    assert_eq!(*heard.borrow(), [[b.session.id]]);

    let listed = store.list(Some(&a.session.id));
    assert_eq!(listed[0].id, a.session.id, "the current session lists first");
    assert!(listed[0].current);
    assert_eq!(listed.iter().filter(|session| session.current).count(), 1);

    assert_eq!(store.revoke_all_except(Some(&a.session.id)).await.unwrap(), 1);
    assert_eq!(store.verify(Some(&t.token)), None, "revoke-others includes API tokens");
    assert!(store.verify(Some(&a.token)).is_some());
    assert_eq!(heard.borrow()[1], [t.session.id]);
}

/// a password change revokes every device session, keeps API tokens, and is noticed across a restart
#[rt::test]
async fn a_password_change_revokes_device_sessions() {
    let (_dir, file) = temp_file();
    let store = on_disk(&file).await;
    assert_eq!(store.sync_password(Some("$2a$12$old")).await, 0, "the first hash is only recorded");
    let phone = device(&store, "phone").await;
    let mcp = api(&store, "mcp").await;
    assert_eq!(store.sync_password(Some("$2a$12$old")).await, 0, "the same hash changes nothing");
    assert!(!fs::read_file_to_string(&file).await.unwrap().contains("$2a$12$old"), "the file holds a fingerprint, not the hash");

    // The daemon restarts with a hash rotated on disk (deploy.sh rotate-password).
    let rebooted = on_disk(&file).await;
    assert!(rebooted.verify_with(Some(&phone.token), false).is_some(), "loaded from the file");
    assert_eq!(rebooted.sync_password(Some("$2a$12$new")).await, 1);
    assert_eq!(rebooted.verify(Some(&phone.token)), None);
    assert!(rebooted.verify(Some(&mcp.token)).is_some(), "API tokens survive a password change");

    let again = on_disk(&file).await;
    assert_eq!(again.verify(Some(&phone.token)), None, "the revocation is durable");
    assert_eq!(again.sync_password(Some("$2a$12$new")).await, 0);
}

/// the file keeps unknown fields and records it cannot read, and never honours the latter
#[rt::test]
async fn unknown_fields_and_records_are_kept() {
    let (_dir, file) = temp_file();
    let live = device(&on_disk(&file).await, "live").await;
    let mut raw = read_json(&file).await;
    raw["futureTopLevel"] = json!({ "keep": true });
    raw["sessions"][0]["futureField"] = json!(42);
    // A newer build's kind: kept, never accepted (its digest is the live token's own).
    let mut other = raw["sessions"][0].clone();
    other["id"] = json!("other");
    other["kind"] = json!("pairing");
    raw["sessions"].as_array_mut().unwrap().extend([other, json!("not a record")]);
    fs::write_file(&file, json::stringify(&raw)).await.unwrap();

    let store = on_disk(&file).await;
    let verified = store.verify_with(Some(&live.token), false);
    assert_eq!(verified, Some(VerifiedAuthSession { id: live.session.id.clone(), kind: AuthSessionKind::Device }));
    let ids: Vec<_> = store.list(None).into_iter().map(|session| session.id).collect();
    assert_eq!(ids, [live.session.id]);
    api(&store, "new").await;

    let written = read_json(&file).await;
    assert_eq!(written["futureTopLevel"], json!({ "keep": true }));
    assert_eq!(written["sessions"][0]["futureField"], 42);
    let sessions = written["sessions"].as_array().unwrap();
    assert!(sessions.iter().any(|session| session.get("kind") == Some(&json!("pairing"))));
    assert!(sessions.contains(&json!("not a record")));
    assert_eq!(sessions.len(), 4);
}

/// a corrupt file is moved aside and nobody is signed in; an unreadable one refuses sign-in
#[rt::test]
async fn a_corrupt_or_unreadable_file() {
    let (dir, file) = temp_file();
    fs::write_file(&file, "{ not json").await.unwrap();
    let store = on_disk(&file).await;
    assert!(store.list(None).is_empty());
    let names = fs::readdir(dir.path()).await.unwrap();
    assert!(names.iter().any(|name| name.starts_with("auth-sessions.json.corrupt-")));

    // A directory where the file should be: the read fails with EISDIR.
    let blocked = on_disk(dir.path()).await;
    let error = blocked.create(AuthSessionKind::Device, "x", None).await.unwrap_err();
    assert!(error.is::<AuthSessionsUnavailableError>());
}

/// device labels come from the user agent
#[rt::test]
async fn device_labels() {
    let agents = [
        (
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1",
            ["Safari", "iPhone"],
        ),
        (
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) orquester/0.0.0 Chrome/138.0 Electron/37.0 Safari/537.36",
            ["Orquester", "macOS"],
        ),
        ("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0", ["Firefox", "Linux"]),
    ];
    for (ua, parts) in agents {
        let label = device_label_from_user_agent(Some(ua));
        assert!(parts.iter().all(|part| label.contains(part)), "{label}");
    }
}

/// a login bound to a hash the sessions are no longer bound to mints nothing
#[rt::test]
async fn a_stale_login_mints_nothing() {
    let store = in_memory(None);
    // Nothing recorded yet: nothing to compare.
    store.create(AuthSessionKind::Device, "unbound store", Some("$2a$12$any")).await.unwrap();
    store.sync_password(Some("$2a$12$old")).await;
    store.create(AuthSessionKind::Device, "same hash", Some("$2a$12$old")).await.unwrap();
    store.sync_password(Some("$2a$12$new")).await;
    let error = store.create(AuthSessionKind::Device, "checked the old hash", Some("$2a$12$old")).await.unwrap_err();
    assert!(error.is::<StalePasswordError>());
    assert!(store.list(None).is_empty(), "the old-hash sessions were revoked and nothing new was minted");
}

/// What becomes of odd labels and user agents (the values `sessions.ts` answers).
#[test]
fn labels_are_cleaned() {
    assert_eq!(clean_label(Some("  a\n\t b \u{a0}c "), "x"), "a b c");
    assert_eq!(clean_label(Some("   "), "x"), "x");
    assert_eq!(clean_label(None, "x"), "x");
    assert_eq!(clean_label(Some(&"\u{1f600}".repeat(70)), "x"), "\u{1f600}".repeat(60), "120 UTF-16 units");
    for (ua, label) in [
        (None, "Unknown device"),
        (Some("   "), "Unknown device"),
        (Some("curl/8.5.0"), "curl/8.5.0"),
        (Some("Foo (Windows NT 10.0)"), "Windows"),
        (Some("X Edg/1 Chrome/2 Safari/3"), "Edge"),
        (Some("CriOS/1 iPad"), "Chrome on iPad"),
    ] {
        assert_eq!(device_label_from_user_agent(ua), label);
    }
}

/// Every line logged, with its level.
#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl Logger for Lines {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(format!("warn {line}"));
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(format!("error {line}"));
    }
}

/// The log says what became of a file the store cannot use, in the words of `sessions.ts`.
#[rt::test]
async fn an_unusable_file_is_logged() {
    let (dir, file) = temp_file();
    let lines = Rc::new(Lines::default());
    let at = |file: String| {
        let now = Clock::new().now();
        AuthSessionStore::new(AuthSessionStoreOptions { file: Some(file), now, logger: Some(lines.clone()) })
    };
    fs::mkdir(&file, fs::MkdirOptions::default()).await.unwrap();
    at(file.clone()).load().await;
    fs::rmdir(&file).await.unwrap();
    for text in ["{ not json", "[]", r#"{"version":2}"#, r#"{"version":1,"sessions":["x"]}"#] {
        fs::write_file(&file, text).await.unwrap();
        at(file.clone()).load().await;
    }
    // A regular file where the file's directory should be: the write fails, the session stands.
    api(&at(format!("{file}/auth-sessions.json")), "x").await;
    let corrupt = |detail: &str| {
        format!("warn auth-sessions.json is corrupt ({detail}); moved it to {}/auth-sessions.json.corrupt-2026-10-22T10-00-00-000Z. Every remote client signs in again.", dir.path())
    };
    let expected = [
        "error auth-sessions.json could not be read (EISDIR); no remote session is honoured and sign-in is refused until it is fixed and the daemon restarts.".to_owned(),
        corrupt("Expected property name or '}' in JSON at position 2 (line 1 column 3)"),
        corrupt("Not an auth-sessions file (not an object)"),
        corrupt("Not a version-1 auth-sessions file (version 2)"),
        "warn auth-sessions.json: 1 record(s) this build cannot read are never honoured; they stay in the file.".to_owned(),
        "error Failed to persist auth-sessions.json Error".to_owned(),
    ];
    assert_eq!(*lines.0.borrow(), expected);
}
