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
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DesktopAudioAvailability, DesktopAudioStateMessage};
use rt::events::Subscription;
use rt::process::{ChildProcess, Signal};
use rt::time::Timer;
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
        todo!()
    }

    /// Stop a desktop's encoder immediately and end its subscribers' streams.
    pub fn stop_desktop(&self, desktop_id: &str) {
        todo!()
    }

    /// Stop every encoder; later subscribers are told audio is unavailable.
    pub fn shutdown(&self) {
        todo!()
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
