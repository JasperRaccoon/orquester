//! Port of apps/daemon/src/desktops/audio.ts
//!
//! Desktop audio (spec §8.1): one ffmpeg per desktop captures the desktop's PulseAudio `orq.monitor`, encodes 10 ms Opus frames into Ogg on
//! stdout, and the hub splits the pages into packets and fans each one out, framed with a per-desktop `seq`, to every subscribed audio
//! socket.
//!
//! ffmpeg is a disposable daemon child (not a tmux process): it starts on a desktop's first subscriber, stops 2 s after the last one leaves
//! (so a quick tab switch doesn't restart it), and restarts with backoff if it dies while subscribers remain.
//!
//! boxes: a VM desktop's ffmpeg runs IN its VM (its pulse server is there); the subscriber passes how to start it ([`DesktopAudioSpawn`])
//! and the hub treats that process exactly like a local one.
use super::ogg_opus::OggOpusSplitter;
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DESKTOP_AUDIO_HEADER_BYTES, DESKTOP_AUDIO_PACKET_OPUS, DesktopAudioAvailability, DesktopAudioStateMessage};
use rt::env::Env;
use rt::events::Subscription;
use rt::process::{ChildParts, ChildProcess, SIGKILL, Signal, SpawnOptions, Stdio};
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// One subscriber of a desktop's audio. The hub calls it without holding a borrow; it is told apart by identity (`Rc::ptr_eq`).
pub trait DesktopAudioSink {
    /// Send one framed binary audio packet (header + Opus). An error is ignored (the socket is closing).
    fn send(&self, packet: Bytes) -> Result<()>;
    /// Bytes queued on the socket; the hub skips this sink above 32 KiB.
    fn buffered_amount(&self) -> usize;
    /// Send a JSON state message. An error is ignored (the socket is closing).
    fn send_state(&self, state: &DesktopAudioStateMessage) -> Result<()>;
    /// End the stream (the desktop stopped). Without it the sink just stops receiving.
    fn close(&self) {}
}

/// An encoder process that exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopAudioEncoderExit {
    pub code: Option<i64>,
    pub signal: Option<Signal>,
    /// The hub killed it.
    pub expected: bool,
}

/// The encoder process as the hub uses it (`pid`, `stdout`, `stderr`, `kill`, `error` and `close`): a host ffmpeg child, or (boxes) an
/// ffmpeg in a VM, made with [`ChildProcess::from_parts`]. `close` comes after stdout has ended, like a child's.
pub type DesktopAudioEncoderProcess = ChildProcess;

/// boxes: starts `ffmpeg <args>` where the desktop runs (its VM). A failure is an `error` event.
pub type DesktopAudioSpawn = Rc<dyn Fn(Vec<String>) -> DesktopAudioEncoderProcess>;

/// Where a running desktop's sound comes from (what the manager's `audio_source` and the socket route's dependency return).
#[derive(Clone)]
pub enum DesktopAudioSource {
    /// Running with audio: its pulse socket and, in a VM, how to start the encoder there.
    Pulse { pulse_socket_path: String, spawn: Option<DesktopAudioSpawn> },
    /// `{ unavailable: reason }`: running without audio.
    Unavailable(String),
}

/// [`DesktopAudioHub::new`]'s options.
#[derive(Clone, Default)]
pub struct DesktopAudioHubOptions {
    /// Resolved ffmpeg binary, or `None` (audio unavailable).
    pub ffmpeg_path: Option<String>,
    pub log: Option<Rc<dyn Fn(&str, Option<&Error>)>>,
    /// Delay between the last unsubscribe and stopping the encoder. Default 2000 ms.
    pub stop_grace_ms: Option<i64>,
    /// Restart delays after consecutive unexpected exits; the last one repeats.
    pub restart_backoff_ms: Option<Vec<i64>>,
    /// Called whenever an encoder process exits, with the desktop's id; `expected` when the hub killed it.
    pub on_encoder_exit: Option<Rc<dyn Fn(&str, DesktopAudioEncoderExit)>>,
}

/// Queued bytes above which a sink misses packets (~250 ms of 96 kbit/s audio).
const DESKTOP_AUDIO_SINK_MAX_BUFFERED: usize = 32 * 1024;
const DEFAULT_STOP_GRACE_MS: i64 = 2000;
const DEFAULT_RESTART_BACKOFF_MS: &[i64] = &[250, 500, 1000, 2000, 5000];
/// Consecutive failed starts before subscribers are told audio is unavailable.
const FAILURES_BEFORE_UNAVAILABLE: i64 = 3;
/// UTF-16 units.
const STDERR_TAIL_BYTES: i64 = 2048;
/// A run this long counts as healthy even without packets (an idle monitor produces none).
const HEALTHY_RUN_MS: i64 = 10_000;

/// The `state` message of an audio socket: 48 kHz stereo, 10 ms frames.
pub fn desktop_audio_state(audio: DesktopAudioAvailability, reason: Option<&str>) -> DesktopAudioStateMessage {
    DesktopAudioStateMessage::new(audio, reason.map(str::to_owned))
}

/// `[u8 type=1][u8 flags=0][u16 reserved=0][u32 seq BE][opus]`.
fn frame_desktop_audio_packet(seq: u32, opus: &[u8]) -> Bytes {
    let mut packet = Vec::with_capacity(DESKTOP_AUDIO_HEADER_BYTES + opus.len());
    packet.extend_from_slice(&[DESKTOP_AUDIO_PACKET_OPUS, 0, 0, 0]);
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(opus);
    packet.into()
}

/// ffmpeg arguments for one desktop's encoder (spec §8.1; measured ~21 ms sink → packet).
fn desktop_audio_ffmpeg_args(pulse_socket_path: &str) -> Vec<String> {
    let server = format!("unix:{pulse_socket_path}");
    #[rustfmt::skip]
    let args = [
        "-hide_banner",
        "-loglevel", "error",
        "-fflags", "nobuffer",
        "-f", "pulse",
        "-server", &server,
        // 10 ms of s16 stereo 48 kHz; the pulse input otherwise buffers ~50 ms.
        "-fragment_size", "1920",
        "-i", "orq.monitor",
        "-c:a", "libopus",
        "-application", "lowdelay",
        "-frame_duration", "10",
        "-b:a", "96k",
        "-f", "ogg",
        "-page_duration", "10000",
        "-flush_packets", "1",
        "pipe:1",
    ];
    args.map(str::to_owned).to_vec()
}

/// What the desktop manager uses of the hub (`Pick<DesktopAudioHub, "stopDesktop">`).
pub trait DesktopAudioStop {
    /// Stop a desktop's encoder immediately and end its subscribers' streams.
    fn stop_desktop(&self, desktop_id: &str);
}

/// What the audio socket route uses of the hub; its tests put a fake in its place.
pub trait DesktopAudioSubscribe {
    /// See [`DesktopAudioHub::subscribe`].
    fn subscribe(&self, desktop_id: &str, pulse_socket_path: &str, sink: Rc<dyn DesktopAudioSink>, spawn: Option<DesktopAudioSpawn>) -> Subscription;
}

/// One desktop's encoder and its subscribers, shared as `Rc` (TS compares it by identity).
struct DesktopEncoder {
    desktop_id: String,
    pulse_socket_path: RefCell<String>,
    /// boxes: starts the encoder in the desktop's VM; `None` = this machine's ffmpeg.
    spawn: RefCell<Option<DesktopAudioSpawn>>,
    sinks: RefCell<Vec<Rc<dyn DesktopAudioSink>>>,
    child: RefCell<Option<DesktopAudioEncoderProcess>>,
    /// Bumped with every `child` change: tells a child's late events from the current one's (TS compares the child itself).
    child_epoch: Cell<u64>,
    /// Next packet's sequence number; per desktop, wraps at 2^32.
    seq: Cell<u32>,
    state: RefCell<DesktopAudioStateMessage>,
    /// Consecutive unexpected exits; an exit after a healthy run (packets, or a long run) counts as the first.
    failures: Cell<i64>,
    stop_timer: RefCell<Option<Timer>>,
    restart_timer: RefCell<Option<Timer>>,
}

impl DesktopEncoder {
    /// `encoder.child = child`.
    fn set_child(&self, child: Option<DesktopAudioEncoderProcess>) {
        self.child_epoch.set(self.child_epoch.get() + 1);
        *self.child.borrow_mut() = child;
    }
    /// Calls `f` with every subscriber still there when its turn comes, without a borrow.
    fn each_sink(&self, f: impl Fn(&Rc<dyn DesktopAudioSink>)) {
        let sinks = self.sinks.borrow().clone();
        for sink in &sinks {
            if self.has_sink(sink) {
                f(sink);
            }
        }
    }
    fn has_sink(&self, sink: &Rc<dyn DesktopAudioSink>) -> bool {
        self.sinks.borrow().iter().any(|other| Rc::ptr_eq(other, sink))
    }
    fn broadcast_state(&self, state: DesktopAudioStateMessage) {
        *self.state.borrow_mut() = state.clone();
        self.each_sink(|sink| _ = sink.send_state(&state));
    }
    fn clear_timers(&self) {
        for timer in [self.stop_timer.take(), self.restart_timer.take()].into_iter().flatten() {
            timer.clear();
        }
    }
    /// Its exit is expected from here on.
    fn kill_child(&self) {
        let Some(child) = self.child.borrow().clone() else { return };
        self.set_child(None);
        child.kill(SIGKILL);
    }
}

/// A child that could not even be spawned, as one that fails right after.
fn failed_child(error: Error) -> DesktopAudioEncoderProcess {
    let child = ChildProcess::from_parts(ChildParts::default());
    let failing = child.clone();
    rt::next_tick(move || failing.emit_error(error));
    child
}

/// One encoder per desktop, fanned out to its subscribers. It keeps a `Weak` to itself for its timers and listeners, so its methods take
/// `&self`.
pub struct DesktopAudioHub {
    pub options: DesktopAudioHubOptions,
    this: Weak<DesktopAudioHub>,
    encoders: RefCell<IndexMap<String, Rc<DesktopEncoder>>>,
    disposed: Cell<bool>,
}
impl DesktopAudioHub {
    /// A hub without any encoder running.
    pub fn new(options: DesktopAudioHubOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { options, this: this.clone(), encoders: RefCell::default(), disposed: Cell::new(false) })
    }

    /// Subscribe a sink to a desktop's Opus stream. Starts one encoder per desktop on the first subscriber (reading `pulse_socket_path`'s
    /// `orq.monitor`), stops it 2 s after the last one leaves. Sends a `state` message to the sink first. The subscription's `off()`
    /// unsubscribes (once; dropping it does not). `spawn` (boxes): the desktop runs in a VM, and its encoder is started there.
    pub fn subscribe(&self, desktop_id: &str, pulse_socket_path: &str, sink: Rc<dyn DesktopAudioSink>, spawn: Option<DesktopAudioSpawn>) -> Subscription {
        if self.options.ffmpeg_path.is_none() && spawn.is_none() {
            _ = sink.send_state(&desktop_audio_state(DesktopAudioAvailability::Unavailable, Some("ffmpeg is not installed on the host")));
            return Subscription::new(|| {});
        }
        if self.disposed.get() {
            _ = sink.send_state(&desktop_audio_state(DesktopAudioAvailability::Unavailable, Some("the daemon is shutting down")));
            return Subscription::new(|| {});
        }
        let existing = self.encoders.borrow().get(desktop_id).cloned();
        let encoder = match existing {
            Some(encoder) => {
                if *encoder.pulse_socket_path.borrow() != pulse_socket_path {
                    // The desktop restarted with a new pulse socket: the old encoder is reading a dead server.
                    *encoder.pulse_socket_path.borrow_mut() = pulse_socket_path.to_owned();
                    encoder.kill_child();
                    encoder.failures.set(0);
                }
                // The latest way to reach the desktop's machine (a VM's spawner closes over its current link).
                *encoder.spawn.borrow_mut() = spawn;
                encoder
            }
            None => {
                let encoder = Rc::new(DesktopEncoder {
                    desktop_id: desktop_id.to_owned(),
                    pulse_socket_path: RefCell::new(pulse_socket_path.to_owned()),
                    spawn: RefCell::new(spawn),
                    sinks: RefCell::default(),
                    child: RefCell::default(),
                    child_epoch: Cell::new(0),
                    seq: Cell::new(0),
                    state: RefCell::new(desktop_audio_state(DesktopAudioAvailability::Available, None)),
                    failures: Cell::new(0),
                    stop_timer: RefCell::default(),
                    restart_timer: RefCell::default(),
                });
                self.encoders.borrow_mut().insert(desktop_id.to_owned(), encoder.clone());
                encoder
            }
        };
        if let Some(timer) = encoder.stop_timer.take() {
            timer.clear();
        }
        if !encoder.has_sink(&sink) {
            encoder.sinks.borrow_mut().push(sink.clone());
        }
        let state = encoder.state.borrow().clone();
        _ = sink.send_state(&state);
        if encoder.child.borrow().is_none() && encoder.restart_timer.borrow().is_none() {
            self.start(&encoder);
        }

        let (hub, subscribed) = (self.this.clone(), Cell::new(true));
        Subscription::new(move || {
            if !subscribed.replace(false) {
                return;
            }
            match hub.upgrade() {
                Some(hub) => hub.unsubscribe(&encoder, &sink),
                None => encoder.sinks.borrow_mut().retain(|other| !Rc::ptr_eq(other, &sink)),
            }
        })
    }

    /// Stop a desktop's encoder immediately and end its subscribers' streams.
    pub fn stop_desktop(&self, desktop_id: &str) {
        let Some(encoder) = self.encoders.borrow().get(desktop_id).cloned() else { return };
        self.dispose(&encoder);
        encoder.each_sink(|sink| sink.close());
        encoder.sinks.take();
    }

    /// Stop every encoder; later subscribers are told audio is unavailable.
    pub fn shutdown(&self) {
        self.disposed.set(true);
        let encoders: Vec<_> = self.encoders.borrow().values().cloned().collect();
        for encoder in &encoders {
            self.dispose(encoder);
        }
    }

    /// The hub still has this very encoder for its desktop.
    fn is_current(&self, encoder: &Rc<DesktopEncoder>) -> bool {
        self.encoders.borrow().get(&encoder.desktop_id).is_some_and(|other| Rc::ptr_eq(other, encoder))
    }

    fn unsubscribe(&self, encoder: &Rc<DesktopEncoder>, sink: &Rc<dyn DesktopAudioSink>) {
        encoder.sinks.borrow_mut().retain(|other| !Rc::ptr_eq(other, sink));
        if !encoder.sinks.borrow().is_empty() || !self.is_current(encoder) {
            return;
        }
        if let Some(timer) = encoder.stop_timer.take() {
            timer.clear();
        }
        let (hub, stopping) = (self.this.clone(), encoder.clone());
        let timer = set_timeout(self.options.stop_grace_ms.unwrap_or(DEFAULT_STOP_GRACE_MS), move || {
            stopping.stop_timer.take();
            if let Some(hub) = hub.upgrade()
                && stopping.sinks.borrow().is_empty()
            {
                hub.dispose(&stopping);
            }
        });
        *encoder.stop_timer.borrow_mut() = Some(timer.unref());
    }

    /// Kill the encoder, clear its timers and forget it.
    fn dispose(&self, encoder: &Rc<DesktopEncoder>) {
        if self.is_current(encoder) {
            self.encoders.borrow_mut().shift_remove(&encoder.desktop_id);
        }
        encoder.clear_timers();
        encoder.kill_child();
    }

    fn start(&self, encoder: &Rc<DesktopEncoder>) {
        let args = desktop_audio_ffmpeg_args(&encoder.pulse_socket_path.borrow());
        let spawner = encoder.spawn.borrow().clone();
        let child = match (spawner, &self.options.ffmpeg_path) {
            (Some(spawn), _) => spawn(args),
            (None, Some(ffmpeg_path)) => {
                let var = |name: &str, default: &str| (name.to_owned(), rt::env::get(name).unwrap_or_else(|| default.to_owned()));
                let options = SpawnOptions {
                    stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(),
                    // Minimal env: the pulse server is explicit (`-server unix:…`), so libpulse neither reads the daemon's PULSE_* settings
                    // nor autospawns a server.
                    env: Some(Env::from([var("PATH", "/usr/bin:/bin"), var("HOME", "/"), ("LANG".to_owned(), "C.UTF-8".to_owned())])),
                    ..Default::default()
                };
                rt::process::spawn(ffmpeg_path, &args, options).unwrap_or_else(failed_child)
            }
            (None, None) => return,
        };
        encoder.set_child(Some(child.clone()));
        let run = Rc::new(EncoderRun {
            hub: self.this.clone(),
            options: self.options.clone(),
            encoder: encoder.clone(),
            epoch: encoder.child_epoch.get(),
            started_at: now_ms(),
            produced_packet: Cell::new(false),
            stderr_tail: RefCell::default(),
            exited: Cell::new(false),
        });

        let packets = run.clone();
        let splitter = OggOpusSplitter::new(move |opus| packets.packet(&opus));
        child.stdout().on_data(move |chunk| splitter.push(chunk));
        let stderr = child.stderr();
        stderr.set_encoding_utf8();
        let tail = run.clone();
        stderr.on_text(move |text| {
            let joined = format!("{}{text}", tail.stderr_tail.borrow());
            *tail.stderr_tail.borrow_mut() = rt::str16::slice_from(&joined, -STDERR_TAIL_BYTES).into_owned();
        });

        let failed = run.clone();
        child.once_error(move |error| failed.exit(None, None, Some(error)));
        // "close", not "exit": stdout is drained first, so no trailing packet is lost.
        child.once_close(move |code, signal| run.exit(code, signal, None));
    }
}

/// One encoder process, from its start to its exit.
struct EncoderRun {
    hub: Weak<DesktopAudioHub>,
    options: DesktopAudioHubOptions,
    encoder: Rc<DesktopEncoder>,
    /// The encoder's `child_epoch` while this process is its child.
    epoch: u64,
    started_at: i64,
    produced_packet: Cell<bool>,
    stderr_tail: RefCell<String>,
    exited: Cell<bool>,
}
impl EncoderRun {
    fn packet(&self, opus: &Bytes) {
        let encoder = &self.encoder;
        if encoder.child_epoch.get() != self.epoch {
            return;
        }
        if !self.produced_packet.replace(true) {
            encoder.failures.set(0);
            let available = encoder.state.borrow().audio == DesktopAudioAvailability::Available;
            if !available {
                encoder.broadcast_state(desktop_audio_state(DesktopAudioAvailability::Available, None));
            }
        }
        let packet = frame_desktop_audio_packet(encoder.seq.get(), opus);
        encoder.seq.set(encoder.seq.get().wrapping_add(1));
        encoder.each_sink(|sink| {
            // A slow socket misses packets; the seq gap tells its client.
            if sink.buffered_amount() <= DESKTOP_AUDIO_SINK_MAX_BUFFERED {
                _ = sink.send(packet.clone());
            }
        });
    }

    fn exit(&self, code: Option<i64>, signal: Option<Signal>, error: Option<&Error>) {
        if self.exited.replace(true) {
            return;
        }
        let encoder = &self.encoder;
        let expected = encoder.child_epoch.get() != self.epoch;
        if !expected {
            encoder.set_child(None);
        }
        if let Some(on_encoder_exit) = &self.options.on_encoder_exit {
            on_encoder_exit(&encoder.desktop_id, DesktopAudioEncoderExit { code, signal, expected });
        }
        if expected {
            return;
        }
        let detail = match error {
            Some(error) => error.message().to_owned(),
            None => rt::str16::trim(&self.stderr_tail.borrow()).split('\n').next_back().unwrap_or_default().to_owned(),
        };
        let how = match (signal, code) {
            (Some(signal), _) => signal.name().to_owned(),
            (None, Some(code)) => format!("code {code}"),
            (None, None) => "code null".to_owned(),
        };
        let reason = if detail.is_empty() { format!("ffmpeg exited ({how})") } else { format!("ffmpeg exited ({how}): {detail}") };
        if let Some(log) = &self.options.log {
            log(&format!("desktop {} audio encoder {reason}", encoder.desktop_id), error);
        }
        let Some(hub) = self.hub.upgrade() else { return };
        if !hub.is_current(encoder) || encoder.sinks.borrow().is_empty() {
            return;
        }
        if self.produced_packet.get() || now_ms() - self.started_at >= HEALTHY_RUN_MS {
            encoder.failures.set(0);
        }
        let failures = encoder.failures.get() + 1;
        encoder.failures.set(failures);
        let unavailable = encoder.state.borrow().audio == DesktopAudioAvailability::Unavailable;
        if failures >= FAILURES_BEFORE_UNAVAILABLE && !unavailable {
            encoder.broadcast_state(desktop_audio_state(DesktopAudioAvailability::Unavailable, Some(&reason)));
        }
        let backoff = self.options.restart_backoff_ms.as_deref().unwrap_or(DEFAULT_RESTART_BACKOFF_MS);
        let step = usize::try_from(failures - 1).unwrap_or(0).min(backoff.len().saturating_sub(1));
        let delay = backoff.get(step).copied().unwrap_or(1000);
        let (hub, restarting) = (self.hub.clone(), encoder.clone());
        let timer = set_timeout(delay, move || {
            restarting.restart_timer.take();
            let Some(hub) = hub.upgrade() else { return };
            if hub.is_current(&restarting) && !restarting.sinks.borrow().is_empty() && restarting.child.borrow().is_none() {
                hub.start(&restarting);
            }
        });
        *encoder.restart_timer.borrow_mut() = Some(timer);
    }
}
impl DesktopAudioStop for DesktopAudioHub {
    fn stop_desktop(&self, desktop_id: &str) {
        DesktopAudioHub::stop_desktop(self, desktop_id)
    }
}
impl DesktopAudioSubscribe for DesktopAudioHub {
    fn subscribe(&self, desktop_id: &str, pulse_socket_path: &str, sink: Rc<dyn DesktopAudioSink>, spawn: Option<DesktopAudioSpawn>) -> Subscription {
        DesktopAudioHub::subscribe(self, desktop_id, pulse_socket_path, sink, spawn)
    }
}

#[cfg(test)]
#[path = "audio_test.rs"]
mod audio_test;
