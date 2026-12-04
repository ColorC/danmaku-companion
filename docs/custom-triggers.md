# 自定义扳机：mod 推事件、只读内存、边狱巴士 mod

大多数游戏靠截图 OCR 知道「现在发生了什么」。如果你写得了 mod、脚本，或者知道游戏内存里某个数在哪，可以绕开 OCR，直接把事件交给 `dmc live`。这些事件和 OCR、MAA 的事件走**同一条规则链**：能触发公式化规则，也能直接给出剧情锚点（`story_id` + `line_index`），驱动固定弹幕和台词配音。

三种做法：

| 做法 | 适合谁 | 开关 |
|---|---|---|
| 本机事件入口 | 单机 mod、外部脚本、任何能开 TCP 连接的程序 | `--ingress` |
| 只读内存扳机 | 知道数值地址（指针链）的单机游戏 | `--memory-config 文件.json` |
| 边狱巴士 mod 样例 | BepInEx（IL2CPP）插件，示范第一种 | `mods/limbus-bepinex/` |

`--source external` 表示只用自定义扳机，不截图、不跑 OCR、不连 MAA。也可以不写它，在 `standalone` / `maa` 模式上加 `--ingress`、`--memory-config`，两边事件会混在一起用。

---

## 一、本机事件入口（`--ingress`）

```powershell
dmc live --source external --game limbus --pack examples/custom-triggers-demo --ingress
```

`--ingress` 不写地址时监听 `127.0.0.1:47811`；写 `--ingress 127.0.0.1:0` 会随机挑一个端口，实际端口记在 `--event-log` 的第一行（`live_started.ingress_addr`）。只接受本机连接，填别的地址会直接报错。

**格式**：连上以后一行写一个 JSON 对象，换行结束。字段就是 `dmc_core::Event`：

```json
{"source":"limbus_mod","game":"limbus","kind":"limbus.battle.clash","fields":{"result":"win","speaker":"以实玛利"}}
```

- 只有 `kind` 必填。`game` 不写就用 `dmc live` 当前的游戏，`source` 不写就是 `local_ipc`，`t` 不用写（`dmc` 按收到的时间重新打时间戳）。
- `fields` 里的值只能是 null / 布尔 / 数字 / 字符串 / 这些值组成的数组，不能嵌套对象。
- 不回包。写错的行会被跳过，原因记在日志和 `--metrics-file` 的 `custom_trigger_telemetry.ingress.last_reject` 里。
- 单行最长 64 KB，最多 16 个连接同时在线。连接可以随时断开重连，`dmc` 不受影响。

**剧情锚点**：mod 知道当前是哪段剧情、第几句时，直接推

```json
{"kind":"story_line","fields":{"story_id":"demo_story","line_index":2,"speaker":"但丁"}}
```

带 `story_id` + `line_index` 的 `story_line` 被当成精确锚点，不需要 OCR 对齐，直接触发这一句的固定弹幕和配音。同一句默认只放一次；玩家回看要重放时加 `"replay": true`。
只知道台词文字、不知道序号时，推 `{"kind":"story_ocr","fields":{"text":"……","speaker":"……"}}`，并给 `dmc live` 加 `--story-index`，它会走和 OCR 一样的模糊对齐。

**最小 Python 示例**（只用标准库）：

```python
import json, socket

sock = socket.create_connection(("127.0.0.1", 47811))
def push(kind, **fields):
    sock.sendall((json.dumps({"kind": kind, "fields": fields}, ensure_ascii=False) + "\n").encode("utf-8"))

push("story_line", story_id="demo_story", line_index=2)
push("limbus.battle.clash", result="win", speaker="以实玛利")
```

想要断线自动重连、`dmc` 没开也不报错，用现成的 `tools/dmc_push_event.py`：

```powershell
python tools/dmc_push_event.py limbus.battle.clash result=win --game limbus
```

**为什么选本机 TCP**：BepInEx（IL2CPP / Mono）、Python、Lua、AutoHotkey、C++ 都自带 TCP 客户端，不用额外依赖、不用握手；mod 先启动还是 `dmc` 先启动都行，断了重连即可。命名管道在部分 Unity 运行时里支持不完整，WebSocket 要多一层握手和库。

---

## 二、只读内存扳机（`--memory-config`）

按配置文件里的指针链，定时用 `ReadProcessMemory` 读另一个进程的数值，**值变了就发一个事件**。只读：进程句柄只申请「读内存 + 查询」权限，不注入、不写内存、不挂调试器。

```powershell
dmc live --source external --game mygame --pack 我的包 --memory-config config/memory_triggers/example.json
```

配置文件（每个文件对应一个进程，`--memory-config` 可以写多次）：

```json
{
  "id": "mygame",
  "game": "mygame",
  "process": "MyGame.exe",
  "interval_ms": 200,
  "fields": [
    {"name": "stage", "base_offset": "0x1A2B30", "type": "i32"},
    {"name": "hp", "module": "GameAssembly.dll", "base_offset": "0x3F00010", "offsets": ["0xB8", "0x0", "0x40"], "type": "i32"},
    {"name": "boss", "base_offset": "0x1A2B40", "offsets": ["0x18"], "type": "utf16", "max_len": 32, "event_kind": "boss_name"}
  ]
}
```

- **指针链**和 Cheat Engine 的写法一样：先算 `模块基址 + base_offset`，然后对 `offsets` 里每一项：读出那里的指针，再加上这个偏移；最后在得到的地址上读值。`offsets` 为空就是直接读 `模块基址 + base_offset`。
- `module` 不写就是进程的 exe 本身。数字可以写十进制，也可以写 `"0x..."` 字符串。
- `type`：`i8 u8 i16 u16 i32 u32 i64 u64 f32 f64 bool ptr utf8 utf16`。`utf8` / `utf16` 读到 `\0` 或 `max_len` 为止（默认 64）。
- 32 位游戏加 `"pointer_size": 4`。同名进程开了好几个时，用 `"pid"` 指定。
- 浮点数可以加 `"min_delta": 0.5`，变化小于它就不发事件。

**发出的事件**：`kind` 默认是 `mem.<name>`（可用 `event_kind` 改），`fields` 里有 `value`（新值）、`prev`（旧值，第一次读到时是 null）、`field`（名字），另外还有一个以字段名为键的副本（如 `hp`），所以规则里可以直接写 `threshold_crossed` 判断 `hp`。附加和脱离进程时还会各发一个 `mem.attached` / `mem.detached`。游戏没开时每秒找一次，开了自动接上；指针链中途是空指针时这一轮不读也不发。

规则写法示例见 `examples/custom-triggers-demo/rules.json`（`mem_hp_low`、`mem_stage_changed`）。

**官服客户端一律拒绝**：明日方舟、终末地、崩坏：星穹铁道、绝区零、原神、蔚蓝档案、鸣潮这些有反作弊的官服进程名写进了程序里的拒绝名单，配置里写了会直接报错退出。默认配置里也不放任何这类游戏。这类游戏只用截图 OCR 或 MAA。

**练手用的测试进程**：`dmc-memtest-target.exe`（`cargo build -p dmc-custom-signal`）启动后打印自己的地址布局，并接受 `hp 42`、`stage 2`、`name Ishmael` 这样的命令改值。`docs/results/r1/memtest-memory-config.json` 是对着 R1 那次构建写的配置（重新编译后偏移可能变，按测试进程打印的地址重新算）。

---

## 三、边狱巴士 BepInEx mod 样例（`mods/limbus-bepinex/`）

- `DmcBridge/DmcClient.cs`：发送端，纯 .NET，不依赖游戏。`Push()` 只是排队，后台线程负责连 `127.0.0.1:47811`、断了每 2 秒重连；等了 3 秒还没送出去的事件直接丢掉，不会在连上后补放一堆过期事件。
- `DmcBridge/Plugin.cs`：BepInEx 6 IL2CPP 插件，用 Harmony 挂三个点：
  - `StoryDataParser.GetScenario` → `limbus.story.start`（`story_id`、`lines`）
  - `BattleUnitView.SetPlayVoice` → `limbus.battle.voice`（`voice`、`special`）
  - `ParryingTypoUI.SetParryingTypoData` → `limbus.battle.clash_typo`

  这几个类名、方法名和参数名取自开源汉化 mod LocalizeLimbusCompany 实际在挂的位置。
- **逐句锚点**目前没有现成的挂点：配置项 `story.LineHook` 填 `类型:方法`（用 UnityExplorer 在游戏里找），每调用一次就推一条 `story_line`，序号取 `story.LineIndexArg` 指定的整数参数，不指定就从剧情开始数。默认关闭。
- `ClientHarness/`：模拟 mod 的控制台程序，编译的是同一份 `DmcClient.cs`，不需要游戏。

**编译安装**（需要先装 BepInEx 6 IL2CPP，并启动一次游戏，让 BepInEx 生成 `BepInEx/interop`）：

```powershell
cd mods/limbus-bepinex/DmcBridge
dotnet build -c Release -p:LimbusDir="<边狱巴士安装目录>"
# 也可以先设环境变量：$env:LIMBUS_DIR = "<边狱巴士安装目录>"，再直接 dotnet build -c Release
# 把 bin/Release/DmcBridge.dll 复制到 <游戏目录>\BepInEx\plugins\DmcBridge\
```

然后：

```powershell
dmc live --source external --game limbus --pack 你的边狱巴士包 --ingress
```

自己写规则时，`event_kinds` 填上面这些 `limbus.*` 事件名就行。
