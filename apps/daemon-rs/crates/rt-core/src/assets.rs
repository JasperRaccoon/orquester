//! Non-code files the daemon ships (`apps/daemon-rs/assets`, mirroring `apps/daemon/src`).
//! Looked up in `ORQUESTER_DAEMON_ASSETS`, then `assets/` beside the binary or up to four
//! directories above it, then the source tree this binary was built from.
use crate::error::{Error, Result};
use std::path::PathBuf;
use std::sync::OnceLock;

pub fn root() -> &'static PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(dir) = std::env::var_os("ORQUESTER_DAEMON_ASSETS").filter(|v| !v.is_empty()) {
            return dir.into();
        }
        let exe = std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_default();
        exe.ancestors()
            .skip(1)
            .take(5)
            .map(|d| d.join("assets"))
            .find(|d| d.join(".orquester-daemon-assets").is_file())
            .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets")))
    })
}
/// The absolute path of `relative` (`desktops/assets/app-run.sh`).
pub fn path(relative: &str) -> String {
    root().join(relative).to_string_lossy().into_owned()
}
pub fn read(relative: &str) -> Result<Vec<u8>> {
    std::fs::read(root().join(relative)).map_err(|e| Error::from(e).with_prop("path", path(relative)))
}
pub fn read_to_string(relative: &str) -> Result<String> {
    Ok(String::from_utf8(read(relative)?)?)
}
