//! Port of apps/daemon/src/agent-host/two-hosts.fixture.ts
//!
//! A stand-in agent host process for `two_hosts_test.rs` (host updates, spec 2026-11-01 P2.7): the real host (`start_agent_host`: store, index,
//! server, ingestion) with a scripted Claude adapter in place of the CLI. The generation, socket, token and foreign threads come from the
//! environment, exactly as the daemon passes them (`AGENT_HOST_ENV`).
//!
//! stdout, one JSON line each: `{ "ready": true }` once the gate is open, then `{ "call": kind, "threadId": … }` for every provider call the host
//! makes. stdin, one JSON line each: `{ "emit": RuntimeEvent }`, pushed onto the adapter's event stream as the provider's own.
//!
//! The binary `two_hosts_fixture` of this crate runs it.

use super::main::{StartAgentHostOptions, start_agent_host};
use super::orchestration::testing::{ScriptedAdapter, ScriptedAdapterOptions, create_scripted_adapter};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterFactory, AdapterLogger, AgentAdapter, LogDetail};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, RuntimeEvent};
use rt::{Promise, Result, json, process, readline};
use serde_json::{Value, json};
use std::rc::Rc;

/// The whole process, given `[appdir]`. Starts the runtime itself and never returns.
pub fn main(args: &[String]) -> ! {
    let Some(appdir) = args.first().cloned() else {
        process::stderr_write("usage: two_hosts_fixture <appdir>\n");
        process::exit(1)
    };
    rt::runtime::run(async move {
        if let Err(error) = run(appdir).await {
            process::stderr_write(format!("{error:?}\n"));
            process::exit(1);
        }
        std::future::pending::<()>().await;
    });
    process::exit(0)
}

fn report(line: &Value) {
    process::stdout_write(format!("{}\n", json::stringify(line)));
}

/// Reports a provider call once it answered.
fn reported<T: Clone + 'static>(kind: &'static str, thread_id: String, result: Promise<Result<T>>) -> Promise<Result<T>> {
    rt::spawn(async move {
        let result = result.await?;
        report(&json!({ "call": kind, "threadId": thread_id }));
        Ok(result)
    })
}

/// Only what is wrong, on stderr.
struct QuietLogger;
impl AdapterLogger for QuietLogger {
    fn debug(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn info(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, _detail: Option<LogDetail<'_>>) {
        process::stderr_write(format!("{message}\n"));
    }
    fn error(&self, message: &str, _detail: Option<LogDetail<'_>>) {
        process::stderr_write(format!("{message}\n"));
    }
}

fn reporting_adapter() -> Rc<ScriptedAdapter> {
    let adapter = create_scripted_adapter(ScriptedAdapterOptions { id: Some(AgentAdapterId::Claude), ..Default::default() });
    let scripted = adapter.original();
    adapter.overrides.start_session.set(Rc::new(move |input| {
        let thread_id = input.thread_id.clone();
        reported("startSession", thread_id, scripted.start_session(input))
    }));
    let scripted = adapter.original();
    adapter.overrides.send_turn.set(Rc::new(move |input| {
        let thread_id = input.thread_id.clone();
        reported("sendTurn", thread_id, scripted.send_turn(input))
    }));
    let scripted = adapter.original();
    adapter
        .overrides
        .stop_session
        .set(Rc::new(move |thread_id, options| reported("stopSession", thread_id.to_owned(), scripted.stop_session(thread_id, options))));
    adapter
}

async fn run(appdir: String) -> Result<()> {
    let adapter = reporting_adapter();
    let factory: AdapterFactory = {
        let adapter = adapter.clone();
        Rc::new(move |_| {
            let adapter = adapter.clone();
            Box::pin(async move { Ok(adapter as Rc<dyn AgentAdapter>) })
        })
    };
    let host = start_agent_host(StartAgentHostOptions {
        appdir: Some(appdir),
        env: Some(process::env()),
        logger: Some(Rc::new(QuietLogger)),
        adapter_factories: [(AgentAdapterId::Claude, factory)].into_iter().collect(),
        on_stopped: Some(Rc::new(|| process::exit(0))),
        ..Default::default()
    })
    .await?;
    host.ready.clone().await?;
    report(&json!({ "ready": true }));

    readline::create_interface(&process::stdin()).on_line(move |line| {
        let emitted = json::parse(line).and_then(|message| match message.get("emit") {
            Some(event) => json::from_ref::<RuntimeEvent>(event).map(Some),
            None => Ok(None),
        });
        match emitted {
            Ok(Some(event)) => adapter.emit(event),
            Ok(None) => {}
            // An uncaught error of a listener ends a Node process.
            Err(error) => {
                process::stderr_write(format!("{error:?}\n"));
                process::exit(1);
            }
        }
    });
    Ok(())
}
