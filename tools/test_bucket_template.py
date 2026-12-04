"""内容源模板自检：索引里每个文件的大小和 SHA-256 与 data/ 下的实际文件一致，且与示例包原件相同。"""

import hashlib
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = ROOT / "examples" / "bucket-template"
DEMO = ROOT / "examples" / "demo-original-story"


def test_bucket_lists_existing_indexes():
    bucket = json.loads((TEMPLATE / "bucket.json").read_text(encoding="utf-8"))
    assert bucket["packs"], "bucket.json 至少列一个包"
    for rel in bucket["packs"]:
        assert (TEMPLATE / rel).is_file(), rel


def test_index_hashes_match_files():
    for idx_path in (TEMPLATE / "packs").rglob("*.json"):
        idx = json.loads(idx_path.read_text(encoding="utf-8"))
        for f in idx["files"]:
            if f["tier"] != "git":
                continue
            data = (TEMPLATE / f["git_path"]).read_bytes()
            assert len(data) == f["size"], f["git_path"]
            assert hashlib.sha256(data).hexdigest() == f["sha256"], f["git_path"]


def test_template_copy_matches_demo_pack():
    copy = TEMPLATE / "data" / "demo-original-story"
    for p in DEMO.iterdir():
        assert (copy / p.name).read_bytes() == p.read_bytes(), f"模板里的 {p.name} 与示例包不一致，重新跑 dmc pack publish"
