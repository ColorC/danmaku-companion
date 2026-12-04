"""Push events into a running `dmc live --ingress` (one JSON object per line over loopback TCP).

As a library:
    from dmc_push_event import DmcClient
    dmc = DmcClient(game="limbus")
    dmc.push("limbus.battle.clash", result="win")
    dmc.push("story_line", story_id="S101", line_index=3)

From the command line (values are parsed as JSON when possible, otherwise kept as text):
    python tools/dmc_push_event.py limbus.battle.clash result=win speaker=以实玛利
    python tools/dmc_push_event.py story_line story_id=S101 line_index=3 --game limbus
"""

from __future__ import annotations

import argparse
import json
import socket
import sys
import time

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 47811


class DmcClient:
    """Fire-and-forget client: `push` returns False (never raises) while dmc is not running."""

    def __init__(self, host: str = DEFAULT_HOST, port: int = DEFAULT_PORT,
                 game: str | None = None, source: str = "script", timeout: float = 1.0):
        self.addr = (host, port)
        self.game = game
        self.source = source
        self.timeout = timeout
        self._sock: socket.socket | None = None

    def push(self, kind: str, game: str | None = None, **fields) -> bool:
        event = {"source": self.source, "kind": kind,
                 "fields": {"capture_unix_ms": int(time.time() * 1000), **fields}}
        if game or self.game:
            event["game"] = game or self.game
        line = (json.dumps(event, ensure_ascii=False) + "\n").encode("utf-8")
        for _ in range(2):  # one reconnect attempt if the old connection died
            try:
                if self._sock is None:
                    self._sock = socket.create_connection(self.addr, timeout=self.timeout)
                self._sock.sendall(line)
                return True
            except OSError:
                self.close()
        return False

    def close(self) -> None:
        if self._sock is not None:
            try:
                self._sock.close()
            finally:
                self._sock = None

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()


def parse_value(text: str):
    try:
        return json.loads(text)
    except ValueError:
        return text


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Push one event into dmc live --ingress")
    ap.add_argument("kind")
    ap.add_argument("fields", nargs="*", help="key=value (value parsed as JSON when possible)")
    ap.add_argument("--game")
    ap.add_argument("--source", default="script")
    ap.add_argument("--host", default=DEFAULT_HOST)
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    args = ap.parse_args(argv)
    fields = {}
    for item in args.fields:
        key, sep, value = item.partition("=")
        if not sep or not key:
            ap.error(f"field must be key=value: {item!r}")
        fields[key] = parse_value(value)
    with DmcClient(args.host, args.port, game=args.game, source=args.source) as dmc:
        ok = dmc.push(args.kind, **fields)
    if not ok:
        print(f"dmc not reachable at {args.host}:{args.port} (is `dmc live --ingress` running?)",
              file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
