//! Port of apps/daemon/src/project-clone-ref-route.test.ts
//!
//! `POST /api/workspaces/:ws/projects {source:"clone", ref}`: the optional clone ref (spec §5.10) is validated at the route (400
//! INVALID_REF) and handed to the accounts' `clone_from_input`. Inject only: nothing listens, nothing clones.
use crate::support::{LOCAL, body, config, resolved_split, send, server_with};
use async_trait::async_trait;
use orq_root_6::accounts::{CloneOptions, CloneResult, CloneTransport, ClonedRepo};
use orq_root_7::daemon_index::{GitAccounts, Services};
use rt::fs::{MkdirOptions, sync};
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// The refs it was asked to clone at.
#[derive(Default)]
struct Accounts {
    clones: RefCell<Vec<Option<String>>>,
}
#[async_trait(?Send)]
impl GitAccounts for Accounts {
    async fn clone_from_input(&self, _: &str, _: &str, dest_name: Option<&str>, _: &str, opts: &CloneOptions) -> rt::Result<ClonedRepo> {
        self.clones.borrow_mut().push(opts.r#ref.clone());
        Ok(ClonedRepo { name: dest_name.unwrap_or("repo").to_owned(), result: CloneResult { transport: CloneTransport::Ssh, notice: None } })
    }
}

/// a bad ref is a 400 INVALID_REF and nothing is cloned
#[rt::test]
async fn a_bad_ref_is_a_400_invalid_ref_and_nothing_is_cloned() {
    let root = temp_dir("orquester-clone-ref-");
    sync::mkdir(&root.join("workspaces"), MkdirOptions::RECURSIVE).unwrap();
    let workspace = json!({ "name": "acme", "createdAt": "2026-01-01T00:00:00.000Z", "isArchived": false, "archivedProjects": [], "gitAccountId": "acc-1" });
    root.write("daemon/workspaces.json", json!({ "version": 1, "workspaces": [workspace] }).to_string());
    let accounts = Rc::new(Accounts::default());
    let services = Services { accounts: Some(accounts.clone()), ..Default::default() };
    let app = server_with(config(), resolved_split(&root), services, LOCAL);
    let clone = |r#ref| send(&app, "POST", "/api/workspaces/acme/projects", json!({ "source": "clone", "url": "git@github.com:o/r.git", "ref": r#ref }));

    let too_long = "x".repeat(251);
    for bad in [json!("-b"), json!("--upload-pack=x"), json!("has space"), json!("line\nbreak"), json!(too_long), json!(""), json!(7)] {
        let res = clone(bad.clone()).await;
        assert_eq!(res.status_code, 400, "{bad}");
        assert_eq!(body(&res)["code"], "INVALID_REF");
    }
    assert!(accounts.clones.borrow().is_empty());
    let valid = clone(json!("main")).await;
    assert_eq!(valid.status_code, 200, "{}", valid.body());
    assert_eq!(*accounts.clones.borrow(), [Some("main".to_owned())]);
    app.close().await.unwrap();
}
