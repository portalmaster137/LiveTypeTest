"""The host: an asyncio TCP server that is also a chat participant.

The host listens on a port, authenticates clients with a shared password, and relays each
client's live ``state`` to everyone else as ``peer``. The host's own typing is fed straight
into the relay (no socket round-trip for itself) and fanned out to clients.

Concurrency model: a single asyncio task per client connection; all state mutation happens on
the one event loop, so no locking is needed.
"""

from __future__ import annotations

import asyncio
import itertools
import logging
from dataclasses import dataclass, field

from .iface import ChatSink, Transport
from . import protocol as p

log = logging.getLogger("livechat.host")

HOST_ID = "host"  # the host participant's fixed id; never assigned to a client.

DEFAULT_BIND = "0.0.0.0"  # listen on all interfaces so internet clients can reach it.


@dataclass
class PeerInfo:
    """In-memory state for one participant (a client connection or the host itself)."""
    id: str
    name: str
    text: str = ""
    writer: asyncio.StreamWriter | None = None  # None for the host's own entry.

    @property
    def is_host(self) -> bool:
        return self.id == HOST_ID


class Host(Transport):
    """Run the server and participate in the chat as ``HOST_ID``."""

    def __init__(
        self,
        sink: ChatSink,
        *,
        port: int,
        password: str,
        name: str,
        bind: str = DEFAULT_BIND,
    ) -> None:
        super().__init__(sink)
        self.port = port
        self.password = password
        self.name = name
        self.bind = bind
        self.peers: dict[str, PeerInfo] = {}
        self._ids = itertools.count(1)
        self._server: asyncio.base_events.Server | None = None
        # Seed the host's own participant entry.
        self.peers[HOST_ID] = PeerInfo(HOST_ID, name, "")

    # --- transport API used by the TUI ----------------------------------------

    async def run(self) -> None:
        self._server = await asyncio.start_server(self._handle, host=self.bind, port=self.port)
        addrs = ", ".join(str(s.getsockname()) for s in self._server.sockets)
        self.sink.on_status(f"hosting as {self.name!r} on {addrs}  (password set)")
        # The host is immediately "in" — tell the UI its own box id.
        self.sink.on_welcome(HOST_ID, self.name)
        async with self._server:
            try:
                await self._server.serve_forever()
            except asyncio.CancelledError:
                # App is quitting and cancelled this worker — exit cleanly, don't propagate.
                pass

    def send_state(self, text: str) -> None:
        """The host's own buffer changed: record it and fan out to all clients."""
        self.peers[HOST_ID].text = text
        self._fan_out(p.Peer(HOST_ID, self.name, text), exclude=HOST_ID)

    async def shutdown(self) -> None:
        if self._server is not None:
            self._server.close()
            await self._server.wait_closed()

    # --- connection handling -------------------------------------------------

    def _unique_name(self, wanted: str, cid: str) -> str:
        """Disambiguate a name collision by appending the short client id."""
        wanted = (wanted or f"anon-{cid[-4:]}").strip() or f"anon-{cid[-4:]}"
        names = {info.name for i, info in self.peers.items() if i != cid}
        if wanted in names:
            wanted = f"{wanted} ({cid[-4:]})"
        return wanted

    def _roster_for(self, viewer_id: str) -> list[dict[str, str]]:
        """Snapshot of all participants (including the host) for a Welcome."""
        return p.roster(
            (info.id, info.name, info.text) for info in self.peers.values()
            if info.id != viewer_id
        )

    async def _handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        peer_addr = writer.get_extra_info("peername")
        cid = f"c{next(self._ids)}"

        # 1. Authenticate.
        try:
            hello = await p.read_frame(reader)
        except (asyncio.IncompleteReadError, ConnectionError, ValueError):
            writer.close()
            return
        if not isinstance(hello, p.Hello) or hello.password != self.password:
            log.info("reject %s: bad password", peer_addr)
            try:
                await p.send_frame(writer, p.Bye("wrong password"))
            except (ConnectionError, OSError):
                pass
            writer.close()
            return

        name = self._unique_name(hello.name, cid)
        self.peers[cid] = PeerInfo(cid, name, "", writer)
        log.info("join %s as %r", peer_addr, name)

        # 2. Welcome the newcomer with the current roster, tell everyone else it joined.
        try:
            await p.send_frame(writer, p.Welcome(cid, name, self._roster_for(cid)))
        except (ConnectionError, OSError):
            await self._part(cid)
            return
        for other in self.peers.values():
            if other.writer is not None and other.id != cid:
                await self._safe_send(other.writer, p.Join(cid, name))
        # Tell the host UI a new box appeared.
        self.sink.on_join(cid, name)

        # 3. Relay loop.
        try:
            while True:
                msg = await p.read_frame(reader)
                if msg is None:
                    break
                if isinstance(msg, p.State):
                    self.peers[cid].text = msg.text
                    self.sink.on_peer(cid, name, msg.text)
                    self._fan_out(p.Peer(cid, name, msg.text), exclude=cid)
                # Ignore unexpected types; protocol errors drop the connection below.
        except (asyncio.IncompleteReadError, ConnectionError, ValueError) as exc:
            log.debug("conn %s ended: %r", peer_addr, exc)
        finally:
            await self._part(cid)

    async def _part(self, cid: str) -> None:
        """Remove a participant and announce its departure."""
        info = self.peers.pop(cid, None)
        if info is None:
            return
        if info.writer is not None:
            info.writer.close()
        self.sink.on_leave(cid)
        self._fan_out(p.Leave(cid), exclude=cid)
        log.info("leave %r", info.name)

    # --- helpers --------------------------------------------------------------

    def _fan_out(self, msg, *, exclude: str) -> None:
        """Send ``msg`` to every connected client except ``exclude`` (and the host)."""
        for info in self.peers.values():
            if info.writer is not None and info.id != exclude:
                asyncio.create_task(self._safe_send(info.writer, msg))

    @staticmethod
    async def _safe_send(writer: asyncio.StreamWriter, msg) -> None:
        try:
            await p.send_frame(writer, msg)
        except (ConnectionError, OSError) as exc:
            log.debug("send failed: %r", exc)