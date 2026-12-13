# Nanhana! WebSocket Player

A generic, listen-only player for live voice communities that speak the
open listen protocol (`protocol-spec-v1`): server list → channel list →
player. Nanhana! (なんはな！) is registered by default and opens with
room 1 selected; other servers can be added by URL.

Features: live status and listener counts (polled every 10 seconds),
favorites pinned to the top, a sleep timer, volume control, automatic
reconnect with a waiting state, and UI in English, Japanese, Korean,
and Traditional Chinese. No comments, no ads, no tracking, no
purchases. GPL-2.0-or-later.

## Run it

```sh
day doctor
day launch -t windows-winui   # or ios-uikit / android-material / web-dom
cargo test
cargo clippy --all-targets -- -D warnings
```

Audio is raw PCM over WebSocket, played by the self-built engine in
`src/engine.rs` (jitter buffer: start 2.0 s, resume 1.0 s, resync past
4 s; reconnect backoff 1→2→5→10 s; `{"t":"end"}` never reconnects).
