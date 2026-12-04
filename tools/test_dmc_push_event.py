"""Wire-format tests for tools/dmc_push_event.py against a fake loopback listener."""

import json
import socket
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import dmc_push_event as dpe  # noqa: E402


def _listener():
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.bind(("127.0.0.1", 0))
    srv.listen(4)
    received: list[bytes] = []

    def run():
        while True:
            try:
                conn, _ = srv.accept()
            except OSError:
                return
            with conn:
                while True:
                    chunk = conn.recv(65536)
                    if not chunk:
                        break
                    received.append(chunk)

    t = threading.Thread(target=run, daemon=True)
    t.start()
    return srv, received


def _lines(received, want, timeout=3.0):
    import time
    deadline = time.time() + timeout
    while time.time() < deadline:
        data = b"".join(received)
        lines = [l for l in data.split(b"\n") if l]
        if len(lines) >= want:
            return [json.loads(l.decode("utf-8")) for l in lines]
        time.sleep(0.02)
    raise AssertionError(f"got {b''.join(received)!r}")


def test_client_pushes_one_json_object_per_line():
    srv, received = _listener()
    port = srv.getsockname()[1]
    try:
        with dpe.DmcClient(port=port, game="limbus", source="test") as dmc:
            assert dmc.push("story_line", story_id="S1", line_index=3, speaker="但丁")
            assert dmc.push("limbus.battle.clash", game="other", result="win")
        events = _lines(received, 2)
    finally:
        srv.close()
    assert events[0]["kind"] == "story_line"
    assert events[0]["game"] == "limbus"
    assert events[0]["source"] == "test"
    assert events[0]["fields"]["line_index"] == 3
    assert events[0]["fields"]["speaker"] == "但丁"
    assert isinstance(events[0]["fields"]["capture_unix_ms"], int)
    assert events[1]["game"] == "other"
    assert events[1]["fields"]["result"] == "win"


def test_push_returns_false_when_dmc_is_not_running():
    probe = socket.socket()
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]
    probe.close()  # nothing listens on this port now
    dmc = dpe.DmcClient(port=port, timeout=0.3)
    assert dmc.push("anything") is False


def test_cli_parses_key_value_fields(monkeypatch):
    pushed = {}

    class FakeClient:
        def __init__(self, host, port, game=None, source="script"):
            pushed.update(host=host, port=port, game=game, source=source)

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            pass

        def push(self, kind, **fields):
            pushed.update(kind=kind, fields=fields)
            return True

    monkeypatch.setattr(dpe, "DmcClient", FakeClient)
    rc = dpe.main(["story_line", "story_id=S1", "line_index=3", "replay=true", "text=你好", "--game", "limbus"])
    assert rc == 0
    assert pushed["kind"] == "story_line"
    assert pushed["game"] == "limbus"
    assert pushed["fields"] == {"story_id": "S1", "line_index": 3, "replay": True, "text": "你好"}
