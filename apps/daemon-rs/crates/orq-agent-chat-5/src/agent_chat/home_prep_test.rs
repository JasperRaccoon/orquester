//! Port of apps/daemon/src/agent-chat/home-prep.test.ts
//!
//! The write lands on the user's own credential-bearing `~/.claude.json`, so mode, symlinks and other keys must survive it.
use super::*;
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;

async fn written(file: &str) -> Value {
    json::parse(&fs::read_file_to_string(file).await.unwrap()).unwrap()
}

async fn write_with_mode(file: &str, value: &Value, mode: i64) {
    fs::write_file(file, json::stringify(value)).await.unwrap();
    fs::chmod(file, mode).await.unwrap();
}

/// "a malformed projects map is replaced rather than crashing the launch"
#[rt::test]
async fn a_malformed_projects_map_is_replaced_rather_than_crashing_the_launch() {
    let dir = temp_dir("orq-home-prep-");
    let file = dir.join(".claude.json");
    fs::write_file(&file, json::stringify(&json!({ "projects": "nonsense" }))).await.unwrap();
    assert!(mark_claude_project_trusted(&file, "/w/p", None).await);
    assert_eq!(written(&file).await["projects"]["/w/p"], json!({ "hasTrustDialogAccepted": true, "hasCompletedProjectOnboarding": true }));
}

/// "markClaudeProjectTrusted writes 0600 and survives an absent file"
#[rt::test]
async fn mark_claude_project_trusted_writes_0600_and_survives_an_absent_file() {
    let dir = temp_dir("orq-home-prep-");
    let file = dir.join(".claude.json");
    assert!(mark_claude_project_trusted(&file, "/w/p", None).await);
    let config = written(&file).await;
    assert_eq!(config["hasCompletedOnboarding"], json!(true));
    assert_eq!(config["projects"]["/w/p"], json!({ "hasTrustDialogAccepted": true, "hasCompletedProjectOnboarding": true }));
    // Explicitly asserted, not assumed: a mode on a write is inert for an existing file, which is why the write forces the mode itself.
    assert_eq!(fs::stat(&file).await.unwrap().mode & 0o777, 0o600);
    // Second call changes nothing.
    assert!(!mark_claude_project_trusted(&file, "/w/p", None).await);
}

/// "a pre-existing 0644 config is NARROWED to 0600, never left wide"
#[rt::test]
async fn a_pre_existing_0644_config_is_narrowed_to_0600_never_left_wide() {
    let dir = temp_dir("orq-home-prep-");
    let file = dir.join(".claude.json");
    let before = json!({
        "oauthAccount": { "id": "x" },
        "projects": {
            "/w/p": { "allowedTools": ["Bash"], "hasTrustDialogAccepted": false },
            "/other": { "hasTrustDialogAccepted": true },
            "/third": { "history": [1, 2] }
        }
    });
    write_with_mode(&file, &before, 0o644).await;
    assert!(mark_claude_project_trusted(&file, "/w/p", None).await);
    assert_eq!(fs::stat(&file).await.unwrap().mode & 0o777, 0o600);
    let config = written(&file).await;
    assert_eq!(config["oauthAccount"], json!({ "id": "x" }), "the credential block survives");
    let projects = &config["projects"];
    assert_eq!(projects["/w/p"]["allowedTools"], json!(["Bash"]));
    assert_eq!(projects["/w/p"]["hasTrustDialogAccepted"], json!(true));
    assert_eq!(projects["/other"]["hasTrustDialogAccepted"], json!(true));
    assert_eq!(projects["/third"]["history"], json!([1, 2]));
}

/// "a symlinked config is written THROUGH, never replaced by a regular file": users symlink agent configs into dotfiles repos; renaming onto
/// the link path would silently sever the setup.
#[rt::test]
async fn a_symlinked_config_is_written_through_never_replaced_by_a_regular_file() {
    let dir = temp_dir("orq-home-prep-");
    let (real, link) = (dir.join("real.json"), dir.join(".claude.json"));
    write_with_mode(&real, &json!({ "keep": true }), 0o600).await;
    fs::symlink(&real, &link).await.unwrap();
    assert!(mark_claude_project_trusted(&link, "/w/p", None).await);
    assert!(fs::lstat(&link).await.unwrap().is_symbolic_link(), "the link survives the write");
    let config = written(&real).await;
    assert_eq!(config["keep"], json!(true));
    assert_eq!(config["projects"]["/w/p"]["hasTrustDialogAccepted"], json!(true));
}

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl HomePrepLogger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

/// "an unwritable config never fails a launch"
#[rt::test]
async fn an_unwritable_config_never_fails_a_launch() {
    let warnings = Warnings::default();
    // No file there, and no room in the name for the temporary file's suffix: the write fails, the launch does not.
    let dir = temp_dir("orq-home-prep-");
    assert!(!mark_claude_project_trusted(&dir.join(&"c".repeat(250)), "/w/p", Some(&warnings)).await);
    assert_eq!(warnings.0.borrow().len(), 1);
}

/// "a config that does not parse or cannot be read is left as it is, and the warning quotes none of it"
#[rt::test]
async fn a_config_that_does_not_parse_or_cannot_be_read_is_left_as_it_is() {
    let warnings = Warnings::default();
    let dir = temp_dir("orq-home-prep-");
    let file = dir.join(".claude.json");
    for text in [r#"{"mcpServers":{"m":{"env":{"KEY":"s3cret"}}},}"#, r#"["s3cret"]"#] {
        fs::write_file(&file, text).await.unwrap();
        assert!(!mark_claude_project_trusted(&file, "/w/p", Some(&warnings)).await);
        assert_eq!(fs::read_file_to_string(&file).await.unwrap(), text);
    }
    // A directory where the file is expected: the read fails with something else than "no such file".
    assert!(!mark_claude_project_trusted(dir.path(), "/w/p", Some(&warnings)).await);
    assert_eq!(warnings.0.borrow().len(), 3);
    assert!(!warnings.0.borrow().join("\n").contains("s3cret"));
    // An empty file holds nothing to lose.
    fs::write_file(&file, "").await.unwrap();
    assert!(mark_claude_project_trusted(&file, "/w/p", Some(&warnings)).await);
}
