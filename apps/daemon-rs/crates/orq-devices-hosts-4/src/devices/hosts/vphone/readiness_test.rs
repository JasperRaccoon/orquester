//! Port of apps/daemon/src/devices/hosts/vphone/readiness.test.ts
use super::super::cli::{machine_name_for_lease, parse_api_listen_port, parse_machine_list, parse_stage_banner, parse_template_list};
use super::super::testing::{FakeAnswer, FakeMacLink, FakeMacOptions, VPHONE_CLI_PATH};
use super::*;

fn location(command: &str, prefix: &[&str]) -> VphoneCliLocation {
    VphoneCliLocation { command: command.to_owned(), prefix: prefix.iter().map(|arg| arg.to_string()).collect() }
}
fn cli() -> Option<VphoneCliLocation> {
    Some(location("/Applications/VPhone.bundle/Contents/MacOS/vphone-cli", &[]))
}
fn template(id: &str, summary: &str, stale: bool) -> VphoneTemplate {
    VphoneTemplate { id: id.into(), summary: summary.into(), stale }
}
fn preflight(exit_code: i64, last_line: &str) -> Option<VphonePreflight> {
    Some(VphonePreflight { exit_code, last_line: last_line.into() })
}
/// A Mac every check passes on.
fn ready() -> VphoneProbe {
    VphoneProbe {
        cli: cli(),
        macos_version: "26.1".into(),
        hv_vmm_present: "0".into(),
        research_guests: "Allow Research Guests status: enabled.".into(),
        boot_args: String::new(),
        processes: String::new(),
        preflight: preflight(0, "ok"),
        templates: vec![template("t1", "iOS", false)],
        machines: Vec::new(),
    }
}
fn check_in(probe: &VphoneProbe, context: VphoneReadinessContext, id: &str) -> DeviceReadinessCheck {
    let checks = evaluate_vphone_readiness(probe, context);
    checks.into_iter().find(|check| check.id == id).unwrap_or_else(|| panic!("Missing required {id} readiness gate"))
}
fn readiness(id: &str, change: impl FnOnce(&mut VphoneProbe)) -> DeviceReadinessCheck {
    let mut probe = ready();
    change(&mut probe);
    check_in(&probe, VphoneReadinessContext::default(), id)
}
fn detail(check: &DeviceReadinessCheck) -> &str {
    check.detail.as_deref().unwrap_or_default()
}
use DeviceReadinessState::{Error as Failed, Missing, Ok as Fine};

/// "vphone-cli is found at $VPHONE_CLI_PATH, on PATH, in the Homebrew prefixes, else through Launchpad"
#[rt::test]
async fn vphone_cli_is_found_at_vphone_cli_path_on_path_in_the_homebrew_prefixes_else_through_launchpad() {
    async fn locate(env_path: Option<&'static str>, executable: &'static [&'static str]) -> Option<VphoneCliLocation> {
        let answer = move |command: &str, args: &[String]| match command {
            "/usr/bin/printenv" => Some(env_path.map_or_else(|| FakeAnswer::exit(1), FakeAnswer::stdout)),
            "/usr/bin/which" => Some(FakeAnswer::exit(1)),
            "/bin/test" => Some(FakeAnswer::exit(if executable.contains(&args[1].as_str()) { 0 } else { 1 })),
            _ => None,
        };
        let mac = FakeMacLink::new(FakeMacOptions { answer: Some(Rc::new(answer)), ..Default::default() });
        let cli = probe_vphone_host(mac.clone(), None).await.cli;
        mac.close().await;
        cli
    }
    const LAUNCHPAD: &str = "/Applications/vphone-launchpad.app/Contents/MacOS/vphone-launchpad-cli";
    const EXECUTABLE: &[&str] = &["/custom/vphone-cli", "/opt/homebrew/bin/vphone-cli", LAUNCHPAD];
    assert_eq!(locate(Some("/custom/vphone-cli"), EXECUTABLE).await, Some(location("/custom/vphone-cli", &[])));
    assert_eq!(locate(Some("/missing"), EXECUTABLE).await, Some(location("/opt/homebrew/bin/vphone-cli", &[])));
    assert_eq!(locate(None, &[LAUNCHPAD]).await, Some(location(LAUNCHPAD, &["exec"])));
    assert_eq!(locate(None, &[]).await, None);
}

/// "host checks read captured outputs, each failure names its exact fix"
#[test]
fn host_checks_read_captured_outputs_each_failure_names_its_exact_fix() {
    let macos = |version: &str| readiness("macos", |probe| probe.macos_version = version.into());
    assert_eq!(macos("15.6.1\n").state, Fine);
    assert_eq!(macos("26.1").state, Fine);
    let old = macos("14.7");
    assert_eq!(old.state, Failed);
    assert!(rt::re!(r"macOS 14\.7.*Software Update").test(detail(&old)));

    let not_vm = |present: &str| readiness("not-vm", |probe| probe.hv_vmm_present = present.into());
    assert_eq!(not_vm("0\n").state, Fine);
    assert!(rt::re!("virtual machine.*physical").test(detail(&not_vm("1"))));
    assert_eq!(not_vm("").state, Failed);

    let guests = |status: &str| readiness("research-guests", |probe| probe.research_guests = format!("Allow Research Guests status: {status}."));
    assert_eq!(guests("enabled").state, Fine);
    let off = guests("disabled");
    assert_eq!(off.state, Missing);
    assert!(rt::re!("Recovery.*csrutil allow-research-guests enable").test(detail(&off)));
    assert_eq!(off.fix_action_id, None, "Orquester never changes SIP");

    let amfi = |processes: &str, boot_args: &str, ran: Option<VphonePreflight>| {
        readiness("amfi", |probe| {
            probe.processes = processes.into();
            probe.boot_args = boot_args.into();
            probe.preflight = ran;
        })
    };
    assert_eq!(amfi("", "boot-args\tamfi_get_out_of_my_way=1 -v", None).state, Fine);
    assert_eq!(amfi("", "boot-args\tamfi_get_out_of_my_way=0x0", None).state, Missing);
    assert_eq!(amfi("", "", preflight(0, "ok")).state, Fine);
    assert_eq!(amfi("/usr/bin/python3 /usr/local/bin/amfidont daemon", "", None).state, Fine);
    assert_eq!(amfi("/usr/local/bin/vphone-amfidont", "", None).state, Missing);
    let refused = amfi("", "", preflight(1, "error: AMFI refused vphone-vm"));
    assert_eq!(refused.state, Failed);
    assert!(detail(&refused).contains("AMFI refused vphone-vm"));
    assert!(detail(&refused).contains(
        r#"sudo "/Applications/VPhone.bundle/Contents/MacOS/vphone-escalator" allow "/Applications/VPhone.bundle/Contents/MacOS/vphone-vm""#
    ));
    assert!(detail(&refused).contains("amfi_get_out_of_my_way=1"));
    assert_eq!(refused.fix_action_id, None, "Orquester never changes AMFI");
    // Every independently required safety gate reaches the public readiness result.
    let unsafe_ = VphoneProbe {
        cli: cli(),
        macos_version: "14.7".into(),
        hv_vmm_present: "1".into(),
        research_guests: "Allow Research Guests status: disabled.".into(),
        ..Default::default()
    };
    for (id, state) in [("macos", Failed), ("not-vm", Failed), ("research-guests", Missing), ("amfi", Missing), ("template", Missing)] {
        assert_eq!(check_in(&unsafe_, VphoneReadinessContext::default(), id).state, state, "{id}");
    }

    let missing_cli = readiness("vphone-cli", |probe| {
        probe.cli = None;
        probe.preflight = None;
        probe.templates.clear();
    });
    assert_eq!(missing_cli.state, Missing);
    assert!(
        detail(&missing_cli).contains("ln -s /Applications/vphone-launchpad.app/Contents/MacOS/vphone-launchpad-cli /opt/homebrew/bin/")
    );
}

/// "the template check: ok with a current template or the base machine; otherwise a fix action only when Orquester can build it"
#[test]
fn the_template_check_ok_with_a_current_template_or_the_base_machine_otherwise_a_fix_action_only_when_orquester_can_build_it() {
    let check = |templates: Vec<VphoneTemplate>, machines: Vec<VphoneMachine>, sources_set: bool, can_elevate: bool| {
        check_in(&VphoneProbe { templates, machines, ..ready() }, VphoneReadinessContext { sources_set, can_elevate }, "template")
    };
    assert_eq!(check(vec![template("abc1", "iOS 26", false)], vec![], false, false).state, Fine);
    let base = VphoneMachine { name: "orq-base".into(), ..Default::default() };
    assert_eq!(check(vec![], vec![base], false, false).state, Fine);
    let stale = check(vec![template("abc1", "iOS 26", true)], vec![], false, false);
    assert_eq!(stale.state, Missing);
    assert!(detail(&stale).contains("stale"));
    assert!(detail(&stale).contains("sudo vphone-cli vm create orq-base --iphone-source"));
    assert_eq!(check(vec![], vec![], true, true).fix_action_id.as_deref(), Some(VPHONE_TEMPLATE_ACTION));
    let no_sudo = check(vec![], vec![], true, false);
    assert_eq!(no_sudo.fix_action_id, None);
    assert!(detail(&no_sudo).contains("passwordless sudo"));
}

/// "probe: runs each command without a shell over the box link"
#[rt::test]
async fn probe_runs_each_command_without_a_shell_over_the_box_link() {
    let mac = FakeMacLink::new(FakeMacOptions::default());
    let probe = probe_vphone_host(mac.clone(), None).await;
    assert_eq!(probe.cli, Some(location(VPHONE_CLI_PATH, &[])));
    assert_eq!(probe.macos_version, "26.1");
    assert_eq!(probe.hv_vmm_present, "0");
    assert_eq!(probe.preflight.as_ref().map(|run| run.exit_code), Some(0));
    assert_eq!(probe.templates.iter().map(|template| template.id.as_str()).collect::<Vec<_>>(), ["3f2a91c0d4e7"]);
    let checks = evaluate_vphone_readiness(&probe, VphoneReadinessContext::default());
    assert!(checks.iter().all(|check| check.state == Fine), "{checks:?}");
    assert!(mac.execs.borrow().iter().all(|exec| !["/bin/sh", "/bin/bash", "/bin/zsh"].contains(&exec.command.as_str())));
    mac.close().await;
}

/// "vphone-cli outputs: lists, the API address, stage banners"
#[test]
fn vphone_cli_outputs_lists_the_api_address_stage_banners() {
    let listed = parse_machine_list(r#"[{"name":"a","restoreInfo":{"ios":{"version":"26.1","build":"x"}},"template":"t1"},{"bad":1}]"#);
    assert_eq!(listed, [VphoneMachine { name: "a".into(), ios_version: Some("26.1".into()), template: Some("t1".into()), udid: None }]);
    assert_eq!(parse_machine_list("warning: skipping x\nnot json"), []);
    let templates = parse_template_list(r#"{"templates":[{"id":"t1","key":{"summary":"s"},"stale":true}],"building":[]}"#);
    assert_eq!(templates, [template("t1", "s", true)]);
    assert_eq!(parse_api_listen_port("[api] HTTP/WebSocket API: http://127.0.0.1:8765"), Some(8765));
    assert_eq!(parse_api_listen_port("[api] token: 3f9c"), None);
    assert_eq!(parse_stage_banner("=== CFW install (host-mount) ===").as_deref(), Some("CFW install (host-mount)"));
    assert_eq!(parse_stage_banner("==== fw prepare ====").as_deref(), Some("fw prepare"));
    assert_eq!(parse_stage_banner("progress 3/10"), None);
    assert_eq!(machine_name_for_lease("1b9d6bcd-bbfd-4b2d-9b5d-ab8dfbbd4bed"), "orq-1b9d6bcd-bbfd-4b2d-9b5d-ab8dfbbd4bed");
    assert_eq!(machine_name_for_lease("../x y"), "orq-xy");
}
