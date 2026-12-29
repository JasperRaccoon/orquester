use super::*;
use serde_json::{Value, json};

#[test]
fn every_function_answers_as_node_does() {
    // Alone in this process's tests in depending on the working directory.
    std::env::set_current_dir("/tmp").unwrap();
    let cases: Vec<(String, Vec<Value>, Value)> = serde_json::from_str(include_str!("../../tests/golden/path.json")).unwrap();
    let mut wrong = Vec::new();
    for (name, args, want) in cases {
        let strs: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
        let (win, f) = (name.starts_with("win32"), name.split_once('.').unwrap().1);
        macro_rules! call {
            ($f:ident($($a:expr),*)) => { if win { win32::$f($($a),*) } else { posix::$f($($a),*) } };
        }
        let got = match f {
            "normalize" => json!(call!(normalize(strs[0]))),
            "isAbsolute" => json!(call!(is_absolute(strs[0]))),
            "dirname" => json!(call!(dirname(strs[0]))),
            "basename" if strs.len() == 2 => json!(call!(basename_ext(strs[0], strs[1]))),
            "basename" => json!(call!(basename(strs[0]))),
            "extname" => json!(posix::extname(strs[0])),
            "join" => json!(call!(join(&strs))),
            "resolve" => json!(call!(resolve(&strs))),
            "relative" => json!(call!(relative(strs[0], strs[1]))),
            _ => panic!("{f}"),
        };
        if got != want {
            wrong.push(format!("{name} {args:?}\n  node {want}\n  port {got}"));
        }
    }
    assert!(wrong.is_empty(), "{} differ\n{}", wrong.len(), wrong[..wrong.len().min(25)].join("\n"));
}

/// isInside holds the root and what is below it, and nothing beside or above it
#[test]
fn is_inside_holds_the_root_and_what_is_below_it() {
    for path in ["/w/app", "/w/app/", "/w/app/src/a.ts", "/w/app/..foo", "/w/app/a/../b"] {
        assert!(is_inside("/w/app", path), "{path}");
    }
    for path in ["/w/app-2", "/w", "/", "/w/app/../other"] {
        assert!(!is_inside("/w/app", path), "{path}");
    }
    assert!(is_inside("/", "/etc"));
}
