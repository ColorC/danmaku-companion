"""给每个公式化模板拼一张「齐刷时刻」接触图，供人/模型看画面上发生了什么。

每行是一个齐刷时刻（不同视频），每行 3 帧：齐刷起点前 4 秒、前 2 秒、前 0.5 秒（弹幕通常比事件晚 1–3 秒）。
用法（在存视频的机器上跑）：
  python burst_sheets.py --select sheet_select.json --bili <data/bili> --ffmpeg <ffmpeg.exe> --out <目录>
"""
import argparse
import json
import subprocess
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw

W, H = 426, 240
OFFS = (-4.0, -2.0, -0.5)


def grab(ffmpeg, video, t, out):
    subprocess.run([ffmpeg, "-loglevel", "error", "-y", "-ss", f"{max(t, 0):.2f}", "-i", str(video), "-frames:v", "1",
                    "-vf", f"scale={W}:{H}", str(out)], check=False, timeout=60)
    return out.exists()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--select", type=Path, required=True)
    ap.add_argument("--bili", type=Path, required=True)
    ap.add_argument("--ffmpeg", required=True)
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    sel = json.loads(a.select.read_text(encoding="utf-8"))
    tmp = Path(tempfile.mkdtemp(prefix="sheets_"))
    for s in sel:
        rows = []
        for m in s["moments"]:
            bv, part = m["video"].split("/")
            vids = sorted((a.bili / bv).glob(f"{part}.video.*.m4s"), key=lambda p: -int(p.name.split(".")[2]))
            if not vids:
                continue
            frames = []
            for k, off in enumerate(OFFS):
                f = tmp / f"{s['i']}_{bv}_{part}_{k}.jpg"
                frames.append(Image.open(f) if grab(a.ffmpeg, vids[0], m["t"] + off, f) else Image.new("RGB", (W, H)))
            rows.append((f"{bv} {part} t={m['t']:.0f}s users={m['users']}", frames))
        if not rows:
            continue
        sheet = Image.new("RGB", (W * 3, (H + 18) * len(rows)), "black")
        d = ImageDraw.Draw(sheet)
        for r, (label, frames) in enumerate(rows):
            y = r * (H + 18)
            d.text((4, y + 2), label + "   frames: -4s / -2s / -0.5s", fill="yellow")
            for c, im in enumerate(frames):
                sheet.paste(im.resize((W, H)), (c * W, y + 18))
        sheet.save(a.out / f"sheet_{s['i']:02d}.jpg", quality=80)
        print("sheet", s["i"], len(rows), flush=True)


if __name__ == "__main__":
    main()
