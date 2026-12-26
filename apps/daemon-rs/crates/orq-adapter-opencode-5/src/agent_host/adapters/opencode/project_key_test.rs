//! Port of apps/daemon/src/agent-host/adapters/opencode/project-key.test.ts
//!
//! A shared OpenCode server cannot honor a thread-specific account home. The context the directory's other tests start from is here too.
use super::*;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock, IdGen, LogDetail};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, RuntimeMode};
use rt::Env;
use rt::abort::AbortSignal;
use rt::date::Date;
use std::sync::{Mutex as Lock, MutexGuard, PoisonError};

/// Held by a test whose adapter starts servers, so they run one at a time, as `node --test` runs a file's. The pool probes a free port and releases it
/// for the server to bind: parallel tests now and then draw the same one.
pub(super) fn one_at_a_time() -> MutexGuard<'static, ()> {
    static RUNNING: Lock<()> = Lock::new(());
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hands every warning to a test: its message and its detail as JSON.
pub(super) struct Warnings(pub Rc<dyn Fn(&str, Value)>);
impl AdapterLogger for Warnings {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        let detail = if let Some(LogDetail::Value(detail)) = detail { detail } else { Value::Null };
        (self.0)(message, detail);
    }
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}

struct Still;
impl Clock for Still {
    fn now(&self) -> Date {
        Date::from_ms(0)
    }
    fn now_iso(&self) -> String {
        "2026-09-21T00:00:00.000Z".to_owned()
    }
}

#[derive(Default)]
struct Counted(Cell<usize>);
impl IdGen for Counted {
    fn event_id(&self) -> String {
        self.message_id("evt")
    }
    fn message_id(&self, prefix: &str) -> String {
        self.0.set(self.0.get() + 1);
        format!("{prefix}-{}", self.0.get())
    }
    fn uuid(&self) -> String {
        self.message_id("uuid")
    }
}

/// A host whose `opencode` is `bin`, whose dirs are all `dir`, and whose every child gets `env`'s answer.
pub(super) fn context(dir: &str, bin: &str, env: impl Fn() -> Env + 'static, warn: Rc<dyn Fn(&str, Value)>, signal: AbortSignal) -> AdapterContext {
    let (attachment, attachments, tmp) = (dir.to_owned(), dir.to_owned(), dir.to_owned());
    let bin = bin.to_owned();
    AdapterContext {
        logger: Rc::new(Warnings(warn)),
        clock: Rc::new(Still),
        ids: Rc::new(Counted::default()),
        resolve_attachment_path: Rc::new(move |_, id| {
            let path = rt::path::join(&[&attachment, id]);
            Box::pin(async move { Ok(path) })
        }),
        attachments_dir: Rc::new(move |_| attachments.clone()),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        build_env: Rc::new(move |_| Ok(env())),
        resolve_bin: Rc::new(move |_| {
            let bin = bin.clone();
            Box::pin(async move { Ok(Some(bin)) })
        }),
        session_path: Rc::new(|| "/usr/bin".to_owned()),
        tmp_dir: Rc::new(move || tmp.clone()),
        leftover_work_path: None,
        signal,
        session_tools: None,
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    }
}

/// a non-system account home is REFUSED, never silently dropped
#[rt::test]
async fn a_non_system_account_home_is_refused() {
    // The server is shared by a project's threads and `OPENCODE_DATA` belongs to that one process, so a per-thread home is not expressible. Dropping
    // it would make an account selection look applied when it is not.
    let context = context("/tmp", "/usr/bin/opencode", Env::new, Rc::new(|_, _| {}), AbortSignal::never());
    let adapter = create_open_code_adapter(context).await.unwrap();
    let home = AccountHome { kind: AccountHomeKind::Account, account_id: Some("acc1".to_owned()), path: "/homes/acc1".to_owned() };
    let model = ModelSelection { model: "openrouter/x".to_owned(), ..Default::default() };
    let refused = adapter.start_session(StartSessionInput::new("t", "/repo", home, model, RuntimeMode::ApprovalRequired)).await.unwrap_err();
    assert!(refused.message().contains("cannot bind the 'account' account home"), "{refused:?}");
    // It refuses BEFORE spawning anything.
    assert_eq!(adapter.list_sessions(), []);
}
