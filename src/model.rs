// SPDX-License-Identifier: GPL-2.0-or-later
//! App state: registered servers, the selected server/channel, playback.

use std::sync::{Arc, Mutex};

use day::prelude::*;
use serde::{Deserialize, Serialize};

use crate::Section;
use crate::engine::{Engine, EngineStats, EngineStatus};

/// The default server, registered on first launch.
pub(crate) const DEFAULT_SERVER_URL: &str = "https://nanhana.nanhana.workers.dev";
pub(crate) const DEFAULT_SERVER_NAME: &str = "なんはな！";

/// One registered server (a community speaking the listen protocol).
#[derive(Observable, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ServerEntry {
    #[obs(key)]
    pub id: u64,
    pub name: String,
    pub base_url: String,
    pub favorite: bool,
}

/// One channel from `/api/listen/channels`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChannelInfo {
    pub id: String,
    pub name: String,
    pub live: bool,
    pub listeners: u64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
}

/// Server info from `/api/listen/server`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ServerInfo {
    pub protocol: u64,
    pub name: String,
}

/// Fetch state for the channel list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Error(String),
}

/// One window's state. `Copy` copies the handles.
#[derive(Clone, Copy)]
pub(crate) struct Scene {
    pub section: Signal<Section>,
    pub servers: Store<Keyed<ServerEntry>>,
    pub selected_server: Signal<Option<u64>>,
    pub channels: Signal<Vec<ChannelInfo>>,
    pub channels_state: Signal<LoadState>,
    /// Channel id selected for playback (defaults to Nanhana room 1).
    pub selected_channel: Signal<String>,
    pub selected_channel_name: Signal<String>,
    pub new_server_url: Signal<String>,
    pub add_server_state: Signal<LoadState>,
    /// A fetched server waiting to be added on the UI thread.
    pub pending_server: Signal<Option<ServerEntry>>,
    pub engine_status: Signal<EngineStatus>,
    pub engine_stats: Signal<EngineStats>,
    pub volume: Signal<f64>,
    /// Sleep timer in minutes; 0 = off.
    pub sleep_minutes: Signal<f64>,
    /// Seconds until the armed sleep timer stops playback;
    /// 0 = no timer counting down. Ticked by the timer thread so
    /// the player can show the remaining time draining away.
    pub sleep_remaining_secs: Signal<f64>,
    /// The armed timer's full length in seconds (the bar's 100%);
    /// 0 = no timer counting down.
    pub sleep_total_secs: Signal<f64>,
    pub engine: &'static Mutex<Option<Engine>>,
    pub sleep_generation: &'static std::sync::atomic::AtomicU64,
}

const SERVERS_KEY: &str = "app.servers";

static ENGINE_SLOT: Mutex<Option<Engine>> = Mutex::new(None);
static SLEEP_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static POLLER_STARTED: std::sync::Once = std::sync::Once::new();
/// Base URL the polling thread refreshes (mirrors the selection).
pub(crate) static POLL_BASE: Mutex<String> = Mutex::new(String::new());

impl Ambient for Scene {
    fn create() -> Self {
        let servers = Store::new(Keyed::default());
        if !day::prefs::contains(SERVERS_KEY) {
            servers.push(ServerEntry {
                id: 1,
                name: DEFAULT_SERVER_NAME.into(),
                base_url: DEFAULT_SERVER_URL.into(),
                favorite: true,
            });
        }
        day::prefs::bind_json(SERVERS_KEY, servers);
        let scene = Self {
            section: Signal::new(Section::Channels),
            servers,
            selected_server: Signal::new(Some(1)),
            channels: Signal::new(Vec::new()),
            channels_state: Signal::new(LoadState::Idle),
            selected_channel: Signal::new("1".into()),
            selected_channel_name: Signal::new("1号室".into()),
            new_server_url: Signal::new(String::new()),
            add_server_state: Signal::new(LoadState::Idle),
            pending_server: Signal::new(None),
            engine_status: Signal::new(EngineStatus::Idle),
            engine_stats: Signal::new(EngineStats::default()),
            volume: Signal::new(100.0),
            sleep_minutes: Signal::new(0.0),
            sleep_remaining_secs: Signal::new(0.0),
            sleep_total_secs: Signal::new(0.0),
            engine: &ENGINE_SLOT,
            sleep_generation: &SLEEP_GEN,
        };
        *lock(&POLL_BASE) = DEFAULT_SERVER_URL.into();
        crate::api::refresh_channels(scene);
        // wasm32 has no threads: the web build refreshes once at startup
        // (and on server switch) instead of polling. Spawning here panicked
        // the whole app on web-dom.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let channels = scene.channels.setter();
            let state = scene.channels_state.setter();
            POLLER_STARTED.call_once(move || {
                std::thread::spawn(move || {
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(10));
                        let base = lock(&POLL_BASE).clone();
                        if !base.is_empty() {
                            crate::api::fetch_channels(base, channels, state);
                        }
                    }
                });
            });
        }
        scene
    }
}

impl Scene {
    /// Server keys in display order: favorites first, then the rest.
    pub(crate) fn server_keys(self) -> Vec<u64> {
        let keys = self.servers.keys();
        let (mut fav, mut rest): (Vec<u64>, Vec<u64>) = keys
            .into_iter()
            .partition(|id| self.servers.elem(*id).favorite().read());
        fav.append(&mut rest);
        fav
    }

    pub(crate) fn selected_base_url(self) -> Option<String> {
        let id = self.selected_server.get_untracked()?;
        if self.servers.keys().contains(&id) {
            Some(self.servers.elem(id).base_url().peek())
        } else {
            None
        }
    }

    pub(crate) fn select_server(self, id: u64) {
        self.selected_server.set(Some(id));
        if let Some(base) = self.selected_base_url() {
            *lock(&POLL_BASE) = base;
        }
        self.channels.set(Vec::new());
        crate::api::refresh_channels(self);
        self.section.set(Section::Channels);
    }

    pub(crate) fn toggle_favorite(self, id: u64) {
        let fav = self.servers.elem(id).favorite();
        fav.write(!fav.peek());
    }

    pub(crate) fn remove_server(self, id: u64) {
        if self.selected_server.get_untracked() == Some(id) {
            self.selected_server.set(None);
            self.channels.set(Vec::new());
        }
        self.servers.remove(id);
    }

    pub(crate) fn open_channel(self, channel: &ChannelInfo) {
        self.selected_channel.set(channel.id.clone());
        self.selected_channel_name.set(channel.name.clone());
        self.section.set(Section::Player);
    }

    /// WebSocket listen URL for the selected server/channel.
    pub(crate) fn listen_ws_url(self) -> Option<String> {
        let base = self.selected_base_url()?;
        let channel = self.selected_channel.get_untracked();
        Some(crate::api::listen_url(&base, &channel))
    }

    pub(crate) fn play(self) {
        let Some(url) = self.listen_ws_url() else {
            return;
        };
        self.stop_engine();
        let status = self.engine_status.setter();
        let stats = self.engine_stats.setter();
        self.engine_stats.set(EngineStats::default());
        let volume = self.volume.get_untracked().round().clamp(0.0, 100.0) as u32;
        let engine = Engine::start(
            url,
            Arc::new(move |s| status.set(s)),
            Arc::new(move |s| stats.set(s)),
            volume,
        );
        *lock(self.engine) = Some(engine);
        self.arm_sleep_timer();
    }

    pub(crate) fn stop_engine(self) {
        self.sleep_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.sleep_remaining_secs.set(0.0);
        self.sleep_total_secs.set(0.0);
        if let Some(mut engine) = lock(self.engine).take() {
            engine.stop();
        }
        self.engine_status.set(EngineStatus::Idle);
    }

    /// Whether an engine session exists (playing, waiting, …), so
    /// moving the sleep slider mid-session can re-arm the timer.
    pub(crate) fn engine_running(self) -> bool {
        lock(self.engine).is_some()
    }

    /// (Re)arm the sleep timer from the slider value. Any previous
    /// countdown is invalidated; 0 minutes cancels the timer.
    pub(crate) fn arm_sleep_timer(self) {
        let minutes = self.sleep_minutes.get_untracked().round() as u64;
        let generation = self
            .sleep_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if minutes == 0 {
            self.sleep_remaining_secs.set(0.0);
            self.sleep_total_secs.set(0.0);
            return;
        }
        let total_secs = (minutes * 60) as f64;
        self.sleep_total_secs.set(total_secs);
        self.sleep_remaining_secs.set(total_secs);
        let status = self.engine_status.setter();
        let remaining = self.sleep_remaining_secs.setter();
        let total = self.sleep_total_secs.setter();
        #[cfg(target_arch = "wasm32")]
        let _ = (status, remaining, total);
        // wasm32 has no threads, so the web build cannot count down
        // (its engine is a stub for now); the bar stays full there.
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(minutes * 60);
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                // Tick four times a second so the remaining-time
                // bar drains smoothly instead of jumping by minutes.
                std::thread::sleep(left.min(std::time::Duration::from_millis(250)));
                if SLEEP_GEN.load(std::sync::atomic::Ordering::SeqCst) != generation {
                    // Stopped or re-armed: the new owner of the
                    // remaining/total signals is whoever superseded
                    // this countdown, so leave them alone.
                    return;
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                remaining.set(left.as_secs_f64());
            }
            if SLEEP_GEN.load(std::sync::atomic::Ordering::SeqCst) == generation {
                if let Some(mut engine) = lock(&ENGINE_SLOT).take() {
                    engine.stop();
                }
                remaining.set(0.0);
                total.set(0.0);
                status.set(EngineStatus::Idle);
            }
        });
    }
}

/// The remaining-time bar's fill: 1.0 when just armed, draining to
/// 0.0 as the timer runs out. No timer (total 0) reads as empty.
pub(crate) fn sleep_fraction(remaining_secs: f64, total_secs: f64) -> f64 {
    if total_secs <= 0.0 {
        return 0.0;
    }
    (remaining_secs / total_secs).clamp(0.0, 1.0)
}

/// Remaining time as `m:ss` for the readout beside the bar.
/// Rounds up, so the last partial second still shows `0:01` and
/// `0:00` only appears once the timer has actually fired.
pub(crate) fn format_sleep_remaining(remaining_secs: f64) -> String {
    let secs = remaining_secs.max(0.0).ceil() as u64;
    format!("{}:{:02}", secs / 60, secs % 60)
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_launch_registers_nanhana_and_room_one() {
        let scene = Scene::create();
        assert_eq!(scene.servers.keys(), vec![1]);
        assert_eq!(scene.selected_channel.get(), "1");
        let url = scene.listen_ws_url().expect("default server selected");
        assert!(
            url.starts_with("wss://nanhana.nanhana.workers.dev/api/listen/ws?channel=1&sid="),
            "unexpected listen URL: {url}"
        );
    }

    #[test]
    fn favorites_sort_first() {
        let scene = Scene::create();
        scene.servers.push(ServerEntry {
            id: 2,
            name: "Other".into(),
            base_url: "https://example.com".into(),
            favorite: false,
        });
        // Make server 2 the only favorite, whatever earlier tests left.
        if scene.servers.elem(1).favorite().peek() {
            scene.toggle_favorite(1);
        }
        if !scene.servers.elem(2).favorite().peek() {
            scene.toggle_favorite(2);
        }
        assert_eq!(scene.server_keys(), vec![2, 1]);
    }

    #[test]
    fn sleep_bar_drains_from_full_to_empty() {
        // Just armed (1 minute): full. Halfway: half. Fired: empty.
        assert_eq!(sleep_fraction(60.0, 60.0), 1.0);
        assert_eq!(sleep_fraction(30.0, 60.0), 0.5);
        assert_eq!(sleep_fraction(0.0, 60.0), 0.0);
        // No timer armed: empty, never NaN from dividing by zero.
        assert_eq!(sleep_fraction(0.0, 0.0), 0.0);
        // Out-of-range readings clamp instead of overfilling.
        assert_eq!(sleep_fraction(90.0, 60.0), 1.0);
    }

    #[test]
    fn sleep_remaining_reads_as_minutes_and_seconds() {
        assert_eq!(format_sleep_remaining(60.0), "1:00");
        assert_eq!(format_sleep_remaining(59.2), "1:00");
        assert_eq!(format_sleep_remaining(59.0), "0:59");
        assert_eq!(format_sleep_remaining(0.4), "0:01");
        assert_eq!(format_sleep_remaining(0.0), "0:00");
        assert_eq!(format_sleep_remaining(120.0 * 60.0), "120:00");
    }
}
