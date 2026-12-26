//! Port of the `fs.ts` test of packages/config/src/index.test.ts
use super::{FsSandboxError, assert_inside_fs_root};
use rt::fs;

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
