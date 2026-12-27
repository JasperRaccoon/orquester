//! Port of apps/daemon/src/boxes/remote/git-auth.test.ts
use super::*;
use crate::boxes::remote::handler_hub_test::HandlerHub;
use orq_api_5::api_pkg::BoxChannelSpec;
use orq_boxes_1::boxes::contracts::BoxChannelHandler;
use orq_boxes_remote_1::boxes::remote::exec::testing::box_record;
use orq_config_3::config_pkg::{StoredBox, StoredBoxProject};
use rt::abort::AbortSignal;
use rt::buffer::to_utf8;
use rt::crypto::{create_hash, generate_key_pair_ed25519, hmac_sha1, public_key_of, random_bytes};
use rt::fs::sync;
use rt::net::{self, Server, ServerOptions};
use rt::process::{ExecException, ExecFileOptions, ExecOutput, SIGTERM, SpawnOptions, Stdio, exec_file, spawn};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Env};
use std::collections::HashMap;

fn project() -> StoredBoxProject {
    StoredBoxProject { workspace: "acme".into(), name: "app".into(), path: "/srv/ws/acme/app".into(), ..Default::default() }
}
fn context_of(record: StoredBox) -> BoxRequestContext {
    BoxRequestContext { box_id: record.id.clone(), record: Rc::new(record) }
}
fn project_box() -> BoxRequestContext {
    context_of(box_record("box-1", |record| record.project = Some(Some(project()))))
}
fn temporary_box(edit: impl FnOnce(&mut StoredBox)) -> BoxRequestContext {
    context_of(box_record("box-2", |record| {
        record.purpose = "temporary".into();
        record.thread_id = Some(Some("t-1".into()));
        edit(record);
    }))
}

/// Registered on a hub double, with the accounts by workspace.
fn register(accounts: &[(&str, BoxGitAccount)]) -> HandlerHub {
    let accounts: Rc<HashMap<String, BoxGitAccount>> = Rc::new(accounts.iter().map(|(workspace, account)| ((*workspace).to_owned(), account.clone())).collect());
    let hub = HandlerHub::default();
    let workspace_account: WorkspaceAccount<BoxGitAccount> = Rc::new(move |workspace| {
        let account = accounts.get(workspace).cloned();
        Box::pin(async move { Ok(account) })
    });
    let known_hosts: BoxKnownHosts = Rc::new(|_, _| Box::pin(async { Ok(String::new()) }));
    register_box_git_auth(&hub, BoxGitAuthDeps { workspace_account, known_hosts, logger: None });
    hub
}

async fn exec(file: &str, args: &[&str], env: Option<Env>) -> Result<ExecOutput> {
    exec_file(file, args, ExecFileOptions { env, timeout: 30_000, ..Default::default() }).await
}
/// This process's env with `SSH_AUTH_SOCK`.
fn agent_env(path: &str) -> Option<Env> {
    let mut env = rt::env::all();
    env.insert("SSH_AUTH_SOCK".into(), path.to_owned());
    Some(env)
}

struct KeyFiles {
    key_path: String,
    public_key: String,
}
async fn keypair(dir: &TempDir, name: &str, type_: &str) -> KeyFiles {
    let key_path = dir.join(name);
    let comment = format!("orquester:{name}");
    let mut args = vec!["-q", "-t", type_];
    if type_ == "rsa" {
        args.extend(["-b", "2048"]);
    }
    args.extend(["-f", &key_path, "-N", "", "-C", &comment]);
    exec("ssh-keygen", &args, None).await.unwrap();
    let public_key = sync::read_file_to_string(&format!("{key_path}.pub")).unwrap().trim().to_owned();
    KeyFiles { key_path, public_key }
}
fn account(id: &str, key: &KeyFiles) -> BoxGitAccount {
    BoxGitAccount { id: id.into(), login: "octo".into(), public_key: key.public_key.clone(), key_path: key.key_path.clone(), ..Default::default() }
}

/// A Unix-socket ssh-agent; its server closes with it.
struct Agent {
    path: String,
    server: Server,
}
impl Drop for Agent {
    fn drop(&mut self) {
        self.server.close().detach();
    }
}
async fn agent_on(dir: &TempDir, serve: impl Fn(Duplex) + 'static) -> Agent {
    let path = dir.join(&format!("agent-{}.sock", buffer::to_hex(&random_bytes(4))));
    let server = net::create_server(ServerOptions::default(), move |socket| serve(socket.clone().into()));
    server.listen(path.as_str()).await.unwrap();
    Agent { path, server }
}
/// The agent the registered channel handler serves one box.
async fn agent_socket(dir: &TempDir, hub: &HandlerHub, context: BoxRequestContext) -> Agent {
    let handler: BoxChannelHandler = hub.channel(BoxChannelKind::SshAgent);
    agent_on(dir, move |socket| handler(context.clone(), BoxChannelSpec::SshAgent {}, socket).unwrap()).await
}
/// An agent with an explicit policy.
async fn policy_socket(dir: &TempDir, policy: SshAgentPolicy) -> Agent {
    agent_on(dir, move |socket| {
        let policy = policy.clone();
        serve_ssh_agent(socket, Box::new(move || Box::pin(async move { Ok(Some(policy)) })), None);
    })
    .await
}

/// One request on a connection of its own; the reply without its length.
async fn agent_request(path: &str, type_: u8, body: &[u8]) -> Vec<u8> {
    let socket = net::connected(path).await.unwrap();
    let (reply, data) = (Deferred::new(), RefCell::new(Vec::new()));
    let done = reply.clone();
    socket.on_data(move |chunk| {
        let mut data = data.borrow_mut();
        data.extend_from_slice(chunk);
        if let Some(length) = data.first_chunk().map(|length| u32::from_be_bytes(*length) as usize)
            && data.len() >= 4 + length
        {
            done.resolve(data[4..4 + length].to_vec());
        }
    });
    socket.write(frame(type_, body));
    let reply = reply.promise().await;
    socket.end();
    reply
}

/// A user-authentication request as an SSH client asks its agent to sign it.
struct Userauth<'a> {
    session_id: &'a [u8],
    user: &'a str,
    algorithm: &'a str,
    key_blob: &'a [u8],
    host_key: Option<&'a [u8]>,
    method: Option<&'a str>,
    service: &'a str,
    trailing: &'a [u8],
}
impl<'a> Userauth<'a> {
    /// For user `git`, with an ed25519 key.
    fn new(session_id: &'a [u8], key_blob: &'a [u8]) -> Self {
        Self { session_id, user: "git", algorithm: "ssh-ed25519", key_blob, host_key: None, method: None, service: "ssh-connection", trailing: &[] }
    }
    fn data(&self) -> Vec<u8> {
        let method = self.method.unwrap_or(if self.host_key.is_some() { "publickey-hostbound-v00@openssh.com" } else { "publickey" });
        [
            ssh_string(self.session_id),
            vec![SSH_MSG_USERAUTH_REQUEST],
            ssh_string(self.user),
            ssh_string(self.service),
            ssh_string(method),
            vec![1],
            ssh_string(self.algorithm),
            ssh_string(self.key_blob),
            self.host_key.map(ssh_string).unwrap_or_default(),
            self.trailing.to_vec(),
        ]
        .concat()
    }
}
fn sign_request(key_blob: &[u8], data: &[u8], flags: u32) -> Vec<u8> {
    [ssh_string(key_blob), ssh_string(data), flags.to_be_bytes().to_vec()].concat()
}
/// `(algorithm, signature bytes)` of a sign response's body.
fn signature_of(body: &[u8]) -> (String, Vec<u8>) {
    let mut signature = SshReader(SshReader(body).string().unwrap());
    (to_utf8(signature.string().unwrap()), signature.string().unwrap().to_vec())
}

/// An ed25519 "server host key": its SSH blob and a signer over session ids.
struct HostKey {
    blob: Vec<u8>,
    private: KeyObject,
}
fn host_key() -> HostKey {
    let pair = generate_key_pair_ed25519();
    let x = base64::decode(pair.public_key.export_jwk()["x"].as_str().unwrap());
    HostKey { blob: [ssh_string("ssh-ed25519"), ssh_string(x)].concat(), private: pair.private_key }
}
impl HostKey {
    fn line(&self, name: &str) -> String {
        format!("{name} ssh-ed25519 {}", base64::encode(&self.blob))
    }
    fn sign(&self, data: &[u8]) -> Vec<u8> {
        [ssh_string("ssh-ed25519"), ssh_string(crypto::sign(None, data, &self.private).unwrap())].concat()
    }
}
fn session_bind(key: &[u8], session_id: &[u8], signature: &[u8], forwarding: bool) -> Vec<u8> {
    [ssh_string(SESSION_BIND_EXTENSION), ssh_string(key), ssh_string(session_id), ssh_string(signature), vec![forwarding.into()]].concat()
}

/// sshd runs a `ForceCommand` through the user's login shell: a service account's nologin refuses it.
fn login_shell_runs_commands() -> bool {
    !rt::re!(r"\/(nologin|false)$").test(&rt::os::user_info().unwrap().shell.unwrap_or_default())
}

// The agent through the registered channel

/// "ssh-add -L lists exactly the workspace account's key through the agent channel"
#[rt::test]
async fn ssh_add_lists_exactly_the_workspace_accounts_key() {
    let dir = temp_dir("orq-git-auth-");
    let (key, other) = (keypair(&dir, "acme", "ed25519").await, keypair(&dir, "other", "ed25519").await);
    let hub = register(&[("acme", account("acc-1", &key)), ("other", account("acc-2", &other))]);
    let agent = agent_socket(&dir, &hub, project_box()).await;
    assert_eq!(exec("ssh-add", &["-L"], agent_env(&agent.path)).await.unwrap().stdout.trim(), key.public_key);
}

/// "a temporary box gets no identity, and a sign request is refused"
#[rt::test]
async fn a_temporary_box_gets_no_identity() {
    let dir = temp_dir("orq-git-auth-");
    let key = keypair(&dir, "acme", "ed25519").await;
    let hub = register(&[("acme", account("acc-1", &key))]);
    // A stale project field must never let a temporary box borrow a workspace identity.
    let agent = agent_socket(&dir, &hub, temporary_box(|record| record.project = Some(Some(project())))).await;
    let error = exec("ssh-add", &["-L"], agent_env(&agent.path)).await.unwrap_err();
    let failed = error.downcast_ref::<ExecException>().unwrap();
    assert_eq!(failed.exit_code, Some(1));
    assert!(failed.stdout.contains("no identities"));
    let blob = public_key_blob(&key.public_key).unwrap().blob;
    let data = Userauth::new(&random_bytes(32), &blob).data();
    assert_eq!(agent_request(&agent.path, SSH_AGENTC_SIGN_REQUEST, &sign_request(&blob, &data, 0)).await[0], SSH_AGENT_FAILURE);
}

/// "ssh-keygen -Y sign through the agent is refused (ed25519, rsa)"
#[rt::test]
async fn ssh_keygen_sign_through_the_agent_is_refused() {
    for type_ in ["ed25519", "rsa"] {
        let dir = temp_dir("orq-git-auth-");
        let key = keypair(&dir, "acme", type_).await;
        let hub = register(&[("acme", account("acc-1", &key))]);
        let agent = agent_socket(&dir, &hub, project_box()).await;
        // Only the PUBLIC key is on the "box" side: ssh-keygen has to ask the agent, which must refuse an SSHSIG blob (it is no
        // user-authentication request).
        dir.write("box-key.pub", &format!("{}\n", key.public_key));
        dir.write("data.txt", "a commit to sign\n");
        let (public_only, data) = (dir.join("box-key.pub"), dir.join("data.txt"));
        assert!(exec("ssh-keygen", &["-Y", "sign", "-f", &public_only, "-n", "git", &data], agent_env(&agent.path)).await.is_err(), "{type_}");
        assert!(!sync::exists(&format!("{data}.sig")), "{type_}");
    }
}

// Real OpenSSH: a throwaway sshd on loopback

struct Sshd {
    port: u16,
    host_key_line: String,
    child: rt::process::ChildProcess,
}
impl Drop for Sshd {
    fn drop(&mut self) {
        self.child.kill(SIGTERM);
    }
}
/// A throwaway sshd on loopback (non-root) that accepts `authorized_key`; None when sshd cannot run here (the login tests then have
/// nothing to check).
async fn start_sshd(dir: &TempDir, authorized_key: &str) -> Option<Sshd> {
    let sshd = "/usr/sbin/sshd";
    if let Err(error) = exec(sshd, &["-V"], None).await
        && !error.prop("stderr").and_then(Value::as_str).is_some_and(|stderr| stderr.contains("OpenSSH"))
    {
        return None;
    }
    exec("ssh-keygen", &["-q", "-t", "ed25519", "-f", &dir.join("host_key"), "-N", ""], None).await.unwrap();
    let authorized_keys = dir.join("authorized_keys");
    dir.write("authorized_keys", &format!("{authorized_key}\n"));
    let probe = net::create_server(ServerOptions::default(), |_| {});
    probe.listen((0, "127.0.0.1")).await.unwrap();
    let port = probe.port();
    probe.close().await.unwrap();
    let config = [
        format!("HostKey {}", dir.join("host_key")),
        format!("PidFile {}", dir.join("sshd.pid")),
        format!("AuthorizedKeysFile {authorized_keys}"),
        "ListenAddress 127.0.0.1".into(),
        "StrictModes no".into(),
        "UsePAM no".into(),
        "PasswordAuthentication no".into(),
        "KbdInteractiveAuthentication no".into(),
        "PubkeyAuthentication yes".into(),
        "ForceCommand echo orq-box-ok".into(),
        String::new(),
    ];
    dir.write("sshd_config", &config.join("\n"));
    let args = ["-D", "-e", "-f", &dir.join("sshd_config"), "-p", &port.to_string()];
    let child = spawn(sshd, &args, SpawnOptions { stdio: [Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into(), ..Default::default() }).ok()?;
    let listening = Deferred::new();
    let (log, started) = (RefCell::new(String::new()), listening.clone());
    child.stderr.as_ref().unwrap().on_text(move |chunk| {
        log.borrow_mut().push_str(chunk);
        if log.borrow().contains("Server listening on") {
            started.resolve(true);
        }
    });
    let gone = listening.clone();
    child.on_exit(move |_, _| _ = gone.resolve(false));
    let failed = listening.clone();
    child.on_error(move |_| _ = failed.resolve(false));
    if !listening.promise().await {
        return None;
    }
    let host_key_line = sync::read_file_to_string(&dir.join("host_key.pub")).unwrap().split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    Some(Sshd { port, host_key_line, child })
}
impl Sshd {
    fn known_hosts_line(&self) -> String {
        format!("[127.0.0.1]:{} {}\n", self.port, self.host_key_line)
    }
}

/// `ssh -v` to the throwaway sshd as `user`, through the agent at `agent_path`: exit code, stdout, stderr.
async fn ssh_login(sshd: &Sshd, dir: &TempDir, agent_path: &str, user: &str) -> (Option<i64>, String, String) {
    // The CLIENT trusts the real sshd key (as the box's own known_hosts would); what the agent binds to is decided by the policy under
    // test.
    dir.write("client_known_hosts", &sshd.known_hosts_line());
    let known_hosts = format!("UserKnownHostsFile={}", dir.join("client_known_hosts"));
    let (port, identity_agent, target) = (sshd.port.to_string(), format!("IdentityAgent={agent_path}"), format!("{user}@127.0.0.1"));
    let mut args = vec!["-v", "-T", "-F", "/dev/null", "-p", &port];
    for option in ["BatchMode=yes", "StrictHostKeyChecking=yes", &known_hosts, "IdentityFile=none", &identity_agent, "PreferredAuthentications=publickey"] {
        args.extend(["-o", option]);
    }
    args.push(&target);
    match exec("ssh", &args, agent_env(agent_path)).await {
        Ok(output) => (Some(0), output.stdout, output.stderr),
        Err(error) => {
            let failed = error.downcast_ref::<ExecException>().unwrap();
            (failed.exit_code, failed.stdout.clone(), failed.stderr.clone())
        }
    }
}
async fn policy_for(key: &KeyFiles, user: &str, known_hosts: &str, port: u16) -> SshAgentPolicy {
    let identity = load_account_identity(&key.public_key, &key.key_path).await.expect("the test key loads");
    SshAgentPolicy { identity, user: user.into(), host_keys: trusted_host_keys("127.0.0.1", Some(port), known_hosts) }
}

/// "a real sshd login (session-bind + host-bound userauth) succeeds for the configured user (ed25519, rsa)"
#[rt::test]
async fn a_real_sshd_login_succeeds_for_the_configured_user() {
    for type_ in ["ed25519", "rsa"] {
        let dir = temp_dir("orq-git-auth-");
        let key = keypair(&dir, "acme", type_).await;
        let Some(sshd) = start_sshd(&dir, &key.public_key).await else { return };
        // sshd running unprivileged authenticates only its own user: that is "the git user" here.
        let user = rt::os::user_info().unwrap().username;
        let agent = policy_socket(&dir, policy_for(&key, &user, &sshd.known_hosts_line(), sshd.port).await).await;
        let (code, stdout, stderr) = ssh_login(&sshd, &dir, &agent.path, &user).await;
        assert!(rt::re!(r#"Authenticated to 127\.0\.0\.1 .* using "publickey""#).test(&stderr), "{stderr}");
        // The login is what this tests; the command after it runs through the user's login shell.
        if login_shell_runs_commands() {
            assert_eq!((code, stdout.as_str()), (Some(0), "orq-box-ok\n"), "{stderr}");
        }
    }
}

/// "a real sshd login is refused when the agent may sign only for another user, or the host key is not the git host's"
#[rt::test]
async fn a_real_sshd_login_is_refused_for_another_user_or_host_key() {
    let dir = temp_dir("orq-git-auth-");
    let key = keypair(&dir, "acme", "ed25519").await;
    let Some(sshd) = start_sshd(&dir, &key.public_key).await else { return };
    let user = rt::os::user_info().unwrap().username;
    // The server takes the key, but the agent signs only for "git"; then: the git host's known_hosts lists another key, so the bind is
    // refused, and so is every signature after it.
    let elsewhere = format!("{}\n", host_key().line(&format!("[127.0.0.1]:{}", sshd.port)));
    for (signs_for, known_hosts) in [("git", sshd.known_hosts_line()), (user.as_str(), elsewhere)] {
        let agent = policy_socket(&dir, policy_for(&key, signs_for, &known_hosts, sshd.port).await).await;
        let (code, _, stderr) = ssh_login(&sshd, &dir, &agent.path, &user).await;
        assert_eq!(code, Some(255), "{stderr}");
        assert!(rt::re!("Server accepts key: .*agent").test(&stderr), "{stderr}");
        assert!(rt::re!("agent refused operation|signing failed").test(&stderr), "{stderr}");
    }
}

// The restricted signer, message by message

async fn ed_policy(dir: &TempDir, known_hosts: &str) -> SshAgentPolicy {
    let key = keypair(dir, "acme", "ed25519").await;
    let identity = load_account_identity(&key.public_key, &key.key_path).await.unwrap();
    SshAgentPolicy { identity, user: "git".into(), host_keys: trusted_host_keys("github.com", None, known_hosts) }
}
fn ask(session: &SshAgentSession, type_: u8, body: &[u8]) -> Vec<u8> {
    session.reply(&[&[type_], body].concat())
}

/// "only a userauth request for the git user with the account key is signed"
#[rt::test]
async fn only_a_userauth_request_for_the_git_user_with_the_account_key_is_signed() {
    let dir = temp_dir("orq-git-auth-");
    let policy = ed_policy(&dir, "").await;
    let (blob, public_key) = (policy.identity.blob.clone(), public_key_of(&policy.identity.key));
    let session = SshAgentSession::new(Some(policy));
    let session_id = random_bytes(32);
    let request = || Userauth::new(&session_id, &blob);
    let ok = request().data();
    let reply = ask(&session, SSH_AGENTC_SIGN_REQUEST, &sign_request(&blob, &ok, 0));
    assert_eq!(reply[4], SSH_AGENT_SIGN_RESPONSE);
    assert!(crypto::verify(None, &ok, &public_key, &signature_of(&reply[5..]).1).unwrap(), "the signature is over the userauth request");

    let refused = |data: Vec<u8>, key_blob: &[u8]| {
        assert_eq!(ask(&session, SSH_AGENTC_SIGN_REQUEST, &sign_request(key_blob, &data, 0))[4], SSH_AGENT_FAILURE);
    };
    let bound_elsewhere = host_key().blob;
    for other in [
        Userauth { user: "octo", ..request() },
        Userauth { user: "root", ..request() },
        Userauth { service: "ssh-userauth", ..request() },
        Userauth { method: Some("hostbased"), ..request() },
        Userauth { algorithm: "rsa-sha2-256", ..request() },
        Userauth { trailing: &[0], ..request() },
        Userauth { session_id: &[], ..request() },
        // A host-bound request names a host key, but this connection was never bound.
        Userauth { host_key: Some(&bound_elsewhere), ..request() },
    ] {
        refused(other.data(), &blob);
    }
    // SSHSIG ("SSHSIG" magic, namespace, hash, message hash) and plain data.
    refused([b"SSHSIG".to_vec(), ssh_string("git"), ssh_string(""), ssh_string("sha512"), ssh_string(random_bytes(64))].concat(), &blob);
    refused(b"anything at all".to_vec(), &blob);
    // Another key named in the request.
    let stranger = public_key_blob(&keypair(&dir, "stranger", "ed25519").await.public_key).unwrap().blob;
    refused(Userauth { key_blob: &stranger, ..request() }.data(), &stranger);
    refused(Userauth { key_blob: &stranger, ..request() }.data(), &blob);
    assert_eq!(parse_userauth_request(&ok).unwrap().method, UserauthMethod::Publickey);
}

/// "session-bind: a known git-host key binds the connection; a wrong key, a bad signature or a forwarding bind are refused and poison it"
#[rt::test]
async fn session_bind_binds_a_known_host_key_and_poisons_on_anything_else() {
    let dir = temp_dir("orq-git-auth-");
    let github = host_key();
    let policy = ed_policy(&dir, &format!("{}\n", github.line("github.com"))).await;
    let blob = policy.identity.blob.clone();
    let new_session = || SshAgentSession::new(Some(policy.clone()));
    let bind = |session: &SshAgentSession, body: &[u8]| ask(session, SSH_AGENTC_EXTENSION, body)[4];
    let sign = |session: &SshAgentSession, request: Userauth| ask(session, SSH_AGENTC_SIGN_REQUEST, &sign_request(&blob, &request.data(), 0))[4];

    // Bound to github.com's key: signatures only for that session (and, host-bound, that key).
    let session_id = random_bytes(32);
    let request = || Userauth::new(&session_id, &blob);
    let good = new_session();
    assert_eq!(bind(&good, &session_bind(&github.blob, &session_id, &github.sign(&session_id), false)), SSH_AGENT_SUCCESS);
    assert_eq!(sign(&good, request()), SSH_AGENT_SIGN_RESPONSE);
    assert_eq!(sign(&good, Userauth { host_key: Some(&github.blob), ..request() }), SSH_AGENT_SIGN_RESPONSE);
    assert_eq!(sign(&good, Userauth { session_id: &random_bytes(32), ..request() }), SSH_AGENT_FAILURE);
    assert_eq!(sign(&good, Userauth { host_key: Some(&host_key().blob), ..request() }), SSH_AGENT_FAILURE);
    // One bind per connection.
    let again = random_bytes(32);
    assert_eq!(bind(&good, &session_bind(&github.blob, &again, &github.sign(&again), false)), SSH_AGENT_FAILURE);
    assert_eq!(sign(&good, request()), SSH_AGENT_FAILURE, "a refused bind poisons the connection");

    let mitm = host_key();
    for refused in [
        // A host key that is not the git host's (a correctly signed one).
        session_bind(&mitm.blob, &session_id, &mitm.sign(&session_id), false),
        // The git host's key, but a signature by another key.
        session_bind(&github.blob, &session_id, &mitm.sign(&session_id), false),
        // A forwarding bind (the agent forwarded on to another machine).
        session_bind(&github.blob, &session_id, &github.sign(&session_id), true),
    ] {
        let session = new_session();
        assert_eq!(bind(&session, &refused), SSH_AGENT_FAILURE);
        assert_eq!(sign(&session, request()), SSH_AGENT_FAILURE);
    }

    // Another extension.
    assert_eq!(bind(&new_session(), &ssh_string("query")), SSH_AGENT_FAILURE);

    // A revoked key binds nothing even when also listed as trusted.
    let line = github.line("github.com");
    let host_keys = trusted_host_keys("github.com", None, &format!("{line}\n@revoked {line}\n"));
    let revoked = SshAgentSession::new(Some(SshAgentPolicy { host_keys, ..policy.clone() }));
    assert_eq!(bind(&revoked, &session_bind(&github.blob, &session_id, &github.sign(&session_id), false)), SSH_AGENT_FAILURE);
}

/// "RSA userauth signatures honour the rsa-sha2-256/512 flags and must match the requested algorithm"
#[rt::test]
async fn rsa_userauth_signatures_honour_the_flags() {
    let dir = temp_dir("orq-git-auth-");
    let key = keypair(&dir, "acme", "rsa").await;
    let hub = register(&[("acme", account("acc-1", &key))]);
    let agent = agent_socket(&dir, &hub, project_box()).await;
    let blob = public_key_blob(&key.public_key).unwrap().blob;
    let public_key = public_key_of(&parse_ssh_private_key(&sync::read_file_to_string(&key.key_path).unwrap()).unwrap().key);
    let session_id = random_bytes(32);
    for (flags, algorithm, hash) in [(SSH_AGENT_RSA_SHA2_256, "rsa-sha2-256", "sha256"), (SSH_AGENT_RSA_SHA2_512, "rsa-sha2-512", "sha512"), (0, "ssh-rsa", "sha1")] {
        let data = Userauth { algorithm, ..Userauth::new(&session_id, &blob) }.data();
        let reply = agent_request(&agent.path, SSH_AGENTC_SIGN_REQUEST, &sign_request(&blob, &data, flags)).await;
        assert_eq!(reply[0], SSH_AGENT_SIGN_RESPONSE);
        let (name, raw) = signature_of(&reply[1..]);
        assert_eq!(name, algorithm);
        assert!(crypto::verify(Some(hash), &data, &public_key, &raw).unwrap(), "{algorithm} verifies");
    }
    let mismatch = Userauth { algorithm: "rsa-sha2-512", ..Userauth::new(&session_id, &blob) }.data();
    let reply = agent_request(&agent.path, SSH_AGENTC_SIGN_REQUEST, &sign_request(&blob, &mismatch, SSH_AGENT_RSA_SHA2_256)).await;
    assert_eq!(reply[0], SSH_AGENT_FAILURE);
    let add_identity = agent_request(&agent.path, 17, &ssh_string("ssh-ed25519")).await;
    assert_eq!(add_identity[0], SSH_AGENT_FAILURE);
    let identities = agent_request(&agent.path, SSH_AGENTC_REQUEST_IDENTITIES, &[]).await;
    assert_eq!(identities[1..5], [0, 0, 0, 1]);
}

/// "a key file that does not match the advertised public key is never offered"
#[rt::test]
async fn a_key_file_that_does_not_match_the_public_key_is_never_offered() {
    let dir = temp_dir("orq-git-auth-");
    let (key, other) = (keypair(&dir, "acme", "ed25519").await, keypair(&dir, "other", "ed25519").await);
    let hub = register(&[("acme", account("acc-1", &KeyFiles { key_path: other.key_path, public_key: key.public_key }))]);
    let agent = agent_socket(&dir, &hub, project_box()).await;
    assert_eq!(agent_request(&agent.path, SSH_AGENTC_REQUEST_IDENTITIES, &[]).await[1..5], [0, 0, 0, 0]);
}

/// "host-key signatures verify for ed25519, RSA and ECDSA keys (real ssh-keygen host keys)"
#[rt::test]
async fn host_key_signatures_verify_for_every_key_type() {
    let dir = temp_dir("orq-git-auth-");
    for (type_, bits) in [("ed25519", ""), ("rsa", "2048"), ("ecdsa", "256"), ("ecdsa", "384"), ("ecdsa", "521")] {
        let path = dir.join(&format!("host_{type_}_{bits}"));
        let mut args = vec!["-q", "-t", type_];
        if !bits.is_empty() {
            args.extend(["-b", bits]);
        }
        args.extend(["-f", &path, "-N", ""]);
        exec("ssh-keygen", &args, None).await.unwrap();
        let blob = public_key_blob(&sync::read_file_to_string(&format!("{path}.pub")).unwrap()).unwrap().blob;
        let name = format!("data_{type_}_{bits}");
        let session_id = random_bytes(32);
        dir.write(&name, &session_id);
        // An SSHSIG carries the raw signature in the same (algorithm, bytes) blob a session-bind does.
        exec("ssh-keygen", &["-Y", "sign", "-f", &path, "-n", "file", &dir.join(&name)], None).await.unwrap();
        let armored = sync::read_file_to_string(&dir.join(&format!("{name}.sig"))).unwrap();
        let sshsig = base64::decode(rt::re!(r"-----[^-]+-----|\s+", "g").replace(&armored, ""));
        // MAGIC(6) version(4) publickey namespace reserved hash_algorithm signature.
        let mut fields = SshReader(&sshsig[10..]);
        for _ in 0..3 {
            fields.string().unwrap();
        }
        let hash = to_utf8(fields.string().unwrap());
        let signature = fields.string().unwrap();
        let digest = create_hash(&hash).unwrap().update(&session_id).digest();
        let mut signed = [b"SSHSIG".to_vec(), ssh_string("file"), ssh_string(""), ssh_string(&hash), ssh_string(digest)].concat();
        assert!(verify_ssh_signature(&blob, &signed, signature), "{type_} {bits} verifies");
        signed.push(b'x');
        assert!(!verify_ssh_signature(&blob, &signed, signature), "{type_} {bits} rejects other data");
    }
}

// No token, ever; SSH-only git config

/// "git.credential answers nothing for every operation, host and box"
#[rt::test]
async fn git_credential_answers_nothing() {
    let dir = temp_dir("orq-git-auth-");
    let key = keypair(&dir, "acme", "ed25519").await;
    let credential = register(&[("acme", account("acc-1", &key))]).request("git.credential");
    // Stand-in for `orq-agent git-credential <op>`: forwards stdin to the "host" over a socket and prints the answer, as the real
    // helper does over its box link.
    let socket_path = dir.join("credential.sock");
    let context = Rc::new(RefCell::new(project_box()));
    let (asked, handler) = (context.clone(), credential.clone());
    let server = net::create_server(ServerOptions { allow_half_open: true, ..Default::default() }, move |socket| {
        let body = Rc::new(RefCell::new(String::new()));
        let text = body.clone();
        socket.on_text(move |chunk| text.borrow_mut().push_str(chunk));
        let (peer, asked, handler) = (socket.clone(), asked.clone(), handler.clone());
        socket.once_end(move || {
            let answer = handler(asked.borrow().clone(), rt::json::parse(&body.borrow()).unwrap(), AbortSignal::never());
            let peer = peer.clone();
            rt::spawn(async move { peer.end_with(answer.await.unwrap()["output"].as_str().unwrap()) }).detach();
        });
    });
    server.listen(socket_path.as_str()).await.unwrap();
    dir.write(
        "helper.mjs",
        &[
            "import { createConnection } from \"node:net\";",
            "let input = '';",
            "process.stdin.on('data', (c) => (input += c));",
            "process.stdin.on('end', () => {",
            &format!("  const socket = createConnection({}, () => socket.end(JSON.stringify({{ operation: process.argv[2], input }})));", rt::json::quote(&socket_path)),
            "  socket.pipe(process.stdout);",
            "});",
        ]
        .join("\n"),
    );
    let fill = async |input: &str| {
        let mut env = rt::env::all();
        for (name, value) in [("HOME", dir.path()), ("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_TERMINAL_PROMPT", "0")] {
            env.insert(name.into(), value.to_owned());
        }
        let helper = format!("credential.helper=!node {}", dir.join("helper.mjs"));
        let filling = exec_file(
            "git",
            &["-c", "credential.helper=", "-c", &helper, "credential", "fill"],
            ExecFileOptions { env: Some(env), cwd: Some(dir.path().to_owned()), ..Default::default() },
        );
        filling.child.as_ref().unwrap().stdin.as_ref().unwrap().end_with(input);
        match filling.await {
            Ok(output) => (Some(0), output.stdout),
            Err(error) => error.downcast_ref::<ExecException>().map(|failed| (failed.exit_code, failed.stdout.clone())).unwrap(),
        }
    };
    for input in ["protocol=https\nhost=github.com\npath=octo/app.git\n\n", "protocol=https\nhost=github.com\nusername=octo\n\n", "protocol=https\nhost=gitlab.com\n\n"] {
        let (code, stdout) = fill(input).await;
        assert_ne!(code, Some(0));
        assert!(!stdout.contains("password="));
    }
    *context.borrow_mut() = temporary_box(|_| {});
    assert_ne!(fill("protocol=https\nhost=github.com\n\n").await.0, Some(0));
    for operation in ["get", "store", "erase"] {
        let params = json!({ "operation": operation, "input": "protocol=https\nhost=github.com\n" });
        assert_eq!(credential(project_box(), params, AbortSignal::never()).await.unwrap(), json!({ "output": "" }));
    }
    server.close().await.unwrap();
}

/// "boxGitConfig rewrites the account's HTTPS URLs to SSH (git applies it) and keeps only the git host's keys"
#[rt::test]
async fn box_git_config_rewrites_https_urls_and_keeps_only_the_git_hosts_keys() {
    let dir = temp_dir("orq-git-auth-");
    let github = BoxGitEndpoint { provider: GitProviderId::Github, login: "octo".into(), ..Default::default() };
    let salt = random_bytes(20);
    let hashed = format!("|1|{}|{}", base64::encode(&salt), base64::encode(hmac_sha1(&salt).update("github.com").digest()));
    let (user_key, other_host) = (host_key(), host_key());
    let key_of = |key: &HostKey| key.line("x").split_once(' ').unwrap().1.to_owned();
    let known_hosts = [user_key.line(&hashed), other_host.line("gitlab.com"), format!("@cert-authority *.github.com {}", key_of(&other_host)), String::new()].join("\n");
    let config = box_git_config(&github, &known_hosts).unwrap();
    let target = |host: &str, port: Option<u16>, prefix: &str, ssh_base: &str| BoxGitSshTarget {
        user: "git".into(),
        host: host.into(),
        port,
        https_prefixes: vec![prefix.into()],
        ssh_base: ssh_base.into(),
    };
    assert_eq!(config.target, target("github.com", None, "https://github.com/", "git@github.com:"));
    assert_eq!(config.entries, [BoxGitConfigEntry { key: "url.git@github.com:.insteadOf".into(), value: "https://github.com/".into() }]);
    let known: Vec<&str> = config.known_hosts.trim().split('\n').collect();
    assert_eq!(known[0], user_key.line("github.com"), "a hashed entry is kept, under the plain name");
    assert_eq!(known.len(), 4, "the user's key plus GitHub's three pinned keys");
    assert!(known.iter().all(|line| line.starts_with("github.com ")));
    assert!(!config.known_hosts.contains(&base64::encode(&other_host.blob)), "no other host's key, no CA");

    // git itself applies the rewrite (no network: `ls-remote --get-url` only expands the URL).
    let expand = async |gitconfig: &str, url: &str| {
        dir.write("gitconfig", gitconfig);
        let mut env = rt::env::all();
        for (name, value) in [("HOME", dir.path()), ("GIT_CONFIG_GLOBAL", &dir.join("gitconfig")), ("GIT_CONFIG_NOSYSTEM", "1")] {
            env.insert(name.into(), value.to_owned());
        }
        let options = ExecFileOptions { env: Some(env), cwd: Some(dir.path().to_owned()), ..Default::default() };
        exec_file("git", &["ls-remote", "--get-url", url], options).await.unwrap().stdout.trim().to_owned()
    };
    assert_eq!(expand(&config.gitconfig, "https://github.com/octo/app.git").await, "git@github.com:octo/app.git");
    assert_eq!(expand(&config.gitconfig, "https://gitlab.com/octo/app.git").await, "https://gitlab.com/octo/app.git");

    assert_eq!(box_clone_url(&github, "https://github.com/octo/app.git"), "git@github.com:octo/app.git");
    assert_eq!(box_clone_url(&github, "https://octo@github.com/octo/app"), "git@github.com:octo/app");
    assert_eq!(box_clone_url(&github, "git@github.com:octo/app.git"), "git@github.com:octo/app.git");
    assert_eq!(box_clone_url(&github, "https://gitlab.com/octo/app.git"), "https://gitlab.com/octo/app.git");

    let cloud = BoxGitEndpoint { provider: GitProviderId::BitbucketCloud, login: "nick".into(), ..Default::default() };
    assert_eq!(box_git_ssh_target(&cloud), Some(target("ssh.bitbucket.org", None, "https://bitbucket.org/", "git@ssh.bitbucket.org:")));
    assert_eq!(box_clone_url(&cloud, "https://bitbucket.org/ws/r.git"), "git@ssh.bitbucket.org:ws/r.git");

    let dc = BoxGitEndpoint {
        provider: GitProviderId::BitbucketServer,
        login: "jdoe".into(),
        base_url: Some("https://bb.corp.example/bitbucket/".into()),
        ssh_host: Some("bb.corp.example:7999".into()),
        ..Default::default()
    };
    let dc_config = box_git_config(&dc, &format!("[bb.corp.example]:7999 {}\nbb.corp.example {}\n", key_of(&user_key), key_of(&other_host))).unwrap();
    assert_eq!(dc_config.target, target("bb.corp.example", Some(7999), "https://bb.corp.example/bitbucket/scm/", "ssh://git@bb.corp.example:7999/"));
    assert_eq!(dc_config.known_hosts, format!("{}\n", user_key.line("[bb.corp.example]:7999")), "only the entry for that port");
    assert_eq!(box_clone_url(&dc, "https://jdoe@bb.corp.example/bitbucket/scm/KEY/repo.git"), "ssh://git@bb.corp.example:7999/KEY/repo.git");
    assert_eq!(box_clone_url(&dc, "https://bb.corp.example/bitbucket/scm/~jdoe/repo.git"), "ssh://git@bb.corp.example:7999/~jdoe/repo.git");
    assert_eq!(expand(&dc_config.gitconfig, "https://bb.corp.example/bitbucket/scm/KEY/repo.git").await, "ssh://git@bb.corp.example:7999/KEY/repo.git");

    // A Data Center instance with SSH off: no SSH endpoint, so nothing for the box.
    let no_ssh = BoxGitEndpoint { base_url: Some("https://bb.corp.example".into()), ssh_host: None, ..dc };
    assert_eq!(box_git_config(&no_ssh, ""), None);
}

/// "known_hosts host fields: patterns, negation, hashed names"
#[test]
fn known_hosts_host_fields() {
    assert!(known_hosts_field_matches("github.com,140.82.112.3", "github.com"));
    assert!(known_hosts_field_matches("*.github.com,github.com", "github.com"));
    assert!(!known_hosts_field_matches("*,!github.com", "github.com"));
    assert!(!known_hosts_field_matches("[github.com]:22", "github.com"));
    assert!(known_hosts_field_matches("[bb.corp]:7999", "[bb.corp]:7999"));
    assert!(!known_hosts_field_matches("bb.corp", "[bb.corp]:7999"));
    let salt = random_bytes(20);
    let hashed = |name: &str| format!("|1|{}|{}", base64::encode(&salt), base64::encode(hmac_sha1(&salt).update(name).digest()));
    assert!(known_hosts_field_matches(&hashed("[bb.corp]:7999"), "[bb.corp]:7999"));
    assert!(!known_hosts_field_matches(&hashed("bb.corp"), "[bb.corp]:7999"));
}

/// "workspaceAccountFromFiles reads the bound account from the daemon stores"
#[rt::test]
async fn workspace_account_from_files_reads_the_bound_account() {
    let dir = temp_dir("orq-git-auth-");
    let account = json!({
        "id": "acc-1", "label": "work", "provider": "github", "login": "octo", "gitName": "O", "gitEmail": "o@x", "publicKey": "ssh-ed25519 AAAA", "keyPath": "/k",
        "token": "t", "createdAt": "x"
    });
    dir.write("accounts.json", &json!({ "version": 1, "accounts": [account] }).to_string());
    let workspaces = json!([{ "name": "acme", "gitAccountId": "acc-1", "createdAt": "x" }, { "name": "solo", "createdAt": "x" }]);
    dir.write("workspaces.json", &json!({ "version": 1, "workspaces": workspaces }).to_string());
    let lookup = workspace_account_from_files::<BoxGitAccount>(WorkspaceAccountFiles {
        accounts_file: dir.join("accounts.json"),
        workspaces_meta_file: dir.join("workspaces.json"),
    });
    assert_eq!(lookup("acme").await.unwrap().unwrap().id, "acc-1");
    assert_eq!(lookup("solo").await.unwrap(), None);
    assert_eq!(lookup("missing").await.unwrap(), None);
}
