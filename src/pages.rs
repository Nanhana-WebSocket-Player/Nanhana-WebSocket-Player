// SPDX-License-Identifier: GPL-2.0-or-later
//! The three screens: server list, channel list, player.

use crate::engine::EngineStatus;
use crate::model::{LoadState, Scene, ServerEntryFields};
use crate::res;
use day::prelude::*;

/// Server list: favorites pinned first, add by URL, delete.
pub(crate) fn servers() -> impl Piece {
    let scene = Scene::ambient();
    // Servers fetched off-thread arrive here and join the store.
    bind(
        move || scene.pending_server.get(),
        move |pending: &Option<crate::model::ServerEntry>| {
            if let Some(mut entry) = pending.clone() {
                entry.id = scene.servers.next_key();
                scene.servers.push(entry);
                scene.new_server_url.set(String::new());
                scene.pending_server.set(None);
            }
        },
    );
    scroll(
        column((
            label(res::str::nav_servers())
                .font(Font::LargeTitle)
                .a11y(|a| a.role(Role::Heading(1)))
                .id(day::id!(servers_title)),
            keyed(
                move || Some(scene.server_keys()),
                move |keys| {
                    let rows: Vec<AnyPiece> = keys
                        .iter()
                        .map(|&id| {
                            let entry = scene.servers.elem(id);
                            let name = entry.name().peek();
                            let favorite = entry.favorite().peek();
                            row((
                                button(if favorite {
                                    format!("★ {name}")
                                } else {
                                    name.clone()
                                })
                                .action(move || scene.select_server(id))
                                .a11y(|a| a.label(res::str::open_server()))
                                .id(day::id!(server_open)),
                                button(res::str::cmd_favorite())
                                    .action(move || scene.toggle_favorite(id))
                                    .id(day::id!(server_favorite)),
                                button(res::str::cmd_delete())
                                    .action(move || scene.remove_server(id))
                                    .id(day::id!(server_delete)),
                            ))
                            .spacing(Space::S)
                            .any()
                        })
                        .collect();
                    column(rows).spacing(Space::S)
                },
            ),
            labeled(
                res::str::add_server_label(),
                text_field(scene.new_server_url)
                    .placeholder(res::str::add_server_hint())
                    .id(day::id!(add_server_field)),
            ),
            button(res::str::cmd_add_server())
                .action(move || crate::api::add_server(scene))
                .id(day::id!(add_server_button)),
            label(move || match scene.add_server_state.get() {
                LoadState::Loading => res::str::state_loading().format(),
                LoadState::Error(detail) => res::str::state_error(detail).format(),
                _ => String::new(),
            })
            .id(day::id!(add_server_state)),
        ))
        .spacing(Space::M)
        .padding(Space::L),
    )
}

/// Channel list for the selected server, refreshed by polling.
pub(crate) fn channels() -> impl Piece {
    let scene = Scene::ambient();
    scroll(
        column((
            label(res::str::nav_channels())
                .font(Font::LargeTitle)
                .a11y(|a| a.role(Role::Heading(1)))
                .id(day::id!(channels_title)),
            label(move || match scene.channels_state.get() {
                LoadState::Loading => res::str::state_loading().format(),
                LoadState::Error(detail) => res::str::state_error(detail).format(),
                LoadState::Ready if scene.channels.get().is_empty() => {
                    res::str::channels_empty().format()
                }
                _ => String::new(),
            })
            .id(day::id!(channels_state)),
            keyed(
                move || Some(scene.channels.get()),
                move |channels| {
                    let rows: Vec<AnyPiece> = channels
                        .iter()
                        .map(|channel| {
                            let channel = channel.clone();
                            let status = if channel.live {
                                res::str::channel_live(channel.listeners.to_string()).format()
                            } else {
                                res::str::channel_offline().format()
                            };
                            let detail = match (&channel.host, &channel.title) {
                                (Some(host), Some(title)) => format!("{host} — {title}"),
                                (Some(host), None) => host.clone(),
                                (None, Some(title)) => title.clone(),
                                (None, None) => String::new(),
                            };
                            column((
                                button(format!("{} · {}", channel.name, status))
                                    .action(move || scene.open_channel(&channel))
                                    .a11y(|a| a.label(res::str::open_channel()))
                                    .id(day::id!(channel_open)),
                                label(detail).secondary(),
                            ))
                            .spacing(Space::XS)
                            .any()
                        })
                        .collect();
                    column(rows).spacing(Space::S)
                },
            ),
            button(res::str::cmd_refresh())
                .action(move || crate::api::refresh_channels(scene))
                .id(day::id!(channels_refresh)),
        ))
        .spacing(Space::M)
        .padding(Space::L),
    )
}

/// Player: play/stop, volume, sleep timer, status readouts.
pub(crate) fn player() -> impl Piece {
    let scene = Scene::ambient();
    // Mirror the volume slider into the running engine.
    bind(
        move || scene.volume.get(),
        move |value: &f64| {
            let percent = value.round().clamp(0.0, 100.0) as u32;
            if let Some(engine) = crate::model::lock(scene.engine).as_ref() {
                engine.set_volume(percent);
            }
        },
    );
    scroll(
        column((
            label(move || scene.selected_channel_name.get())
                .font(Font::LargeTitle)
                .a11y(|a| a.role(Role::Heading(1)))
                .id(day::id!(player_title)),
            row((
                button(res::str::cmd_play())
                    .action(move || scene.play())
                    .id(day::id!(play_button)),
                button(res::str::cmd_stop())
                    .action(move || scene.stop_engine())
                    .id(day::id!(stop_button)),
            ))
            .spacing(Space::S),
            label(move || {
                match scene.engine_status.get() {
                    EngineStatus::Idle => res::str::engine_state_idle(),
                    EngineStatus::Connecting => res::str::engine_state_connecting(),
                    EngineStatus::Waiting => res::str::engine_state_waiting(),
                    EngineStatus::Buffering => res::str::engine_state_buffering(),
                    EngineStatus::Playing => res::str::engine_state_playing(),
                    EngineStatus::Ended => res::str::engine_state_ended(),
                    EngineStatus::Error(detail) => res::str::engine_state_error(detail),
                }
                .format()
            })
            .id(day::id!(player_state)),
            label(move || {
                let stats = scene.engine_stats.get();
                res::str::engine_readouts(res::str::EngineReadouts {
                    buffer: format!("{:.1}", stats.buffer_secs),
                    reconnects: stats.reconnects.to_string(),
                    underruns: stats.underruns.to_string(),
                })
                .format()
            })
            .secondary()
            .id(day::id!(player_stats)),
            label(res::str::volume_label()).id(day::id!(volume_label)),
            row((
                slider(scene.volume)
                    .range(0.0..=100.0)
                    .step(5.0)
                    .a11y(|a| a.label(res::str::volume_label()))
                    .id(day::id!(volume_slider)),
                label(move || {
                    res::str::volume_percent(format!("{}", scene.volume.get().round() as i64))
                        .format()
                })
                .id(day::id!(volume_value)),
            ))
            .spacing(Space::S),
            label(res::str::sleep_label()).id(day::id!(sleep_label)),
            row((
                slider(scene.sleep_minutes)
                    .range(0.0..=120.0)
                    .step(5.0)
                    .a11y(|a| a.label(res::str::sleep_label()))
                    .id(day::id!(sleep_slider)),
                label(move || {
                    let minutes = scene.sleep_minutes.get().round() as i64;
                    if minutes == 0 {
                        res::str::sleep_off().format()
                    } else {
                        res::str::sleep_minutes(minutes.to_string()).format()
                    }
                })
                .id(day::id!(sleep_value)),
            ))
            .spacing(Space::S),
        ))
        .spacing(Space::M)
        .padding(Space::L),
    )
}
