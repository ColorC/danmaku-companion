# 死了就笑（`laugh-on-death`）示例规则包

当实时 OCR 检测到真正结算的作战失败/角色倒下（例如明日方舟「任务失败」「行动失败」「联系中断」「MISSION FAILED」，排除「是否放弃行动？」等撤退确认框；或顶部目标生命值 `life_points` 归零，以及通用 `death` 事件）时，自动播放一段大笑音效、弹出右下角＋滚动表情包，并刷出嘲讽弹幕。

## 仓库内占位素材与本机自定义替换

为避免分发受版权保护的第三方音频与表情图片，本仓库 `assets/` 目录仅放置程序合成的无版权占位素材（由 `dmc gen-sample-assets` 同款生成器生成）：
- `assets/laugh.wav`：合成笑声音效占位
- `assets/laugh.png`：160×160 透明底大笑表情图占位

若希望在本机实测或日常游玩时使用「奶龙大笑」等个人收藏素材（**请勿提交到 git 或公开分发**）：
1. 将本目录复制到你的个人数据目录（如 `%LOCALAPPDATA%\danmaku-companion\packs\laugh-on-death-local\`）。
2. 将你的大笑音频转码为 WAV/OGG/MP3 覆盖 `assets/laugh.wav`（若改为 `.ogg`/`.mp3`，同步修改 `rules.json` 中的 `asset` 字段）。
3. 将你的大笑表情包（支持透明 PNG 或动图 GIF）覆盖 `assets/laugh.png`（若用 `.gif`，同步修改 `rules.json` 中 `image.asset` 为 `assets/laugh.gif`）。

## 搭配 `dmc live` 使用

```powershell
# 与明日方舟战斗公式化规则包叠加运行（standalone 模式）
.\target\x86_64-pc-windows-msvc\release\dmc.exe live `
  --source standalone `
  --preset arknights-battle `
  --pack examples\formulaic-arknights `
  --pack examples\laugh-on-death `
  --model-dir models\ppocrv5
```
