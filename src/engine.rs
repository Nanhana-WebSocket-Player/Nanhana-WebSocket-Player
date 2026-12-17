// SPDX-License-Identifier: GPL-2.0-or-later
//! Stage-2 engine: the self-built playback path next to the
//! `day-piece-media` player, hardened for long listening sessions. The
//! engine connects straight to the production stream over WebSocket
//! (through `day-part-http`), receives the marker-framed audio
//! described in `protocol-spec-v1.md` — raw PCM (marker 1) or Opus
//! bundles (marker 3, decoded in-process with libopus) — and plays it
//! through `cpal` with its own jitter buffer: the native counterpart
//! of the web listener. On mobile the same receive/decode path feeds
//! a loopback WAV stream that the platform player (AVPlayer /
//! MediaPlayer, via `day-piece-media`) plays, so background audio
//! and lock-screen controls keep working even though the platform
//! players cannot take an Opus stream directly.
//!
//! Phase 2 adds the session behaviour:
//!
//! - **Auto-reconnect.** A supervisor thread owns the connection. An
//!   abnormal drop (transport error, unexpected close, a socket that
//!   goes silent) is retried with backoff (1 s → 2 s → 5 s → 10 s cap);
//!   a connect rejected as not live (409) parks the engine in a
//!   *waiting* state that retries every 10 s, so starting the engine
//!   just before the host goes live is a valid flow. A clean end
//!   (`{"t":"end"}` or a close reason of `"ended"`) never reconnects.
//! - **Volume.** A 0–100 % gain applied to the samples in the `cpal`
//!   path, soft-clamped.
//! - **Readouts.** Buffer level, reconnect count, and underrun count
//!   for the current session are reported alongside the status, for
//!   the two-hour soak test.
//!
//! Threading: the supervisor thread owns the WebSocket lifecycle; the
//! receive callback runs on the transport's own thread and only moves
//! samples into the queue; the `cpal` stream lives on one dedicated
//! audio thread and is *not* rebuilt on reconnect — the queue simply
//! starves and refills, and the phase-1 jitter algorithm (start at
//! 2.0 s, resume at 1.0 s, resync past 4 s) rides it out. Everything
//! reports to the UI only through the sinks (Day signal setters),
//! never by touching UI state directly.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use day_part_http::WsSender;

/// Retry delays after an abnormal drop; the last one repeats.
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// Delay between retries while waiting for a stream to go live.
const WAITING_RETRY: Duration = Duration::from_secs(10);
/// A handshake that has not opened by now counts as a drop.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// An open socket with no audio frame for this long counts as dropped.
/// Silence alone is *not* a drop: a host who mutes (or briefly
/// disconnects and returns) simply stops sending frames while the
/// session stays live, and the protocol spec (§6.2) tells clients to
/// wait through silence on the same connection so audio resumes the
/// moment the host unmutes. This watchdog therefore only catches a
/// genuinely wedged socket, and leaves a full minute of legitimate
/// mute before it fires. (It used to be 6 s, which dropped the
/// connection on any mute longer than that.)
const SILENCE_TIMEOUT_MS: u64 = 60_000;

/// Whether the silence watchdog fires: no audio frame for longer than
/// [`SILENCE_TIMEOUT_MS`], measured from `last_audio_ms` (which is
/// reset when a connection opens — see `Shared::note_link_opened`).
fn silence_expired(now_ms: u64, last_audio_ms: u64) -> bool {
    now_ms.saturating_sub(last_audio_ms) > SILENCE_TIMEOUT_MS
}
/// How often the connection supervisor wakes to check its flags.
const SUPERVISOR_TICK: Duration = Duration::from_millis(100);
/// Liveness ping cadence on the listen socket. The server records
/// the last ping per connection and prunes pinging clients that go
/// silent for 90 s (a half-open socket left behind by a network
/// drop), so a reconnect replaces the stale connection instead of
/// doubling the listener count and the audio traffic. The server
/// answers `pong`, which the receive path ignores.
const PING_INTERVAL: Duration = Duration::from_secs(25);

/// Lock, riding out poisoning: every state behind these mutexes is plain
/// data whose invariants a panicking holder cannot break halfway.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the engine reports to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(feature = "audio", feature = "media")), allow(dead_code))]
pub enum EngineStatus {
    Idle,
    Connecting,
    Waiting,
    Buffering,
    Playing,
    Ended,
    Error(String),
}

/// Session counters for the soak test, reported a few times a second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EngineStats {
    /// Seconds of audio currently sitting in the jitter buffer.
    pub buffer_secs: f32,
    /// Connection attempts after the first (drops and waiting retries).
    pub reconnects: u32,
    /// Times playback ran dry and had to rebuffer.
    pub underruns: u32,
}

/// A write-only channel into the UI's status signal.
pub type StatusSink = Arc<dyn Fn(EngineStatus) + Send + Sync>;
/// A write-only channel into the UI's stats signal.
pub type StatsSink = Arc<dyn Fn(EngineStats) + Send + Sync>;

/// State shared between the supervisor, the receive callback, the
/// audio thread, and the handle the UI holds.
#[cfg_attr(not(any(feature = "audio", feature = "media")), allow(dead_code))]
struct Shared {
    /// The listen WebSocket URL for this session.
    url: String,
    /// Decoded samples waiting to be played (PCM16LE mono at 48 kHz).
    queue: Mutex<std::collections::VecDeque<i16>>,
    /// The Opus decoder for marker-3 bundles, created on first use
    /// and reset whenever a connection (re)opens, so a new host's
    /// stream never inherits the previous host's decoder state.
    #[cfg(feature = "opus")]
    decoder: Mutex<Option<opus::Decoder>>,
    /// The output side is currently draining the queue (vs. emitting
    /// silence while it rebuffers).
    audible: AtomicBool,
    /// The queue was trimmed back to live; the player must resync.
    cut: AtomicBool,
    /// The server signalled a clean end; play out and stop.
    ended: AtomicBool,
    /// Everything winds down (user stop, or a fatal audio error).
    stop: AtomicBool,
    /// Terminal for the UI: the engine can be replaced by a fresh one.
    finished: AtomicBool,
    /// The handle is still the live one; a replaced engine may not post.
    alive: AtomicBool,
    /// Connection attempts after the first, this session.
    reconnects: AtomicU32,
    /// Playback underruns, this session.
    underruns: AtomicU32,
    /// Playback gain, 0–100 %.
    volume: AtomicU32,
    /// Attempt counter; callbacks from older attempts are inert.
    generation: AtomicU64,
    /// Clock origin for the silence watchdog.
    born: Instant,
    /// `born`-relative millisecond of the last audio frame received.
    last_audio_ms: AtomicU64,
}

#[cfg_attr(not(any(feature = "audio", feature = "media")), allow(dead_code))]
impl Shared {
    fn new(url: String, volume_percent: u32) -> Self {
        Self {
            url,
            queue: Mutex::new(std::collections::VecDeque::new()),
            #[cfg(feature = "opus")]
            decoder: Mutex::new(None),
            audible: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            reconnects: AtomicU32::new(0),
            underruns: AtomicU32::new(0),
            volume: AtomicU32::new(volume_percent.min(100)),
            generation: AtomicU64::new(0),
            born: Instant::now(),
            last_audio_ms: AtomicU64::new(0),
        }
    }

    fn queued(&self) -> usize {
        lock(&self.queue).len()
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.born.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// A connection just opened: restart the silence watchdog's grace
    /// period for this attempt. Without this, `last_audio_ms` still
    /// holds the last frame of the *previous* connection, so a
    /// reconnect after a silence drop (e.g. the host muted for a
    /// while) was judged already-expired and torn down within one
    /// supervisor tick — before the first one-second frame could
    /// arrive. Every retry died the same way, so playback never
    /// recovered on its own and only pressing play (a fresh engine)
    /// brought the sound back.
    fn note_link_opened(&self) {
        self.last_audio_ms.store(self.now_ms(), Ordering::SeqCst);
        #[cfg(feature = "opus")]
        {
            *lock(&self.decoder) = None;
        }
    }

    fn stats(&self) -> EngineStats {
        EngineStats {
            buffer_secs: self.queued() as f32 / audio::SAMPLE_RATE as f32,
            reconnects: self.reconnects.load(Ordering::SeqCst),
            underruns: self.underruns.load(Ordering::SeqCst),
        }
    }
}

/// A running engine. Dropping it (or calling [`Engine::stop`]) winds it
/// down promptly: the socket closes, no reconnect is left pending, and
/// the audio thread exits.
pub struct Engine {
    shared: Arc<Shared>,
    sender: Arc<Mutex<Option<WsSender>>>,
}

impl Engine {
    /// Connect and start playing. Status and stats flow through the
    /// sinks; `volume_percent` is the starting gain (0–100).
    pub fn start(
        url: String,
        status_sink: StatusSink,
        stats_sink: StatsSink,
        volume_percent: u32,
    ) -> Engine {
        let shared = Arc::new(Shared::new(url, volume_percent));
        let sender: Arc<Mutex<Option<WsSender>>> = Arc::new(Mutex::new(None));
        // Wrap the sinks so a replaced engine cannot overwrite the
        // status line of the engine that took its place.
        let gate = shared.clone();
        let post: StatusSink = Arc::new(move |status| {
            if gate.alive.load(Ordering::SeqCst) {
                status_sink(status);
            }
        });
        let gate = shared.clone();
        let post_stats: StatsSink = Arc::new(move |stats| {
            if gate.alive.load(Ordering::SeqCst) {
                stats_sink(stats);
            }
        });
        post(EngineStatus::Connecting);

        // Every real backend receives over the same WebSocket
        // supervisor (PCM and Opus alike). Only the output side
        // differs: desktop drains the queue through cpal, mobile
        // drains it into a loopback WAV stream for the platform
        // player, and stub builds report that audio is unavailable.
        #[cfg(feature = "media")]
        media_engine::start(shared.clone(), post.clone(), post_stats);
        #[cfg(not(feature = "media"))]
        audio::spawn(shared.clone(), post.clone(), post_stats);
        supervisor::spawn(shared.clone(), post, sender.clone());

        Engine { shared, sender }
    }

    /// Set the playback gain (0–100 %); applies to the running engine
    /// within one output buffer.
    pub fn set_volume(&self, percent: u32) {
        self.shared.volume.store(percent.min(100), Ordering::SeqCst);
        #[cfg(feature = "media")]
        media_engine::set_volume(percent.min(100));
    }

    /// Stop playback, close the connection, and cancel any pending
    /// reconnect. Resetting the status line is the UI's job; this only
    /// winds the machinery down.
    pub fn stop(&mut self) {
        self.shared.alive.store(false, Ordering::SeqCst);
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.finished.store(true, Ordering::SeqCst);
        // Invalidate any callback still in flight from this engine.
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(sender) = lock(&self.sender).take() {
            sender.close(1000, "");
        }
        #[cfg(feature = "media")]
        media_engine::stop(&self.shared);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How one connection attempt resolved, as reported to the supervisor.
/// `Opened` is informational (it resets the backoff); the rest are
/// terminal for the attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkKind {
    Opened,
    /// Clean end: `{"t":"end"}` or a close reason of `"ended"`/`"moved"`.
    Ended,
    /// The handshake was rejected: no stream is live (409).
    NotLive,
    /// Anything else: transport error, unexpected close, silence.
    Dropped,
}

/// Mobile playback: the shared WebSocket supervisor receives and
/// decodes (PCM and Opus alike) into the jitter queue, and this
/// module drains the queue into a loopback WAV stream that the
/// platform player (`day-piece-media`: AVPlayer on iOS, MediaPlayer
/// on Android) plays. The platform players cannot take an Opus
/// stream directly, and cpal cannot link on either mobile target in
/// Day's pipeline (Android: `libaaudio` is absent from the API 24
/// sysroot; iOS: xcodebuild ignores Rust framework links), so the
/// decoded audio re-enters the platform player over 127.0.0.1. That
/// keeps what the platform player brings — background audio (the
/// app declares the iOS `audio` background mode and the player puts
/// the audio session in the playback category) and lock-screen
/// controls — while the wire format becomes Opus.
///
/// Whether AVPlayer/MediaPlayer accept an endless WAV stream from
/// loopback, and keep it playing locked/backgrounded, is **not yet
/// verified on a real device**; that check is the acceptance gate
/// for this path. If the loopback listener cannot be bound at all,
/// playback falls back to the protocol's WAV bridge URL, which only
/// carries audio while the host streams PCM (during an Opus stream
/// the bridge answers 409 and the engine waits, retrying).
///
/// `AudioSession` is a UI-thread handle, so it lives in a thread-local
/// on the UI thread. Stop requests can arrive from the sleep-timer
/// thread; they go through a signal the UI thread binds to, the same
/// cross-thread setter path the status sink already uses.
#[cfg(feature = "media")]
mod media_engine {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use day::prelude::*;
    use day_piece_media::{AudioSession, BackgroundAudio, PlaybackState};

    use super::{EngineStatus, Shared, StatsSink, StatusSink};

    thread_local! {
        static SESSION: RefCell<Option<AudioSession>> = const { RefCell::new(None) };
        static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
        static STOP_SIGNAL: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
    }

    /// The WAV bridge URL for a WebSocket listen URL:
    /// `wss://host/api/listen/ws?channel=1&sid=x&codec=both` becomes
    /// `https://host/api/listen/channel.wav?channel=1&sid=x`. The
    /// codec declaration belongs to the WebSocket and is dropped.
    fn wav_url(ws_url: &str) -> Option<String> {
        let http = ws_url
            .strip_prefix("wss://")
            .map(|rest| format!("https://{rest}"))
            .or_else(|| {
                ws_url
                    .strip_prefix("ws://")
                    .map(|rest| format!("http://{rest}"))
            })?;
        let (base, query) = http.split_once('?').unwrap_or((&http, ""));
        let base = base.strip_suffix("/api/listen/ws")?;
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| !pair.is_empty() && !pair.starts_with("codec="))
            .collect();
        if kept.is_empty() {
            Some(format!("{base}/api/listen/channel.wav"))
        } else {
            Some(format!("{base}/api/listen/channel.wav?{}", kept.join("&")))
        }
    }

    pub(super) fn start(shared: Arc<Shared>, post: StatusSink, post_stats: StatsSink) {
        post_stats(super::EngineStats::default());

        // The loopback stream the platform player will play. Only if
        // binding it fails do we fall back to the WAV bridge (which
        // carries nothing during an Opus stream; see module docs).
        let url = match super::loopback::spawn(shared.clone(), post_stats) {
            Ok(url) => url,
            Err(_) => match wav_url(&shared.url) {
                Some(url) => url,
                None => {
                    post(EngineStatus::Error(
                        "this server has no WAV bridge for mobile playback".to_string(),
                    ));
                    shared.stop.store(true, Ordering::SeqCst);
                    shared.finished.store(true, Ordering::SeqCst);
                    return;
                }
            },
        };

        // A fresh detached scope owns this session's reactions; the
        // previous session (if any) is stopped and disposed first.
        stop_session();
        let scope = Scope::detached();
        let session = AudioSession::new();
        let stop_signal = scope.enter(|| Signal::new(false));
        let retry_signal = scope.enter(|| Signal::new(0_u64));

        let _ = session.set_volume(f64::from(shared.volume.load(Ordering::SeqCst)) / 100.0);
        session.background(BackgroundAudio {
            title: crate::res::str::app_title().into(),
            description: crate::res::str::app_title().into(),
            channel_name: crate::res::str::app_title().into(),
        });
        if let Err(e) = session.load(url.clone(), true) {
            post(EngineStatus::Error(format!("{e:?}")));
            return;
        }

        // Map player state onto the engine status line. An error
        // (including the bridge's 409 while nobody is live, on the
        // fallback path) parks the engine in Waiting and retries,
        // like the desktop supervisor. A clean end of the loopback
        // stream means the broadcast ended and the queue drained.
        let snapshot = session.snapshot();
        let gate = shared.clone();
        let post_state = post.clone();
        let retry_setter = retry_signal.setter();
        scope.enter(|| {
            bind(
                move || snapshot.get(),
                move |snap: &day_piece_media::PlaybackSnapshot| {
                    if gate.stop.load(Ordering::SeqCst) {
                        return;
                    }
                    match &snap.state {
                        PlaybackState::Idle => {}
                        PlaybackState::Loading => post_state(EngineStatus::Buffering),
                        PlaybackState::Playing => post_state(EngineStatus::Playing),
                        PlaybackState::Paused => post_state(EngineStatus::Buffering),
                        PlaybackState::Ended => {
                            gate.finished.store(true, Ordering::SeqCst);
                            post_state(EngineStatus::Ended);
                        }
                        PlaybackState::Error(_) => {
                            if gate.ended.load(Ordering::SeqCst) {
                                gate.finished.store(true, Ordering::SeqCst);
                                post_state(EngineStatus::Ended);
                                return;
                            }
                            gate.reconnects.fetch_add(1, Ordering::SeqCst);
                            post_state(EngineStatus::Waiting);
                            let retry_setter = retry_setter;
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_secs(10));
                                static RETRY_COUNT: std::sync::atomic::AtomicU64 =
                                    std::sync::atomic::AtomicU64::new(0);
                                retry_setter.set(RETRY_COUNT.fetch_add(1, Ordering::SeqCst) + 1);
                            });
                        }
                    }
                },
            );
        });

        // Retry tick: reload the stream URL unless stopped meanwhile.
        // The loopback server accepts sequential clients, so a reload
        // simply reconnects to the same queue.
        let retry_session = session.clone();
        let gate = shared.clone();
        let post_retry = post.clone();
        scope.enter(|| {
            bind(
                move || retry_signal.get(),
                move |tick: &u64| {
                    if *tick == 0 || gate.stop.load(Ordering::SeqCst) {
                        return;
                    }
                    post_retry(EngineStatus::Connecting);
                    let _ = retry_session.load(url.clone(), true);
                },
            );
        });

        // Stop requests from any thread land here on the UI thread.
        let stop_session_handle = session.clone();
        scope.enter(|| {
            bind(
                move || stop_signal.get(),
                move |stopped: &bool| {
                    if *stopped {
                        stop_session_handle.stop();
                    }
                },
            );
        });

        SESSION.with(|slot| *slot.borrow_mut() = Some(session));
        SCOPE.with(|slot| *slot.borrow_mut() = Some(scope));
        STOP_SIGNAL.with(|slot| *slot.borrow_mut() = Some(stop_signal));
        *super::lock(&STOP_SETTER) = Some(stop_signal.setter());
    }

    pub(super) fn set_volume(percent: u32) {
        SESSION.with(|slot| {
            if let Some(session) = slot.borrow().as_ref() {
                let _ = session.set_volume(f64::from(percent) / 100.0);
            }
        });
    }

    /// Stop playback. Safe from any thread: the UI thread stops the
    /// session directly; other threads flip the bound stop signal.
    /// The loopback thread winds down on its own via `shared.stop`.
    pub(super) fn stop(shared: &Arc<Shared>) {
        let _ = shared;
        let on_ui_thread = SESSION.with(|slot| slot.borrow().is_some());
        if on_ui_thread {
            stop_session();
        } else {
            if let Some(setter) = *super::lock(&STOP_SETTER) {
                setter.set(true);
            }
        }
    }

    fn stop_session() {
        SESSION.with(|slot| {
            if let Some(session) = slot.borrow_mut().take() {
                session.stop();
            }
        });
        SCOPE.with(|slot| {
            if let Some(scope) = slot.borrow_mut().take() {
                scope.dispose();
            }
        });
        STOP_SIGNAL.with(|slot| *slot.borrow_mut() = None);
        *super::lock(&STOP_SETTER) = None;
    }

    /// The current session's stop-signal setter, reachable from the
    /// sleep-timer thread. Cleared when the session stops.
    static STOP_SETTER: std::sync::Mutex<Option<day::reactive::Setter<bool>>> =
        std::sync::Mutex::new(None);

    #[cfg(test)]
    mod tests {
        use super::wav_url;

        #[test]
        fn wav_url_derives_from_ws_url() {
            assert_eq!(
                wav_url("wss://nanhana.nanhana.workers.dev/api/listen/ws?channel=1"),
                Some(
                    "https://nanhana.nanhana.workers.dev/api/listen/channel.wav?channel=1"
                        .to_string()
                )
            );
            assert_eq!(
                wav_url("ws://localhost:8787/api/listen/ws?channel=2"),
                Some("http://localhost:8787/api/listen/channel.wav?channel=2".to_string())
            );
            // The session ID rides along so the server can replace
            // this client's stale bridge on reconnect/reload, while
            // the WebSocket-only codec declaration is dropped.
            assert_eq!(
                wav_url("wss://example.com/api/listen/ws?channel=1&sid=abc12345&codec=both"),
                Some(
                    "https://example.com/api/listen/channel.wav?channel=1&sid=abc12345".to_string()
                )
            );
            assert_eq!(wav_url("https://example.com/other"), None);
        }
    }
}

/// The loopback WAV server behind mobile playback: one thread
/// serving the decoded jitter queue as an endless WAV stream on
/// 127.0.0.1 for the platform player. Compiled in tests as well so
/// the serving logic is exercised without a phone.
#[cfg(any(feature = "media", test))]
mod loopback {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use super::{Shared, StatsSink, lock};

    /// Samples to gather before the first byte of audio is written
    /// (1 s at 48 kHz): the platform player buffers on top of this,
    /// so a smaller head start than the desktop path is fine.
    const START_SAMPLES: usize = 48_000;
    /// Silence written per underrun tick to keep the player fed
    /// (10 ms) instead of letting the stream stall or end.
    const SILENCE_SAMPLES: usize = 480;

    /// Bind the loopback listener and spawn its thread. Returns the
    /// URL the platform player should load; the random path token
    /// keeps other local processes from guessing the stream.
    pub(super) fn spawn(shared: Arc<Shared>, post_stats: StatsSink) -> std::io::Result<String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let token = token();
        let path = format!("/{token}/stream.wav");
        let url = format!("http://127.0.0.1:{port}{path}");
        std::thread::spawn(move || run(listener, path, shared, post_stats));
        Ok(url)
    }

    fn token() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{:016x}", (nanos as u64) ^ ((nanos >> 64) as u64))
    }

    fn run(listener: TcpListener, path: String, shared: Arc<Shared>, post_stats: StatsSink) {
        let mut last_stats = Instant::now();
        while !shared.stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => serve(stream, &path, &shared),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if last_stats.elapsed() >= Duration::from_millis(250) {
                        last_stats = Instant::now();
                        post_stats(shared.stats());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => break,
            }
            // One clean end per engine: once the broadcast ended and
            // the queue drained into the player, nothing more comes.
            if shared.ended.load(Ordering::SeqCst) && shared.queued() == 0 {
                break;
            }
        }
    }

    /// Serve one player connection: read the request head, check the
    /// token path, then stream WAV until the player goes away, the
    /// engine stops, or the broadcast ends and the queue drains.
    fn serve(mut stream: TcpStream, path: &str, shared: &Arc<Shared>) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let mut head = Vec::with_capacity(1024);
        let mut byte = [0u8; 1];
        while head.len() < 8192 && !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(0) | Err(_) => return,
                Ok(_) => head.push(byte[0]),
            }
        }
        let head = String::from_utf8_lossy(&head);
        let requested = head.split_whitespace().nth(1).unwrap_or("");
        if requested != path {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            return;
        }
        let mut out = Vec::with_capacity(8192);
        out.extend_from_slice(
            b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        );
        out.extend_from_slice(&wav_header());
        if stream.write_all(&out).is_err() {
            return;
        }
        shared.audible.store(true, Ordering::SeqCst);
        let mut started = false;
        loop {
            if shared.stop.load(Ordering::SeqCst) {
                return;
            }
            // A live-resync cut trims the queue; the player simply
            // hears the jump, like the web listener does.
            shared.cut.store(false, Ordering::SeqCst);
            let ended = shared.ended.load(Ordering::SeqCst);
            let queued = shared.queued();
            if !started && queued < START_SAMPLES && !ended {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            started = true;
            if queued == 0 {
                if ended {
                    return;
                }
                // Underrun (or the host muted): keep the player fed
                // with silence at realtime pace so it neither stalls
                // nor ends the stream.
                shared.underruns.fetch_add(1, Ordering::SeqCst);
                let silence = vec![0u8; SILENCE_SAMPLES * 2];
                if stream.write_all(&silence).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let samples: Vec<i16> = {
                let mut queue = lock(&shared.queue);
                let take = queue.len().min(4800);
                queue.drain(..take).collect()
            };
            let mut bytes = Vec::with_capacity(samples.len() * 2);
            for sample in samples {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            if stream.write_all(&bytes).is_err() {
                return;
            }
        }
    }

    /// A 44-byte WAV header for an endless 48 kHz mono s16le stream
    /// (sizes `0xFFFFFFFF`, as the protocol's WAV bridge sends).
    fn wav_header() -> [u8; 44] {
        let mut h = [0u8; 44];
        h[0..4].copy_from_slice(b"RIFF");
        h[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        h[8..12].copy_from_slice(b"WAVE");
        h[12..16].copy_from_slice(b"fmt ");
        h[16..20].copy_from_slice(&16u32.to_le_bytes());
        h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
        h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
        h[24..28].copy_from_slice(&48_000u32.to_le_bytes());
        h[28..32].copy_from_slice(&96_000u32.to_le_bytes()); // byte rate
        h[32..34].copy_from_slice(&2u16.to_le_bytes()); // block align
        h[34..36].copy_from_slice(&16u16.to_le_bytes()); // bits
        h[36..40].copy_from_slice(b"data");
        h[40..44].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        h
    }
}

/// The connection supervisor: one thread that connects, watches the
/// link, and reconnects according to the phase-2 rules until the
/// stream ends cleanly or the user stops the engine.
mod supervisor {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
    use std::time::{Duration, Instant};

    use day_part_http::{Client, HttpError, Message, Request, WsSender};

    use super::{
        BACKOFF, EngineStatus, HANDSHAKE_TIMEOUT, LinkKind, Mutex, PING_INTERVAL, SUPERVISOR_TICK,
        Shared, StatusSink, WAITING_RETRY, lock, push_audio, silence_expired,
    };

    /// Events are tagged with the attempt's generation; a late event
    /// from a replaced attempt is recognised and ignored.
    type LinkEvent = (u64, LinkKind);

    pub(super) fn spawn(
        shared: Arc<Shared>,
        post: StatusSink,
        sender: Arc<Mutex<Option<WsSender>>>,
    ) {
        std::thread::spawn(move || run(shared, post, sender));
    }

    fn run(shared: Arc<Shared>, post: StatusSink, sender: Arc<Mutex<Option<WsSender>>>) {
        let (events_tx, events_rx) = std::sync::mpsc::channel::<LinkEvent>();
        let mut backoff_step = 0usize;
        let mut first = true;
        let mut waiting = false;
        loop {
            if shared.stop.load(Ordering::SeqCst) {
                break;
            }
            if first {
                first = false;
            } else {
                shared.reconnects.fetch_add(1, Ordering::SeqCst);
            }
            if !waiting {
                post(EngineStatus::Connecting);
            }
            let (outcome, opened) = attempt(&shared, &post, &sender, &events_tx, &events_rx);
            if shared.stop.load(Ordering::SeqCst) {
                break;
            }
            // A connection that opened resets the backoff: the next
            // drop starts again from the shortest delay.
            if opened {
                backoff_step = 0;
            }
            match outcome {
                LinkKind::Ended => {
                    shared.ended.store(true, Ordering::SeqCst);
                    break;
                }
                LinkKind::NotLive => {
                    waiting = true;
                    post(EngineStatus::Waiting);
                    if !sleep_interruptible(&shared, WAITING_RETRY) {
                        break;
                    }
                }
                LinkKind::Dropped => {
                    waiting = false;
                    let delay = BACKOFF[backoff_step.min(BACKOFF.len() - 1)];
                    backoff_step += 1;
                    if !sleep_interruptible(&shared, delay) {
                        break;
                    }
                }
                // attempt() never resolves with the informational kind.
                LinkKind::Opened => {}
            }
        }
    }

    /// Sleep in short slices so a user stop lands promptly. Returns
    /// `false` when the sleep was cut short by a stop.
    fn sleep_interruptible(shared: &Arc<Shared>, total: Duration) -> bool {
        let deadline = Instant::now() + total;
        loop {
            if shared.stop.load(Ordering::SeqCst) {
                return false;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(SUPERVISOR_TICK));
        }
    }

    /// One connection attempt: start the handshake, then watch until
    /// the link resolves (or a stop is requested). Returns the
    /// resolution (never `Opened`) and whether the socket opened.
    fn attempt(
        shared: &Arc<Shared>,
        post: &StatusSink,
        sender: &Arc<Mutex<Option<WsSender>>>,
        events_tx: &Sender<LinkEvent>,
        events_rx: &Receiver<LinkEvent>,
    ) -> (LinkKind, bool) {
        let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let opened = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let client = Client::new();
        {
            let shared = shared.clone();
            let post = post.clone();
            let sender = sender.clone();
            let events = events_tx.clone();
            let opened = opened.clone();
            client.websocket_async(Request::get(shared.url.clone()), move |result| {
                if generation != shared.generation.load(Ordering::SeqCst) {
                    // A zombie from a replaced attempt: close and go.
                    if let Ok(socket) = result {
                        socket.close(1000, "");
                    }
                    return;
                }
                match result {
                    Ok(socket) => {
                        // Grace period first, then flag the socket open:
                        // the watchdog must never see an open socket
                        // whose last-audio stamp predates this attempt.
                        shared.note_link_opened();
                        opened.store(true, Ordering::SeqCst);
                        *lock(&sender) = Some(socket.sender());
                        post(EngineStatus::Buffering);
                        let _ = events.send((generation, LinkKind::Opened));
                        let read_shared = shared.clone();
                        let read_events = events.clone();
                        socket.read_async(move |message| {
                            receive(&read_shared, generation, &read_events, message)
                        });
                    }
                    Err(error) => {
                        let kind = if matches!(error, HttpError::Status(409)) {
                            LinkKind::NotLive
                        } else {
                            LinkKind::Dropped
                        };
                        let _ = events.send((generation, kind));
                    }
                }
            });
        }
        let outcome = watch(shared, sender, events_rx, generation, &opened, started);
        let had_opened = opened.load(Ordering::SeqCst);
        // Invalidate this attempt's callbacks before the next one, and
        // close whatever is left of the socket.
        shared.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(sender) = lock(sender).take() {
            sender.close(1000, "");
        }
        drop(client);
        (outcome, had_opened)
    }

    /// Watch one attempt: consume its events until a terminal kind
    /// arrives, the user stops the engine, or a watchdog fires (a
    /// handshake that never opens, an open socket gone silent).
    fn watch(
        shared: &Arc<Shared>,
        sender: &Arc<Mutex<Option<WsSender>>>,
        events_rx: &Receiver<LinkEvent>,
        generation: u64,
        opened: &AtomicBool,
        started: Instant,
    ) -> LinkKind {
        let mut last_ping = started;
        loop {
            if shared.stop.load(Ordering::SeqCst) {
                return LinkKind::Dropped;
            }
            match events_rx.recv_timeout(SUPERVISOR_TICK) {
                Ok((event_generation, kind)) => {
                    if event_generation != generation {
                        continue;
                    }
                    if kind != LinkKind::Opened {
                        return kind;
                    }
                    last_ping = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => {}
                // The senders live in this thread's own callbacks; a
                // disconnect can only mean the attempt is beyond
                // reporting, which a retry handles like any drop.
                Err(RecvTimeoutError::Disconnected) => return LinkKind::Dropped,
            }
            if opened.load(Ordering::SeqCst) {
                if silence_expired(shared.now_ms(), shared.last_audio_ms.load(Ordering::SeqCst)) {
                    return LinkKind::Dropped;
                }
                // Liveness ping: lets the server prune this socket
                // if it later dies half-open (see PING_INTERVAL).
                if last_ping.elapsed() >= PING_INTERVAL {
                    last_ping = Instant::now();
                    if let Some(sender) = lock(sender).clone() {
                        sender.send_async(Message::Text("ping".to_string()), |_| {});
                    }
                }
            } else if started.elapsed() > HANDSHAKE_TIMEOUT {
                return LinkKind::Dropped;
            }
        }
    }

    /// One WebSocket message, handled on the transport's thread.
    /// Returning `false` closes the socket.
    fn receive(
        shared: &Arc<Shared>,
        generation: u64,
        events: &Sender<LinkEvent>,
        message: Option<Result<Message, HttpError>>,
    ) -> bool {
        if shared.stop.load(Ordering::SeqCst)
            || generation != shared.generation.load(Ordering::SeqCst)
        {
            return false;
        }
        match message {
            Some(Ok(Message::Binary(frame))) => {
                shared
                    .last_audio_ms
                    .store(shared.now_ms(), Ordering::SeqCst);
                push_audio(shared, &frame);
                true
            }
            Some(Ok(Message::Text(text))) => {
                // {"t":"codec",...} reports a format mismatch; this
                // client declares codec=both, so it should never
                // arrive, and is ignored if it does. "pong" likewise.
                // {"t":"end"} ends the stream. {"t":"move"} cannot
                // occur while /api/stream/extend is disabled; if it
                // ever arrives it still ends this room's stream, so
                // it takes the same clean-end path. "pong" answers
                // our liveness ping and is ignored.
                if text.contains("\"end\"") || text.contains("\"move\"") {
                    shared.ended.store(true, Ordering::SeqCst);
                    let _ = events.send((generation, LinkKind::Ended));
                    false
                } else {
                    true
                }
            }
            Some(Ok(Message::Close { reason, .. })) => {
                let ended =
                    shared.ended.load(Ordering::SeqCst) || reason == "ended" || reason == "moved";
                let kind = if ended {
                    LinkKind::Ended
                } else {
                    LinkKind::Dropped
                };
                let _ = events.send((generation, kind));
                false
            }
            Some(Err(_)) => {
                let _ = events.send((generation, LinkKind::Dropped));
                false
            }
            None => {
                let kind = if shared.ended.load(Ordering::SeqCst) {
                    LinkKind::Ended
                } else {
                    LinkKind::Dropped
                };
                let _ = events.send((generation, kind));
                false
            }
        }
    }
}

/// Decode one marker-framed message into the queue (protocol spec
/// §4.1 and the Opus extension): marker 1 is raw PCM16LE, marker 3 is
/// an Opus bundle. Reserved (2) and unknown markers are ignored —
/// unlike the early web client, an unknown marker is never guessed
/// to be PCM, so a future format cannot turn into noise here.
fn push_audio(shared: &Arc<Shared>, frame: &[u8]) {
    if frame.len() < 2 {
        return;
    }
    match frame[0] {
        0x01 => {
            let payload = &frame[1..];
            let samples: Vec<i16> = payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| i16::from_le_bytes(*pair))
                .collect();
            enqueue(shared, &samples);
        }
        0x03 => push_opus_bundle(shared, &frame[1..]),
        _ => {}
    }
}

/// Append decoded samples to the jitter queue, trimming back to live
/// when too far ahead (protocol spec §6.3: past 4 s queued, keep the
/// newest 2 s and tell the player to resync).
fn enqueue(shared: &Arc<Shared>, samples: &[i16]) {
    if samples.is_empty() {
        return;
    }
    let mut queue = lock(&shared.queue);
    queue.reserve(samples.len());
    queue.extend(samples.iter().copied());
    if queue.len() > audio::MAX_QUEUED_SAMPLES {
        let excess = queue.len() - audio::START_SAMPLES;
        queue.drain(..excess);
        shared.cut.store(true, Ordering::SeqCst);
    }
}

/// Split an Opus bundle into its packets: each packet is prefixed
/// with its length as u16 little-endian. The reference server sends
/// five 20 ms packets per 100 ms bundle and validates the same
/// bounds (1–10 packets, 1–1500 bytes each, lengths summing exactly
/// to the bundle); anything else is rejected whole.
#[cfg(any(feature = "opus", test))]
fn split_opus_bundle(bundle: &[u8]) -> Option<Vec<&[u8]>> {
    let mut packets = Vec::new();
    let mut rest = bundle;
    while !rest.is_empty() {
        if rest.len() < 2 {
            return None;
        }
        let len = usize::from(u16::from_le_bytes([rest[0], rest[1]]));
        if len == 0 || len > 1500 || rest.len() - 2 < len {
            return None;
        }
        packets.push(&rest[2..2 + len]);
        if packets.len() > 10 {
            return None;
        }
        rest = &rest[2 + len..];
    }
    if packets.is_empty() {
        None
    } else {
        Some(packets)
    }
}

/// Decode one Opus bundle (marker 3) into the queue. A packet that
/// fails to decode is skipped (the next 20 ms packet resynchronises
/// the decoder); a decoder that cannot be created drops the bundle.
#[cfg(feature = "opus")]
fn push_opus_bundle(shared: &Arc<Shared>, bundle: &[u8]) {
    let Some(packets) = split_opus_bundle(bundle) else {
        return;
    };
    let mut decoded: Vec<i16> = Vec::with_capacity(packets.len() * 960);
    {
        let mut slot = lock(&shared.decoder);
        if slot.is_none() {
            match opus::Decoder::new(48_000, opus::Channels::Mono) {
                Ok(decoder) => *slot = Some(decoder),
                Err(_) => return,
            }
        }
        let Some(decoder) = slot.as_mut() else {
            return;
        };
        // 120 ms at 48 kHz is the largest frame Opus can carry.
        let mut out = vec![0i16; 5760];
        for packet in packets {
            if let Ok(count) = decoder.decode(packet, &mut out, false) {
                decoded.extend_from_slice(&out[..count]);
            }
        }
    }
    enqueue(shared, &decoded);
}

/// Stub builds without the Opus decoder drop compressed bundles.
#[cfg(not(feature = "opus"))]
fn push_opus_bundle(_shared: &Arc<Shared>, _bundle: &[u8]) {}

/// Soft clamp for the output path: identity inside the nominal range,
/// bending smoothly toward ±2 beyond it, so a hot gained sample never
/// clips flat (integer devices apply their final hard limit in the
/// format conversion).
#[cfg(feature = "audio")]
fn soft_clamp(x: f32) -> f32 {
    if x > 1.0 {
        1.0 + (x - 1.0) / (1.0 + (x - 1.0))
    } else if x < -1.0 {
        -1.0 + (x + 1.0) / (1.0 - (x + 1.0))
    } else {
        x
    }
}

/// The cpal output side: one thread owns the stream for the engine's
/// whole life (reconnects do not rebuild it; the queue just starves
/// and refills). A monitor loop on the same thread turns player state
/// into status-line updates and periodic stats. The player itself is
/// a continuous ring-buffer reader, so chunk boundaries never need
/// the per-chunk edge fades the web listener applies to its separately
/// scheduled buffers — samples simply flow through. The only
/// discontinuities are underruns and live-resync cuts, and those get
/// a short decay-and-fade treatment in the player.
#[cfg(feature = "audio")]
mod audio {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    use super::{EngineStatus, Shared, StatsSink, StatusSink, lock, soft_clamp};

    /// Source format (protocol spec §5): PCM16LE, mono.
    pub(super) const SAMPLE_RATE: u32 = 48_000;
    /// Queued samples before playback first starts (spec §6.3: 2.0 s).
    pub(super) const START_SAMPLES: usize = SAMPLE_RATE as usize * 2;
    /// Queued samples before playback resumes after an underrun (1.0 s).
    const RESUME_SAMPLES: usize = SAMPLE_RATE as usize;
    /// Queued audio beyond this is dropped (spec §6.3: the >4 s resync).
    pub(super) const MAX_QUEUED_SAMPLES: usize = SAMPLE_RATE as usize * 4;
    /// Fade-in length when playback (re)starts, in output samples.
    const FADE_SAMPLES: f32 = 256.0;
    /// Tail-decay length when the sound cuts out, in output samples.
    const TAIL_SAMPLES: usize = 128;
    /// Source samples the player pulls from the queue per refill.
    const REFILL_SAMPLES: usize = 8192;
    /// Monitor cadence for status changes.
    const MONITOR_TICK: Duration = Duration::from_millis(50);
    /// Monitor ticks between stats reports (5 × 50 ms = 250 ms).
    const STATS_EVERY_TICKS: u32 = 5;

    /// Spawn the audio thread: build the output stream, play it, and
    /// monitor until the engine winds down.
    pub(super) fn spawn(shared: Arc<Shared>, post: StatusSink, post_stats: StatsSink) {
        std::thread::spawn(move || run(shared, post, post_stats));
    }

    fn run(shared: Arc<Shared>, post: StatusSink, post_stats: StatsSink) {
        let stream = match build_stream(&shared, &post) {
            Ok(stream) => stream,
            Err(message) => {
                post(EngineStatus::Error(message));
                shared.stop.store(true, Ordering::SeqCst);
                shared.finished.store(true, Ordering::SeqCst);
                return;
            }
        };
        if let Err(error) = stream.play() {
            post(EngineStatus::Error(format!("audio start failed: {error}")));
            shared.stop.store(true, Ordering::SeqCst);
            shared.finished.store(true, Ordering::SeqCst);
            return;
        }
        let mut was_audible = false;
        let mut ticks: u32 = 0;
        loop {
            if shared.stop.load(Ordering::SeqCst) {
                break;
            }
            let audible = shared.audible.load(Ordering::SeqCst);
            if audible != was_audible {
                was_audible = audible;
                post(if audible {
                    EngineStatus::Playing
                } else {
                    EngineStatus::Buffering
                });
            }
            ticks += 1;
            if ticks.is_multiple_of(STATS_EVERY_TICKS) {
                post_stats(shared.stats());
            }
            // An ended stream finishes once everything queued has played.
            if shared.ended.load(Ordering::SeqCst) && !audible && shared.queued() == 0 {
                post_stats(shared.stats());
                post(EngineStatus::Ended);
                shared.finished.store(true, Ordering::SeqCst);
                shared.stop.store(true, Ordering::SeqCst);
                break;
            }
            std::thread::sleep(MONITOR_TICK);
        }
        drop(stream);
    }

    fn build_stream(shared: &Arc<Shared>, post: &StatusSink) -> Result<cpal::Stream, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no output device".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|error| format!("output config: {error}"))?;
        let format = supported.sample_format();
        let config = supported.config();
        let channels = usize::from(config.channels).max(1);
        let step = f64::from(SAMPLE_RATE) / f64::from(config.sample_rate);
        let err_shared = shared.clone();
        let err_post = post.clone();
        let err_fn = move |error: cpal::StreamError| {
            err_post(EngineStatus::Error(format!("audio stream: {error}")));
            err_shared.stop.store(true, Ordering::SeqCst);
            err_shared.finished.store(true, Ordering::SeqCst);
        };
        let mut player = Player::new(shared.clone(), step);
        let stream = match format {
            cpal::SampleFormat::F32 => device.build_output_stream(
                &config,
                move |data: &mut [f32], _| fill(&mut player, data, channels, |v| v),
                err_fn,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_output_stream(
                &config,
                move |data: &mut [i16], _| {
                    fill(&mut player, data, channels, |v| {
                        (v.clamp(-1.0, 1.0) * 32_767.0) as i16
                    })
                },
                err_fn,
                None,
            ),
            cpal::SampleFormat::U16 => device.build_output_stream(
                &config,
                move |data: &mut [u16], _| {
                    fill(&mut player, data, channels, |v| {
                        ((v.clamp(-1.0, 1.0) * 0.5 + 0.5) * 65_535.0) as u16
                    })
                },
                err_fn,
                None,
            ),
            other => return Err(format!("unsupported sample format {other:?}")),
        }
        .map_err(|error| format!("audio build: {error}"))?;
        Ok(stream)
    }

    /// Fill one output buffer, frame by frame; the mono value is written
    /// to every channel of the frame.
    fn fill<T: Copy>(
        player: &mut Player,
        data: &mut [T],
        channels: usize,
        convert: impl Fn(f32) -> T,
    ) {
        if player.shared.cut.swap(false, Ordering::SeqCst) {
            player.resync();
        }
        // Refresh the gain once per buffer: slider movements land
        // within a few milliseconds, with no per-sample atomic load.
        player.volume = f32::from(player.shared.volume_percent()) / 100.0;
        for frame in data.chunks_mut(channels) {
            let value = convert(player.next_out());
            for slot in frame.iter_mut() {
                *slot = value;
            }
        }
    }

    /// The pull side of the jitter buffer: a resampling reader over the
    /// shared queue. While `draining` is false it emits silence and
    /// waits for the queue to reach the (re)start threshold.
    struct Player {
        shared: Arc<Shared>,
        /// Source samples on hand, converted to f32 (`value / 32768`).
        stash: VecDeque<f32>,
        /// Resampler endpoints and fractional phase.
        cur: f32,
        nxt: f32,
        frac: f64,
        step: f64,
        /// Currently draining the queue (vs. buffering silence).
        draining: bool,
        /// Queued samples required before draining (re)starts.
        needed: usize,
        /// Fade-in gain, 0..=1.
        gain: f32,
        /// Volume gain, 0..=1, refreshed per output buffer.
        volume: f32,
        /// Last emitted sample, and the tail-decay samples left.
        last: f32,
        tail_left: usize,
    }

    impl Player {
        fn new(shared: Arc<Shared>, step: f64) -> Self {
            let volume = f32::from(shared.volume_percent()) / 100.0;
            Self {
                shared,
                stash: VecDeque::new(),
                cur: 0.0,
                nxt: 0.0,
                frac: 0.0,
                step,
                draining: false,
                needed: START_SAMPLES,
                gain: 0.0,
                volume,
                last: 0.0,
                tail_left: 0,
            }
        }

        /// The queue was trimmed back to live: drop what is on hand and
        /// restart cleanly from the newest audio, decaying the last
        /// value instead of jumping.
        fn resync(&mut self) {
            self.stash.clear();
            self.cur = 0.0;
            self.nxt = 0.0;
            self.frac = 0.0;
            self.gain = 0.0;
            self.needed = RESUME_SAMPLES;
            if self.draining {
                self.draining = false;
                self.shared.audible.store(false, Ordering::SeqCst);
                self.tail_left = TAIL_SAMPLES;
            }
        }

        fn pop_src(&mut self) -> Option<f32> {
            if self.stash.is_empty() {
                let mut queue = lock(&self.shared.queue);
                let take = queue.len().min(REFILL_SAMPLES);
                self.stash.reserve(take);
                for sample in queue.drain(..take) {
                    self.stash.push_back(f32::from(sample) / 32_768.0);
                }
            }
            self.stash.pop_front()
        }

        /// Begin draining if enough audio is queued. An ended stream
        /// plays out whatever remains, however little that is.
        fn try_start(&mut self) -> bool {
            let queued = self.shared.queued() + self.stash.len();
            let ended = self.shared.ended.load(Ordering::SeqCst);
            if queued < self.needed && !(ended && queued > 0) {
                return false;
            }
            self.cur = self.pop_src().unwrap_or(0.0);
            self.nxt = self.pop_src().unwrap_or(self.cur);
            self.frac = 0.0;
            self.draining = true;
            self.shared.audible.store(true, Ordering::SeqCst);
            true
        }

        /// Produce one output sample (before the format conversion).
        fn next_out(&mut self) -> f32 {
            if self.tail_left > 0 {
                self.tail_left -= 1;
                let value = self.last * (self.tail_left as f32 / TAIL_SAMPLES as f32);
                self.last = value;
                return value;
            }
            if !self.draining && !self.try_start() {
                self.last = 0.0;
                return 0.0;
            }
            let raw = self.step_resampler();
            if self.gain < 1.0 {
                self.gain = (self.gain + 1.0 / FADE_SAMPLES).min(1.0);
            }
            let value = soft_clamp(raw * self.gain * self.volume);
            self.last = value;
            value
        }

        /// One linearly interpolated source sample; running dry is the
        /// underrun: stop draining, ask for a fresh buffer, count it,
        /// and let the following samples decay the last value to
        /// silence.
        fn step_resampler(&mut self) -> f32 {
            let out = self.cur + (self.nxt - self.cur) * self.frac as f32;
            self.frac += self.step;
            let mut fed = true;
            while self.frac >= 1.0 {
                self.frac -= 1.0;
                self.cur = self.nxt;
                match self.pop_src() {
                    Some(sample) => self.nxt = sample,
                    None => {
                        fed = false;
                        break;
                    }
                }
            }
            if !fed {
                self.draining = false;
                self.shared.audible.store(false, Ordering::SeqCst);
                self.needed = RESUME_SAMPLES;
                self.gain = 0.0;
                self.tail_left = TAIL_SAMPLES;
                self.shared.underruns.fetch_add(1, Ordering::SeqCst);
            }
            out
        }
    }
}

/// Audio output stub for builds without a real backend (the `mock`
/// feature bare cargo and CI preflight use): no `cpal`, so no ALSA
/// headers needed to compile. Playback reports an error instead.
#[cfg(not(feature = "audio"))]
mod audio {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use super::{EngineStatus, Shared, StatsSink, StatusSink};

    pub(super) const SAMPLE_RATE: u32 = 48_000;
    pub(super) const START_SAMPLES: usize = SAMPLE_RATE as usize * 2;
    pub(super) const MAX_QUEUED_SAMPLES: usize = SAMPLE_RATE as usize * 4;

    pub(super) fn spawn(shared: Arc<Shared>, post: StatusSink, _post_stats: StatsSink) {
        post(EngineStatus::Error(
            "audio output is not available in this build".to_string(),
        ));
        shared.stop.store(true, Ordering::SeqCst);
        shared.finished.store(true, Ordering::SeqCst);
    }
}

#[cfg_attr(not(feature = "audio"), allow(dead_code))]
impl Shared {
    /// The current volume as a `u16` percent, for the player's
    /// per-buffer gain refresh.
    fn volume_percent(&self) -> u16 {
        u16::try_from(self.volume.load(Ordering::SeqCst)).unwrap_or(100)
    }
}

#[cfg(test)]
mod tests {
    use super::{SILENCE_TIMEOUT_MS, Shared, lock, push_audio, silence_expired, split_opus_bundle};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    #[test]
    fn a_mute_shorter_than_the_watchdog_keeps_the_connection() {
        // Frames arrive once a second; a host muted for half a minute
        // must not trip the watchdog.
        assert!(!silence_expired(30_000, 0));
        assert!(!silence_expired(SILENCE_TIMEOUT_MS, 0));
        assert!(silence_expired(SILENCE_TIMEOUT_MS + 1, 0));
    }

    #[test]
    fn reopening_restarts_the_silence_grace_period() {
        // Regression: after a silence drop, last_audio_ms still held
        // the previous connection's last frame, so every reconnect
        // was torn down before its first frame could arrive and
        // playback never recovered without pressing play again.
        let mut shared = Shared::new("wss://example.com/api/listen/ws".into(), 100);
        if let Some(born) = Instant::now().checked_sub(Duration::from_secs(3600)) {
            shared.born = born;
        }
        assert!(silence_expired(
            shared.now_ms(),
            shared.last_audio_ms.load(Ordering::SeqCst)
        ));
        shared.note_link_opened();
        assert!(!silence_expired(
            shared.now_ms(),
            shared.last_audio_ms.load(Ordering::SeqCst)
        ));
    }
    /// Build one marker-3 frame the way the reference server relays
    /// it: five 20 ms Opus packets (48 kbps mono), each prefixed
    /// with its u16-LE length, behind the marker byte. The packets
    /// are real libopus output, encoded here with the same crate
    /// the decoder uses.
    #[cfg(feature = "opus")]
    fn opus_bundle_frame() -> (Vec<u8>, Vec<i16>) {
        let mut encoder =
            opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Audio)
                .expect("encoder");
        encoder
            .set_bitrate(opus::Bitrate::Bits(48_000))
            .expect("bitrate");
        let mut frame = vec![0x03u8];
        let mut source = Vec::new();
        for packet_index in 0..5 {
            let pcm: Vec<i16> = (0..960)
                .map(|i| {
                    let t = (packet_index * 960 + i) as f32 / 48_000.0;
                    ((t * 440.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16
                })
                .collect();
            source.extend_from_slice(&pcm);
            let mut packet = vec![0u8; 1500];
            let len = encoder.encode(&pcm, &mut packet).expect("encode");
            packet.truncate(len);
            frame.extend_from_slice(&(len as u16).to_le_bytes());
            frame.extend_from_slice(&packet);
        }
        (frame, source)
    }

    #[cfg(feature = "opus")]
    #[test]
    fn opus_bundle_decodes_into_the_queue() {
        let shared = Arc::new(Shared::new("wss://example.com/api/listen/ws".into(), 100));
        let (frame, source) = opus_bundle_frame();
        push_audio(&shared, &frame);
        let queue = lock(&shared.queue);
        // Five 20 ms packets decode to 4800 samples (100 ms).
        assert_eq!(queue.len(), 4800);
        // The decoded tone tracks the source (allowing the codec's
        // algorithmic delay of a few hundred samples).
        let decoded: Vec<i16> = queue.iter().copied().collect();
        let mut best = 0.0f64;
        for lag in 0..960 {
            let mut dot = 0.0f64;
            let mut energy = 0.0f64;
            for i in lag..4800 {
                dot += f64::from(decoded[i]) * f64::from(source[i - lag]);
                energy += f64::from(source[i - lag]).powi(2);
            }
            best = best.max(dot / energy.max(1.0));
        }
        assert!(best > 0.85, "decoded audio should match source, got {best}");
    }

    #[test]
    fn bundle_splitting_rejects_malformed_bundles() {
        assert!(split_opus_bundle(&[]).is_none());
        assert!(split_opus_bundle(&[5, 0, 1, 2]).is_none()); // truncated
        assert!(split_opus_bundle(&[0, 0]).is_none()); // zero length
        assert!(split_opus_bundle(&[1, 0, 9, 7]).is_none()); // trailing junk
        let ok = split_opus_bundle(&[2, 0, 9, 9, 1, 0, 7]).expect("valid bundle");
        assert_eq!(ok.len(), 2);
        assert_eq!(ok[0], &[9, 9]);
        assert_eq!(ok[1], &[7]);
    }

    #[test]
    fn pcm_marker_still_queues_and_unknown_markers_do_not() {
        let shared = Arc::new(Shared::new("wss://example.com/api/listen/ws".into(), 100));
        let mut pcm = vec![0x01u8];
        for sample in [100i16, -200, 300] {
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        push_audio(&shared, &pcm);
        assert_eq!(lock(&shared.queue).len(), 3);
        // Reserved and unknown markers never reach the queue.
        push_audio(&shared, &[0x02, 1, 0, 2, 0]);
        push_audio(&shared, &[0x7f, 1, 0, 2, 0]);
        assert_eq!(lock(&shared.queue).len(), 3);
    }

    #[test]
    fn loopback_serves_the_queue_as_wav() {
        use std::io::{Read, Write};
        let shared = Arc::new(Shared::new("wss://example.com/api/listen/ws".into(), 100));
        // One second of a known pattern, then a clean end.
        {
            let mut queue = lock(&shared.queue);
            for i in 0..48_000i32 {
                queue.push_back((i % 1000) as i16);
            }
        }
        shared.ended.store(true, Ordering::SeqCst);
        let url = super::loopback::spawn(shared.clone(), Arc::new(|_| {})).expect("bind");
        let authority = url
            .strip_prefix("http://")
            .and_then(|rest| rest.split('/').next())
            .expect("authority")
            .to_string();
        let path = format!("/{}", url.splitn(4, '/').nth(3).expect("path"));
        let mut stream = std::net::TcpStream::connect(&authority).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        write!(stream, "GET {path} HTTP/1.1\r\nHost: {authority}\r\n\r\n").expect("request");
        let mut body = Vec::new();
        stream.read_to_end(&mut body).expect("read stream");
        let split = body
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("header end")
            + 4;
        assert!(String::from_utf8_lossy(&body[..split]).contains("200 OK"));
        let wav = &body[split..];
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[36..40], b"data");
        // Exactly the queued second of s16le samples follows.
        assert_eq!(wav.len(), 44 + 48_000 * 2);
        assert_eq!(i16::from_le_bytes([wav[44], wav[45]]), 0);
        assert_eq!(i16::from_le_bytes([wav[46], wav[47]]), 1);
        shared.stop.store(true, Ordering::SeqCst);
    }
}
