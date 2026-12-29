//! Odd requests and the log line of an unknown failure; `orq-root-7` ports `routes.test.ts` whole, with the daemon's two servers.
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

fn in_vault(request: Inject) -> Inject {
    request.query("workspace", WS).query("repoKey", REPO)
}

#[track_caller]
fn refused(response: &InjectResponse, status: i64, code: &str, message: &str) {
    assert_eq!((response.status_code, response.body()), (status, json!({ "code": code, "message": message }).to_string().as_str()));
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
