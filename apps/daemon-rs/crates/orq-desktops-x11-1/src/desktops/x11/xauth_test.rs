//! Port of apps/daemon/src/desktops/x11/xauth.test.ts
use super::*;

fn hex(text: &str) -> Vec<u8> {
    rt::buffer::from_hex(&text.split_whitespace().collect::<String>())
}
fn cookie() -> Vec<u8> {
    hex("00112233445566778899aabbccddeeff")
}
fn entry(number: &str, name: &str, data: Vec<u8>) -> XauthEntry {
    XauthEntry { family: 0x100, address: b"host".to_vec(), number: number.into(), name: name.into(), data }
}

/// parses the single FamilyWild entry the daemon writes
#[test]
fn parses_the_single_family_wild_entry() {
    // family 0xffff, address "", number "", name "MIT-MAGIC-COOKIE-1", 16-byte data — all lengths big-endian.
    let file = hex("ffff 0000 0000 0012 4d49542d4d414749432d434f4f4b49452d31 0010 00112233445566778899aabbccddeeff");
    let entries = parse_xauthority(&file).unwrap();
    assert_eq!(entries, [XauthEntry { family: 0xffff, address: vec![], number: String::new(), name: MIT_MAGIC_COOKIE.into(), data: cookie() }]);
    assert_eq!(encode_xauth_entry(&entries[0]), file);
    assert_eq!(find_mit_cookie(&entries, 7), Some(XAuthData { name: MIT_MAGIC_COOKIE.into(), data: cookie() }));
}

/// picks the first MIT cookie whose number is empty or the display
#[test]
fn picks_the_first_mit_cookie_for_the_display() {
    let other = vec![0xff; 16];
    let file = [
        encode_xauth_entry(&entry("3", MIT_MAGIC_COOKIE, other.clone())),
        encode_xauth_entry(&entry("5", "XDM-AUTHORIZATION-1", other.clone())),
        encode_xauth_entry(&entry("5", MIT_MAGIC_COOKIE, cookie())),
    ]
    .concat();
    let entries = parse_xauthority(&file).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].address, b"host");
    assert_eq!(find_mit_cookie(&entries, 5).map(|c| c.data), Some(cookie()));
    assert_eq!(find_mit_cookie(&entries, 3).map(|c| c.data), Some(other));
    assert_eq!(find_mit_cookie(&entries, 9), None);
}

/// rejects a truncated file and accepts an empty one
#[test]
fn rejects_a_truncated_file_and_accepts_an_empty_one() {
    assert_eq!(parse_xauthority(&[]).unwrap(), []);
    for cut in ["ffff 0000 0000 0012 4d49542d4d414749432d434f4f4b49452d31 0010 0011", "ff"] {
        assert!(parse_xauthority(&hex(cut)).unwrap_err().message().contains("truncated"));
    }
}

/// creates a fresh wildcard cookie readable on any display
#[rt::test]
async fn creates_a_fresh_wildcard_cookie() {
    let dir = rt::testing::temp_dir("orq-xauth-");
    let bytes = new_xauthority();
    let header = hex("ffff 0000 0000 0012 4d49542d4d414749432d434f4f4b49452d31 0010");
    assert_eq!(bytes[..header.len()], header);
    assert_eq!(bytes.len(), header.len() + 16);
    let path = dir.write("Xauthority", &bytes);
    assert_eq!(read_xauth_cookie(&path, 12).await.unwrap(), Some(XAuthData { name: MIT_MAGIC_COOKIE.into(), data: bytes[header.len()..].to_vec() }));
    assert_ne!(new_xauthority(), bytes, "each host start gets a new cookie");
}
