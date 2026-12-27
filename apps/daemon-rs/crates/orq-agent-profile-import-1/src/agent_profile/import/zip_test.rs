//! TS covers this module from `import.test.ts` (its store's crate); the outcomes here are what the TS module answers.
use super::*;
use rt::testing::temp_dir;

/// An entry of [`make_zip`]; `declared` overrides the uncompressed size the headers state.
#[derive(Default)]
struct Spec {
    name: &'static str,
    data: Vec<u8>,
    mode: Option<u32>,
    deflate: bool,
    declared: Option<u32>,
    encrypted: bool,
    bad_local: bool,
    /// Bytes that are no deflated data.
    corrupt: bool,
}

fn file(name: &'static str, data: &str) -> Spec {
    Spec { name, data: data.into(), ..Spec::default() }
}

/// A minimal zip: stored or deflated entries with unix attributes.
fn make_zip(entries: &[Spec]) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    let (u16, u32) = (|n: usize| (n as u16).to_le_bytes(), |n: u32| n.to_le_bytes());
    for entry in entries {
        let data = if entry.corrupt {
            vec![0xff; 4]
        } else if entry.deflate { rt::zlib::deflate_raw_sync(&entry.data, Default::default()).unwrap().to_vec() } else { entry.data.clone() };
        let method = if entry.deflate || entry.corrupt { 8 } else { 0 };
        let mode = entry.mode.unwrap_or(if entry.name.ends_with('/') { 0o040755 } else { 0o100644 });
        let offset = out.len() as u32;
        let mut common = Vec::new();
        common.extend(u16(20));
        common.extend(u16(0x0800 | usize::from(entry.encrypted)));
        common.extend(u16(method));
        common.extend([0; 4]);
        common.extend(u32(rt::zlib::crc32(&entry.data)));
        common.extend(u32(data.len() as u32));
        common.extend(u32(entry.declared.unwrap_or(entry.data.len() as u32)));
        common.extend(u16(entry.name.len()));
        common.extend(u16(0));
        out.extend(u32(if entry.bad_local { 1 } else { 0x04034b50 }));
        out.extend(&common);
        out.extend(entry.name.as_bytes());
        out.extend(&data);
        directory.extend(u32(0x02014b50));
        directory.extend(u16(3 << 8 | 20));
        directory.extend(&common);
        directory.extend([0; 6]);
        directory.extend(u32(mode << 16));
        directory.extend(u32(offset));
        directory.extend(entry.name.as_bytes());
    }
    let offset = out.len() as u32;
    out.extend(&directory);
    out.extend(u32(0x06054b50));
    out.extend([0; 4]);
    out.extend(u16(entries.len()));
    out.extend(u16(entries.len()));
    out.extend(u32(directory.len() as u32));
    out.extend(u32(offset));
    out.extend(u16(0));
    out
}

const LIMITS: ZipLimits = ZipLimits { max_entries: 5, max_bytes: 1000 };

#[rt::test]
async fn extracts_files_folders_and_the_executable_bit() {
    let dir = temp_dir("orquester-import-zip-");
    let zip = dir.write(
        "ok.zip",
        make_zip(&[
            file("p/", ""),
            Spec { mode: Some(0o100755), ..file("p/run", "1") },
            Spec { deflate: true, ..file("p/x/f", "two") },
            file("__MACOSX/z", "junk"),
            Spec { mode: Some(0o040755), ..file("d", "") },
        ]),
    );
    let dest = dir.join("out");
    rt::fs::mkdir(&dest, MkdirOptions::new()).await.unwrap();
    extract_zip(&zip, &dest, LIMITS).await.unwrap();
    let mut found = rt::fs::readdir_recursive(&dest).await.unwrap();
    found.sort();
    assert_eq!(found, ["d", "p", "p/run", "p/x", "p/x/f"]);
    assert_eq!(rt::fs::read_file_to_string(&join(&[&dest, "p/x/f"])).await.unwrap(), "two");
    let mode = |path: &str| rt::fs::sync::lstat(&join(&[&dest, path])).unwrap().mode & 0o777;
    assert_eq!((mode("p/run"), mode("p/x/f")), (0o755, 0o644));
}

#[rt::test]
async fn refuses_the_whole_archive_on_any_bad_entry() {
    let many = ["a", "b", "c", "d", "e", "f"].map(|name| file(name, ""));
    let refused = |why: &str| format!("The zip file was refused: {why}");
    let broken = |why: &str| format!("The zip file could not be extracted ({why}).");
    let shared = refused("two entries share one path.");
    let too_big = refused("it holds more than 1000 bytes uncompressed.");
    let cases: Vec<(Vec<Spec>, String)> = vec![
        (vec![file("a", "1"), file("a", "2")], shared.clone()),
        (vec![file("a", "1"), Spec { deflate: true, ..file("a", "2") }], shared.clone()),
        (vec![file("a", "1"), Spec { corrupt: true, ..file("a", "2") }], shared.clone()),
        (vec![file("a/", ""), file("a", "1")], shared),
        (vec![file("a", "1"), file("a/b", "2")], refused("\"a/b\" clashes with a file of the same name.")),
        (vec![file("a", "1"), file("a/", "")], refused("\"a/\" clashes with a file of the same name.")),
        (vec![file("a", "1"), file("a/b/c", "2")], refused("\"a/b/c\" clashes with a file of the same name.")),
        (vec![file("../e", "1")], broken("invalid relative path: ../e")),
        (vec![file("..\\e", "1")], broken("invalid relative path: ../e")),
        (vec![file("/e", "1")], broken("absolute path: /e")),
        (vec![file("C:/e", "1")], broken("absolute path: C:/e")),
        (vec![file("./e", "1")], refused("\"./e\" leaves the archive's folder.")),
        (vec![file("e\0x", "1")], refused("\"e\\0x\" has an invalid name.")),
        (vec![Spec { mode: Some(0o120777), ..file("l", "/etc") }], refused("\"l\" is a symlink.")),
        (vec![Spec { mode: Some(0o010644), ..file("l", "") }], refused("\"l\" is not a file or folder.")),
        (vec![Spec { encrypted: true, declared: Some(1), ..file("l", "0123456789abc") }], refused("\"l\" is encrypted.")),
        (vec![file("a", &"y".repeat(600)), file("b", &"y".repeat(600))], too_big),
        (
            vec![Spec { deflate: true, declared: Some(10), ..file("b", &"x".repeat(5000)) }],
            broken("too many bytes in the stream. expected 10. got at least 5000"),
        ),
        (many.into(), refused("it has more than 5 entries.")),
        (vec![Spec { corrupt: true, ..file("b", "x") }], broken("invalid block type")),
        (vec![Spec { deflate: true, declared: Some(50), ..file("b", "hello") }], broken("not enough bytes in the stream. expected 50. got only 5")),
        (vec![Spec { bad_local: true, ..file("b", "x") }], broken("invalid local file header signature: 0x1")),
    ];
    let dir = temp_dir("orquester-import-zip-");
    for (i, (entries, why)) in cases.into_iter().enumerate() {
        let zip = dir.write(&format!("{i}.zip"), make_zip(&entries));
        let dest = dir.join(&format!("out{i}"));
        rt::fs::mkdir(&dest, MkdirOptions::new()).await.unwrap();
        let error = extract_zip(&zip, &dest, LIMITS).await.expect_err(&why);
        assert_eq!((error.code(), error.message()), (Some("IMPORT_FAILED"), why.as_str()));
    }
    assert!(!rt::fs::sync::exists(&dir.join("e")));
}

#[rt::test]
async fn a_file_that_is_not_a_zip_is_refused() {
    let dir = temp_dir("orquester-import-zip-");
    let zip = dir.write("no.zip", "nope");
    let error = extract_zip(&zip, dir.path(), LIMITS).await.unwrap_err();
    assert_eq!(
        error.message(),
        "The upload is not a readable zip file (End of central directory record signature not found. Either not a zip file, or file is truncated.)."
    );
}
