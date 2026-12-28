//! What `routes.test.ts` pins of this module alone, in short: `orq-root-7` ports that file whole, with the daemon's two servers.
use super::*;
use crate::secret_files::test_fakes::*;
use fastify::{FastifyOptions, Inject, InjectResponse};
use rt::console::Logger;
use std::cell::RefCell;

#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl Logger for Lines {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

fn app(h: &Harness) -> (Fastify, Rc<Lines>) {
    let (app, logs) = (Fastify::new(FastifyOptions::default()), Rc::new(Lines::default()));
    register_secret_files_routes(&app, SecretFilesRoutesDeps { service: h.service.clone(), logger: Some(logs.clone()) });
    (app, logs)
}

fn of_vault(fields: Value) -> Value {
    let mut request = json!({ "workspace": WS, "repoKey": REPO });
    rt::json::spread(request.as_object_mut().unwrap(), &fields);
    request
}
fn in_vault(request: Inject) -> Inject {
    request.query("workspace", WS).query("repoKey", REPO)
}

#[track_caller]
fn refused(response: &InjectResponse, status: i64, code: &str, message: &str) {
    assert_eq!((response.status_code, response.body()), (status, json!({ "code": code, "message": message }).to_string().as_str()));
}

/// setup, read and push answer the contract's shapes; without a principal the user is the version's author
#[rt::test]
async fn the_routes_answer_the_contracts_shapes() {
    let h = make_harness(HarnessOptions::default()).await;
    let a = h.clone("a", Default::default());
    h.fs.put(&format!("{a}/.env"), "KEY=one\n", Default::default());
    let (app, logs) = app(&h);
    let missing = app.inject(in_vault(Inject::get(secret_files_routes::VAULT))).await.unwrap();
    refused(&missing, 404, "VAULT_NOT_FOUND", "This repo has no secret files vault in this workspace.");

    let files = json!([{ "path": ".env", "source": { "projectPath": a } }]);
    let setup = app.inject(Inject::post(secret_files_routes::SETUP).payload(of_vault(json!({ "files": files })))).await.unwrap();
    assert_eq!(setup.status_code, 200, "{}", setup.body());
    assert_eq!(setup.json().unwrap()["vault"]["files"][0]["updatedBy"], json!({ "kind": "user", "projectName": "a" }));

    let push = Inject::post(secret_files_routes::PUSH).payload(of_vault(json!({ "projectPath": a })));
    refused(&app.inject(push).await.unwrap(), 409, "NOTHING_TO_PUSH", "No selected file differs from the vault in a.");
    assert_eq!(*logs.0.borrow(), Vec::<String>::new(), "a refusal is not logged");
    app.close().await.unwrap();
}

/// validation: a missing query, a repeated name, a body that is no object; a failure the service doesn't know is a fixed 500
#[rt::test]
async fn odd_requests_are_refused_and_an_unknown_failure_is_a_fixed_500() {
    let failing = |options: &mut crate::secret_files::service::SecretFilesServiceOptions| {
        options.list_projects = Rc::new(|| Box::pin(async { Err(rt::Error::new("boom SUPERSECRET_IN_ERROR")) }));
    };
    let h = make_harness(HarnessOptions { overrides: Some(Box::new(failing)), ..Default::default() }).await;
    let (app, logs) = app(&h);
    let workspace = "Invalid workspace name.";
    refused(&app.inject(secret_files_routes::VAULT).await.unwrap(), 400, "INVALID_REQUEST", workspace);
    let no_key = Inject::get(secret_files_routes::VAULT).query("workspace", WS);
    refused(&app.inject(no_key).await.unwrap(), 400, "INVALID_REQUEST", "The repo key is empty.");
    let twice = in_vault(Inject::get(secret_files_routes::VAULT)).query("workspace", WS);
    refused(&app.inject(twice).await.unwrap(), 400, "INVALID_REQUEST", workspace);
    refused(&app.inject(Inject::post(secret_files_routes::PUSH).payload(json!([1, 2]))).await.unwrap(), 400, "INVALID_REQUEST", workspace);
    refused(&app.inject(Inject::post(secret_files_routes::PUSH)).await.unwrap(), 400, "INVALID_REQUEST", workspace);

    let scan = app.inject(in_vault(Inject::get(secret_files_routes::CANDIDATES))).await.unwrap();
    refused(&scan, 500, "SECRET_FILES_ERROR", "The secret files operation failed.");
    assert_eq!(*logs.0.borrow(), ["secret-files: a request failed (Error)"]);
    app.close().await.unwrap();
}
