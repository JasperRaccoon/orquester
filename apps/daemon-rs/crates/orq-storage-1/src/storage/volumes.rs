//! Port of apps/daemon/src/storage/volumes.ts
//!
//! The scannable volumes: real local filesystems from `/proc/self/mountinfo`, one per device. Under systemd's `ProtectSystem=strict` the
//! daemon's mount namespace shows `/etc`, `/usr`, `/var` and `/tmp` as separate bind mounts of the root device; collapsing by
//! `major:minor` into the shortest mount point folds them back into `/`, which gdu's `-x` (device-based) then scans in one go.
use std::cmp::Ordering;

/// One line of mountinfo.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MountEntry {
    /// `major:minor`.
    pub device: String,
    /// The mounted directory of the source filesystem (`/` unless a bind of a subdir).
    pub root: String,
    pub mount_point: String,
    pub fs_type: String,
    pub source: String,
}

/// Block filesystems worth mapping; everything else (tmpfs, proc, overlay, nfs, vfat…) is skipped.
const REAL_FILESYSTEMS: [&str; 11] =
    ["ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "bcachefs", "jfs", "reiserfs", "nilfs2"];

/// Boot partitions, kernel/runtime trees, snap images and container layers.
const EXCLUDED_TREES: [&str; 8] = ["/boot", "/proc", "/sys", "/dev", "/run", "/snap", "/var/lib/docker", "/var/lib/containers"];

/// `/proc/<pid>/mountinfo` → one entry per well-formed line (others are skipped).
pub fn parse_mount_info(text: &str) -> Vec<MountEntry> {
    todo!()
}

/// Real filesystems outside the excluded trees, one per device: the mount showing the whole filesystem over a bind of a subdirectory, then
/// the shortest path.
pub fn scannable_mounts(entries: &[MountEntry]) -> Vec<MountEntry> {
    todo!()
}

/// The order of two mount points: `/` first, then by mount point.
pub fn compare_mount_points(a: &str, b: &str) -> Ordering {
    todo!()
}

/// `Omit<StorageVolume, "lastScan">`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeInfo {
    /// The mount point, used as `volume` in every request.
    pub id: String,
    pub mount_point: String,
    /// Mount source, e.g. "/dev/md2".
    pub device: String,
    pub fs_type: String,
    pub total_bytes: Option<i64>,
    pub used_bytes: Option<i64>,
    pub free_bytes: Option<i64>,
}

/// A volume's statfs; every field is `None` when it could not be measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeSpace {
    pub total_bytes: Option<i64>,
    pub used_bytes: Option<i64>,
    pub free_bytes: Option<i64>,
    /// Inodes in use (an estimate of how many entries a scan will export); `None` when unknown.
    pub inodes_used: Option<i64>,
}

/// statfs of `path`: used = blocks − free (as df), free = what an unprivileged user can still write.
pub async fn volume_space(path: &str) -> VolumeSpace {
    todo!()
}

/// The host's scannable volumes with their statfs totals now (no scan summary). The mount table is `/proc/self/mountinfo` by default.
pub async fn list_volumes(mount_info_path: Option<&str>) -> Vec<VolumeInfo> {
    todo!()
}
