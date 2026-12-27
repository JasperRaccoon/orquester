//! Port of apps/daemon/src/agent-host/boxes/connections.ts
//!
//! Agent host: one `BoxConnection` per box, over the box's local relay socket (`connect_box_relay(socket_path, { box_id })`,
//! `boxes/client/`; spec 2026-10-19 §8.5). A connection object stays valid across reconnects (the relay reconnects itself after a daemon
//! restart), so it is opened once per box and shared by every thread, probe and checkpoint that runs there.
//!
//! The connector is injected: production passes `connect_box_relay`, tests pass `local_box_connection()`.
use indexmap::IndexMap;
use orq_agent_host_orchestration_1::agent_host::boxes::errors::{BoxLaunchError, BoxLaunchErrorCode};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::abort::AbortSignal;
use rt::time::set_timeout;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// Opens the connection of one box: `(socket_path, box_id)`.
pub type BoxConnector = Rc<dyn Fn(&str, &str) -> LocalBoxFuture<'static, Result<Rc<dyn BoxConnection>>>>;

/// How long a launch waits for a box that is reconnecting before it fails with a clear message.
pub const BOX_CONNECT_DEADLINE_MS: i64 = 60_000;

/// [`wait_box_connected`]'s options.
#[derive(Clone, Default)]
pub struct WaitBoxConnectedOptions {
    /// Default [`BOX_CONNECT_DEADLINE_MS`].
    pub timeout_ms: Option<i64>,
    pub signal: Option<AbortSignal>,
}

/// Resolves once `connection` is connected; fails with a `BoxLaunchError` at the deadline or on abort.
pub async fn wait_box_connected(connection: &Rc<dyn BoxConnection>, options: WaitBoxConnectedOptions) -> Result<()> {
    if connection.connected() {
        return Ok(());
    }
    let not_connected = |message: &str| Error::from(BoxLaunchError::new(BoxLaunchErrorCode::BoxNotConnected, message));
    // The first outcome counts.
    let outcome: Deferred<Result<()>> = Deferred::new();
    let timer = set_timeout(options.timeout_ms.unwrap_or(BOX_CONNECT_DEADLINE_MS), {
        let (outcome, late) = (
            outcome.clone(),
            not_connected(
                "The project's box is not connected right now (it may be restarting or unreachable). Try again once its row in the sidebar shows it ready.",
            ),
        );
        move || {
            outcome.reject(late);
        }
    });
    let status = connection.on_status(Rc::new({
        let outcome = outcome.clone();
        move |connected| {
            if connected {
                outcome.resolve(Ok(()));
            }
        }
    }));
    let stopped = not_connected("Stopped waiting for the box to connect.");
    let aborts = options.signal.map(|signal| {
        if signal.aborted() {
            outcome.reject(stopped.clone());
        }
        let outcome = outcome.clone();
        let listener = signal.on_abort(move |_| {
            outcome.reject(stopped.clone());
        });
        (signal, listener)
    });
    if connection.connected() {
        outcome.resolve(Ok(()));
    }
    let result = outcome.promise().await;
    timer.clear();
    status.off();
    if let Some((signal, listener)) = aborts {
        signal.off(listener);
    }
    result
}

/// The host's box connections, by box id.
pub struct BoxConnectionPool {
    connector: Option<BoxConnector>,
    /// The entries share this map with their failure handlers, which remove them.
    entries: Rc<RefCell<IndexMap<String, Promise<Result<Rc<dyn BoxConnection>>>>>>,
}
impl BoxConnectionPool {
    /// `None`: every open fails with a clear message.
    pub fn new(connector: Option<BoxConnector>) -> Self {
        Self { connector, entries: Rc::default() }
    }
    /// The box's connection, opened on first use, connected (or a `BoxLaunchError`). Reads only `box_id` and `socket_path`.
    pub async fn get(&self, box_: &HostThreadBox, options: WaitBoxConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        let connection = self.open(box_).await?;
        wait_box_connected(&connection, options).await?;
        Ok(connection)
    }
    /// The connection, connected or not (a reattach waits for the link itself).
    pub fn open(&self, box_: &HostThreadBox) -> Promise<Result<Rc<dyn BoxConnection>>> {
        let unavailable = |message: String| Error::from(BoxLaunchError::new(BoxLaunchErrorCode::BoxUnavailable, message));
        let Some(connector) = self.connector.clone() else {
            return Promise::resolved(Err(unavailable(
                "This agent host cannot reach boxes yet. It picks that up when it restarts after the next Orquester update.".to_owned(),
            )));
        };
        if let Some(entry) = self.entries.borrow().get(&box_.box_id) {
            return entry.clone();
        }
        let (box_id, socket_path) = (box_.box_id.clone(), box_.socket_path.clone());
        let entry = rt::spawn(async move {
            // The entry is in the map before the connector runs.
            rt::promise::tick().await;
            let opened = connector(&socket_path, &box_id).await;
            opened.map_err(|error| unavailable(format!("Could not reach the project's box: {}", error.message())))
        });
        self.entries.borrow_mut().insert(box_.box_id.clone(), entry.clone());
        let (entries, box_id, opening) = (self.entries.clone(), box_.box_id.clone(), entry.clone());
        rt::spawn(async move {
            if opening.clone().await.is_err() {
                entries.borrow_mut().retain(|id, entry| *id != box_id || !entry.ptr_eq(&opening));
            }
        })
        .detach();
        entry
    }
    /// Already-opened connections, for the host's teardown.
    pub async fn opened(&self) -> Vec<Rc<dyn BoxConnection>> {
        let entries: Vec<_> = self.entries.borrow().values().cloned().collect();
        rt::promise::all_settled(entries).await.into_iter().filter_map(Result::ok).collect()
    }
}

#[cfg(test)]
#[path = "connections_test.rs"]
mod connections_test;
