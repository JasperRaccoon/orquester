//! Port of apps/daemon/src/boxes/agent-ssh/ssh-proxy-helper.mjs
//!
//! The ProxyCommand of every Orquester `orq-<name>` ssh alias (spec 2026-11-22 §4.3; protocol in `api_pkg/agent_ssh.rs`): connect to the daemon's
//! proxy socket, send one request line, read one answer line, then pipe stdin/stdout raw. On a refusal, print one line to stderr and exit 255 as ssh
//! does.
//!
//! TS runs the `.mjs` with the daemon's node; here it is the subcommand [`SSH_PROXY_HELPER_COMMAND`] of the daemon's own binary.

use orq_api_5::api_pkg::{SSH_PROXY_PROTOCOL_VERSION, SshProxyRequest};
use rt::events::Subscription;
use rt::net::{Socket, connect};
use rt::{Deferred, Error, json, process, stream};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The `orquester-daemon` subcommand that runs [`run_ssh_proxy_helper`]. TS's `SSH_PROXY_HELPER_PATH`.
pub const SSH_PROXY_HELPER_COMMAND: &str = "ssh-proxy-helper";

/// The most of an answer line read before it counts as unreadable.
const MAX_ANSWER_BYTES: usize = 8192;

const UNREADABLE_ANSWER: &str = "Orquester sent an unreadable answer.";
const NO_ANSWER: &str = "Orquester closed the connection before answering.";

/// One run of the helper.
struct Helper {
    alias: String,
    socket: Socket,
    answered: Cell<bool>,
    buffered: RefCell<Vec<u8>>,
    data: RefCell<Option<Subscription>>,
    /// Resolved with the exit code: TS's `process.exit`, so only the first one counts.
    exit: Deferred<i32>,
}
impl Helper {
    fn fail(&self, message: &str) {
        fail(&self.exit, &self.alias, message);
    }
    fn on_error(&self, error: &Error) {
        if self.answered.get() {
            self.exit.resolve(0);
            return;
        }
        let code = error.code();
        if let Some("ENOENT" | "ECONNREFUSED") = code {
            self.fail("Orquester is not running on this machine, so its ssh aliases are unavailable until it starts again.");
            return;
        }
        self.fail(&format!("could not reach Orquester ({}).", code.unwrap_or("error")));
    }
    fn on_data(&self, chunk: &[u8]) {
        self.buffered.borrow_mut().extend_from_slice(chunk);
        let mut line = self.buffered.take();
        let Some(newline) = line.iter().position(|byte| *byte == b'\n') else {
            if line.len() > MAX_ANSWER_BYTES {
                self.fail(UNREADABLE_ANSWER);
            }
            self.buffered.replace(line);
            return;
        };
        if let Some(data) = self.data.take() {
            data.off();
        }
        self.answered.set(true);
        let rest = line.split_off(newline + 1);
        line.truncate(newline);
        let Ok(response) = json::parse(&stream::text(&line)) else {
            self.fail(UNREADABLE_ANSWER);
            return;
        };
        if response.get("ok") != Some(&Value::Bool(true)) {
            let text = |key: &str| response.get(key).and_then(Value::as_str);
            let message = text("message").unwrap_or("Orquester refused the connection.");
            let fix = text("fix").map(|fix| format!(" {fix}")).unwrap_or_default();
            self.fail(&format!("{message}{fix}"));
            return;
        }
        let stdout = process::stdout();
        if !rest.is_empty() {
            stdout.write(rest);
        }
        process::stdin().pipe(self.socket.as_duplex());
        self.socket.pipe(&stdout);
    }
    fn on_end(&self) {
        if !self.answered.get() {
            self.fail(NO_ANSWER);
        }
    }
    fn on_close(&self) {
        self.on_end();
        let exit = self.exit.clone();
        process::stdout().end_cb(move |_| {
            exit.resolve(0);
        });
    }
}

/// Only the first failure prints: TS leaves the process there.
fn fail(exit: &Deferred<i32>, alias: &str, message: &str) {
    if exit.resolve(255) {
        process::stderr_write(format!("{alias}: {message}\n"));
    }
}

/// The helper's `main`. `args` are those after the subcommand: `<socket path> <alias> [<chat id>]`. Resolves to the exit code (0, or 255) once stdout
/// is flushed.
pub async fn run_ssh_proxy_helper(args: &[String]) -> i32 {
    let given = |index: usize| args.get(index).filter(|arg| !arg.is_empty());
    let exit = Deferred::new();
    let (Some(socket_path), Some(alias)) = (given(0), given(1)) else {
        let alias = args.get(1).map_or("orq", String::as_str);
        fail(&exit, alias, "usage: ssh-proxy-helper.mjs <socket> <alias> [<chat id>]");
        return exit.promise().await;
    };
    let request = SshProxyRequest { v: SSH_PROXY_PROTOCOL_VERSION, alias: alias.clone(), thread_id: given(2).cloned() };
    let socket = connect(socket_path);
    let helper = Rc::new(Helper {
        alias: alias.clone(),
        socket: socket.clone(),
        answered: Cell::default(),
        buffered: RefCell::default(),
        data: RefCell::default(),
        exit: exit.clone(),
    });
    let client = socket.clone();
    socket.on_connect(move || {
        client.write(format!("{}\n", json::stringify(&request)));
    });
    let this = helper.clone();
    socket.on_error(move |error| this.on_error(error));
    let this = helper.clone();
    let data = socket.on_data(move |chunk| this.on_data(chunk));
    helper.data.replace(Some(data));
    let this = helper.clone();
    socket.on_end(move || this.on_end());
    socket.on_close(move || helper.on_close());
    exit.promise().await
}
