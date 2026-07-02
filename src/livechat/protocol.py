"""Wire protocol for livechat.

Frames are length-prefixed JSON: a 4-byte big-endian unsigned length header followed
by that many bytes of UTF-8 JSON. Every message is a JSON object with a ``type`` field.

This module is pure (no I/O) so it can be unit-tested in isolation. The host and client
modules use :func:`read_frame` / :func:`send_frame` for the actual socket I/O.
"""

from __future__ import annotations

import asyncio
import json
from dataclasses import asdict, dataclass, field
from typing import Any, Iterable

HEADER_LEN = 4
MAX_FRAME_LEN = 1 << 20  # 1 MiB cap; buffers are short-lived text, this is plenty.


# --- Message dataclasses -----------------------------------------------------

@dataclass
class Hello:
    """client -> host: introduce yourself and authenticate."""
    name: str
    password: str
    type: str = field(default="hello", repr=False)


@dataclass
class Welcome:
    """host -> client: you're in; here is your id, assigned name, and current roster."""
    your_id: str
    name: str
    peers: list[dict[str, str]]  # [{id, name, text}, ...] — everyone except you
    type: str = field(default="welcome", repr=False)


@dataclass
class Join:
    """host -> everyone else: a new peer appeared."""
    id: str
    name: str
    type: str = field(default="join", repr=False)


@dataclass
class Leave:
    """host -> everyone else: a peer disconnected."""
    id: str
    type: str = field(default="leave", repr=False)


@dataclass
class State:
    """client -> host: "my buffer is now this text" (full state, every change)."""
    text: str
    type: str = field(default="state", repr=False)


@dataclass
class Peer:
    """host -> everyone: "peer X's buffer is now this text" (relayed State)."""
    id: str
    name: str
    text: str
    type: str = field(default="peer", repr=False)


@dataclass
class Bye:
    """host -> client: rejected / kicked, with a reason. Connection then closes."""
    reason: str
    type: str = field(default="bye", repr=False)


_TYPES: dict[str, type] = {
    "hello": Hello,
    "welcome": Welcome,
    "join": Join,
    "leave": Leave,
    "state": State,
    "peer": Peer,
    "bye": Bye,
}


def to_dict(msg: Any) -> dict[str, Any]:
    """Serialize a message dataclass (or dict) to a plain dict ready for JSON."""
    if isinstance(msg, dict):
        return dict(msg)
    return asdict(msg)


def from_dict(d: dict[str, Any]) -> Any:
    """Deserialize a plain dict into the matching message dataclass."""
    t = d.get("type")
    cls = _TYPES.get(t)  # type: ignore[arg-type]
    if cls is None:
        raise ValueError(f"unknown message type: {t!r}")
    payload = {k: v for k, v in d.items() if k != "type"}
    return cls(**payload)


# --- Frame I/O ----------------------------------------------------------------

def encode(msg: Any) -> bytes:
    """Encode a message to a full frame (header + JSON body)."""
    body = json.dumps(to_dict(msg), ensure_ascii=False).encode("utf-8")
    if len(body) > MAX_FRAME_LEN:
        raise ValueError(f"frame too large: {len(body)} > {MAX_FRAME_LEN}")
    return len(body).to_bytes(HEADER_LEN, "big") + body


async def send_frame(writer: asyncio.StreamWriter, msg: Any) -> None:
    """Write one frame to ``writer`` and flush."""
    writer.write(encode(msg))
    await writer.drain()


async def read_frame(reader: asyncio.StreamReader) -> Any | None:
    """Read one frame from ``reader`` and deserialize it.

    Returns ``None`` at clean EOF (peer closed the connection). Raises
    :class:`ConnectionError` on a truncated/oversized frame so the caller can drop
    the connection.
    """
    header = await reader.readexactly(HEADER_LEN)
    (length,) = int.from_bytes(header, "big"),
    if length == 0:
        return from_dict({})
    if length > MAX_FRAME_LEN:
        raise ConnectionError(f"frame length {length} exceeds cap {MAX_FRAME_LEN}")
    body = await reader.readexactly(length)
    return from_dict(json.loads(body.decode("utf-8")))


def peer_snapshot(id: str, name: str, text: str) -> dict[str, str]:
    """Helper for building roster entries in :class:`Welcome`."""
    return {"id": id, "name": name, "text": text}


def roster(pairs: Iterable[tuple[str, str, str]]) -> list[dict[str, str]]:
    return [peer_snapshot(i, n, t) for i, n, t in pairs]