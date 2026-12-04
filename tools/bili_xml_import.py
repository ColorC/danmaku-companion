#!/usr/bin/env python3
"""把 B 站弹幕 XML 文件转成离线流水线用的弹幕 JSONL。

任何下载工具导出的 B 站弹幕 XML 都能用（yt-dlp、BBDown、浏览器插件等）：
根元素 <i>，每条弹幕是 <d p="出现秒数,模式,字号,颜色,发送时间,弹幕池,用户哈希,弹幕id[,权重]">文本</d>。
也接受 raw deflate 压缩的 XML（直接从接口存下来的 .xml 常是这种）。

用法：
    # 写到流水线约定的位置 data/bili/<BV号>/p<分P>.danmaku.jsonl
    python tools/bili_xml_import.py 视频.danmaku.xml --bvid BV1xx411c7XX -p 1 --data-dir data
    # 文件名里带 BV 号时可省略 --bvid（如 yt-dlp 默认的「标题 [BV1xx411c7XX].danmaku.xml」）
    python tools/bili_xml_import.py "某视频 [BV1xx411c7XX].danmaku.xml" --data-dir data
    # 或直接指定输出文件
    python tools/bili_xml_import.py a.xml -o out/a.danmaku.jsonl

隐私：XML 里的「用户哈希」是发送者 uid 的 CRC32，可以反查出账号。默认把它换成
本次导入专用的随机加盐哈希（同一个文件里同一个人仍然是同一个值，对齐时的同人去重照常工作，
但无法反查，也不能跨文件关联）。确实需要原值时加 --keep-user-hash。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import secrets
import shutil
import sys
import xml.etree.ElementTree as ET
import zlib
from pathlib import Path

BVID_RE = re.compile(r"BV[0-9A-Za-z]{10}")
PAGE_RE = re.compile(r"(?:^|[^0-9A-Za-z])p(\d{1,3})(?:[^0-9A-Za-z]|$)", re.IGNORECASE)


def _maybe_decompress(data: bytes) -> bytes:
    stripped = data.lstrip()
    if stripped.startswith(b"<") or stripped.startswith(b"\xef\xbb\xbf"):
        return data
    for wbits in (-zlib.MAX_WBITS, zlib.MAX_WBITS, zlib.MAX_WBITS | 16):
        try:
            return zlib.decompress(data, wbits)
        except zlib.error:
            continue
    return data


def parse_xml(data: bytes, keep_user_hash: bool = False, salt: bytes | None = None) -> list[dict]:
    """解析弹幕 XML，返回按出现时间排序、按弹幕 id 去重的记录列表（字段与 dmc-align 的弹幕输入一致）。"""
    root = ET.fromstring(_maybe_decompress(data))
    salt = salt if salt is not None else secrets.token_bytes(16)
    out: list[dict] = []
    seen: set[str] = set()
    for idx, d in enumerate(root.iter("d")):
        text = (d.text or "").strip()
        parts = (d.attrib.get("p") or "").split(",")
        if not text or len(parts) < 8:
            continue
        try:
            progress_ms = int(round(float(parts[0]) * 1000.0))
            mode, fontsize, color = int(parts[1]), int(parts[2]), int(parts[3])
            ctime, pool = int(parts[4]), int(parts[5])
        except ValueError:
            continue
        user, dm_id = parts[6], parts[7]
        weight = int(parts[8]) if len(parts) > 8 and parts[8].isdigit() else 1
        key = dm_id or f"xml_{idx}"
        if key in seen:
            continue
        seen.add(key)
        if not keep_user_hash and user:
            user = hashlib.sha256(salt + user.encode("utf-8")).hexdigest()[:8]
            user = "u" + user  # 加前缀，和原始 8 位十六进制格式区分开
        out.append({
            "id": int(dm_id) if dm_id.isdigit() else idx,
            "id_str": dm_id or f"xml_{idx}",
            "progress_ms": max(0, progress_ms),
            "mode": mode,
            "fontsize": fontsize,
            "color": color,
            "ctime": ctime,
            "pool": pool,
            "mid_hash": user,
            "weight": weight,
            "content": text,
        })
    out.sort(key=lambda e: (e["progress_ms"], e["id_str"]))
    return out


def guess_bvid_page(path: Path) -> tuple[str | None, int | None]:
    name = path.name
    m = BVID_RE.search(name)
    pm = PAGE_RE.search(name.replace(m.group(0), " ") if m else name)
    return (m.group(0) if m else None), (int(pm.group(1)) if pm else None)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="B 站弹幕 XML → 离线流水线弹幕 JSONL")
    ap.add_argument("xml", type=Path, help="弹幕 XML 文件")
    ap.add_argument("--bvid", help="BV 号（不写就从文件名里找）")
    ap.add_argument("-p", "--page", type=int, help="分 P 序号（不写就从文件名里找，找不到为 1）")
    ap.add_argument("--data-dir", type=Path, help="写到 <data-dir>/bili/<BV号>/p<分P>.danmaku.jsonl")
    ap.add_argument("-o", "--output", type=Path, help="直接指定输出文件（优先于 --data-dir）")
    ap.add_argument("--video", type=Path, help="可选：把对应的视频文件复制到 <data-dir>/bili/<BV号>/p<分P>.video.<扩展名>")
    ap.add_argument("--owner", help="可选：UP 主名，写进 <data-dir>/bili/<BV号>/info.json（web-sync 用来显示来源名）")
    ap.add_argument("--keep-user-hash", action="store_true", help="保留 XML 里的原始用户哈希（默认替换成不可反查的值）")
    args = ap.parse_args(argv)
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8", errors="replace")

    records = parse_xml(args.xml.read_bytes(), keep_user_hash=args.keep_user_hash)
    bvid, page = guess_bvid_page(args.xml)
    bvid = args.bvid or bvid
    page = args.page or page or 1

    if args.output:
        out = args.output
        bili_dir = out.parent
    elif args.data_dir:
        if not bvid:
            ap.error("文件名里没有 BV 号，请用 --bvid 指定，或改用 -o 指定输出文件")
        bili_dir = args.data_dir / "bili" / bvid
        out = bili_dir / f"p{page}.danmaku.jsonl"
    else:
        ap.error("需要 --data-dir 或 -o")

    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w", encoding="utf-8", newline="\n") as f:
        for r in records:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    print(f"{args.xml.name}: {len(records)} 条弹幕 -> {out}")

    if args.video:
        dst = bili_dir / f"p{page}.video{args.video.suffix.lower()}"
        shutil.copy2(args.video, dst)
        print(f"视频 -> {dst}")
    if args.owner:
        info = bili_dir / "info.json"
        info.write_text(json.dumps({"bvid": bvid, "owner": args.owner}, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"来源名 -> {info}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
