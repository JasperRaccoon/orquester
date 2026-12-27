//! What the daemon's `web-push` 3.6.7 does, written from the RFCs (8030, 8188, 8291, 8292), draft-ietf-webpush-encryption-04
//! for `aesgcm`, and from watching the package answer. The package is MPL-2.0: nothing here is from its source.
//!
//! ```ignore
//! let keys = generate_vapid_keys();
//! let options = RequestOptions { vapid_details: Some(VapidDetails::new("mailto:a@b.c", &keys.public_key, &keys.private_key)), ..Default::default() };
//! match send_notification(&subscription, payload, options).await {
//!     Ok(result) => result.status_code,
//!     Err(error) => error.downcast_ref::<WebPushError>().map_or(0, |e| e.status_code),
//! };
//! ```
mod details;
mod encrypt;
mod legacy_url;
mod proxy;
mod send;
#[cfg(test)]
mod tests;
mod vapid;

pub use details::{Payload, ProxyOptions, PushKeys, PushSubscription, Proxy, RequestDetails, RequestOptions, Urgency, generate_request_details, set_gcm_api_key};
pub use encrypt::{ContentEncoding, EncryptionResult, encrypt};
pub use send::{SendResult, WebPushError, mock_send_notification, send_notification};
pub use vapid::{VapidDetails, VapidKeys, clear_vapid_details, generate_vapid_keys, get_vapid_headers, set_vapid_details};

/// `supportedContentEncodings`.
pub mod supported_content_encodings {
    use super::ContentEncoding;
    /// The draft push services spoke before the RFC.
    pub const AES_GCM: ContentEncoding = ContentEncoding::AesGcm;
    /// RFC 8188; the default.
    pub const AES_128_GCM: ContentEncoding = ContentEncoding::Aes128Gcm;
}

/// `console.warn(text)`.
fn warn(text: &str) {
    #[cfg(test)]
    tests::SAID.with_borrow_mut(|s| s.push(text.into()));
    rt::process::stderr_write(format!("{text}\n"));
}
