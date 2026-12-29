//! What the daemon's `web-push` 3.6.7 does, written from the RFCs (8030, 8188, 8291, 8292) and from
//! watching the package answer. The package is MPL-2.0: nothing here is from its source.
//!
//! ```ignore
//! let keys = generate_vapid_keys();
//! let options = RequestOptions { vapid_details: Some(VapidDetails::new("mailto:a@b.c", &keys.public_key, &keys.private_key)), ..Default::default() };
//! match send_notification(&subscription, payload, options).await {
//!     Ok(result) => result.status_code,
//!     Err(error) => error.downcast_ref::<WebPushError>().map_or(0, |e| e.status_code),
//! };
//! ```
//!
//! Not covered, because the daemon does not use it: the `proxy` option, GCM API keys, and the draft encoding `aesgcm`
//! (`contentEncoding` is always `aes128gcm`).
mod details;
mod encrypt;
mod legacy_url;
mod send;
#[cfg(test)]
mod tests;
mod vapid;

pub use details::{Payload, PushKeys, PushSubscription, RequestDetails, RequestOptions, Urgency, generate_request_details};
pub use encrypt::{EncryptionResult, encrypt};
pub use send::{SendResult, WebPushError, mock_send_notification, send_notification};
pub use vapid::{VapidDetails, VapidKeys, clear_vapid_details, generate_vapid_keys, get_vapid_headers, set_vapid_details};

/// `console.warn(text)`.
fn warn(text: &str) {
    #[cfg(test)]
    tests::SAID.with_borrow_mut(|s| s.push(text.into()));
    rt::process::stderr_write(format!("{text}\n"));
}
