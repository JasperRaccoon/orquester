//! Port of apps/daemon/src/agent-isolation/xdg-shadow.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};

struct Dirs {
    root: TempDir,
    real: String,
    shadow: String,
}

fn setup() -> Dirs {
    let root = temp_dir("xdg-shadow-");
    root.write("home/.config/opencode/opencode.json", "{}");
    root.write("home/.config/gh/hosts.yml", "github.com: {}\n");
    fs::sync::mkdir(&root.join("home/.config/git"), MkdirOptions::RECURSIVE).unwrap();
    root.write("home/.config/user-dirs.dirs", "x");
    Dirs { real: root.join("home/.config"), shadow: root.join("profile/xdg"), root }
}

impl Dirs {
    async fn build(&self, exclude: &[&str]) -> XdgShadowResult {
        build(&self.real, &self.shadow, exclude).await.unwrap()
    }
}

async fn build(real: &str, shadow: &str, exclude: &[&str]) -> Result<XdgShadowResult> {
    let exclude = exclude.iter().map(|name| name.to_string()).collect();
    build_xdg_config_shadow(&BuildXdgConfigShadowOptions { real_config_home: real.into(), shadow_dir: shadow.into(), exclude }).await
}

async fn sorted(dir: &str) -> Vec<String> {
    let mut names = fs::readdir(dir).await.unwrap();
    sort(&mut names);
    names
}

async fn snapshot(dir: &str) -> Vec<String> {
    let mut names = fs::readdir_recursive(dir).await.unwrap();
    sort(&mut names);
    names
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

/// links every real entry except the excluded ones, in a 0700 directory
#[rt::test]
async fn links_every_real_entry_except_the_excluded_ones() {
    let dirs = setup();
    let before = snapshot(&dirs.real).await;
    let result = dirs.build(&["opencode"]).await;
    assert_eq!(result, XdgShadowResult { linked: strings(&["gh", "git", "user-dirs.dirs"]), ..Default::default() });
    assert_eq!(sorted(&dirs.shadow).await, ["gh", "git", "user-dirs.dirs"]);
    for name in ["gh", "git", "user-dirs.dirs"] {
        assert_eq!(fs::readlink(&join(&[&dirs.shadow, name])).await.unwrap(), join(&[&dirs.real, name]));
    }
    assert_eq!(fs::read_file_to_string(&join(&[&dirs.shadow, "gh", "hosts.yml"])).await.unwrap(), "github.com: {}\n");
    assert_eq!(fs::stat(&dirs.shadow).await.unwrap().mode & 0o777, 0o700);
    assert_eq!(snapshot(&dirs.real).await, before, "the real directory is untouched");
}

/// is idempotent
#[rt::test]
async fn is_idempotent() {
    let dirs = setup();
    dirs.build(&["opencode"]).await;
    assert_eq!(dirs.build(&["opencode"]).await, XdgShadowResult::default());
}

/// refreshes: links new entries, removes stale and newly excluded links, retargets wrong ones
#[rt::test]
async fn refreshes_new_stale_excluded_and_wrong_links() {
    let dirs = setup();
    dirs.build(&["opencode"]).await;
    fs::rm(&join(&[&dirs.real, "user-dirs.dirs"]), Default::default()).await.unwrap();
    fs::mkdir(&join(&[&dirs.real, "nvim"]), MkdirOptions::new()).await.unwrap();
    fs::rm(&join(&[&dirs.shadow, "git"]), Default::default()).await.unwrap();
    fs::symlink(&dirs.root.join("somewhere-else"), &join(&[&dirs.shadow, "git"])).await.unwrap();
    let result = dirs.build(&["opencode", "gh"]).await;
    let expected = XdgShadowResult { linked: strings(&["git", "nvim"]), removed: strings(&["gh", "user-dirs.dirs"]), shadowed: vec![] };
    assert_eq!(result, expected);
    assert_eq!(sorted(&dirs.shadow).await, ["git", "nvim"]);
    assert_eq!(fs::readlink(&join(&[&dirs.shadow, "git"])).await.unwrap(), join(&[&dirs.real, "git"]));
}

/// leaves a real entry a tool created in the shadow alone
#[rt::test]
async fn leaves_a_real_entry_a_tool_created_alone() {
    let dirs = setup();
    dirs.root.write("profile/xdg/gh/config.yml", "mine");
    fs::mkdir(&join(&[&dirs.shadow, "newtool"]), MkdirOptions::new()).await.unwrap();
    let result = dirs.build(&["opencode"]).await;
    assert_eq!(result.shadowed, ["gh"]);
    assert!(fs::lstat(&join(&[&dirs.shadow, "gh"])).await.unwrap().is_directory());
    assert_eq!(fs::read_file_to_string(&join(&[&dirs.shadow, "gh", "config.yml"])).await.unwrap(), "mine");
    assert!(fs::lstat(&join(&[&dirs.shadow, "newtool"])).await.unwrap().is_directory());
}

/// builds an empty shadow when the real directory does not exist
#[rt::test]
async fn builds_an_empty_shadow_when_the_real_directory_does_not_exist() {
    let dirs = setup();
    let result = build(&dirs.root.join("nope"), &dirs.shadow, &["opencode"]).await.unwrap();
    assert_eq!(result, XdgShadowResult::default());
    assert_eq!(sorted(&dirs.shadow).await, Vec::<String>::new());
}

/// refuses a shadow inside the real directory, and relative paths
#[rt::test]
async fn refuses_a_shadow_inside_the_real_directory_and_relative_paths() {
    let dirs = setup();
    let inside = build(&dirs.real, &join(&[&dirs.real, "shadow"]), &["opencode"]).await.unwrap_err();
    assert!(inside.message().contains("must not overlap"));
    let same = build(&dirs.real, &dirs.real, &[]).await.unwrap_err();
    assert!(same.message().contains("must not overlap"));
    let relative = build("rel", &dirs.shadow, &[]).await.unwrap_err();
    assert!(relative.message().contains("absolute"));
    assert_eq!(sorted(&dirs.real).await, ["gh", "git", "opencode", "user-dirs.dirs"]);
}
