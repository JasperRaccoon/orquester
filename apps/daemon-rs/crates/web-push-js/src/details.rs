//! From a subscription, a payload and the options to the request a push service wants.
use crate::{VapidDetails, encrypt, get_vapid_headers, legacy_url, vapid, warn};
use rt::http::{Agent, HttpHeaders};
use rt::{Error, Result, num};
use serde::{Deserialize, Serialize};

/// `PushSubscription`, as `subscription.toJSON()` gives it in a browser.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSubscription {
    #[serde(default)]
    pub endpoint: String,
    /// Not looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiration_time: Option<f64>,
    /// Needed only to send a payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<PushKeys>,
}
impl PushSubscription {
    /// `{ endpoint, keys: { p256dh, auth } }`.
    pub fn new(endpoint: impl Into<String>, p256dh: impl Into<String>, auth: impl Into<String>) -> Self {
        Self { endpoint: endpoint.into(), expiration_time: None, keys: Some(PushKeys { p256dh: p256dh.into(), auth: auth.into() }) }
    }
}
/// `subscription.keys`, in base64url.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushKeys {
    #[serde(default)]
    pub p256dh: String,
    #[serde(default)]
    pub auth: String,
}

/// `payload?: string | Buffer | null`. An empty text is no payload; empty bytes are one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Payload {
    #[default]
    None,
    Text(String),
    Bytes(Vec<u8>),
}
impl Payload {
    /// What is encrypted; `None` sends no body.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::None => None,
            Self::Text(t) => Some(t.as_bytes()).filter(|t| !t.is_empty()),
            Self::Bytes(b) => Some(b),
        }
    }
    /// The payload when it is text, as a mock of `sendNotification` reads it.
    pub fn as_str(&self) -> Option<&str> {
        if let Self::Text(t) = self { Some(t) } else { None }
    }
}
impl From<()> for Payload {
    fn from((): ()) -> Self {
        Self::None
    }
}
macro_rules! payload_from {
    ($($t:ty => $v:ident),*) => {$(impl From<$t> for Payload {
        fn from(v: $t) -> Self {
            Self::$v(v.into())
        }
    })*};
}
payload_from!(&str => Text, String => Text, &String => Text, Vec<u8> => Bytes, &[u8] => Bytes);
impl<T: Into<Payload>> From<Option<T>> for Payload {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::None, Into::into)
    }
}

/// `urgency`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Urgency {
    /// `"very-low"`.
    VeryLow,
    Low,
    /// The default.
    #[default]
    Normal,
    High,
}
impl Urgency {
    /// Its value in `Urgency`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VeryLow => "very-low",
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}
impl std::str::FromStr for Urgency {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        [Self::VeryLow, Self::Low, Self::Normal, Self::High].into_iter().find(|u| u.as_str() == s).ok_or_else(|| Error::new("Unsupported urgency specified."))
    }
}

/// `RequestOptions`: `None` is a key that is not there.
#[derive(Clone, Default)]
pub struct RequestOptions {
    /// `vapidDetails`; `None` is what [`crate::set_vapid_details`] left.
    pub vapid_details: Option<VapidDetails>,
    /// `vapidDetails: null`: none, whatever `set_vapid_details` left.
    pub no_vapid_details: bool,
    /// Milliseconds the connection may be idle; 0 is no limit.
    pub timeout: Option<i64>,
    /// `TTL`: seconds the push service keeps the message; four weeks by default.
    pub ttl: Option<f64>,
    /// More headers. One named exactly as an option that is given too is an error.
    pub headers: Option<HttpHeaders>,
    pub urgency: Option<Urgency>,
    /// A message replaces the one waiting under the same topic.
    pub topic: Option<String>,
    /// An `https` agent.
    pub agent: Option<Agent>,
}
impl RequestOptions {
    /// `Object.keys(options)`.
    fn has(&self, key: &str) -> bool {
        match key {
            "headers" => self.headers.is_some(),
            "vapidDetails" => self.vapid_details.is_some() || self.no_vapid_details,
            "TTL" => self.ttl.is_some(),
            "urgency" => self.urgency.is_some(),
            "topic" => self.topic.is_some(),
            "agent" => self.agent.is_some(),
            "timeout" => self.timeout.is_some(),
            _ => false,
        }
    }
}

/// `RequestDetails`. `TTL` and `Content-Length` are texts here, as they are sent.
#[derive(Clone)]
pub struct RequestDetails {
    /// `POST`.
    pub method: &'static str,
    pub headers: HttpHeaders,
    /// The encrypted payload.
    pub body: Option<Vec<u8>>,
    pub endpoint: String,
    pub agent: Option<Agent>,
    pub timeout: Option<i64>,
}

const DEFAULT_TTL: f64 = 2_419_200.0;
/// Google's old endpoint, which takes no VAPID header.
const GCM: &str = "https://android.googleapis.com/gcm/send";
const TOPIC_MAX: usize = 32;

/// `generateRequestDetails(subscription, payload, options)`: what [`crate::send_notification`] would send, encrypted and signed.
pub fn generate_request_details(subscription: &PushSubscription, payload: impl Into<Payload>, options: RequestOptions) -> Result<RequestDetails> {
    let payload = payload.into();
    let endpoint = subscription.endpoint.as_str();
    if endpoint.is_empty() {
        return Err(Error::new("You must pass in a subscription with at least an endpoint."));
    }
    let keys = subscription.keys.as_ref().filter(|k| !k.p256dh.is_empty() && !k.auth.is_empty());
    let message = match (payload.as_bytes(), keys) {
        (Some(_), None) => return Err(Error::new("To send a message with a payload, the subscription must have 'auth' and 'p256dh' keys.")),
        (Some(bytes), Some(keys)) => Some((bytes, keys)),
        (None, _) => None,
    };
    let extra = options.headers.clone().unwrap_or_default();
    let twice: Vec<&str> = extra.iter().map(|(k, _)| k).filter(|k| options.has(k)).collect();
    if !twice.is_empty() {
        let twice = twice.join(",");
        return Err(Error::new(format!("Duplicated headers defined [{twice}]. Please either define the header in thetop level options OR in the 'headers' key.")));
    }
    if options.ttl.is_some_and(|t| t < 0.0) {
        return Err(Error::new("TTL should be a number and should be at least 0"));
    }
    let topic = options.topic.as_deref().filter(|t| !t.is_empty());
    if let Some(topic) = topic {
        if !topic.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(Error::new("Unsupported characters set use the URL or filename-safe Base64 characters set"));
        }
        if topic.len() > TOPIC_MAX {
            return Err(Error::new("use maximum of 32 characters from the URL or filename-safe Base64 characters set"));
        }
    }
    let mut headers = HttpHeaders::new();
    headers.set("TTL", num::to_string(options.ttl.unwrap_or(DEFAULT_TTL)));
    headers.0.extend(extra.0);
    let body = match message {
        Some((bytes, keys)) => {
            let sealed = encrypt(&keys.p256dh, &keys.auth, bytes)?;
            headers.set("Content-Length", sealed.cipher_text.len().to_string());
            headers.set("Content-Type", "application/octet-stream").set("Content-Encoding", "aes128gcm");
            Some(sealed.cipher_text)
        }
        None => {
            headers.set("Content-Length", "0");
            None
        }
    };

    let vapid = options.vapid_details.or_else(|| if options.no_vapid_details { None } else { vapid::kept() });
    if endpoint.starts_with(GCM) {
        warn("Attempt to send push notification to GCM endpoint, but no GCM key is defined. Please use setGCMApiKey() or add 'gcmAPIKey' as an option.");
    } else if let Some(v) = vapid {
        let url = legacy_url::parse(endpoint)?;
        let text = |v: &Option<String>| v.clone().unwrap_or_else(|| "null".into());
        let audience = format!("{}//{}", text(&url.protocol), text(&url.host));
        for (name, value) in get_vapid_headers(&audience, &v.subject, &v.public_key, &v.private_key, None)?.0 {
            headers.set(name, value);
        }
    }
    headers.set("Urgency", options.urgency.unwrap_or_default().as_str());
    if let Some(topic) = topic {
        headers.set("Topic", topic);
    }
    Ok(RequestDetails { method: "POST", headers, body, endpoint: endpoint.into(), agent: options.agent, timeout: options.timeout.filter(|t| *t != 0) })
}
