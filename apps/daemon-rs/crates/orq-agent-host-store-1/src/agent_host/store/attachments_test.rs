//! Port of apps/daemon/src/agent-host/store/attachments.test.ts
use super::{
    attachment_file_extension, attachment_file_name, attachment_file_name_candidates, create_attachment_id, parse_attachment_file_extension,
    parse_attachment_id_from_relative_path, parse_thread_segment_from_attachment_id, to_safe_thread_attachment_segment,
};

const UUID: &str = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";

/// a thread segment is sanitised to [a-z0-9_-] and bounded
#[test]
fn thread_segment_is_sanitised_and_bounded() {
    assert_eq!(to_safe_thread_attachment_segment("Thread/One").as_deref(), Some("thread-one"));
    assert_eq!(to_safe_thread_attachment_segment("  ..//  "), None);
    assert_eq!(to_safe_thread_attachment_segment(&"x".repeat(200)).unwrap().len(), 80);
}

/// the reserved pending segment can never be claimed by a thread
#[test]
fn pending_segment_is_reserved() {
    assert_eq!(to_safe_thread_attachment_segment("pending").as_deref(), Some("_pending"));
}

/// an id names its owning thread and round-trips
#[test]
fn id_names_its_thread_and_round_trips() {
    let id = create_attachment_id("Thread One", UUID, Some("png")).unwrap();
    assert_eq!(id, format!("thread-one-{UUID}-png"));
    assert_eq!(parse_thread_segment_from_attachment_id(&id).as_deref(), Some("thread-one"));
    assert_eq!(parse_attachment_file_extension(&id).as_deref(), Some("png"));
}

/// an unusable extension collapses to bin rather than riding along
#[test]
fn unusable_extension_collapses_to_bin() {
    assert_eq!(create_attachment_id("t1", UUID, Some("this-is-not-an-extension")), Some(format!("t1-{UUID}-bin")));
    assert_eq!(create_attachment_id("t1", UUID, None), Some(format!("t1-{UUID}")));
}

/// a traversal-shaped id never parses
#[test]
fn traversal_shaped_id_never_parses() {
    for bad in ["../../etc/passwd", "t1/../t2", "t1.png", "", "..", "\0"] {
        assert_eq!(parse_thread_segment_from_attachment_id(bad), None, "{bad:?}");
    }
}

/// .part is reserved, so a stored archive.part becomes .bin
#[test]
fn part_extension_is_reserved() {
    assert_eq!(attachment_file_extension("archive.part"), ".bin");
    assert_eq!(attachment_file_extension("shot.PNG"), ".png");
    assert_eq!(attachment_file_extension("no-extension"), ".bin");
    assert_eq!(attachment_file_extension("weird.reallylongextension"), ".bin");
}

/// an id is stored without doubling its extension
#[test]
fn id_is_stored_without_doubling_its_extension() {
    assert_eq!(attachment_file_name(&format!("t1-{UUID}-txt")), format!("t1-{UUID}.txt"));
    assert_eq!(attachment_file_name_candidates(&format!("t1-{UUID}-txt")), [format!("t1-{UUID}.txt"), format!("t1-{UUID}-txt.txt")]);
}

/// an id is recovered from a stored file name
#[test]
fn id_is_recovered_from_a_stored_file_name() {
    assert_eq!(parse_attachment_id_from_relative_path(&format!("t1-{UUID}.png")), Some(format!("t1-{UUID}-png")));
    assert_eq!(parse_attachment_id_from_relative_path(&format!("t1-{UUID}-png.png")), Some(format!("t1-{UUID}-png")));
    assert_eq!(parse_attachment_id_from_relative_path(&format!("t1-{UUID}.html")), Some(format!("t1-{UUID}-html")));
    assert_eq!(parse_attachment_id_from_relative_path("noextension"), None);
    assert_eq!(parse_attachment_id_from_relative_path("dir/file.png"), None);
}
