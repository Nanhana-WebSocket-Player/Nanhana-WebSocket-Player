# Privacy Policy — Nanhana! WebSocket Player

Last updated: 2026-12-13

Nanhana! WebSocket Player ("the app") is a listen-only player for live
voice communities that speak the open listen protocol. Nanhana! is
registered by default; you can add other servers by URL.

This policy describes what the app itself does with data. The app is
open source (GPL-2.0-or-later), so you can verify every statement here
against the source code in this repository.

## The short version

- No account, no sign-up, and no personal information is collected.
- No advertising, no analytics, and no tracking of any kind.
- The app only listens. It never sends microphone audio, comments, or
  any other content from you.
- The only network connections the app makes are to the server you
  have selected (by default, Nanhana!).

## Data stored on your device

The app stores the following on your device only. None of it is sent
anywhere except as described in the next section.

- **Your server list**: for each registered server, its display name,
  its base URL, and whether you marked it as a favorite. Nanhana! is
  registered as a favorite on first launch. You can delete any server
  from the list at any time, which removes its entry from the device.
- **App settings** you choose, such as the interface language.

Volume and the sleep timer are kept only while the app is running and
are not saved. Received audio is buffered in memory for playback only;
the app does not record or save streams.

Uninstalling the app removes its locally stored data, subject to your
operating system's usual behavior.

## Data sent to a server

To show channel status and play audio, the app connects to the server
you have selected:

- It periodically requests the server's channel list (live status and
  listener counts) while the app is running.
- When you add a server, it requests that server's information once
  to check that it speaks the listen protocol and to get its name.
- When you play a channel, it opens a listening connection for that
  channel and receives the live audio.

These requests contain no account, name, identifier, or content from
you. However, as with any internet connection, the server you connect
to can see technical information inherent to the connection itself,
such as your IP address, the time of the connection, and which
channel you are listening to. While you listen, you are included in
that channel's listener count. What a server logs and how long it
keeps logs is up to whoever operates that server.

Connections use encrypted transport (HTTPS / WSS) when the server's
URL uses `https://`, which is the default for Nanhana! and for URLs
you type without a scheme. If you deliberately add a server with an
`http://` URL, that connection is not encrypted.

## Third-party servers

The app is a generic client: you can add servers run by other
communities. This policy covers the app only. When you connect to a
server operated by someone else, that operator's own privacy policy
and practices apply to your connection to their server. Only add
servers you trust.

## Distribution through App Fair and app stores

The app is distributed through the App Fair project, which publishes
it to app stores such as the Apple App Store and Google Play under
App Fair's own developer accounts. Downloading, installing, and
updating the app through a store is subject to that store's and App
Fair's own privacy policies; any data they collect in that process is
outside this policy and is not shared with the app.

## Children

The app collects no personal information from anyone, including
children. Live voice content comes from the server you connect to and
is the responsibility of that server's operator.

## Changes to this policy

If the app's data handling changes, this policy will be updated in
this repository and the "Last updated" date above will change.
Because the app collects no contact information, changes cannot be
announced individually.

## Contact

Questions about this policy or the app are welcome as an issue or
discussion in this GitHub repository:
<https://github.com/Nanhana-WebSocket-Player/Nanhana-WebSocket-Player>
