# P3 呈现层（覆盖窗口、文字渲染、音频混音、弹幕排布算法）原理调研

> 调研日期：2026-12-03。所有 Rust Crate 版本/许可与四大弹幕引擎算法细节均通过 GitHub API 查阅源码核实。

---

## 一、Windows 透明、鼠标穿透、置顶、不抢焦点覆盖窗口（Rust 实现）

### 1.1 候选方案对比

| 项目 / 链接 | 许可 | 版本 / 状态 | 实现机制（精确文件与 API） | 对本项目的适用性 |
|---|---|---|---|---|
| **`winit` + `wgpu` + `windows-rs`**<br>https://github.com/rust-windowing/winit<br>https://github.com/gfx-rs/wgpu<br>https://github.com/microsoft/windows-rs | `Apache-2.0` (`winit`)<br>`MIT OR Apache-2.0` (`wgpu`, `windows-rs`) | `winit` 6317★ / `wgpu 30.0` 18700★ / `windows 0.62` 12976★ (2026-12) | 原生 Win32 + DirectComposition 透明合成 + GPU 渲染（详见 1.2） | **★ 首选架构**：零 WebView/GLFW 负担、内存小、完全掌控穿透与合成 Alpha |
| **`egui_overlay`**<br>https://github.com/coderedart/egui_overlay | `MIT` | `v0.9.0` · 218★（2025-01 停滞） | `crates/egui_window_glfw_passthrough/src/lib.rs` 靠 C 库 `glfw-passthrough` 每帧按 `wants_pointer_input()` 切穿透，默认 OpenGL (`three-d`) | **仅作参考，不直接依赖**：锁旧版 `egui 0.29`、带 GLFW C 依赖且停更；本项目覆盖层纯展示无交互（设置放独立窗） |
| **`tauri` / `tao`**<br>https://github.com/tauri-apps/tauri | `Apache-2.0 OR MIT` | `tauri` 113k★ / `tao 0.38` | WebView2 渲染 HTML/CSS | **不推荐**：WebView2 常驻内存 ~100MB+，高频 60–144fps 弹幕过 JS/IPC 开销大 |
| **`hudhook`**<br>https://github.com/veeenu/hudhook | `MIT` | `v0.9.3` · 367★ (2026-11) | `src/inject.rs` + `src/hooks/dx11.rs`/`dx12.rs`：DLL 注入目标进程 Hook `IDXGISwapChain::Present` | **严禁用于官服**：虽可盖独占全屏，但属进程注入，直接触碰 `AntiCheatExpert` / `HoYoKProtect.sys` 红线 |

### 1.2 源码核实的关键坑点与精确解法

1. **`wgpu` DX12 透明窗口黑屏根因与官方正解**：
   - 核查 `gfx-rs/wgpu` `wgpu-hal/src/auxil/dxgi/swapchain.rs`（`surface_capabilities`）：默认 `Dx12SwapchainKind::DxgiFromHwnd` 走 `SurfaceTarget::WndHandle`，硬编码 `opaque_only = true`，只允许 `CompositeAlphaMode::Opaque`（这是社区长期报 DX12 透明变黑的根源）。
   - **正解**（`wgpu-hal/src/dx12/instance.rs`）：初始化 `wgpu::Instance` 时将后端选项设为 **`Dx12BackendOptions { presentation_system: Dx12SwapchainKind::DxgiFromVisual, .. }`**。`wgpu` 内部自动走 `IDXGIFactory2::CreateSwapChainForComposition` + `IDCompositionVisual::SetContent`，直接开放 `CompositeAlphaMode::PreMultiplied` / `PostMultiplied`，清屏 `Color::TRANSPARENT` 即可得到硬件级透明背景。
2. **`winit-win32` 的 `WS_EX_NOACTIVATE` 隐蔽陷阱**：
   - 核查 `rust-windowing/winit` `winit-win32/src/window.rs` 与 `window_state.rs`：
     - `window.set_cursor_hittest(false)` 写入 `WS_EX_TRANSPARENT | WS_EX_LAYERED`（真正鼠标穿透）；
     - `WindowAttributesWindows::with_no_redirection_bitmap(true)` 写入 `WS_EX_NOREDIRECTIONBITMAP`，并跳过旧式 `DwmEnableBlurBehindWindow` 黑客，与 DirectComposition (`DxgiFromVisual`) 完美配套；
     - `with_window_level(WindowLevel::AlwaysOnTop)` 写入 `WS_EX_TOPMOST`；`with_skip_taskbar(true)` 隐藏任务栏项。
     - **陷阱**：`winit-win32` 仅在 `WindowFlags::POPUP` 模式下才自动加 `WS_EX_NOACTIVATE`，普通无边框窗口设 `with_active(false)` 仅首次显示不激活。**必须在创建后拿到 `HWND`，手动通过 `SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW)` 补齐**，彻底杜绝抢焦点与出现在 Alt-Tab 中。
3. **独占全屏 vs 无边框窗口与窗口跟随**：
   - DWM 无法把外部 `WS_EX_TOPMOST` 窗叠在传统 DX9/DX11 **独占全屏（FSE）** 上，要求游戏使用**无边框窗口 / 窗口模式**；现代 DX12 游戏在 Win10/11 下默认翻转模型（Independent Flip），DComp 覆盖层可正常叠加（退化为 Composed Flip，增加约 1 帧合成开销）。
   - 跟随目标游戏窗口应使用 `DwmGetWindowAttribute(game_hwnd, DWMWA_EXTENDED_FRAME_BOUNDS)` 读取可见边框（消除 Win10/11 不可见阴影边偏移），再以 `SetWindowPos(overlay_hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE)` 同步位置。

---

## 二、`wgpu` 文字渲染、设置面板与托盘 Crate 对比

### 2.1 `wgpu` 文字渲染

| 项目 / 链接 | 许可 | 版本 / 状态 | CJK 回退 & Emoji | 动态 Atlas 性能 | 适用性结论 |
|---|---|---|---|---|---|
| **`glyphon` + `cosmic-text`**<br>https://github.com/grovesNL/glyphon<br>https://github.com/pop-os/cosmic-text | `MIT OR Apache-2.0 OR Zlib` / `MIT OR Apache-2.0` | `glyphon 0.12.0` (`wgpu 30.0`, 777★)<br>`cosmic-text 0.19.0` (2200★) | **原生完善**：`cosmic-text/src/font/fallback/windows.rs` 按 Locale 回退雅黑/正黑/Yu Gothic/Malgun Gothic 及 `Segoe UI Emoji` | `glyphon/src/text_atlas.rs` 采用 `etagere::BucketedAtlasAllocator` + `LruCache` + `trim()` 代际驱逐 + 2× 动态 `grow()`；分 R8 掩码与 RGBA8 彩色双图集 | **★ 首选**：开箱支持中日英+颜文字+彩色 Emoji，且动态缓存天然适配大字符集滚动弹幕 |
| **`vello` (`vello_gpu`)**<br>https://github.com/linebender/vello | `MIT OR Apache-2.0` | `vello_gpu 0.4.0` (`wgpu 30.0`, 4557★) | 需配 `parley` 排版，支持矢量字形与真正矢量描边 | 全 GPU Compute Shader 2D 矢量场景 | **远期备选**：引入较重 Compute 管线且 `0.4.x` API 演进快，W2 MVP 偏重 |
| **`wgpu_text`**<br>https://github.com/Blatko1/wgpu-text | `MIT` | `v30.0.1` · 144★ | **无自动 CJK 回退、无 HarfBuzz、无彩色 Emoji**（底层 `ab_glyph`） | `glyph_brush` 缓存 | **不推荐** |
| **`wgpu_glyph`**<br>https://github.com/hecrj/wgpu_glyph | `MIT` | `v0.28.0` · 507★ | 同上；作者已转投 `cosmic-text` | 同上 | **不推荐** |
| **`ab_glyph`**<br>https://github.com/alexheretic/ab-glyph | `Apache-2.0` | `v0.2.32` · 455★ | 单字体 CPU 光栅化 | 无 GPU 图集 | 仅底层库，不直接用于弹幕 |

- **描边实践提示**：`glyphon` 不自带描边，而弹幕叠在游戏亮色画面上必须有黑边保证可读性。MVP 阶段可复用同一 `cosmic_text::Buffer` 先偏移 `±1.5px` 绘制 4 方向黑色阴影 `TextArea` 再画本体（零额外字形光栅化）；表情包 PNG/GIF 用独立 `wgpu` 纹理 Quad 管线与 `glyphon` 同 Pass 渲染。

### 2.2 设置面板与系统托盘

| 项目 / 链接 | 许可 | 版本 / 状态 | 适用性与关键架构建议 |
|---|---|---|---|
| **`egui` (`egui-winit` + `egui-wgpu`)**<br>https://github.com/emilk/egui | `MIT OR Apache-2.0` | `v0.38.0` · 32628★ (2026-12) | **★ 首选**：即时模式极适合 58+ 条规则开关、密度/速度滑条与内容包列表；v0.38 内置 `egui_system_font_provider` 改善系统 CJK 字体加载。**关键**：不要另起 `eframe::run_native`（双事件循环易冲突），直接在覆盖层同一个 `winit` `EventLoop` 中按需创建第二个常规有边框窗口，共享 `wgpu::Device`，关闭设置窗即销毁 Surface 零闲置开销 |
| **`iced`**<br>https://github.com/iced-rs/iced | `MIT` | `v0.15.0-dev` · 32196★ | 排版美观但固定绑定自定义 `winit`/`cosmic-text` fork，与手写 DirectComposition 覆盖窗共管事件循环成本高 |
| **`tray-icon` + `muda`**<br>https://github.com/tauri-apps/tray-icon<br>https://github.com/tauri-apps/muda | `MIT OR Apache-2.0` | `0.28.0` / `0.22.1` (2026-12) | **★ 必选配套**：原生系统托盘与右键菜单，通过 `crossbeam-channel` 与 `winit` 事件循环无缝集成 |

---

## 三、低延迟 Rust 音频 Crate 对比（三路混音 SFX / BGM / Voice）

| 项目 / 链接 | 许可 | 版本 / 状态 | 三路总线 & Ducking | 延迟与解码机制 | 适用性结论 |
|---|---|---|---|---|---|
| **`kira`**<br>https://github.com/tesselode/kira | `MIT OR Apache-2.0` | `v0.12.6` · 1083★ (2026-10) | **一等公民**：`AudioManager::add_sub_track(TrackBuilder)` 建 `sfx` / `bgm` / `voice` 三条子轨；`TrackHandle::set_volume(Decibels, Tween)` 原生实现平滑音量包络与台词触发自动压低 BGM | `cpal 0.18`（`cpal-realtime` 实时音频线程）+ 无锁 `rtrb` 队列 + `triple_buffer` + `symphonia 0.6`；短音效用 `StaticSoundData` 零 I/O 延迟，长音轨用 `StreamingSoundData` | **★ 首选**（`dmc-audio` 直接采用） |
| **`rodio`**<br>https://github.com/RustAudio/rodio | `MIT OR Apache-2.0` | `v0.22.2` · 2534★ (2026-10) | 仅单轨 `Sink` + 扁平 `Mixer`，无子总线与内置 Tween | `cpal` + `symphonia` | 次选（需手写总线与包络） |
| **`cpal`**<br>https://github.com/RustAudio/cpal | `Apache-2.0` | `v0.19.0` · 4043★ (2026-11) | 底层流 I/O（WASAPI/ASIO），无混音器 | 最低延迟 (`realtime` feature) | 已被 `kira` 封装，不必裸写 |
| **`oddio`**<br>https://github.com/Ralith/oddio | `MIT OR Apache-2.0` | `v0.7.4` · 166★（2023-10 停滞） | `Mixer` + `Smoothed` | 无解码器、旧版 `cpal 0.13` | **不推荐**（已 3 年未维护） |
| **`fundsp`**<br>https://github.com/SamiPerttu/fundsp | `MIT OR Apache-2.0` | `v0.23.0` · 1237★ | DSP 合成图 | 需自接流与解码 | 过重，面向音频合成 |
| **`Symphonia`**<br>https://github.com/pdeljanov/Symphonia | **`MPL-2.0`**（文件级弱 Copyleft） | `v0.6.1` · 3503★ (2026-12) | 纯解码器（WAV/MP3/OGG/AAC/Opus/FLAC） | 纯 Rust + SIMD | 已由 `kira` 内置（不修改其源码文件即可安全静态链接） |

- **压低游戏本体声音的额外说明**：`kira` 只能控制插件自身发出的 3 路音频。若需实现 `plan.md` 中“台词/BGM 播放时压低游戏音”，需在 Windows 上通过 `windows-rs` (`Win32_Media_Audio`) 调用 WASAPI `IMMDeviceEnumerator` → `IAudioSessionManager2` → 按游戏 PID 匹配 `IAudioSessionControl2` → 调 `ISimpleAudioVolume::SetMasterVolume`，并注册退出/Panic 守卫恢复游戏原音量。

---

## 四、四大经典弹幕排布算法深度剖析（Q5）

### 4.1 B 站 `DanmakuFlameMaster`（烈焰弹幕使）
- **链接**：https://github.com/bilibili/DanmakuFlameMaster ｜ **许可**：`Apache-2.0`（9604★）
- **核心文件**：`DanmakuFactory.java`、`R2LDanmaku.java`、`DanmakuUtils.java`、`DanmakusRetainer.java`
- **核心规则**：
  1. **等时长速度模型**：以基准宽度 `682px`、基准时长 `3800ms` 随视口缩放并钳位在 `[4000ms, 9000ms]`；单条速度 `v = (W_view + text_w) / duration`（长弹幕更慢退出还是更快？实为**长弹幕滚得更快**以保证总停留时长相同）。
  2. **双临界时刻碰撞公式**（`DanmakuUtils.willHitInDuration`）：不同类型（滚动 vs 固定）不互碰；同为固定弹幕只要时间段重叠即碰撞；同为滚动弹幕 `d1`（前车）与 `d2`（新车）**仅需检验两个时刻**：
     - 时刻 1（`t_now` 新车入场）：检查前车尾部是否已完全脱离右边缘（`d2.left < d1.right`）；
     - 时刻 2（`d1.start + d1.duration` 前车退场）：检查更快的新长弹幕车头是否会在中途追尾前车。
  3. **泳道维持与策略解耦**（`DanmakusRetainer`）：`AlignTopRetainer` 按 `Y` 升序扫描可见弹幕，`AlignBottomRetainer` 按 `Y` 降序从底部堆叠；布局前回调 `Verifier::skipLayout(..., willHit)` 决定满屏时是丢弃还是重叠，并记录 `minRightRow` 兜底。
- **Rust 适配性**：**高**。双时刻追尾判据与 `Verifier` 溢出回调可直接吸收；原 Java 动态链表改用连续数组实现更契合 Rust。

### 4.2 `CommentCoreLibrary` (CCL)
- **链接**：https://github.com/jabbany/CommentCoreLibrary ｜ **许可**：`MIT`（1927★，2026-10 活跃）
- **核心文件**：`src/core/CommentSpaceAllocator.ts`、`src/core/Comment.ts`
- **核心规则**：
  1. **多层溢出池（`_pools: IComment[][]`）**：每层按 `bottom` 二分排序；若当前层放不下（`y + h > _height`），递归升入下一图层 `assign(comment, cindex + 1)` 叠加显示而非硬丢弃。
  2. **碰撞判据（`willCollide`）**：`existing.stime + existing.ttl >= check.stime + check.ttl / 2`——粗糙的“生命过半”启发式近似，无法精确防止超长弹幕后半程追尾。
  3. **固定弹幕（`AnchorCommentSpaceAllocator`）**：居中 `x = (W - w) / 2`，只要 Y 区间相交即判碰撞换槽。
- **Rust 适配性**：**部分借鉴**。舍弃其粗略的半衰期碰撞公式，仅吸收其**多层 Z-layer 溢出池**思想作为高能刷屏可选模式。

### 4.3 `DanmakuFactory`（XML → ASS 离线排布标杆）
- **链接**：https://github.com/hihkm/DanmakuFactory ｜ **许可**：`MIT`（883★，2026-07 活跃）
- **核心文件**：`src/AssFile/AssFile.c`（L2091 起）、`src/Config/Config.h`、`src/Define/DanmakuDef.h`
- **核心规则**：
  1. **一维像素行级双时间戳占用数组**：为滚屏区 `rollResY`（由 `scrollarea` 比例决定，保护底部区域）维护 `R2LToRightTime[y]`（尾部离开右边界时刻）与 `R2LToLeftTime[y]`（头部/尾部离开左边界时刻）；为固定区维护 `fixEndTime[y]`。
  2. **精确双条件 + 块跳跃扫描**：对候选 `y` 检查连续 `h = textHei + lineSpacing` 行：
     - 入场检查：`now < R2LToRightTime[y + cnt]`
     - 退场追尾检查：`now + rollTime * resX / (resX + textLen) < R2LToLeftTime[y + cnt]`
     - 发生冲突时直接跳到 `y = y + cnt` 跨越阻塞块；成功则将占用写入 `y .. y + h`：
       `R2LToRightTime = now + rollTime * textLen / (resX + textLen)`，`R2LToLeftTime = now + rollTime`。
  3. **密度与溢出策略（`density`）**：放不下时，若 `density == -1` 则严格防重叠丢弃；否则调 `findMin` 挑**最早释放**的一行叠加（底部固定传 `mode = 1` 逆序找槽）。
- **Rust 适配性**：**★★★ 最适合作为 `dmc-overlay` 核心数据结构**。按 4px 量化行槽（1080p 仅 270 个槽 ≈ 2KB，全驻 L1 Cache），零每条堆分配，且天然支持**混合字号 + 多行高度的表情包图片**共占连续行槽与 **`display_area` 保护游戏底部对话栏**。

### 4.4 Niconico 系：`niconicomments`（HTML5 官方规格实现）
- **链接**：https://github.com/xpadev-net/niconicomments ｜ **许可**：`MIT`（120★，2026-12 活跃）
- **核心文件**：`src/definition/initConfig.ts`、`src/utils/comment.ts`、`src/comments/HTML5Comment.ts`
- **核心规则**：
  1. **逻辑舞台与 11 行经典密度**：HTML5 16:9 逻辑尺寸 `683×384`（4:3 为 `512×384`），映射到 `1920×1080`；标准字号 `big=39 / medium=27 / small=18`，多行自动缩放（`lineBreakCount: 3/5/7`，`doubleResized.medium = 11.3` 行，贴近传统约 11 行视觉密度）。
  2. **`vpos`（厘秒 = 10ms）与速度**：默认停留 `300 cs = 3.0s`，流动弹幕 `naka` 含 `100 cs` 预入场，总行程 `4.0s`；速度 `(drawRange + width * 0.95) / (long + 100)`。
  3. **两个独特细节**：
     - 顶/底固定弹幕（`ue` / `shita`）在占用时间末尾留 **20 cs（0.2s）碰撞宽限期**，让连续顶部吐槽更紧凑；
     - 满屏放不下时**随机分配 Y 坐标**（`random() * (H - h)`），保留高能时刻“弹幕幕布”氛围。
- **Rust 适配性**：**部分借鉴**。离散 `vpos` 时间桶不适合实时动态触发，但 **0.2s 固定弹幕尾宽限**、**多行缩字** 与 **高能随机 Y 幕布预设** 极有实用价值。

### 4.5 综合排布设计建议（供 `dmc-overlay` 采用）
- **核心数据结构**：`DanmakuFactory` 风格 4px 量化行双时间戳数组（滚动区 + 顶固定区 + 底固定区），文本与表情包统一按 `(width, height)` 占连续槽位。
- **速度可配**：支持**等速模式**（借鉴卫戍协议 MOD，`duration = (W + width) / speed`，长句不易闪过，默认推荐用于游戏吐槽）与**等时长模式**（借鉴 DFM / DanmakuFactory，适合高密视频弹幕回放）。
- **溢出策略可配**：严格防重叠丢弃（`density = strict`）/ 最早释放行叠加（`DanmakuFactory findMin`）/ 弹幕幕布（`Niconico` 随机 Y 或 `CCL` 分层）。
- **投放区可配**：默认顶部 45% 安全区（避开五款游戏底部的剧情对话框与战斗技能栏），另支持全屏、侧栏直播流与锚点气泡模式。
