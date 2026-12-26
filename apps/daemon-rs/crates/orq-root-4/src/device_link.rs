//! Port of apps/daemon/src/device-link.ts
use async_trait::async_trait;
use orq_api_5::api_pkg::{AccountLinkState, DeviceLink, DeviceLinkStatus};
use rt::events::Emitter;
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Floor for the poll interval, whatever the authorization server asks for.
const POLL_INTERVAL_MS: f64 = 3000.0;

/// A device-code prompt as the authorization server issued it.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceAuthPrompt<H> {
    pub url: String,
    pub user_code: String,
    /// Opaque polling handle, never shown to the user.
    pub handle: H,
    /// Server-mandated minimum seconds between polls (RFC 8628 `interval`).
    pub interval_sec: f64,
    /// Seconds.
    pub expires_in: f64,
}

/// TS `{ ok: false, error, status? }` of a [`DeviceAuth::start`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAuthStartError {
    pub error: String,
    /// The HTTP status, when the server answered.
    pub status: Option<u16>,
}

pub type DeviceAuthStart<H> = std::result::Result<DeviceAuthPrompt<H>, DeviceAuthStartError>;

/// What one poll said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceAuthPoll<T> {
    Wait {
        /// RFC 8628 `slow_down`: widen the interval.
        slow_down: bool,
    },
    Ok {
        tokens: T,
    },
    Error {
        error: String,
    },
}

/// One provider's device-code authorization and token-polling protocol. `Err` is where the TS promise rejects.
#[async_trait(?Send)]
pub trait DeviceAuth<H, T> {
    /// Asks for a code.
    async fn start(&self) -> Result<DeviceAuthStart<H>>;
    /// Asks once whether the user approved it.
    async fn poll(&self, handle: &H) -> Result<DeviceAuthPoll<T>>;
}

rt::string_enum! {
    /// Why a device link could not start.
    pub enum DeviceLinkErrorCode { Conflict = "conflict", Upstream = "upstream" }
}

/// TS `{ ok: false, code, error, status? }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceLinkRefusal {
    pub code: DeviceLinkErrorCode,
    pub error: String,
    pub status: Option<u16>,
}

pub type DeviceLinkStartResult = std::result::Result<DeviceLink, DeviceLinkRefusal>;

/// What [`DeviceLinkService::new`] takes.
pub struct DeviceLinkOptions<H, T> {
    /// The provider as the user knows it, for messages ("a Grok link…").
    pub name: String,
    pub auth: Rc<dyn DeviceAuth<H, T>>,
    /// The agent CLI's native credential file for a granted link.
    pub credential: Rc<dyn Fn(&T) -> Result<Value>>,
    /// Import a CLI-shaped credential blob as a managed account.
    pub import_account: Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>>,
}

struct PendingLink<H> {
    link: DeviceLink,
    handle: H,
    expires_at_ms: f64,
    interval_ms: f64,
}

/// A device-code account link (Settings → Accounts). The daemon drives the provider's device flow directly (the same endpoints
/// and client as the CLI's own device login) and on approval the tokens become a managed account. The pending session is
/// in-memory by design: it dies with the daemon, and the device code simply expires on the authorization server. Nothing it
/// exposes is a secret: the URL and user code are meant to be typed into a browser.
pub struct DeviceLinkService<H, T> {
    /// `"changed"`, with the new status, on every move.
    pub events: Emitter<DeviceLinkStatus>,
    /// For the background poll.
    me: Weak<Self>,
    opts: DeviceLinkOptions<H, T>,
    /// Compared by identity: an attempt that is no longer this one is stale.
    pending: RefCell<Option<Rc<PendingLink<H>>>>,
    last_error: RefCell<Option<String>>,
}

impl<H: 'static, T: 'static> DeviceLinkService<H, T> {
    /// Nothing pending.
    pub fn new(opts: DeviceLinkOptions<H, T>) -> Rc<Self> {
        Rc::new_cyclic(|me| Self { events: Emitter::new(), me: me.clone(), opts, pending: RefCell::default(), last_error: RefCell::default() })
    }

    /// The pending link, if any, and the last failure.
    pub fn status(&self) -> DeviceLinkStatus {
        let pending = self.pending.borrow();
        DeviceLinkStatus {
            state: if pending.is_some() { AccountLinkState::Linking } else { AccountLinkState::Idle },
            link: pending.as_ref().map(|pending| pending.link.clone()),
            last_error: self.last_error.borrow().clone(),
        }
    }

    /// Start a link. Nothing here waits on the user: a background poll watches for the verdict. `Err` only where the
    /// [`DeviceAuth::start`] fails.
    pub async fn start(&self) -> Result<DeviceLinkStartResult> {
        todo!()
    }

    /// Abandon a pending link. Purely local: the device code expires on its own. Idempotent: nothing pending is a no-op.
    pub fn cancel(&self) -> DeviceLinkStatus {
        todo!()
    }
}
