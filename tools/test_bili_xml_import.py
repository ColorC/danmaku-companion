"""B 站弹幕 XML 导入器单测（合成样例，不含任何真实弹幕或用户信息）。"""

import json
import sys
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bili_xml_import as bx  # noqa: E402

XML = """<?xml version="1.0" encoding="UTF-8"?>
<i><chatserver>chat.example</chatserver><chatid>1</chatid>
<d p="12.500,1,25,16777215,1700000000,0,user0001,1001,5">第一条</d>
<d p="3.0,5,25,16711680,1700000001,0,user0002,1002">顶部红字</d>
<d p="3.0,5,25,16711680,1700000001,0,user0002,1002">顶部红字</d>
<d p="7.25,1,25,16777215,1700000002,0,user0001,1003,3">同一个人的第二条</d>
<d p="bad,1,25,1,1,0,user0003,1004">坏行</d>
<d p="8,1,25,1,1,0,user0003,1005"></d>
</i>
""".encode("utf-8")


def test_parse_sorts_dedups_and_skips_bad_rows():
    recs = bx.parse_xml(XML, salt=b"fixed")
    assert [r["content"] for r in recs] == ["顶部红字", "同一个人的第二条", "第一条"]
    top = recs[0]
    assert (top["progress_ms"], top["mode"], top["color"], top["id_str"], top["weight"]) == (3000, 5, 16711680, "1002", 1)
    assert recs[2]["progress_ms"] == 12500 and recs[2]["weight"] == 5


def test_user_hash_is_replaced_but_consistent_within_file():
    recs = bx.parse_xml(XML, salt=b"fixed")
    by_text = {r["content"]: r["mid_hash"] for r in recs}
    assert by_text["第一条"] == by_text["同一个人的第二条"]
    assert by_text["第一条"] != by_text["顶部红字"]
    assert all(r["mid_hash"].startswith("u") and "user000" not in r["mid_hash"] for r in recs)
    kept = bx.parse_xml(XML, keep_user_hash=True)
    assert {r["mid_hash"] for r in kept} == {"user0001", "user0002"}


def test_deflate_compressed_xml_is_accepted():
    co = zlib.compressobj(wbits=-zlib.MAX_WBITS)
    raw = co.compress(XML) + co.flush()
    assert len(bx.parse_xml(raw)) == 3


def test_cli_writes_pipeline_layout(tmp_path):
    src = tmp_path / "某视频 [BV1xx411c7mD] p2.danmaku.xml"
    src.write_bytes(XML)
    video = tmp_path / "v.mp4"
    video.write_bytes(b"fake")
    data = tmp_path / "data"
    assert bx.main([str(src), "--data-dir", str(data), "--video", str(video), "--owner", "某 UP"]) == 0
    out = data / "bili" / "BV1xx411c7mD" / "p2.danmaku.jsonl"
    lines = [json.loads(l) for l in out.read_text(encoding="utf-8").splitlines()]
    assert len(lines) == 3 and set(lines[0]) >= {"progress_ms", "mode", "fontsize", "color", "mid_hash", "content", "id_str"}
    assert (data / "bili" / "BV1xx411c7mD" / "p2.video.mp4").read_bytes() == b"fake"
    assert json.loads((data / "bili" / "BV1xx411c7mD" / "info.json").read_text(encoding="utf-8"))["owner"] == "某 UP"
