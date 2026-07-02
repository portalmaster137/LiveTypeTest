# livechat

Live, character-by-character CLI chat. One person **hosts**; everyone else **connects
directly** to the host (no central relay). Each participant sees one editable box for
themselves and one read-only, wrapping box for every other person — updated live, keystroke
by keystroke, as anyone types. Nothing is saved; it's purely live.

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

Requires [uv](https://docs.astral.sh/uv/). From the project directory:

```bash
uv sync            # create the venv and install textual
```

## Usage

Run one terminal as the host and one terminal per client. All commands via `uv run` so the
managed environment is used automatically.

**Host:**

```bash
uv run python -m livechat host --port 5000 --password SECRET --name Alice
```

**Client:**

```bash
uv run python -m livechat client --host <host-ip> --port 5000 --password SECRET --name Bob
```

Flags:

| Flag         | host | client | default     | meaning                                      |
|--------------|:----:|:------:|-------------|----------------------------------------------|
| `--port`     |  ✓   |   ✓    | `5000`      | port to listen on / connect to                |
| `--password` |  ✓   |   ✓    | — (required)| shared password                               |
| `--name`     |  ✓   |   ✓    | — (required)| your display name (de-duplicated on collision)|
| `--bind`     |  ✓   |        | `0.0.0.0`   | interface to bind (default = all)            |
| `--host`     |      |   ✓    | — (required)| host address to connect to                    |

In the TUI: type in the bottom box to broadcast live. Press **Ctrl+Q** to quit.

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
   # then: uv run python -m livechat client --host 127.0.0.1 --port 5000 ...
   ```

TLS (wrapping the sockets with the stdlib `ssl` module) is a small, future addition that
wouldn't change the wire protocol or the TUI. Until then, treat the plaintext mode as
untrusted-network-unsafe.

## How it works

- **Protocol** (`src/livechat/protocol.py`): length-prefixed JSON frames (`hello`,
  `welcome`, `join`, `leave`, `state`, `peer`, `bye`). Pure, unit-testable.
- **Host** (`src/livechat/host.py`): asyncio TCP server, password auth, relays each
  client's `state` to everyone else as `peer`. The host is itself a participant (id `host`);
  its own typing is fed straight into the relay.
- **Client** (`src/livechat/client.py`): connects, authenticates, sends its buffer as `state`
  (coalesced to one frame per ~16ms so a burst of keystrokes doesn't flood the wire) and
  renders `peer`/`join`/`leave` events.
- **TUI** (`src/livechat/tui.py`): one Textual app shared by host and client. A network worker
  posts events to the UI via a `ChatSink`; the app updates one wrapping box per peer plus an
  editable `TextArea` for yourself. The full current buffer is sent on every change, so
  backspace/edits just work.

## Layout

```
src/livechat/
  protocol.py   # wire frames + message dataclasses
  iface.py      # ChatSink protocol + Transport base (TUI<->network boundary)
  host.py       # asyncio server + host participant
  client.py     # connection + coalesced send_state
  tui.py        # Textual app, shared by host and client
  __main__.py   # argparse entrypoint (host|client)
```