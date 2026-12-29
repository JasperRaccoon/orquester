//! Port of apps/daemon/src/zip.test.ts.
use super::*;
use crate::archive::list_archive_entries;
use rt::fs::sync;
use rt::process::{SpawnSyncOptions, exec_file_sync_bytes};
use rt::testing::temp_dir;

/// `${kind} zips a folder whose name looks like an argument, and nothing else`
#[rt::test]
async fn a_folder_whose_name_looks_like_an_argument_is_zipped_alone() {
    for kind in [ZipToolKind::Bsdtar, ZipToolKind::Zip, ZipToolKind::SevenZ] {
        if !on_path(kind.as_str()) {
            continue;
        }
        let dir = temp_dir("orq-zip-");
        sync::write_file(&dir.join("outside"), "not in the folder").unwrap();
        sync::write_file(&dir.join("list"), "outside\n").unwrap();
        for name in ["plain", "@types", "-Tlist", "pl*n"] {
            sync::mkdir(&dir.join(name), Default::default()).unwrap();
            sync::write_file(&path::join(&[dir.path(), name, "a.txt"]), "a").unwrap();
            let options = SpawnSyncOptions { cwd: Some(dir.path().to_owned()), ..Default::default() };
            let zip = dir.join("out.zip");
            sync::write_file(&zip, exec_file_sync_bytes(kind.as_str(), &zip_argv(kind, name), options).unwrap()).unwrap();
            let listed = list_archive_entries(&zip).await;
            let files: Vec<_> = listed.entries.iter().filter(|entry| !entry.dir).map(|entry| entry.name.as_str()).collect();
            assert_eq!(files, [format!("{name}/a.txt")], "{kind:?}: {:?}", listed.reason);
        }
    }
}
