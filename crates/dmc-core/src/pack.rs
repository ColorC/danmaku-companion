use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::named_pools::NamedPoolBundle;
use crate::trigger::{DanmakuMode, RgbaColor, TriggerRule};

/// Metadata about an external source video / creator credited by a content pack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackSourceRef {
    pub title: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Relative file paths for tracks inside a content pack directory.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PackTracks {
    #[serde(default)]
    pub rules: Option<String>,
    #[serde(default)]
    pub fixed_danmaku: Option<String>,
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pools: Option<String>,
}

fn default_schema_version() -> u32 {
    1
}

/// Top-level `manifest.json` describing a content pack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    /// Target game identifier (e.g. `"arknights"`, `"starrail"`, `"generic"`).
    pub game: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub sources: Vec<PackSourceRef>,
    #[serde(default)]
    pub tracks: PackTracks,
}

fn default_font_size() -> f32 {
    28.0
}

fn default_danmaku_color() -> RgbaColor {
    RgbaColor::WHITE
}

/// A deterministic danmaku line anchored to `(story_id, line_index)` plus relative offset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedDanmakuEntry {
    pub story_id: String,
    pub line_index: u32,
    #[serde(default)]
    pub offset_secs: f64,
    pub text: String,
    #[serde(default)]
    pub mode: DanmakuMode,
    #[serde(default = "default_danmaku_color")]
    pub color: RgbaColor,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    /// Optional provenance tag (e.g. which UP's video this danmaku came from).
    #[serde(default)]
    pub source: Option<String>,
}

fn default_voice_duck_db() -> Option<f32> {
    Some(-10.0)
}

/// A dialogue voice audio clip anchored to `(story_id, line_index)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceLineEntry {
    pub story_id: String,
    pub line_index: u32,
    #[serde(default)]
    pub offset_secs: f64,
    /// Relative path inside the pack (e.g. `"assets/voice_001.wav"`).
    pub asset: String,
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub volume_db: f32,
    #[serde(default = "default_voice_duck_db")]
    pub duck_bgm_db: Option<f32>,
}

#[derive(Debug, Error)]
pub enum PackError {
    #[error("I/O error at '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON parse error in '{path}': {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("JSONL parse error in '{path}' line {line}: {source}")]
    Jsonl {
        path: String,
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsafe relative path outside pack root: '{0}'")]
    UnsafePath(String),
    #[error("missing asset referenced by pack: '{0}'")]
    MissingAsset(String),
    #[error("unsupported manifest schema_version {0}")]
    UnsupportedSchemaVersion(u32),
}

/// Validate a relative pack path so it cannot escape the pack directory.
pub fn validate_relative_path(rel: &str) -> Result<PathBuf, PackError> {
    let p = Path::new(rel);
    if rel.is_empty() || p.is_absolute() {
        return Err(PackError::UnsafePath(rel.to_owned()));
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PackError::UnsafePath(rel.to_owned()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(PackError::UnsafePath(rel.to_owned()));
    }
    Ok(clean)
}

/// Complete in-memory representation of a loaded content pack.
#[derive(Debug, Clone, PartialEq)]
pub struct ContentPack {
    pub root_dir: Option<PathBuf>,
    pub manifest: PackManifest,
    pub rules: Vec<TriggerRule>,
    pub fixed_danmaku: Vec<FixedDanmakuEntry>,
    pub voice_lines: Vec<VoiceLineEntry>,
    pub named_pools: NamedPoolBundle,
}

impl ContentPack {
    pub fn new(manifest: PackManifest) -> Self {
        Self {
            root_dir: None,
            manifest,
            rules: Vec::new(),
            fixed_danmaku: Vec::new(),
            voice_lines: Vec::new(),
            named_pools: NamedPoolBundle::default(),
        }
    }

    /// Resolve a relative asset path safely against `root_dir`.
    pub fn resolve_asset(&self, relative: &str) -> Result<PathBuf, PackError> {
        let rel = validate_relative_path(relative)?;
        match &self.root_dir {
            Some(root) => Ok(root.join(rel)),
            None => Ok(rel),
        }
    }

    /// Load a content pack from a directory containing `manifest.json`.
    pub fn load_dir(dir: &Path) -> Result<Self, PackError> {
        let manifest_path = dir.join("manifest.json");
        let manifest_text = fs::read_to_string(&manifest_path).map_err(|source| PackError::Io {
            path: manifest_path.display().to_string(),
            source,
        })?;
        let manifest: PackManifest =
            serde_json::from_str(&manifest_text).map_err(|source| PackError::Json {
                path: manifest_path.display().to_string(),
                source,
            })?;
        if manifest.schema_version != 1 {
            return Err(PackError::UnsupportedSchemaVersion(manifest.schema_version));
        }

        let rules = if let Some(rel) = &manifest.tracks.rules {
            let p = dir.join(validate_relative_path(rel)?);
            let txt = fs::read_to_string(&p).map_err(|source| PackError::Io {
                path: p.display().to_string(),
                source,
            })?;
            serde_json::from_str(&txt).map_err(|source| PackError::Json {
                path: p.display().to_string(),
                source,
            })?
        } else {
            Vec::new()
        };

        let fixed_danmaku = if let Some(rel) = &manifest.tracks.fixed_danmaku {
            let p = dir.join(validate_relative_path(rel)?);
            load_jsonl_file(&p)?
        } else {
            Vec::new()
        };

        let voice_lines = if let Some(rel) = &manifest.tracks.voice {
            let p = dir.join(validate_relative_path(rel)?);
            load_jsonl_file(&p)?
        } else {
            Vec::new()
        };

        let named_pools = if let Some(rel) = &manifest.tracks.pools {
            let p = dir.join(validate_relative_path(rel)?);
            NamedPoolBundle::load_file(&p)?
        } else {
            NamedPoolBundle::default()
        };

        Ok(Self {
            root_dir: Some(dir.to_path_buf()),
            manifest,
            rules,
            fixed_danmaku,
            voice_lines,
            named_pools,
        })
    }

    /// Check that all asset files referenced in rules and voice tracks exist under `root_dir`.
    pub fn validate_assets(&self) -> Result<(), PackError> {
        for rule in &self.rules {
            for asset in rule.referenced_assets() {
                let p = self.resolve_asset(asset)?;
                if !p.is_file() {
                    return Err(PackError::MissingAsset(asset.to_owned()));
                }
            }
        }
        for voice in &self.voice_lines {
            let p = self.resolve_asset(&voice.asset)?;
            if !p.is_file() {
                return Err(PackError::MissingAsset(voice.asset.clone()));
            }
        }
        Ok(())
    }

    /// Save the pack metadata and tracks into `dir` (creating it if necessary).
    pub fn save_dir(&self, dir: &Path) -> Result<(), PackError> {
        fs::create_dir_all(dir).map_err(|source| PackError::Io {
            path: dir.display().to_string(),
            source,
        })?;

        let mut manifest = self.manifest.clone();
        if !self.rules.is_empty() && manifest.tracks.rules.is_none() {
            manifest.tracks.rules = Some("rules.json".to_owned());
        }
        if !self.fixed_danmaku.is_empty() && manifest.tracks.fixed_danmaku.is_none() {
            manifest.tracks.fixed_danmaku = Some("fixed_danmaku.jsonl".to_owned());
        }
        if !self.voice_lines.is_empty() && manifest.tracks.voice.is_none() {
            manifest.tracks.voice = Some("voice.jsonl".to_owned());
        }
        if !self.named_pools.is_empty() && manifest.tracks.pools.is_none() {
            manifest.tracks.pools = Some("pools.json".to_owned());
        }

        let manifest_path = dir.join("manifest.json");
        let manifest_json =
            serde_json::to_string_pretty(&manifest).map_err(|source| PackError::Json {
                path: manifest_path.display().to_string(),
                source,
            })?;
        fs::write(&manifest_path, manifest_json).map_err(|source| PackError::Io {
            path: manifest_path.display().to_string(),
            source,
        })?;

        if let Some(rel) = &manifest.tracks.rules {
            let p = dir.join(validate_relative_path(rel)?);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).map_err(|source| PackError::Io {
                    path: parent.display().to_string(),
                    source,
                })?;
            }
            let json = serde_json::to_string_pretty(&self.rules).map_err(|source| {
                PackError::Json {
                    path: p.display().to_string(),
                    source,
                }
            })?;
            fs::write(&p, json).map_err(|source| PackError::Io {
                path: p.display().to_string(),
                source,
            })?;
        }

        if let Some(rel) = &manifest.tracks.fixed_danmaku {
            let p = dir.join(validate_relative_path(rel)?);
            write_jsonl_file(&p, &self.fixed_danmaku)?;
        }

        if let Some(rel) = &manifest.tracks.voice {
            let p = dir.join(validate_relative_path(rel)?);
            write_jsonl_file(&p, &self.voice_lines)?;
        }

        if let Some(rel) = &manifest.tracks.pools {
            let p = dir.join(validate_relative_path(rel)?);
            self.named_pools.save_file(&p)?;
        }

        Ok(())
    }
}

fn load_jsonl_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>, PackError> {
    let text = fs::read_to_string(path).map_err(|source| PackError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let mut items = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let item: T = serde_json::from_str(line).map_err(|source| PackError::Jsonl {
            path: path.display().to_string(),
            line: idx + 1,
            source,
        })?;
        items.push(item);
    }
    Ok(items)
}

fn write_jsonl_file<T: Serialize>(path: &Path, items: &[T]) -> Result<(), PackError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| PackError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let mut buf = String::new();
    for item in items {
        let line = serde_json::to_string(item).map_err(|source| PackError::Json {
            path: path.display().to_string(),
            source,
        })?;
        buf.push_str(&line);
        buf.push('\n');
    }
    fs::write(path, buf).map_err(|source| PackError::Io {
        path: path.display().to_string(),
        source,
    })
}
