//! Port of apps/daemon/src/agent-host/adapters/grok/probe.test.ts
//!
//! The Grok catalogue as `initialize._meta.modelState` states it: models, defaults and windows.
use super::*;

/// each model carries its `totalContextTokens` as its context window, when it states one
#[test]
fn each_model_carries_its_context_window_when_it_states_one() {
    let initialize: InitializeResponse = json::from_value(json!({
        "protocolVersion": 1,
        "_meta": {
            "modelState": {
                "currentModelId": "grok-code",
                "availableModels": [
                    { "modelId": "grok-code", "name": "Grok Code", "_meta": { "totalContextTokens": 500_000 } },
                    { "modelId": "grok-mini", "name": "Grok Mini", "_meta": { "totalContextTokens": "lots" } },
                    { "modelId": "grok-old", "name": "Grok Old", "_meta": { "totalContextTokens": 0 } },
                    { "modelId": "grok-bare", "name": "Grok Bare" }
                ]
            }
        }
    }))
    .unwrap();
    let models = models_from_initialize(&initialize);
    let rows: Vec<_> =
        models.iter().map(|model| (model.slug.as_str(), model.context_window, model.is_default == Some(true), model.auto_compact.clone())).collect();
    let auto_compact = ProviderModelAutoCompact { key: "grok-code".into(), max_tokens: Some(475_000), default_tokens: Some(425_000) };
    assert_eq!(
        rows,
        [
            ("grok-code", Some(500_000), true, Some(auto_compact)),
            ("grok-mini", None, false, None),
            ("grok-old", None, false, None),
            ("grok-bare", None, false, None),
        ]
    );
}
#[rt::test]
async fn tmp_smoke() {
    use super::super::profile_launch::*;
    use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
    let dir = rt::testing::temp_dir("grok-smoke-");
    let bin = dir.write("grok", format!(r##"#!{}
const a=process.argv.slice(2);
if(a[0]==="--version")console.log("grok 1.0.77 (abc) [stable]");
else if(a[0]==="models")console.log("You are logged in with grok.com.\n\nAvailable models:\n  * grok-4.6 (default)\n  - grok-4.5\n");
else if(a[0]==="inspect")console.log(JSON.stringify({{plugins:[{{name:"p1"}},{{name:"own"}}],skills:[{{name:"b",source:{{path:"/b",type:"user"}}}},{{name:"a",userInvocable:false,description:" d ",source:{{path:"/a"}}}},{{name:"x"}}]}}));
else{{let b="";process.stdin.on("data",c=>{{b+=c;for(const l of b.split("\n").slice(0,-1)){{const r=JSON.parse(l);console.error("Error: boom");process.stdout.write(JSON.stringify({{jsonrpc:"2.0",id:r.id,result:{{protocolVersion:1,_meta:{{seen:r,availableCommands:[{{name:"context"}},{{name:"goal",description:"g",input:{{hint:"h"}}}}],modelState:{{currentModelId:"m",availableModels:[{{modelId:"m",_meta:{{reasoningEffort:"low",reasoningEfforts:[{{value:"low",label:"Low",default:true}},{{id:"high"}}]}}}}]}}}}}}}})+"\n")}}b=""}})}}
"##, rt::process::node_path()));
    rt::fs::chmod(&bin, 0o755).await.unwrap();
    let deps = ProbeDeps { command: Some(bin.clone()), env: Env::from([("PATH".into(), "/usr/bin:/bin".into())]), cwd: dir.path().into(),
        client_info: AcpClientInfo { name: "t".into(), version: "1".into() }, home_dirs: vec![], logger: None };
    println!("{:#?}", probe_grok(deps.clone()).await.unwrap());
    println!("{:#?}", probe_grok(ProbeDeps { command: Some("/nonexistent/grok".into()), ..deps }).await.unwrap());
    dir.write("prep/base.toml", "[ui]\npermission_mode = \"x\"\n[mcp_servers.s]\ncommand = \"c\"\n");
    dir.write("prep/manifest.json", json!({"schema":1,"profileId":"p","revision":"4","agent":"grok","accountKey":"shared","preparedAt":"2026-10-18T00:00:00.000Z",
        "agentSection":{"configBase":"base.toml","plugins":[{"name":"own","path":"pl/own","itemId":"i"}]}}).to_string());
    let profile = HostThreadProfile { profile_id: "p".into(), revision: "4".into(), prepared_dir: dir.join("prep") };
    let mut input = GrokProfileSpawnInput { profile: Some(profile), env: Env::from([("HOME".into(), dir.path().into()), ("GROK_AUTH_PATH".into(), "/a/auth.json".into())]), command: bin, inspect: None };
    let (a, b) = (rt::spawn(prepare_grok_profile_spawn(input.clone())), rt::spawn(prepare_grok_profile_spawn(input.clone())));
    println!("{:?} {:?}", a.await.unwrap(), b.await.is_ok());
    println!("{}", rt::fs::read_file_to_string(&dir.join("prep/config.toml")).await.unwrap());
    println!("{:?}", rt::fs::readdir(&dir.join("prep")).await.unwrap());
    input.env.insert("GROK_AUTH_PATH".into(), dir.join("prep/auth.json"));
    println!("{}", prepare_grok_profile_spawn(input.clone()).await.unwrap_err());
    input.env.insert("GROK_AUTH_PATH".into(), "/a".into());
    input.command = "/nonexistent".into();
    println!("{}", prepare_grok_profile_spawn(input.clone()).await.unwrap_err());
    println!("{:?}", with_agent_options(&["agent", "--always-approve", "stdio"], &["--no-leader".into()]));
}
