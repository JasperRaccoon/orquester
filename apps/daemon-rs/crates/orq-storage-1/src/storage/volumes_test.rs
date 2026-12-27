//! Port of apps/daemon/src/storage/volumes.test.ts
use super::*;
use rt::testing::temp_dir;

// A daemon's view under systemd ProtectSystem=strict + ProtectHome=true, with docker layers, a boot partition, a second disk (also
// bind-mounted by a subdir) whose mount point needs escaping.
const MOUNTINFO: &str = r"792 638 9:2 / / ro,relatime shared:648 master:1 - ext4 /dev/md2 rw
793 792 0:5 / /dev rw,nosuid,relatime shared:649 master:2 - devtmpfs udev rw,size=32383932k
795 793 0:27 / /dev/shm rw,nosuid,nodev shared:651 master:4 - tmpfs tmpfs rw,inode64
798 792 0:25 / /run rw,nosuid,nodev,noexec,relatime shared:655 master:5 - tmpfs tmpfs rw,size=6492816k
803 792 0:22 / /sys rw,nosuid,nodev,noexec,relatime shared:662 master:7 - sysfs sysfs rw
813 792 0:23 / /proc rw,relatime shared:673 master:13 - proc proc rw
816 792 9:1 / /boot ro,relatime shared:676 master:30 - ext3 /dev/md1 rw
817 816 259:2 / /boot/efi ro,relatime shared:677 master:48 - vfat /dev/nvme0n1p1 rw,fmask=0077
818 792 259:6 / /data ro,relatime shared:678 master:46 - ext4 /dev/nvme1n1p1 rw
819 792 0:46 / /var/lib/docker/rootfs/overlayfs/3960 rw,relatime shared:679 master:341 - overlay overlay rw,lowerdir=/a
821 792 9:2 /etc /etc rw,relatime shared:681 master:1 - ext4 /dev/md2 rw
822 792 0:25 /systemd/inaccessible/dir /home ro,nosuid,nodev,noexec,relatime shared:682 master:5 - tmpfs tmpfs rw
828 792 9:2 /tmp /tmp rw,relatime shared:684 master:1 - ext4 /dev/md2 rw
829 792 9:2 /usr /usr rw,relatime shared:685 master:1 - ext4 /dev/md2 rw
830 792 9:2 /var /var rw,relatime shared:686 master:1 - ext4 /dev/md2 rw
840 792 8:17 / /srv/backup\040disk rw,relatime shared:700 - xfs /dev/sdb1 rw
841 792 8:17 /sub /mnt/backup-sub rw,relatime shared:701 - xfs /dev/sdb1 rw
850 792 7:3 / /snap/core/123 ro,nodev,relatime shared:702 - squashfs /dev/loop3 ro
garbage line
";

/// bind mounts of one device collapse into its shortest mount point; virtual, boot and container mounts are dropped
#[test]
fn bind_mounts_of_one_device_collapse_into_its_shortest_mount_point() {
    let mounts = scannable_mounts(&parse_mount_info(MOUNTINFO));
    let mounts: Vec<_> = mounts.iter().map(|m| [&*m.mount_point, &*m.device, &*m.source, &*m.fs_type]).collect();
    assert_eq!(
        mounts,
        [["/", "9:2", "/dev/md2", "ext4"], ["/data", "259:6", "/dev/nvme1n1p1", "ext4"], ["/srv/backup disk", "8:17", "/dev/sdb1", "xfs"]]
    );
}

/// listVolumes reads the mount table it is given and answers null space for an unmeasurable mount
#[rt::test]
async fn list_volumes_reads_the_mount_table_it_is_given() {
    let dir = temp_dir("storage-volumes-");
    let escaped = dir.replace(' ', "\\040");
    let path = dir.write("mountinfo", format!("1 0 9:2 / / rw - ext4 /dev/md2 rw\n2 1 9:9 / {escaped}/missing rw - ext4 /dev/sdz rw"));
    let volumes = list_volumes(Some(&path)).await;
    assert_eq!(volumes.iter().map(|volume| volume.id.clone()).collect::<Vec<_>>(), ["/".to_owned(), format!("{dir}/missing")]);
    assert!(volumes[0].total_bytes.unwrap() > 0);
    assert!(volumes[0].used_bytes.unwrap() <= volumes[0].total_bytes.unwrap());
    assert_eq!([volumes[1].total_bytes, volumes[1].used_bytes, volumes[1].free_bytes], [None; 3]);
}
