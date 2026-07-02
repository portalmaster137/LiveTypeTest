"""The Textual TUI, shared by host and client.

Layout: a status header, a scrollable column of read-only peer boxes (one per other
participant, multi-line wrapping), and an editable ``TextArea`` for yourself at the bottom.

The network layer runs as a Textual worker and talks to the app purely through
:class:`ChatSink` callbacks, which the app converts into Textual messages. UI mutations only
ever happen in those message handlers, so they run on the UI loop and stay safe.
"""

from __future__ import annotations

from typing import Callable

from textual import on
from textual.app import App, ComposeResult
from textual.containers import VerticalScroll
from textual.message import Message
from textual.widgets import Header, Label, Static, TextArea
from rich.text import Text

from .iface import ChatSink, Transport


# --- Messages posted from the network worker -> handled on the UI loop -------

class WelcomeMsg(Message):
    def __init__(self, your_id: str, name: str) -> None:
        super().__init__()
        self.your_id = your_id
        self.name = name


class JoinMsg(Message):
    def __init__(self, peer_id: str, name: str) -> None:
        super().__init__()
        self.peer_id = peer_id
        self.name = name


class LeaveMsg(Message):
    def __init__(self, peer_id: str) -> None:
        super().__init__()
        self.peer_id = peer_id


class PeerMsg(Message):
    def __init__(self, peer_id: str, name: str, text: str) -> None:
        super().__init__()
        self.peer_id = peer_id
        self.name = name
        self.text = text


class RejectedMsg(Message):
    def __init__(self, reason: str) -> None:
        super().__init__()
        self.reason = reason


class StatusMsg(Message):
    def __init__(self, text: str) -> None:
        super().__init__()
        self.text = text


class DisconnectedMsg(Message):
    pass


class AppSink(ChatSink):
    """Bridges network callbacks into Textual messages posted to the app."""

    def __init__(self, app: "ChatApp") -> None:
        self._app = app

    def on_welcome(self, your_id: str, name: str = "") -> None:
        self._app.post_message(WelcomeMsg(your_id, name))

    def on_join(self, peer_id: str, name: str) -> None:
        self._app.post_message(JoinMsg(peer_id, name))

    def on_leave(self, peer_id: str) -> None:
        self._app.post_message(LeaveMsg(peer_id))

    def on_peer(self, peer_id: str, name: str, text: str) -> None:
        self._app.post_message(PeerMsg(peer_id, name, text))

    def on_rejected(self, reason: str) -> None:
        self._app.post_message(RejectedMsg(reason))

    def on_status(self, text: str) -> None:
        self._app.post_message(StatusMsg(text))

    def on_disconnect(self) -> None:
        self._app.post_message(DisconnectedMsg())


# --- Widgets ------------------------------------------------------------------

class PeerBox(Static):
    """One read-only, wrapping box showing another participant's live buffer.

    We render a header line (the peer's name, bold) followed by their current text. Using a
    Rich :class:`Text` renderable means user text is shown verbatim — no accidental markup
    parsing of ``[`` characters someone happens to type.
    """

    PLACEHOLDER = "…"  # shown until the peer has typed anything

    def __init__(self, peer_id: str, name: str) -> None:
        super().__init__(self._make_render(name, ""), id=self._dom_id(peer_id),
                         expand=True, shrink=False)
        self.peer_id = peer_id
        self.peer_name = name
        self.peer_text = ""

    @staticmethod
    def _dom_id(peer_id: str) -> str:
        # DOM ids must be CSS-safe; prefix to avoid collisions with reserved names.
        return f"peer-{peer_id}"

    @staticmethod
    def _make_render(name: str, text: str) -> Text:
        shown = text if text else PeerBox.PLACEHOLDER
        return Text.assemble((name + "\n", "bold"), shown)

    def set_text(self, text: str) -> None:
        self.peer_text = text
        self.update(self._make_render(self.peer_name, text))

    def rename(self, name: str) -> None:
        self.peer_name = name
        self.update(self._make_render(name, self.peer_text))


# --- App ----------------------------------------------------------------------

class ChatApp(App):
    CSS = """
    Screen {
        layout: vertical;
    }
    #status {
        height: 1;
        color: $text-muted;
        background: $panel;
        padding: 0 1;
    }
    #peers {
        height: 1fr;
        padding: 0 1;
        border: round $primary;
    }
    #self-label {
        height: 1;
        color: $accent;
        padding: 0 1;
    }
    #self-box {
        height: 6;
        border: round $accent;
        padding: 0 1;
    }
    PeerBox {
        height: auto;
        min-height: 2;
        margin: 0 0 1 0;
        padding: 0 1;
        border: round $panel;
    }
    """

    # Ctrl+Q quits. We can't use a bare letter (like "q") because the self-box TextArea is
    # focused and would type the letter instead of triggering the binding.
    BINDINGS = [("ctrl+q", "quit", "Quit")]

    def __init__(self, transport_factory: Callable[[ChatSink], Transport]) -> None:
        super().__init__()
        self._transport_factory = transport_factory
        self.transport: Transport | None = None
        self.your_id: str | None = None

    def compose(self) -> ComposeResult:
        yield Header()
        yield Static("starting…", id="status")
        yield VerticalScroll(id="peers")
        yield Label("you", id="self-label")
        yield TextArea("", id="self-box", soft_wrap=True)

    def on_mount(self) -> None:
        self.transport = self._transport_factory(AppSink(self))
        # Run the network loop as a worker; keep the app alive even if it errors.
        self.run_worker(self.transport.run(), exit_on_error=False, name="network")

    def on_unmount(self) -> None:
        if self.transport is not None:
            self.run_worker(self.transport.shutdown(), exit_on_error=False, name="shutdown")

    # --- message handlers (UI loop) ------------------------------------------

    @on(WelcomeMsg)
    def _on_welcome(self, msg: WelcomeMsg) -> None:
        self.your_id = msg.your_id
        self.query_one("#self-label", Label).update(f"you — {msg.name or 'you'}")
        self.query_one("#self-box", TextArea).focus()

    @on(StatusMsg)
    def _on_status(self, msg: StatusMsg) -> None:
        self.query_one("#status", Static).update(msg.text)

    @on(JoinMsg)
    def _on_join(self, msg: JoinMsg) -> None:
        container = self.query_one("#peers", VerticalScroll)
        if self._has_peer(msg.peer_id):
            return  # already present (roster + join both fired) — de-dupe
        box = PeerBox(msg.peer_id, msg.name)
        container.mount(box)
        container.scroll_to_widget(box, animate=False)

    def _has_peer(self, peer_id: str) -> bool:
        try:
            self.query_one(f"#{PeerBox._dom_id(peer_id)}", PeerBox)
            return True
        except Exception:
            return False

    @on(PeerMsg)
    def _on_peer(self, msg: PeerMsg) -> None:
        if self._has_peer(msg.peer_id):
            box = self.query_one(f"#{PeerBox._dom_id(msg.peer_id)}", PeerBox)
            box.set_text(msg.text)
            if msg.name and msg.name != box.peer_name:
                box.rename(msg.name)
        else:
            # First we hear of a peer is its state; create the box on the fly.
            container = self.query_one("#peers", VerticalScroll)
            box = PeerBox(msg.peer_id, msg.name)
            container.mount(box)
            box.set_text(msg.text)

    @on(LeaveMsg)
    def _on_leave(self, msg: LeaveMsg) -> None:
        try:
            box = self.query_one(f"#{PeerBox._dom_id(msg.peer_id)}", PeerBox)
        except Exception:
            return
        box.remove()

    @on(RejectedMsg)
    def _on_rejected(self, msg: RejectedMsg) -> None:
        self.query_one("#status", Static).update(f"rejected: {msg.reason}")
        self.query_one("#self-box", TextArea).disabled = True

    @on(DisconnectedMsg)
    def _on_disconnected(self) -> None:
        self.query_one("#status", Static).update("disconnected — press Ctrl+Q to quit")
        self.query_one("#self-box", TextArea).disabled = True

    # --- self-box editing -> push to transport --------------------------------

    @on(TextArea.Changed)
    def _on_self_changed(self, event: TextArea.Changed) -> None:
        # Only react to *our* TextArea, not any other widget that might emit Changed.
        if event.text_area.id != "self-box" or self.transport is None:
            return
        if self.your_id is None:
            return  # not welcomed yet; nothing to send
        self.transport.send_state(event.text_area.text)


def run(transport_factory: Callable[[ChatSink], Transport]) -> None:
    """Entrypoint helper: build the app with the given transport and run it."""
    ChatApp(transport_factory).run()