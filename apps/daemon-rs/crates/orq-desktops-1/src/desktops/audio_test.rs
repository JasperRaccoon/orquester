//! Port of apps/daemon/src/desktops/audio.test.ts
use super::super::host_status::{parse_ffmpeg_opus_encoder, parse_ffmpeg_pulse_input};
use super::*;
use rt::fs::{MkdirOptions, constants, sync};
use rt::process::{SIGTERM, SpawnSyncOptions, spawn_sync};
use rt::stream::PassThrough;
use rt::testing::temp_dir;
use rt::time::advance;
use rt::{Deferred, path};
use std::ops::Deref;

fn fixture() -> Vec<u8> {
    rt::testing::fixture_bytes("desktops/__fixtures__/tone-440hz-200ms.opus.ogg")
}

/// Resolved once its condition holds; [`Waiters::poke`] after every change.
#[derive(Default)]
struct Waiters(RefCell<Vec<(Rc<dyn Fn() -> bool>, Deferred<()>)>>);
impl Waiters {
    async fn until(&self, check: impl Fn() -> bool + 'static) {
        if check() {
            return;
        }
        let done = Deferred::new();
        self.0.borrow_mut().push((Rc::new(check), done.clone()));
        done.promise().await;
    }
    fn poke(&self) {
        self.0.borrow_mut().retain(|(check, done)| !(check() && done.resolve(())));
    }
}

/// A sink that records everything and lets a test await a condition on what it saw.
#[derive(Default)]
struct FakeSink {
    states: RefCell<Vec<DesktopAudioStateMessage>>,
    packets: RefCell<Vec<Bytes>>,
    closed: Cell<bool>,
    buffered: Cell<usize>,
    waiters: Waiters,
}
impl DesktopAudioSink for FakeSink {
    fn send(&self, packet: Bytes) -> Result<()> {
        self.packets.borrow_mut().push(packet);
        self.waiters.poke();
        Ok(())
    }
    fn buffered_amount(&self) -> usize {
        self.buffered.get()
    }
    fn send_state(&self, state: &DesktopAudioStateMessage) -> Result<()> {
        self.states.borrow_mut().push(state.clone());
        self.waiters.poke();
        Ok(())
    }
    fn close(&self) {
        self.closed.set(true);
        self.waiters.poke();
    }
}
fn sink() -> Rc<FakeSink> {
    Rc::default()
}
impl FakeSink {
    fn audio(&self) -> Vec<DesktopAudioAvailability> {
        self.states.borrow().iter().map(|state| state.audio).collect()
    }
    fn reason(&self, at: usize) -> String {
        self.states.borrow()[at].reason.clone().unwrap_or_default()
    }
}
const AVAILABLE: DesktopAudioAvailability = DesktopAudioAvailability::Available;
const UNAVAILABLE: DesktopAudioAvailability = DesktopAudioAvailability::Unavailable;

/// Collects `on_encoder_exit` calls and lets a test await the next one.
#[derive(Default)]
struct ExitRecorder {
    exits: RefCell<Vec<(String, DesktopAudioEncoderExit)>>,
    waiters: Waiters,
}
impl ExitRecorder {
    fn hook(self: &Rc<Self>) -> Option<Rc<dyn Fn(&str, DesktopAudioEncoderExit)>> {
        let recorder = self.clone();
        Some(Rc::new(move |desktop_id, exit| {
            recorder.exits.borrow_mut().push((desktop_id.to_owned(), exit));
            recorder.waiters.poke();
        }))
    }
    /// Resolve once `count` exits in total have been recorded.
    async fn until(self: &Rc<Self>, count: usize) {
        let recorder = self.clone();
        self.waiters.until(move || recorder.exits.borrow().len() >= count).await;
    }
}

struct FakeEncoder {
    child: DesktopAudioEncoderProcess,
    stdout: PassThrough,
    stderr: PassThrough,
}
impl FakeEncoder {
    /// Its `kill` ends it at once, by the signal.
    fn new() -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
            let (this, stdout, stderr) = (this.clone(), PassThrough::new(), PassThrough::new());
            let child = ChildProcess::from_parts(ChildParts {
                stdout: Some(stdout.clone().into()),
                stderr: Some(stderr.clone().into()),
                kill: Some(Rc::new(move |signal| {
                    if let Some(this) = this.upgrade() {
                        this.child.emit_close(None, Some(signal));
                    }
                    true
                })),
                ..Default::default()
            });
            Self { child, stdout, stderr }
        })
    }
}

type Encoders = Rc<RefCell<Vec<Rc<FakeEncoder>>>>;
fn fake_spawner() -> (Encoders, Option<DesktopAudioSpawn>) {
    let encoders = Encoders::default();
    let spawned = encoders.clone();
    let spawn: DesktopAudioSpawn = Rc::new(move |_| {
        let encoder = FakeEncoder::new();
        spawned.borrow_mut().push(encoder.clone());
        encoder.child.clone()
    });
    (encoders, Some(spawn))
}

/// A hub shut down when the test ends.
struct TestHub(Rc<DesktopAudioHub>);
impl Deref for TestHub {
    type Target = DesktopAudioHub;
    fn deref(&self) -> &DesktopAudioHub {
        &self.0
    }
}
impl Drop for TestHub {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}
fn hub(options: DesktopAudioHubOptions) -> TestHub {
    TestHub(DesktopAudioHub::new(options))
}

/// "no ffmpeg: the sink hears audio unavailable and nothing spawns"
#[rt::test]
async fn no_ffmpeg_the_sink_hears_audio_unavailable() {
    let audio = hub(DesktopAudioHubOptions::default());
    let sink = sink();
    let unsubscribe = audio.subscribe("d1", "/run/d1/pulse/native", sink.clone(), None);
    assert_eq!(sink.audio(), [UNAVAILABLE]);
    assert!(sink.reason(0).contains("ffmpeg"));
    unsubscribe.off();
}

/// "one encoder per desktop: framed packets with seq fan out; a backed-up sink is skipped"
#[rt::test(paused)]
async fn one_encoder_per_desktop_framed_packets_fan_out() {
    let (encoders, spawn) = fake_spawner();
    let recorder = Rc::<ExitRecorder>::default();
    let audio = hub(DesktopAudioHubOptions { stop_grace_ms: Some(100), on_encoder_exit: recorder.hook(), ..Default::default() });

    let (fast, slow) = (sink(), sink());
    slow.buffered.set(64 * 1024);
    let off_fast = audio.subscribe("d1", "/run/d1/pulse/native", fast.clone(), spawn.clone());
    let off_slow = audio.subscribe("d1", "/run/d1/pulse/native", slow.clone(), spawn.clone());
    assert_eq!(encoders.borrow().len(), 1);
    let encoder = encoders.borrow()[0].clone();
    encoder.stdout.write(fixture());
    assert_eq!(fast.packets.borrow().len(), 21);
    let available = r#"[{"type":"state","audio":"available","sampleRate":48000,"channels":2,"frameMs":10}]"#;
    assert_eq!(rt::json::stringify(&*fast.states.borrow()), available);
    assert_eq!(rt::json::stringify(&*slow.states.borrow()), available);
    for (seq, packet) in fast.packets.borrow().iter().enumerate() {
        assert_eq!(packet[..4], [1, 0, 0, 0]);
        assert_eq!(packet[4..8], (seq as u32).to_be_bytes());
    }
    // Digest of the 21 audio page bodies in the captured ffmpeg fixture, excluding OpusHead and OpusTags. Keep this oracle independent of the
    // production splitter.
    let bodies: Vec<u8> = fast.packets.borrow().iter().flat_map(|packet| packet[8..].to_vec()).collect();
    assert_eq!(rt::crypto::sha256_hex(&bodies), "a474ea88feced6449ce851f9c0ba7852a64eba21a3ab732b016a8ec4ce049707");
    assert_eq!(slow.packets.borrow().len(), 0);

    // Leaving and rejoining within the grace keeps the same encoder.
    off_fast.off();
    off_slow.off();
    let off_again = audio.subscribe("d1", "/run/d1/pulse/native", sink(), spawn);
    assert_eq!(encoders.borrow().len(), 1);
    assert!(!encoder.child.killed());
    assert!(recorder.exits.borrow().is_empty());

    // The last subscriber leaving stops the encoder after the grace, with SIGKILL.
    off_again.off();
    off_again.off(); // idempotent
    advance(99).await;
    assert!(!encoder.child.killed(), "the encoder survives the grace period");
    advance(1).await;
    recorder.until(1).await;
    assert_eq!(*recorder.exits.borrow(), [("d1".to_owned(), DesktopAudioEncoderExit { code: None, signal: Some(SIGKILL), expected: true })]);
    assert!(encoder.child.killed());
}

/// "an encoder that keeps failing restarts with backoff, then reports unavailable with the reason"
#[rt::test(paused)]
async fn an_encoder_that_keeps_failing_restarts_with_backoff_then_reports_unavailable() {
    let (encoders, spawn) = fake_spawner();
    let recorder = Rc::<ExitRecorder>::default();
    let audio = hub(DesktopAudioHubOptions { restart_backoff_ms: Some(vec![5, 10]), on_encoder_exit: recorder.hook(), ..Default::default() });
    let sink = sink();
    audio.subscribe("d1", "/run/d1/pulse/native", sink.clone(), spawn.clone());
    for (attempt, delay) in [5, 10, 10].into_iter().enumerate() {
        let encoder = encoders.borrow()[attempt].clone();
        encoder.stderr.write("Connection refused: pulse is gone\n");
        encoder.child.emit_close(Some(1), None);
        if attempt < 2 {
            advance(delay - 1).await;
            assert_eq!(encoders.borrow().len(), attempt + 1, "restart waits for the backoff");
            advance(1).await;
        }
    }
    assert_eq!(sink.audio(), [AVAILABLE, UNAVAILABLE]);
    assert!(rt::re!("code 1.*Connection refused: pulse is gone").test(&sink.reason(1)));
    assert!(recorder.exits.borrow().len() >= 3);
    assert!(recorder.exits.borrow().iter().all(|(_, exit)| !exit.expected && exit.code == Some(1)));

    // A new subscriber hears the current state.
    let late = self::sink();
    audio.subscribe("d1", "/run/d1/pulse/native", late.clone(), spawn);
    assert_eq!(late.audio()[0], UNAVAILABLE);

    // stop_desktop ends the streams and the retries.
    audio.stop_desktop("d1");
    assert!(sink.closed.get());
    assert!(late.closed.get());
}

/// "an encoder that starts without its streams (no free file descriptors) is retried like one that failed"
#[rt::test(paused)]
async fn an_encoder_that_starts_without_its_streams_is_retried() {
    let children = Rc::<RefCell<Vec<DesktopAudioEncoderProcess>>>::default();
    let spawned = children.clone();
    let spawn: DesktopAudioSpawn = Rc::new(move |_| {
        let child = ChildProcess::from_parts(ChildParts::default());
        spawned.borrow_mut().push(child.clone());
        child
    });
    let audio = hub(DesktopAudioHubOptions { restart_backoff_ms: Some(vec![5]), ..Default::default() });
    let sink = sink();
    audio.subscribe("d1", "/run/d1/pulse/native", sink.clone(), Some(spawn));
    for attempt in 1..=3 {
        assert_eq!(children.borrow().len(), attempt);
        let child = children.borrow()[attempt - 1].clone();
        child.emit_error(Error::new("spawn ffmpeg EMFILE"));
        advance(5).await;
    }
    assert_eq!(sink.audio(), [AVAILABLE, UNAVAILABLE]);
    assert!(sink.reason(1).contains("EMFILE"));
}

/// "stopDesktop and shutdown kill encoders now; shutdown refuses new subscribers"
#[rt::test]
async fn stop_desktop_and_shutdown_kill_encoders_now() {
    let (encoders, spawn) = fake_spawner();
    let recorder = Rc::<ExitRecorder>::default();
    let audio = hub(DesktopAudioHubOptions { on_encoder_exit: recorder.hook(), ..Default::default() });
    let one = sink();
    audio.subscribe("d1", "/a/native", one.clone(), spawn.clone());
    audio.subscribe("d2", "/b/native", sink(), spawn.clone());
    audio.subscribe("d3", "/c/native", sink(), spawn.clone());
    audio.stop_desktop("d1");
    assert!(one.closed.get());
    recorder.until(1).await;
    assert_eq!(recorder.exits.borrow()[0].0, "d1");
    audio.shutdown();
    recorder.until(3).await;
    let mut exits: Vec<_> = recorder.exits.borrow().iter().map(|(id, exit)| (id.clone(), exit.expected, exit.signal)).collect();
    exits.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(exits, ["d1", "d2", "d3"].map(|id| (id.to_owned(), true, Some(SIGKILL))));
    let after = sink();
    audio.subscribe("d2", "/b/native", after.clone(), spawn);
    assert_eq!(after.audio()[0], UNAVAILABLE);
    assert_eq!(encoders.borrow().len(), 3);
    assert!(encoders.borrow().iter().all(|encoder| encoder.child.killed()));
}

// Integration: a throwaway PulseAudio with the desktop's null sink, real ffmpeg.

fn path_var() -> String {
    rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned())
}
fn on_path(name: &str) -> Option<String> {
    let path = rt::env::get("PATH").unwrap_or_default();
    let mut candidates = path.split(':').filter(|dir| !dir.is_empty()).map(|dir| path::join(&[dir, name]));
    candidates.find(|candidate| sync::access(candidate, constants::X_OK).is_ok())
}

fn ffmpeg_has_pulse_and_opus(ffmpeg: &str) -> bool {
    let listed = |what: &str| spawn_sync(ffmpeg, &["-hide_banner", what], SpawnSyncOptions::default()).map(|out| out.stdout_text()).unwrap_or_default();
    parse_ffmpeg_pulse_input(&listed("-devices")) && parse_ffmpeg_opus_encoder(&listed("-encoders"))
}

/// Processes killed when the test ends.
#[derive(Default)]
struct Killed(RefCell<Vec<(ChildProcess, Signal)>>);
impl Killed {
    /// Ends them now, and waits for it.
    async fn end(&self) {
        for (child, signal) in self.0.take().into_iter().rev() {
            child.kill(signal);
            _ = child.exited().await;
        }
    }
}
impl Drop for Killed {
    fn drop(&mut self) {
        for (child, _) in self.0.take() {
            child.kill(SIGKILL);
        }
    }
}

/// Start PulseAudio in `dir` and resolve with its socket once it exists (a watch, no polling).
async fn start_pulse(dir: &str, killed: &Killed) -> String {
    let runtime = path::join(&[dir, "pulse"]);
    sync::mkdir(&runtime, MkdirOptions::new().mode(0o700)).unwrap();
    let socket_path = path::join(&[&runtime, "native"]);
    let script = path::join(&[dir, "default.pa"]);
    let lines = [
        &format!("load-module module-native-protocol-unix socket={socket_path} auth-anonymous=1"),
        "load-module module-null-sink sink_name=orq",
        "set-default-sink orq",
        "",
    ];
    sync::write_file(&script, lines.join("\n")).unwrap();
    let env = [
        ("PATH", path_var()),
        ("HOME", dir.to_owned()),
        ("PULSE_RUNTIME_PATH", runtime.clone()),
        ("PULSE_STATE_PATH", path::join(&[dir, "state"])),
        ("XDG_RUNTIME_DIR", dir.to_owned()),
    ];
    let options = SpawnOptions {
        stdio: [Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into(),
        env: Some(env.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()),
        ..Default::default()
    };
    let args = ["-n", "-F", &script, "--daemonize=no", "--exit-idle-time=-1", "--use-pid-file=no", "--system=no"];
    let pulse = rt::process::spawn("pulseaudio", &args, options).unwrap();
    let stderr = Rc::<RefCell<String>>::default();
    let log = stderr.clone();
    pulse.stderr().on_data(move |chunk| log.borrow_mut().push_str(&String::from_utf8_lossy(chunk)));
    killed.0.borrow_mut().push((pulse.clone(), SIGTERM));

    let ready = Deferred::<std::result::Result<(), String>>::new();
    let (appeared, socket) = (ready.clone(), socket_path.clone());
    let look = move || {
        if sync::exists(&socket) {
            appeared.resolve(Ok(()));
        }
    };
    let on_change = look.clone();
    let watcher = rt::fs::watch(&runtime, Default::default(), move |_| on_change()).unwrap();
    let late = ready.clone();
    let timer = set_timeout(10_000, move || _ = late.resolve(Err("its socket did not appear".to_owned())));
    let exited = ready.clone();
    let on_exit = pulse.once_exit(move |code, _| _ = exited.resolve(Err(format!("it exited ({code:?})"))));
    look();
    let started = ready.promise().await;
    watcher.close();
    timer.clear();
    on_exit.off();
    started.unwrap_or_else(|why| panic!("pulseaudio: {why}: {}", stderr.borrow()));
    socket_path
}

fn tone(seconds: f64) -> Vec<u8> {
    let frames = (48_000.0 * seconds).round() as usize;
    let sample = |i: usize| ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin() * 0.5 * 32_767.0).round() as i16;
    (0..frames).flat_map(|i| [sample(i).to_le_bytes(), sample(i).to_le_bytes()].concat()).collect()
}

/// "integration: a tone in the desktop's sink arrives as Opus packets; the encoder stops after the grace"
#[rt::test]
async fn integration_a_tone_in_the_desktops_sink_arrives_as_opus_packets() {
    let Some(ffmpeg) = on_path("ffmpeg").filter(|ffmpeg| on_path("pulseaudio").is_some() && on_path("pacat").is_some() && ffmpeg_has_pulse_and_opus(ffmpeg))
    else {
        return eprintln!("skipped: needs pulseaudio, pacat and ffmpeg with pulse + libopus");
    };
    let dir = temp_dir("orq-pa-");
    let killed = Killed::default();
    let socket_path = start_pulse(&dir, &killed).await;

    let recorder = Rc::<ExitRecorder>::default();
    let logs = Rc::<RefCell<Vec<String>>>::default();
    let logged = logs.clone();
    let audio = hub(DesktopAudioHubOptions {
        ffmpeg_path: Some(ffmpeg),
        stop_grace_ms: Some(200),
        on_encoder_exit: recorder.hook(),
        log: Some(Rc::new(move |message, _| logged.borrow_mut().push(message.to_owned()))),
        ..Default::default()
    });
    let sink = sink();
    let unsubscribe = audio.subscribe("d1", &socket_path, sink.clone(), None);
    assert_eq!(sink.audio()[0], AVAILABLE);

    // Play `pcm` into the desktop's default sink (orq) with a fresh pacat.
    let play = |pcm: Vec<u8>| {
        let server = format!("--server=unix:{socket_path}");
        let options = SpawnOptions {
            stdio: [Stdio::Pipe, Stdio::Ignore, Stdio::Ignore].into(),
            env: Some(Env::from([("PATH".to_owned(), path_var()), ("HOME".to_owned(), dir.to_string())])),
            ..Default::default()
        };
        let args = [&server, "--playback", "--format=s16le", "--rate=48000", "--channels=2", "--raw", "--latency-msec=10"];
        let pacat = rt::process::spawn("pacat", &args, options).unwrap();
        killed.0.borrow_mut().push((pacat.clone(), SIGKILL));
        pacat.stdin().on_error(|_| {}); // killed with tone still queued in the pipe
        pacat.stdin().end_with(pcm);
        pacat
    };

    let is_loud = |packet: &Bytes| packet.len() - 8 > 40;
    // pacat drains its stream and exits at EOF, so the sink is idle again afterwards.
    play(tone(0.6)).exited().await.unwrap();
    let heard = sink.clone();
    sink.waiters.until(move || heard.packets.borrow().iter().filter(|packet| is_loud(packet)).count() >= 30).await;

    // After the first player drained, a fresh player still reaches the warm encoder.
    let mark = sink.packets.borrow().len();
    play(tone(0.3));
    let heard = sink.clone();
    sink.waiters.until(move || heard.packets.borrow()[mark..].iter().any(is_loud)).await;

    let packets = sink.packets.borrow().clone();
    for (seq, packet) in packets.iter().enumerate() {
        assert_eq!(packet[4..8], (seq as u32).to_be_bytes(), "seq increments per packet");
    }
    for packet in packets.iter().filter(|packet| is_loud(packet)) {
        assert_eq!(packet[0], 1);
        assert_eq!(packet[8] >> 3, 30, "CELT fullband 10 ms frames");
    }

    unsubscribe.off();
    recorder.until(1).await;
    assert!(recorder.exits.borrow()[0].1.expected);
    assert_eq!(*logs.borrow(), [""; 0]);
    killed.end().await;
}
