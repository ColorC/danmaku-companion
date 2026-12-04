"""构建 Windows 安装包：NSIS（.exe）和 WiX 3（.msi），都是当前用户安装，不需要管理员权限。

用法（仓库根目录）：
    python installer/build_installers.py                    # 先 cargo build --release，再出两个安装包
    python installer/build_installers.py --skip-build       # 用已有的 release 产物
    python installer/build_installers.py --out <目录>

工具查找顺序：环境变量 NSIS_DIR / WIX_DIR → %LOCALAPPDATA%\\tauri\\NSIS、%LOCALAPPDATA%\\tauri\\WixTools314 → PATH。

安装内容（安装目录默认 %LOCALAPPDATA%\\Programs\\danmaku-companion）：
    bin\\dmc.exe、bin\\dmc-console.exe、bin\\dmc-align.exe 和运行库 DLL（bin 加入用户 PATH）
    maa-plugin\\dmc_maa_plugin.dll   MAA 联动插件
    browser-ext\\        浏览器扩展（Edge/Chrome「加载解压缩的扩展」选这里）和油猴脚本
    examples\\           示例内容包与内容源模板
    scripts\\download-ocr-models.ps1 与 crates\\dmc-ocr\\models\\manifest.json（下载 OCR 模型用）
    config\\、docs\\、README.md、许可证
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import uuid
from pathlib import Path
from xml.sax.saxutils import escape

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
TOOLCHAIN = os.environ.get("DMC_TOOLCHAIN", "+1.98.1-x86_64-pc-windows-msvc")
APPID = "danmaku-companion"
# 固定的升级码：同一产品的不同版本共享，MSI 靠它做升级和卸载识别
UPGRADE_CODE = "7C2B3F0E-5A51-4D7B-9C1E-3D2A6B8E4F10"

# (源，安装目录里的相对位置)；目录会整个复制，排除 EXCLUDE_PARTS 里的子目录
PAYLOAD = [
    ("browser-ext/manifest.json", "browser-ext/manifest.json"),
    ("browser-ext/background.js", "browser-ext/background.js"),
    ("browser-ext/content", "browser-ext/content"),
    ("browser-ext/core", "browser-ext/core"),
    ("browser-ext/dist", "browser-ext/dist"),
    ("examples", "examples"),
    ("config", "config"),
    ("scripts/download-ocr-models.ps1", "scripts/download-ocr-models.ps1"),
    ("crates/dmc-ocr/models/manifest.json", "crates/dmc-ocr/models/manifest.json"),
    ("docs/create-your-own-source.md", "docs/create-your-own-source.md"),
    ("README.md", "README.md"),
    ("LICENSE-MIT", "LICENSE-MIT"),
    ("LICENSE-APACHE", "LICENSE-APACHE"),
    ("installer/path-env.ps1", "installer/path-env.ps1"),
]
EXCLUDE_PARTS = {"__pycache__", "test", "tools"}


def find_tool(env: str, default_dir: Path, exe: str) -> Path:
    for d in (os.environ.get(env), default_dir):
        if d and (Path(d) / exe).is_file():
            return Path(d) / exe
    found = shutil.which(exe)
    if not found:
        raise SystemExit(f"找不到 {exe}：设置 {env} 或把它加进 PATH")
    return Path(found)


def workspace_version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    m = re.search(r'\[workspace\.package\][^\[]*?version\s*=\s*"([^"]+)"', text, re.S)
    return m.group(1) if m else "0.1.0"


def run(cmd, **kw):
    print("+", " ".join(str(c) for c in cmd), flush=True)
    subprocess.run([str(c) for c in cmd], check=True, **kw)


def stage(stage_dir: Path, release_dir: Path) -> None:
    if stage_dir.exists():
        shutil.rmtree(stage_dir)
    (stage_dir / "bin").mkdir(parents=True)
    for exe in ("dmc.exe", "dmc-console.exe", "dmc-align.exe"):
        shutil.copy2(release_dir / exe, stage_dir / "bin" / exe)
    for dll in sorted(release_dir.glob("*.dll")):
        if dll.name != "dmc_maa_plugin.dll":
            shutil.copy2(dll, stage_dir / "bin" / dll.name)
    # MAA 联动插件：用户自己复制到 MaaFramework 助手的 maafw\plugins\ 目录
    (stage_dir / "maa-plugin").mkdir()
    shutil.copy2(release_dir / "dmc_maa_plugin.dll", stage_dir / "maa-plugin" / "dmc_maa_plugin.dll")
    for src, dst in PAYLOAD:
        s, d = ROOT / src, stage_dir / dst
        if s.is_dir():
            shutil.copytree(s, d, ignore=lambda _dir, names: [n for n in names if n in EXCLUDE_PARTS])
        else:
            d.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(s, d)


def write_uninstall_list(stage_dir: Path, path: Path) -> None:
    lines = []
    for p in sorted(stage_dir.iterdir()):
        if p.is_dir():
            lines.append(f'  RMDir /r "$INSTDIR\\{p.name}"')
        else:
            lines.append(f'  Delete "$INSTDIR\\{p.name}"')
    path.write_text("\n".join(lines) + "\n", encoding="utf-8-sig")


def _id(prefix: str, rel: str) -> str:
    return prefix + "_" + uuid.uuid5(uuid.NAMESPACE_URL, f"{APPID}/{rel}").hex[:24]


def write_wxs(stage_dir: Path, version: str, wxs: Path) -> None:
    """每个目录一个组件：目录里的全部文件 + 一个 HKCU 注册表键做 KeyPath + RemoveFolder（当前用户安装的标准写法）。"""
    comps, refs = [], []

    def walk(d: Path, rel: str, indent: str) -> str:
        dir_id = "INSTALLDIR" if rel == "" else _id("d", rel)
        out = []
        files = sorted(p for p in d.iterdir() if p.is_file())
        comp_id = _id("c", rel or ".")
        refs.append(comp_id)
        out.append(f'{indent}<Component Id="{comp_id}" Guid="{uuid.uuid5(uuid.NAMESPACE_URL, APPID + "/comp/" + rel)}">')
        out.append(f'{indent}  <RegistryValue Root="HKCU" Key="Software\\{APPID}\\Components" Name="{comp_id}" Type="integer" Value="1" KeyPath="yes"/>')
        out.append(f'{indent}  <RemoveFolder Id="rm_{comp_id}" Directory="{dir_id}" On="uninstall"/>')
        if rel == "":
            out.append(f'{indent}  <RemoveRegistryKey Root="HKCU" Key="Software\\{APPID}" Action="removeOnUninstall"/>')
        if rel == "bin":
            out.append(f'{indent}  <Environment Id="PathEntry" Name="PATH" Value="[{dir_id}]" Part="last" Action="set" System="no" Permanent="no"/>')
        for f in files:
            frel = f"{rel}/{f.name}" if rel else f.name
            out.append(f'{indent}  <File Id="{_id("f", frel)}" Name="{escape(f.name)}" Source="{escape(str(f))}"/>')
        out.append(f"{indent}</Component>")
        for sub in sorted(p for p in d.iterdir() if p.is_dir()):
            srel = f"{rel}/{sub.name}" if rel else sub.name
            out.append(f'{indent}<Directory Id="{_id("d", srel)}" Name="{escape(sub.name)}">')
            out.append(walk(sub, srel, indent + "  "))
            out.append(f"{indent}</Directory>")
        return "\n".join(out)

    body = walk(stage_dir, "", "            ")
    comp_refs = "\n".join(f'      <ComponentRef Id="{c}"/>' for c in refs)
    wxs.write_text(f"""<?xml version="1.0" encoding="utf-8"?>
<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi">
  <Product Id="*" Name="弹幕伴玩" Language="2052" Codepage="936" Version="{version}"
           Manufacturer="danmaku-companion contributors" UpgradeCode="{UPGRADE_CODE}">
    <Package InstallerVersion="500" Compressed="yes" InstallScope="perUser" InstallPrivileges="limited"
             SummaryCodepage="936" Description="弹幕伴玩 {version}"/>
    <MajorUpgrade DowngradeErrorMessage="已安装更新的版本。"/>
    <MediaTemplate EmbedCab="yes" CompressionLevel="high"/>
    <Property Id="ARPNOMODIFY" Value="1"/>
    <Property Id="ARPNOREPAIR" Value="1"/>
    <Directory Id="TARGETDIR" Name="SourceDir">
      <Directory Id="LocalAppDataFolder">
        <Directory Id="ProgramsDir" Name="Programs">
          <Directory Id="INSTALLDIR" Name="{APPID}">
{body}
          </Directory>
        </Directory>
      </Directory>
    </Directory>
    <Component Id="c_programs_dir" Directory="ProgramsDir" Guid="{uuid.uuid5(uuid.NAMESPACE_URL, APPID + '/comp/ProgramsDir')}">
      <RegistryValue Root="HKCU" Key="Software\\{APPID}\\Components" Name="c_programs_dir" Type="integer" Value="1" KeyPath="yes"/>
      <RemoveFolder Id="rm_programs_dir" Directory="ProgramsDir" On="uninstall"/>
    </Component>
    <Feature Id="Main" Title="弹幕伴玩" Level="1">
      <ComponentRef Id="c_programs_dir"/>
{comp_refs}
    </Feature>
  </Product>
</Wix>
""", encoding="utf-8")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="构建 NSIS 与 MSI 安装包")
    ap.add_argument("--skip-build", action="store_true")
    ap.add_argument("--out", type=Path, default=ROOT / "out" / "installer")
    args = ap.parse_args(argv)

    local = Path(os.environ.get("LOCALAPPDATA", "")) / "tauri"
    makensis = find_tool("NSIS_DIR", local / "NSIS", "makensis.exe")
    candle = find_tool("WIX_DIR", local / "WixTools314", "candle.exe")
    light = find_tool("WIX_DIR", local / "WixTools314", "light.exe")

    if not args.skip_build:
        run(["cargo", TOOLCHAIN, "build", "--release", "--target", TARGET, "-p", "dmc-app", "-p", "dmc-maa-plugin", "-p", "dmc-align"], cwd=ROOT)
    release_dir = ROOT / "target" / TARGET / "release"
    version = workspace_version()
    out = args.out.resolve()
    work = out / "work"
    stage_dir = work / "stage"
    work.mkdir(parents=True, exist_ok=True)
    stage(stage_dir, release_dir)

    exe_out = out / f"danmaku-companion-{version}-x64-setup.exe"
    msi_out = out / f"danmaku-companion-{version}-x64.msi"
    stage_list = work / "uninstall-list.nsh"
    write_uninstall_list(stage_dir, stage_list)
    run([makensis, "/V2", "/INPUTCHARSET", "UTF8", f"/DVERSION={version}", f"/DSTAGE={stage_dir}",
         f"/DSTAGE_LIST={stage_list}", f"/DOUTFILE={exe_out}", ROOT / "installer" / "dmc.nsi"])

    wxs = work / "dmc.wxs"
    write_wxs(stage_dir, version, wxs)
    run([candle, "-nologo", "-arch", "x64", "-out", work / "dmc.wixobj", wxs])
    # ICE91（文件装进用户目录的提示）对当前用户安装是预期的
    run([light, "-nologo", "-sice:ICE91", "-cultures:zh-CN", "-out", msi_out, work / "dmc.wixobj"])

    for p in (exe_out, msi_out):
        print(f"{p}  {p.stat().st_size / 1024 / 1024:.1f} MiB")
    return 0


if __name__ == "__main__":
    sys.exit(main())
