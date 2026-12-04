use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::error::DistError;

/// Compute lowercase hex SHA-256 and byte size of a file in streaming 64 KiB chunks.
pub fn sha256_file(path: &Path) -> Result<(String, u64), DistError> {
    let file = File::open(path).map_err(|e| DistError::io(path.display().to_string(), e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| DistError::io(path.display().to_string(), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((encode_hex(&hasher.finalize()), total))
}

/// Compute lowercase hex SHA-256 of an in-memory byte slice.
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    encode_hex(&hasher.finalize())
}

/// Normalize and validate a 64-char hex SHA-256 string (strips optional `sha256:` prefix).
pub fn normalize_sha256(raw: &str) -> Result<String, DistError> {
    let trimmed = raw
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| raw.trim().strip_prefix("SHA256:"))
        .unwrap_or(raw.trim());
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DistError::InvalidSha256(raw.to_owned()));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Verify a file on disk matches expected SHA-256 (and optional expected_size > 0).
pub fn verify_file_integrity(
    path: &Path,
    expected_sha256: &str,
    expected_size: Option<u64>,
) -> Result<(String, u64), DistError> {
    let expected = normalize_sha256(expected_sha256)?;
    let (actual, size) = sha256_file(path)?;
    if let Some(exp_size) = expected_size {
        if exp_size > 0 && size != exp_size {
            return Err(DistError::SizeMismatch {
                path: path.display().to_string(),
                expected: exp_size,
                actual: size,
            });
        }
    }
    if actual != expected {
        return Err(DistError::HashMismatch {
            path: path.display().to_string(),
            expected,
            actual,
        });
    }
    Ok((actual, size))
}

/// Validate a safe identifier (source name, pack id, mirror rule name).
pub fn validate_slug(slug: &str) -> Result<&str, DistError> {
    if slug.is_empty()
        || slug == "."
        || slug == ".."
        || slug.starts_with('.')
        || slug.len() > 128
        || !slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(DistError::InvalidSlug(slug.to_owned()));
    }
    Ok(slug)
}

/// Validate a safe relative path (reuses `dmc_core::pack::validate_relative_path`).
pub fn validate_rel_path(rel: &str) -> Result<std::path::PathBuf, DistError> {
    dmc_core::pack::validate_relative_path(rel).map_err(|_| DistError::UnsafePath(rel.to_owned()))
}

/// Copy a file atomically via a temporary sibling file and rename (fallback to copy+remove on Windows edge cases).
pub fn atomic_copy_file(src: &Path, dst: &Path) -> Result<(), DistError> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| DistError::io(parent.display().to_string(), e))?;
    }
    let tmp = dst.with_extension(format!(
        "{}.dmc-tmp",
        dst.extension()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
    ));
    std::fs::copy(src, &tmp).map_err(|e| DistError::io(tmp.display().to_string(), e))?;
    replace_file(&tmp, dst)
}

/// Atomically write bytes to a file via a temporary sibling file.
pub fn atomic_write_bytes(dst: &Path, bytes: &[u8]) -> Result<(), DistError> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| DistError::io(parent.display().to_string(), e))?;
    }
    let tmp = dst.with_extension("dmc-tmp");
    std::fs::write(&tmp, bytes).map_err(|e| DistError::io(tmp.display().to_string(), e))?;
    replace_file(&tmp, dst)
}

pub fn replace_file(tmp: &Path, dst: &Path) -> Result<(), DistError> {
    if let Err(err) = std::fs::rename(tmp, dst) {
        // On Windows, rename over an existing file can fail with AlreadyExists / PermissionDenied.
        if dst.exists() {
            let _ = std::fs::remove_file(dst);
            std::fs::rename(tmp, dst).map_err(|e2| {
                let _ = std::fs::remove_file(tmp);
                DistError::io(dst.display().to_string(), e2)
            })?;
        } else {
            let _ = std::fs::remove_file(tmp);
            return Err(DistError::io(dst.display().to_string(), err));
        }
    }
    Ok(())
}

/// Format current UTC wall-clock time as ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`) without extra crates.
pub fn now_utc_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_utc(secs)
}

pub fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    // Howard Hinnant's civil_from_days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Recursively collect all regular files under `root` (or `root` itself if it's a file).
pub fn collect_files_recursive(root: &Path) -> io::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    if root.is_file() {
        out.push(root.to_path_buf());
        return Ok(out);
    }
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("path does not exist: {}", root.display()),
        ));
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            let path = entry.path();
            if ft.is_dir() {
                let name = entry.file_name();
                if name == ".git" {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_bytes(b"hello world"),
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
        assert_eq!(
            normalize_sha256("SHA256:B94D27B9934D3E08A52E52D7DA7DABFAC484EFE37A5380EE9088F7ACE2EFCDE9")
                .unwrap(),
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
        assert!(normalize_sha256("not-a-hash").is_err());
    }

    #[test]
    fn slug_and_timestamp_helpers() {
        assert!(validate_slug("arknights-babel_v1.0").is_ok());
        assert!(validate_slug("../evil").is_err());
        assert!(validate_slug("a/b").is_err());
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_733_270_400), "2024-12-04T00:00:00Z");
    }
}
