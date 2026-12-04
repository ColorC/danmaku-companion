pub mod console_win;
pub mod import_fixed;
pub mod live;
pub mod pack_cli;
pub mod pack_meta;
pub mod sample_gen;
pub mod video_mode;
pub mod web_sync;

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use crossbeam_channel::Receiver;
use dmc_audio::AudioEngine;
use dmc_core::event::load_event_jsonl_file;
use dmc_core::{ContentPack, ResolvedAction, ScheduledAction, TriggerEngine};
use dmc_overlay::{
    run_overlay_loop, DanmakuMeta, FollowTarget, OverlayCommand, OverlayConfig, OverlayEvent,
    OverlayHandle, OverlaySettings, ScreenRect,
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::pack_meta::FixedMetaIndex;

#[derive(Parser)]
#[command(
    name = "dmc",
    version,
    about = "danmaku-companion (弹幕伴玩) — 事件驱动透明覆盖弹幕/贴图/音频引擎"
)]
struct Cli {
    /// 覆盖本地源与内容包存储目录（默认 %LOCALAPPDATA%\\danmaku-companion 或环境变量 DMC_DATA_DIR）
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// 启用/附着 Windows 控制台窗口以查看实时日志（默认 GUI 子系统不弹黑框）
    #[arg(long, global = true)]
    console: bool,

    /// 将运行日志同时写入指定文件（无控制台窗口模式排障用）
    #[arg(long, global = true)]
    log_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 按时间戳回放 JSONL 事件脚本，触发内容包中的弹幕、图片和三路音频
    Replay {
        /// 事件脚本路径（.jsonl）
        script: PathBuf,
        /// 内容包目录路径（包含 manifest.json）
        #[arg(long)]
        pack: PathBuf,
        /// 可选外部命名实体梗池 JSON（可重复传多个，覆盖/补充内容包内置示例池）
        #[arg(long = "pools")]
        pools: Vec<PathBuf>,
        /// 跟随标题包含指定关键字的目标窗口
        #[arg(long)]
        follow_title: Option<String>,
        /// 跟随指定 Win32 HWND（支持十进制或 0x 十六进制）
        #[arg(long)]
        follow_hwnd: Option<String>,
        /// 指定固定屏幕区域 x,y,w,h（例如 100,100,1280,720）
        #[arg(long)]
        rect: Option<String>,
        /// 回放倍率（默认 1.0）
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// 最后一个动作发出后额外停留秒数，随后自动退出（默认 4.5）
        #[arg(long, default_value_t = 4.5)]
        linger: f64,
        /// 同时打开独立设置面板窗口
        #[arg(long)]
        settings: bool,
        /// 静音/禁用音频输出
        #[arg(long)]
        no_audio: bool,
        /// 弹幕密度倍率（0.1..=1.0）
        #[arg(long)]
        density: Option<f32>,
        /// 手动覆盖同屏最大弹幕条数（不传则随窗口大小自适应）
        #[arg(long)]
        max_visible: Option<usize>,
        /// 禁用相同/近似弹幕自动合并（×N）
        #[arg(long)]
        no_merge: bool,
        /// 仅跑状态与扳机引擎并打印命中动作，不创建 GUI 窗口
        #[arg(long)]
        dry_run: bool,
        /// 覆盖窗就绪后将 HWND 与样式信息写成 JSON 到该路径（用于实测核验）
        #[arg(long)]
        ready_file: Option<PathBuf>,
        /// 在回放到指定秒数时直接从 GPU 交换链导出一帧含完整透明通道的 RGBA PNG
        #[arg(long)]
        dump_frame: Option<PathBuf>,
        /// 触发 `--dump-frame` 的模拟时间秒数（默认 2.0）
        #[arg(long, default_value_t = 2.0)]
        dump_at: f64,
    },
    /// 校验并检查内容包清单、规则、固定弹幕轨、台词轨与素材完整性
    InspectPack {
        /// 内容包目录路径
        pack: PathBuf,
    },
    /// 为示例内容包重新生成自制无版权占位贴图与合成音频素材
    GenSampleAssets {
        /// 目标内容包目录
        pack: PathBuf,
    },
    /// 管理无服务器内容源（add/list/update/remove/known/known-update/mirror）
    Source {
        #[command(subcommand)]
        action: pack_cli::SourceCommand,
    },
    /// 搜索、安装、卸载、认领与离线生成发布内容包（search/install/remove/list/claim/publish/import-fixed）
    Pack {
        #[command(subcommand)]
        action: pack_cli::PackCommand,
    },
    /// 视频模式：通过 mpv JSON IPC 读取播放进度，结合离线对齐锚点表同步播放合并弹幕与台词配音
    Video {
        /// 内容包目录路径（包含 manifest.json、fixed_danmaku.jsonl 及可选 voice.jsonl）
        #[arg(long)]
        pack: PathBuf,
        /// 离线「视频时间 -> 台词锚点」JSONL 文件（W4 dmc-align align 输出）
        #[arg(long)]
        anchors: PathBuf,
        /// mpv Windows 命名管道路径（启动 mpv 时传 --input-ipc-server=\\.\pipe\dmc-mpv）
        #[arg(long, default_value = r"\\.\pipe\dmc-mpv")]
        mpv_pipe: String,
        /// 跟随标题包含指定关键字的播放器窗口
        #[arg(long)]
        follow_title: Option<String>,
        /// 跟随指定 Win32 HWND（支持十进制或 0x 十六进制）
        #[arg(long)]
        follow_hwnd: Option<String>,
        /// 指定固定屏幕区域 x,y,w,h
        #[arg(long)]
        rect: Option<String>,
        /// 覆盖内容包 manifest 中的游戏标识（可选）
        #[arg(long)]
        game: Option<String>,
        /// 同时打开独立设置面板窗口
        #[arg(long)]
        settings: bool,
        /// 静音/禁用音频输出
        #[arg(long)]
        no_audio: bool,
        /// 禁用台词配音轨（仅放弹幕）
        #[arg(long)]
        no_voice: bool,
        /// 禁用固定弹幕轨（仅放配音）
        #[arg(long)]
        no_danmaku: bool,
        /// 弹幕密度倍率（0.1..=1.0）
        #[arg(long)]
        density: Option<f32>,
        /// 手动覆盖同屏最大弹幕条数（不传则随窗口大小自适应）
        #[arg(long)]
        max_visible: Option<usize>,
        /// 禁用相同/近似弹幕自动合并（×N）
        #[arg(long)]
        no_merge: bool,
        /// 真实运行满指定秒数后自动退出（用于自动化录制验证）
        #[arg(long)]
        stop_after: Option<f64>,
        /// 覆盖窗就绪后写出 HWND 与样式信息 JSON
        #[arg(long)]
        ready_file: Option<PathBuf>,
        /// 记录每个命中锚点与派发弹幕/配音动作的 JSONL 日志
        #[arg(long)]
        event_log: Option<PathBuf>,
        /// 离线模拟视频时间区间 START,END（秒），不连接 mpv 也不创建 GUI 窗口
        #[arg(long)]
        dry_run_range: Option<String>,
    },
    /// 网页弹幕同步服务：给浏览器扩展/油猴脚本提供「其他来源视频的剧情弹幕 → 当前 B 站视频时间轴」（只监听 127.0.0.1）
    WebSync {
        /// 数据目录或文件（可重复）：递归加载 `*.anchors.jsonl` 对齐表、`*fixed_danmaku.jsonl` 剧情弹幕轨与 `BV号/info.json`
        #[arg(long = "data", required = true)]
        data: Vec<PathBuf>,
        /// 监听端口（只绑定 127.0.0.1）
        #[arg(long, default_value_t = web_sync::DEFAULT_PORT)]
        port: u16,
        /// 来源显示名，格式 `BV号=名字`（可重复；默认读 `BV号/info.json` 里的 UP 主名）
        #[arg(long = "label")]
        labels: Vec<String>,
    },
    /// 游戏内实时伴玩：支持 standalone（WGC 区域抓帧 + PP-OCR）或 maa（MaaFramework 插件管道零二次截图/OCR）
    Live(Box<LiveCliArgs>),
}

#[derive(clap::Args)]
struct LiveCliArgs {
    /// 信号源模式：standalone（独立截图+OCR）、maa（吃 MaaFramework 插件信号，不启动截图与 OCR）或 external（只用自定义扳机：--ingress / --memory-config）
    #[arg(long, value_enum, default_value_t = live::LiveSourceMode::Standalone)]
    source: live::LiveSourceMode,
    /// 游戏标识（默认按 preset 或内容包 manifest 推断，如 arknights / endfield / starrail / limbus）
    #[arg(long)]
    game: Option<String>,
    /// 游戏区域预设名（如 arknights-story / arknights-battle / arknights / endfield-maa / endfield-battle / starrail-currency-wars / limbus-story）
    #[arg(long)]
    preset: Option<String>,
    /// 可选外部区域预设 JSON 文件（覆盖或扩充内置 config/game_presets.json）
    #[arg(long)]
    presets_file: Option<PathBuf>,
    /// 列出全部可用游戏区域预设并退出
    #[arg(long)]
    list_presets: bool,
    /// 内容包目录路径（可重复传多个，同时加载剧情包 + 公式化规则包 + 趣味音效包）
    #[arg(long = "pack")]
    packs: Vec<PathBuf>,
    /// 可选外部命名实体梗池 JSON（可重复传多个，覆盖/补充内容包内置示例池）
    #[arg(long = "pools")]
    pools: Vec<PathBuf>,
    /// 可选实体词表 JSON（用于运行时识别选中干员名与关卡号，默认自动查找 data/entity_pools/）
    #[arg(long)]
    entity_catalog: Option<PathBuf>,
    /// 剧情台词索引文件（story_index.jsonl），启用在线流式台词对齐
    #[arg(long)]
    story_index: Option<PathBuf>,
    /// 可选：将在线流式对齐限定到单个 story_id（如 level_st_14-01）
    #[arg(long)]
    story_id: Option<String>,
    /// PP-OCRv5 模型目录（仅 standalone 模式使用；maa 模式绝不加载）
    #[arg(long, default_value = "models/ppocrv5")]
    model_dir: PathBuf,
    /// ONNX Runtime CPU 推理线程数（默认 4）
    #[arg(long, default_value_t = 4)]
    threads: usize,
    /// 请求 DirectML EP（需 dmc-ocr 启用 directml feature）
    #[arg(long)]
    directml: bool,
    /// 覆盖预设抓帧最小间隔（毫秒）
    #[arg(long)]
    interval_ms: Option<u64>,
    /// 手动指定/覆盖 ROI（可重复，格式 `[name=][px:|norm:]x,y,w,h`）
    #[arg(long = "roi")]
    rois: Vec<String>,
    /// 禁用 WGC 脏区短路（调试对比用）
    #[arg(long)]
    disable_dirty_check: bool,
    /// MAA 插件事件命名管道路径（maa 模式）
    #[arg(long, default_value = dmc_maa_plugin::DEFAULT_PIPE_NAME)]
    pipe: String,
    /// MAA 插件共享内存帧环名称（maa 模式）
    #[arg(long, default_value = dmc_maa_plugin::DEFAULT_SHM_NAME)]
    shm: String,
    /// 目标游戏窗口 HWND（十进制或 0x 十六进制）
    #[arg(long)]
    window_hwnd: Option<String>,
    /// 目标游戏窗口标题关键字
    #[arg(long)]
    window_title: Option<String>,
    /// 目标游戏进程名（如 MuMuNxDevice.exe / Arknights.exe / Endfield.exe）
    #[arg(long)]
    window_process: Option<String>,
    /// 覆盖层跟随指定进程名（可与抓帧窗口独立设置）
    #[arg(long)]
    follow_process: Option<String>,
    /// 覆盖层跟随指定标题关键字窗口
    #[arg(long)]
    follow_title: Option<String>,
    /// 覆盖层跟随指定 HWND
    #[arg(long)]
    follow_hwnd: Option<String>,
    /// 覆盖层固定区域 x,y,w,h
    #[arg(long)]
    rect: Option<String>,
    /// 同时打开独立设置面板窗口
    #[arg(long)]
    settings: bool,
    /// 静音/禁用音频输出
    #[arg(long)]
    no_audio: bool,
    /// 禁用台词配音轨
    #[arg(long)]
    no_voice: bool,
    /// 禁用固定弹幕轨
    #[arg(long)]
    no_danmaku: bool,
    /// 弹幕密度倍率（0.1..=1.0）
    #[arg(long)]
    density: Option<f32>,
    /// 手动覆盖同屏最大弹幕条数
    #[arg(long)]
    max_visible: Option<usize>,
    /// 禁用相同/近似弹幕自动合并（×N）
    #[arg(long)]
    no_merge: bool,
    /// 运行满指定秒数后自动退出（实测录制与自动化验收用）
    #[arg(long)]
    stop_after: Option<f64>,
    /// 覆盖窗就绪后写出 HWND 与样式信息 JSON
    #[arg(long)]
    ready_file: Option<PathBuf>,
    /// 记录实时信号、在线对齐锚点、命中规则与动作延迟的 JSONL 日志
    #[arg(long)]
    event_log: Option<PathBuf>,
    /// 退出时写出包含 CPU/内存/OCR调用次数/MAA计数/端到端延迟的汇总指标 JSON
    #[arg(long)]
    metrics_file: Option<PathBuf>,
    /// 仅跑信号源 + 对齐 + 扳机引擎并打印输出，不创建 GUI 覆盖窗口
    #[arg(long)]
    dry_run: bool,
    /// 打开本机事件入口：mod / 脚本连 TCP 一行推一个 JSON 事件（只接受 127.0.0.1；不写地址时用 127.0.0.1:47811，端口写 0 表示随机）
    #[arg(long, num_args = 0..=1, default_missing_value = dmc_custom_signal::ingress::DEFAULT_INGRESS_ADDR)]
    ingress: Option<String>,
    /// 只读内存扳机配置 JSON（可重复，每个文件一个进程；只用 ReadProcessMemory，不注入不写内存）
    #[arg(long = "memory-config")]
    memory_configs: Vec<PathBuf>,
}

struct QueuedAction {
    action: ScheduledAction,
    seq: u64,
}

impl PartialEq for QueuedAction {
    fn eq(&self, other: &Self) -> bool {
        self.action.fire_at.to_bits() == other.action.fire_at.to_bits() && self.seq == other.seq
    }
}
impl Eq for QueuedAction {}

impl PartialOrd for QueuedAction {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueuedAction {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap by fire_at, then higher priority, then FIFO seq
        other
            .action
            .fire_at
            .total_cmp(&self.action.fire_at)
            .then_with(|| self.action.priority.cmp(&other.action.priority))
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

fn init_logging(log_file: Option<&PathBuf>) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if let Some(path) = log_file {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(file) = OpenOptions::new().create(true).write(true).truncate(true).open(path) {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(Mutex::new(file))
                .try_init();
            return;
        }
    }
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

/// Shared entrypoint for `dmc.exe` (Windows GUI subsystem) and `dmc-console.exe` (CUI subsystem).
pub fn run_app(force_console_binary: bool) {
    console_win::init_console_if_requested(force_console_binary);

    let cli = Cli::parse();
    init_logging(cli.log_file.as_ref());

    if cli.console && !force_console_binary {
        info!("console attached via --console");
    }

    let data_dir = cli.data_dir;
    let res = match cli.command {
        Commands::Replay {
            script,
            pack,
            pools,
            follow_title,
            follow_hwnd,
            rect,
            speed,
            linger,
            settings,
            no_audio,
            density,
            max_visible,
            no_merge,
            dry_run,
            ready_file,
            dump_frame,
            dump_at,
        } => cmd_replay(ReplayArgs {
            script,
            pack,
            pools,
            follow_title,
            follow_hwnd,
            rect,
            speed,
            linger,
            settings,
            no_audio,
            density,
            max_visible,
            no_merge,
            dry_run,
            ready_file,
            dump_frame,
            dump_at,
        }),
        Commands::InspectPack { pack } => cmd_inspect_pack(pack),
        Commands::WebSync { data, port, labels } => {
            web_sync::run_web_sync(web_sync::WebSyncArgs { data, port, labels })
        }
        Commands::GenSampleAssets { pack } => sample_gen::generate_sample_assets(&pack),
        Commands::Source { action } => pack_cli::handle_source(action, data_dir),
        Commands::Pack { action } => pack_cli::handle_pack(action, data_dir),
        Commands::Video {
            pack,
            anchors,
            mpv_pipe,
            follow_title,
            follow_hwnd,
            rect,
            game,
            settings,
            no_audio,
            no_voice,
            no_danmaku,
            density,
            max_visible,
            no_merge,
            stop_after,
            ready_file,
            event_log,
            dry_run_range,
        } => {
            let follow = parse_follow_target(follow_hwnd, follow_title, rect);
            let parsed_range = match dry_run_range {
                Some(ref raw) => Some(parse_time_range(raw)),
                None => None,
            };
            match (follow, parsed_range) {
                (Ok(follow), Some(Ok(r))) => video_mode::run_video_mode(video_mode::VideoModeArgs {
                    pack,
                    anchors,
                    mpv_pipe,
                    follow,
                    game_override: game,
                    settings,
                    no_audio,
                    no_voice,
                    no_danmaku,
                    density,
                    max_visible,
                    no_merge,
                    stop_after_secs: stop_after,
                    ready_file,
                    event_log,
                    dry_run_range: Some(r),
                }),
                (Ok(follow), None) => video_mode::run_video_mode(video_mode::VideoModeArgs {
                    pack,
                    anchors,
                    mpv_pipe,
                    follow,
                    game_override: game,
                    settings,
                    no_audio,
                    no_voice,
                    no_danmaku,
                    density,
                    max_visible,
                    no_merge,
                    stop_after_secs: stop_after,
                    ready_file,
                    event_log,
                    dry_run_range: None,
                }),
                (Err(e), _) => Err(e),
                (_, Some(Err(e))) => Err(e),
            }
        }
        Commands::Live(la) => (|| -> Result<(), String> {
            let la = *la;
            let parsed_win_hwnd = match la.window_hwnd {
                Some(h) => Some(parse_hwnd_str(&h)?),
                None => None,
            };
            let follow_override = if la.follow_hwnd.is_some()
                || la.follow_process.is_some()
                || la.follow_title.is_some()
                || la.rect.is_some()
            {
                Some(parse_follow_target_ext(
                    la.follow_hwnd,
                    la.follow_process,
                    la.follow_title,
                    la.rect,
                )?)
            } else {
                None
            };
            live::run_live_mode(live::LiveModeArgs {
                source: la.source,
                game: la.game,
                preset: la.preset,
                presets_file: la.presets_file,
                list_presets: la.list_presets,
                packs: la.packs,
                pools: la.pools,
                entity_catalog: la.entity_catalog,
                story_index: la.story_index,
                story_id: la.story_id,
                model_dir: la.model_dir,
                threads: la.threads,
                directml: la.directml,
                interval_ms: la.interval_ms,
                rois: la.rois,
                disable_dirty_check: la.disable_dirty_check,
                pipe: la.pipe,
                shm: la.shm,
                window_hwnd: parsed_win_hwnd,
                window_title: la.window_title,
                window_process: la.window_process,
                follow_override,
                settings: la.settings,
                no_audio: la.no_audio,
                no_voice: la.no_voice,
                no_danmaku: la.no_danmaku,
                density: la.density,
                max_visible: la.max_visible,
                no_merge: la.no_merge,
                stop_after_secs: la.stop_after,
                ready_file: la.ready_file,
                event_log: la.event_log,
                metrics_file: la.metrics_file,
                dry_run: la.dry_run,
                ingress: la.ingress,
                memory_configs: la.memory_configs,
            })
        })(),
    };

    if let Err(err) = res {
        error!("{err}");
        std::process::exit(1);
    }
}

struct ReplayArgs {
    script: PathBuf,
    pack: PathBuf,
    pools: Vec<PathBuf>,
    follow_title: Option<String>,
    follow_hwnd: Option<String>,
    rect: Option<String>,
    speed: f64,
    linger: f64,
    settings: bool,
    no_audio: bool,
    density: Option<f32>,
    max_visible: Option<usize>,
    no_merge: bool,
    dry_run: bool,
    ready_file: Option<PathBuf>,
    dump_frame: Option<PathBuf>,
    dump_at: f64,
}

fn cmd_inspect_pack(pack_dir: PathBuf) -> Result<(), String> {
    let pack = ContentPack::load_dir(&pack_dir).map_err(|e| e.to_string())?;
    pack.validate_assets().map_err(|e| e.to_string())?;
    println!(
        "内容包校验通过: {} ({} v{}) [game={}]",
        pack.manifest.name, pack.manifest.id, pack.manifest.version, pack.manifest.game
    );
    println!("  公式化规则: {} 条", pack.rules.len());
    println!("  固定弹幕轨: {} 条", pack.fixed_danmaku.len());
    println!("  台词配音轨: {} 条", pack.voice_lines.len());
    if !pack.named_pools.is_empty() {
        println!("  内置实体池: {} 个", pack.named_pools.total_pools());
    }
    Ok(())
}

fn cmd_replay(args: ReplayArgs) -> Result<(), String> {
    let pack = ContentPack::load_dir(&args.pack).map_err(|e| e.to_string())?;
    pack.validate_assets().map_err(|e| e.to_string())?;
    let events = load_event_jsonl_file(&args.script).map_err(|e| e.to_string())?;

    info!(
        "loaded pack '{}' ({} rules, {} fixed danmaku, {} voice lines) and {} replay events",
        pack.manifest.name,
        pack.rules.len(),
        pack.fixed_danmaku.len(),
        pack.voice_lines.len(),
        events.len()
    );

    if args.dry_run {
        let mut engine = TriggerEngine::new();
        engine.load_pack(&pack);
        for pool_path in &args.pools {
            engine
                .load_named_pools_file(pool_path)
                .map_err(|e| format!("failed to load named pools '{}': {e}", pool_path.display()))?;
        }
        // Evaluate all events causally so CancelPending truncates earlier delayed actions with fire_at > cancel.t.
        let mut per_event_actions: Vec<Vec<ScheduledAction>> = Vec::with_capacity(events.len());
        let mut cancelled_total = 0usize;
        for ev in &events {
            let raw_actions = engine.process(ev);
            let mut kept_for_ev = Vec::new();
            for act in raw_actions {
                if let ResolvedAction::CancelPending(ref cancel) = act.action {
                    let cutoff = act.fire_at;
                    for prev_list in &mut per_event_actions {
                        let before = prev_list.len();
                        prev_list.retain(|pending| {
                            pending.fire_at <= cutoff + 1e-9
                                || (!cancel.rule_ids.is_empty()
                                    && !cancel.rule_ids.contains(&pending.rule_id))
                        });
                        cancelled_total += before.saturating_sub(prev_list.len());
                    }
                    if !cancel.clear_on_screen {
                        continue;
                    }
                }
                kept_for_ev.push(act);
            }
            per_event_actions.push(kept_for_ev);
        }

        let mut total_actions = 0usize;
        for (ev, actions) in events.iter().zip(per_event_actions.into_iter()) {
            println!(
                "[t={:6.2}s] EVENT {}/{} -> {} action(s)",
                ev.t,
                ev.game,
                ev.kind,
                actions.len()
            );
            for a in actions {
                total_actions += 1;
                match &a.action {
                    ResolvedAction::Danmaku(d) => println!(
                        "   +@{:6.2}s [{}] DANMAKU({:?}) \"{}\"",
                        a.fire_at, a.rule_id, d.mode, d.text
                    ),
                    ResolvedAction::Image(img) => println!(
                        "   +@{:6.2}s [{}] IMAGE({:?}) {}",
                        a.fire_at, a.rule_id, img.placement, img.asset
                    ),
                    ResolvedAction::Audio(aud) => println!(
                        "   +@{:6.2}s [{}] AUDIO({:?}) {}",
                        a.fire_at, a.rule_id, aud.track, aud.asset
                    ),
                    ResolvedAction::CancelPending(c) if c.clear_on_screen => {
                        println!("   +@{:6.2}s [{}] CLEAR_SCREEN", a.fire_at, a.rule_id)
                    }
                    ResolvedAction::CancelPending(_) => {}
                }
            }
        }
        println!(
            "dry-run 完成：共处理 {} 条事件，产出 {} 个动作（截断延迟尾段 {} 条）。",
            events.len(),
            total_actions,
            cancelled_total
        );
        return Ok(());
    }

    let follow = parse_follow_target(args.follow_hwnd, args.follow_title, args.rect)?;
    let speed = args.speed.max(0.05);
    let linger = args.linger.max(0.2);

    let mut engine = TriggerEngine::new();
    engine.load_pack(&pack);
    for pool_path in &args.pools {
        engine
            .load_named_pools_file(pool_path)
            .map_err(|e| format!("failed to load named pools '{}': {e}", pool_path.display()))?;
    }
    let initial_rules = engine.rule_statuses();

    let mut initial_settings = OverlaySettings::default();
    initial_settings.audio_muted = args.no_audio;
    initial_settings.rules = initial_rules;
    if let Some(d) = args.density {
        initial_settings.layout.density = d.clamp(0.1, 1.0);
    }
    if let Some(cap) = args.max_visible {
        initial_settings.layout.max_visible_override = Some(cap.clamp(1, 200));
    }
    if args.no_merge {
        initial_settings.layout.merge_duplicates = false;
    }

    let config = OverlayConfig {
        follow,
        open_settings_on_start: args.settings,
        initial_settings,
    };

    let no_audio = args.no_audio;
    let ready_file = args.ready_file;
    let dump_frame = args.dump_frame;
    let dump_at = args.dump_at;

    run_overlay_loop(config, move |handle, ev_rx| {
        thread::spawn(move || {
            run_replay_driver(
                events,
                pack,
                engine,
                handle,
                ev_rx,
                speed,
                linger,
                no_audio,
                ready_file,
                dump_frame,
                dump_at,
            );
        });
    })
}

#[allow(clippy::too_many_arguments)]
fn run_replay_driver(
    events: Vec<dmc_core::Event>,
    pack: ContentPack,
    mut engine: TriggerEngine,
    overlay: OverlayHandle,
    ev_rx: Receiver<OverlayEvent>,
    speed: f64,
    linger: f64,
    no_audio: bool,
    ready_file: Option<PathBuf>,
    mut dump_frame: Option<PathBuf>,
    dump_at: f64,
) {
    // Wait briefly for the overlay window to finish initialization before starting clock.
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < wait_deadline {
        match ev_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(OverlayEvent::Ready {
                overlay_hwnd,
                settings_hwnd,
                ex_style,
            }) => {
                if let Some(path) = &ready_file {
                    let payload = serde_json::json!({
                        "overlay_hwnd": overlay_hwnd,
                        "overlay_hwnd_hex": format!("0x{overlay_hwnd:X}"),
                        "settings_hwnd": settings_hwnd,
                        "ex_style": ex_style,
                        "ex_style_hex": format!("0x{ex_style:08X}"),
                        "click_through_and_noactivate": dmc_overlay::win32::has_required_overlay_styles(ex_style),
                    });
                    if let Err(err) = std::fs::write(path, payload.to_string()) {
                        warn!("failed to write ready_file '{}': {err}", path.display());
                    }
                }
                break;
            }
            Ok(_) => {}
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
        }
    }

    let mut audio = if no_audio {
        AudioEngine::disabled()
    } else {
        AudioEngine::new()
    };

    let mut fixed_meta = FixedMetaIndex::load_from_pack(&pack);
    let start = Instant::now();
    let mut next_event_idx = 0usize;
    let mut pending_actions: BinaryHeap<QueuedAction> = BinaryHeap::new();
    let mut seq = 0u64;
    let mut last_activity_sim_t = 0.0f64;

    loop {
        // Drain UI events from settings window (rule toggles, mute toggle).
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                OverlayEvent::RuleToggled { rule_id, enabled } => {
                    info!("settings UI toggled rule '{rule_id}' -> {enabled}");
                    engine.set_rule_enabled(&rule_id, enabled);
                }
                OverlayEvent::AudioMuteChanged(muted) => {
                    audio.set_muted(muted);
                }
                OverlayEvent::SettingsChanged(_) | OverlayEvent::Ready { .. } => {}
            }
        }

        let sim_now = start.elapsed().as_secs_f64() * speed;

        if dump_frame.is_some() && sim_now >= dump_at {
            if let Some(path) = dump_frame.take() {
                let _ = overlay.send(OverlayCommand::DumpFrame(path));
            }
        }

        // 1. Feed due events into TriggerEngine.
        while next_event_idx < events.len() && events[next_event_idx].t <= sim_now {
            let ev = &events[next_event_idx];
            last_activity_sim_t = last_activity_sim_t.max(ev.t);
            let actions = engine.process(ev);
            info!(
                "[t={:.2}s] event {}/{} -> {} action(s)",
                ev.t,
                ev.game,
                ev.kind,
                actions.len()
            );
            for act in actions {
                if let ResolvedAction::CancelPending(ref cancel) = act.action {
                    if act.delay_secs <= 0.001 {
                        let cutoff = act.fire_at;
                        pending_actions.retain(|q| {
                            q.action.fire_at <= cutoff + 1e-9
                                || (!cancel.rule_ids.is_empty()
                                    && !cancel.rule_ids.contains(&q.action.rule_id))
                        });
                        if cancel.clear_on_screen {
                            let _ = overlay.send(OverlayCommand::ClearAll);
                        }
                        continue;
                    }
                }
                seq += 1;
                pending_actions.push(QueuedAction { action: act, seq });
            }
            next_event_idx += 1;
        }

        // 2. Dispatch due scheduled actions to overlay & audio.
        while let Some(top) = pending_actions.peek() {
            if top.action.fire_at > sim_now {
                break;
            }
            let queued = pending_actions.pop().unwrap();
            last_activity_sim_t = last_activity_sim_t.max(queued.action.fire_at);
            match queued.action.action {
                ResolvedAction::Danmaku(d) => {
                    let heat = fixed_meta.take_for_rule(&queued.action.rule_id, &d.text);
                    let meta = DanmakuMeta {
                        merged_count: heat.merged_count,
                        weight: heat.weight,
                        priority: queued.action.priority,
                        max_delay_secs: None,
                        anchor_id: Some(queued.action.rule_id),
                    };
                    if overlay
                        .send(OverlayCommand::SpawnDanmakuWithMeta { action: d, meta })
                        .is_err()
                    {
                        return;
                    }
                }
                ResolvedAction::Image(img) => match pack.resolve_asset(&img.asset) {
                    Ok(resolved_path) => {
                        if overlay
                            .send(OverlayCommand::SpawnImage {
                                action: img,
                                resolved_path,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(err) => warn!("invalid image asset '{}': {err}", img.asset),
                },
                ResolvedAction::Audio(aud) => match pack.resolve_asset(&aud.asset) {
                    Ok(resolved_path) => {
                        if let Err(err) = audio.play_action(&aud, &resolved_path) {
                            warn!("audio play failed for '{}': {err}", aud.asset);
                        }
                    }
                    Err(err) => warn!("invalid audio asset '{}': {err}", aud.asset),
                },
                ResolvedAction::CancelPending(cancel) => {
                    pending_actions.retain(|q| {
                        q.action.fire_at <= sim_now + 1e-9
                            || (!cancel.rule_ids.is_empty()
                                && !cancel.rule_ids.contains(&q.action.rule_id))
                    });
                    if cancel.clear_on_screen {
                        let _ = overlay.send(OverlayCommand::ClearAll);
                    }
                }
            }
        }

        audio.tick();

        // 3. Check termination: all events & delayed actions dispatched + linger elapsed.
        if next_event_idx >= events.len() && pending_actions.is_empty() {
            let real_end_wait = (last_activity_sim_t / speed) + linger;
            if start.elapsed().as_secs_f64() >= real_end_wait {
                info!(
                    "replay finished after {:.2}s linger; shutting down overlay",
                    linger
                );
                audio.stop_all();
                let _ = overlay.send(OverlayCommand::Shutdown);
                return;
            }
        }

        // Sleep cleanly until next wakeup (capped at 50ms to stay responsive to settings UI & audio.tick).
        let mut next_sim_wake = f64::INFINITY;
        if next_event_idx < events.len() {
            next_sim_wake = next_sim_wake.min(events[next_event_idx].t);
        }
        if let Some(top) = pending_actions.peek() {
            next_sim_wake = next_sim_wake.min(top.action.fire_at);
        }
        let sleep_dur = if next_sim_wake.is_finite() {
            let delta_real = ((next_sim_wake - sim_now) / speed).max(0.005);
            Duration::from_secs_f64(delta_real.min(0.05))
        } else {
            Duration::from_millis(50)
        };
        thread::sleep(sleep_dur);
    }
}

fn parse_hwnd_str(h: &str) -> Result<isize, String> {
    let trimmed = h.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        isize::from_str_radix(hex, 16)
    } else {
        trimmed.parse::<isize>()
    }
    .map_err(|_| format!("invalid HWND value '{h}'"))
}

fn parse_follow_target(
    hwnd_str: Option<String>,
    title: Option<String>,
    rect: Option<String>,
) -> Result<FollowTarget, String> {
    parse_follow_target_ext(hwnd_str, None, title, rect)
}

fn parse_follow_target_ext(
    hwnd_str: Option<String>,
    process: Option<String>,
    title: Option<String>,
    rect: Option<String>,
) -> Result<FollowTarget, String> {
    if let Some(h) = hwnd_str {
        return Ok(FollowTarget::Hwnd(parse_hwnd_str(&h)?));
    }
    if let Some(p) = process {
        return Ok(FollowTarget::ProcessName(p));
    }
    if let Some(t) = title {
        return Ok(FollowTarget::TitleSubstring(t));
    }
    if let Some(r) = rect {
        let parts: Vec<&str> = r.split(',').collect();
        if parts.len() != 4 {
            return Err(format!("invalid --rect '{r}', expected x,y,w,h"));
        }
        let x: i32 = parts[0]
            .trim()
            .parse()
            .map_err(|_| format!("bad rect x in '{r}'"))?;
        let y: i32 = parts[1]
            .trim()
            .parse()
            .map_err(|_| format!("bad rect y in '{r}'"))?;
        let width: u32 = parts[2]
            .trim()
            .parse()
            .map_err(|_| format!("bad rect w in '{r}'"))?;
        let height: u32 = parts[3]
            .trim()
            .parse()
            .map_err(|_| format!("bad rect h in '{r}'"))?;
        return Ok(FollowTarget::FixedRect(ScreenRect {
            x,
            y,
            width,
            height,
        }));
    }
    Ok(FollowTarget::PrimaryMonitor)
}

fn parse_time_range(raw: &str) -> Result<(f64, f64), String> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 2 {
        return Err(format!("invalid --dry-run-range '{raw}', expected START,END"));
    }
    let start: f64 = parts[0]
        .trim()
        .parse()
        .map_err(|_| format!("invalid range start in '{raw}'"))?;
    let end: f64 = parts[1]
        .trim()
        .parse()
        .map_err(|_| format!("invalid range end in '{raw}'"))?;
    if end < start {
        return Err(format!("invalid --dry-run-range '{raw}': end < start"));
    }
    Ok((start, end))
}
