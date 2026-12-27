//! Port of apps/daemon/src/storage/volumes.ts
//!
//! The scannable volumes: real local filesystems from `/proc/self/mountinfo`, one per device. Under systemd's `ProtectSystem=strict` the
//! daemon's mount namespace shows `/etc`, `/usr`, `/var` and `/tmp` as separate bind mounts of the root device; collapsing by
//! `major:minor` into the shortest mount point folds them back into `/`, which gdu's `-x` (device-based) then scans in one go.
use indexmap::IndexMap;
use rt::{fs, str16};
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

/// mountinfo escapes space, tab, newline and backslash as `\ooo`.
fn unescape_mount_field(value: &str) -> String {
    rt::re!(r"\\([0-7]{3})", "g").replace_with(value, |m| {
        str16::from_char_code(&[u16::from_str_radix(m.str(1), 8).unwrap_or_default()])
    })
}

/// `/proc/<pid>/mountinfo` → one entry per well-formed line (others are skipped).
pub fn parse_mount_info(text: &str) -> Vec<MountEntry> {
    text.split('\n')
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let separator = fields.iter().skip(6).position(|field| *field == "-")? + 6;
            if fields.len() < separator + 3 {
                return None;
            }
            let device = fields[2];
            if !rt::re!(r"^\d+:\d+$").test(device) {
                return None;
            }
            Some(MountEntry {
                device: device.to_owned(),
                root: unescape_mount_field(fields[3]),
                mount_point: unescape_mount_field(fields[4]),
                fs_type: fields[separator + 1].to_owned(),
                source: unescape_mount_field(fields[separator + 2]),
            })
        })
        .collect()
}

fn inside_tree(path: &str, tree: &str) -> bool {
    path == tree || path.strip_prefix(tree).is_some_and(|rest| rest.starts_with('/'))
}

/// Which of two mounts of one device names the volume: the one showing the whole filesystem (root `/`) over a bind of a subdirectory,
/// then the shortest path.
fn preferred_mount(candidate: &MountEntry, current: &MountEntry) -> bool {
    let candidate_whole = candidate.root == "/";
    if candidate_whole != (current.root == "/") {
        return candidate_whole;
    }
    let lengths = str16::len(&candidate.mount_point).cmp(&str16::len(&current.mount_point));
    lengths.then_with(|| str16::compare(&candidate.mount_point, &current.mount_point)) == Ordering::Less
}

/// Real filesystems outside the excluded trees, one per device: the mount showing the whole filesystem over a bind of a subdirectory, then
/// the shortest path.
pub fn scannable_mounts(entries: &[MountEntry]) -> Vec<MountEntry> {
    let mut by_device: IndexMap<&str, &MountEntry> = IndexMap::new();
    for entry in entries {
        if !REAL_FILESYSTEMS.contains(&entry.fs_type.as_str())
            || !entry.mount_point.starts_with('/')
            || EXCLUDED_TREES.iter().any(|tree| inside_tree(&entry.mount_point, tree))
        {
            continue;
        }
        if by_device.get(entry.device.as_str()).is_none_or(|seen| preferred_mount(entry, seen)) {
            by_device.insert(&entry.device, entry);
        }
    }
    let mut mounts: Vec<MountEntry> = by_device.into_values().cloned().collect();
    mounts.sort_by(|a, b| compare_mount_points(&a.mount_point, &b.mount_point));
    mounts
}

/// The order of two mount points: `/` first, then by mount point.
pub fn compare_mount_points(a: &str, b: &str) -> Ordering {
    match (a, b) {
        _ if a == b => Ordering::Equal,
        ("/", _) => Ordering::Less,
        (_, "/") => Ordering::Greater,
        _ => str16::compare(a, b),
    }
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
    match fs::statfs(path).await {
        Ok(stats) => VolumeSpace {
            total_bytes: Some(stats.blocks.saturating_mul(stats.bsize)),
            used_bytes: Some(stats.blocks.saturating_sub(stats.bfree).saturating_mul(stats.bsize)),
            free_bytes: Some(stats.bavail.saturating_mul(stats.bsize)),
            inodes_used: (stats.files > 0).then(|| stats.files.saturating_sub(stats.ffree).max(0)),
        },
        Err(_) => VolumeSpace::default(),
    }
}

/// The host's scannable volumes with their statfs totals now (no scan summary). The mount table is `/proc/self/mountinfo` by default.
pub async fn list_volumes(mount_info_path: Option<&str>) -> Vec<VolumeInfo> {
    let Ok(text) = fs::read_file_to_string(mount_info_path.unwrap_or("/proc/self/mountinfo")).await else { return Vec::new() };
    let measured = scannable_mounts(&parse_mount_info(&text)).into_iter().map(|mount| async move {
        let space = volume_space(&mount.mount_point).await;
        VolumeInfo {
            id: mount.mount_point.clone(),
            mount_point: mount.mount_point,
            device: mount.source,
            fs_type: mount.fs_type,
            total_bytes: space.total_bytes,
            used_bytes: space.used_bytes,
            free_bytes: space.free_bytes,
        }
    });
    rt::promise::all_settled(measured).await
}

#[cfg(test)]
#[path = "volumes_test.rs"]
mod volumes_test;
