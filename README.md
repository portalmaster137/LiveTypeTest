# livechat

Live, character-by-character CLI chat. One person **hosts**; everyone else **connects
directly** to the host (no central relay). Each participant sees one editable box for
themselves and one read-only, wrapping box for every other person — updated live, keystroke
by keystroke, as anyone types. Nothing is saved; it's purely live.

A single native Rust binary — no Python runtime, no packaging step.

```
  you (Alice, hosting)            Bob                   Carol
 ┌─────────────────────┐   ┌──────────────────┐   ┌──────────────────┐
 │ you — Alice         │   │ you — Bob        │   │ you — Carol      │
 │ [ editable box   ]  │   │ [ editable box ] │   │ [ editable box ] │
 │                     │   │                  │   │                  │
 │ Bob   │ hi everyone │   │ Alice │ hi every │   │ Alice │ hi every │
 │ Carol │ …           │   │ Carol │ …        │   │ Bob   │ hi every │
 └─────────────────────┘   └──────────────────┘   └──────────────────┘
```

## Setup

Requires [Rust](https://www.rust-lang.org/) (stable). From the project directory:

```bash
cargo build --release      # produces target/release/livechat
```

Or just `cargo run --release -- ...` to build-and-run in one step.

## Usage

Run one terminal as the host and one terminal per client. With no subcommand, the program
walks you through the options interactively (host/client, name, password, port, …).

```bash
cargo run --release               # interactive prompts
```

**Host:**

```bash
cargo run --release -- host --password SECRET --name Alice
```

On startup the host prints a **connection string** (also shown on a line in the TUI) encoding
its address, port, and password — but **not** a name, since each client supplies their own:

```
livechat1:eyJob3N0IjoiMTkyLjAuMi41IiwicG9ydCI6NTAwMCwicGFzc3dvcmQiOiJTRUNSRVQifQ==
```

Share that string with clients.

**Client:**

```bash
# Easy: paste the connection string, just add your name.
cargo run --release -- client --connect livechat1:eyJob3... --name Bob

# Or spell the details out:
cargo run --release -- client --host <host-ip> --port 5000 --password SECRET --name Bob
```

Flags:

| Flag         | host | client | default     | meaning                                       |
|--------------|:----:|:------:|-------------|-----------------------------------------------|
| `--port`     |  ✓   |   ✓    | `5000`      | port to listen on / connect to                 |
| `--password` |  ✓   |   ✓    | — (required)| shared password (or via `--connect`)          |
| `--name`     |  ✓   |   ✓    | — (required)| your display name (de-duplicated on collision) |
| `--bind`     |  ✓   |        | `0.0.0.0`   | interface to bind (default = all)             |
| `--advertise`|  ✓   |        | auto-detect | address to put in the connection string        |
| `--host`     |      |   ✓    | — (required)| host address to connect to (or via `--connect`)|
| `--connect`  |      |   ✓    | —           | paste a `livechat1:…` string; supplies host/port/password |

In the TUI: type in the bottom box to broadcast live. `PageUp`/`PageDown` scroll the peer
area. Press **Ctrl+Q** to quit.

## Exposing the host over the internet

The host binds to `0.0.0.0` by default, so it listens on every interface. To reach it from
outside your LAN you need the port reachable from the public internet. Options:

- **Port forwarding:** forward `--port` on your router to the host machine.
- **Tunnel (no router config, recommended for trying it out):** run an SSH reverse tunnel or
  a tool like `ngrok`/`frp`/Tailscale Funnel, then point clients at the tunnel's address.
- **Cloud box:** run the host on a VM with a public IP.

## Security caveat

The password is sent **in cleartext** over a raw TCP socket. On a trusted LAN that's fine;
over the public internet it is sniffable and the connection is not authenticated/encrypted
beyond the password.

Recommended for now:

1. **Run it inside an SSH tunnel** (zero code) — connect clients to `localhost` on the far
   end of the tunnel. This wraps the whole thing in SSH's encryption and auth.
   ```bash
   ssh -L 5000:localhost:5000 user@host-machine
   # then: livechat client --host 127.0.0.1 --port 5000 ...
   ```

TLS (wrapping the TCP sockets with `rustls`) is a small, future addition that wouldn't change
the wire protocol or the TUI. Until then, treat the plaintext mode as untrusted-network-unsafe.

## How it works

A 2-crate Cargo workspace:

- **`crates/protocol`** — the wire format, isolated and golden-fixture-tested. Length-prefixed
  JSON frames (`hello`, `welcome`, `join`, `leave`, `state`, `peer`, `bye`): a 4-byte
  big-endian length header + UTF-8 JSON body. Pure, no async.
- **`crates/app`** — the binary (`livechat`):
  - **`net/host`** — a tokio **actor**: one task owns the peer map (no locks), per-connection
    reader/writer tasks with bounded write channels. Password auth, relays each client's
    `state` to everyone else as `peer`. The host is itself a participant (id `host`); its own
    typing is fed straight into the relay.
  - **`net/client`** — connects, authenticates, sends its buffer as `state` (coalesced to one
    frame per ~16ms so a burst of keystrokes doesn't flood the wire) and renders
    `peer`/`join`/`leave` events.
  - **`tui`** — a [ratatui](https://ratatui.rs/) + [crossterm](https://github.com/crossterm-rs/crossterm)
    app shared by host and client. A single `tokio::select!` loop drains network events and
    keypresses; the network task talks to the UI only through `UiEvent`/`UiCommand` channels.
    One wrapping box per peer plus a custom editable box for yourself. The full current buffer
    is sent on every change, so backspace/edits just work.

The wire protocol is byte-identical to the original Python implementation (verified against
captured fixtures in `crates/protocol/tests/golden.rs`).

## Layout

```
crates/
  protocol/        # wire frames + message enum + encode/decode (golden-tested)
    src/lib.rs
    tests/golden.rs
  app/             # the `livechat` binary
    src/
      main.rs          # clap entrypoint (host|client) + channel wiring
      connect.rs       # connection-string encode/decode (livechat1:base64(json))
      events.rs        # UiEvent / UiCommand (UI <-> network boundary)
      prompt.rs        # interactive prompts (no-subcommand mode)
      net/
        io.rs          # async read_frame / write_frame
        host.rs        # host actor + per-conn reader/writer tasks
        client.rs      # connect + handshake + 16ms coalesced send
      tui/
        mod.rs         # ratatui app: AppState, draw, event loop, terminal guard
        editor.rs      # custom multi-line self-editor (wrapping + caret)
```

## History

This is a full migration from a Python 3.14 + [Textual](https://textual.textualize.io/) app
to Rust. The original Python implementation is preserved on the `legacy/python` branch for
reference.