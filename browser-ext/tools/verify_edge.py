"""用本机系统 Edge + 全新临时用户目录加载扩展，打开 B 站视频页验证叠加弹幕。

只开一次视频页：播放 → 截图两张（看是否滚动）→ 暂停前后各一张（看是否静止）→ 拖动进度 → 网页全屏 → 全屏
→ 播放器内切到下一个分 P（应显示「未对齐」并清空画布）。不碰本机其他浏览器与调试端口。

用法：
  python browser-ext/tools/verify_edge.py --bvid BV1Km421H7J3 --start 1338 --seek 1062 --out out/verify-edge
前提：dmc-console web-sync 已在 127.0.0.1:19350 运行。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

from playwright.sync_api import sync_playwright

EDGE = Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")) / "Microsoft/Edge/Application/msedge.exe"
EXT = Path(__file__).resolve().parents[1]

# --mock：不访问 B 站，用本地仿 B 站播放器结构的页面 + 本地测试视频跑同一套流程（调试用）。
MOCK_HTML = """<!doctype html><html><head><meta charset="utf-8"><style>
body{margin:0;background:#f1f2f3;font-family:sans-serif}
#bilibili-player{width:1280px;margin:20px}
.bpx-player-container{position:relative;background:#000}
.bpx-player-video-area{position:relative;width:1280px;height:720px;overflow:hidden}
body.webscreen .bpx-player-video-area{position:fixed;inset:0;width:100vw;height:100vh;z-index:10}
:fullscreen .bpx-player-video-area{width:100vw;height:100vh}
.bpx-player-video-wrap{position:absolute;inset:0}
.bpx-player-video-wrap video{width:100%;height:100%}
.bpx-player-row-dm-wrap{position:absolute;inset:0;pointer-events:none}
.bpx-player-control-wrap{position:absolute;left:0;right:0;bottom:0;height:40px;background:rgba(0,0,0,.4)}
.video-pod__item{padding:6px;cursor:pointer}
</style></head><body>
<div id="bilibili-player"><div class="bpx-player-container"><div class="bpx-player-video-area">
<div class="bpx-player-video-wrap"><video src="/mock.mp4" muted playsinline></video></div>
<div class="bpx-player-row-dm-wrap"></div>
<div class="bpx-player-control-wrap"><button class="bpx-player-ctrl-web">网页全屏</button><button class="bpx-player-ctrl-full">全屏</button></div>
</div></div></div>
<div class="video-pod"><div class="video-pod__item">P1</div><div class="video-pod__item">P2</div></div>
<script>
const t = +(new URLSearchParams(location.search).get('t') || 0);
const v = document.querySelector('video');
v.addEventListener('loadedmetadata', () => { v.currentTime = t; });
document.querySelector('.bpx-player-ctrl-web').onclick = () => document.body.classList.toggle('webscreen');
document.querySelector('.bpx-player-ctrl-full').onclick = () => document.querySelector('.bpx-player-container').requestFullscreen();
document.querySelectorAll('.video-pod__item')[1].onclick = () => { history.pushState(null, '', location.pathname + '?p=2'); v.currentTime = 0; };
</script></body></html>"""


def install_mock(page, video: Path):
    data = video.read_bytes()

    def handler(route):
        req = route.request
        if req.url.split("?")[0].endswith("/mock.mp4"):
            rng = req.headers.get("range")
            if rng and rng.startswith("bytes="):
                a, _, b = rng[6:].partition("-")
                start = int(a or 0)
                end = min(int(b) if b else start + 4 * 1024 * 1024 - 1, len(data) - 1)
                route.fulfill(
                    status=206,
                    headers={"Content-Type": "video/mp4", "Accept-Ranges": "bytes",
                             "Content-Range": f"bytes {start}-{end}/{len(data)}"},
                    body=data[start : end + 1],
                )
            else:
                route.fulfill(status=200, headers={"Content-Type": "video/mp4", "Accept-Ranges": "bytes"}, body=data)
        elif "/video/" in req.url:
            route.fulfill(status=200, headers={"Content-Type": "text/html; charset=utf-8"}, body=MOCK_HTML)
        else:
            route.fulfill(status=404, body="")

    page.route("https://www.bilibili.com/**", handler)


def canvas_info(page):
    return page.evaluate(
        """() => {
        const c = document.querySelector('canvas.dmc-canvas');
        const v = document.querySelector('.bpx-player-video-wrap video, .bpx-player-video-wrap bwp-video');
        if (!c) return {mounted: false};
        const area = c.parentElement;
        let ink = 0, hash = 0;
        try {
          const ctx2 = document.createElement('canvas').getContext('2d');
          ctx2.canvas.width = c.width; ctx2.canvas.height = c.height;
          ctx2.drawImage(c, 0, 0);
          const px = ctx2.getImageData(0, 0, c.width, c.height).data;
          for (let i = 3; i < px.length; i += 4) { if (px[i] > 0) { ink++; hash = (hash * 31 + i) | 0; } }
        } catch (e) { hash = String(e); }
        return {
          mounted: true, connected: c.isConnected,
          parent: area && area.className,
          css: [c.clientWidth, c.clientHeight], area: [area.clientWidth, area.clientHeight],
          status: c.dataset.dmcStatus, count: c.dataset.dmcCount, visible: c.dataset.dmcVisible,
          t: c.dataset.dmcT, overlaps: c.dataset.dmcOverlaps, rows: c.dataset.dmcRows, sample: c.dataset.dmcSample,
          ink, hash,
          video: v ? {t: v.currentTime, paused: v.paused, rate: v.playbackRate, w: v.videoWidth, h: v.videoHeight, ready: v.readyState} : null,
          fullscreen: !!document.fullscreenElement && document.fullscreenElement.className,
          webfull: document.body.className.includes('webscreen') || !!document.querySelector('.bpx-state-entered-web-fullscreen, .mode-webscreen'),
          ui: !!document.querySelector('.dmc-ui'), statusText: (document.querySelector('.dmc-status') || {}).textContent,
          url: location.href,
        };
    }"""
    )


def bili_dm_style(page):
    """读 B 站自己弹幕的样式（对照字体/描边/字号）。"""
    return page.evaluate(
        """() => {
        const out = {rules: []};
        for (const sheet of Array.from(document.styleSheets)) {
          let rules; try { rules = sheet.cssRules; } catch (_) { continue; }
          for (const r of Array.from(rules || [])) {
            const t = r.cssText || '';
            if (/bili-danmaku-x-dm|bili-dm\\b|b-danmaku/.test(t) && /font|shadow|stroke/.test(t)) out.rules.push(t.slice(0, 400));
          }
        }
        const el = document.querySelector('.bili-danmaku-x-dm, .bili-dm, .b-danmaku');
        if (el) {
          const cs = getComputedStyle(el);
          out.live = {font: cs.font, family: cs.fontFamily, size: cs.fontSize, weight: cs.fontWeight, shadow: cs.textShadow,
                      stroke: cs.webkitTextStroke, opacity: cs.opacity, color: cs.color, anim: cs.animationDuration || cs.transitionDuration, text: el.textContent};
        }
        out.rules = out.rules.slice(0, 12);
        return out;
    }"""
    )


def install_userscript(ctx):
    """油猴脚本等价验证：GM_xmlhttpRequest 由测试进程代取本机服务，GM_get/setValue 用 localStorage。"""
    code = (EXT / "dist" / "danmaku-companion.user.js").read_text(encoding="utf-8")

    def gm_fetch(_source, url):
        if not re.match(r"^http://(127\.0\.0\.1|localhost)(:\d+)?/v1/", url):
            return {"error": "blocked"}
        try:
            with urllib.request.urlopen(url, timeout=10) as r:
                return {"status": r.status, "text": r.read().decode("utf-8")}
        except urllib.error.HTTPError as e:
            return {"status": e.code, "text": e.read().decode("utf-8")}
        except Exception as e:  # noqa: BLE001
            return {"error": str(e)}

    ctx.expose_binding("__dmcGmFetch", gm_fetch)
    shim = """
    window.GM_xmlhttpRequest = (o) => { window.__dmcGmFetch(o.url).then((r) => r.error ? o.onerror && o.onerror(r) : o.onload({ status: r.status, responseText: r.text })); };
    window.GM_getValue = (k, d) => { const v = localStorage.getItem('gm_' + k); return v === null ? d : v; };
    window.GM_setValue = (k, v) => localStorage.setItem('gm_' + k, v);
    """
    ctx.add_init_script(
        "if (location.hostname === 'www.bilibili.com' && location.pathname.startsWith('/video/')) {"
        + shim
        + "window.addEventListener('DOMContentLoaded', () => {"
        + "\n"
        + code
        + "\n"
        + "}); }"
    )


def trusted_click(page, selector):
    """真实鼠标点击（全屏需要用户手势）：先把鼠标移到播放器上让控制栏出现。"""
    area = page.query_selector(".bpx-player-video-area")
    if area:
        box = area.bounding_box()
        page.mouse.move(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
        page.mouse.move(box["x"] + box["width"] / 2 + 5, box["y"] + box["height"] - 20)
        time.sleep(0.4)
    try:
        page.click(selector, timeout=3000, force=True)
    except Exception:  # noqa: BLE001
        page.evaluate(f"() => document.querySelector('{selector}')?.click()")


def shot(page, out: Path, name: str, full=False):
    path = out / f"{name}.png"
    if full:
        page.screenshot(path=str(path))
    else:
        el = page.query_selector(".bpx-player-video-area") or page.query_selector("#bilibili-player")
        el.screenshot(path=str(path))
    return str(path)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bvid", default="BV1Km421H7J3")
    ap.add_argument("--start", type=float, default=1338.0)
    ap.add_argument("--seek", type=float, default=1062.0)
    ap.add_argument("--out", default="out/verify-edge")
    ap.add_argument("--headed", action="store_true")
    ap.add_argument("--no-switch-p", action="store_true")
    ap.add_argument("--mock", metavar="MP4", help="不访问 B 站：用本地仿播放器页面和这个测试视频")
    ap.add_argument("--userscript", action="store_true", help="不装扩展，改为注入 dist/danmaku-companion.user.js（GM_* 用测试桩）")
    args = ap.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    profile = Path(tempfile.mkdtemp(prefix="dmc-edge-"))
    log: dict = {"steps": [], "console": []}

    def step(name, page, **extra):
        info = canvas_info(page)
        info.update(extra)
        info["step"] = name
        log["steps"].append(info)
        print(name, json.dumps({k: info.get(k) for k in ("status", "visible", "t", "overlaps", "ink", "css", "fullscreen", "webfull", "sample")}, ensure_ascii=False))
        return info

    try:
        with sync_playwright() as p:
            ext_args = [] if args.userscript else [
                f"--disable-extensions-except={EXT}",
                f"--load-extension={EXT}",
                "--disable-features=DisableLoadExtensionCommandLineSwitch",
            ]
            ctx = p.chromium.launch_persistent_context(
                str(profile),
                executable_path=str(EDGE),
                headless=not args.headed,
                ignore_default_args=["--disable-extensions", "--enable-automation"],
                args=ext_args + [
                    "--autoplay-policy=no-user-gesture-required",
                    "--mute-audio",
                    "--no-first-run",
                    "--no-default-browser-check",
                ],
                viewport={"width": 1600, "height": 900},
                locale="zh-CN",
            )
            page = ctx.pages[0] if ctx.pages else ctx.new_page()
            page.on("console", lambda m: log["console"].append(f"{m.type}: {m.text}"[:300]))
            # 去掉 UA 里的 Headless 字样
            ua = page.evaluate("navigator.userAgent").replace("HeadlessEdg", "Edg").replace("HeadlessChrome", "Chrome")
            cdp = ctx.new_cdp_session(page)
            cdp.send("Network.setUserAgentOverride", {"userAgent": ua})
            # 无头 Edge 默认拒绝 Fullscreen API（"not granted"），给 B 站来源授权全屏。
            cdp.send(
                "Browser.setPermission",
                {"permission": {"name": "fullscreen", "allowWithoutGesture": True}, "setting": "granted", "origin": "https://www.bilibili.com"},
            )
            if args.userscript:
                install_userscript(ctx)
            sw = [w.url for w in ctx.service_workers]
            if not sw and not args.userscript:
                try:
                    sw = [ctx.wait_for_event("serviceworker", timeout=5000).url]
                except Exception:
                    sw = []
            log["extension_service_workers"] = sw
            print("extension service workers:", sw)

            if args.mock:
                install_mock(page, Path(args.mock))
            url = f"https://www.bilibili.com/video/{args.bvid}/?t={int(args.start)}"
            page.goto(url, wait_until="domcontentloaded", timeout=60000)
            page.wait_for_selector(".bpx-player-video-wrap video, .bpx-player-video-wrap bwp-video", timeout=45000)
            page.wait_for_function("() => document.querySelector('canvas.dmc-canvas')?.dataset.dmcStatus === 'ok'", timeout=30000)
            # 静音播放并确保到了起始秒数
            page.evaluate(
                """(s) => { const v = document.querySelector('.bpx-player-video-wrap video, .bpx-player-video-wrap bwp-video');
                v.muted = true; if (Math.abs(v.currentTime - s) > 3) v.currentTime = s; v.play(); }""",
                args.start,
            )
            page.wait_for_function(
                "() => { const v = document.querySelector('.bpx-player-video-wrap video, .bpx-player-video-wrap bwp-video'); return v && !v.paused && v.readyState >= 3 && v.currentTime > 0; }",
                timeout=45000,
            )
            time.sleep(4.0)
            # 关掉可能弹出的登录框，避免挡画面
            page.evaluate("() => document.querySelectorAll('.bili-mini-close-icon, .close-btn, .bili-mini-mask').forEach(e => e.click && e.click())")
            log["bili_dm_style"] = bili_dm_style(page)

            s1 = step("play_a", page, shot=shot(page, out, "01_play_a"))
            time.sleep(1.5)
            s2 = step("play_b", page, shot=shot(page, out, "02_play_b"))
            log["moving"] = s1.get("hash") != s2.get("hash") and float(s2["t"] or 0) > float(s1["t"] or 0)

            page.evaluate("() => document.querySelector('.bpx-player-video-wrap video, .bpx-player-video-wrap bwp-video').pause()")
            time.sleep(0.6)
            p1 = step("pause_a", page, shot=shot(page, out, "03_pause_a"))
            time.sleep(2.0)
            p2 = step("pause_b", page, shot=shot(page, out, "04_pause_b"))
            log["paused_still"] = p1.get("hash") == p2.get("hash") and p1.get("t") == p2.get("t")

            page.evaluate(
                "(s) => { const v = document.querySelector('.bpx-player-video-wrap video, .bpx-player-video-wrap bwp-video'); v.currentTime = s; v.play(); }",
                args.seek,
            )
            page.wait_for_function(
                f"() => {{ const c = document.querySelector('canvas.dmc-canvas'); return c && Math.abs(+c.dataset.dmcT - {args.seek * 1000}) < 6000; }}",
                timeout=30000,
            )
            time.sleep(2.5)
            sk = step("after_seek", page, shot=shot(page, out, "05_after_seek"))
            log["seek_ok"] = abs(float(sk["t"]) - args.seek * 1000) < 8000

            # 网页全屏
            trusted_click(page, ".bpx-player-ctrl-web")
            time.sleep(2.5)
            wf = step("web_fullscreen", page, shot=shot(page, out, "06_web_fullscreen", full=True))
            log["web_fullscreen_ok"] = wf.get("connected") and wf["css"] == wf["area"] and wf["css"][0] >= 1500
            trusted_click(page, ".bpx-player-ctrl-web")
            time.sleep(1.5)

            # 全屏（Fullscreen API）
            trusted_click(page, ".bpx-player-ctrl-full")
            time.sleep(2.5)
            if not page.evaluate("() => !!document.fullscreenElement"):
                page.keyboard.press("f")  # B 站全屏快捷键
                time.sleep(2.5)
            fs = step("fullscreen", page, shot=shot(page, out, "07_fullscreen", full=True))
            log["fullscreen_ok"] = bool(fs.get("fullscreen")) and fs.get("connected") and int(fs.get("visible") or 0) > 0
            page.evaluate("() => document.fullscreenElement && document.exitFullscreen()")
            time.sleep(1.5)

            # 播放器内切换到列表里的下一项（分 P 或合集里的另一个视频；单页应用切换，不重新加载页面）：
            # 新地址没有对齐表时应显示「未对齐」并清空画布。
            if not args.no_switch_p:
                before_url = page.url
                clicked = page.evaluate(
                    """() => { const items = document.querySelectorAll('.video-pod__item, .list-box li, .video-episode-card');
                    if (items.length > 1) { (items[1].querySelector('.title, a, .simple-base-item') || items[1]).click(); return items.length; } return 0; }"""
                )
                log["list_items"] = clicked
                if clicked:
                    try:
                        page.wait_for_function(f"() => location.href !== {json.dumps(before_url)}", timeout=15000)
                        page.wait_for_function(
                            "() => ['unaligned', 'ok'].includes(document.querySelector('canvas.dmc-canvas')?.dataset.dmcStatus) && !document.querySelector('canvas.dmc-canvas').dataset.dmcStatus.startsWith('load')",
                            timeout=15000,
                        )
                    except Exception as e:  # noqa: BLE001
                        log["switch_error"] = str(e)[:300]
                    time.sleep(1.5)
                    page.evaluate("() => document.querySelector('.dmc-btn')?.click()")
                    time.sleep(0.5)
                    sp = step("switch_item", page, shot=shot(page, out, "08_switch_item"))
                    log["switch_url"] = sp.get("url")
                    log["switch_ok"] = sp.get("url") != before_url and (
                        sp.get("status") == "ok" or (sp.get("status") == "unaligned" and int(sp.get("ink") or 0) == 0)
                    )

            ctx.close()
    finally:
        (out / "verify_log.json").write_text(json.dumps(log, ensure_ascii=False, indent=1), encoding="utf-8")
        shutil.rmtree(profile, ignore_errors=True)
    print(json.dumps({k: log.get(k) for k in ("moving", "paused_still", "seek_ok", "web_fullscreen_ok", "fullscreen_ok", "switch_ok", "switch_url")}, ensure_ascii=False))


if __name__ == "__main__":
    main()
