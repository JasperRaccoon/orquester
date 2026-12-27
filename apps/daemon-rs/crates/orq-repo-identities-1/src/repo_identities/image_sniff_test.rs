//! Port of apps/daemon/src/repo-identities/image-sniff.test.ts
use super::sniff_repo_icon;
use orq_api_5::api_pkg::RepoIconStoredType::{self, Ico, Jpeg, Png, Svg, Webp};
use std::time::Duration;

fn sniff(text: &str) -> Option<RepoIconStoredType> {
    sniff_repo_icon(text.as_bytes())
}

/// sniffRepoIcon recognizes each stored type by its bytes
#[test]
fn recognizes_each_stored_type_by_its_bytes() {
    assert_eq!(sniff_repo_icon(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0]), Some(Png));
    assert_eq!(sniff_repo_icon(&[0xff, 0xd8, 0xff, 0xe0]), Some(Jpeg));
    assert_eq!(sniff("RIFF\0\0\0\0WEBPVP8 "), Some(Webp));
    assert_eq!(sniff_repo_icon(&[0, 0, 1, 0, 1, 0, 16, 16]), Some(Ico));
    assert_eq!(sniff(r#"<svg xmlns="http://www.w3.org/2000/svg"><path/></svg>"#), Some(Svg));
}

/// sniffRepoIcon accepts an SVG prolog, a self-closing root and trailing comments
#[test]
fn accepts_a_prolog_a_self_closing_root_and_trailing_comments() {
    assert_eq!(sniff("\u{feff}<?xml version=\"1.0\"?>\n<!-- made by hand -->\n<!DOCTYPE svg>\n<svg>\n</svg>\n"), Some(Svg));
    assert_eq!(sniff("<svg viewBox='0 0 1 1'/>"), Some(Svg));
    assert_eq!(sniff("<svg></svg><!-- end -->\n"), Some(Svg));
}

/// sniffRepoIcon refuses everything else
#[test]
fn refuses_everything_else() {
    assert_eq!(sniff_repo_icon(&[]), None);
    assert_eq!(sniff("GIF89a"), None);
    assert_eq!(sniff("RIFF\0\0\0\0WAVE"), None, "RIFF but not WebP");
    assert_eq!(sniff_repo_icon(&[0, 0, 1, 0, 0, 0]), None, "an ICONDIR with no images");
    assert_eq!(sniff_repo_icon(&[0, 0, 2, 0, 1, 0]), None, "a cursor, not an icon");
    assert_eq!(sniff("<html><svg></svg></html>"), None, "SVG not at the root");
    assert_eq!(sniff("<svg><g>"), None, "unclosed root");
    assert_eq!(sniff("<svgfoo></svgfoo>"), None);
    assert_eq!(sniff_repo_icon(&[0x3c, 0x73, 0x76, 0x67, 0x3e, 0xff, 0xfe]), None, "not UTF-8");
}

/// sniffRepoIcon reads doctype subsets, any case, and stops at a comment body holding -->
#[test]
fn reads_doctype_subsets_any_case_and_comment_bodies() {
    assert_eq!(sniff("<!doctype svg [ <!ENTITY a \"x>y\"> ]  >\n<SVG></SVG >"), Some(Svg));
    assert_eq!(sniff("<svg></svg>\n<!-- a -->\n<!-- b -->  "), Some(Svg));
    assert_eq!(sniff("<svg/> <!-- a --> b -->"), None, "junk after a comment");
    assert_eq!(sniff("<svg></svg><!-->"), None, "an unclosed trailing comment");
    assert_eq!(sniff("<!DOCTYPE svg [ <!ENTITY a 'b'> <svg></svg>"), None, "an unclosed doctype subset");
    assert_eq!(sniff("<?xml version='1.0' <svg></svg>"), None, "an unclosed declaration");
}

/// sniffRepoIcon answers adversarial SVG-ish text in linear time
#[test]
fn answers_adversarial_text_in_linear_time() {
    // This thread's: the other tests of this process run beside it.
    let cpu = || Duration::from(nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).unwrap());
    let measured = |input: &str| {
        let started = cpu();
        let result = sniff(input);
        (result, cpu() - started)
    };
    // A smaller valid comment run is the CPU baseline. The 20x larger cases stay within 64x of it, so a quadratic trailing-comment scan
    // still fails.
    let (result, baseline) = measured(&format!("<svg></svg>{}", "<!---->".repeat(1_000)));
    assert_eq!(result, Some(Svg));
    let cases = [
        format!("<svg/>{}x", "<!---->".repeat(60)),
        format!("<svg></svg>{}x", "<!---->".repeat(60)),
        format!("<svg/>{}x", "<!---->".repeat(20_000)),
        format!("<!DOCTYPE{}", " ".repeat(50_000)),
        format!("<!DOCTYPE [{}", "]".repeat(50_000)),
        format!("<svg>{}x", "</svg>".repeat(20_000)),
    ];
    for input in cases {
        let (result, used) = measured(&input);
        assert_eq!(result, None);
        assert!(used < baseline * 64, "{}... exceeds the scaled comment-run CPU baseline", &input[..10]);
    }
    let (result, used) = measured(&format!("<svg></svg>{}", "<!---->".repeat(20_000)));
    assert_eq!(result, Some(Svg));
    assert!(used < baseline * 64, "trailing comments exceed the scaled comment-run CPU baseline");
}
