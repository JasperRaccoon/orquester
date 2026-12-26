//! Port of apps/daemon/src/devices/user-actions.test.ts.
use super::super::test_support::{lease, of, refused};
use super::super::testing::{FakeActionExecutor, FakeDeviceHost};
use super::*;
use serde_json::json;
use std::cell::RefCell;

fn context() -> (UserActionContext, Rc<RefCell<Vec<UserActionRow>>>, Rc<FakeActionExecutor>) {
    let rows: Rc<RefCell<Vec<UserActionRow>>> = Rc::default();
    let (actions, recorded) = (FakeActionExecutor::new(), rows.clone());
    let ctx = UserActionContext {
        lease: lease(json!({ "id": "l1", "threadId": "t1", "controller": "user" })),
        host: Some(FakeDeviceHost::local()),
        actions: actions.clone(),
        record: Rc::new(move |row| {
            recorded.borrow_mut().push(row.clone());
            let id = recorded.borrow().len().to_string();
            of(json!({ "id": id, "leaseId": "l1", "at": "now", "actor": "user", "kind": row.kind, "summary": row.summary, "ok": row.ok }))
        }),
        power_off: Rc::new(|| Box::pin(async { Ok(None) })),
        summary: Rc::new(|| None),
        logger: rt::console::silent(),
    };
    (ctx, rows, actions)
}

/// a user action needs a ready device on a host that is still there; nothing runs or is logged otherwise
#[rt::test]
async fn an_action_needs_a_ready_device_on_a_host() {
    let request = of(json!({ "kind": "rotate", "orientation": "portrait" }));
    for (host_gone, over, code) in [
        (true, json!({}), "DEVICE_LOST"),
        (false, json!({ "state": "lost" }), "DEVICE_LOST"),
        (false, json!({ "state": "starting", "deviceId": null }), "UNAVAILABLE"),
    ] {
        let (mut ctx, rows, actions) = context();
        ctx.lease = lease(over);
        if host_gone {
            ctx.host = None;
        }
        refused(run_user_action(&ctx, &request, &AbortSignal::never()).await, code, "");
        assert_eq!(*rows.borrow(), []);
        assert_eq!(*actions.calls.borrow(), []);
    }
}

/// an unexpected failure is logged as the user's failed row and answered UNAVAILABLE
#[rt::test]
async fn an_unexpected_failure_is_a_failed_row_and_unavailable() {
    let (ctx, rows, actions) = context();
    actions.result.replace(Rc::new(|_| Err(rt::Error::new("socket hang up"))));
    let request = of(json!({ "kind": "appearance", "appearance": "light" }));
    refused(run_user_action(&ctx, &request, &AbortSignal::never()).await, "UNAVAILABLE", "");
    let rows = rows.borrow();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, DeviceActionKind::Appearance);
    assert!(!rows[0].ok);
    assert!(rows[0].error.as_ref().is_some_and(|error| !error.is_empty() && !error.contains("socket hang up")));
}
