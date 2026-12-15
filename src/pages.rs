// SPDX-License-Identifier: GPL-2.0-or-later
//! The three screens: server list, channel list, player.
//!
//! The composition follows Day Showcase (daybrite/Day-Showcase): a
//! capped, centered content column; a Title2 heading; titled cards
//! (`.card()`) for lists and the player; grouped `form`/`section`
//! cards with footnote section headers for settings-like rows;
//! bordered secondary buttons beside one prominent primary action;
//! icon-bearing rows with a title over a secondary footnote detail;
//! and tabular, width-reserved numeric readouts beside sliders.
//! The colours are the platform's, as in the showcase: no tint in
//! Day.toml, no page background or heading colour override, so the
//! system grouped background, white cards, and blue accent carry
//! the screens in both appearances.

use crate::engine::EngineStatus;
use crate::model::{LoadState, Scene, ServerEntryFields};
use crate::res;
use day::prelude::*;

/// The widest the content column grows before it stops and centers
/// instead (Day Showcase's `CONTENT_MAX_WIDTH`): a desktop window is
/// far wider than a comfortable reading measure, and a phone never
/// reaches the cap, so mobile layout is unchanged.
const CONTENT_MAX_WIDTH: f64 = 680.0;

/// The standard page: a scrolling, padded column capped at the
/// reading measure and centered in whatever width is left.
fn page(body: impl Piece) -> impl Piece {
    scroll(
        column((body.max_width(CONTENT_MAX_WIDTH),))
            .align(HAlign::Center)
            .grow(Dimension::Width)
            .padding(Space::L),
    )
}

/// A page's title heading, in the gallery's style: Title2, bold,
/// in the default text colour. Kept in-content on every platform so
/// the dayscript anchors (`*_title`) always resolve.
fn heading<M>(title: impl IntoText<M>, title_id: ElementId) -> impl Piece {
    label(title)
        .font(Font::Title2)
        .bold()
        .a11y(|a| a.role(Role::Heading(1)))
        .id(title_id)
}

/// A titled card: a Headline title (and an optional secondary
/// footnote subtitle) over its body, on the platform's grouped
/// card surface — Day Showcase's `gallery::card` / `group`.
fn card(title: LocalizedText, subtitle: Option<LocalizedText>, body: impl Piece) -> impl Piece {
    let titles = column((
        label(title).font(Font::Headline),
        subtitle.map(|text| label(text).font(Font::Footnote).secondary()),
    ))
    .spacing(1.0)
    .align(HAlign::Leading)
    .grow(Dimension::Width);
    column((titles, body.grow(Dimension::Width)))
        .spacing(Space::M)
        .align(HAlign::Leading)
        .grow(Dimension::Width)
        .card()
}

/// Buttons that belong together: one row, wrapping onto a second
/// line where the card is narrow (Day Showcase's `gallery::actions`).
fn actions(buttons: impl PieceSeq + 'static) -> impl Piece {
    row(buttons)
        .spacing(Space::S)
        .align(VAlign::Center)
        .fit(RowFit::Wrap { run_spacing: 8.0 })
}

/// A sentence of explanation inside a card, in the secondary
/// footnote style (Day Showcase's `gallery::note`).
fn note<M>(text: impl IntoText<M>) -> impl Piece {
    label(text)
        .font(Font::Footnote)
        .secondary()
        .grow(Dimension::Width)
}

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
    page(
        column((
            heading(res::str::nav_servers(), day::id!(servers_title)),
            card(
                res::str::servers_list_title(),
                None,
                keyed(
                    move || Some(scene.server_keys()),
                    move |keys| {
                        let rows: Vec<AnyPiece> = keys
                            .iter()
                            .map(|&id| {
                                let entry = scene.servers.elem(id);
                                let name = entry.name().peek();
                                let base_url = entry.base_url().peek();
                                let favorite = entry.favorite().peek();
                                let selected = scene.selected_server.get_untracked() == Some(id);
                                column((
                                    row((
                                        column((
                                            button(name)
                                                .plain()
                                                // The star belongs to the Favorite
                                                // button alone, so the server name
                                                // always carries the home icon.
                                                .icon(Symbol::Home)
                                                .selected(selected)
                                                .action(move || scene.select_server(id))
                                                .a11y(|a| a.label(res::str::open_server()))
                                                .id(day::id!(server_open)),
                                            label(base_url)
                                                .font(Font::Footnote)
                                                .secondary()
                                                .single_line(),
                                        ))
                                        .spacing(2.0)
                                        .align(HAlign::Leading)
                                        .grow(Dimension::Width),
                                        actions((
                                            button(res::str::cmd_favorite())
                                                .bordered()
                                                .icon(Symbol::Star)
                                                .selected(favorite)
                                                .action(move || scene.toggle_favorite(id))
                                                .id(day::id!(server_favorite)),
                                            button(res::str::cmd_delete())
                                                .bordered()
                                                .icon(Symbol::Delete)
                                                .action(move || scene.remove_server(id))
                                                .id(day::id!(server_delete)),
                                        )),
                                    ))
                                    .spacing(Space::S)
                                    .align(VAlign::Center)
                                    .fit(RowFit::Wrap { run_spacing: 8.0 }),
                                    divider(),
                                ))
                                .spacing(Space::S)
                                .align(HAlign::Leading)
                                .grow(Dimension::Width)
                                .any()
                            })
                            .collect();
                        column(rows).spacing(Space::S).align(HAlign::Leading)
                    },
                ),
            ),
            form((section((
                labeled(
                    res::str::server_url_label(),
                    text_field(scene.new_server_url)
                        .placeholder(res::str::add_server_hint())
                        .id(day::id!(add_server_field)),
                ),
                actions((button(res::str::cmd_add_server())
                    .prominent()
                    .icon(Symbol::Add)
                    .action(move || crate::api::add_server(scene))
                    .id(day::id!(add_server_button)),)),
                note(move || match scene.add_server_state.get() {
                    LoadState::Loading => res::str::state_loading().format(),
                    LoadState::Error(detail) => res::str::state_error(detail).format(),
                    _ => String::new(),
                })
                .id(day::id!(add_server_state)),
            ))
            .title(res::str::add_server_label()),)),
        ))
        .spacing(Space::L)
        .align(HAlign::Leading),
    )
}

/// Channel list for the selected server, refreshed by polling.
pub(crate) fn channels() -> impl Piece {
    let scene = Scene::ambient();
    page(
        column((
            row((
                heading(res::str::nav_channels(), day::id!(channels_title)),
                spacer(),
                button(res::str::cmd_refresh())
                    .bordered()
                    .icon(Symbol::Refresh)
                    .action(move || crate::api::refresh_channels(scene))
                    .id(day::id!(channels_refresh)),
            ))
            .spacing(Space::S)
            .align(VAlign::Center)
            .fit(RowFit::Wrap { run_spacing: 8.0 }),
            card(
                res::str::channels_list_title(),
                None,
                column((
                    note(move || match scene.channels_state.get() {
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
                                    let live = channel.live;
                                    let status = if live {
                                        res::str::channel_live(channel.listeners.to_string())
                                            .format()
                                    } else {
                                        res::str::channel_offline().format()
                                    };
                                    let detail = match (&channel.host, &channel.title) {
                                        (Some(host), Some(title)) => {
                                            format!("{host} — {title}")
                                        }
                                        (Some(host), None) => host.clone(),
                                        (None, Some(title)) => title.clone(),
                                        (None, None) => String::new(),
                                    };
                                    column((
                                        button(channel.name.clone())
                                            .plain()
                                            .icon(if live { Symbol::Play } else { Symbol::Circle })
                                            .action(move || scene.open_channel(&channel))
                                            .a11y(|a| a.label(res::str::open_channel()))
                                            .id(day::id!(channel_open)),
                                        // The status line: the system accent
                                        // while live, like the target row's
                                        // accent in the showcase list;
                                        // secondary otherwise.
                                        if live {
                                            label(status)
                                                .font(Font::Footnote)
                                                .color(SystemColor::Accent)
                                                .tabular()
                                                .any()
                                        } else {
                                            label(status).font(Font::Footnote).secondary().any()
                                        },
                                        label(detail)
                                            .font(Font::Footnote)
                                            .secondary()
                                            .single_line(),
                                        divider(),
                                    ))
                                    .spacing(2.0)
                                    .align(HAlign::Leading)
                                    .grow(Dimension::Width)
                                    .any()
                                })
                                .collect();
                            column(rows).spacing(Space::S).align(HAlign::Leading)
                        },
                    ),
                ))
                .spacing(Space::S)
                .align(HAlign::Leading),
            ),
        ))
        .spacing(Space::L)
        .align(HAlign::Leading),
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
    // Moving the sleep slider mid-session re-arms the countdown
    // from the new value (0 cancels it), so the remaining-time
    // bar always shows when the sound will actually stop. The
    // first firing is the page being built, not a user change,
    // so it only records the value — revisiting this page must
    // not restart a countdown already running.
    let seen_sleep = std::cell::Cell::new(None::<f64>);
    bind(
        move || scene.sleep_minutes.get(),
        move |value: &f64| {
            let previous = seen_sleep.replace(Some(*value));
            if previous.is_some() && previous != Some(*value) && scene.engine_running() {
                scene.arm_sleep_timer();
            }
        },
    );
    page(
        column((
            // The channel name is data, not UI prose, so it rides
            // the heading as a plain reactive string.
            heading(
                move || scene.selected_channel_name.get(),
                day::id!(player_title),
            ),
            card(
                res::str::player_card_title(),
                None,
                column((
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
                    .font(Font::Headline)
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
                    .font(Font::Footnote)
                    .secondary()
                    .tabular()
                    .id(day::id!(player_stats)),
                    actions((
                        button(res::str::cmd_play())
                            .prominent()
                            .icon(Symbol::Play)
                            .action(move || scene.play())
                            .id(day::id!(play_button)),
                        button(res::str::cmd_stop())
                            .bordered()
                            .icon(Symbol::Stop)
                            .action(move || scene.stop_engine())
                            .id(day::id!(stop_button)),
                    )),
                ))
                .spacing(Space::M)
                .align(HAlign::Leading),
            ),
            form((
                section((row((
                    slider(scene.volume)
                        .range(0.0..=100.0)
                        .step(5.0)
                        .a11y(|a| a.label(res::str::volume_label()))
                        .id(day::id!(volume_slider))
                        .grow(Dimension::Width),
                    label(move || {
                        res::str::volume_percent(format!("{}", scene.volume.get().round() as i64))
                            .format()
                    })
                    .tabular()
                    .id(day::id!(volume_value))
                    .reserving("100%"),
                ))
                .spacing(Space::S)
                .align(VAlign::Center),))
                .title(res::str::volume_label()),
                section((
                    row((
                        slider(scene.sleep_minutes)
                            .range(0.0..=120.0)
                            .step(1.0)
                            .a11y(|a| a.label(res::str::sleep_label()))
                            .id(day::id!(sleep_slider))
                            .grow(Dimension::Width),
                        label(move || {
                            let minutes = scene.sleep_minutes.get().round() as i64;
                            if minutes == 0 {
                                res::str::sleep_off().format()
                            } else {
                                res::str::sleep_minutes(minutes.to_string()).format()
                            }
                        })
                        .tabular()
                        .id(day::id!(sleep_value))
                        .reserving("120 min"),
                    ))
                    .spacing(Space::S)
                    .align(VAlign::Center),
                    // The remaining time, draining: a bar that
                    // empties as the timer runs down, with the
                    // exact time left beside it. Empty and blank
                    // while no timer is counting down, so the
                    // layout does not jump when one is armed.
                    row((
                        progress(move || {
                            crate::model::sleep_fraction(
                                scene.sleep_remaining_secs.get(),
                                scene.sleep_total_secs.get(),
                            )
                        })
                        .a11y(|a| a.label(res::str::sleep_remaining_label()))
                        .id(day::id!(sleep_remaining_bar))
                        .grow(Dimension::Width),
                        label(move || {
                            let remaining = scene.sleep_remaining_secs.get();
                            if remaining <= 0.0 {
                                String::new()
                            } else {
                                res::str::sleep_remaining(crate::model::format_sleep_remaining(
                                    remaining,
                                ))
                                .format()
                            }
                        })
                        .font(Font::Footnote)
                        .secondary()
                        .tabular()
                        .id(day::id!(sleep_remaining_value))
                        .reserving("120:00"),
                    ))
                    .spacing(Space::S)
                    .align(VAlign::Center),
                ))
                .title(res::str::sleep_label()),
            )),
        ))
        .spacing(Space::L)
        .align(HAlign::Leading),
    )
}
