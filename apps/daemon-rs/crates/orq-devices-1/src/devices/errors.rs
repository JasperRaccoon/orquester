//! Port of apps/daemon/src/devices/errors.ts: device refusals, a code from `DEVICE_ERROR_CODES` (or a generic one), a message
//! written for whoever reads it (the owner in the panel, or an agent through its tool: then it names the next call) and the
//! HTTP status the routes answer with.
use orq_api_5::api_pkg::DeviceErrorCode;
use rt::json::{Map, Value};
use rt::{Error, ErrorClass};
use std::borrow::Cow;

rt::string_enum! {
    /// A device error code, or one of the generic ones.
    pub enum DeviceErrorCodeOrGeneric {
        DevicesDisabled = "DEVICES_DISABLED",
        DeviceNotLeased = "DEVICE_NOT_LEASED",
        DeviceLost = "DEVICE_LOST",
        DeviceControlledByUser = "DEVICE_CONTROLLED_BY_USER",
        DeviceCapacity = "DEVICE_CAPACITY",
        DeviceLeaseLimit = "DEVICE_LEASE_LIMIT",
        DeviceBusy = "DEVICE_BUSY",
        PlatformNotReady = "PLATFORM_NOT_READY",
        DeviceNotFound = "DEVICE_NOT_FOUND",
        HostNotFound = "HOST_NOT_FOUND",
        InvalidArgument = "INVALID_ARGUMENT",
        PermissionDenied = "PERMISSION_DENIED",
        Unavailable = "UNAVAILABLE",
        Cancelled = "CANCELLED",
        Internal = "INTERNAL",
    }
}
impl DeviceErrorCodeOrGeneric {
    /// The HTTP status the routes answer with.
    pub const fn status(self) -> u16 {
        match self {
            Self::DevicesDisabled => 409,
            Self::DeviceNotLeased => 404,
            Self::DeviceLost => 410,
            Self::DeviceControlledByUser => 409,
            Self::DeviceCapacity => 503,
            Self::DeviceLeaseLimit => 409,
            Self::DeviceBusy => 409,
            Self::PlatformNotReady => 409,
            Self::DeviceNotFound => 404,
            Self::HostNotFound => 404,
            Self::InvalidArgument => 400,
            Self::PermissionDenied => 403,
            Self::Unavailable => 503,
            Self::Cancelled => 499,
            Self::Internal => 500,
        }
    }
}
impl From<DeviceErrorCode> for DeviceErrorCodeOrGeneric {
    fn from(code: DeviceErrorCode) -> Self {
        match code {
            DeviceErrorCode::DevicesDisabled => Self::DevicesDisabled,
            DeviceErrorCode::DeviceNotLeased => Self::DeviceNotLeased,
            DeviceErrorCode::DeviceLost => Self::DeviceLost,
            DeviceErrorCode::DeviceControlledByUser => Self::DeviceControlledByUser,
            DeviceErrorCode::DeviceCapacity => Self::DeviceCapacity,
            DeviceErrorCode::DeviceLeaseLimit => Self::DeviceLeaseLimit,
            DeviceErrorCode::DeviceBusy => Self::DeviceBusy,
            DeviceErrorCode::PlatformNotReady => Self::PlatformNotReady,
            DeviceErrorCode::DeviceNotFound => Self::DeviceNotFound,
            DeviceErrorCode::HostNotFound => Self::HostNotFound,
        }
    }
}

/// A device operation's refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceError {
    pub code: DeviceErrorCodeOrGeneric,
    pub message: String,
}
impl DeviceError {
    pub fn new(code: impl Into<DeviceErrorCodeOrGeneric>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
    /// The HTTP status the routes answer with.
    pub const fn status(&self) -> u16 {
        self.code.status()
    }
}
impl ErrorClass for DeviceError {
    fn name(&self) -> Cow<'static, str> {
        "DeviceError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_string(), Value::from(self.status()))])
    }
}

/// `new DeviceError(code, message)` as an [`Error`].
pub fn refusal(code: impl Into<DeviceErrorCodeOrGeneric>, message: impl Into<String>) -> Error {
    DeviceError::new(code, message).into()
}
/// [`refusal`] as a result.
pub fn refuse<T>(code: DeviceErrorCodeOrGeneric, message: impl Into<String>) -> rt::Result<T> {
    Err(refusal(code, message))
}
pub fn invalid(message: impl Into<String>) -> Error {
    refusal(DeviceErrorCodeOrGeneric::InvalidArgument, message)
}
pub fn not_ready(message: impl Into<String>) -> Error {
    refusal(DeviceErrorCodeOrGeneric::PlatformNotReady, message)
}
pub fn unavailable(message: impl Into<String>) -> Error {
    refusal(DeviceErrorCodeOrGeneric::Unavailable, message)
}

/// `error instanceof DeviceError`; its fields: `error.downcast_ref::<DeviceError>()`.
pub fn is_device_error(error: &Error) -> bool {
    error.is::<DeviceError>()
}

const DEVICES_DISABLED_MESSAGE: &str = "Device simulators are off. Ask the owner to turn the plugin on in Settings → Plugins.";

/// The refusal while the plugin is off.
pub fn devices_disabled() -> DeviceError {
    DeviceError::new(DeviceErrorCodeOrGeneric::DevicesDisabled, DEVICES_DISABLED_MESSAGE)
}

/// The answer to a boot whose lease was released meanwhile.
pub fn released_while_booting() -> Error {
    refusal(DeviceErrorCodeOrGeneric::Cancelled, "The device was released before it finished starting.")
}
