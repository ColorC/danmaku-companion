# 弹幕伴玩（danmaku-companion）

一个人玩游戏、看剧情的时候，让屏幕上也有「大家一起看」的弹幕。

它是一层盖在游戏或播放器上的透明窗口：认出现在演到哪句台词、打到哪一步，就放出对应的弹幕、表情图、音效和台词配音。鼠标点击会直接穿透到下面的游戏，也不抢键盘焦点；只有设置面板能点。

## 效果

**游戏内剧情**：认出当前台词，放出别的玩家看到这句时发的弹幕（明日方舟，模拟器内实机）

![游戏内剧情弹幕](docs/images/live-story.jpg)

**战斗中认出选中的干员**：点开风笛的面板，右上角飘过和她有关的弹幕（这张是早期版本的截图；现在的干员梗池只留各干员独有的说法，「风笛yyds」这类换个名字就能套的句子已经去掉）

![战斗中按选中干员出弹幕](docs/images/live-battle-operator.jpg)

**剧情视频模式**：用 mpv 放剧情视频，把两位 UP 主视频里的弹幕按台词对齐、合并后叠上去，相同的弹幕合成「×2」

![视频模式](docs/images/video-mode.jpg)

**B 站网页叠加**：在一个弹幕很少的剧情视频上，叠上同一段剧情在别的视频里的弹幕，跟着播放器暂停、拖动、全屏

![网页叠加](docs/images/web-overlay.jpg)

**设置面板**：总开关、密度、显示区域、每条扳机单独开关

![设置面板](docs/images/settings-panel.png)

实机数据（明日方舟剧情实时）：从台词出现到弹幕上屏平均约 60 毫秒，整机 CPU 占用约 0.3%，内存约 330 MB。接 MAA 时（终末地 + MaaEnd）不再截图、不做 OCR，延迟约 16 毫秒，CPU 约 0.14%。

## 能做什么

- **两种弹幕**
  - 固定弹幕：主要用于剧情。每条弹幕记的是「第几句台词之后几秒」，所以不依赖原视频，换个视频、换成游戏里自己看都能对上；多个 UP 主的视频可以合成一条轨。
  - 公式化弹幕：按扳机和游戏状态触发，比如开战、任务失败、残血、通关、选中某个干员。
    - 选中干员时放的是这个干员**独有**的梗。「X 可爱」「X yyds」「懂了 X」这类换个名字就能套用的句子，统计出来以后一律剔除；凑不出 3 条独有说法的干员不建梗池。选中状态 4 秒后过期，关掉干员面板立即清空，黑屏时正在飘的弹幕一起清掉。
    - 「见证历史」「请输入文本」这类说法不进实时规则：前者基本只出现在纪录视频里，后者是观众在 UP 主剪辑点、字幕空档调侃剪辑，玩家自己的局里没有对应的时刻。
- **弹幕之外**：触发式音效、BGM、表情图（例：一失败就放大笑音效、弹出大笑表情），以及台词配音（从别人的配音视频里把每句人声切出来，按台词对齐播放）。它们共用同一套扳机。
- **支持的游戏**：明日方舟、明日方舟：终末地、崩坏：星穹铁道、绝区零、边狱巴士。剧情对齐时的台词识别召回：方舟 95–98%，终末地 93.5%，边狱巴士 93.1%，崩铁和绝区零偏低（约 60–70%）。
- **四种用法**：游戏内（独立运行 / 接 MAA / 自定义扳机）、剧情视频（mpv）、B 站网页（浏览器扩展）。
- **内容不靠服务器分发**：任何一个 Git 仓库就是一个内容源，订阅后能搜索、安装内容包，有校验和断点续传。

## 安装

**安装包**（Windows 10/11 x64，装到当前用户目录，不需要管理员）：

- `danmaku-companion-<版本>-x64-setup.exe`（NSIS）或 `danmaku-companion-<版本>-x64.msi`（MSI），二选一。
- 默认装到 `%LOCALAPPDATA%\Programs\danmaku-companion`，并把其中的 `bin` 加进当前用户的 PATH。装完**新开一个终端**就能用 `dmc`。
- 卸载：系统「设置 → 应用」里找「弹幕伴玩」。卸载会删掉安装目录和 PATH 里那一项；你用 `dmc` 下载的源和内容包在 `%LOCALAPPDATA%\danmaku-companion`，不会被删，不要了可以手动删。

`dmc.exe` 运行时不弹黑色命令行窗口。想在终端里看实时日志，用同目录的 `dmc-console.exe`，参数完全一样。

**从源码构建**（需要较新的 stable Rust 和 MSVC 工具链；本项目用 Rust 1.98 测试）：

```powershell
cargo build --release -p dmc-app -p dmc-maa-plugin -p dmc-align
# 产物在 target\release\（或 target\x86_64-pc-windows-msvc\release\）
# 自己打安装包：需要 NSIS 3 和 WiX 3.14
python installer\build_installers.py
```

先试一下（不需要游戏）：

```powershell
cd "$env:LOCALAPPDATA\Programs\danmaku-companion"
dmc replay examples\demo-original-story\demo-events.jsonl --pack examples\demo-original-story
```

屏幕上会依次飘过一段原创短剧情的弹幕，然后是开战、失败两次、通关的弹幕。加 `--dry-run` 只在终端打印、不开窗口。

## 在游戏里用

游戏要用**窗口或无边框窗口**模式，独占全屏盖不上。

### 方式一：独立运行（自己截图、自己认字）

用 Windows 自带的窗口截图接口只截游戏窗口，只对几个关键区域（对白框、顶部状态栏等）做文字识别；画面没变就不识别。

第一次用先下载识别模型（约 20 MB，有 SHA-256 校验）：

```powershell
$app = "$env:LOCALAPPDATA\Programs\danmaku-companion"
powershell -ExecutionPolicy Bypass -File "$app\scripts\download-ocr-models.ps1" -OutDir "$env:LOCALAPPDATA\danmaku-companion\models\ppocrv5"
```

然后：

```powershell
# 看有哪些游戏区域预设
dmc-console live --list-presets

# 明日方舟战斗 + 公式化弹幕 + 失败就笑
dmc live --source standalone --preset arknights-battle `
  --pack "$app\examples\formulaic-arknights" --pack "$app\examples\laugh-on-death" `
  --model-dir "$env:LOCALAPPDATA\danmaku-companion\models\ppocrv5" `
  --follow-process Arknights.exe --settings
```

剧情要按台词放弹幕，还需要对应章节的剧情内容包和台词索引（`--story-index`），见下面「内容包」。

### 方式二：接 MAA（不再截第二次图、认第二次字）

如果你已经在用基于 MaaFramework 的助手（例如终末地的 MaaEnd），把安装目录里的 `maa-plugin\dmc_maa_plugin.dll` 复制到那个助手的 `maafw\plugins\` 目录。之后助手运行时，插件会把它已经截好的画面和识别结果直接交给弹幕伴玩：

```powershell
dmc live --source maa --preset endfield-maa `
  --pack "$app\examples\maa-endfield-daily" --pack "$app\examples\formulaic-endfield" `
  --follow-process Endfield.exe
```

这个模式下弹幕伴玩自己不截图、不加载识别模型。官方客户端一律不注入、不读写内存，只用截图或 MAA 给的结果。

### 剧情视频（mpv）

```powershell
mpv --input-ipc-server=\\.\pipe\dmc-mpv 剧情视频.mp4
dmc video --pack <剧情内容包> --anchors <这个视频的台词时间表.anchors.jsonl> --follow-title mpv
```

台词时间表（视频第几秒出现第几句台词）由离线流水线生成，见「自己做弹幕源」。

## B 站网页叠加

在 B 站看某个剧情视频时，把**同一段剧情在其他视频里的弹幕**按台词对齐后叠到当前视频上。比如配音实况视频自带弹幕很少，可以叠上两位 UP 主录播里的两千多条。

1. 启动本机服务（只监听 127.0.0.1）：
   ```powershell
   dmc-console web-sync --data <放对齐表和弹幕轨的目录> --port 19350
   ```
   目录里要有当前视频的台词时间表 `BV号_p分P.anchors.jsonl` 和剧情弹幕轨 `*fixed_danmaku.jsonl`。加了新文件访问 `http://127.0.0.1:19350/v1/reload` 即可，不用重启。
2. 装扩展：Edge 打开 `edge://extensions`（Chrome 是 `chrome://extensions`），打开「开发人员模式」，「加载解压缩的扩展」，选安装目录下的 `browser-ext`。也可以用油猴：把 `browser-ext\dist\danmaku-companion.user.js` 装进 Tampermonkey / Violentmonkey。
3. 打开 `https://www.bilibili.com/video/BV…`，播放器右侧有个小圆钮「伴」，点开可以调开关、密度、显示区域、字号、速度，按来源勾选。

叠加层不改 B 站自己的弹幕，也不挡点击；暂停、倍速、拖动、网页全屏、全屏都会跟着走。当前视频没有对齐表时面板会提示「未对齐」和生成步骤。

## 自定义扳机

截图识别和 MAA 之外，也可以让外部程序直接告诉弹幕伴玩「发生了什么」。这些事件和截图识别的事件走同一套规则，能触发公式化弹幕，也能直接给出「现在是哪段剧情第几句」，驱动剧情弹幕和配音。详细说明见 [docs/custom-triggers.md](docs/custom-triggers.md)。

| 做法 | 适合 | 开关 |
|---|---|---|
| 本机事件入口 | 单机游戏 mod、外部脚本，任何能开 TCP 连接的程序 | `--ingress` |
| 只读内存扳机 | 知道数值在内存哪里（指针链）的单机游戏 | `--memory-config 文件.json` |
| 边狱巴士 mod 样例 | BepInEx（IL2CPP）插件，示范第一种 | `mods/limbus-bepinex/` |

**本机事件入口**：`dmc live --ingress` 在 `127.0.0.1:47811` 上收事件，一行一个 JSON，只接受本机连接。最小例子：

```python
import json, socket
sock = socket.create_connection(("127.0.0.1", 47811))
def push(kind, **fields):
    sock.sendall((json.dumps({"kind": kind, "fields": fields}, ensure_ascii=False) + "\n").encode("utf-8"))
push("story_line", story_id="demo_story", line_index=2)       # 直接给剧情锚点
push("limbus.battle.clash", result="win", speaker="以实玛利")  # 普通事件，交给规则
```

想要断线重连、`dmc` 没开也不报错，用现成的 `python tools/dmc_push_event.py <事件名> 字段=值`。

**只读内存扳机**：配置文件里写进程名、模块、偏移链和类型（写法同 Cheat Engine 的指针链），定时读取，值变了就发事件。只申请读内存权限，不注入、不写内存。明日方舟、终末地、崩铁、绝区零等有反作弊的官服客户端写在拒绝名单里，配置了也会直接报错；这些游戏只用截图或 MAA。

```powershell
dmc live --source external --game mygame --pack 我的包 --memory-config config\memory_triggers\example.json
```

`--source external` 表示只用自定义扳机，不截图、不识别、不连 MAA；也可以在独立运行或 MAA 模式上再加 `--ingress`、`--memory-config`，几路事件混着用。示例规则包在 `examples/custom-triggers-demo`。

**边狱巴士 mod 样例**：在剧情开始、战斗语音、拼点结果处推事件。注意：**它还没在真游戏上跑过，插件本体也没编译过**（编译要先装 BepInEx 6 并启动一次游戏生成引用程序集）。挂点名称参考了开源汉化 mod，但触发频率和参数含义没在游戏里核实；逐句剧情锚点还没有现成挂点，要自己用 UnityExplorer 找。目前验证过的只有同一份发送代码编成的模拟客户端，以及入口和内存读取本身（对自写测试进程）。

## 内容包

一个内容包就是一个文件夹：

```text
manifest.json          包名、游戏、版本、来源、许可
rules.json             公式化规则（什么事件、什么条件、放什么）
fixed_danmaku.jsonl    剧情弹幕轨（第几句台词 + 偏移秒数 + 弹幕）
voice.jsonl            台词配音轨（第几句台词 + 音频文件）
assets/                图片、音效
```

安装包里带的示例（`examples\`）：

| 目录 | 内容 |
|---|---|
| `demo-original-story` | 原创短剧情《末班车》：剧情弹幕 + 三条公式化规则 + 一段事件脚本，开箱能跑 |
| `sample-pack` | 程序合成的音效、BGM、配音和表情图，演示三路混音和压低 BGM |
| `laugh-on-death` | 失败就笑：真正结算失败时放笑声、弹表情图和弹幕（确认撤退的弹框不会误触发）。附带的是合成占位素材，想换成自己的表情包按它的 README 换 |
| `formulaic-arknights` 等 | 明日方舟、终末地、崩铁货币战争、绝区零、边狱巴士的公式化规则包，附回放用的事件脚本。规则里的短句来自公开视频的观众弹幕，`manifest.json` 的 `sources` 列了出处视频和 UP 主 |
| `custom-triggers-demo` | 自定义扳机示例：外部推来的剧情锚点、拼点结果、内存读到的血量和关卡变化 |
| `bucket-template` | 内容源模板，见下一节 |

检查一个包：`dmc inspect-pack <目录>`。用录好的事件脚本回放：`dmc replay <事件.jsonl> --pack <目录>`。

从别人的源安装：

```powershell
dmc source add 某个源 https://github.com/某人/某个源.git
dmc pack search 慈悲灯塔
dmc pack install <包id>
dmc pack list          # 会打印安装目录，传给 --pack 即可
```

国内直连 GitHub 慢时可以加镜像前缀（`dmc source mirror add …`），大文件也可以从网盘手动下载后用 `dmc pack claim <文件>` 按哈希认领。

## 自己做弹幕源

**发布**：不需要服务器。复制 `examples\bucket-template`，放上你的内容包索引，推到任何 Git 仓库，把地址发给别人就行。小文件（规则、弹幕轨）直接进仓库，大音频放 Releases，可以再加网盘兜底。完整步骤见 [docs/create-your-own-source.md](docs/create-your-own-source.md) 和模板里的 README。

**制作**：`tools\` 下是离线流水线（Python），把你自己下载的视频和弹幕做成内容包。从下载到出包的完整步骤见 [docs/create-your-own-source.md](docs/create-your-own-source.md) 第零节。

| 工具 | 做什么 |
|---|---|
| `bili_xml_import.py` | 把任何工具导出的 B 站弹幕 XML（yt-dlp、BBDown 等）转成流水线用的格式；用户哈希默认换成不可反查的值 |
| `story_index.py` | 从各游戏公开的剧情文本数据整理出章节台词表 |
| `video_ocr.py` | 对视频里的对白框做文字识别，得到「视频第几秒出现了什么字」 |
| `dmc-align`（Rust） | 把识别结果对到台词表上，得到台词时间表；再把弹幕的视频时间换成「第几句台词 + 偏移」 |
| `filter_danmaku.py` | 去掉提到 UP 主、直播间、刷屏广告这类和剧情无关的弹幕 |
| `voice_pipeline.py` | 从配音视频里分离人声、按台词切句，做成配音轨 |
| `formulaic/` | 统计哪些弹幕是「公式化」的（多个视频反复出现、多人同时刷），找出它们对应的画面事件，生成规则包 |
| `blindtest/` | 生成盲测片段，交给视频大模型判断哪版是真人弹幕 |

本项目**不带**下载工具，也不需要登录。视频和弹幕 XML 用现成工具获取（例如 `yt-dlp --write-subs --sub-langs danmaku`），只处理你有权使用的内容；做成内容包分享时，在 `manifest.json` 里写清来源视频和作者，不要把别人的完整视频放进源里。

## 盲测结果怎么看

为了确认「放出来的弹幕像不像真人发的」，我们把同一段画面配两版弹幕：一版是真人原本的弹幕，一版是本软件放的。让视频大模型（Gemini）判断哪版是真人的，交换左右顺序各判几轮。

**识破率** = 评审判对的比例。50% 表示分不出来；越接近 100%，说明本软件的弹幕越容易被认出来；低于 50% 说明评审反而把本软件那版当成了真人。

| 片段 | 识破率 | 怎么理解 |
|---|---|---|
| 剧情弹幕，原密度 | 0% | 剧情弹幕本来就来自真人，只是换了时间轴；评审完全分不出 |
| 剧情弹幕，降到和对照一样的条数 | 75% | 均匀抽掉一部分后丢了「一群人一起刷」的感觉 |
| 战斗公式化弹幕，原密度 | 87.5% | 能做到「有人陪着看」：认得出在场干员、空屏时有声音、不乱吹；但真人会讨论这一局具体的打法和机制，规则加梗池追不上。这个数是梗池去掉通用句之前测的，之后没有重测 |
| 战斗公式化弹幕，条数相同 | 25% | 条数一样时，单看时机和内容已经比较像 |
| 对照：随机时刻放 | 87.5% | 用来确认评审确实在看时机，不是瞎猜 |

注意：每组只有几段片段、每段判 4 轮，所以数字是 12.5% 一档的粗粒度结果，只适合看大方向。

## 限制

- 只支持 Windows 10/11 x64；游戏需要窗口或无边框窗口模式。
- 战斗公式化弹幕只能做到氛围陪伴，说不出这一局具体打法相关的话。
- 崩铁、绝区零的剧情识别召回偏低（低分辨率视频、开放世界里的气泡对话不在剧情文本里）。
- 剧情要按台词放弹幕，需要先有对应章节的内容包；本仓库只带原创示例和规则包，不带任何视频、音频和从网站拉下来的弹幕原文。
- 网页叠加只支持 `www.bilibili.com/video/` 页面；叠加层和 B 站自带的弹幕各排各的，可能交叉，嫌乱可以关掉 B 站自带弹幕。
- 官方客户端不注入、不读写内存；MAA 联动只适用于基于 MaaFramework 的助手。

## 许可

代码以 MIT 或 Apache-2.0 双许可发布，任选其一（见 `LICENSE-MIT`、`LICENSE-APACHE`）。示例内容包各自的许可写在它们的 `manifest.json` 里。游戏画面和游戏文本的版权归各游戏公司所有；弹幕、配音素材的版权归原作者所有。
