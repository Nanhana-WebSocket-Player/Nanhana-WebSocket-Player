# Listening Client Protocol Specification v1 (Generalized Draft)

> **Status: draft.** This document is a proposal, published for feedback. It generalizes the existing implementation of [Nanhana!](https://nanhana.nanhana.workers.dev), a small Japanese voice live-streaming community, into a public specification that other small communities can implement. Nanhana! is the reference implementation; the generalized endpoints described here are being added to its server. Feedback, questions, and implementation reports are very welcome — please open an issue or discussion in this repository.

Created: 2026-12-11 (Japanese original), English edition: 2026-12-13
Basis: `protocol-spec-v0.md` documented the then-current Nanhana! implementation. This v1 keeps its measured facts (audio format, jitter buffer numbers, error responses, WAV bridge) and removes only the Nanhana!-specific concept of "rooms", following the maintainer's decision on 2026-12-11 to generalize the protocol.

---

## 1. Overview and concepts

- This specification is a **minimal contract for listening to live voice streams**. How the host sends microphone audio, comments, profiles, and everything else is out of scope; each community keeps its existing way of doing those.
- There are only three concepts:
  - **Server**: one community (e.g. Nanhana!). It has a name and a description.
  - **Channel**: a listenable unit inside a server. It has an ID, a name, whether it is live, and a listener count.
  - **Listening client**: an app that lets people listen through a server list → channel list → playback flow.
- **No room system is assumed.** A server with a single channel (the smallest community setup), a server with several named channels (e.g. "chat", "music"), and a server with many numbered rooms (Nanhana!) can all be represented the same way.
- Audio is not stored or recorded; it is relayed live and discarded. The relayed audio is uncompressed raw PCM, so a listening client only needs to "take the PCM received over WebSocket and schedule it on its own audio engine".
- There are two listening paths, as in v0:
  1. **WebSocket path** (the main subject of this specification): low latency (about 1–3 seconds measured).
  2. **HTTP endpoint** (Section 8, optional): a bridge that streams WAV for media players.
- Transport is TLS (`https` / `wss`) in principle; plain `localhost` for development is the only acceptable exception.
- Listening requires no account or token in the basic form (a public server). Authentication for locked streams is left as an extension (Section 10).

## 2. Fetching server information

When a user registers a server's base URL (e.g. `https://example.com`) in the client, the client first fetches the server information.

```
GET <base URL>/api/listen/server
```

Response (JSON, 200):

```json
{
  "protocol": 1,
  "name": "なんはな！",
  "description": "音声配信とコメントのコミュニティ",
  "channels_url": "/api/listen/channels",
  "listen_url": "/api/listen/ws",
  "audio": { "codec": "pcm_s16le", "channels": 1, "sample_rate": 48000 }
}
```

| Field | Required | Meaning |
|---|---|---|
| `protocol` | required | Version of this specification (integer). This document is `1` |
| `name` | required | The server's display name. Clients display it as-is |
| `description` | optional | A one-line description |
| `channels_url` | optional | URL of the channel list (may be relative). Defaults to `/api/listen/channels` |
| `listen_url` | optional | URL of the listening connection (WebSocket, may be relative). Defaults to `/api/listen/ws`. Against an `https` base it is read as `wss` |
| `audio` | optional | Declaration of the audio format (Section 5). Defaults to PCM16LE, mono, 48,000 Hz |

- The endpoint locations can be overridden in the server information so that existing sites can implement them within their current URL layout. A minimal implementation simply uses the default paths.
- Supporting ETag / 304 is recommended (clients may refetch periodically).
- If the server information cannot be fetched, or `protocol` is an unknown version, the client treats the server as unsupported and shows the user why.

## 3. Fetching the channel list

```
GET <channels_url>
```

Response (JSON, 200):

```json
{
  "channels": [
    { "id": "1", "name": "1号室", "live": true,  "listeners": 12,
      "title": "夜のおしゃべり", "host": "なんはなちゃん",
      "started_at": 1765400000000, "ends_at": 1765407200000 },
    { "id": "2", "name": "2号室", "live": true,  "listeners": 3 },
    { "id": "3", "name": "3号室", "live": false, "listeners": 0 }
  ]
}
```

| Field | Required | Meaning |
|---|---|---|
| `id` | required | Channel ID (string). Unique within the server and **must not change**. Characters that can go into a URL query as-is (alphanumerics, `-`, `_`) are recommended |
| `name` | required | The channel's display name. Clients display it as-is ("1号室" or "chat" are both fine) |
| `live` | required | Whether a stream is currently live |
| `listeners` | required | Current listener count. `0` when not live |
| `title` | optional | Stream title (meaningful only while live) |
| `host` | optional | Host's display name (same) |
| `started_at` / `ends_at` | optional | Start / scheduled end (Unix milliseconds) |

- The server decides the ordering (clients display in that order; pinning favourites etc. is a client-side display concern).
- Even for servers with many channels, the whole list is returned in a single response. Pagination is not defined in this specification.
- **Updates are polling-based.** Stream start/end and listener-count changes are not pushed over WebSocket (inherited from the v0 design). Servers should support ETag / 304, and clients poll only while the screen is shown, at intervals of a few to a few dozen seconds (see Section 7).

## 4. The listening connection (WebSocket path)

### 4.1 Connecting

```
wss://<host><listen_url>?channel=<channel ID>
```

- `channel` is required and takes the `id` from the channel list as-is.
- On success the connection is established with `101`. **The server sends no greeting or initialization message right after connecting.** Audio frames starting to arrive is the signal that playback has begun (same as v0).
- No application-level keepalive is defined. Servers should answer standard WebSocket ping frames with pong (maintaining connections for hours is an open question, Section 10).
- **Listeners never need to send anything.** Servers may ignore any message received from a listener.

### 4.2 Connection errors

Errors are returned as HTTP responses before the upgrade. Clients need to read the HTTP status and JSON body of a failed upgrade.

| Condition | Response |
|---|---|
| The specified channel does not exist | `404 {"error":"channel_not_found"}` |
| No stream is live on that channel | `409 {"error":"not_live"}` |
| `channel` missing or invalid | `400 {"error":"bad_request"}` |
| No `Upgrade` header | `426 {"error":"websocket required"}` |
| Server cannot accept (limit reached, etc.) | `503 {"error":"unavailable"}` |

- v0's `bad_role` (streamer/listener distinction), `locked` (locked rooms), and `forbidden` (host token) are not part of this specification's core, because the hosting side and authentication are out of scope.

### 4.3 Message format

Binary messages (server → listener): the first byte is a marker, the rest is the payload.

| Marker | Meaning | Payload | Notes |
|---|---|---|---|
| `0x01` | Host's audio | PCM chunk (normally exactly 1 second) | The only kind the current reference implementation sends |
| `0x02` | (reserved, unused) | — | Purpose undecided (Section 10). Reserved for future extension |

- Frame length depends on the sample rate (at 48,000 Hz: 1 marker byte + 96,000 bytes). **Clients must not assume a fixed frame length.** Compute the playback duration from the payload length received.
- Defensive client behaviour: discard frames shorter than 2 bytes in total. Unknown markers may either be fed into the `0x01` playback path or discarded — either is fine, but the connection must not be dropped.

Text messages (server → all listeners, JSON): there is **only** this one kind.

| Message | Meaning | What follows |
|---|---|---|
| `{"t":"end"}` | The stream has ended | All sockets are closed with `1000` (reason `"ended"`) |

- v0's `{"t":"move"}` (moving between rooms) is not included; Nanhana! itself abolished it in v1080.
- Listener-count changes and stream starts are not notified over WebSocket (they are learned by polling the channel list, by design).

## 5. Audio format

| Item | Value |
|---|---|
| Encoding | PCM, signed 16-bit, little-endian (`pcm_s16le`) |
| Channels | Mono (1) |
| Sample rate | Default **48,000 Hz**. Can be declared via `audio.sample_rate` in the server information |
| Container / header | None (raw data) |
| Bitrate | At 48,000 Hz: 96,000 bytes/sec = 768 kbps (at 16,000 Hz: 256 kbps) |
| Chunking | The baseline is exactly 1.000 second per WebSocket binary message. Clients must nevertheless tolerate length variation (Section 4.3) |
| Float conversion | `sample / 32768` (the reference client's decoding) |

- Sample rates: the reference implementation (Nanhana!) sends 48,000 Hz. Servers concerned about bandwidth may declare and send 16,000 Hz (speech remains clear; Nanhana!'s WAV bridge defaults to 16 kHz and has been verified by listening). Clients must support 48,000 Hz and should support declared rates. The rate does not change mid-connection.
- Compressed codecs (Opus etc.) are not part of v1. Room is left to extend via `audio.codec` in the future (Section 9). The 768 kbps bandwidth cost is a known issue; declaring 16,000 Hz is the mitigation for now.

## 6. Ending and errors

### 6.1 Normal ending

When a stream ends, the server sends `{"t":"end"}` to all listeners and closes with `1000` (reason `"ended"`). The HTTP endpoint response (Section 8), if any, is closed at the same time. Clients do not distinguish the reason for ending (host action, time limit, admin stop, etc.).

### 6.2 Host disconnection and grace period (as seen by listeners)

- If the host's connection drops momentarily, the stream should not end immediately. The reference implementation allows a **1-second grace period**; if the host returns within it, the stream continues.
- Listener experience: on a short disconnection the audio stops but the connection stays alive, and audio returns on the same connection when the host is back. If it drags on, `end` plus disconnection arrives. Clients should wait through silence without dropping the connection themselves.

### 6.3 Mid-session failures

- A send failure to an individual listener must not stop the whole stream.
- Connections remaining after a stream ends are always closed by the procedure in 6.1.

## 7. Expected client behaviour

As a public specification, this section also records client-side guidelines (based on measurements from the reference clients: the Nanhana! web version and a prototype native playback engine).

### 7.1 Screens and flow

- The basic flow is **server list → channel list → playback**. The server list shows how many channels are live on each server; the channel list shows live status and listener counts.
- One server may be pre-registered in the initial state (in Nanhana! WebSocket Player, Nanhana! is the initial server and opens with room 1 selected). Users can add and remove other servers.
- **For a server with a single channel, the client may skip the channel list and go straight to playback.**
- Favourites (pinning frequently listened channels), sleep timers, multilingual UI, etc. are client-side features outside this specification (they require nothing from the server).

### 7.2 Polling guidelines

- Refetch the channel list only while the screen is shown, every 5–30 seconds as a guideline (the reference client's status sync is 5 seconds). Send `If-None-Match` when an ETag was returned.
- Polling may stop during playback (the audio connection itself proves liveness).

### 7.3 Playback (jitter buffer) guidelines

Measured values from the reference client, carried over from v0.

- Each arriving frame is decoded and scheduled at the playback head (the time the next audio should sound). The head advances by the frame's duration.
- **Initial buffer 2.0 seconds** (at start, `head = now + 2.0`).
- **On underrun** (scheduled audio catches up with the present), re-buffer **1.0 second**.
- **On overrun** (more than 4 seconds scheduled ahead), resynchronize: discard the scheduled audio, restart from the initial buffer, and return to live.
- Click avoidance: apply a linear fade of min(256, samples/2) samples at the start and end of each chunk (implementations processing a continuous stream may fade only at underrun/resync boundaries).
- The resulting perceived latency is **about 1–3 seconds**.

### 7.4 Disconnection and reconnection guidelines

- `{"t":"end"}` / close reason `"ended"` means the stream ended; **do not reconnect**. Return to the channel list display.
- On unexpected disconnection, automatic reconnection is allowed. Use backoff of 1 → 2 → 5 → 10 seconds as a guideline, and before reconnecting confirm the stream is still live via the channel list (or a `409 not_live` from the connection attempt). While `409` continues, treat it as "waiting for stream", retry about every 10 seconds, and move to playback automatically when the stream starts (verified behaviour of the prototype engine, stage 2).
- After reconnecting, reset the jitter buffer before receiving.

## 8. HTTP endpoint (WAV bridge, optional)

A bridge that lets media players receive live audio from a URL alone. Implementation is optional; a server without it still conforms to this specification. The reference implementation added it in v1076 and switched it to 16 kHz in v1077.

```
GET /api/listen/channel.wav?channel=<channel ID>[&rate=48]
```

| Item | Content |
|---|---|
| Rate selection | 48 kHz only when `rate=48`; everything else (including unspecified) is **16 kHz** |
| Not live | `409 {"error":"not_live"}` (JSON) |
| Channel does not exist | `404 {"error":"channel_not_found"}` |
| Live | `200`, `Content-Type: audio/wav`, `Cache-Control: no-store` |
| Authentication | None (same as the WebSocket path) |

The response body is a 44-byte WAV header with indefinite length (size fields `0xFFFFFFFF`), followed by a continuous stream of PCM without marker bytes. For 16 kHz the server band-limits and decimates (the reference implementation uses a 7-tap FIR `[1,3,6,7,6,3,1]/27`, keeping 1 of every 3 samples, 256 kbps). The response body closes when the stream ends.

Verified compatibility: Chromium `<audio>` and a Windows media player (via the Day prototype) play both 48 kHz and 16 kHz. **iOS AVPlayer is not expected to play an endless WAV** (unverified), so the WebSocket path is the main route for iOS.

## 9. Versioning policy

- `protocol` in the server information carries the version. Clients treat unknown versions as unsupported.
- Changes are **additive only** wherever possible (new fields, new endpoints, new markers); existing meanings (marker `0x01`, the PCM format, `end`) do not change. Clients ignore unknown fields.
- A change to existing meanings raises the version, with the difference documented. Once external implementations exist, breaking changes get an overlap period where old and new coexist.
- A server's implementation version (for Nanhana!, the worker version number) is separate from this specification's version.

## 10. Open questions

Listed as undecided rather than filled in by guesswork. The nine items from v0 Section 10 have been updated where generalization resolved or changed them.

1. **Name of the specification**: provisionally called the "Listening Client Protocol" here. The official name at publication (whether it carries the Nanhana! name or is neutral) is undecided.
2. **Purpose of marker `0x02`** (carried over from v0): the reference client has a second chain prepared, but the current server never sends it. What it was reserved for has not been identified. It stays reserved in this specification.
3. **Keepalive for long connections** (carried over from v0): answering ping with pong is recommended, but this document makes no guarantee about maintaining connections for hours against platform idle timeouts etc.
4. **Listener count limits** (carried over from v0): each server decides its own. Only the response at the limit, `503 unavailable`, is defined.
5. **Locked streams / authentication extension** (changed from v0's `vn`/`vt`): the core has no authentication. How a future locked-stream feature would pass tokens and appear in the channel list is undesigned.
6. **Frame arrival interval guarantees** (carried over from v0): frames are not guaranteed to arrive exactly every second. The jitter buffer (Section 7.3) absorbs this.
7. **WAV endpoint on iOS AVPlayer** (carried over from v0): unverified on real devices.
8. **HTTP endpoint concurrency and long-lived connections** (carried over from v0): production experience is limited to short tests.
9. **Extra channel-list information**: fields such as a server icon image, per-channel descriptions, or genres are undesigned. They will be added additively if needed.
10. **Definition of listener count**: connections vs. people, and whether WAV-bridge listeners are included, is up to each server. Treat it as a display guideline.
11. **Future compressed codecs**: the format for adding Opus etc. as `audio.codec` (frame boundaries, bitrate) is undesigned. This is expected to be the main answer to the bandwidth issue (768 kbps).

Of v0's open questions, "which host is the correct connection target" is resolved at the specification level by the server-information endpoint (the base URL determines the host). Which host Nanhana! treats as its official base URL remains an operational decision. "Differences from portal preview playback" was a Nanhana!-internal matter and is removed from this specification.

## 11. Mapping for Nanhana! (reference implementation)

Nanhana! maps onto this specification as the reference implementation. **The existing web version and its endpoints do not change.** The generalized endpoints are added as a thin layer on top of the existing machinery.

| This specification | In Nanhana! |
|---|---|
| Server | Nanhana! (base URL decided operationally; candidates are the production host and the `nanhana-stream` host) |
| Channel | Room. `id` is the room number as a string (`"1"`, `"2"`, …), `name` is "1号室", "2号室", … |
| Channel list | All rooms' states in a single response (new, separate from the existing per-room `GET /api/stream/status?room=<N>`) |
| `live` / `listeners` / `title` / `host` / `started_at` / `ends_at` | Correspond to the existing status fields `live` / `listeners` / `title` / `name` / `startedAt` / `endsAt` |
| Listening connection | The same relay as the existing `wss://<host>/api/stream/ws?role=listener&room=<N>`, with an added endpoint connectable via `channel=<room number>` |
| WAV bridge | A `channel` version corresponding to the existing `GET /api/stream/listen.wav?room=<N>` |
| Audio format | Declared 48,000 Hz (as today). 16 kHz is offered only as the WAV bridge default |

- The number of rooms is not fixed by this specification. However Nanhana!'s room count changes, the mapping stays "room number = channel ID, room name = channel name" (for example, with the current three-room setup the channel list simply has three entries, `id` `"1"`–`"3"`).
- Nanhana!-specific machinery — per-room stream-time budgets, who may start a stream, comments, points — is outside this specification. Listening clients do not need to know about it.
- Subtitles (ASR) are likewise outside this specification; a listening client receives audio only.
