use super::*;
use crate::boxes::broker::testing::{NOW, claude_creds, codex_auth, grok_auth, jwt};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_root_4::agent_account_refresh::claude_refresh_lock_paths;
use rt::Deferred;

fn text(value: Value) -> String {
    json::stringify(&value)
}
fn read(text: &str) -> Value {
    json::parse(text).unwrap()
}
fn part(token_part: &str) -> Value {
    json::parse_bytes(&rt::base64::decode(token_part)).unwrap()
}

/// grants are built field by field: no refresh token, id token or other secret survives
#[test]
fn grants_are_built_field_by_field() {
    let claude = grant_from_credentials(BoxAgentId::Claude, &claude_creds("a", NOW, None)).unwrap();
    let codex = grant_from_credentials(BoxAgentId::Codex, &codex_auth(1_900_000_000, None)).unwrap();
    let grok = grant_from_credentials(BoxAgentId::Grok, &grok_auth("g", NOW)).unwrap();
    assert_eq!(claude.access_token, "a");
    assert_eq!(codex.expires_at, Some(1_900_000_000_000));
    assert_eq!(grok.expires_at, Some(NOW));
    for grant in [claude, codex, grok] {
        assert!(!json::stringify(&grant).contains("SECRET"));
    }
}

/// unusable files give no grant
#[test]
fn unusable_files_give_no_grant() {
    assert_eq!(grant_from_credentials(BoxAgentId::Claude, "not json"), None);
    let empty = json!({ "claudeAiOauth": { "accessToken": "", "refreshToken": "r" } });
    assert_eq!(grant_from_credentials(BoxAgentId::Claude, &text(empty)), None);
    // Codex without a workspace id cannot log in with chatgptAuthTokens.
    let no_workspace = json!({ "tokens": { "access_token": jwt(&json!({ "exp": 1 })) } });
    assert_eq!(grant_from_credentials(BoxAgentId::Codex, &text(no_workspace)), None);
    assert_eq!(grant_from_credentials(BoxAgentId::Grok, &text(json!({ "https://auth.x.ai::c": { "key": "" } }))), None);
}

/// codex falls back to the token's chatgpt_account_id claim; unknown expiries are null
#[test]
fn codex_falls_back_to_the_tokens_claim() {
    let token = jwt(&json!({ "https://api.openai.com/auth": { "chatgpt_account_id": "ws-claim" } }));
    let grant = grant_from_credentials(BoxAgentId::Codex, &text(json!({ "tokens": { "access_token": token } }))).unwrap();
    assert_eq!(grant.extra, Some(IndexMap::from([("chatgptAccountId".to_owned(), "ws-claim".to_owned())])));
    assert_eq!(grant.expires_at, None);
    let claude = grant_from_credentials(BoxAgentId::Claude, &text(json!({ "claudeAiOauth": { "accessToken": "a" } }))).unwrap();
    assert_eq!(claude.expires_at, None);
}

/// a lent Codex login has the verified shape; its id token holds the access token's claims, not the real one
#[test]
fn a_lent_codex_login_has_the_verified_shape() {
    let auth = json!({ "chatgpt_account_id": "ws-claim", "chatgpt_plan_type": "pro" });
    let access_token = jwt(&json!({
        "exp": 1_900_000_000,
        "https://api.openai.com/profile": { "email": "owner@example.com" },
        "https://api.openai.com/auth": auth,
    }));
    let id_token = jwt(&json!({ "email": "codex-id-token-SECRET@example.com" }));
    let host_file = text(json!({
        "tokens": { "access_token": access_token, "account_id": "ws-1", "id_token": id_token, "refresh_token": "codex-refresh-SECRET" },
    }));
    let login = box_login_file(BoxLendAgent::Codex, &grant_from_credentials(BoxAgentId::Codex, &host_file).unwrap(), NOW);
    assert_eq!(login.filename, "auth.json");
    assert!(!login.content.contains("SECRET"));
    let mut file = read(&login.content);
    let mut keys: Vec<&String> = file.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["OPENAI_API_KEY", "auth_mode", "last_refresh", "lentBy", "tokens"]);
    assert_eq!(file["OPENAI_API_KEY"], Value::Null);
    assert_eq!(file["auth_mode"], "chatgpt");
    assert_eq!(file["last_refresh"], rt::date::iso(NOW));
    let id_token = file["tokens"]["id_token"].as_str().unwrap().to_owned();
    file["tokens"]["id_token"] = "".into();
    assert_eq!(file["tokens"], json!({ "id_token": "", "access_token": access_token, "refresh_token": "", "account_id": "ws-1" }));
    let parts: Vec<&str> = id_token.split('.').collect();
    assert_eq!(part(parts[0]), json!({ "alg": "none" }));
    assert!(!parts[2].is_empty());
    assert_eq!(part(parts[1]), json!({ "email": "owner@example.com", "https://api.openai.com/auth": auth }));
}

/// an access token that is not a readable JWT still gives a parseable id token
#[test]
fn an_unreadable_access_token_still_gives_a_parseable_id_token() {
    let extra = IndexMap::from([("chatgptAccountId".to_owned(), "ws-1".to_owned())]);
    let grant = AgentTokenGrant { access_token: "opaque".into(), expires_at: None, extra: Some(extra) };
    let file = read(&box_login_file(BoxLendAgent::Codex, &grant, NOW).content);
    let parts: Vec<&str> = file["tokens"]["id_token"].as_str().unwrap().split('.').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(part(parts[1]), json!({}));
}

/// a lent Claude login carries no refresh token
#[test]
fn a_lent_claude_login_carries_no_refresh_token() {
    let grant = grant_from_credentials(BoxAgentId::Claude, &claude_creds("access", NOW, None)).unwrap();
    let login = box_login_file(BoxLendAgent::Claude, &grant, NOW);
    assert_eq!(login.filename, ".credentials.json");
    assert_eq!(read(&login.content)["claudeAiOauth"]["accessToken"], "access");
    assert!(!login.content.contains("SECRET") && !login.content.contains("refreshToken"));
}

/// a login on a box is ours only if it says so, or is exactly what an older daemon wrote
#[test]
fn a_login_on_a_box_is_ours_only_if_it_says_so() {
    let extra = [("chatgptAccountId", "ws-1"), ("scopes", "user:inference"), ("subscriptionType", "max")];
    let extra = extra.map(|(key, value)| (key.to_owned(), value.to_owned()));
    let grant = AgentTokenGrant { access_token: "access".into(), expires_at: Some(NOW), extra: Some(IndexMap::from(extra)) };
    let older = json!({ "claudeAiOauth": { "accessToken": "a", "expiresAt": NOW, "scopes": [], "subscriptionType": "max", "rateLimitTier": "t" } });
    for ours in [
        box_login_file(BoxLendAgent::Claude, &grant, NOW).content,
        box_login_file(BoxLendAgent::Codex, &grant, NOW).content,
        json::stringify(&claude_box_credentials(&grant, NOW)),
        json::stringify(&older),
    ] {
        assert!(is_own_box_login(&ours, None), "{ours}");
    }
    let with = |base: &Value, key: &str, value: Value| {
        let mut changed = base.clone();
        changed[key] = value;
        changed
    };
    let marked = json!({ "lentBy": "orquester" });
    for real in [
        "not json".to_owned(),
        "[]".to_owned(),
        "{}".to_owned(),
        // An access-token-only real login, the kind `run_refresh` knows exists.
        text(json!({ "claudeAiOauth": { "accessToken": "a" } })),
        text(with(&older, "mcpOAuth", json!({ "server": { "accessToken": "m" } }))),
        text(json!({ "claudeAiOauth": with(&older["claudeAiOauth"], "oauthAccount", "x".into()) })),
        text(json!({
            "OPENAI_API_KEY": null,
            "auth_mode": "chatgpt",
            "tokens": { "id_token": "i", "access_token": "a", "refresh_token": "", "account_id": "w" },
        })),
        // Someone signed in over a login of ours, and the CLI kept the marker.
        text(with(&marked, "claudeAiOauth", json!({ "accessToken": "a", "refreshToken": "r" }))),
        text(with(&marked, "tokens", json!({ "access_token": "a", "refresh_token": "r" }))),
        text(with(&marked, "OPENAI_API_KEY", "sk-real".into())),
    ] {
        assert!(!is_own_box_login(&real, None), "{real}");
    }
    // The very bytes of the host's login are that login, whatever they look like.
    let same = text(older);
    assert!(!is_own_box_login(&same, Some(&same)));
}

/// nodeCredentialFiles: missing files read as null, lock ages, and the watch sees a rename-replace
#[rt::test(paused)]
async fn node_credential_files_read_age_and_watch() {
    let base = rt::testing::temp_dir("orq-broker-files-");
    let home = base.join("home");
    fs::sync::mkdir(&home, Default::default()).unwrap();
    let files = node_credential_files(base.path());
    let path = base.join("home/auth.json");
    assert_eq!(files.read(&path).await.unwrap(), None);
    assert_eq!(files.age_of_newest(&claude_refresh_lock_paths(&home)).await, None);
    let lock = base.join("home/.oauth_refresh.lock");
    fs::sync::mkdir(&lock, Default::default()).unwrap();
    let modified = rt::date::parse_ms("2026-10-20T00:00:00Z").unwrap();
    fs::sync::utimes(&lock, modified as f64 / 1000.0, modified as f64 / 1000.0).unwrap();
    rt::time::mock_now(modified + 1_000);
    assert_eq!(files.age_of_newest(&claude_refresh_lock_paths(&home)).await, Some(1_000));

    fs::write_file(&path, "one").await.unwrap();
    let changed = Deferred::new();
    let seen = changed.clone();
    let watch = files.watch(
        &path,
        Rc::new(move || {
            seen.resolve(());
        }),
    );
    write_file_atomic(&path, "two", 0o600, true, WriteFileAtomicOptions::default()).await.unwrap();
    changed.promise().await;
    watch.off();
    assert_eq!(files.read(&path).await.unwrap().as_deref(), Some("two"));
}
