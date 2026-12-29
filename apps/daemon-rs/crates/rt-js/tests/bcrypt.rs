//! Against bcryptjs's own answers (tests/oracle/bcrypt.mjs).
use rt_core::Result;
use rt_js::bcrypt::*;
use serde_json::{Value, json};

fn told<T: Into<Value>>(result: Result<T>) -> Value {
    match result {
        Ok(v) => json!({ "ok": v.into() }),
        Err(e) => json!({ "error": e.message() }),
    }
}
fn each(golden: &Value, name: &str, f: impl Fn(&Value) -> Value) {
    let rows = golden[name].as_array().unwrap();
    assert!(!rows.is_empty());
    for row in rows {
        let row = row.as_array().unwrap();
        assert_eq!(f(&json!(row)), *row.last().unwrap(), "{name} {row:?}");
    }
}

#[test]
fn it_answers_as_bcryptjs() {
    let golden: Value = serde_json::from_str(include_str!("golden/bcrypt.json")).unwrap();
    let text = |v: &Value| v.as_str().unwrap().to_string();
    each(&golden, "hash", |r| told(hash_sync(&text(&r[0]), text(&r[1]))));
    each(&golden, "compare", |r| told(compare_sync(&text(&r[0]), &text(&r[1]))));
}

#[test]
fn salts_are_made_as_bcryptjs_makes_them() {
    for (rounds, prefix) in [(0, "$2b$10$"), (-3, "$2b$04$"), (4, "$2b$04$"), (12, "$2b$12$"), (99, "$2b$31$")] {
        let salt = gen_salt_sync(rounds);
        assert!(salt.starts_with(prefix) && salt.len() == 29, "{salt}");
        assert_ne!(salt, gen_salt_sync(rounds));
    }
    let hash = hash_sync("pw", 4).unwrap();
    assert!(hash.starts_with("$2b$04$") && compare_sync("pw", &hash).unwrap() && !compare_sync("pw ", &hash).unwrap());
}

#[test]
fn a_mocked_salt_lasts_until_it_is_off() {
    let salt = gen_salt_sync(4);
    let mock = mock_gen_salt_sync(&salt);
    assert_eq!(gen_salt_sync(12), salt);
    // As in JS, only who calls the export sees the mock.
    assert!(!hash_sync("pw", 4).unwrap().starts_with(&salt));
    mock.off();
    assert!(gen_salt_sync(12).starts_with("$2b$12$"));
}

#[test]
fn the_async_compare_agrees() {
    rt_core::runtime::run_test(false, async {
        let hashed = hash_sync("contraseña", 4).unwrap();
        assert!(compare("contraseña", &hashed).await.unwrap());
        assert!(!compare("contrasena", &hashed).await.unwrap());
        assert_eq!(compare("a", &"x".repeat(60)).await.unwrap_err().message(), "Invalid salt version: xx");
    });
}
