"""The boundary between the network layer (host/client) and the TUI.

The host and client run a network loop and report events to a :class:`ChatSink`. The TUI
implements :class:`ChatSink` (by posting Textual messages) and drives the network through the
:attr:`ChatSink.send_state` via the transport returned to it.

Keeping this as a tiny Protocol module means ``host.py`` / ``client.py`` never import
Textual and stay unit-testable.
"""

from __future__ import annotations

from typing import Protocol, runtime_checkable


@runtime_checkable
class ChatSink(Protocol):
    """Callbacks the network layer calls; the TUI implements these."""

    def on_welcome(self, your_id: str, name: str = "") -> None:
        """Connected and accepted; ``your_id`` is the id of *this* participant's box,
        and ``name`` is the (possibly de-duplicated) display name the host assigned."""

    def on_join(self, peer_id: str, name: str) -> None:
        """A peer box should appear (other than yourself)."""

    def on_leave(self, peer_id: str) -> None:
        """A peer box should disappear."""

    def on_peer(self, peer_id: str, name: str, text: str) -> None:
        """A peer's live buffer changed; update that box's text."""

    def on_rejected(self, reason: str) -> None:
        """Host refused the connection (e.g. wrong password)."""

    def on_status(self, text: str) -> None:
        """Free-form status line (listening, connecting, disconnected, ...)."""

    def on_disconnect(self) -> None:
        """The connection was lost and is not coming back."""


class Transport:
    """Base for the host-side and client-side network drivers.

    Subclasses implement :meth:`run` (the network loop, run as a Textual worker) and
    :meth:`send_state` (called from the UI thread to push this user's current buffer).
    """

    def __init__(self, sink: ChatSink) -> None:
        self.sink = sink

    async def run(self) -> None:  # pragma: no cover - overridden
        raise NotImplementedError

    def send_state(self, text: str) -> None:  # pragma: no cover - overridden
        raise NotImplementedError

    async def shutdown(self) -> None:  # pragma: no cover - overridden where useful
        """Best-effort cleanup on app exit."""
        return None