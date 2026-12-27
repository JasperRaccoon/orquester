//! What several TS tests of this group each declare for themselves.
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, LogDetail};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_agent_host_boxes_1::agent_host::boxes::BoxConnector;
use orq_agent_host_orchestration_1::agent_host::boxes::errors::BoxLaunchError;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, ModelSelection, RuntimeEvent};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxConnection};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use rt::fs::{MkdirOptions, sync};
use rt::json;
use serde::Serialize;
use serde_json::Value;
use std::rc::Rc;

/// `assert.match(text, pattern)`.
macro_rules! assert_matches_re {
    ($text:expr, $pattern:expr $(, $flags:expr)?) => {
        // A `match`, so what `$text` borrows from lives through the assertion.
        match $text {
            text => {
                let text: &str = text.as_ref();
                assert!(rt::re!($pattern $(, $flags)?).test(text), "{} does not match {text}", $pattern);
            }
        }
    };
}
pub(crate) use assert_matches_re;

/// The event's payload, as JSON.
pub fn payload(event: &RuntimeEvent) -> Value {
    json::to_value(event)["payload"].take()
}

/// `{ model }`.
pub fn model(model: &str) -> ModelSelection {
    ModelSelection { model: model.to_owned(), ..Default::default() }
}

/// `process.cwd()`.
pub fn cwd() -> String {
    rt::process::cwd().unwrap()
}

/// A logger that says nothing.
pub struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn info(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn warn(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn error(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
}

pub fn write_executable(path: &str, text: &str) {
    sync::write_file(path, text).unwrap();
    sync::chmod(path, 0o755).unwrap();
}

pub fn write_json(path: &str, value: &impl Serialize) {
    sync::write_file(path, json::stringify(value)).unwrap();
}

pub fn read_json(path: &str) -> Value {
    json::parse(&sync::read_file_to_string(path).unwrap()).unwrap()
}

pub fn mkdirs(path: &str) {
    sync::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}

/// A login shell (`<home>/sh`) that reports a PATH without this machine's own agent CLIs, and an empty `~/.local/bin`. The shell's path.
pub fn write_login_shell(home: &str) -> String {
    mkdirs(&rt::path::join(&[home, ".local", "bin"]));
    let shell = rt::path::join(&[home, "sh"]);
    write_executable(&shell, "#!/bin/sh\nprintf \"%s\" \"/usr/bin:/bin\"\n");
    shell
}

/// The thread's box field for a launch on `connection`.
pub fn launch_box(connection: &dyn BoxConnection) -> HostThreadBox {
    HostThreadBox {
        box_id: connection.box_id().to_owned(),
        socket_path: "/nonexistent/relay.sock".to_owned(),
        sys: (*connection.sys()).clone(),
        paths: connection.paths(),
        ..Default::default()
    }
}

/// `localBoxConnection({ sys: { home, shell: join(home, "sh"), agentPath } })`.
pub fn box_options(home: &str, agent_path: &str) -> LocalBoxConnectionOptions {
    let (home, shell, agent_path) = (home.to_owned(), rt::path::join(&[home, "sh"]), agent_path.to_owned());
    let sys = BoxSysInfoOverrides { home: Some(home), shell: Some(shell), agent_path: Some(agent_path), ..Default::default() };
    LocalBoxConnectionOptions { sys, ..Default::default() }
}
pub fn box_connection(home: &str) -> Rc<LocalBoxConnection> {
    local_box_connection(box_options(home, "/opt/orq-agent"))
}

/// `connector: () => connection`.
pub fn connector(connection: Rc<dyn BoxConnection>) -> Option<BoxConnector> {
    Some(Rc::new(move |_, _| {
        let connection = connection.clone();
        Box::pin(async move { Ok(connection) })
    }))
}

/// `{ accessToken, expiresAt }`.
pub fn grant(access_token: &str, expires_at: Option<i64>) -> AgentTokenGrant {
    AgentTokenGrant { access_token: access_token.to_owned(), expires_at, extra: None }
}

pub fn account(id: &str, path: &str) -> AccountHome {
    AccountHome { kind: AccountHomeKind::Account, account_id: Some(id.to_owned()), path: path.to_owned() }
}
pub fn system(path: &str) -> AccountHome {
    AccountHome { kind: AccountHomeKind::System, account_id: None, path: path.to_owned() }
}

/// `error instanceof BoxLaunchError`: the refusal's code and message.
#[track_caller]
pub fn launch_refusal<T>(outcome: rt::Result<T>) -> (&'static str, String) {
    let error = outcome.err().expect("the launch must be refused");
    let refused = error.downcast_ref::<BoxLaunchError>().unwrap_or_else(|| panic!("not a BoxLaunchError: {error:?}"));
    (refused.code.as_str(), refused.message.clone())
}

/// Every frame a replay peer received.
pub fn frames_of(log_path: &str) -> Vec<Value> {
    let text = sync::read_file_to_string(log_path).unwrap();
    text.split('\n').filter(|line| !line.is_empty()).map(|line| json::parse(line).unwrap()).collect()
}
/// `received.filter((frame) => frame.method !== undefined).map((frame) => frame.method)`.
pub fn methods_of(frames: &[Value]) -> Vec<&str> {
    frames.iter().filter_map(|frame| frame["method"].as_str()).collect()
}
