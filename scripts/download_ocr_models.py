#!/usr/bin/env python3
"""Download and SHA-256 verify PP-OCRv5 ONNX models for dmc-ocr."""

import argparse
import hashlib
import json
import sys
import urllib.request
from pathlib import Path


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="Download PP-OCRv5 ONNX models with SHA-256 verification")
    parser.add_argument("--out-dir", type=Path, default=repo_root / "models" / "ppocrv5")
    parser.add_argument(
        "--manifest",
        type=Path,
        default=repo_root / "crates" / "dmc-ocr" / "models" / "manifest.json",
    )
    parser.add_argument("--rec-only", action="store_true", help="Skip det model (rec + dict only)")
    parser.add_argument("--verify-only", action="store_true", help="Only verify existing local files")
    args = parser.parse_args()

    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    args.out_dir.mkdir(parents=True, exist_ok=True)

    for entry in manifest["files"]:
        if args.rec_only and entry["role"] == "det":
            print(f"[skip] {entry['name']} (--rec-only)")
            continue

        dest = args.out_dir / entry["name"]
        expected = entry["sha256"].lower()

        if dest.exists():
            actual = sha256_file(dest)
            if actual == expected:
                print(f"[ok] {entry['name']} (sha256 verified)")
                continue
            if args.verify_only:
                print(f"[err] sha256 mismatch for {dest}: expected={expected} actual={actual}", file=sys.stderr)
                return 1
            print(f"[warn] {entry['name']} sha256 mismatch, re-downloading...")
        elif args.verify_only:
            print(f"[err] missing file: {dest}", file=sys.stderr)
            return 1

        tmp = dest.with_suffix(dest.suffix + ".tmp")
        print(f"[download] {entry['name']} <- {entry['url']}")
        req = urllib.request.Request(entry["url"], headers={"User-Agent": "dmc-ocr-downloader/0.1"})
        with urllib.request.urlopen(req, timeout=120) as resp, tmp.open("wb") as out:
            while True:
                buf = resp.read(256 * 1024)
                if not buf:
                    break
                out.write(buf)

        actual = sha256_file(tmp)
        if actual != expected:
            tmp.unlink(missing_ok=True)
            print(
                f"[err] sha256 mismatch after download for {entry['name']}: expected={expected} actual={actual}",
                file=sys.stderr,
            )
            return 1
        tmp.replace(dest)
        print(f"[ok] {entry['name']} ({dest.stat().st_size} bytes, sha256={actual})")

    print(f"All PP-OCRv5 model files ready in: {args.out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
