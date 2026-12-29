//! Port of the `fs.ts` test of packages/config/src/index.test.ts
use super::{FsSandboxError, assert_inside_fs_root, rename_target_taken};
use rt::fs;

/// renameTargetTaken: another hard link of the same file is taken in any spelling, the entry's own name in another spelling is free
#[rt::test]
async fn another_hard_link_of_the_file_is_taken_in_any_spelling() {
    let dir = rt::testing::temp_dir("orq-rename-");
    let source = dir.write("a.bin", "x");
    fs::link(&source, &dir.join("b.bin")).await.unwrap();
    let taken = async |name: &str| rename_target_taken(&source, &dir.join(name)).await.unwrap();
    assert!(taken("b.bin").await);
    assert!(!taken("A.BIN").await);
    let folds_case = fs::stat(&dir.join("B.BIN")).await.is_ok();
    assert_eq!(taken("B.BIN").await, folds_case);
    if !folds_case {
        fs::link(&source, &dir.join("A.BIN")).await.unwrap();
        assert!(taken("A.BIN").await, "listed as an entry of its own");
    }
}

/// assertInsideFsRoot allows in-root paths and rejects escapes
#[rt::test]
async fn assert_inside_fs_root_allows_in_root_paths_and_rejects_escapes() {
    let dir = rt::testing::temp_dir("orq-fs-");
    let root = fs::realpath(&dir).await.unwrap();
    let ws = format!("{root}/ws");
    fs::mkdir(&ws, Default::default()).await.unwrap();
    assert_eq!(assert_inside_fs_root(&root, &ws).await.unwrap(), ws);
    // A path that does not exist yet.
    assert_eq!(assert_inside_fs_root(&root, &format!("{ws}/new")).await.unwrap(), format!("{ws}/new"));
    fs::symlink("/etc", &format!("{root}/link")).await.unwrap();
    for outside in [format!("{root}/../escape"), "/etc".into(), format!("{root}/link/new/file")] {
        let error = assert_inside_fs_root(&root, &outside).await.unwrap_err();
        assert!(error.downcast_ref::<FsSandboxError>().is_some(), "{outside}: {error}");
        assert_eq!(error.message(), format!("Path is outside the sandbox: {outside}"));
    }
}
