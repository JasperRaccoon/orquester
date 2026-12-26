//! Port of apps/daemon/src/auth/second-factor.test.ts: enabling, codes used up exactly once (also when checked concurrently and across a restart),
//! recovery-code input forms, the tolerant file, and failing closed on a file it cannot use.
use super::super::testing::authenticator_code;
use super::super::totp::generate_totp_secret;
use super::*;
use rt::console::silent;
use rt::fs::RmOptions;
use serde_json::{Value, json};
use rt::testing::{TempDir, temp_dir};

fn temp_file() -> (TempDir, String) {
    let dir = temp_dir("orquester-second-factor-");
    let file = dir.join("auth-second-factor.json");
    (dir, file)
}

/// A clock a test moves.
#[derive(Clone)]
struct Clock(Rc<Cell<i64>>);
impl Clock {
    fn new() -> Self {
        Self(Rc::new(Cell::new(date::parse_ms("2026-11-22T10:00:00.000Z").unwrap())))
    }
    fn now(&self) -> i64 {
        self.0.get()
    }
    fn advance(&self, ms: i64) {
        self.0.set(self.0.get() + ms);
    }
}

async fn open(file: &str, clock: Option<&Clock>) -> Rc<SecondFactorStore> {
    let now = clock.cloned().map(|clock| -> Rc<dyn Fn() -> i64> { Rc::new(move || clock.now()) });
    let store = SecondFactorStore::new(SecondFactorStoreOptions { file: Some(file.into()), now, logger: Some(silent()) });
    store.load().await;
    store
}

fn codes_of(result: SecondFactorEnableResult) -> Vec<String> {
    match result {
        SecondFactorEnableResult::Codes(codes) => codes,
        other => panic!("not enabled: {other:?}"),
    }
}

struct Enabled {
    _dir: TempDir,
    file: String,
    time: Clock,
    store: Rc<SecondFactorStore>,
    secret: String,
    codes: Vec<String>,
}
impl Enabled {
    /// What the authenticator shows now.
    fn code(&self) -> String {
        authenticator_code(&self.secret, self.time.now())
    }
}

async fn enabled() -> Enabled {
    let (dir, file) = temp_file();
    let time = Clock::new();
    let store = open(&file, Some(&time)).await;
    let secret = generate_totp_secret();
    let codes = codes_of(store.enable(&secret, &authenticator_code(&secret, time.now())).await.unwrap());
    Enabled { _dir: dir, file, time, store, secret, codes }
}

async fn read_json(file: &str) -> Value {
    json::parse(&fs::read_file_to_string(file).await.unwrap()).unwrap()
}

/// no file is off; enabling persists the secret and only digests of the recovery codes, at 0600
#[rt::test]
async fn enabling_persists_digests_only() {
    let on = enabled().await;
    let Enabled { file, time, store, secret, codes, .. } = &on;
    assert_eq!(codes.len(), 10);
    for code in codes {
        assert!(re!(r"^[0-9a-hjkmnp-tv-z]{5}-[0-9a-hjkmnp-tv-z]{5}$").test(code), "{code}");
    }
    assert_eq!(codes.iter().collect::<IndexSet<_>>().len(), 10);
    let status = AuthSecondFactorStatusResponse {
        enabled: true,
        enabled_at: Some(date::iso(time.now())),
        recovery_codes_remaining: 10,
        unavailable: false,
        last_failed_challenge: None,
    };
    assert_eq!(store.status(), status);
    assert_eq!(store.enable(secret, &on.code()).await.unwrap(), SecondFactorEnableResult::Enabled);

    let text = fs::read_file_to_string(file).await.unwrap();
    for code in codes {
        assert!(!text.contains(code) && !text.contains(&code.replace('-', "")), "no recovery code on disk");
    }
    assert_eq!(fs::stat(file).await.unwrap().mode & 0o777, 0o600);

    let reloaded = open(file, Some(time)).await;
    assert_eq!(reloaded.status().recovery_codes_remaining, 10);
    let off = open(&on._dir.join("missing.json"), None).await;
    assert!(!off.is_enabled());
}

/// enabling needs a current code for the pending secret
#[rt::test]
async fn enabling_needs_a_current_code() {
    let time = Clock::new();
    let (_dir, file) = temp_file();
    let store = open(&file, Some(&time)).await;
    let secret = generate_totp_secret();
    let old = authenticator_code(&secret, time.now() - 120_000);
    assert_eq!(store.enable(&secret, &old).await.unwrap(), SecondFactorEnableResult::InvalidCode);
    assert_eq!(store.enable(&secret, "not a code").await.unwrap(), SecondFactorEnableResult::InvalidCode);
    assert!(!store.is_enabled());
}

/// an authenticator code works once, its step stays used across a restart, and the enrolling code is used
#[rt::test]
async fn an_authenticator_code_works_once() {
    let on = enabled().await;
    let Enabled { file, time, store, .. } = &on;
    assert!(!store.verify(&on.code()).await.unwrap(), "the code that enabled it");
    time.advance(30_000);
    let code = on.code();
    assert!(store.verify(&format!(" {} {} ", &code[..3], &code[3..])).await.unwrap(), "spaces are ignored");
    assert!(!store.verify(&code).await.unwrap(), "replayed");

    let reloaded = open(file, Some(time)).await;
    assert!(!reloaded.verify(&code).await.unwrap(), "replayed after a restart");
    time.advance(30_000);
    assert!(reloaded.verify(&on.code()).await.unwrap());
}

/// a recovery code works once in any typed form; regenerating replaces all of them
#[rt::test]
async fn a_recovery_code_works_once() {
    let on = enabled().await;
    let Enabled { file, store, codes, .. } = &on;
    let typed = codes[0].to_uppercase().replace('-', " ").replace('0', "O").replace('1', "l");
    assert!(store.verify(&typed).await.unwrap());
    assert!(!store.verify(&codes[0]).await.unwrap(), "used up");
    assert_eq!(store.status().recovery_codes_remaining, 9);

    let fresh = store.regenerate_recovery_codes().await.unwrap().unwrap();
    assert_eq!(fresh.len(), 10);
    assert!(!store.verify(&codes[1]).await.unwrap(), "the old codes stop working");
    assert!(store.verify(&fresh[0]).await.unwrap());
    let reloaded = open(file, None).await;
    assert_eq!(reloaded.status().recovery_codes_remaining, 9);
    assert!(!reloaded.verify(&fresh[0]).await.unwrap(), "used up across a restart");
}

/// How many of five concurrent checks of `code` accept it.
async fn accepted(store: &Rc<SecondFactorStore>, code: &str) -> usize {
    let checks = (0..5).map(|_| {
        let (store, code) = (store.clone(), code.to_owned());
        async move { store.verify(&code).await }
    });
    rt::promise::all(checks).await.unwrap().into_iter().filter(|ok| *ok).count()
}

/// the same code checked concurrently succeeds exactly once
#[rt::test]
async fn a_code_checked_concurrently_succeeds_once() {
    let on = enabled().await;
    on.time.advance(30_000);
    assert_eq!(accepted(&on.store, &on.code()).await, 1);
    assert_eq!(accepted(&on.store, &on.codes[3]).await, 1);
}

/// a change whose write fails does not take effect: enabling stays off until a write succeeds
#[rt::test]
async fn a_failed_write_changes_nothing() {
    let (dir, _) = temp_file();
    let parent = dir.join("daemon");
    let file = format!("{parent}/auth-second-factor.json");
    let time = Clock::new();
    let store = open(&file, Some(&time)).await;
    // A regular file where the file's directory should be: every write fails until it goes.
    let block = || fs::write_file(&parent, "");
    let unblock = || fs::rm(&parent, RmOptions::RECURSIVE_FORCE);
    block().await.unwrap();
    let secret = generate_totp_secret();
    let code = authenticator_code(&secret, time.now());
    assert!(store.enable(&secret, &code).await.is_err());
    assert!(!store.is_enabled(), "not on with recovery codes nobody saw, nor off on disk only");

    unblock().await.unwrap();
    let codes = codes_of(store.enable(&secret, &code).await.unwrap());
    let reloaded = open(&file, None).await;
    assert!(reloaded.is_enabled());

    unblock().await.unwrap();
    block().await.unwrap();
    assert!(store.disable().await.is_err());
    assert!(store.is_enabled());
    assert!(store.verify(&codes[0]).await.is_err());
    assert!(!store.verify(&codes[0]).await.unwrap(), "a code whose use could not be written stays refused");
}

/// unknown fields survive changes; disabling drops the secret and codes
#[rt::test]
async fn unknown_fields_survive() {
    let on = enabled().await;
    let file = &on.file;
    let mut raw = read_json(file).await;
    raw["futureKey"] = json!([1]);
    raw["totp"]["futureField"] = json!("kept");
    fs::write_file(file, json::stringify(&raw)).await.unwrap();
    let reloaded = open(file, None).await;
    reloaded.record_failed_challenge("203.0.113.9").await.unwrap();
    assert_eq!(reloaded.status().last_failed_challenge.unwrap().ip, "203.0.113.9");
    let written = read_json(file).await;
    assert_eq!(written["futureKey"], json!([1]));
    assert_eq!(written["totp"]["futureField"], "kept");

    reloaded.dismiss_alert().await.unwrap();
    assert_eq!(reloaded.status().last_failed_challenge, None);
    assert!(reloaded.disable().await.unwrap());
    assert!(!reloaded.disable().await.unwrap());
    let written = read_json(file).await;
    assert_eq!(written.get("totp"), None);
    assert_eq!(written["recoveryCodes"], json!([]));
    assert_eq!(written["futureKey"], json!([1]));
    assert!(!reloaded.is_enabled());
}

/// a file it cannot parse counts as on, refuses every check and change, and is never rewritten
#[rt::test]
async fn an_unparsable_file_fails_closed() {
    let (_dir, file) = temp_file();
    let garbage = r#"{"version":1,"totp":{"secret":"truncated"#;
    fs::write_file(&file, garbage).await.unwrap();
    let store = open(&file, None).await;
    assert!(store.is_enabled());
    assert!(store.status().unavailable);
    let secret = generate_totp_secret();
    let code = authenticator_code(&secret, rt::time::now_ms());
    let refusals = [
        store.verify("123456").await.unwrap_err(),
        store.enable(&secret, &code).await.unwrap_err(),
        store.regenerate_recovery_codes().await.unwrap_err(),
        store.disable().await.unwrap_err(),
        store.record_failed_challenge("203.0.113.1").await.unwrap_err(),
        store.dismiss_alert().await.unwrap_err(),
    ];
    assert!(refusals.iter().all(|error| error.is::<SecondFactorUnavailableError>()));
    store.flush().await;
    assert_eq!(fs::read_file_to_string(&file).await.unwrap(), garbage);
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

/// The log says why the factor is unusable, in the words of `second-factor.ts`.
#[rt::test]
async fn an_unusable_file_is_logged() {
    let (_dir, file) = temp_file();
    let lines = Rc::new(Lines::default());
    let at = |file: String| SecondFactorStore::new(SecondFactorStoreOptions { file: Some(file), now: None, logger: Some(lines.clone()) });
    fs::mkdir(&file, fs::MkdirOptions::default()).await.unwrap();
    at(file.clone()).load().await;
    fs::rmdir(&file).await.unwrap();
    for text in ["{ not json", "[]", r#"{"version":2}"#, r#"{"version":1,"recoveryCodes":["x"]}"#] {
        fs::write_file(&file, text).await.unwrap();
        at(file.clone()).load().await;
    }
    // A regular file where the file's directory should be.
    let error = at(format!("{file}/auth-second-factor.json")).record_failed_challenge("203.0.113.9").await.unwrap_err();
    assert_eq!(error.message(), format!("EEXIST: file already exists, mkdir '{file}'"));
    let unusable = |why: &str| {
        format!("error auth-second-factor.json {why}; two-step sign-in counts as on and no password login can finish until it is fixed (or reset with `deploy.sh reset-2fa`) and the daemon restarts.")
    };
    let expected = [
        unusable("could not be read (EISDIR)"),
        unusable("does not parse (Expected property name or '}' in JSON at position 2 (line 1 column 3))"),
        unusable("does not parse (Not a second-factor file (not an object))"),
        unusable("does not parse (Not a version-1 second-factor file (version 2))"),
        "warn auth-second-factor.json: 1 recovery code record(s) this build cannot read are never accepted; they stay in the file.".to_owned(),
        "error Failed to persist auth-second-factor.json Error".to_owned(),
    ];
    assert_eq!(*lines.0.borrow(), expected);
}
