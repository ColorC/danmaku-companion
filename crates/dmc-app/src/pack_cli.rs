use std::path::PathBuf;

use clap::Subcommand;
use dmc_pack::{
    AddSourceOptions, DEFAULT_SMALL_FILE_LIMIT_BYTES, DistError, FetchOrigin, InstallOptions,
    InstallStatus, MirrorRule, PackKind, PackManager, PublishOptions, SearchFilter,
    SourceTransport, default_data_dir,
};

#[derive(Subcommand)]
pub enum SourceCommand {
    /// 订阅一个 Scoop bucket 式源（指定 URL 或直接填已知源名）
    Add {
        /// 源名称（若省略 URL，将从已知源种子列表按此名解析）
        name: String,
        /// Git 仓库路径/URL 或静态 HTTP 索引地址（省略时从已知源查找）
        url: Option<String>,
        /// 指定分支名（留空使用仓库默认分支）
        #[arg(long)]
        branch: Option<String>,
        /// 同步方式：auto | git | http
        #[arg(long, default_value = "auto")]
        transport: String,
        /// 备用静态 HTTP 索引前缀（如 jsDelivr/Gitee Raw，可多次传入）
        #[arg(long = "index-url")]
        index_urls: Vec<String>,
    },
    /// 列出已订阅的源
    List,
    /// 拉取最新源索引（不传名字则更新全部已订阅源）
    Update {
        /// 仅更新指定名称的源
        name: Option<String>,
    },
    /// 取消订阅并清理本地源缓存
    Remove {
        /// 源名称
        name: String,
    },
    /// 查看客户端内置与本地更新后的「已知源」种子列表
    Known,
    /// 无服务器刷新本地「已知源」列表（可从本地文件、静态 URL 或已订阅源聚合）
    KnownUpdate {
        /// 从指定本地 JSON 文件或 HTTP(S) URL 合并更新；省略则从已订阅源与 seed_urls 聚合
        #[arg(long)]
        from: Option<String>,
    },
    /// 管理可配下载镜像前缀（例如 GitHub Releases/Raw 加速前缀）
    Mirror {
        #[command(subcommand)]
        action: MirrorCommand,
    },
}

#[derive(Subcommand)]
pub enum MirrorCommand {
    /// 列出已配置的镜像前缀规则
    List,
    /// 添加或覆盖一条镜像前缀规则
    Add {
        /// 规则名称
        name: String,
        /// 匹配的原始 URL 前缀（可多次传入；留空匹配所有 http/https）
        #[arg(long = "match")]
        match_prefixes: Vec<String>,
        /// 在匹配 URL 前拼接的代理前缀（例如 https://gh-proxy.com/）
        #[arg(long)]
        prepend: Option<String>,
        /// 将匹配到的原始前缀直接替换为该前缀
        #[arg(long)]
        replace_prefix: Option<String>,
        /// 优先级（数值越小越先尝试，默认 10）
        #[arg(long, default_value_t = 10)]
        priority: i32,
        /// 创建后先保持禁用状态
        #[arg(long)]
        disabled: bool,
    },
    /// 删除镜像前缀规则
    Remove {
        /// 规则名称
        name: String,
    },
    /// 启用指定镜像前缀规则
    Enable {
        /// 规则名称
        name: String,
    },
    /// 禁用指定镜像前缀规则
    Disable {
        /// 规则名称
        name: String,
    },
}

#[derive(Subcommand)]
pub enum PackCommand {
    /// 在已订阅源中搜索内容包
    Search {
        /// 关键词（匹配包 ID、名称、游戏、剧情/模式、标签、作者；省略则列出全部）
        query: Option<String>,
        /// 按游戏过滤（如 arknights / starrail / zzz / endfield / limbus）
        #[arg(long)]
        game: Option<String>,
        /// 按类型过滤（story_fixed | formula_rules | voice_pack | sfx_pack | mixed）
        #[arg(long)]
        kind: Option<String>,
        /// 仅在指定源内搜索
        #[arg(long)]
        source: Option<String>,
    },
    /// 按需下载、校验 SHA-256（支持断点续传与镜像失败自动重试）并安装内容包
    Install {
        /// 内容包 ID
        id: String,
        /// 指定来源（多个源有同名包时必填）
        #[arg(long)]
        source: Option<String>,
        /// 同时下载标记为 optional 的可选文件
        #[arg(long)]
        with_optional: bool,
        /// 临时指定本次下载优先尝试的镜像前缀
        #[arg(long)]
        mirror_prefix: Option<String>,
        /// 仅按需下载包内指定的相对路径文件（可多次传入）
        #[arg(long = "file")]
        only_files: Vec<String>,
    },
    /// 卸载本地已安装的内容包
    Remove {
        /// 内容包 ID
        id: String,
    },
    /// 列出本地已安装（含部分完成）的内容包
    List,
    /// 手动拖入本地文件/目录按 SHA-256 认领（适配网盘手动下载、无视重命名）
    Claim {
        /// 待认领的文件或目录路径（可传入多个）
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// 可选限定只匹配指定内容包 ID
        #[arg(long)]
        pack: Option<String>,
    },
    /// 将本地内容包生成声明式索引 JSON 与待上传文件清单（纯离线，绝不自动上传）
    Publish {
        /// 本地内容包目录（包含 manifest.json）
        pack_dir: PathBuf,
        /// 输出目录（默认 ./publish-out/<pack_id>）
        #[arg(long)]
        out: Option<PathBuf>,
        /// GitHub 源仓库 slug（owner/repo），用于生成 jsDelivr/Raw/Releases 地址模板
        #[arg(long)]
        repo: Option<String>,
        /// 可选 Gitee 镜像仓库 slug（owner/repo），仅用于小文件镜像地址
        #[arg(long)]
        gitee_repo: Option<String>,
        /// Git 分支名（默认 main）
        #[arg(long, default_value = "main")]
        branch: String,
        /// Releases 标签名（默认 v<version>）
        #[arg(long)]
        release_tag: Option<String>,
        /// 自定义 HTTP 静态源基础 URL（用于自建或本地测试）
        #[arg(long)]
        base_url: Option<String>,
        /// 覆盖自动推断的包类型（story_fixed | formula_rules | voice_pack | sfx_pack | mixed）
        #[arg(long)]
        kind: Option<String>,
        /// 剧情章节或玩法模式说明（如 "活动剧情·巴别塔" / "集成战略"）
        #[arg(long)]
        story: Option<String>,
        /// 附加搜索标签（可多次传入）
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// 直存 Git 的小文件阈值（KiB，默认 2048）
        #[arg(long, default_value_t = DEFAULT_SMALL_FILE_LIMIT_BYTES / 1024)]
        small_limit_kb: u64,
        /// 将 Tier 1/Tier 2 文件同步复制到输出目录以便直接拷贝/上传
        #[arg(long)]
        stage_files: bool,
    },
    /// 将 W4 固定弹幕轨 JSONL（及可选台词配音轨 JSONL）导入为 W2 dmc-core 内容包
    ImportFixed {
        /// W4 固定弹幕轨 JSONL 路径（如 main_14_14-1_fixed.fixed_danmaku.jsonl）
        input: PathBuf,
        /// 输出内容包目录（将写入 manifest.json、fixed_danmaku.jsonl 及可选 voice.jsonl/assets）
        #[arg(long)]
        out: PathBuf,
        /// 内容包唯一 ID（如 arknights-main14-14-1）
        #[arg(long)]
        id: String,
        /// 内容包展示名称
        #[arg(long)]
        name: String,
        /// 目标游戏标识（默认 arknights）
        #[arg(long, default_value = "arknights")]
        game: String,
        /// 内容包版本号（默认 0.1.0）
        #[arg(long, default_value = "0.1.0")]
        version: String,
        /// 内容包简介
        #[arg(long, default_value = "")]
        description: String,
        /// 作者/整理者（可多次传入）
        #[arg(long = "author")]
        authors: Vec<String>,
        /// 许可说明
        #[arg(
            long,
            default_value = "CC-BY-NC-4.0 / 原始弹幕与配音版权归各来源 UP 主及游戏官方所有"
        )]
        license: String,
        /// 来源视频标注，格式为 "标题|URL|作者|备注"（可多次传入）
        #[arg(long = "source")]
        sources: Vec<String>,
        /// 可选来源列表 JSON 文件（PackSourceRef 数组，优先于 --source）
        #[arg(long)]
        sources_json: Option<PathBuf>,
        /// 可选台词配音轨 JSONL（合并进同一内容包的 voice.jsonl）
        #[arg(long)]
        voice: Option<PathBuf>,
        /// 台词音频素材源根目录（若音频不在输出包目录内，自动按相对路径拷贝进去）
        #[arg(long)]
        voice_assets_dir: Option<PathBuf>,
        /// 可选公式化规则 JSON 文件
        #[arg(long)]
        rules: Option<PathBuf>,
        /// 弹幕字号缩放倍率（默认 1.0，范围限幅 16..42）
        #[arg(long, default_value_t = 1.0)]
        font_size_scale: f32,
        /// 相对锚点偏移上限秒数（可选）
        #[arg(long)]
        max_offset_secs: Option<f64>,
    },
}

fn open_manager(data_dir: Option<PathBuf>) -> Result<PackManager, String> {
    let dir = data_dir.unwrap_or_else(default_data_dir);
    PackManager::open(dir).map_err(|e| e.to_string())
}

fn parse_transport(s: &str) -> Result<SourceTransport, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(SourceTransport::Auto),
        "git" => Ok(SourceTransport::Git),
        "http" | "http_index" => Ok(SourceTransport::HttpIndex),
        other => Err(format!(
            "未知 --transport '{other}'，可选值：auto | git | http"
        )),
    }
}

fn parse_kind(s: &str) -> Result<PackKind, String> {
    PackKind::parse(s).ok_or_else(|| {
        format!("未知包类型 '{s}'，可选值：story_fixed | formula_rules | voice_pack | sfx_pack | mixed")
    })
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn handle_source(cmd: SourceCommand, data_dir: Option<PathBuf>) -> Result<(), String> {
    let mgr = open_manager(data_dir)?;
    match cmd {
        SourceCommand::Add {
            name,
            url,
            branch,
            transport,
            index_urls,
        } => {
            let transport = parse_transport(&transport)?;
            let added = mgr
                .source_add(AddSourceOptions {
                    name,
                    url,
                    branch,
                    transport,
                    index_urls,
                })
                .map_err(|e| e.to_string())?;
            println!(
                "已订阅源 '{}' ({})：{} 个内容包{}",
                added.name,
                added.url,
                added.pack_count,
                added
                    .last_commit
                    .as_deref()
                    .map(|c| format!(" [commit {c}]"))
                    .unwrap_or_default()
            );
            Ok(())
        }
        SourceCommand::List => {
            let sources = mgr.source_list().map_err(|e| e.to_string())?;
            if sources.is_empty() {
                println!(
                    "当前尚未订阅任何源。可运行 `dmc source known` 查看已知源，或 `dmc source add <名称> <仓库地址>` 添加。"
                );
                return Ok(());
            }
            println!("已订阅源（共 {} 个，数据目录：{}）：", sources.len(), mgr.data_dir().display());
            for s in sources {
                let commit = s.last_commit.as_deref().unwrap_or("-");
                let updated = s.updated_at.as_deref().unwrap_or("-");
                println!(
                    "  - {} | {} 个包 | commit={} | 更新={}\n    地址: {}",
                    s.name, s.pack_count, commit, updated, s.url
                );
                if let Some(desc) = &s.description {
                    println!("    简介: {desc}");
                }
            }
            Ok(())
        }
        SourceCommand::Update { name } => {
            let results = mgr.source_update(name.as_deref()).map_err(|e| e.to_string())?;
            if results.is_empty() {
                println!("没有已订阅的源需要更新。");
                return Ok(());
            }
            for r in results {
                let rev = match (&r.old_commit, &r.new_commit) {
                    (Some(old), Some(new)) if old == new => format!("commit {new} (已是最新)"),
                    (Some(old), Some(new)) => format!("{old} -> {new}"),
                    (None, Some(new)) => format!("commit {new}"),
                    _ => "HTTP 索引已同步".to_owned(),
                };
                println!("源 '{}' 更新完成：{}，共 {} 个内容包", r.name, rev, r.pack_count);
            }
            Ok(())
        }
        SourceCommand::Remove { name } => {
            mgr.source_remove(&name).map_err(|e| e.to_string())?;
            println!("已取消订阅源 '{name}' 并清理本地索引缓存。");
            Ok(())
        }
        SourceCommand::Known => {
            let known = mgr.known_sources().map_err(|e| e.to_string())?;
            let subscribed: Vec<String> = mgr
                .source_list()
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|s| s.name)
                .collect();
            println!(
                "已知源列表（共 {} 个，更新于 {}）：",
                known.sources.len(),
                known.updated_at
            );
            for k in known.sources {
                let sub_tag = if subscribed.iter().any(|s| s == &k.name) {
                    "[已订阅]"
                } else {
                    "[未订阅]"
                };
                let status = k
                    .status
                    .as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default();
                println!("  - {} {}{} — {}", k.name, sub_tag, status, k.display_name);
                if !k.games.is_empty() {
                    println!("    游戏: {}", k.games.join(", "));
                }
                println!("    地址: {}", k.git_url);
                if !k.description.is_empty() {
                    println!("    说明: {}", k.description);
                }
                if let Some(note) = &k.note {
                    println!("    备注: {note}");
                }
            }
            Ok(())
        }
        SourceCommand::KnownUpdate { from } => {
            let rep = mgr
                .update_known_sources(from.as_deref())
                .map_err(|e| e.to_string())?;
            println!(
                "已知源列表已更新：变更 {} 条，当前共 {} 个已知源（来源：{}）",
                rep.added_or_updated,
                rep.total_known,
                if rep.updated_from.is_empty() {
                    "无新外部种子".to_owned()
                } else {
                    rep.updated_from.join(", ")
                }
            );
            Ok(())
        }
        SourceCommand::Mirror { action } => handle_mirror(&mgr, action),
    }
}

fn handle_mirror(mgr: &PackManager, action: MirrorCommand) -> Result<(), String> {
    match action {
        MirrorCommand::List => {
            let cfg = mgr.load_config().map_err(|e| e.to_string())?;
            println!(
                "下载镜像配置（GitHub Raw 自动转 jsDelivr: {}）：",
                if cfg.github_raw_to_jsdelivr {
                    "开启"
                } else {
                    "关闭"
                }
            );
            if cfg.mirror_rules.is_empty() {
                println!("  (尚未配置自定义镜像前缀规则；可用 `dmc source mirror add` 添加)");
                return Ok(());
            }
            for r in cfg.mirror_rules {
                let state = if r.enabled { "启用" } else { "禁用" };
                let action_desc = if let Some(rep) = &r.replace_prefix {
                    format!("replace -> {rep}")
                } else if let Some(pre) = &r.prepend {
                    format!("prepend -> {pre}")
                } else {
                    "-".to_owned()
                };
                println!(
                    "  - {} [{} | priority={}] match={:?} | {}",
                    r.name, state, r.priority, r.match_prefixes, action_desc
                );
            }
            Ok(())
        }
        MirrorCommand::Add {
            name,
            match_prefixes,
            prepend,
            replace_prefix,
            priority,
            disabled,
        } => {
            mgr.add_mirror_rule(MirrorRule {
                name: name.clone(),
                match_prefixes,
                prepend,
                replace_prefix,
                enabled: !disabled,
                priority,
            })
            .map_err(|e| e.to_string())?;
            println!("已保存镜像前缀规则 '{name}'。");
            Ok(())
        }
        MirrorCommand::Remove { name } => {
            mgr.remove_mirror_rule(&name).map_err(|e| e.to_string())?;
            println!("已删除镜像前缀规则 '{name}'。");
            Ok(())
        }
        MirrorCommand::Enable { name } => {
            mgr.set_mirror_enabled(&name, true)
                .map_err(|e| e.to_string())?;
            println!("已启用镜像前缀规则 '{name}'。");
            Ok(())
        }
        MirrorCommand::Disable { name } => {
            mgr.set_mirror_enabled(&name, false)
                .map_err(|e| e.to_string())?;
            println!("已禁用镜像前缀规则 '{name}'。");
            Ok(())
        }
    }
}

pub fn handle_pack(cmd: PackCommand, data_dir: Option<PathBuf>) -> Result<(), String> {
    let mgr = open_manager(data_dir)?;
    match cmd {
        PackCommand::Search {
            query,
            game,
            kind,
            source,
        } => {
            let parsed_kind = match kind {
                Some(k) => Some(parse_kind(&k)?),
                None => None,
            };
            let hits = mgr
                .pack_search(&SearchFilter {
                    query,
                    game,
                    kind: parsed_kind,
                    source,
                })
                .map_err(|e| e.to_string())?;
            if hits.is_empty() {
                println!("未找到匹配的内容包。请确认已通过 `dmc source add` 订阅源并运行 `dmc source update`。");
                return Ok(());
            }
            println!("找到 {} 个内容包：", hits.len());
            for hit in hits {
                let e = &hit.entry;
                let inst = hit
                    .installed_version
                    .as_deref()
                    .map(|v| format!(" [已安装 v{v}]"))
                    .unwrap_or_default();
                println!(
                    "  - {} v{} [{} | {} | {}] ({}, {} 文件){}",
                    e.id,
                    e.version,
                    e.game,
                    e.kind.as_str(),
                    hit.source_name,
                    format_bytes(e.total_size()),
                    e.files.len(),
                    inst
                );
                println!("    名称: {} | 剧情/模式: {}", e.name, e.story_or_mode);
                if !e.description.is_empty() {
                    println!("    简介: {}", e.description);
                }
                if !e.license.is_empty() {
                    println!("    许可: {}", e.license);
                }
            }
            Ok(())
        }
        PackCommand::Install {
            id,
            source,
            with_optional,
            mirror_prefix,
            only_files,
        } => {
            let res = mgr.pack_install(InstallOptions {
                pack_id: id,
                source,
                with_optional,
                only_files,
                adhoc_mirror_prefix: mirror_prefix,
            });
            match res {
                Ok(rep) => {
                    println!(
                        "内容包 '{}' v{} 安装完成（来源：{}，状态：{:?}）",
                        rep.pack_id, rep.version, rep.source_name, rep.status
                    );
                    println!("  安装目录: {}", rep.install_dir.display());
                    for f in &rep.files {
                        let origin = match &f.origin {
                            FetchOrigin::AlreadyInstalled => "本地已存在且哈希一致".to_owned(),
                            FetchOrigin::BlobCache => "命中本地哈希缓存".to_owned(),
                            FetchOrigin::LocalGitFile(_) => "直接取自已克隆 Git 源".to_owned(),
                            FetchOrigin::HttpMirror {
                                url,
                                resumed_from,
                                bytes_downloaded,
                            } => {
                                if *resumed_from > 0 {
                                    format!(
                                        "HTTP 断点续传 (从 {} B 续下 {} B) <- {url}",
                                        resumed_from, bytes_downloaded
                                    )
                                } else {
                                    format!("HTTP 下载 ({}) <- {url}", format_bytes(*bytes_downloaded))
                                }
                            }
                        };
                        println!("  [OK] {} ({}) — {}", f.rel_path, format_bytes(f.size), origin);
                        for att in &f.attempts {
                            if !att.succeeded {
                                println!("       ↳ 已跳过失败镜像: {} ({})", att.url, att.outcome);
                            }
                        }
                    }
                    if rep.core_validated {
                        println!(
                            "  dmc-core 完整性校验通过，可直接用于 `dmc replay --pack \"{}\"`。",
                            rep.install_dir.display()
                        );
                    }
                    Ok(())
                }
                Err(DistError::DownloadFailed(fail)) => {
                    let mut msg = format!(
                        "文件 '{}' 下载失败（期望大小 {}，SHA-256={}）：",
                        fail.file_path,
                        format_bytes(fail.expected_size),
                        fail.expected_sha256
                    );
                    for a in &fail.attempts {
                        msg.push_str(&format!("\n  - {} -> {}", a.url, a.outcome));
                    }
                    if !fail.manual_mirrors.is_empty() {
                        msg.push_str("\n可用手动网盘兜底镜像（浏览器下载后无需改名，直接运行 `dmc pack claim <文件>` 按哈希认领）：");
                        for m in &fail.manual_mirrors {
                            let code = m
                                .code
                                .as_deref()
                                .map(|c| format!(" 提取码: {c}"))
                                .unwrap_or_default();
                            let note = m
                                .note
                                .as_deref()
                                .map(|n| format!(" ({n})"))
                                .unwrap_or_default();
                            msg.push_str(&format!("\n  - [{}] {}{}{}", m.provider, m.url, code, note));
                        }
                    } else {
                        msg.push_str("\n提示：若你已通过其他渠道拿到该文件，可运行 `dmc pack claim <文件路径>` 按 SHA-256 直接认领。");
                    }
                    Err(msg)
                }
                Err(e) => Err(e.to_string()),
            }
        }
        PackCommand::Remove { id } => {
            let removed = mgr.pack_remove(&id).map_err(|e| e.to_string())?;
            println!("已卸载内容包 '{id}'（已删除 {}）。", removed.display());
            Ok(())
        }
        PackCommand::List => {
            let packs = mgr.pack_list().map_err(|e| e.to_string())?;
            if packs.is_empty() {
                println!(
                    "本地尚未安装任何内容包（目录：{}）。",
                    mgr.packs_dir().display()
                );
                return Ok(());
            }
            println!("本地内容包（共 {} 个）：", packs.len());
            for p in packs {
                let r = &p.record;
                let st = match r.status {
                    InstallStatus::Complete => "完整",
                    InstallStatus::Partial => "部分缺失",
                };
                println!(
                    "  - {} v{} [{} | {} | 来源={}] ({st})",
                    r.id, r.version, r.game, r.kind.as_str(), r.source_name
                );
                println!("    路径: {}", p.dir.display());
                if !r.missing_files.is_empty() {
                    println!("    仍缺文件: {}", r.missing_files.join(", "));
                }
            }
            Ok(())
        }
        PackCommand::Claim { paths, pack } => {
            let rep = mgr
                .pack_claim(&paths, pack.as_deref())
                .map_err(|e| e.to_string())?;
            if rep.matched.is_empty() {
                println!("未找到与任意已订阅源中文件 SHA-256 匹配的文件。");
            } else {
                println!("按 SHA-256 成功认领 {} 项：", rep.matched.len());
                for m in &rep.matched {
                    let state = if m.pack_completed {
                        "内容包已齐备完成安装".to_owned()
                    } else {
                        format!("尚缺 {} 个文件", m.remaining_missing.len())
                    };
                    println!(
                        "  [认领] {} -> {}/{} ({}, sha256={}...) | {}",
                        m.input_path.display(),
                        m.pack_id,
                        m.target_rel_path,
                        format_bytes(m.size),
                        &m.sha256[..12],
                        state
                    );
                }
            }
            if !rep.unmatched.is_empty() {
                println!("以下 {} 个文件未匹配到已知哈希（已忽略）：", rep.unmatched.len());
                for u in &rep.unmatched {
                    println!(
                        "  [未匹配] {} ({}, sha256={})",
                        u.input_path.display(),
                        format_bytes(u.size),
                        u.sha256
                    );
                }
            }
            if !rep.completed_packs.is_empty() {
                println!("已完成完整安装的内容包：{}", rep.completed_packs.join(", "));
            }
            Ok(())
        }
        PackCommand::Publish {
            pack_dir,
            out,
            repo,
            gitee_repo,
            branch,
            release_tag,
            base_url,
            kind,
            story,
            tags,
            small_limit_kb,
            stage_files,
        } => {
            let parsed_kind = match kind {
                Some(k) => Some(parse_kind(&k)?),
                None => None,
            };
            let out_dir = match out {
                Some(d) => d,
                None => {
                    let loaded = dmc_core::ContentPack::load_dir(&pack_dir)
                        .map_err(|e| e.to_string())?;
                    PathBuf::from("publish-out").join(loaded.manifest.id)
                }
            };
            let mut opts = PublishOptions::new(pack_dir, out_dir);
            opts.repo = repo;
            opts.gitee_repo = gitee_repo;
            opts.branch = branch;
            opts.release_tag = release_tag;
            opts.base_url = base_url;
            opts.kind = parsed_kind;
            opts.story_or_mode = story;
            opts.tags = tags;
            opts.small_file_limit_bytes = small_limit_kb.saturating_mul(1024);
            opts.stage_files = stage_files;

            let output = mgr.pack_publish(&opts).map_err(|e| e.to_string())?;
            println!(
                "已离线生成发布文件（绝不自动上传）：{} v{}",
                output.entry.id, output.entry.version
            );
            println!("  声明式索引 JSON : {}", output.index_json_path.display());
            println!("  待上传清单 JSON : {}", output.checklist_json_path.display());
            println!("  手动发布指引 MD : {}", output.guide_md_path.display());
            println!(
                "  文件分层汇总    : Tier 1 (直存 Git) {} 个，Tier 2 (Releases 附件) {} 个",
                output.checklist.git_files.len(),
                output.checklist.release_assets.len()
            );
            Ok(())
        }
        PackCommand::ImportFixed {
            input,
            out,
            id,
            name,
            game,
            version,
            description,
            authors,
            license,
            sources,
            sources_json,
            voice,
            voice_assets_dir,
            rules,
            font_size_scale,
            max_offset_secs,
        } => {
            let mut parsed_sources = if let Some(path) = &sources_json {
                crate::import_fixed::load_sources_json(path)?
            } else {
                Vec::new()
            };
            for spec in &sources {
                parsed_sources.push(crate::import_fixed::parse_source_spec(spec));
            }
            let summary = crate::import_fixed::import_fixed_pack(
                &crate::import_fixed::ImportFixedOptions {
                    input_jsonl: input,
                    out_dir: out,
                    id,
                    name,
                    version,
                    game,
                    description,
                    authors,
                    license,
                    sources: parsed_sources,
                    voice_jsonl: voice,
                    voice_assets_dir,
                    rules_json: rules,
                    font_size_scale,
                    max_offset_secs,
                },
            )?;
            println!(
                "已生成并校验 dmc-core 内容包：{}",
                summary.out_dir.display()
            );
            println!(
                "  固定弹幕轨 : {} 条（覆盖 {} 段剧情、{} 个台词锚点，跳过空文本 {} 条）",
                summary.fixed_danmaku_count,
                summary.unique_stories.len(),
                summary.unique_danmaku_anchors,
                summary.skipped_empty_count
            );
            for (src, cnt) in &summary.per_source_counts {
                println!("    - 来源 {}: {} 条", src, cnt);
            }
            for (m, cnt) in &summary.per_mode_counts {
                println!("    - 模式 {}: {} 条", m, cnt);
            }
            if summary.voice_line_count > 0 {
                println!(
                    "  台词配音轨 : {} 条（新拷贝音频素材 {} 个）",
                    summary.voice_line_count, summary.copied_voice_assets
                );
            }
            if summary.rules_count > 0 {
                println!("  公式化规则 : {} 条", summary.rules_count);
            }
            println!("  dmc-core 校验 : PASS");
            Ok(())
        }
    }
}
