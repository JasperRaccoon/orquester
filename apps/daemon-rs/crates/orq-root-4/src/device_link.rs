//! Port of apps/daemon/src/device-link.ts
use async_trait::async_trait;
use orq_api_5::api_pkg::{AccountLinkState, DeviceLink, DeviceLinkStatus};
use rt::events::Emitter;
use rt::date::{self, Date};
use rt::{LocalBoxFuture, Result, json};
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
        let conflict = || {
            let error = format!("a {} link is already in progress", self.opts.name);
            Ok(Err(DeviceLinkRefusal { code: DeviceLinkErrorCode::Conflict, error, status: None }))
        };
        if self.pending.borrow().is_some() {
            return conflict();
        }
        let prompt = match self.opts.auth.start().await? {
            Ok(prompt) => prompt,
            Err(res) => {
                let status = res.status.filter(|status| *status != 0);
                return Ok(Err(DeviceLinkRefusal { code: DeviceLinkErrorCode::Upstream, error: res.error, status }));
            }
        };
        // A start that raced another one lost: the first stays the pending link.
        if self.pending.borrow().is_some() {
            return conflict();
        }
        let expires_at_ms = date::now() as f64 + prompt.expires_in * 1000.0;
        let link = DeviceLink { url: prompt.url, user_code: prompt.user_code, expires_at: Date::new(expires_at_ms).to_iso_string()? };
        let pending = Rc::new(PendingLink {
            link: link.clone(),
            handle: prompt.handle,
            expires_at_ms,
            interval_ms: (prompt.interval_sec * 1000.0).max(POLL_INTERVAL_MS),
        });
        *self.pending.borrow_mut() = Some(pending.clone());
        // A fresh attempt supersedes the previous verdict.
        *self.last_error.borrow_mut() = None;
        self.changed();
        if let Some(me) = self.me.upgrade() {
            rt::spawn(async move { me.poll(&pending, prompt.expires_in).await }).detach();
        }
        Ok(Ok(link))
    }

    /// Abandon a pending link. Purely local: the device code expires on its own. Idempotent: nothing pending is a no-op.
    pub fn cancel(&self) -> DeviceLinkStatus {
        let pending = self.pending.borrow_mut().take();
        if pending.is_some() {
            self.changed();
        }
        self.status()
    }

    /// Watch a device-code grant to its verdict. Bounded by both the code's expiry and an attempt cap, so neither a frozen clock nor
    /// an endpoint stuck on `authorization_pending` can spin forever. Honors RFC 8628 `slow_down` by widening the interval.
    async fn poll(&self, attempt: &Rc<PendingLink<H>>, expires_in: f64) {
        let mut interval_ms = attempt.interval_ms;
        let max_attempts = (expires_in * 1000.0 / interval_ms).ceil() + 1.0;
        let mut i = 0.0;
        while i < max_attempts {
            i += 1.0;
            rt::time::sleep(interval_ms as i64).await;
            // Cancelled or superseded: this poll is stale.
            if !self.is_pending(attempt) {
                return;
            }
            if date::now() as f64 >= attempt.expires_at_ms {
                break;
            }
            match self.opts.auth.poll(&attempt.handle).await {
                Ok(DeviceAuthPoll::Wait { slow_down }) => {
                    if slow_down {
                        interval_ms += 5000.0; // RFC 8628 §3.5
                    }
                }
                Ok(DeviceAuthPoll::Ok { tokens }) => return self.complete(attempt, &tokens).await,
                Ok(DeviceAuthPoll::Error { error }) => {
                    return self.end(attempt, if error.is_empty() { "authorization failed" } else { &error });
                }
                // An unhandled rejection in TS, which would end the process.
                Err(error) => return self.end(attempt, error.message()),
            }
        }
        self.end(attempt, "device authorization expired");
    }

    async fn complete(&self, attempt: &Rc<PendingLink<H>>, tokens: &T) {
        if !self.is_pending(attempt) {
            return;
        }
        *self.pending.borrow_mut() = None;
        let imported = match (self.opts.credential)(tokens) {
            Ok(credential) => (self.opts.import_account)(json::stringify(&credential)).await,
            Err(error) => Err(error),
        };
        let last_error = imported.err().map(|error| {
            rt::console::error(&format!("{} device link: importing the linked account failed {error:?}", self.opts.name));
            error.message().to_owned()
        });
        *self.last_error.borrow_mut() = last_error;
        self.changed();
    }

    fn end(&self, attempt: &Rc<PendingLink<H>>, reason: &str) {
        if !self.is_pending(attempt) {
            return;
        }
        *self.pending.borrow_mut() = None;
        *self.last_error.borrow_mut() = Some(reason.to_owned());
        self.changed();
    }

    fn is_pending(&self, attempt: &Rc<PendingLink<H>>) -> bool {
        self.pending.borrow().as_ref().is_some_and(|pending| Rc::ptr_eq(pending, attempt))
    }

    fn changed(&self) {
        self.events.emit(&self.status());
    }
}

#[cfg(test)]
#[path = "device_link_test.rs"]
mod device_link_test;
