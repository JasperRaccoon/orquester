//! Port of apps/daemon/src/boxes/remote/fs/paths.ts
//!
//! Host path ⇄ box path for the file features of box projects (spec §8.6, §8.7).
//!
//! Every path that enters or leaves a file route is a host path (POSIX, absolute): the UI, the session records and every path-keyed
//! store know only those. A box on Linux or macOS uses the very same paths; a Windows box puts them under a drive prefix
//! (`host_to_box_path`). This module is the one place that converts, compares and splits box paths, so the Windows rules
//! (backslashes, case-insensitive comparison, a drive prefix) live here and nowhere else.
use orq_api_5::api_pkg::{BoxPathMap, box_to_host_path, host_to_box_path};
use rt::path::{posix, win32};
use rt::{Error, Result};

/// The path module of a box's paths: `path.win32` or `path.posix`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxPathApi {
    Posix,
    Win32,
}
impl BoxPathApi {
    /// `path.sep`.
    pub fn sep(self) -> char {
        match self {
            Self::Posix => rt::path::SEP,
            Self::Win32 => win32::SEP,
        }
    }
    /// `path.join(...parts)`.
    pub fn join(self, parts: &[&str]) -> String {
        match self {
            Self::Posix => posix::join(parts),
            Self::Win32 => win32::join(parts),
        }
    }
    /// `path.relative(from, to)`.
    pub fn relative(self, from: &str, to: &str) -> String {
        match self {
            Self::Posix => posix::relative(from, to),
            Self::Win32 => win32::relative(from, to),
        }
    }
    /// `path.isAbsolute(path)`.
    pub fn is_absolute(self, path: &str) -> bool {
        match self {
            Self::Posix => posix::is_absolute(path),
            Self::Win32 => win32::is_absolute(path),
        }
    }
    /// `path.dirname(path)`.
    pub fn dirname(self, path: &str) -> String {
        match self {
            Self::Posix => posix::dirname(path),
            Self::Win32 => win32::dirname(path),
        }
    }
    /// `path.basename(path)`.
    pub fn basename(self, path: &str) -> String {
        match self {
            Self::Posix => posix::basename(path),
            Self::Win32 => win32::basename(path),
        }
    }
}

/// The paths of one box.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxPaths {
    pub map: BoxPathMap,
    /// `Win32` on a Windows box, `Posix` everywhere else.
    pub api: BoxPathApi,
}
impl BoxPaths {
    /// The paths of a box with that map.
    pub fn new(map: BoxPathMap) -> Self {
        let api = if matches!(map, BoxPathMap::WindowsPrefix { .. }) { BoxPathApi::Win32 } else { BoxPathApi::Posix };
        Self { map, api }
    }

    /// The box path of an absolute host path (normalized first: `..` and `//` never reach the box). Fails on a relative one.
    pub fn to_box(&self, host_path: &str) -> Result<String> {
        if !posix::is_absolute(host_path) {
            return Err(Error::new(format!("Not an absolute host path: {host_path}")));
        }
        host_to_box_path(&self.map, &posix::resolve(&[host_path]))
    }

    /// The host path of a box path, or `None` when the box path is outside the mapping.
    pub fn to_host(&self, box_path: &str) -> Option<String> {
        let host = match self.api {
            BoxPathApi::Win32 => box_to_host_path(&self.map, &win32::normalize(box_path)),
            BoxPathApi::Posix => box_to_host_path(&self.map, box_path),
        };
        host.map(|host| posix::normalize(&host))
    }

    /// The segments of `child` below `root` (both box paths), empty for the root itself, or `None` when `child` is not inside
    /// `root`. Windows paths compare case-insensitively, as the file system does.
    pub fn segments_inside(&self, root: &str, child: &str) -> Option<Vec<String>> {
        let sep = self.api.sep();
        let relative = self.api.relative(root, child);
        if relative.is_empty() {
            return Some(Vec::new());
        }
        if relative == ".." || relative.starts_with(&format!("..{sep}")) || self.api.is_absolute(&relative) {
            return None;
        }
        Some(relative.split(sep).filter(|segment| !segment.is_empty()).map(str::to_owned).collect())
    }

    /// Box path joined from a box directory and plain segments.
    pub fn join(&self, box_dir: &str, segments: &[impl AsRef<str>]) -> String {
        let mut parts = vec![box_dir];
        parts.extend(segments.iter().map(AsRef::as_ref));
        self.api.join(&parts)
    }

    /// The box directory holding `box_path`.
    pub fn dirname(&self, box_path: &str) -> String {
        self.api.dirname(box_path)
    }
}

/// Host path of `segments` below the host directory `host_root`.
pub fn host_join(host_root: &str, segments: &[impl AsRef<str>]) -> String {
    if segments.is_empty() {
        return host_root.to_owned();
    }
    let mut parts = vec![host_root];
    parts.extend(segments.iter().map(AsRef::as_ref));
    posix::join(&parts)
}
