//! Port of apps/daemon/src/agent-host/session-tools/credentials.test.ts
//!
//! The thread-scoped session-tool credentials (design 2026-10-14 §1.2): issue, verify, revoke on end and on relaunch, hash-only
//! storage.
use super::*;
use std::rc::Rc;

fn scope(thread_id: &str, issued: &IssuedCredential) -> SessionToolGrantScope {
    SessionToolGrantScope { thread_id: thread_id.into(), grant_id: issued.grant_id.clone() }
}

/// an issued credential is ≥32 random bytes, base64url, and verifies to its own thread
#[test]
fn an_issued_credential_verifies_to_its_own_thread() {
    let credentials = SessionToolCredentials::new();
    let a = credentials.issue("thread-a");
    let b = credentials.issue("thread-b");
    assert!(rt::re!(r"^[A-Za-z0-9_-]{43,}$").test(&a.token), "{}", a.token);
    assert!(a.token != b.token);
    assert_eq!(credentials.verify(Some(&a.token)), Some(scope("thread-a", &a)));
    assert_eq!(credentials.verify(Some(&b.token)), Some(scope("thread-b", &b)));
    // A's credential can never name B: the scope comes from the credential alone.
    assert_eq!(credentials.verify(Some(&a.token)).unwrap().thread_id, "thread-a");
}

/// unknown, empty, oversized and missing credentials do not verify
#[test]
fn unknown_empty_oversized_and_missing_do_not_verify() {
    let credentials = SessionToolCredentials::new();
    credentials.issue("thread-a");
    for token in [None, Some(""), Some("nope"), Some("x".repeat(600).as_str())] {
        assert_eq!(credentials.verify(token), None);
    }
}

/// revoking a grant (its session ended) ends it, idempotently, and tells the listeners
#[test]
fn revoking_a_grant_ends_it_and_tells_the_listeners() {
    let credentials = SessionToolCredentials::new();
    let revoked: Rc<RefCell<Vec<SessionToolGrantScope>>> = Rc::default();
    let seen = revoked.clone();
    credentials.on_revoke(move |scope| seen.borrow_mut().push(scope.clone()));
    let a = credentials.issue("thread-a");
    credentials.revoke_grant(&a.grant_id);
    credentials.revoke_grant(&a.grant_id);
    assert_eq!(credentials.verify(Some(&a.token)), None);
    assert_eq!(*revoked.borrow(), [scope("thread-a", &a)]);
    let b = credentials.issue("thread-b");
    credentials.revoke_all();
    assert_eq!(credentials.verify(Some(&b.token)), None);
}

/// bearerToken reads only a well-formed Bearer header
#[test]
fn bearer_token_reads_only_a_well_formed_header() {
    let one = |value: &str| bearer_token(Some(&value.into()));
    assert_eq!(one("Bearer abc").as_deref(), Some("abc"));
    assert_eq!(one("bearer abc").as_deref(), Some("abc"));
    assert_eq!(bearer_token(Some(&vec!["Bearer abc".to_owned()].into())).as_deref(), Some("abc"));
    assert_eq!(one("Basic abc"), None);
    assert_eq!(one("Bearer a b"), None);
    assert_eq!(bearer_token(None), None);
}
