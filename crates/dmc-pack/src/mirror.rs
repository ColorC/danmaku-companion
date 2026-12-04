use std::collections::HashSet;

use serde::{Deserialize, Serialize};

fn default_schema_version() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

fn default_connect_timeout() -> u64 {
    15
}

fn default_read_timeout() -> u64 {
    60
}

/// Configurable URL mirror rewriting rule (e.g. GitHub release/raw reverse proxy prefix).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorRule {
    pub name: String,
    /// URL prefixes to match (empty means match any `http://` or `https://` URL).
    #[serde(default)]
    pub match_prefixes: Vec<String>,
    /// Prepend this prefix to matching URLs (e.g. `"https://gh-proxy.com/"`).
    #[serde(default)]
    pub prepend: Option<String>,
    /// Alternatively, replace the matched prefix with this target prefix.
    #[serde(default)]
    pub replace_prefix: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Smaller number is tried earlier.
    #[serde(default)]
    pub priority: i32,
}

impl MirrorRule {
    pub fn apply(&self, url: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return None;
        }

        if self.match_prefixes.is_empty() {
            if let Some(prepend) = &self.prepend {
                return prepend_url(prepend, url);
            }
            return None;
        }

        for prefix in &self.match_prefixes {
            if let Some(rest) = url.strip_prefix(prefix.as_str()) {
                if let Some(rep) = &self.replace_prefix {
                    let rewritten = format!("{rep}{rest}");
                    if rewritten != url {
                        return Some(rewritten);
                    }
                    return None;
                }
                if let Some(prepend) = &self.prepend {
                    return prepend_url(prepend, url);
                }
            }
        }
        None
    }
}

fn prepend_url(prefix: &str, url: &str) -> Option<String> {
    let p = prefix.trim();
    if p.is_empty() || url.starts_with(p) {
        return None;
    }
    let rewritten = if p.ends_with('/') {
        format!("{p}{url}")
    } else {
        format!("{p}/{url}")
    };
    Some(rewritten)
}

/// Client-level distribution settings persisted at `<data_dir>/config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub mirror_rules: Vec<MirrorRule>,
    /// Automatically add a `cdn.jsdelivr.net/gh/...` candidate for `raw.githubusercontent.com` URLs.
    #[serde(default = "default_true")]
    pub github_raw_to_jsdelivr: bool,
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_secs: u64,
    #[serde(default = "default_read_timeout")]
    pub read_timeout_secs: u64,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            mirror_rules: Vec::new(),
            github_raw_to_jsdelivr: true,
            connect_timeout_secs: default_connect_timeout(),
            read_timeout_secs: default_read_timeout(),
        }
    }
}

/// Rewrite a `raw.githubusercontent.com/<owner>/<repo>/<ref>/<path>` URL to jsDelivr CDN.
pub fn github_raw_to_jsdelivr(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://raw.githubusercontent.com/")?;
    let mut parts = rest.splitn(4, '/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    let git_ref = parts.next()?;
    let path = parts.next()?;
    if owner.is_empty() || repo.is_empty() || git_ref.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!(
        "https://cdn.jsdelivr.net/gh/{owner}/{repo}@{git_ref}/{path}"
    ))
}

/// Expand raw mirror URLs by applying ad-hoc CLI mirror prefix, enabled config rules, and jsDelivr rewrite.
/// Rewritten mirror candidates are tried first, with original URLs kept as fallbacks.
pub fn expand_urls(
    raw_urls: &[String],
    config: &ClientConfig,
    adhoc_prefix: Option<&str>,
) -> Vec<String> {
    let mut rules: Vec<&MirrorRule> = config.mirror_rules.iter().filter(|r| r.enabled).collect();
    rules.sort_by_key(|r| r.priority);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |u: String| {
        if !u.is_empty() && seen.insert(u.clone()) {
            out.push(u);
        }
    };

    for url in raw_urls {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            continue;
        }
        // 1. Ad-hoc CLI mirror prefix has highest priority.
        if let Some(adhoc) = adhoc_prefix {
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                if let Some(rewritten) = prepend_url(adhoc, trimmed) {
                    push_unique(rewritten);
                }
            }
        }
        // 2. Enabled mirror rules in priority order.
        for rule in &rules {
            if let Some(rewritten) = rule.apply(trimmed) {
                push_unique(rewritten);
            }
        }
        // 3. Optional GitHub Raw -> jsDelivr acceleration.
        if config.github_raw_to_jsdelivr {
            if let Some(cdn) = github_raw_to_jsdelivr(trimmed) {
                push_unique(cdn);
            }
        }
        // 4. Original URL as fallback.
        push_unique(trimmed.to_owned());
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_urls_applies_replace_prepend_and_jsdelivr_in_order() {
        let cfg = ClientConfig {
            mirror_rules: vec![
                MirrorRule {
                    name: "local-replace".to_owned(),
                    match_prefixes: vec!["https://github.com/".to_owned()],
                    prepend: None,
                    replace_prefix: Some("http://127.0.0.1:9000/gh/".to_owned()),
                    enabled: true,
                    priority: 5,
                },
                MirrorRule {
                    name: "disabled-rule".to_owned(),
                    match_prefixes: vec!["https://github.com/".to_owned()],
                    prepend: Some("https://should-not-appear.example/".to_owned()),
                    replace_prefix: None,
                    enabled: false,
                    priority: 1,
                },
            ],
            github_raw_to_jsdelivr: true,
            ..Default::default()
        };

        let urls = expand_urls(
            &[
                "https://github.com/org/repo/releases/download/v1/a.wav".to_owned(),
                "https://raw.githubusercontent.com/org/repo/main/data/r.json".to_owned(),
            ],
            &cfg,
            Some("https://adhoc.example/"),
        );

        assert_eq!(
            urls[0],
            "https://adhoc.example/https://github.com/org/repo/releases/download/v1/a.wav"
        );
        assert_eq!(
            urls[1],
            "http://127.0.0.1:9000/gh/org/repo/releases/download/v1/a.wav"
        );
        assert_eq!(
            urls[2],
            "https://github.com/org/repo/releases/download/v1/a.wav"
        );
        assert!(urls.contains(&"https://cdn.jsdelivr.net/gh/org/repo@main/data/r.json".to_owned()));
        assert!(!urls.iter().any(|u| u.contains("should-not-appear")));
    }
}
