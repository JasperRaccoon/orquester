use super::*;
use serde_json::{Value, json};

fn parsed(p: Parsed) -> Value {
    json!({ "root": p.root, "dir": p.dir, "base": p.base, "ext": p.ext, "name": p.name })
}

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
            "extname" => json!(call!(extname(strs[0]))),
            "parse" => parsed(call!(parse(strs[0]))),
            "toNamespacedPath" => json!(call!(to_namespaced_path(strs[0]))),
            "join" => json!(call!(join(&strs))),
            "resolve" => json!(call!(resolve(&strs))),
            "relative" => json!(call!(relative(strs[0], strs[1]))),
            "format" => {
                let s = |k: &str| args[0][k].as_str().unwrap().to_owned();
                json!(call!(format(&Parsed { root: s("root"), dir: s("dir"), base: s("base"), name: s("name"), ext: s("ext") })))
            }
            _ => panic!("{f}"),
        };
        if got != want {
            wrong.push(format!("{name} {args:?}\n  node {want}\n  port {got}"));
        }
    }
    assert!(wrong.is_empty(), "{} differ\n{}", wrong.len(), wrong[..wrong.len().min(25)].join("\n"));
}
