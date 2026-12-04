use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::DistError;
use crate::hash::{atomic_write_bytes, now_utc_iso8601, validate_slug};
use crate::mirror::{ClientConfig, expand_urls};

const BUILTIN_KNOWN_SOURCES_JSON: &str = include_str!("known_sources.json");

fn default_schema_version() -> u32 {
    1
}

/// An entry in the serverless "known sources" seed list (analogous to Scoop's `buckets.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownSourceEntry {
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub games: Vec<String>,
    pub git_url: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub index_urls: Vec<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Serializable seed list of known community sources (`known_sources.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownSourcesList {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub updated_at: String,
    /// Optional static URLs (e.g. jsDelivr / GitHub Raw / Gitee Raw) to refresh this list from without a server.
    #[serde(default)]
    pub seed_urls: Vec<String>,
    #[serde(default)]
    pub sources: Vec<KnownSourceEntry>,
}

/// Summary returned after updating the local known sources list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownUpdateReport {
    pub updated_from: Vec<String>,
    pub total_known: usize,
    pub added_or_updated: usize,
}

/// Load the compiled-in seed list bundled with the client binary.
pub fn builtin_known_sources() -> KnownSourcesList {
    serde_json::from_str(BUILTIN_KNOWN_SOURCES_JSON)
        .expect("embedded data/known_sources.json must be valid JSON")
}

/// Load effective known sources by merging built-in seed list with `<data_dir>/known_sources.json`.
pub fn load_effective_known_sources(local_file: &Path) -> Result<KnownSourcesList, DistError> {
    let mut base = builtin_known_sources();
    if local_file.is_file() {
        let txt = fs::read_to_string(local_file)
            .map_err(|e| DistError::io(local_file.display().to_string(), e))?;
        let local: KnownSourcesList = serde_json::from_str(&txt)
            .map_err(|e| DistError::json(local_file.display().to_string(), e))?;
        if local.schema_version != 1 {
            return Err(DistError::UnsupportedSchemaVersion(local.schema_version));
        }
        merge_known_lists(&mut base, &local);
    }
    Ok(base)
}

/// Merge `incoming` into `target` (matching entries overwrite by `name`; `seed_urls` deduplicated).
pub fn merge_known_lists(target: &mut KnownSourcesList, incoming: &KnownSourcesList) -> usize {
    let mut map: BTreeMap<String, KnownSourceEntry> = target
        .sources
        .drain(..)
        .map(|e| (e.name.clone(), e))
        .collect();
    let mut changed = 0usize;
    for entry in &incoming.sources {
        if validate_slug(&entry.name).is_err() {
            continue;
        }
        let is_changed = map.get(&entry.name) != Some(entry);
        if is_changed {
            changed += 1;
        }
        map.insert(entry.name.clone(), entry.clone());
    }
    target.sources = map.into_values().collect();
    for url in &incoming.seed_urls {
        if !target.seed_urls.iter().any(|u| u == url) {
            target.seed_urls.push(url.clone());
        }
    }
    if !incoming.updated_at.is_empty() {
        target.updated_at = incoming.updated_at.clone();
    } else if changed > 0 {
        target.updated_at = now_utc_iso8601();
    }
    changed
}

/// Parse a `KnownSourcesList` from either a local file path or an HTTP(S) URL.
pub fn fetch_known_sources_from(
    from: &str,
    config: &ClientConfig,
) -> Result<KnownSourcesList, DistError> {
    let text = if from.starts_with("http://") || from.starts_with("https://") {
        let candidates = expand_urls(&[from.to_owned()], config, None);
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(config.connect_timeout_secs))
            .timeout_read(Duration::from_secs(config.read_timeout_secs))
            .build();
        let mut last_err = None;
        let mut body = None;
        for url in candidates {
            match agent.get(&url).call() {
                Ok(resp) => match resp.into_string() {
                    Ok(s) => {
                        body = Some(s);
                        break;
                    }
                    Err(e) => {
                        last_err = Some(DistError::HttpFailed {
                            url,
                            reason: e.to_string(),
                        });
                    }
                },
                Err(e) => {
                    last_err = Some(DistError::HttpFailed {
                        url,
                        reason: e.to_string(),
                    });
                }
            }
        }
        match body {
            Some(s) => s,
            None => {
                return Err(last_err.unwrap_or_else(|| DistError::HttpFailed {
                    url: from.to_owned(),
                    reason: "no reachable candidate URL".to_owned(),
                }));
            }
        }
    } else {
        let p = Path::new(from);
        fs::read_to_string(p).map_err(|e| DistError::io(p.display().to_string(), e))?
    };

    let parsed: KnownSourcesList =
        serde_json::from_str(&text).map_err(|e| DistError::json(from.to_owned(), e))?;
    if parsed.schema_version != 1 {
        return Err(DistError::UnsupportedSchemaVersion(parsed.schema_version));
    }
    for entry in &parsed.sources {
        validate_slug(&entry.name)?;
    }
    Ok(parsed)
}

/// Save the merged known sources list to `<data_dir>/known_sources.json`.
pub fn save_known_sources(local_file: &Path, list: &KnownSourcesList) -> Result<(), DistError> {
    let json = serde_json::to_string_pretty(list)
        .map_err(|e| DistError::json(local_file.display().to_string(), e))?;
    atomic_write_bytes(local_file, json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_seed_list_loads_cleanly() {
        let list = builtin_known_sources();
        assert_eq!(list.schema_version, 1);
        assert!(list.sources.iter().any(|s| s.name == "community-main"));
    }

    #[test]
    fn merge_overrides_existing_and_adds_new() {
        let mut base = builtin_known_sources();
        let incoming = KnownSourcesList {
            schema_version: 1,
            updated_at: "2026-12-04T01:00:00Z".to_owned(),
            seed_urls: vec!["http://127.0.0.1:8080/known_sources.json".to_owned()],
            sources: vec![KnownSourceEntry {
                name: "local-test".to_owned(),
                display_name: "本地测试源".to_owned(),
                description: "测试".to_owned(),
                games: vec!["arknights".to_owned()],
                git_url: "file:///tmp/test.git".to_owned(),
                branch: Some("main".to_owned()),
                index_urls: vec![],
                homepage: None,
                status: Some("active".to_owned()),
                note: None,
            }],
        };
        let changed = merge_known_lists(&mut base, &incoming);
        assert_eq!(changed, 1);
        assert!(base.sources.iter().any(|s| s.name == "local-test"));
        assert!(base.sources.iter().any(|s| s.name == "community-main"));
    }
}
