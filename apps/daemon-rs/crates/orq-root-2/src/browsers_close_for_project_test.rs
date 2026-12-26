//! Port of apps/daemon/src/browsers-close-for-project.test.ts: the delete cascade (project, workspace and DELETE /api/fs) closes the
//! tabs of every project at or below the deleted path, under either spelling the route has, and nothing else. No Chromium launches.
use super::{BrowserManager, BrowserManagerOptions};
use rt::testing::{TempDir, temp_dir};
use std::rc::Rc;

async fn manager_with_tabs(projects: &[&str]) -> (Rc<BrowserManager>, TempDir) {
    let dir = temp_dir("orq-browsers-");
    let manager = BrowserManager::new(BrowserManagerOptions {
        index_file: dir.join("browsers.json"),
        profiles_dir: dir.join("profiles"),
        resolve_chromium: Rc::new(|| Some("/usr/bin/chromium".into())),
        remote_chrome: None,
    });
    for project in projects {
        manager.create(project, None).await.unwrap();
    }
    (manager, dir)
}

fn projects_of(manager: &BrowserManager) -> Vec<String> {
    let mut projects: Vec<_> = manager.list(None).into_iter().map(|tab| tab.project_path).collect();
    projects.sort();
    projects
}

/// closes the project's tabs and those of projects below it, not siblings sharing a prefix
#[rt::test]
async fn closes_tabs_at_and_below_the_project() {
    let (manager, _dir) = manager_with_tabs(&["/ws/acme/game", "/ws/acme/game/sub", "/ws/acme/game-2", "/ws/other/app"]).await;
    manager.close_for_project(&["/ws/acme/game"]).await.unwrap();
    assert_eq!(projects_of(&manager), ["/ws/acme/game-2", "/ws/other/app"]);
}

/// matches any of the spellings passed (raw join and realpath)
#[rt::test]
async fn matches_any_spelling_passed() {
    let (manager, _dir) = manager_with_tabs(&["/tmp/ws/acme/game", "/private/tmp/ws/acme/site", "/ws/keep"]).await;
    manager.close_for_project(&["/tmp/ws/acme", "/private/tmp/ws/acme"]).await.unwrap();
    assert_eq!(projects_of(&manager), ["/ws/keep"]);
}
