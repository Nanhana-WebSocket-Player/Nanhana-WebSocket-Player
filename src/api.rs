// SPDX-License-Identifier: GPL-2.0-or-later
//! Listen-protocol client: server info and channel list over HTTP.

use day_part_http::{Client, Request};
use serde::Deserialize;

use crate::model::{ChannelInfo, LoadState, Scene, ServerEntry, ServerInfo};

#[derive(Deserialize)]
struct ChannelsResponse {
    channels: Vec<ChannelInfo>,
}

/// Normalize a user-typed base URL: add https:// when missing, trim `/`.
pub(crate) fn normalize_base(input: &str) -> String {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    }
}

/// This process's random listen-session ID (`sid`).
///
/// Sent with every listen connection (WebSocket and the WAV bridge
/// derived from it) so the server can close this client's previous
/// connection when it reconnects, instead of counting — and feeding
/// audio to — both the stale and the fresh socket. It is random per
/// process launch and carries no name or device identity; two app
/// windows still count as two listeners, as they should.
pub(crate) fn session_id() -> &'static str {
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SID.get_or_init(|| {
        // Mix the wall clock and pid (where the platform has them)
        // with two RandomState hashes, then stretch with splitmix64.
        // No `rand` dependency for one opaque token.
        #[cfg(not(target_arch = "wasm32"))]
        let seed = {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            (nanos as u64) ^ ((nanos >> 64) as u64) ^ (u64::from(std::process::id()) << 32)
        };
        #[cfg(target_arch = "wasm32")]
        let seed = 0x6e61_6e68_616e_6121_u64;
        let mut x = seed ^ hash_of(0x1150) ^ hash_of(0x1151).rotate_left(32);
        let mut out = String::with_capacity(32);
        for _ in 0..2 {
            x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            out.push_str(&format!("{z:016x}"));
        }
        out
    })
}

/// One RandomState hash of a small value: the standard library seeds
/// RandomState from OS randomness where available.
fn hash_of(value: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(value);
    hasher.finish()
}

/// The WebSocket listen URL for a channel on a server, carrying this
/// process's session ID so reconnects replace the stale connection
/// server-side instead of doubling the listener count, and declaring
/// `codec=both`: this client decodes Opus bundles (marker 3) as well
/// as raw PCM (marker 1), so the server may send either format.
/// Without the declaration the server treats the client as PCM-only
/// and sends no audio at all while an Opus stream is live.
pub(crate) fn listen_url(base_url: &str, channel: &str) -> String {
    let ws_base = base_url
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    format!(
        "{}/api/listen/ws?channel={}&sid={}&codec=both",
        ws_base.trim_end_matches('/'),
        channel,
        session_id()
    )
}

/// Fetch the selected server's channel list into the scene.
pub(crate) fn refresh_channels(scene: Scene) {
    let Some(base) = scene.selected_base_url() else {
        return;
    };
    if scene.channels_state.get_untracked() == LoadState::Loading {
        return;
    }
    scene.channels_state.set(LoadState::Loading);
    fetch_channels(base, scene.channels.setter(), scene.channels_state.setter());
}

/// Fetch a channel list by base URL (used by the polling thread,
/// which cannot hold the non-Send scene).
pub(crate) fn fetch_channels(
    base: String,
    channels: day::reactive::Setter<Vec<ChannelInfo>>,
    state: day::reactive::Setter<LoadState>,
) {
    let client = Client::new();
    client.fetch_async(
        Request::get(format!("{base}/api/listen/channels")),
        move |result| match result {
            Ok(response) if response.status == 200 => {
                match serde_json::from_slice::<ChannelsResponse>(&response.body) {
                    Ok(parsed) => {
                        channels.set(parsed.channels);
                        state.set(LoadState::Ready);
                    }
                    Err(e) => state.set(LoadState::Error(e.to_string())),
                }
            }
            Ok(response) => state.set(LoadState::Error(format!("HTTP {}", response.status))),
            Err(e) => state.set(LoadState::Error(format!("{e:?}"))),
        },
    );
}

/// Add the server typed in the URL field: fetch its info first so the
/// list shows the server's own name, and reject non-protocol servers.
pub(crate) fn add_server(scene: Scene) {
    let base = normalize_base(&scene.new_server_url.get_untracked());
    if base == "https://" {
        return;
    }
    scene.add_server_state.set(LoadState::Loading);
    let state = scene.add_server_state.setter();
    let pending = scene.pending_server.setter();
    let client = Client::new();
    client.fetch_async(
        Request::get(format!("{base}/api/listen/server")),
        move |result| match result {
            Ok(response) if response.status == 200 => {
                match serde_json::from_slice::<ServerInfo>(&response.body) {
                    Ok(info) if info.protocol == 1 => {
                        pending.set(Some(ServerEntry {
                            id: 0,
                            name: info.name,
                            base_url: base,
                            favorite: false,
                        }));
                        state.set(LoadState::Ready);
                    }
                    Ok(info) => {
                        state.set(LoadState::Error(format!("protocol {}", info.protocol)));
                    }
                    Err(e) => state.set(LoadState::Error(e.to_string())),
                }
            }
            Ok(response) => state.set(LoadState::Error(format!("HTTP {}", response.status))),
            Err(e) => state.set(LoadState::Error(format!("{e:?}"))),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_normalized() {
        assert_eq!(normalize_base("example.com/"), "https://example.com");
        let url = listen_url("https://example.com", "2");
        assert!(
            url.starts_with("wss://example.com/api/listen/ws?channel=2&sid=")
                && url.ends_with("&codec=both"),
            "unexpected listen URL: {url}"
        );
    }

    #[test]
    fn session_id_is_stable_and_opaque() {
        // Same process, same ID: reconnects must present the same sid
        // so the server can replace the stale connection.
        assert_eq!(session_id(), session_id());
        assert_eq!(session_id().len(), 32);
        assert!(session_id().chars().all(|c| c.is_ascii_hexdigit()));
    }
}
