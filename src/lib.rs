// SPDX-License-Identifier: GPL-2.0-or-later
//! Nanhana! WebSocket Player: a generic listen-only client for live
//! voice communities speaking the listen protocol (see
//! protocol-spec-v1). Server list -> channel list -> player.
//! No comments, no ads, no tracking, no purchases.

use day::prelude::*;
use day_piece_settings::prelude::*;

mod api;
mod engine;
mod model;
mod pages;

use model::Scene;

day::resources!();
day::day_start!(options: res::window_options(), root);

day::routes! {
    /// The app's sections.
    pub(crate) enum Section {
        Servers => "servers",
        Channels => "channels",
        Player => "player",
        Settings => "settings",
    }
}

pub fn root() -> impl Piece {
    let prefs = Preferences::new()
        .about(
            About::from_manifest()
                .icon(res::images::icon)
                .tagline(res::str::about_tagline())
                .website("https://nanhana.nanhana.workers.dev")
                .source("https://github.com/Nanhana-WebSocket-Player/Nanhana-WebSocket-Player")
                .privacy("https://nanhana.nanhana.workers.dev/privacy")
                .link(
                    res::str::about_contact(),
                    "https://github.com/Nanhana-WebSocket-Player/Nanhana-WebSocket-Player/issues",
                )
                .licenses(res::str::about_license()),
        )
        .group(general_group(res::locales::ALL))
        .provider(&day_piece_appfair::APP_FAIR)
        .install();

    Scene::scoped(move |scene| {
        nav(scene.section)
            .title(res::str::app_title())
            .items((
                item(Section::Servers, res::str::nav_servers())
                    .icon(res::vectors::tab_items)
                    .page(pages::servers),
                item(Section::Channels, res::str::nav_channels())
                    .icon(res::vectors::tab_welcome)
                    .page(pages::channels),
                item(Section::Player, res::str::nav_player())
                    .icon(res::vectors::tab_player)
                    .page(pages::player),
                // Settings must stay reachable on desktop too: this app
                // installs no app menu, so the platform-menu entry that
                // `nav_item` relies on does not exist there.
                prefs
                    .nav_item_everywhere(Section::Settings)
                    .icon(res::vectors::tab_settings),
            ))
            .id(day::id!(nav))
    })
}
