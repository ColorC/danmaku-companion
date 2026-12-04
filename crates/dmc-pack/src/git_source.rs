use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::error::DistError;
use crate::hash::{atomic_write_bytes, collect_files_recursive, normalize_sha256, validate_rel_path, validate_slug};
use crate::mirror::{ClientConfig, expand_urls};
use crate::schema::{BucketManifest, PackIndexEntry, SourceTransport};

/// Detect whether `raw` points to a local git repository (standard working tree or bare repo).
pub fn is_local_git_repo(raw: &str) -> bool {
    let p = Path::new(raw);
    if !p.exists() || !p.is_dir() {
        return false;
    }
    p.join(".git").exists() || (p.join("HEAD").is_file() && p.join("objects").is_dir())
}

/// Resolve `SourceTransport::Auto` to a concrete transport mode.
pub fn resolve_transport(url: &str, requested: SourceTransport) -> SourceTransport {
    match requested {
        SourceTransport::Git => SourceTransport::Git,
        SourceTransport::HttpIndex => SourceTransport::HttpIndex,
        SourceTransport::Auto => {
            if is_local_git_repo(url)
                || url.ends_with(".git")
                || url.starts_with("git://")
                || url.starts_with("ssh://")
                || url.starts_with("file://")
            {
                SourceTransport::Git
            } else if (url.starts_with("http://") || url.starts_with("https://"))
                && (url.ends_with('/') || url.ends_with("/bucket.json"))
            {
                SourceTransport::HttpIndex
            } else {
                SourceTransport::Git
            }
        }
    }
}

fn run_git(args: &[&str], cwd: Option<&Path>) -> Result<String, DistError> {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    // Preserve exact byte-for-byte blobs on Windows so SHA-256 verification of Tier-1 Git files
    // is never broken by `core.autocrlf=true` line-ending conversion.
    cmd.args(["-c", "core.autocrlf=false", "-c", "core.eol=lf"]);
    cmd.args(args);
    let output = cmd.output().map_err(|e| DistError::GitFailed {
        args: args.join(" "),
        stderr: format!("failed to spawn git: {e}"),
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        return Err(DistError::GitFailed {
            args: args.join(" "),
            stderr: if stderr.is_empty() { stdout } else { stderr },
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Clone or update a Scoop-bucket-style Git repository into `dest_dir`, returning short HEAD commit.
pub fn sync_git_repo(
    url: &str,
    branch: Option<&str>,
    dest_dir: &Path,
) -> Result<Option<String>, DistError> {
    let is_remote_http = url.starts_with("http://") || url.starts_with("https://");
    if !dest_dir.join(".git").exists() {
        if dest_dir.exists() {
            fs::remove_dir_all(dest_dir)
                .map_err(|e| DistError::io(dest_dir.display().to_string(), e))?;
        }
        if let Some(parent) = dest_dir.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| DistError::io(parent.display().to_string(), e))?;
        }

        let dest_str = dest_dir.to_string_lossy().to_string();
        let mut args: Vec<&str> = vec!["clone", "--no-tags"];
        if is_remote_http {
            args.push("--depth");
            args.push("1");
        }
        if let Some(b) = branch {
            args.push("--branch");
            args.push(b);
        }
        args.push(url);
        args.push(&dest_str);

        if let Err(err) = run_git(&args, None) {
            if is_remote_http {
                // Retry without `--depth 1` for dumb HTTP remotes that reject shallow clones.
                let mut fallback: Vec<&str> = vec!["clone", "--no-tags"];
                if let Some(b) = branch {
                    fallback.push("--branch");
                    fallback.push(b);
                }
                fallback.push(url);
                fallback.push(&dest_str);
                run_git(&fallback, None).map_err(|_| err)?;
            } else {
                return Err(err);
            }
        }
        let _ = run_git(&["config", "core.autocrlf", "false"], Some(dest_dir));
    } else {
        if let Some(b) = branch {
            run_git(&["fetch", "--prune", "origin", b], Some(dest_dir))?;
            let target = format!("origin/{b}");
            if run_git(&["reset", "--hard", &target], Some(dest_dir)).is_err() {
                run_git(&["reset", "--hard", "FETCH_HEAD"], Some(dest_dir))?;
            }
        } else {
            run_git(&["fetch", "--prune", "origin"], Some(dest_dir))?;
            let target = run_git(
                &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
                Some(dest_dir),
            )
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "FETCH_HEAD".to_owned());
            if run_git(&["reset", "--hard", &target], Some(dest_dir)).is_err() {
                run_git(&["reset", "--hard", "FETCH_HEAD"], Some(dest_dir))?;
            }
        }
        let _ = run_git(&["clean", "-fd"], Some(dest_dir));
    }

    let head = run_git(&["rev-parse", "--short", "HEAD"], Some(dest_dir)).ok();
    Ok(head)
}

/// Sync a bucket index over plain static HTTP(S) without requiring `git`.
pub fn sync_http_bucket(
    base_url: &str,
    dest_dir: &Path,
    config: &ClientConfig,
) -> Result<(), DistError> {
    let normalized_base = base_url
        .trim()
        .trim_end_matches("/bucket.json")
        .trim_end_matches('/');
    let bucket_url = format!("{normalized_base}/bucket.json");
    let bucket_text = fetch_text_with_mirrors(&bucket_url, config)?;
    let manifest: BucketManifest =
        serde_json::from_str(&bucket_text).map_err(|e| DistError::json(bucket_url.clone(), e))?;
    if manifest.schema_version != 1 {
        return Err(DistError::UnsupportedSchemaVersion(manifest.schema_version));
    }

    if dest_dir.exists() {
        fs::remove_dir_all(dest_dir)
            .map_err(|e| DistError::io(dest_dir.display().to_string(), e))?;
    }
    fs::create_dir_all(dest_dir)
        .map_err(|e| DistError::io(dest_dir.display().to_string(), e))?;
    atomic_write_bytes(&dest_dir.join("bucket.json"), bucket_text.as_bytes())?;

    for rel in &manifest.packs {
        let safe_rel = validate_rel_path(rel)?;
        let url_rel = rel.trim_start_matches("./").replace('\\', "/");
        let pack_url = format!("{normalized_base}/{url_rel}");
        let pack_text = fetch_text_with_mirrors(&pack_url, config)?;
        // Validate JSON before saving.
        let _: PackIndexEntry =
            serde_json::from_str(&pack_text).map_err(|e| DistError::json(pack_url.clone(), e))?;
        atomic_write_bytes(&dest_dir.join(safe_rel), pack_text.as_bytes())?;
    }

    // Optional federated known_sources.json hosted alongside bucket.json (best-effort).
    let known_url = format!("{normalized_base}/known_sources.json");
    if let Ok(known_text) = fetch_text_with_mirrors(&known_url, config) {
        let _ = atomic_write_bytes(&dest_dir.join("known_sources.json"), known_text.as_bytes());
    }

    Ok(())
}

fn fetch_text_with_mirrors(url: &str, config: &ClientConfig) -> Result<String, DistError> {
    let candidates = expand_urls(&[url.to_owned()], config, None);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(config.connect_timeout_secs))
        .timeout_read(Duration::from_secs(config.read_timeout_secs))
        .build();
    let mut last_err = None;
    for cand in candidates {
        match agent.get(&cand).call() {
            Ok(resp) => match resp.into_string() {
                Ok(s) => return Ok(s),
                Err(e) => {
                    last_err = Some(DistError::HttpFailed {
                        url: cand,
                        reason: e.to_string(),
                    });
                }
            },
            Err(e) => {
                last_err = Some(DistError::HttpFailed {
                    url: cand,
                    reason: e.to_string(),
                });
            }
        }
    }
    Err(last_err.unwrap_or_else(|| DistError::HttpFailed {
        url: url.to_owned(),
        reason: "no reachable candidate URL".to_owned(),
    }))
}

/// Load `bucket.json` (if present) and all declarative `PackIndexEntry` files from a synced source directory.
pub fn load_bucket_dir(dir: &Path) -> Result<(Option<BucketManifest>, Vec<PackIndexEntry>), DistError> {
    let bucket_path = dir.join("bucket.json");
    let manifest = if bucket_path.is_file() {
        let txt = fs::read_to_string(&bucket_path)
            .map_err(|e| DistError::io(bucket_path.display().to_string(), e))?;
        let m: BucketManifest = serde_json::from_str(&txt)
            .map_err(|e| DistError::json(bucket_path.display().to_string(), e))?;
        if m.schema_version != 1 {
            return Err(DistError::UnsupportedSchemaVersion(m.schema_version));
        }
        Some(m)
    } else {
        None
    };

    let mut json_paths: Vec<PathBuf> = Vec::new();
    if let Some(m) = &manifest {
        if !m.packs.is_empty() {
            for rel in &m.packs {
                let safe = validate_rel_path(rel)?;
                json_paths.push(dir.join(safe));
            }
        } else {
            let packs_dir = dir.join(validate_rel_path(&m.packs_dir)?);
            if packs_dir.is_dir() {
                for p in collect_files_recursive(&packs_dir)
                    .map_err(|e| DistError::io(packs_dir.display().to_string(), e))?
                {
                    if p.extension().and_then(|s| s.to_str()) == Some("json") {
                        json_paths.push(p);
                    }
                }
            }
        }
    } else {
        let packs_dir = dir.join("packs");
        if packs_dir.is_dir() {
            for p in collect_files_recursive(&packs_dir)
                .map_err(|e| DistError::io(packs_dir.display().to_string(), e))?
            {
                if p.extension().and_then(|s| s.to_str()) == Some("json") {
                    json_paths.push(p);
                }
            }
        }
    }

    let mut entries = Vec::with_capacity(json_paths.len());
    for path in json_paths {
        let txt = fs::read_to_string(&path)
            .map_err(|e| DistError::io(path.display().to_string(), e))?;
        let mut entry: PackIndexEntry = serde_json::from_str(&txt)
            .map_err(|e| DistError::json(path.display().to_string(), e))?;
        validate_pack_index_entry(&mut entry)?;
        entries.push(entry);
    }

    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((manifest, entries))
}

/// Validate safety and schema invariants of a `PackIndexEntry` and normalize its SHA-256 fields.
pub fn validate_pack_index_entry(entry: &mut PackIndexEntry) -> Result<(), DistError> {
    if entry.schema_version != 1 {
        return Err(DistError::UnsupportedSchemaVersion(entry.schema_version));
    }
    validate_slug(&entry.id)?;
    for f in &mut entry.files {
        validate_rel_path(&f.path)?;
        f.sha256 = normalize_sha256(&f.sha256)?;
        if let Some(gp) = &f.git_path {
            validate_rel_path(gp)?;
        }
        if let Some(ed) = &f.extract_dir {
            validate_rel_path(ed)?;
        }
    }
    Ok(())
}
