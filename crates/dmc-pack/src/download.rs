use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{DistError, DownloadFailure, MirrorAttempt};
use crate::hash::{
    atomic_copy_file, normalize_sha256, replace_file, validate_rel_path, verify_file_integrity,
};
use crate::mirror::{ClientConfig, expand_urls};
use crate::schema::{ManualMirror, PackFileEntry};

/// Where a verified file was obtained from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOrigin {
    AlreadyInstalled,
    BlobCache,
    LocalGitFile(PathBuf),
    HttpMirror {
        url: String,
        resumed_from: u64,
        bytes_downloaded: u64,
    },
}

/// Detailed result of fetching a single `PackFileEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFetchReport {
    pub rel_path: String,
    pub sha256: String,
    pub size: u64,
    pub origin: FetchOrigin,
    pub attempts: Vec<MirrorAttempt>,
}

/// Fetch a single `PackFileEntry` into the verified content-addressed blob cache (`<blobs_dir>/<sha256>`).
///
/// Order of resolution:
/// 1. Existing verified file in `blobs_dir/<sha256>`
/// 2. Local git repository file at `source_repo_dir/<git_path>` (if present and hash matches)
/// 3. Ordered HTTP mirror URLs (expanded via `ClientConfig` + `adhoc_mirror_prefix`) with:
///    - Resumable `.part` downloads (`Range: bytes=<offset>-`, `206 Partial Content`)
///    - Streaming SHA-256 + size verification
///    - Automatic purge of corrupt `.part` on hash mismatch + automatic failover to next mirror
#[allow(clippy::too_many_arguments)]
pub fn fetch_to_blob_cache(
    entry: &PackFileEntry,
    pack_manual_mirrors: &[ManualMirror],
    source_repo_dir: Option<&Path>,
    blobs_dir: &Path,
    partial_dir: &Path,
    config: &ClientConfig,
    adhoc_mirror_prefix: Option<&str>,
) -> Result<(PathBuf, FileFetchReport), DistError> {
    let expected_sha = normalize_sha256(&entry.sha256)?;
    let expected_size = (entry.size > 0).then_some(entry.size);

    fs::create_dir_all(blobs_dir)
        .map_err(|e| DistError::io(blobs_dir.display().to_string(), e))?;
    fs::create_dir_all(partial_dir)
        .map_err(|e| DistError::io(partial_dir.display().to_string(), e))?;

    let blob_path = blobs_dir.join(&expected_sha);
    if blob_path.is_file() {
        if let Ok((_, size)) = verify_file_integrity(&blob_path, &expected_sha, expected_size) {
            return Ok((
                blob_path,
                FileFetchReport {
                    rel_path: entry.path.clone(),
                    sha256: expected_sha,
                    size,
                    origin: FetchOrigin::BlobCache,
                    attempts: Vec::new(),
                },
            ));
        } else {
            let _ = fs::remove_file(&blob_path);
        }
    }

    // Check Tier-1 file stored directly in the local cloned git bucket.
    if let (Some(repo_dir), Some(git_rel)) = (source_repo_dir, &entry.git_path) {
        if let Ok(safe) = validate_rel_path(git_rel) {
            let candidate = repo_dir.join(safe);
            if candidate.is_file() {
                if let Ok((_, size)) =
                    verify_file_integrity(&candidate, &expected_sha, expected_size)
                {
                    atomic_copy_file(&candidate, &blob_path)?;
                    return Ok((
                        blob_path,
                        FileFetchReport {
                            rel_path: entry.path.clone(),
                            sha256: expected_sha,
                            size,
                            origin: FetchOrigin::LocalGitFile(candidate),
                            attempts: Vec::new(),
                        },
                    ));
                }
            }
        }
    }

    let part_path = partial_dir.join(format!("{expected_sha}.part"));
    let candidates = expand_urls(&entry.urls, config, adhoc_mirror_prefix);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(config.connect_timeout_secs))
        .timeout_read(Duration::from_secs(config.read_timeout_secs))
        .build();

    let mut attempts: Vec<MirrorAttempt> = Vec::new();

    for url in candidates {
        // Inspect existing .part file for potential HTTP Range resume.
        let mut existing_len = part_len(&part_path);
        if let Some(exp) = expected_size {
            if existing_len > exp {
                let _ = fs::remove_file(&part_path);
                existing_len = 0;
            } else if existing_len == exp && exp > 0 {
                match verify_file_integrity(&part_path, &expected_sha, expected_size) {
                    Ok((_, size)) => {
                        replace_file(&part_path, &blob_path)?;
                        return Ok((
                            blob_path,
                            FileFetchReport {
                                rel_path: entry.path.clone(),
                                sha256: expected_sha,
                                size,
                                origin: FetchOrigin::BlobCache,
                                attempts,
                            },
                        ));
                    }
                    Err(_) => {
                        let _ = fs::remove_file(&part_path);
                        existing_len = 0;
                    }
                }
            }
        }

        let attempt = download_single_url(
            &agent,
            &url,
            &part_path,
            existing_len,
            &expected_sha,
            expected_size,
        );

        match attempt {
            Ok((resumed_from, bytes_written, status, final_size)) => {
                replace_file(&part_path, &blob_path)?;
                attempts.push(MirrorAttempt {
                    url: url.clone(),
                    resumed_from,
                    status: Some(status),
                    bytes_written,
                    outcome: "ok (sha256 verified)".to_owned(),
                    succeeded: true,
                });
                return Ok((
                    blob_path,
                    FileFetchReport {
                        rel_path: entry.path.clone(),
                        sha256: expected_sha,
                        size: final_size,
                        origin: FetchOrigin::HttpMirror {
                            url,
                            resumed_from,
                            bytes_downloaded: bytes_written,
                        },
                        attempts,
                    },
                ));
            }
            Err(SingleAttemptFailure {
                attempt_record,
                purge_part,
            }) => {
                if purge_part {
                    let _ = fs::remove_file(&part_path);
                }
                attempts.push(attempt_record);
            }
        }
    }

    let mut manual = entry.manual_mirrors.clone();
    for m in pack_manual_mirrors {
        if !manual.iter().any(|x| x.url == m.url) {
            manual.push(m.clone());
        }
    }

    let summary = if attempts.is_empty() {
        "no download URLs configured for this file".to_owned()
    } else {
        attempts
            .iter()
            .map(|a| format!("{} -> {}", a.url, a.outcome))
            .collect::<Vec<_>>()
            .join("; ")
    };

    Err(DistError::DownloadFailed(Box::new(DownloadFailure {
        file_path: entry.path.clone(),
        expected_sha256: expected_sha,
        expected_size: entry.size,
        attempts_count: attempts.len(),
        summary,
        attempts,
        manual_mirrors: manual,
    })))
}

struct SingleAttemptFailure {
    attempt_record: MirrorAttempt,
    purge_part: bool,
}

fn download_single_url(
    agent: &ureq::Agent,
    url: &str,
    part_path: &Path,
    mut existing_len: u64,
    expected_sha: &str,
    expected_size: Option<u64>,
) -> Result<(u64, u64, u16, u64), SingleAttemptFailure> {
    let mut retried_after_416 = false;

    loop {
        let mut req = agent.get(url);
        if existing_len > 0 {
            req = req.set("Range", &format!("bytes={existing_len}-"));
        }

        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(416, _)) if existing_len > 0 && !retried_after_416 => {
                // Local .part might already be complete or mismatched; verify then restart cleanly.
                if let Ok((_, size)) = verify_file_integrity(part_path, expected_sha, expected_size)
                {
                    return Ok((existing_len, 0, 206, size));
                }
                let _ = fs::remove_file(part_path);
                existing_len = 0;
                retried_after_416 = true;
                continue;
            }
            Err(ureq::Error::Status(code, resp)) => {
                return Err(SingleAttemptFailure {
                    attempt_record: MirrorAttempt {
                        url: url.to_owned(),
                        resumed_from: existing_len,
                        status: Some(code),
                        bytes_written: 0,
                        outcome: format!("HTTP {code} {}", resp.status_text()),
                        succeeded: false,
                    },
                    purge_part: false,
                });
            }
            Err(ureq::Error::Transport(t)) => {
                return Err(SingleAttemptFailure {
                    attempt_record: MirrorAttempt {
                        url: url.to_owned(),
                        resumed_from: existing_len,
                        status: None,
                        bytes_written: 0,
                        outcome: format!("transport error: {t}"),
                        succeeded: false,
                    },
                    purge_part: false,
                });
            }
        };

        let status = resp.status();
        let content_length: Option<u64> = resp
            .header("Content-Length")
            .and_then(|v| v.trim().parse::<u64>().ok());

        let (resumed_from, mut out_file) = if status == 206 && existing_len > 0 {
            if let Some(cr) = resp.header("Content-Range") {
                let prefix = format!("bytes {existing_len}-");
                if !cr.trim().starts_with(&prefix) {
                    return Err(SingleAttemptFailure {
                        attempt_record: MirrorAttempt {
                            url: url.to_owned(),
                            resumed_from: existing_len,
                            status: Some(status),
                            bytes_written: 0,
                            outcome: format!("unexpected Content-Range '{cr}'"),
                            succeeded: false,
                        },
                        purge_part: true,
                    });
                }
            }
            let f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(part_path)
                .map_err(|e| SingleAttemptFailure {
                    attempt_record: MirrorAttempt {
                        url: url.to_owned(),
                        resumed_from: existing_len,
                        status: Some(status),
                        bytes_written: 0,
                        outcome: format!("open .part for append failed: {e}"),
                        succeeded: false,
                    },
                    purge_part: false,
                })?;
            (existing_len, f)
        } else if status == 200 {
            let f = File::create(part_path).map_err(|e| SingleAttemptFailure {
                attempt_record: MirrorAttempt {
                    url: url.to_owned(),
                    resumed_from: 0,
                    status: Some(status),
                    bytes_written: 0,
                    outcome: format!("create .part failed: {e}"),
                    succeeded: false,
                },
                purge_part: false,
            })?;
            (0u64, f)
        } else {
            return Err(SingleAttemptFailure {
                attempt_record: MirrorAttempt {
                    url: url.to_owned(),
                    resumed_from: existing_len,
                    status: Some(status),
                    bytes_written: 0,
                    outcome: format!("unexpected HTTP status {status}"),
                    succeeded: false,
                },
                purge_part: false,
            });
        };

        let mut reader = resp.into_reader();
        let mut buf = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = out_file.write_all(&buf[..n]) {
                        return Err(SingleAttemptFailure {
                            attempt_record: MirrorAttempt {
                                url: url.to_owned(),
                                resumed_from,
                                status: Some(status),
                                bytes_written: written,
                                outcome: format!("write .part error: {e}"),
                                succeeded: false,
                            },
                            purge_part: false,
                        });
                    }
                    written += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = out_file.flush();
                    // Keep partial bytes so the next mirror can resume from `resumed_from + written`!
                    return Err(SingleAttemptFailure {
                        attempt_record: MirrorAttempt {
                            url: url.to_owned(),
                            resumed_from,
                            status: Some(status),
                            bytes_written: written,
                            outcome: format!("stream read interrupted after {written} bytes: {e}"),
                            succeeded: false,
                        },
                        purge_part: false,
                    });
                }
            }
        }
        let _ = out_file.flush();
        drop(out_file);

        // Detect truncated body when Content-Length was advertised — preserve .part for Range resume!
        if let Some(expected_body_len) = content_length {
            if written < expected_body_len {
                return Err(SingleAttemptFailure {
                    attempt_record: MirrorAttempt {
                        url: url.to_owned(),
                        resumed_from,
                        status: Some(status),
                        bytes_written: written,
                        outcome: format!(
                            "truncated stream ({written} / {expected_body_len} bytes); partial saved for resume"
                        ),
                        succeeded: false,
                    },
                    purge_part: false,
                });
            }
        }

        // Verify SHA-256 and expected size on the completed .part file.
        match verify_file_integrity(part_path, expected_sha, expected_size) {
            Ok((_, final_size)) => {
                return Ok((resumed_from, written, status, final_size));
            }
            Err(DistError::SizeMismatch { expected, actual, .. }) if actual < expected => {
                // Incomplete transfer without Content-Length; keep .part for resume if progress was made,
                // unless we resumed and still fell short on a corrupt mirror.
                let keep_for_resume = written > 0 && resumed_from == 0;
                return Err(SingleAttemptFailure {
                    attempt_record: MirrorAttempt {
                        url: url.to_owned(),
                        resumed_from,
                        status: Some(status),
                        bytes_written: written,
                        outcome: format!(
                            "incomplete download ({actual} / {expected} bytes)"
                        ),
                        succeeded: false,
                    },
                    purge_part: !keep_for_resume,
                });
            }
            Err(err) => {
                // Hash mismatch or oversized corrupt file -> MUST purge .part before next mirror!
                return Err(SingleAttemptFailure {
                    attempt_record: MirrorAttempt {
                        url: url.to_owned(),
                        resumed_from,
                        status: Some(status),
                        bytes_written: written,
                        outcome: err.to_string(),
                        succeeded: false,
                    },
                    purge_part: true,
                });
            }
        }
    }
}

fn part_len(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Materialize a verified blob into `pack_dir` (copying directly or safely extracting `.zip` when `entry.extract` is true).
pub fn materialize_blob(
    blob_path: &Path,
    entry: &PackFileEntry,
    pack_dir: &Path,
) -> Result<Vec<String>, DistError> {
    if entry.extract {
        let base_dir = match &entry.extract_dir {
            Some(sub) => pack_dir.join(validate_rel_path(sub)?),
            None => pack_dir.to_path_buf(),
        };
        extract_zip_safely(blob_path, &base_dir)
    } else {
        let rel = validate_rel_path(&entry.path)?;
        let dst = pack_dir.join(rel);
        atomic_copy_file(blob_path, &dst)?;
        Ok(vec![entry.path.clone()])
    }
}

/// Safely extract a `.zip` archive into `dest_dir`, blocking path traversal and symlinks.
pub fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<Vec<String>, DistError> {
    let file = File::open(zip_path).map_err(|e| DistError::io(zip_path.display().to_string(), e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| DistError::Archive {
        path: zip_path.to_path_buf(),
        reason: e.to_string(),
    })?;

    fs::create_dir_all(dest_dir)
        .map_err(|e| DistError::io(dest_dir.display().to_string(), e))?;

    let mut extracted = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| DistError::Archive {
            path: zip_path.to_path_buf(),
            reason: e.to_string(),
        })?;
        let raw_name = entry.name().to_owned();
        if entry.is_dir() {
            continue;
        }
        if entry.is_symlink() {
            return Err(DistError::Archive {
                path: zip_path.to_path_buf(),
                reason: format!("refusing to extract symlink entry '{raw_name}'"),
            });
        }
        let safe_rel = validate_rel_path(&raw_name)?;
        let out_path = dest_dir.join(&safe_rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| DistError::io(parent.display().to_string(), e))?;
        }
        let mut out_file =
            File::create(&out_path).map_err(|e| DistError::io(out_path.display().to_string(), e))?;
        io::copy(&mut entry, &mut out_file)
            .map_err(|e| DistError::io(out_path.display().to_string(), e))?;
        extracted.push(raw_name);
    }
    Ok(extracted)
}
