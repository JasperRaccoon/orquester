//! puppeteer-core 24, as far as the daemon uses it: a client of the Chrome DevTools Protocol.
//!
//! - `puppeteer.launch`, `connect` and `defaultArgs` are [`launch`], [`connect`] and [`default_args`].
//! - [`Browser`], [`Page`], [`CDPSession`] and [`ConnectionTransport`] are traits, so that a test can bring its own (see
//!   [`testing`]); frames, requests and the rest are plain types. Compare objects (`a === b`) with [`same`].
//! - Every method that returns [`Async`] sends its command when it is called, awaited or not, and goes on when the promise
//!   is dropped. `promise.catch(() => undefined)` is `_ = promise.await`, `void promise` is `promise.detach()`.
//! - `x.on("event", f)` is `x.events().event.on(f)`; a session's events go by their name: `cdp.on("Page.screencastFrame", f)`.
//!   A subscription stays until its `off()`.
//! - Errors carry puppeteer's texts; tell their classes apart with `e.is::<TimeoutError>()`.
mod browser;
mod connection;
mod console_message;
mod dialog;
mod emulation;
mod errors;
mod events;
mod frame;
mod frame_manager;
mod http_request;
mod http_response;
mod isolated_world;
mod launcher;
mod lifecycle_watcher;
mod network_manager;
mod page;
mod process;
mod screenshot;
mod target;
mod target_manager;
pub mod testing;
mod transport;
mod util;
mod value;
mod worker;

pub use browser::{Browser, BrowserContext, BrowserEvents, DownloadBehavior, DownloadPolicy};
pub use connection::{CDPSession, CommandOptions, Connection};
pub use console_message::{ConsoleMessage, ConsoleMessageLocation};
pub use dialog::Dialog;
pub use errors::{ConnectionClosedError, ProtocolError, TargetCloseError, ThrownValue, TimeoutError};
pub use events::CDPSessionEvents;
pub use frame::{Frame, GoToOptions, WaitForOptions};
pub use http_request::{ContinueRequestOverrides, HTTPRequest, ResponseForRequest};
pub use http_response::HTTPResponse;
pub use launcher::{ConnectOptions, Headless, IgnoreDefaultArgs, LaunchOptions, connect, default_args, launch};
pub use lifecycle_watcher::PuppeteerLifeCycleEvent;
pub use page::{NewDocumentScriptEvaluation, Page, PageError, PageEvents, RequestEvent, Viewport};
pub use screenshot::{ImageFormat, ScreenshotClip, ScreenshotOptions};
pub use target::{Target, TargetType};
pub use target_manager::TargetFilterCallback;
pub use transport::{ConnectionTransport, NodeWebSocketTransport, OnClose, OnMessage, PipeTransport, TransportCallbacks};
pub use util::same;
pub use value::{JSHandle, JsValue};
pub use worker::WebWorker;

/// What an async method gives: a promise that already runs, and may be cloned.
pub type Async<T> = rt::Promise<rt::Result<T>>;

/// A method that threw before its first `await`.
pub(crate) fn fail<T: Clone>(e: rt::Error) -> Async<T> {
    rt::Promise::resolved(Err(e))
}
