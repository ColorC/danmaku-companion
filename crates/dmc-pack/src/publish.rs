use std::fs;
use std::path::{Path, PathBuf};

use dmc_core::ContentPack;
use serde::{Deserialize, Serialize};

use crate::error::DistError;
use crate::hash::{
    atomic_copy_file, atomic_write_bytes, collect_files_recursive, sha256_file, validate_slug,
};
use crate::schema::{FileTier, PackFileEntry, PackIndexEntry, PackKind};

pub const DEFAULT_SMALL_FILE_LIMIT_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB

/// Options for generating a declarative bucket index entry and offline upload checklist from a local content pack.
#[derive(Debug, Clone)]
pub struct PublishOptions {
    pub pack_dir: PathBuf,
    pub out_dir: PathBuf,
    /// Optional GitHub repository slug (`owner/repo`) used to prefill jsDelivr / GitHub Raw / Releases URLs.
    pub repo: Option<String>,
    /// Optional Gitee repository slug (`owner/repo`) used as an extra China mirror for Tier 1 Git files.
    pub gitee_repo: Option<String>,
    /// Git branch name for Tier 1 raw/jsDelivr URLs (default `"main"`).
    pub branch: String,
    /// Release tag name for Tier 2 large media URLs (defaults to `v<pack.version>`).
    pub release_tag: Option<String>,
    /// Optional custom HTTP base URL for self-hosted/local static mirrors.
    pub base_url: Option<String>,
    /// Override auto-inferred pack kind.
    pub kind: Option<PackKind>,
    /// Story chapter or gameplay mode label.
    pub story_or_mode: Option<String>,
    /// Extra search tags.
    pub tags: Vec<String>,
    /// Files strictly larger than this byte limit (or audio/archive media) go into Tier 2 (Release).
    pub small_file_limit_bytes: u64,
    /// Copy Tier 1 files into `<out_dir>/data/<pack_id>/...` and Tier 2 files into `<out_dir>/release-assets/...`.
    pub stage_files: bool,
}

impl PublishOptions {
    pub fn new(pack_dir: PathBuf, out_dir: PathBuf) -> Self {
        Self {
            pack_dir,
            out_dir,
            repo: None,
            gitee_repo: None,
            branch: "main".to_owned(),
            release_tag: None,
            base_url: None,
            kind: None,
            story_or_mode: None,
            tags: Vec::new(),
            small_file_limit_bytes: DEFAULT_SMALL_FILE_LIMIT_BYTES,
            stage_files: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitUploadItem {
    pub src_path: String,
    pub pack_rel_path: String,
    pub repo_target_path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseUploadItem {
    pub src_path: String,
    pub pack_rel_path: String,
    pub release_tag: String,
    pub asset_name: String,
    pub size: u64,
    pub sha256: String,
    pub expected_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadChecklist {
    pub schema_version: u32,
    pub pack_id: String,
    pub game: String,
    pub version: String,
    pub index_file_repo_path: String,
    pub git_files: Vec<GitUploadItem>,
    pub release_assets: Vec<ReleaseUploadItem>,
    pub manual_mirror_suggestions: Vec<ReleaseUploadItem>,
    pub auto_uploaded: bool,
}

#[derive(Debug, Clone)]
pub struct PublishOutput {
    pub entry: PackIndexEntry,
    pub checklist: UploadChecklist,
    pub index_json_path: PathBuf,
    pub checklist_json_path: PathBuf,
    pub guide_md_path: PathBuf,
}

/// Validate a local `ContentPack`, compute SHA-256 for every file, split Tier 1 (Git) vs Tier 2 (Release),
/// and write the declarative index JSON + upload checklist + plain-language upload instructions locally.
/// Never performs any network request or automatic upload.
pub fn generate_publish_artifacts(opts: &PublishOptions) -> Result<PublishOutput, DistError> {
    let pack = ContentPack::load_dir(&opts.pack_dir)?;
    pack.validate_assets()?;

    let pack_id = validate_slug(&pack.manifest.id)?.to_owned();
    let game = validate_slug(&pack.manifest.game)?.to_owned();
    let version = pack.manifest.version.clone();
    let release_tag = opts
        .release_tag
        .clone()
        .unwrap_or_else(|| format!("v{version}"));
    let branch = if opts.branch.trim().is_empty() {
        "main".to_owned()
    } else {
        opts.branch.trim().to_owned()
    };

    let inferred_kind = opts.kind.unwrap_or_else(|| infer_pack_kind(&pack));
    let story_or_mode = opts
        .story_or_mode
        .clone()
        .unwrap_or_else(|| default_story_or_mode(inferred_kind).to_owned());

    let all_files = collect_files_recursive(&opts.pack_dir)
        .map_err(|e| DistError::io(opts.pack_dir.display().to_string(), e))?;

    let mut file_entries = Vec::new();
    let mut git_items = Vec::new();
    let mut release_items = Vec::new();

    for abs_path in all_files {
        let rel = abs_path
            .strip_prefix(&opts.pack_dir)
            .map_err(|_| DistError::UnsafePath(abs_path.display().to_string()))?;
        let rel_posix = path_to_posix(rel);
        if should_skip_file(&rel_posix) {
            continue;
        }

        let (sha256, size) = sha256_file(&abs_path)?;
        let tier = classify_tier(&rel_posix, size, opts.small_file_limit_bytes);

        match tier {
            FileTier::Git => {
                let repo_target = format!("data/{pack_id}/{rel_posix}");
                let urls = build_git_urls(opts, &branch, &repo_target);
                file_entries.push(PackFileEntry {
                    path: rel_posix.clone(),
                    tier: FileTier::Git,
                    size,
                    sha256: sha256.clone(),
                    urls,
                    git_path: Some(repo_target.clone()),
                    manual_mirrors: Vec::new(),
                    extract: false,
                    extract_dir: None,
                    optional: false,
                });
                git_items.push(GitUploadItem {
                    src_path: abs_path.display().to_string(),
                    pack_rel_path: rel_posix,
                    repo_target_path: repo_target.clone(),
                    size,
                    sha256,
                });
                if opts.stage_files {
                    atomic_copy_file(&abs_path, &opts.out_dir.join(&repo_target))?;
                }
            }
            FileTier::Release => {
                let asset_name = make_release_asset_name(&pack_id, &version, &rel_posix);
                let urls = build_release_urls(opts, &release_tag, &asset_name);
                let expected_url = urls.first().cloned().unwrap_or_default();
                file_entries.push(PackFileEntry {
                    path: rel_posix.clone(),
                    tier: FileTier::Release,
                    size,
                    sha256: sha256.clone(),
                    urls,
                    git_path: None,
                    manual_mirrors: Vec::new(),
                    extract: false,
                    extract_dir: None,
                    optional: false,
                });
                let item = ReleaseUploadItem {
                    src_path: abs_path.display().to_string(),
                    pack_rel_path: rel_posix,
                    release_tag: release_tag.clone(),
                    asset_name: asset_name.clone(),
                    size,
                    sha256,
                    expected_url,
                };
                if opts.stage_files {
                    atomic_copy_file(
                        &abs_path,
                        &opts.out_dir.join("release-assets").join(&asset_name),
                    )?;
                }
                release_items.push(item);
            }
        }
    }

    let entry = PackIndexEntry {
        schema_version: 1,
        id: pack_id.clone(),
        name: pack.manifest.name.clone(),
        game: game.clone(),
        kind: inferred_kind,
        story_or_mode,
        version: version.clone(),
        description: pack.manifest.description.clone(),
        authors: pack.manifest.authors.clone(),
        tags: opts.tags.clone(),
        license: pack.manifest.license.clone(),
        sources: pack.manifest.sources.clone(),
        files: file_entries,
        manual_mirrors: Vec::new(),
    };

    let index_rel = format!("packs/{game}/{pack_id}.json");
    let checklist = UploadChecklist {
        schema_version: 1,
        pack_id: pack_id.clone(),
        game: game.clone(),
        version: version.clone(),
        index_file_repo_path: index_rel.clone(),
        git_files: git_items,
        manual_mirror_suggestions: release_items.clone(),
        release_assets: release_items,
        auto_uploaded: false,
    };

    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| DistError::io(opts.out_dir.display().to_string(), e))?;

    let index_json_path = opts.out_dir.join(&index_rel);
    let index_bytes = serde_json::to_string_pretty(&entry)
        .map_err(|e| DistError::json(index_json_path.display().to_string(), e))?;
    atomic_write_bytes(&index_json_path, index_bytes.as_bytes())?;

    let checklist_json_path = opts.out_dir.join("upload-checklist.json");
    let checklist_bytes = serde_json::to_string_pretty(&checklist)
        .map_err(|e| DistError::json(checklist_json_path.display().to_string(), e))?;
    atomic_write_bytes(&checklist_json_path, checklist_bytes.as_bytes())?;

    let guide_md_path = opts.out_dir.join("UPLOAD_STEPS.md");
    let guide_md = render_upload_guide(&entry, &checklist, opts);
    atomic_write_bytes(&guide_md_path, guide_md.as_bytes())?;

    Ok(PublishOutput {
        entry,
        checklist,
        index_json_path,
        checklist_json_path,
        guide_md_path,
    })
}

fn infer_pack_kind(pack: &ContentPack) -> PackKind {
    let has_rules = !pack.rules.is_empty();
    let has_fixed = !pack.fixed_danmaku.is_empty();
    let has_voice = !pack.voice_lines.is_empty();
    match (has_rules, has_fixed, has_voice) {
        (true, false, false) => PackKind::FormulaRules,
        (false, true, false) => PackKind::StoryFixed,
        (false, false, true) => PackKind::VoicePack,
        _ => PackKind::Mixed,
    }
}

fn default_story_or_mode(kind: PackKind) -> &'static str {
    match kind {
        PackKind::StoryFixed => "剧情固定弹幕",
        PackKind::FormulaRules => "公式化玩法弹幕",
        PackKind::VoicePack => "剧情台词配音",
        PackKind::SfxPack => "触发音效/表情包",
        PackKind::Mixed => "综合内容包",
    }
}

fn should_skip_file(rel_posix: &str) -> bool {
    let fname = rel_posix.rsplit('/').next().unwrap_or(rel_posix);
    matches!(fname, ".dmc-install.json" | ".DS_Store" | "Thumbs.db")
        || rel_posix.starts_with(".git/")
}

fn classify_tier(rel_posix: &str, size: u64, small_limit: u64) -> FileTier {
    if size > small_limit {
        return FileTier::Release;
    }
    let ext = rel_posix
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "wav" | "ogg" | "opus" | "mp3" | "flac" | "m4a" | "mp4" | "webm" | "zip" | "zst" | "7z" | "tar"
    ) {
        FileTier::Release
    } else {
        FileTier::Git
    }
}

fn build_git_urls(opts: &PublishOptions, branch: &str, repo_target: &str) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(base) = &opts.base_url {
        let base = base.trim_end_matches('/');
        urls.push(format!("{base}/{repo_target}"));
    }
    if let Some(repo) = &opts.repo {
        let repo = repo.trim().trim_matches('/');
        urls.push(format!(
            "https://cdn.jsdelivr.net/gh/{repo}@{branch}/{repo_target}"
        ));
        if let Some(gitee) = &opts.gitee_repo {
            let gitee = gitee.trim().trim_matches('/');
            urls.push(format!(
                "https://gitee.com/{gitee}/raw/{branch}/{repo_target}"
            ));
        }
        urls.push(format!(
            "https://raw.githubusercontent.com/{repo}/{branch}/{repo_target}"
        ));
    } else if urls.is_empty() {
        urls.push(format!(
            "https://cdn.jsdelivr.net/gh/<OWNER>/<REPO>@{branch}/{repo_target}"
        ));
        urls.push(format!(
            "https://raw.githubusercontent.com/<OWNER>/<REPO>/{branch}/{repo_target}"
        ));
    }
    urls
}

fn build_release_urls(opts: &PublishOptions, tag: &str, asset_name: &str) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(base) = &opts.base_url {
        let base = base.trim_end_matches('/');
        urls.push(format!("{base}/releases/{tag}/{asset_name}"));
    }
    if let Some(repo) = &opts.repo {
        let repo = repo.trim().trim_matches('/');
        urls.push(format!(
            "https://github.com/{repo}/releases/download/{tag}/{asset_name}"
        ));
    } else if urls.is_empty() {
        urls.push(format!(
            "https://github.com/<OWNER>/<REPO>/releases/download/{tag}/{asset_name}"
        ));
    }
    urls
}

fn make_release_asset_name(pack_id: &str, version: &str, rel_posix: &str) -> String {
    let flat = rel_posix.replace('/', "_");
    format!("{pack_id}-v{version}-{flat}")
}

fn path_to_posix(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn render_upload_guide(
    entry: &PackIndexEntry,
    checklist: &UploadChecklist,
    opts: &PublishOptions,
) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "# 内容包发布清单：{} (`{}` v{})\n\n",
        entry.name, entry.id, entry.version
    ));
    md.push_str("> 本工具**不会自动上传或推送任何文件**，以下文件均已生成在本地，请核对后再由你自己决定是否上传到 Git 源仓库或 Releases。\n\n");
    if opts.repo.is_none() && opts.base_url.is_none() {
        md.push_str("> 注意：未传入 `--repo <owner/repo>`，索引中的 URL 为 `<OWNER>/<REPO>` 占位符，上传前请替换或重跑并带上 `--repo`。\n\n");
    }

    md.push_str("## 1. 放入 Git 源仓库的索引与轻量文件（Tier 1）\n\n");
    md.push_str(&format!(
        "- 索引文件：复制到源仓库 `{}`（并确认 `bucket.json` 中已登记或由 `packs/` 自动发现）\n",
        checklist.index_file_repo_path
    ));
    if checklist.git_files.is_empty() {
        md.push_str("- 无额外 Tier 1 文件。\n");
    } else {
        md.push_str("\n| 包内路径 | 源仓库目标路径 | 大小 (B) | SHA-256 (前12位) |\n|---|---|---:|---|\n");
        for item in &checklist.git_files {
            md.push_str(&format!(
                "| `{}` | `{}` | {} | `{}` |\n",
                item.pack_rel_path,
                item.repo_target_path,
                item.size,
                &item.sha256[..12]
            ));
        }
    }

    md.push_str("\n## 2. 上传到 Releases 的大文件 / 音频附件（Tier 2）\n\n");
    if checklist.release_assets.is_empty() {
        md.push_str("- 本包不含大音频/重媒体附件，全部文件均可直接放 Git 仓库！\n");
    } else {
        md.push_str("切勿把大音频放进 Git LFS（免费版仅 1 GiB 流量极易爆额）。请新建一个 Release，将下表文件作为附件上传：\n\n");
        md.push_str("| 包内路径 | 建议附件名 | 大小 (B) | SHA-256 (前12位) | 目标 URL |\n|---|---|---:|---|---|\n");
        for item in &checklist.release_assets {
            md.push_str(&format!(
                "| `{}` | `{}` | {} | `{}` | `{}` |\n",
                item.pack_rel_path,
                item.asset_name,
                item.size,
                &item.sha256[..12],
                item.expected_url
            ));
        }
        md.push_str("\n可选：你也可以把这些大文件额外传一份到蓝奏/夸克等网盘，把分享链接和提取码写进索引 JSON 的 `manual_mirrors`，无代理用户下载后用 `dmc pack claim <文件>` 即可按哈希自动认领。\n");
    }

    md
}
