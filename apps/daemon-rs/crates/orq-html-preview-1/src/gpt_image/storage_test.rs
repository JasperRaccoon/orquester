use super::*;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};

struct Workspace {
    _root: TempDir,
    fs_root: String,
    project: String,
    outside: String,
}
fn workspace() -> Workspace {
    let dir = temp_dir("orq-gpt-image-");
    let root = sync::realpath(&dir).unwrap();
    let fs_root = join(&[&root, "workspaces"]);
    let project = join(&[&fs_root, "ws", "app"]);
    sync::mkdir(&project, MkdirOptions::RECURSIVE).unwrap();
    let outside = join(&[&root, "outside"]);
    sync::mkdir(&outside, MkdirOptions::new()).unwrap();
    Workspace { _root: dir, fs_root, project, outside }
}
impl Workspace {
    fn save(&self, target: &str, prompt: &str, bytes: &str) -> impl Future<Output = Result<SavedIntoProject>> + use<> + 'static {
        save_into_project(SaveIntoProjectInput {
            fs_root: self.fs_root.clone(),
            project_path: self.project.clone(),
            target: target.to_owned(),
            prompt: prompt.to_owned(),
            bytes: bytes.to_owned().into(),
            ext: ".png".to_owned(),
        })
    }
}

const CHAT: GptImageSaveTo = GptImageSaveTo::Chat;

fn plan(save_as: Option<&str>, setting: &GptImageSaveTo, project_path: &str, in_box: bool) -> Result<PlannedSave> {
    planned_save(PlannedSaveInput { save_as, setting, project_path, in_box })
}
fn project_save(project_path: &str, target: &str) -> PlannedSave {
    PlannedSave::Project { project_path: project_path.into(), target: target.into() }
}

/// concurrent saves of one name never collide: each gets its own -vN file with its own bytes
#[rt::test]
async fn concurrent_saves_of_one_name_never_collide() {
    let w = workspace();
    let Ok(PlannedSave::Project { target, .. }) = plan(Some("public/icon.png"), &CHAT, &w.project, false) else { panic!("not a project save") };
    let saves = rt::promise::all((0..8).map(|index| w.save(&target, "an icon", &format!("image {index}")))).await.unwrap();
    let mut names: Vec<_> = saves.iter().map(|save| save.relative_path.as_str()).collect();
    names.sort();
    let expected = ["icon-v2", "icon-v3", "icon-v4", "icon-v5", "icon-v6", "icon-v7", "icon-v8", "icon"].map(|name| format!("public/{name}.png"));
    assert_eq!(names, expected);
    let contents: std::collections::HashSet<_> = saves.iter().map(|save| sync::read_file_to_string(&save.path).unwrap()).collect();
    assert_eq!(contents.len(), 8, "every file holds the bytes of the call that created it");
}

/// an existing file is never overwritten, nor a symlink at the name followed
#[rt::test]
async fn an_existing_file_is_never_overwritten_nor_a_symlink_at_the_name_followed() {
    let w = workspace();
    let public = join(&[&w.project, "public"]);
    sync::mkdir(&public, MkdirOptions::new()).unwrap();
    sync::write_file(&join(&[&public, "icon.png"]), "keep me").unwrap();
    sync::symlink(&join(&[&w.outside, "victim.png"]), &join(&[&public, "icon-v2.png"])).unwrap();
    let saved = w.save("public/icon.png", "x", "new").await.unwrap();
    assert_eq!(saved.relative_path, "public/icon-v3.png");
    assert_eq!(sync::read_file_to_string(&join(&[&public, "icon.png"])).unwrap(), "keep me");
    assert!(sync::readdir(&w.outside).unwrap().is_empty(), "nothing was written through the symlink");
}

/// save_as outside the project is refused before anything is generated
#[test]
fn save_as_outside_the_project_is_refused_before_anything_is_generated() {
    let project = "/w/ws/app";
    for save_as in ["../other/x.png", "/etc/x.png", "assets/../../x.png", "/w/ws/other/x.png"] {
        let error = plan(Some(save_as), &CHAT, project, false).unwrap_err();
        assert!(error.downcast_ref::<GptImageError>().is_some_and(|error| error.code == GptImageErrorCode::InvalidArgument), "{save_as}");
    }
    // Two dots only begin the folder's name here.
    assert_eq!(plan(Some("..drafts/x.png"), &CHAT, project, false).unwrap(), project_save(project, "..drafts/x.png"));
    // An absolute path inside the project is the same as its relative spelling.
    assert_eq!(plan(Some("/w/ws/app/assets/"), &CHAT, project, false).unwrap(), project_save(project, "assets/"));
}

/// a folder that leads outside the project after realpath is refused and nothing is written there
#[rt::test]
async fn a_folder_that_leads_outside_the_project_is_refused_and_nothing_is_written_there() {
    let w = workspace();
    sync::symlink(&w.outside, &join(&[&w.project, "escape"])).unwrap();
    let error = w.save("escape/sub/", "a cat", "x").await.unwrap_err();
    assert!(error.is::<GptImageError>() && error.message().contains("outside"), "{error:?}");
    assert!(sync::readdir(&w.outside).unwrap().is_empty(), "no folder or file was created outside");
}

/// a folder target is named from the prompt; the image's own extension wins
#[rt::test]
async fn a_folder_target_is_named_from_the_prompt_and_the_images_own_extension_wins() {
    let w = workspace();
    let folder = w.save("assets/generated/", "A dog in snow — très mignon, 4K!", "x").await.unwrap();
    assert_eq!(folder.relative_path, "assets/generated/a-dog-in-snow-tres-mignon-4k.png");
    assert_eq!(w.save("icon.jpg", "x", "x").await.unwrap().relative_path, "icon.png");
    let prompt = "猫 ".repeat(5) + "an extraordinarily detailed watercolor painting of mountains";
    let long = w.save("./", &prompt, "x").await.unwrap().relative_path;
    assert!(re!(r"^[a-z0-9-]{1,40}\.png$").test(&long), "{long}");
}

/// save_as keeps what follows a dot that starts no image extension
#[rt::test]
async fn save_as_keeps_what_follows_a_dot_that_starts_no_image_extension() {
    let w = workspace();
    for (target, saved) in [
        ("assets/release-2.0", "assets/release-2.0.png"),
        ("assets/release-2.1", "assets/release-2.1.png"),
        ("assets/photo.v2.JPEG", "assets/photo.v2.png"),
    ] {
        assert_eq!(w.save(target, "x", "x").await.unwrap().relative_path, saved);
    }
}

/// no project, or a box chat: the image stays with the chat and the reason says why
#[test]
fn no_project_or_a_box_chat_keeps_the_image_with_the_chat_and_says_why() {
    let project = GptImageSaveTo::Project { folder: "assets/generated".into() };
    let reason = |planned: Result<PlannedSave>| match planned.unwrap() {
        PlannedSave::Chat { reason } => reason,
        other => panic!("{other:?}"),
    };
    assert_eq!(reason(plan(None, &CHAT, "/w/ws/app", false)), None);
    assert!(reason(plan(Some("a.png"), &CHAT, "", false)).unwrap().contains("no project"));
    assert!(reason(plan(None, &project, "/w/ws/app", true)).unwrap().contains("box"));
    assert_eq!(plan(None, &project, "/w/ws/app", false).unwrap(), project_save("/w/ws/app", "assets/generated/"));
}
