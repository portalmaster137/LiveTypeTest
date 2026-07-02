"""CLI entrypoint: ``python -m livechat host|client ...`` (or the ``livechat`` script).

Wires argparse options into a transport factory and hands it to the shared TUI.
"""

from __future__ import annotations

import argparse
import logging

from . import __version__
from .client import Client
from .host import DEFAULT_BIND, Host
from .iface import ChatSink, Transport
from .tui import run


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="livechat",
        description="Live, character-by-character CLI chat. One person hosts, others join.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    hp = sub.add_parser("host", help="run the chat server and join as a participant")
    hp.add_argument("--port", type=int, default=5000, help="port to listen on (default 5000)")
    hp.add_argument("--password", required=True, help="password clients must supply")
    hp.add_argument("--name", required=True, help="your display name")
    hp.add_argument(
        "--bind", default=DEFAULT_BIND,
        help=f"interface to bind (default {DEFAULT_BIND!r} = all interfaces)",
    )

    cp = sub.add_parser("client", help="connect to a host")
    cp.add_argument("--host", required=True, help="host address to connect to")
    cp.add_argument("--port", type=int, default=5000, help="port to connect to (default 5000)")
    cp.add_argument("--password", required=True, help="password the host set")
    cp.add_argument("--name", required=True, help="your display name")

    return parser


def main() -> None:
    args = _build_parser().parse_args()
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(name)s: %(message)s",
        datefmt="%H:%M:%S",
    )

    if args.command == "host":
        def factory(sink: ChatSink) -> Transport:
            return Host(
                sink, port=args.port, password=args.password, name=args.name, bind=args.bind,
            )
    else:  # client
        def factory(sink: ChatSink) -> Transport:
            return Client(
                sink, host=args.host, port=args.port, name=args.name, password=args.password,
            )

    run(factory)


if __name__ == "__main__":
    main()