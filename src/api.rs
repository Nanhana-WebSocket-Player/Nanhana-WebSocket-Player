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

/// The WebSocket listen URL for a channel on a server.
pub(crate) fn listen_url(base_url: &str, channel: &str) -> String {
    let ws_base = base_url
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    format!(
        "{}/api/listen/ws?channel={}",
        ws_base.trim_end_matches('/'),
        channel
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
        assert_eq!(
            listen_url("https://example.com", "2"),
            "wss://example.com/api/listen/ws?channel=2"
        );
    }
}
