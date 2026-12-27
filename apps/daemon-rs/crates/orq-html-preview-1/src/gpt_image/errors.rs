//! Port of apps/daemon/src/gpt-image/errors.ts
//!
//! GPT Image refusals (design `docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md` §11): each carries a code and a message written for the
//! agent and the user. Messages never carry a token, an account id or an upstream body beyond a short refusal text.
use rt::date::Date;
use rt::{Error, ErrorClass, Result, re};
use std::borrow::Cow;

rt::string_enum! {
    /// A [`GptImageError`]'s `code`.
    pub enum GptImageErrorCode {
        GptImageDisabled = "GPT_IMAGE_DISABLED",
        GptImageNoAccount = "GPT_IMAGE_NO_ACCOUNT",
        GptImageQuota = "GPT_IMAGE_QUOTA",
        GptImageFreePlan = "GPT_IMAGE_FREE_PLAN",
        GptImageNeedsSignIn = "GPT_IMAGE_NEEDS_SIGN_IN",
        GptImageRefused = "GPT_IMAGE_REFUSED",
        GptImageInvalid = "GPT_IMAGE_INVALID",
        GptImageUnavailable = "GPT_IMAGE_UNAVAILABLE",
        GptImageUnexpected = "GPT_IMAGE_UNEXPECTED",
        GptImageTimeout = "GPT_IMAGE_TIMEOUT",
        InvalidArgument = "INVALID_ARGUMENT",
        Cancelled = "CANCELLED",
    }
}

/// A GPT Image refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GptImageError {
    pub code: GptImageErrorCode,
    pub message: String,
}
impl GptImageError {
    /// `new GptImageError(code, message)`.
    pub fn new(code: GptImageErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for GptImageError {
    fn name(&self) -> Cow<'static, str> {
        "GptImageError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
}

/// Whether `error` is a [`GptImageError`].
pub fn is_gpt_image_error(error: &Error) -> bool {
    error.downcast_ref::<GptImageError>().is_some()
}

/// "This account's Codex limit is used up; it resets at <time>." (§11) `resets_at` is unix ms; a `RangeError` when it is no date.
pub fn quota_message(label: &str, resets_at: Option<i64>) -> Result<String> {
    let when = match resets_at {
        None => String::new(),
        Some(at) => format!("; it resets at {}", re!(r"\.\d{3}Z$").replace(&Date::from_ms(at).to_iso_string()?, "Z")),
    };
    Ok(format!("The Codex limit of {label} is used up{when}. Images count toward the account's Codex limits."))
}

pub const FREE_PLAN_MESSAGE: &str = "Image generation needs a paid ChatGPT plan (Plus or higher).";

/// The refusal for an account whose login is gone.
pub fn needs_sign_in_message(label: &str) -> String {
    format!("{label} needs signing in again in Settings → Accounts.")
}

pub const DISABLED_MESSAGE: &str = "GPT Image is off. Ask the owner to turn it on in Settings → Plugins.";
pub const NO_ACCOUNT_MESSAGE: &str =
    "There is no ChatGPT account that can make images. Connect a Codex account on a paid ChatGPT plan in Settings → Accounts.";
