"""The client: connects to a host, authenticates, and relays live typing both ways.

The client sends its own buffer as ``state`` (coalesced so a burst of keystrokes becomes a
single frame) and renders the host's relayed ``peer``/``join``/``leave`` events via the sink.
"""

from __future__ import annotations

import asyncio
import logging

from .iface import ChatSink, Transport
from . import protocol as p

log = logging.getLogger("livechat.client")

# Coalesce rapid keystrokes into one frame per window. 16ms ~= one frame at 60fps and keeps
# the wire quiet without introducing perceptible lag.
COALESCE_SECS = 0.016


class Client(Transport):
    def __init__(
        self,
        sink: ChatSink,
        *,
        host: str,
        port: int,
        name: str,
        password: str,
    ) -> None:
        super().__init__(sink)
        self.host = host
        self.port = port
        self.name = name
        self.password = password
        self.your_id: str | None = None
        self._reader: asyncio.StreamReader | None = None
        self._writer: asyncio.StreamWriter | None = None
        # Coalescing state for outgoing `state` frames.
        self._pending: str | None = None  # text waiting to be sent; None = nothing pending
        self._send_handle: asyncio.TimerHandle | None = None

    # --- transport API used by the TUI ----------------------------------------

    async def run(self) -> None:
        self.sink.on_status(f"connecting to {self.host}:{self.port} as {self.name!r}...")
        try:
            self._reader, self._writer = await asyncio.open_connection(self.host, self.port)
        except (ConnectionError, OSError) as exc:
            self.sink.on_status(f"connection failed: {exc}")
            self.sink.on_disconnect()
            return

        try:
            await p.send_frame(self._writer, p.Hello(self.name, self.password))
            msg = await p.read_frame(self._reader)
        except (ConnectionError, OSError, asyncio.IncompleteReadError, ValueError) as exc:
            self.sink.on_status(f"handshake error: {exc}")
            self.sink.on_disconnect()
            return

        if isinstance(msg, p.Bye):
            self.sink.on_rejected(msg.reason)
            self.sink.on_disconnect()
            await self._close()
            return
        if not isinstance(msg, p.Welcome):
            self.sink.on_status(f"protocol error: expected welcome, got {type(msg).__name__}")
            self.sink.on_disconnect()
            await self._close()
            return

        self.your_id = msg.your_id
        self.sink.on_welcome(self.your_id, msg.name)
        # Populate the roster the host sent (everyone but ourselves).
        for entry in msg.peers:
            if entry["id"] == self.your_id:
                continue
            self.sink.on_join(entry["id"], entry["name"])
            if entry.get("text"):
                self.sink.on_peer(entry["id"], entry["name"], entry["text"])
        self.sink.on_status(f"connected — {len(msg.peers)} other(s) online")

        # Event loop.
        try:
            while True:
                msg = await p.read_frame(self._reader)
                if msg is None:
                    break
                if isinstance(msg, p.Join):
                    self.sink.on_join(msg.id, msg.name)
                elif isinstance(msg, p.Leave):
                    self.sink.on_leave(msg.id)
                elif isinstance(msg, p.Peer):
                    self.sink.on_peer(msg.id, msg.name, msg.text)
                elif isinstance(msg, p.Bye):
                    self.sink.on_rejected(msg.reason)
                    break
        except asyncio.CancelledError:
            # App is quitting and cancelled this worker — close quietly, no disconnect event.
            await self._close()
            return
        except (asyncio.IncompleteReadError, ConnectionError, ValueError) as exc:
            log.debug("read ended: %r", exc)
        finally:
            self.sink.on_disconnect()
            await self._close()

    def send_state(self, text: str) -> None:
        """Coalesce: stash the latest buffer and flush at most once per COALESCE window."""
        self._pending = text
        if self._send_handle is not None:
            return  # already scheduled; will pick up the latest _pending
        loop = asyncio.get_event_loop()
        self._send_handle = loop.call_later(COALESCE_SECS, self._flush)

    def _flush(self) -> None:
        self._send_handle = None
        text = self._pending
        self._pending = None
        writer = self._writer
        if text is None or writer is None or writer.is_closing():
            return
        asyncio.create_task(self._send_state(text))

    async def _send_state(self, text: str) -> None:
        try:
            await p.send_frame(self._writer, p.State(text))
        except (ConnectionError, OSError) as exc:
            log.debug("state send failed: %r", exc)

    async def shutdown(self) -> None:
        await self._close()

    async def _close(self) -> None:
        if self._send_handle is not None:
            self._send_handle.cancel()
            self._send_handle = None
        w = self._writer
        if w is not None and not w.is_closing():
            w.close()
            try:
                await w.wait_closed()
            except (ConnectionError, OSError):
                pass