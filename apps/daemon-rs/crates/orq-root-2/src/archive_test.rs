//! Port of apps/daemon/src/archive.test.ts.
use super::*;
use rt::process::{SpawnSyncOptions, exec_file_sync_bytes};
use rt::testing::temp_dir;

/// a compressed tar lists the files in it, not the inner tar
#[rt::test]
async fn a_compressed_tar_lists_the_files_in_it() {
    if !on_path("tar") || !on_path("gzip") {
        return;
    }
    let dir = temp_dir("orq-archive-");
    sync::mkdir(&dir.join("pack"), Default::default()).unwrap();
    sync::write_file(&dir.join("pack/a file.txt"), "abc").unwrap();
    for name in ["pack.tgz", "pack.tar.gz"] {
        let options = SpawnSyncOptions { cwd: Some(dir.path().to_owned()), ..Default::default() };
        exec_file_sync_bytes("tar", &["-czf", name, "pack"], options).unwrap();
        let listed = list_archive_entries(&dir.join(name)).await;
        let expected =
            [ArchiveEntry { name: "pack/".into(), size: 0, dir: true }, ArchiveEntry { name: "pack/a file.txt".into(), size: 3, dir: false }];
        assert_eq!(listed.entries, expected, "{:?}", listed.reason);
    }
}
