//! Port of apps/daemon/src/project-list-routes.test.ts
//!
//! GET /api/workspaces/:workspace/projects fills repoKey/repoName/cloneUrl off each checkout's origin, and no credential in that origin
//! reaches the response. Inject only: nothing listens.
use crate::support::{LOCAL, body, call, config, resolved_split, server_with};
use orq_root_7::daemon_index::Services;
use rt::fs::sync;
use rt::json::Value;
use rt::testing::temp_dir;

/// project listings carry repoKey, repoName and a credential-free cloneUrl
#[rt::test]
async fn project_listings_carry_repo_key_repo_name_and_a_credential_free_clone_url() {
    let root = temp_dir("orquester-project-list-");
    let app = server_with(config(), resolved_split(&root), Services::default(), LOCAL);
    let checkout = |name: &str, git_config: &str| root.write(&format!("workspaces/acme/{name}/.git/config"), git_config);
    checkout("token-clone", "[remote \"origin\"]\n\turl = https://ghp_SECRETTOKEN@github.com/Acme/Engine.git\n");
    checkout("userpass-clone", "[remote \"origin\"]\n\turl = \"https://bob:hunter2@gitlab.example.com/Acme/Engine.git\"\n");
    checkout("ssh-clone", "[remote \"origin\"]\n\turl = git@github.com:Acme/Engine.git\n");
    checkout("local-only", "[core]\n\tbare = false\n");
    sync::mkdir(&root.join("workspaces/acme/plain-dir"), rt::fs::MkdirOptions::RECURSIVE).unwrap();

    let res = call(&app, "GET", "/api/workspaces/acme/projects").await;
    assert_eq!(res.status_code, 200);
    assert!(!rt::re!("SECRETTOKEN|ghp_|hunter2|bob:").test(res.body()), "{}", res.body());
    let projects = body(&res);
    let by_name = |name: &str| -> &Value { projects.as_array().unwrap().iter().find(|project| project["name"] == name).expect(name) };

    let token = by_name("token-clone");
    assert_eq!(token["repoId"], "github.com/Acme/Engine");
    assert_eq!(token["repoKey"], "github.com/acme/engine");
    assert_eq!(token["repoName"], "Acme/Engine");
    assert_eq!(token["cloneUrl"], "https://github.com/Acme/Engine.git");

    let userpass = by_name("userpass-clone");
    assert_eq!(userpass["repoKey"], "gitlab.example.com/acme/engine");
    assert_eq!(userpass["cloneUrl"], "https://gitlab.example.com/Acme/Engine.git");

    // Sibling clones over https and scp-like ssh share one key; the scp form is kept as is.
    let ssh = by_name("ssh-clone");
    assert_eq!(ssh["repoKey"], token["repoKey"]);
    assert_eq!(ssh["repoName"], "Acme/Engine");
    assert_eq!(ssh["cloneUrl"], "git@github.com:Acme/Engine.git");

    let local = by_name("local-only");
    assert_eq!(local["repoId"], sync::realpath(&root.join("workspaces/acme/local-only")).unwrap());
    for field in ["repoKey", "repoName", "cloneUrl"] {
        assert_eq!(local.get(field), None, "local-only has no {field}");
    }
    let plain = by_name("plain-dir");
    for field in ["repoId", "repoKey", "repoName", "cloneUrl"] {
        assert_eq!(plain.get(field), None, "plain-dir has no {field}");
    }
    app.close().await.unwrap();
}
