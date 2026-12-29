//! Port of apps/daemon/src/boxes/service/toolchain.test.ts, over the scripts of `orq-root-4`. Its git-setup test is in
//! `git_setup_test.rs`.
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxOs;
use orq_root_4::boxes::service::toolchain::{
    NodeScriptOptions, ToolchainInput, ToolchainPlan, ToolchainPlanMode, box_swap_gi_b, git_client_script, node_script, plan_toolchain, swap_script,
};
use rt::fs::{self, MkdirOptions};
use rt::path::join;
use rt::process::{ExecException, ExecFileOptions, SIGTERM, SpawnOptions, SpawnSyncOptions, Stdio, exec_file, exec_file_sync, spawn};
use rt::re;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn input(files: &[(&str, &str)]) -> ToolchainInput {
    let contents: IndexMap<String, String> = files.iter().map(|(file, content)| ((*file).to_owned(), (*content).to_owned())).collect();
    ToolchainInput { os: BoxOs::Linux, docker: false, project_dir: "/w/acme/app".into(), present: contents.keys().cloned().collect(), contents }
}
fn plan(files: &[(&str, &str)]) -> ToolchainPlan {
    plan_toolchain(&input(files))
}
fn labels(plan: &ToolchainPlan) -> Vec<&str> {
    plan.commands.iter().map(|command| command.label.as_str()).collect()
}

/// a devcontainer with working Docker wins; without Docker the repo installs natively
#[test]
fn a_devcontainer_with_docker_wins() {
    let files = [(".devcontainer/devcontainer.json", "{}"), ("package-lock.json", "{}")];
    let docker = plan_toolchain(&ToolchainInput { docker: true, ..input(&files) });
    assert_eq!(docker.mode, ToolchainPlanMode::Devcontainer);
    let script = &docker.commands[0].script;
    assert!(script.contains("npx -y @devcontainers/cli up --workspace-folder '/w/acme/app'"), "{script}");
    let native = plan(&files);
    assert_eq!(native.mode, ToolchainPlanMode::Native);
    assert_eq!(labels(&native), ["npm ci"]);
    assert!(native.notes.join("\n").contains("Docker does not work"));
}

/// version files go through mise, packageManager through corepack, then the lockfile's install
#[test]
fn version_files_then_the_package_manager_then_the_install() {
    let package = json!({ "packageManager": "pnpm@9.1.0" }).to_string();
    let result = plan(&[
        (".nvmrc", "v20.11.1\n"),
        (".python-version", "3.12.4\n"),
        ("go.mod", "module x\n\ngo 1.22\n\ntoolchain go1.22.5\n"),
        ("package.json", &package),
        ("pnpm-lock.yaml", ""),
        ("uv.lock", ""),
        ("Cargo.toml", ""),
    ]);
    let expected = [
        "install mise",
        "mise use -g node@20.11.1 python@3.12.4 go@1.22.5",
        "corepack enable",
        "pnpm install --frozen-lockfile",
        "uv sync --frozen",
        "cargo fetch",
        "go mod download",
    ];
    assert_eq!(labels(&result), expected);
    for command in &result.commands {
        assert!(command.script.starts_with("export PATH="), "{}", command.script);
    }
}

/// a repo's own mise config is trusted and installed; odd versions are ignored with a note
#[test]
fn a_repos_own_mise_config_is_installed() {
    let result = plan(&[("mise.toml", "[tools]\nnode = '22'\n"), (".node-version", "$(rm -rf /)\n")]);
    assert_eq!(labels(&result), ["install mise", "mise install"]);
    assert!(result.notes.join("\n").contains("Ignored the version in .node-version"));
}

/// an .nvmrc that names an LTS line installs that line; one no build knows is ignored with a note
#[test]
fn an_nvmrc_lts_line_installs_that_line() {
    let install = |nvmrc: &str| plan(&[(".nvmrc", nvmrc)]).commands[1].label.clone();
    assert_eq!(install("lts/iron\n"), "mise use -g node@20");
    assert_eq!(install("lts/Jod\n"), "mise use -g node@22");
    assert_eq!(install("lts/*\n"), "mise use -g node@lts");
    assert_eq!(install("lts-lithium\n"), "mise use -g node@26");
    assert_eq!(install("lts-latest\n"), "mise use -g node@lts");
    for nvmrc in ["lts/nosuchline\n", "lts-nosuchline\n"] {
        let unknown = plan(&[(".nvmrc", nvmrc)]);
        assert_eq!(unknown.mode, ToolchainPlanMode::None);
        assert!(unknown.notes.join("\n").contains("Ignored the version in .nvmrc"));
    }
}

/// nothing to do, and Windows, are reported as such
#[test]
fn nothing_to_do_and_windows_are_reported() {
    assert_eq!(plan(&[("README.md", "")]).mode, ToolchainPlanMode::None);
    assert_eq!(plan(&[("package.json", "{}")]).notes[0], "package.json has no lockfile: skipped the JavaScript install.");
    let windows = ToolchainInput { os: BoxOs::Win32, ..input(&[("package-lock.json", "")]) };
    assert_eq!(plan_toolchain(&windows).mode, ToolchainPlanMode::Unsupported);
}

/// An executable `sh` stub `name` in `dir`. Another process writes it: a child forked by a parallel test would briefly hold our own write
/// descriptor (ETXTBSY).
fn stub(dir: &str, name: &str, body: &str) {
    let write = SpawnSyncOptions { input: Some(format!("#!/bin/sh\n{body}\n").into_bytes()), ..Default::default() };
    exec_file_sync("/bin/sh", &["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh", &join(&[dir, name])], write).unwrap();
}

/// How a script ended, and what it printed on both streams.
struct Ran {
    code: i64,
    out: String,
}
/// Runs `script` with only `env` as its environment.
async fn run(script: String, env: &[(&str, &str)]) -> Ran {
    let env = env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
    match exec_file("/bin/sh", &["-c", &script], ExecFileOptions { env: Some(env), ..Default::default() }).await {
        Ok(output) => Ran { code: 0, out: output.stdout + &output.stderr },
        Err(error) => {
            let failed = error.downcast_ref::<ExecException>().unwrap();
            Ran { code: failed.exit_code.unwrap_or(1), out: format!("{}{}", failed.stdout, failed.stderr) }
        }
    }
}
async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}

struct GitStubsOptions {
    uid: i64,
    sudo: bool,
    apt_get: bool,
    install_fails: bool,
}
struct GitStubs {
    bin: TempDir,
    log: String,
}
/// A PATH holding only stub commands: `id` reports `uid`, `sudo -n` runs its command, and `apt-get` logs its calls and (unless
/// `install` fails) puts `git` and `ssh` on the PATH.
async fn git_stubs(options: GitStubsOptions) -> GitStubs {
    let dir = temp_dir("orq-git-stubs-");
    let bin = dir.path().to_owned();
    let log = join(&[&bin, "calls.log"]);
    fs::symlink("/usr/bin/env", &join(&[&bin, "env"])).await.unwrap();
    stub(&bin, "true", "exit 0");
    stub(&bin, "id", &format!("echo {}", options.uid));
    if options.sudo {
        stub(&bin, "sudo", r#"[ "$1" = -n ] && shift; exec "$@""#);
    }
    if options.apt_get {
        // A successful install drops `git` and `ssh` stubs next to it, as a real one puts them on PATH.
        let install = if options.install_fails {
            "exit 100".to_owned()
        } else {
            format!(r#"for tool in git ssh; do /usr/bin/printf '#!/bin/sh\n' > "{bin}/$tool"; /usr/bin/chmod 755 "{bin}/$tool"; done"#)
        };
        stub(&bin, "apt-get", &format!("echo \"apt-get $*\" >> \"{log}\"\n[ \"$1\" = install ] || exit 0\n{install}"));
    }
    GitStubs { bin: dir, log }
}
async fn run_git_client_script(stubs: &GitStubs) -> Ran {
    run(git_client_script(), &[("PATH", stubs.bin.path())]).await
}

/// git and ssh missing: root installs them with apt (no recommends) and the script succeeds
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn root_installs_git_and_ssh_with_apt() {
    let stubs = git_stubs(GitStubsOptions { uid: 0, sudo: false, apt_get: true, install_fails: false }).await;
    let ran = run_git_client_script(&stubs).await;
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(ran.out.contains("Installing git and the SSH client"), "{}", ran.out);
    assert!(re!("^apt-get install -y -q --no-install-recommends git openssh-client$", "m").test(&read(&stubs.log).await));
}

/// a non-root user installs git through sudo -n; without sudo the script says why it cannot
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn a_non_root_user_installs_git_through_sudo() {
    let with_sudo = git_stubs(GitStubsOptions { uid: 1000, sudo: true, apt_get: true, install_fails: false }).await;
    assert_eq!(run_git_client_script(&with_sudo).await.code, 0);
    let without = git_stubs(GitStubsOptions { uid: 1000, sudo: false, apt_get: true, install_fails: false }).await;
    let ran = run_git_client_script(&without).await;
    assert_eq!(ran.code, 1);
    assert!(ran.out.contains("no root access"), "{}", ran.out);
}

/// a stopped setup script ends what it runs through sudo, and what it pipes there arrives
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn a_stopped_setup_script_ends_what_it_runs_through_sudo() {
    let stubs = git_stubs(GitStubsOptions { uid: 1000, sudo: true, apt_get: false, install_fails: false }).await;
    stub(stubs.bin.path(), "apt-get", "echo started; (/bin/sleep 3; echo survived)");
    let env = [("PATH".to_owned(), stubs.bin.path().to_owned())].into_iter().collect();
    let stdio = [Stdio::Ignore, Stdio::Pipe, Stdio::Ignore].into();
    let child = spawn("/bin/sh", &["-c", &git_client_script()], SpawnOptions { env: Some(env), detached: true, stdio, ..Default::default() }).unwrap();
    let closed = child.close_event();
    let output = rt::readline::create_interface(&child.stdout());
    let mut lines = output.lines();
    while lines.next().await.unwrap().unwrap() != "started" {}
    child.kill(SIGTERM);
    // stdout closes only once nothing the script started holds it.
    closed.await.unwrap();
    assert!(lines.next().await.is_none());

    let swap = swap_stubs(1000, 100 * 1024 * 1024).await;
    stub(&swap.bin, "true", "exit 0");
    stub(&swap.bin, "sudo", r#"shift; exec "$@""#);
    let ran = swap.run().await;
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert_eq!(read(&swap.at("fstab")).await, format!("{} none swap sw 0 0\n", swap.at("swapfile")));
}

/// a failed install refreshes the package lists, retries, then fails with a message; no package manager fails too
#[rt::test]
async fn a_failed_git_install_is_retried_then_fails() {
    let failing = git_stubs(GitStubsOptions { uid: 0, sudo: false, apt_get: true, install_fails: true }).await;
    let failed = run_git_client_script(&failing).await;
    assert_eq!(failed.code, 1);
    assert!(failed.out.contains("Installing git and the SSH client failed"), "{}", failed.out);
    let log = read(&failing.log).await;
    let verbs: Vec<Option<&str>> = log.trim().split('\n').map(|line| line.split(' ').nth(1)).collect();
    assert_eq!(verbs, [Some("install"), Some("update"), Some("install")]);
    let none = git_stubs(GitStubsOptions { uid: 0, sudo: false, apt_get: false, install_fails: false }).await;
    let missing = run_git_client_script(&none).await;
    assert_eq!(missing.code, 1);
    assert!(missing.out.contains("no known package manager"), "{}", missing.out);
}

#[derive(Default)]
struct NodeStubsOptions {
    node: bool,
    mise_fails: bool,
    mise_needs_libatomic: bool,
    apt_fails: bool,
}
struct NodeStubs {
    home: TempDir,
    bin: String,
    log: String,
}
impl NodeStubs {
    fn at(&self, file: &str) -> String {
        join(&[self.home.path(), file])
    }
    async fn run(&self, system_packages: bool) -> Ran {
        run(node_script(NodeScriptOptions { system_packages }), &[("HOME", self.home.path()), ("PATH", &self.bin)]).await
    }
}
/// A home and a PATH of stubs for [`node_script`]: `grep`, and `mise` (logging its calls), whose `use -g node@lts` puts `node` and `npm`
/// stubs in its shims dir. `node: true` puts them on PATH first.
async fn node_stubs(options: NodeStubsOptions) -> NodeStubs {
    let dir = temp_dir("orq-node-home-");
    let home = dir.path().to_owned();
    let bin = join(&[&home, "stubs"]);
    fs::mkdir(&bin, MkdirOptions::default()).await.unwrap();
    let log = join(&[&home, "mise.log"]);
    fs::symlink("/bin/grep", &join(&[&bin, "grep"])).await.unwrap();
    let shims = join(&[&home, ".local", "share", "mise", "shims"]);
    fs::symlink("/usr/bin/env", &join(&[&bin, "env"])).await.unwrap();
    let libatomic = join(&[&home, "libatomic-installed"]);
    stub(&bin, "id", "echo 0");
    let apt = if options.apt_fails { "exit 100".to_owned() } else { format!(r#"[ "$1" != install ] || : > "{libatomic}""#) };
    stub(&bin, "apt-get", &format!("echo \"apt-get $*\" >> \"{log}\"\n{apt}"));
    let install = if options.mise_fails {
        "exit 1".to_owned()
    } else {
        let needs = if options.mise_needs_libatomic { format!(r#"[ -e "{libatomic}" ] || exit 127; "#) } else { String::new() };
        let tools = format!(r#"for tool in node npm; do /usr/bin/printf '#!/bin/sh\n' > "{shims}/$tool"; /bin/chmod 755 "{shims}/$tool"; done"#);
        format!(r#"{needs}/bin/mkdir -p "{shims}"; {tools}"#)
    };
    stub(&bin, "mise", &format!("echo \"mise $*\" >> \"{log}\"\n{install}"));
    if options.node {
        for tool in ["node", "npm"] {
            stub(&bin, tool, "exit 0");
        }
    }
    NodeStubs { home: dir, bin, log }
}

/// Node.js already on PATH: the node script changes nothing
#[rt::test]
async fn node_already_there_changes_nothing() {
    let stubs = node_stubs(NodeStubsOptions { node: true, ..Default::default() }).await;
    let ran = stubs.run(false).await;
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(ran.out.contains("Node.js is installed"), "{}", ran.out);
    assert!(fs::read_file(&stubs.log).await.is_err(), "mise is never called");
    assert!(fs::read_file(&stubs.at(".profile")).await.is_err());
}

/// no Node.js: mise installs the LTS globally and the profiles get its shims and npm's global bin, once; the package manager is left alone
#[rt::test]
async fn mise_installs_node_and_the_profiles_get_its_shims_once() {
    let stubs = node_stubs(NodeStubsOptions::default()).await;
    let first = stubs.run(false).await;
    assert_eq!(first.code, 0, "{}", first.out);
    assert!(first.out.contains("Installing Node.js LTS with mise"), "{}", first.out);
    assert_eq!(read(&stubs.log).await, "mise use -g node@lts\n");
    // A second run finds the shims and leaves the profiles as they are.
    assert_eq!(stubs.run(false).await.code, 0);
    for file in [".profile", ".bashrc", ".zshrc"] {
        let profile = read(&stubs.at(file)).await;
        assert_eq!(profile.matches(".local/share/mise/shims").count(), 1, "{file}");
        assert_eq!(profile.matches(".npm-global/bin").count(), 1, "{file}");
    }
}

/// no Node.js where system packages may be installed: libatomic goes in first, as Node.js cannot start without it
#[rt::test]
async fn libatomic_goes_in_before_node() {
    let stubs = node_stubs(NodeStubsOptions { mise_needs_libatomic: true, ..Default::default() }).await;
    let ran = stubs.run(true).await;
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(re!("^apt-get install .*libatomic1$", "m").test(&read(&stubs.log).await));
}

/// libatomic that cannot be installed does not stop the Node.js install: an image may have it already
#[rt::test]
async fn a_failed_libatomic_install_does_not_stop_node() {
    let stubs = node_stubs(NodeStubsOptions { apt_fails: true, ..Default::default() }).await;
    let ran = stubs.run(true).await;
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(re!("^mise use -g node@lts$", "m").test(&read(&stubs.log).await));
}

/// a Node.js without corepack gets it from npm, and pnpm is on the PATH of the install after it
#[rt::test]
async fn corepack_comes_from_npm_where_node_lacks_it() {
    let stubs = node_stubs(NodeStubsOptions { node: true, ..Default::default() }).await;
    let (bin, log) = (&stubs.bin, &stubs.log);
    fs::symlink("/bin/mkdir", &join(&[bin, "mkdir"])).await.unwrap();
    // npm puts corepack in its prefix; corepack puts pnpm in the install directory it is given.
    stub(bin, "pnpm.src", &format!(r#"echo "pnpm $*" >> "{log}""#));
    stub(bin, "corepack.src", &format!(r#"[ "$1" != enable ] || /bin/cp "{bin}/pnpm.src" "$3/pnpm""#));
    let npm = format!("echo \"npm $1 $2\" >> \"{log}\"\n/bin/cp \"{bin}/corepack.src\" \"$HOME/.npm-global/bin/corepack\"");
    stub(bin, "npm", &npm);
    for command in plan(&[("pnpm-lock.yaml", "")]).commands {
        let ran = run(command.script, &[("HOME", stubs.home.path()), ("PATH", bin)]).await;
        assert_eq!(ran.code, 0, "{}: {}", command.label, ran.out);
    }
    assert_eq!(read(log).await, "npm install -g\npnpm install --frozen-lockfile\n");
}

/// a failed Node.js install fails the node script
#[rt::test]
async fn a_failed_node_install_fails_the_script() {
    let stubs = node_stubs(NodeStubsOptions { mise_fails: true, ..Default::default() }).await;
    assert_ne!(stubs.run(false).await.code, 0);
}

struct SwapStubs {
    dir: TempDir,
    bin: String,
    log: String,
}
impl SwapStubs {
    fn at(&self, file: &str) -> String {
        join(&[self.dir.path(), file])
    }
    async fn run(&self) -> Ran {
        run(swap_script(8, &self.at("swapfile"), &self.at("fstab")), &[("PATH", &self.bin)]).await
    }
    async fn assert_unchanged(&self) {
        for file in ["swapfile", "fstab"] {
            assert_eq!(fs::read_file(&self.at(file)).await.unwrap_err().code(), Some("ENOENT"), "{file}");
        }
    }
}
/// A dir for [`swap_script`]: its swapfile and fstab, and a PATH of stubs: `id` reports `uid`, `df` reports `avail_kib` free, `swapon`
/// lists the swap once one was turned on (logging its calls), `fallocate` and `mkswap` log theirs; the rest are the real tools.
async fn swap_stubs(uid: i64, avail_kib: i64) -> SwapStubs {
    let temp = temp_dir("orq-swap-");
    let dir = temp.path().to_owned();
    let bin = join(&[&dir, "stubs"]);
    fs::mkdir(&bin, MkdirOptions::default()).await.unwrap();
    let log = join(&[&dir, "calls.log"]);
    let on = join(&[&dir, "swap-on"]);
    for tool in ["awk", "chmod", "dirname", "grep", "rm", "tee"] {
        let found = ["/usr/bin", "/bin"].map(|parent| join(&[parent, tool])).into_iter().find(|path| fs::sync::exists(path)).unwrap();
        fs::symlink(&found, &join(&[&bin, tool])).await.unwrap();
    }
    stub(&bin, "id", &format!("echo {uid}"));
    let df = format!(r#"echo 'Filesystem 1024-blocks Used Available Capacity Mounted'; echo "/dev/sda1 100 0 {avail_kib} 0% /""#);
    stub(&bin, "df", &df);
    let listing = format!(r#"if [ "$1" = --noheadings ]; then [ -e "{on}" ] && echo "{dir}/swapfile file 8G 0B -2"; exit 0; fi"#);
    stub(&bin, "swapon", &format!("echo \"swapon $*\" >> \"{log}\"\n{listing}\n: > \"{on}\""));
    stub(&bin, "fallocate", &format!("echo \"fallocate $*\" >> \"{log}\"\n: > \"$3\""));
    stub(&bin, "mkswap", &format!("echo \"mkswap $*\" >> \"{log}\""));
    SwapStubs { dir: temp, bin, log }
}

/// a box without swap gets a swapfile, listed in fstab once; a box with swap is left alone
#[rt::test]
async fn a_box_without_swap_gets_a_swapfile_once() {
    let stubs = swap_stubs(0, 100 * 1024 * 1024).await;
    let first = stubs.run().await;
    assert_eq!(first.code, 0, "{}", first.out);
    let swapfile = stubs.at("swapfile");
    assert_eq!(fs::stat(&swapfile).await.unwrap().mode & 0o777, 0o600);
    let log = read(&stubs.log).await;
    let calls: Vec<&str> = log.trim().split('\n').filter(|call| !call.starts_with("swapon --noheadings")).collect();
    assert_eq!(calls, [format!("fallocate -l 8G {swapfile}"), format!("mkswap {swapfile}"), format!("swapon {swapfile}")]);
    assert_eq!(read(&stubs.at("fstab")).await, format!("{swapfile} none swap sw 0 0\n"));
    let again = stubs.run().await;
    assert_eq!(again.code, 0, "{}", again.out);
    let allocations = read(&stubs.log).await.lines().filter(|line| line.starts_with("fallocate ")).count();
    assert_eq!(allocations, 1, "existing swap is not allocated again");
    assert_eq!(read(&stubs.at("fstab")).await, format!("{swapfile} none swap sw 0 0\n"));
}

/// no root access or too little disk skips swap successfully without changing files
#[rt::test]
async fn no_root_or_too_little_disk_skips_swap() {
    let user = swap_stubs(1000, 100 * 1024 * 1024).await;
    assert_eq!(user.run().await.code, 0);
    user.assert_unchanged().await;
    let small = swap_stubs(0, 20 * 1024 * 1024).await;
    assert_eq!(small.run().await.code, 0);
    small.assert_unchanged().await;
}

/// a box's swap is its memory, from 1 to 8 GiB
#[test]
fn a_boxs_swap_is_its_memory() {
    let gib = 1024.0 * 1024.0 * 1024.0;
    assert_eq!(box_swap_gi_b(512.0 * 1024.0 * 1024.0), 1);
    assert_eq!(box_swap_gi_b(7.56 * gib), 8);
    assert_eq!(box_swap_gi_b(4.0 * gib), 4);
    assert_eq!(box_swap_gi_b(64.0 * gib), 8);
}
