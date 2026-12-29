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

/// bsdtar lists names as stored, also without a UTF-8 locale
#[rt::test]
async fn bsdtar_lists_names_as_stored() {
    if !on_path("bsdtar") || !on_path("tar") || !on_path("gzip") {
        return;
    }
    rt::env::set("LC_ALL", "C");
    let dir = temp_dir("orq-archive-");
    sync::write_file(&dir.join("é.txt"), "abc").unwrap();
    // (pax: names marked as UTF-8, which bsdtar converts to its locale.)
    let options = SpawnSyncOptions { cwd: Some(dir.path().to_owned()), ..Default::default() };
    exec_file_sync_bytes("tar", &["--format=pax", "-czf", "names.tgz", "é.txt"], options).unwrap();
    let listed = list_archive_entries(&dir.join("names.tgz")).await;
    let file = |name: &str| ArchiveEntry { name: name.into(), size: 3, dir: false };
    assert_eq!(listed.entries, [file("é.txt")], "{:?}", listed.reason);
    // The escapes of a machine without that locale.
    let line = r"-rw-r--r--  0 user group   3 Dec 29 10:10 d/\303\251 \\251.txt";
    assert_eq!(parse_archive_listing(ArchiveToolKind::Bsdtar, line), [file("d/é \\251.txt")]);
}
