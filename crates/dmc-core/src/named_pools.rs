//! Generic field-keyed named danmaku pools for entity-aware formulaic rules.
//!
//! Completely game-agnostic: maps `(namespace, key)` (e.g. `("operator", "麦哲伦")` or
//! `("stage", "JT8-3")`) to weighted [`WeightedDanmaku`] pools loaded from a pack or external JSON.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::pack::PackError;
use crate::trigger::WeightedDanmaku;

fn default_schema_version() -> u32 {
    1
}

/// Serializable bundle of named danmaku pools grouped by `(namespace -> key -> choices)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NamedPoolBundle {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub game: String,
    #[serde(default)]
    pub pools: BTreeMap<String, BTreeMap<String, Vec<WeightedDanmaku>>>,
}

impl NamedPoolBundle {
    pub fn is_empty(&self) -> bool {
        self.pools
            .values()
            .all(|ns| ns.values().all(|choices| choices.is_empty()))
    }

    pub fn load_file(path: &Path) -> Result<Self, PackError> {
        let text = fs::read_to_string(path).map_err(|source| PackError::Io {
            path: path.display().to_string(),
            source,
        })?;
        let bundle: Self = serde_json::from_str(&text).map_err(|source| PackError::Json {
            path: path.display().to_string(),
            source,
        })?;
        if bundle.schema_version != 1 {
            return Err(PackError::UnsupportedSchemaVersion(bundle.schema_version));
        }
        Ok(bundle)
    }

    pub fn save_file(&self, path: &Path) -> Result<(), PackError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| PackError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|source| PackError::Json {
            path: path.display().to_string(),
            source,
        })?;
        fs::write(path, json).map_err(|source| PackError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Ok(())
    }

    pub fn total_pools(&self) -> usize {
        self.pools
            .values()
            .map(|ns| ns.values().filter(|v| !v.is_empty()).count())
            .sum()
    }
}

/// Runtime store for named pools plus per-pool recent-draw anti-repeat rotation.
#[derive(Debug, Default, Clone)]
pub struct NamedPoolStore {
    pools: HashMap<String, HashMap<String, Vec<WeightedDanmaku>>>,
    recent_draws: HashMap<(String, String), VecDeque<String>>,
}

impl NamedPoolStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Merge all pools from a [`NamedPoolBundle`] (newer bundle overrides matching keys).
    pub fn merge_bundle(&mut self, bundle: &NamedPoolBundle) {
        for (ns, keys) in &bundle.pools {
            let ns_map = self.pools.entry(ns.clone()).or_default();
            for (key, choices) in keys {
                if !choices.is_empty() {
                    ns_map.insert(key.clone(), choices.clone());
                }
            }
        }
    }

    pub fn insert_pool(
        &mut self,
        namespace: impl Into<String>,
        key: impl Into<String>,
        choices: Vec<WeightedDanmaku>,
    ) {
        self.pools
            .entry(namespace.into())
            .or_default()
            .insert(key.into(), choices);
    }

    pub fn get(&self, namespace: &str, key: &str) -> Option<&[WeightedDanmaku]> {
        self.pools
            .get(namespace)
            .and_then(|ns| ns.get(key))
            .map(Vec::as_slice)
            .filter(|slice| !slice.is_empty())
    }

    pub fn has_nonempty(&self, namespace: &str, key: &str) -> bool {
        self.get(namespace, key).is_some()
    }

    pub fn is_recently_drawn(&self, namespace: &str, key: &str, text: &str) -> bool {
        self.recent_draws
            .get(&(namespace.to_owned(), key.to_owned()))
            .is_some_and(|dq| dq.iter().any(|t| t == text))
    }

    pub fn record_draw(&mut self, namespace: &str, key: &str, text: &str, max_history: usize) {
        if max_history == 0 {
            return;
        }
        let dq = self
            .recent_draws
            .entry((namespace.to_owned(), key.to_owned()))
            .or_default();
        if let Some(pos) = dq.iter().position(|t| t == text) {
            dq.remove(pos);
        }
        dq.push_back(text.to_owned());
        while dq.len() > max_history {
            dq.pop_front();
        }
    }

    pub fn clear_recent(&mut self) {
        self.recent_draws.clear();
    }
}
