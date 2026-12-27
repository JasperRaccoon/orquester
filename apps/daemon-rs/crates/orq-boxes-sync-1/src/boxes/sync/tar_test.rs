//! Port of apps/daemon/src/boxes/sync/tar.test.ts
use super::*;
use rt::Deferred;
use rt::process::{SpawnOptions, Stdio, spawn};
use rt::stream::{Readable, pipeline};

/// packTar writes an archive tar extracts: long and non-ASCII names, modes, mtimes; a vanished file is left out
#[rt::test]
async fn pack_tar_writes_an_archive_tar_extracts() {
    let base = rt::testing::temp_dir("orq-tar-");
    let long = format!("{}/{}/{}.md", "d".repeat(60), "e".repeat(60), "f".repeat(80));
    let files = [
        ("a.txt", "A".to_owned(), None),
        (long.as_str(), "long".to_owned(), None),
        ("skills/café/SKILL.md", "unicode".to_owned(), None),
        ("bin/run.sh", "#!/bin/sh\n".to_owned(), Some(0o755)),
        ("empty", String::new(), None),
        ("big.bin", "z".repeat(700_000), None),
    ];
    let mut entries = Vec::new();
    for (index, (name, content, mode)) in files.iter().enumerate() {
        let source = base.write(&format!("src/f{index}"), content);
        if let Some(mode) = mode {
            rt::fs::chmod(&source, *mode).await.unwrap();
        }
        entries.push(TarFileEntry { name: (*name).to_owned(), source, mode: mode.unwrap_or(0o644) });
    }
    entries.push(TarFileEntry { name: "gone.txt".into(), source: base.join("src/missing"), mode: 0o644 });
    let written: Rc<RefCell<IndexMap<String, i64>>> = Rc::default();
    let out = base.join("out");
    rt::fs::mkdir(&out, Default::default()).await.unwrap();
    let stdio = [Stdio::Pipe, Stdio::Ignore, Stdio::Pipe].into();
    let tar = spawn("tar", &["-xf", "-", "-C", &out], SpawnOptions { stdio, ..Default::default() }).unwrap();
    let stderr: Rc<RefCell<String>> = Rc::default();
    let said = stderr.clone();
    tar.stderr().on_text(move |text| said.borrow_mut().push_str(text));
    let exited = Deferred::new();
    let ended = exited.clone();
    tar.on_exit(move |code, _| {
        ended.resolve(code);
    });
    pipeline(&[&Readable::from_stream(pack_tar(entries, written.clone(), None)), &tar.stdin()]).await.unwrap();
    assert_eq!(exited.promise().await, Some(0), "{}", stderr.borrow());
    for (name, content, _) in &files {
        assert!(rt::fs::read_file_to_string(&format!("{out}/{name}")).await.unwrap() == *content, "{name}");
    }
    assert_eq!(rt::fs::stat(&format!("{out}/bin/run.sh")).await.unwrap().mode & 0o777, 0o755);
    let seconds = async |path: String| (rt::fs::stat(&path).await.unwrap().mtime_ms() / 1000.0).floor();
    assert_eq!(seconds(format!("{out}/a.txt")).await, seconds(base.join("src/f0")).await, "whole-second mtime kept");
    assert_eq!(written.borrow().get("big.bin"), Some(&700_000));
    assert!(!written.borrow().contains_key("gone.txt"));
}
