use std::collections::BTreeMap;
use std::path::PathBuf;

use dmc_core::pack::PackSourceRef;
use serde::{Deserialize, Serialize};

fn default_schema_version() -> u32 {
    1
}

fn default_packs_dir() -> String {
    "packs".to_owned()
}

/// Top-level `bucket.json` inside a Scoop-bucket-style Git source repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub maintainers: Vec<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Subdirectory containing `<game>/<pack_id>.json` files (default `"packs"`).
    #[serde(default = "default_packs_dir")]
    pub packs_dir: String,
    /// Optional explicit list of relative pack index JSON paths (needed for static HTTP index fetch).
    #[serde(default)]
    pub packs: Vec<String>,
}

/// Broad content category for filtering and discovery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackKind {
    StoryFixed,
    FormulaRules,
    VoicePack,
    SfxPack,
    #[default]
    Mixed,
}

impl PackKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            PackKind::StoryFixed => "story_fixed",
            PackKind::FormulaRules => "formula_rules",
            PackKind::VoicePack => "voice_pack",
            PackKind::SfxPack => "sfx_pack",
            PackKind::Mixed => "mixed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "story_fixed" | "story" | "fixed" => Some(Self::StoryFixed),
            "formula_rules" | "formula" | "rules" => Some(Self::FormulaRules),
            "voice_pack" | "voice" => Some(Self::VoicePack),
            "sfx_pack" | "sfx" => Some(Self::SfxPack),
            "mixed" | "all" => Some(Self::Mixed),
            _ => None,
        }
    }
}

/// Hosting tier of an individual file inside a pack.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileTier {
    /// Small text/config/icon files stored directly in the Git bucket (accessible via jsDelivr / Gitee / raw).
    #[default]
    Git,
    /// Large media/audio bundles hosted on GitHub Releases or object storage (plus optional manual netdisk mirrors).
    Release,
}

/// Manual fallback download mirror (e.g. Lanzou / Quark / Baidu netdisk) for drag-and-drop hash claiming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualMirror {
    pub provider: String,
    pub url: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// A single downloadable file (or archive) referenced by a pack index entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackFileEntry {
    /// Destination relative path inside the installed pack directory (e.g. `"rules.json"`, `"assets/voice_01.wav"`).
    /// When `extract` is true, this is the logical archive identifier / fallback filename.
    pub path: String,
    #[serde(default)]
    pub tier: FileTier,
    /// Expected size in bytes (0 means skip size check and rely solely on SHA-256).
    pub size: u64,
    /// Required lowercase hex SHA-256 digest.
    pub sha256: String,
    /// Ordered mirror URL list (primary + fallbacks).
    #[serde(default)]
    pub urls: Vec<String>,
    /// Optional relative path inside the subscribed Git bucket repository (for Tier 1 files stored right in Git).
    #[serde(default)]
    pub git_path: Option<String>,
    /// Optional manual netdisk mirrors for this specific file.
    #[serde(default)]
    pub manual_mirrors: Vec<ManualMirror>,
    /// If true, treat downloaded file as a `.zip` archive and extract into `extract_dir` (default pack root) after hash check.
    #[serde(default)]
    pub extract: bool,
    /// Optional relative target directory when `extract` is true.
    #[serde(default)]
    pub extract_dir: Option<String>,
    /// Optional file (not downloaded by default unless `--with-optional` or explicitly requested).
    #[serde(default)]
    pub optional: bool,
}

/// Declarative JSON index entry for a content pack inside a source (`packs/<game>/<pack_id>.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackIndexEntry {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    /// Target game id (e.g. `arknights`, `starrail`, `zzz`, `endfield`, `limbus`, `generic`).
    pub game: String,
    #[serde(default)]
    pub kind: PackKind,
    /// Story chapter or gameplay mode label (e.g. `"主线14章"`, `"集成战略·萨卡兹"`, `"货币战争"`).
    #[serde(default)]
    pub story_or_mode: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub license: String,
    /// Provenance / source video credits (reuses `dmc-core`'s `PackSourceRef`).
    #[serde(default)]
    pub sources: Vec<PackSourceRef>,
    /// Files that make up this pack.
    pub files: Vec<PackFileEntry>,
    /// Optional pack-level manual netdisk mirrors.
    #[serde(default)]
    pub manual_mirrors: Vec<ManualMirror>,
}

impl PackIndexEntry {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn required_size(&self) -> u64 {
        self.files
            .iter()
            .filter(|f| !f.optional)
            .map(|f| f.size)
            .sum()
    }

    pub fn matches_filter(&self, filter: &SearchFilter) -> bool {
        if let Some(game) = &filter.game {
            if !self.game.eq_ignore_ascii_case(game.trim()) {
                return false;
            }
        }
        if let Some(kind) = filter.kind {
            if self.kind != kind {
                return false;
            }
        }
        if let Some(q) = &filter.query {
            let q = q.trim().to_ascii_lowercase();
            if !q.is_empty() {
                let in_basic = self.id.to_ascii_lowercase().contains(&q)
                    || self.name.to_ascii_lowercase().contains(&q)
                    || self.game.to_ascii_lowercase().contains(&q)
                    || self.story_or_mode.to_ascii_lowercase().contains(&q)
                    || self.description.to_ascii_lowercase().contains(&q)
                    || self.license.to_ascii_lowercase().contains(&q);
                let in_tags = self
                    .tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&q));
                let in_authors = self
                    .authors
                    .iter()
                    .any(|a| a.to_ascii_lowercase().contains(&q));
                if !in_basic && !in_tags && !in_authors {
                    return false;
                }
            }
        }
        true
    }
}

/// How a subscribed source fetches its index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceTransport {
    /// Detect automatically from URL/local path (Git by default; HTTP index if URL ends with `/` or `bucket.json` or git fails with HTTP fallback).
    #[default]
    Auto,
    /// Git repository (cloned & updated via `git`).
    Git,
    /// Static HTTP bucket root serving `bucket.json` and listed pack JSON files (requires no `git`).
    HttpIndex,
}

/// Persisted record of a user-subscribed source in `<data_dir>/sources.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribedSource {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub transport: SourceTransport,
    /// Optional HTTP static index fallback URLs (e.g. jsDelivr / Gitee raw base URLs).
    #[serde(default)]
    pub index_urls: Vec<String>,
    #[serde(default)]
    pub added_at: String,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub last_commit: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub pack_count: usize,
}

/// Persisted list of all subscribed sources (`<data_dir>/sources.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribedSourcesFile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub sources: Vec<SubscribedSource>,
}

/// Installation completeness status of a local pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStatus {
    Complete,
    Partial,
}

/// Metadata stored at `<data_dir>/packs/<pack_id>/.dmc-install.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPackRecord {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub game: String,
    pub kind: PackKind,
    #[serde(default)]
    pub story_or_mode: String,
    pub version: String,
    pub source_name: String,
    pub status: InstallStatus,
    pub installed_at: String,
    /// Map of relative path -> verified SHA-256 hex digest for files currently present.
    #[serde(default)]
    pub verified_files: BTreeMap<String, String>,
    /// Required files still missing when `status == InstallStatus::Partial`.
    #[serde(default)]
    pub missing_files: Vec<String>,
}

/// Installed pack summary returned by `pack_list()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPackInfo {
    pub record: InstalledPackRecord,
    pub dir: PathBuf,
}

/// Search parameters for `pack_search()`.
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub query: Option<String>,
    pub game: Option<String>,
    pub kind: Option<PackKind>,
    pub source: Option<String>,
}

/// Search hit pairing a source name with its matching pack index entry.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub source_name: String,
    pub entry: PackIndexEntry,
    pub installed_version: Option<String>,
}
