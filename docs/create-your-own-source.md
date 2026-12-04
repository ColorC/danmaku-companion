# 怎么开一个自己的弹幕伴玩源（无需服务器）

弹幕伴玩（`dmc`）不靠中心服务器分发内容包。**任何一个公开的 Git 仓库就是一个「源」**（思路和 Scoop bucket 一样）：

- 源仓库里只放**纯 JSON 索引清单**（包名、游戏、剧情/模式、下载地址、文件大小、SHA-256 校验值和来源说明），不会执行任何脚本。
- **小文件**（公式化弹幕规则 `rules.json`、固定剧情弹幕 `fixed_danmaku.jsonl`、小表情图）体积通常只有几十 KB 到几 MB，可以直接放进 Git 仓库，国内走 jsDelivr / Gitee 镜像秒开。
- **大文件**（AI 台词配音包、音效、BGM 等音频）不要塞进 Git 仓库本身，也**千万不要用 Git LFS**（免费版每月只有 1 GiB 流量，几个人一下载就封）。大文件传到仓库的 **Releases 附件**（单个文件支持到 2 GiB，不限总流量），也可以顺手传一份到蓝奏/夸克等网盘当国内兜底。

---

## 零、先做一个剧情弹幕包（从视频和弹幕 XML 开始）

已经有现成的内容包可以跳过这一节。

剧情弹幕包的原理：把一个剧情视频里的弹幕，从「视频第几秒」换算成「第几句台词之后几秒」。换算好以后就不依赖原视频了，游戏里自己看、换个视频看都能对上，多个视频的弹幕也能合成一条轨。

本项目**不带下载工具，也不需要登录**。视频和弹幕用现成工具取，只处理你有权使用的内容：

```powershell
# 1. 用 yt-dlp 取视频和弹幕 XML（BBDown、浏览器插件导出的 XML 也一样能用）
yt-dlp -f "bv*[height<=1080]" -o "%(title)s [%(id)s].%(ext)s" https://www.bilibili.com/video/BV号
yt-dlp --skip-download --write-subs --sub-langs danmaku -o "%(title)s [%(id)s].%(ext)s" https://www.bilibili.com/video/BV号
```

> 公开的 XML 接口只给一部分弹幕（弹幕很多的视频拿不全），但做剧情轨一般够用。

```powershell
# 2. 弹幕 XML → 流水线用的 JSONL，顺手把视频放到约定位置
#    文件名里有 BV 号时不用写 --bvid；多 P 视频用 -p 指定分 P
python tools\bili_xml_import.py "某视频 [BV号].danmaku.xml" --data-dir data --video "某视频 [BV号].mp4" --owner "UP 主名"
#    得到 data\bili\<BV号>\p1.danmaku.jsonl、p1.video.mp4、info.json
#    XML 里的用户哈希能反查出账号，导入时默认换成不可反查的值
```

```powershell
# 3. 剧情台词表（从各游戏公开的剧情文本数据整理）
python tools\story_index.py --game arknights --list-chapters
python tools\story_index.py --game arknights --chapter main_14 -o data\story\main_14_story.jsonl

# 4. 识别视频对白框（需要 pip install rapidocr_onnxruntime numpy，以及 ffmpeg）
python tools\video_ocr.py --video data\bili\<BV号>\p1.video.mp4 --preset arknights -o data\ocr\<BV号>_p1.ocr.jsonl

# 5. 对齐与换算（dmc-align 在安装目录的 bin 里，或 cargo build -p dmc-align）
dmc-align align --story data\story\main_14_story.jsonl --ocr data\ocr\<BV号>_p1.ocr.jsonl -o data\aligned\<BV号>_p1.anchors.jsonl
dmc-align map --anchors data\aligned\<BV号>_p1.anchors.jsonl --danmaku data\bili\<BV号>\p1.danmaku.jsonl --source-id "<BV号>#p1" -o data\aligned\<BV号>_p1.mapped.jsonl
#    多个视频时各自 map，再合成一条轨：
dmc-align merge --story data\story\main_14_story.jsonl --inputs data\aligned\A_p1.mapped.jsonl data\aligned\B_p1.mapped.jsonl -o data\aligned\main_14.fixed_danmaku.jsonl

# 6. 做成内容包
dmc pack import-fixed data\aligned\main_14.fixed_danmaku.jsonl --out my-pack --id arknights-main14 --name "方舟第十四章剧情弹幕" --game arknights
dmc inspect-pack my-pack
```

第 3 到 5 步也可以一条命令跑完：`python tools\w4_pipeline.py --game arknights --chapter main_14 --video <BV号>:1 --data-dir data --align-bin <dmc-align.exe 路径> --out-name main_14 --skip-fetch`。

第 4、5 步得到的 `*.anchors.jsonl`（视频第几秒是第几句台词）还有两个用处：`dmc video --anchors` 给本地视频叠弹幕，`dmc web-sync --data` 给 B 站网页叠弹幕。

`data\` 下的视频、弹幕原文、识别结果都只留在你自己电脑上，不要提交到源仓库；要发出去的只有第 6 步做出的内容包。包里的 `fixed_danmaku.jsonl` 仍是观众发的原话，发布前在 `manifest.json` 的 `sources` 里写清来源视频和 UP 主，确认你愿意公开。

---

## 一、你的源仓库应该长什么样

最简目录结构：

```text
my-dmc-bucket/
├── bucket.json                          # 源的基本信息（可选但建议写）
├── packs/
│   ├── arknights/
│   │   └── babel-story.json             # 每个内容包一份声明式 JSON 索引
│   └── starrail/
│       └── penacony-formula.json
└── data/                                # 放 Tier 1 轻量文件（规则、弹幕、小图）
    └── babel-story/
        ├── manifest.json
        ├── rules.json
        └── fixed_danmaku.jsonl
```

一个最简单的 `bucket.json` 例子：

```json
{
  "schema_version": 1,
  "name": "my-arknights-bucket",
  "display_name": "我的方舟剧情与肉鸽弹幕源",
  "description": "自用整理的主线固定弹幕、集成战略公式化弹幕与 AI 配音索引",
  "maintainers": ["你的名字"],
  "packs_dir": "packs",
  "packs": [
    "packs/arknights/babel-story.json"
  ]
}
```

> 小提示：如果你只通过 Git 订阅，把 `packs` 数组留空 `[]` 也会自动扫描 `packs/` 下的全部 `.json`。把路径写进 `packs` 数组的好处是：即使朋友电脑里没装 `git`，也能通过 jsDelivr/静态 HTTP 直接订阅你的源。

---

## 二、5 步把本地内容包发到自己的源

### 第 1 步：检查本地内容包没缺文件

先把你做好的内容包目录（里面有 `manifest.json`、规则或固定弹幕、素材）检查一遍：

```powershell
dmc inspect-pack .\my-pack
```

看到「内容包校验通过」就可以继续。

### 第 2 步：用 `dmc pack publish` 一键生成索引和上传清单

```powershell
dmc pack publish .\my-pack `
  --out .\publish-out `
  --repo 你的GitHub用户名/你的源仓库名 `
  --story "活动剧情·巴别塔"
```

如果你同时在 Gitee 维护了纯文本镜像，可以多加一个 `--gitee-repo 你的Gitee用户名/镜像仓库名`；想顺便把待拷贝和待上传的文件分门别类整理好，再加上 `--stage-files`。

> **放心：`dmc pack publish` 是纯离线命令，绝不会自动帮你推送或上传任何东西。**

跑完后打开 `.\publish-out\`，你会看到三份文件：
1. `packs/<游戏>/<包id>.json` —— 生成好的声明式索引（已算好每个文件的字节大小和 SHA-256，且自动把小文件分到 Git 层、大音频分到 Releases 层）。
2. `upload-checklist.json` —— 机器可读的待上传文件清单。
3. `UPLOAD_STEPS.md` —— 白话上传步骤核对表。

### 第 3 步：把索引和小文件提交到你的 Git 源仓库

1. 在 GitHub（或任意 Git 托管平台，甚至局域网 bare git 仓库）建一个仓库。
2. 把 `publish-out/packs/.../*.json` 和清单里的 **Tier 1 小文件** 拷贝到源仓库对应位置。
3. 在 `bucket.json` 的 `packs` 列表里加上新包的相对路径（如果有写 `packs` 的话）。
4. `git add` → `git commit` → `git push`。

### 第 4 步：有大音频的话，上传到 Releases（可选再补网盘兜底）

如果你的包里有语音/BGM 等 **Tier 2 大文件**：
1. 打开仓库网页的 **Releases → Draft a new release**，Tag 填清单里的版本号（比如 `v1.0.0`）。
2. 把清单里列出的音频文件按建议文件名拖进附件区，点发布。
3. （可选，强烈推荐给国内玩家）把大文件再传一份到蓝奏云/夸克/百度网盘，把分享链接和提取码写进索引 JSON 对应文件的 `manual_mirrors` 里：

```json
"manual_mirrors": [
  {
    "provider": "lanzou",
    "url": "https://你的网盘分享链接",
    "code": "提取码",
    "note": "国内免代理备用，下载完不用改名，直接 dmc pack claim 认领"
  }
]
```

### 第 5 步：把仓库地址发给朋友就能用

朋友拿到你的仓库地址后，只需要几条命令：

```powershell
# 1. 订阅你的源
dmc source add my-friend https://github.com/你的用户名/你的源仓库.git

# 2. 更新索引 & 搜索内容包
dmc source update
dmc pack search 巴别塔

# 3. 安装（自动校验 SHA-256、断点续传、某个镜像挂了自动切下一个）
dmc pack install babel-story

# 4. 如果国内直连 Releases 慢，可以配一条镜像加速前缀
dmc source mirror add gh-proxy `
  --match https://github.com/ `
  --match https://raw.githubusercontent.com/ `
  --prepend https://你信赖的镜像前缀/

# 5. 如果没代理，直接浏览器从网盘把大文件下下来，拖给 claim 按哈希认领（改过名字也能认出来）
dmc pack claim "$env:USERPROFILE\Downloads\网盘下下来的音频.wav"
```

安装完成后，`dmc pack list` 会打印出本地安装目录，直接传给 `dmc replay --pack <目录>` 就能立刻使用。

---

## 三、想让更多人搜到你的源（「已知源」列表）

客户端内置了一份不依赖服务器的「已知源」种子列表，查看和刷新方式如下：

```powershell
# 查看当前已知源
dmc source known

# 从一份公开的静态 JSON 地址或本地文件刷新已知源
dmc source known-update --from https://某社区维护的静态地址/known_sources.json

# 刷新后，玩家不用记长网址，直接按短名字订阅（和 scoop bucket add 一样）
dmc source add 源短名
```

你也可以在自己源仓库根目录放一份 `known_sources.json` 互相推荐朋友的源，订阅了你源的玩家运行 `dmc source known-update`（不带 `--from`）就会自动把你推荐的源汇总进他的已知源列表，完全不需要中心服务器。

---

## 四、几个常见注意事项

1. **哈希对不上怎么办**：下载完成后 `dmc` 会逐字节校验 SHA-256。如果你修改了某个文件（哪怕只改了一个标点），一定要重新跑一次 `dmc pack publish` 更新索引里的 `sha256` 和 `size`，否则客户端会认为文件损坏并拒绝安装。另外，建议在源仓库根目录放一个 `.gitattributes`，写一行 `data/** -text`，防止 Windows 的 Git 自动把换行符从 LF 改成 CRLF 导致 jsDelivr 和本地哈希对不上。
2. **来源与版权说明**：如果弹幕或配音素材提取自 UP 主的视频，请在内容包的 `manifest.json`（`sources` 与 `license` 字段）里如实写明原视频标题、链接与原作者；索引只发布弹幕/规则与合规素材，不要把他人完整录播视频传进源仓库。
3. **本机离线自测**：发到网上之前，可以先在自己电脑建个本地裸仓库测试全流程：
   ```powershell
   git init --bare $env:TEMP\test-bucket.git
   # 把源内容推到 $env:TEMP\test-bucket.git 后，用临时数据目录验证：
   dmc --data-dir $env:TEMP\dmc-test source add local $env:TEMP\test-bucket.git
   dmc --data-dir $env:TEMP\dmc-test pack search
   ```
