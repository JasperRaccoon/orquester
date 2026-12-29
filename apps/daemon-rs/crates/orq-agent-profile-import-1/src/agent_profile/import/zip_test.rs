//! TS covers this module from `import.test.ts` (its store's crate); the outcomes here are what the TS module answers.
use super::*;
use crate::agent_profile::import::zip_testing::{ZipEntrySpec, make_zip, zipped};
use rt::testing::temp_dir;

const LIMITS: ZipLimits = ZipLimits { max_entries: 5, max_bytes: 1000 };

#[rt::test]
async fn extracts_files_folders_and_the_executable_bit() {
    let dir = temp_dir("orquester-import-zip-");
    let zip = dir.write(
        "ok.zip",
        make_zip(&[
            zipped("p/", ""),
            ZipEntrySpec { mode: Some(0o100755), ..zipped("p/run", "1") },
            ZipEntrySpec { deflate: true, ..zipped("p/x/f", "two") },
            zipped("__MACOSX/z", "junk"),
            ZipEntrySpec { mode: Some(0o040755), ..zipped("d", "") },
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
    let many = ["a", "b", "c", "d", "e", "f"].map(|name| zipped(name, ""));
    let refused = |why: &str| format!("The zip file was refused: {why}");
    let broken = |why: &str| format!("The zip file could not be extracted ({why}).");
    let shared = refused("two entries share one path.");
    let too_big = refused("it holds more than 1000 bytes uncompressed.");
    let cases: Vec<(Vec<ZipEntrySpec>, String)> = vec![
        (vec![zipped("a", "1"), zipped("a", "2")], shared.clone()),
        (vec![zipped("a", "1"), ZipEntrySpec { deflate: true, ..zipped("a", "2") }], shared.clone()),
        (vec![zipped("a", "1"), ZipEntrySpec { corrupt: true, ..zipped("a", "2") }], shared.clone()),
        (vec![zipped("a/", ""), zipped("a", "1")], shared),
        (vec![zipped("a", "1"), zipped("a/b", "2")], refused("\"a/b\" clashes with a file of the same name.")),
        (vec![zipped("a", "1"), zipped("a/", "")], refused("\"a/\" clashes with a file of the same name.")),
        (vec![zipped("a", "1"), zipped("a/b/c", "2")], refused("\"a/b/c\" clashes with a file of the same name.")),
        (vec![zipped("../e", "1")], broken("invalid relative path: ../e")),
        (vec![zipped("..\\e", "1")], broken("invalid relative path: ../e")),
        (vec![zipped("/e", "1")], broken("absolute path: /e")),
        (vec![zipped("C:/e", "1")], broken("absolute path: C:/e")),
        (vec![zipped("./e", "1")], refused("\"./e\" leaves the archive's folder.")),
        (vec![zipped("e\0x", "1")], refused("\"e\\0x\" has an invalid name.")),
        (vec![ZipEntrySpec { mode: Some(0o120777), ..zipped("l", "/etc") }], refused("\"l\" is a symlink.")),
        (vec![ZipEntrySpec { mode: Some(0o010644), ..zipped("l", "") }], refused("\"l\" is not a file or folder.")),
        (vec![ZipEntrySpec { encrypted: true, declared_size: Some(1), ..zipped("l", "0123456789abc") }], refused("\"l\" is encrypted.")),
        (vec![zipped("a", "y".repeat(600)), zipped("b", "y".repeat(600))], too_big),
        (
            vec![ZipEntrySpec { deflate: true, declared_size: Some(10), ..zipped("b", "x".repeat(5000)) }],
            broken("too many bytes in the stream. expected 10. got at least 5000"),
        ),
        (many.into(), refused("it has more than 5 entries.")),
        (vec![ZipEntrySpec { corrupt: true, ..zipped("b", "x") }], broken("invalid block type")),
        (vec![ZipEntrySpec { deflate: true, declared_size: Some(50), ..zipped("b", "hello") }], broken("not enough bytes in the stream. expected 50. got only 5")),
        (vec![ZipEntrySpec { bad_local: true, ..zipped("b", "x") }], broken("invalid local file header signature: 0x1")),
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
