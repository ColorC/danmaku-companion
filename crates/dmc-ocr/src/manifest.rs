use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const DEFAULT_MANIFEST_JSON: &str = include_str!("../models/manifest.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelFileEntry {
    pub role: String,
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelManifest {
    pub family: String,
    pub source: String,
    pub license: String,
    pub files: Vec<ModelFileEntry>,
}

impl ModelManifest {
    pub fn default_ppocrv5() -> Result<Self> {
        serde_json::from_str(DEFAULT_MANIFEST_JSON).context("failed to parse bundled OCR manifest")
    }

    pub fn verify_dir(&self, dir: &Path, require_det: bool) -> Result<()> {
        for entry in &self.files {
            if entry.role == "det" && !require_det {
                continue;
            }
            let path = dir.join(&entry.name);
            if !path.is_file() {
                bail!("missing OCR model file: {}", path.display());
            }
            let actual = sha256_hex(&path)?;
            if !actual.eq_ignore_ascii_case(&entry.sha256) {
                bail!(
                    "SHA-256 mismatch for {}: expected={}, actual={}",
                    path.display(),
                    entry.sha256,
                    actual
                );
            }
        }
        Ok(())
    }
}

pub fn sha256_hex(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}
