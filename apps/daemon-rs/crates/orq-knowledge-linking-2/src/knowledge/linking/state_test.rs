//! Port of apps/daemon/src/knowledge/linking/state.test.ts
use super::*;
use rt::testing::temp_dir;

/// a state.json that cannot be put in place fails the save and leaves no temp file
#[rt::test]
async fn a_failed_save_leaves_no_temp_file() {
    let dir = temp_dir("kg-linking-state-");
    let file = path::join(&[dir.path(), "state.json"]);
    // A directory in its place: the write works, the rename does not.
    fs::mkdir(&file, MkdirOptions::RECURSIVE).await.unwrap();
    assert!(LinkingStateFile::new(file, None).save(&empty_knowledge_linking_state()).await.is_err());
    assert_eq!(fs::readdir(dir.path()).await.unwrap(), ["state.json"]);
}
