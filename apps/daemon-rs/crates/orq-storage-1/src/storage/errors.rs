//! Port of apps/daemon/src/storage/errors.ts
use orq_api_5::api_pkg::StorageErrorCode;
use rt::ErrorClass;
use rt::json::Value;
use serde_json::Map;
use std::borrow::Cow;

/// A refusal the storage routes turn into `{ code, message }` with `status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageError {
    pub code: StorageErrorCode,
    pub message: String,
    pub status: u16,
}
impl StorageError {
    /// `new StorageError(code, message, status)`.
    pub fn new(code: StorageErrorCode, message: impl Into<String>, status: u16) -> Self {
        Self { code, message: message.into(), status }
    }
}
impl ErrorClass for StorageError {
    fn name(&self) -> Cow<'static, str> {
        "StorageError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// TS `storageErrors`: the refusals of the scan service, the tree query and the routes.
pub mod storage_errors {
    use super::{StorageError, StorageErrorCode as Code};

    /// 501: off Linux.
    pub fn unsupported() -> StorageError {
        StorageError::new(Code::StorageUnsupported, "Storage scans are only available on Linux hosts.", 501)
    }
    /// 501: no usable gdu.
    pub fn scanner_missing() -> StorageError {
        StorageError::new(
            Code::StorageScannerMissing,
            "The gdu scanner is not installed on the server (run the deploy, or `sudo bash deploy/install-gdu.sh`).",
            501,
        )
    }
    /// 404: `volume` is not listed.
    pub fn unknown_volume(volume: &str) -> StorageError {
        StorageError::new(Code::StorageUnknownVolume, format!("{volume} is not a scannable volume."), 404)
    }
    /// 409: `volume` is being scanned.
    pub fn running(volume: &str) -> StorageError {
        StorageError::new(Code::StorageScanRunning, format!("A scan of {volume} is already running."), 409)
    }
    /// 404: no saved scan of `volume`.
    pub fn no_scan(volume: &str) -> StorageError {
        StorageError::new(Code::StorageNoScan, format!("{volume} has not been scanned yet."), 404)
    }
    /// 404: `path` is not in the saved scan.
    pub fn path_not_found(path: &str) -> StorageError {
        StorageError::new(Code::StoragePathNotFound, format!("{path} is not in the saved scan."), 404)
    }
    /// 400: a malformed request.
    pub fn invalid(message: &str) -> StorageError {
        StorageError::new(Code::InvalidRequest, message, 400)
    }
    /// 400: the host refused.
    pub fn os(message: &str) -> StorageError {
        StorageError::new(Code::StorageError, message, 400)
    }
}

/// Decimal units, one decimal place: "401.2 GB".
pub fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{} {}", rt::num::to_fixed(value, usize::from(unit != 0)), UNITS[unit])
}
