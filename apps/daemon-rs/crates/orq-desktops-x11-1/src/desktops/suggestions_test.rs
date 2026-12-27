//! Port of apps/daemon/src/desktops/suggestions.test.ts
use super::*;
use DesktopEntrySource::{System, User};
use rt::fs::{MkdirOptions, sync};
use rt::testing::{TempDir, temp_dir};

fn suggestion(name: &str, command: &str, icon: Option<&str>, source: DesktopEntrySource) -> DesktopEntrySuggestion {
    DesktopEntrySuggestion { name: name.into(), command: command.into(), icon: icon.map(str::to_owned), source }
}
fn write_exe(project: &TempDir, rel: &str, text: &str) {
    sync::chmod(&project.write(rel, text), 0o755).unwrap();
}

/// Exec field codes are stripped, %% kept as %
#[test]
fn exec_field_codes_are_stripped() {
    assert_eq!(strip_field_codes("gimp-2.10 %U"), "gimp-2.10");
    assert_eq!(strip_field_codes("blender %f --flag %F"), "blender --flag");
    assert_eq!(strip_field_codes("app --name=%c --icon %i %k"), "app --name= --icon");
    assert_eq!(strip_field_codes("printf 100%% done"), "printf 100% done");
}

/// desktop entry: Name/Exec/Icon from [Desktop Entry] only
#[test]
fn only_the_desktop_entry_group_is_read() {
    let text = [
        "[Desktop Entry]",
        "Type=Application",
        "Name=GIMP",
        "Name[de]=GIMP-Bildbearbeitung",
        "Exec=gimp-2.10 %U",
        "Icon=gimp",
        "",
        "[Desktop Action new]",
        "Name=New Window",
        "Exec=gimp --new",
    ]
    .join("\n");
    assert_eq!(parse_desktop_entry(&text, System), Some(suggestion("GIMP", "gimp-2.10", Some("gimp"), System)));
}

/// desktop entry: NoDisplay, Hidden, Terminal, non-Application and incomplete entries are skipped
#[test]
fn hidden_terminal_and_incomplete_entries_are_skipped() {
    let base = "[Desktop Entry]\nType=Application\nName=X\nExec=x\n";
    let parse = |text: &str| parse_desktop_entry(text, User);
    assert!(parse(base).is_some());
    assert_eq!(parse(&format!("{base}NoDisplay=true\n")), None);
    assert_eq!(parse(&format!("{base}Hidden=true\n")), None);
    assert_eq!(parse(&format!("{base}Terminal=true\n")), None);
    assert_eq!(parse("[Desktop Entry]\nType=Link\nName=X\nExec=x\n"), None);
    assert_eq!(parse("[Desktop Entry]\nName=X\n"), None);
    assert!(parse(&format!("{base}Terminal=false\n")).is_some());
}

/// scan: a user file overrides (or hides) the system file of the same name
#[rt::test]
async fn a_user_file_overrides_the_system_file() {
    let root = temp_dir("orq-desktop-apps-");
    root.write("system/a.desktop", "[Desktop Entry]\nName=Zed\nExec=zed %F\n");
    root.write("system/b.desktop", "[Desktop Entry]\nName=Beta\nExec=beta\n");
    root.write("system/c.desktop", "[Desktop Entry]\nName=Gamma\nExec=gamma\n");
    root.write("system/notes.txt", "ignored");
    root.write("user/b.desktop", "[Desktop Entry]\nName=Beta Mine\nExec=beta --mine\n");
    root.write("user/c.desktop", "[Desktop Entry]\nName=Gamma\nExec=gamma\nHidden=true\n");
    let dirs = [("system", System), ("user", User), ("missing", User)].map(|(dir, source)| DesktopEntryDir { path: root.join(dir), source });
    assert_eq!(
        scan_desktop_entries(&dirs, &HostSuggestionsFs).await,
        [suggestion("Beta Mine", "beta --mine", None, User), suggestion("Zed", "zed", None, System)]
    );
}

/// project executables: root, bin/ and build/**/bin/ up to depth 4
#[rt::test]
async fn project_executables_up_to_depth_4() {
    let project = temp_dir("orq-desktop-exec-");
    let exe = |rel: &str| write_exe(&project, rel, "#!/bin/sh\n");
    exe("run.sh");
    project.write("README.md", "not executable");
    exe("bin/tool");
    exe("build/linux/editor-install/bin/jasperengine-editor");
    exe("build/bin/direct");
    exe("build/a/b/c/bin/too-deep");
    exe("build/linux/lib/not-in-bin");
    exe("src/bin/not-under-build");
    exe("build/.hidden/bin/hidden");
    sync::mkdir(&project.join("build/node_modules/x/bin"), MkdirOptions::RECURSIVE).unwrap();
    write_exe(&project, "build/node_modules/x/bin/nm", "");
    sync::symlink(&project.join("build/linux"), &project.join("build/zz-link")).unwrap();
    let mut found = find_project_executables(&project, &HostSuggestionsFs, None).await;
    found.sort();
    assert_eq!(found, ["bin/tool", "build/bin/direct", "build/linux/editor-install/bin/jasperengine-editor", "run.sh"]);
}

/// project executables are capped
#[rt::test]
async fn project_executables_are_capped() {
    let project = temp_dir("orq-desktop-cap-");
    for i in 0..60 {
        write_exe(&project, &format!("x{i:03}"), "");
    }
    assert_eq!(find_project_executables(&project, &HostSuggestionsFs, None).await.len(), 50);
}
