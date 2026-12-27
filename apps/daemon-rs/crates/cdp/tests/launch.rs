//! `defaultArgs` and `launch` against puppeteer's own (tests/oracle/launch.mjs), with shell scripts for a browser.
use cdp::*;
use rt::testing::temp_dir;
use serde_json::Value;

fn golden(name: &str) -> Vec<Value> {
    let path = format!("{}/tests/golden/launch.json", env!("CARGO_MANIFEST_DIR"));
    let all = rt::json::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    all[name].as_array().unwrap().clone()
}
fn options(given: Option<&Value>) -> LaunchOptions {
    let mut o = LaunchOptions::default();
    let list = |v: &Value| v.as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_owned()).collect();
    for (key, v) in given.and_then(Value::as_object).into_iter().flatten() {
        match key.as_str() {
            "headless" if v == "shell" => o.headless = Some(Headless::Shell),
            "headless" => o.headless = Some(if v == true { Headless::New } else { Headless::Off }),
            "userDataDir" => o.user_data_dir = v.as_str().map(str::to_owned),
            "args" => o.args = list(v),
            "devtools" => o.devtools = v == true,
            "debuggingPort" => o.debugging_port = v.as_u64().unwrap() as u16,
            "ignoreDefaultArgs" if v == true => o.ignore_default_args = IgnoreDefaultArgs::All,
            "ignoreDefaultArgs" => o.ignore_default_args = IgnoreDefaultArgs::These(list(v)),
            "pipe" => o.pipe = v == true,
            "timeout" => o.timeout = v.as_i64().unwrap(),
            "protocolTimeout" => o.protocol_timeout = v.as_i64(),
            "executablePath" => o.executable_path = v.as_str().unwrap().to_owned(),
            "env" => o.env = Some(v.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned())).collect()),
            other => panic!("{other}"),
        }
    }
    o
}

#[rt::test]
async fn default_arguments() {
    for case in golden("defaultArgs") {
        let env: Vec<(String, String)> = case.get("env").and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned())).collect();
        env.iter().for_each(|(k, v)| rt::env::set(k, v));
        let args = default_args(&options(case.get("options")));
        env.iter().for_each(|(k, _)| rt::env::delete(k));
        assert_eq!(Value::from(args), case["args"], "{}", case["options"]);
    }
}

#[rt::test]
async fn starts_a_browser_and_tells_why_it_could_not() {
    let all = temp_dir("cdp-launch-");
    for (i, case) in golden("launch").iter().enumerate() {
        let name = case["name"].as_str().unwrap();
        let dir = all.join(&i.to_string());
        let own = |file: &str| format!("{dir}/{file}");
        let executable = own("browser");
        rt::fs::sync::mkdir(&own("tmp"), rt::fs::MkdirOptions::RECURSIVE).unwrap();
        if let Some(script) = case.get("script").and_then(Value::as_str) {
            rt::fs::sync::write_file(&executable, format!("#!/bin/sh\necho $$ > {}\n{script}\n", own("pid"))).unwrap();
            let mode = case.get("mode").and_then(Value::as_u64).unwrap_or(0o755) as i64;
            rt::fs::sync::chmod(&executable, mode).unwrap();
        }
        rt::env::set("TMPDIR", own("tmp"));
        rt::env::set("DIR", &dir);
        let given = case.get("options").map(|o| rt::json::parse(&o.to_string().replace("$DIR", &dir)).unwrap());
        let mut options = options(given.as_ref());
        if given.as_ref().is_none_or(|g| g.get("executablePath").is_none()) {
            options.executable_path = executable;
        }
        let error = launch(options).await.err().unwrap_or_else(|| panic!("{name} started")).to_string();
        assert_eq!(error.replace(&dir, "$DIR"), case["error"].as_str().unwrap(), "{name}");
        if let Some(expected) = case.get("args") {
            let args = rt::fs::sync::read_file(&own("args")).unwrap();
            let args = String::from_utf8(args).unwrap();
            let temporary = rt::re!(r#"[^"=]*puppeteer_dev_chrome_profile-\w+"#, "g").replace(&args, "$$TMP").replace(&dir, "$DIR");
            assert_eq!(Value::from(temporary.trim_end().split('\n').collect::<Vec<_>>()), *expected, "{name}");
        }
        // One that hangs is given five seconds to end by itself.
        let pid = std::fs::read_to_string(own("pid")).ok().and_then(|p| p.trim().parse::<i64>().ok());
        if let Some(pid) = pid {
            _ = rt::process::kill(-pid, rt::process::SIGKILL);
        }
    }
}
