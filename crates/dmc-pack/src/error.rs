use std::path::PathBuf;
use thiserror::Error;

use crate::schema::ManualMirror;

/// Details about a single mirror URL attempt during download.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MirrorAttempt {
    pub url: String,
    pub resumed_from: u64,
    pub status: Option<u16>,
    pub bytes_written: u64,
    pub outcome: String,
    pub succeeded: bool,
}

/// Detailed context returned when all download mirrors fail for a file.
#[derive(Debug, Clone)]
pub struct DownloadFailure {
    pub file_path: String,
    pub expected_sha256: String,
    pub expected_size: u64,
    pub attempts_count: usize,
    pub summary: String,
    pub attempts: Vec<MirrorAttempt>,
    pub manual_mirrors: Vec<ManualMirror>,
}

#[derive(Debug, Error)]
pub enum DistError {
    #[error("I/O error at '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON parse/serialize error at '{path}': {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("content pack error: {0}")]
    CorePack(#[from] dmc_core::PackError),

    #[error("invalid identifier '{0}': only ASCII letters, digits, '.', '_', '-' are allowed")]
    InvalidSlug(String),

    #[error("unsafe relative path '{0}'")]
    UnsafePath(String),

    #[error("invalid sha256 hex digest '{0}'")]
    InvalidSha256(String),

    #[error("unsupported schema_version {0}")]
    UnsupportedSchemaVersion(u32),

    #[error("source '{0}' already exists")]
    SourceAlreadyExists(String),

    #[error("source '{0}' not found")]
    SourceNotFound(String),

    #[error("known source '{0}' not found in seed list")]
    KnownSourceNotFound(String),

    #[error("pack '{0}' not found in subscribed sources")]
    PackNotFound(String),

    #[error("installed pack '{0}' not found")]
    InstalledPackNotFound(String),

    #[error("pack '{id}' exists in multiple sources ({sources:?}); specify --source")]
    AmbiguousPack { id: String, sources: Vec<String> },

    #[error("git command failed ({args}): {stderr}")]
    GitFailed { args: String, stderr: String },

    #[error("HTTP request failed for '{url}': {reason}")]
    HttpFailed { url: String, reason: String },

    #[error(
        "failed to fetch file '{}' (expected sha256={}) after {} attempt(s): {}",
        .0.file_path,
        .0.expected_sha256,
        .0.attempts_count,
        .0.summary
    )]
    DownloadFailed(Box<DownloadFailure>),

    #[error("SHA-256 mismatch for '{path}': expected {expected}, got {actual}")]
    HashMismatch {
        path: String,
        expected: String,
        actual: String,
    },

    #[error("size mismatch for '{path}': expected {expected} bytes, got {actual} bytes")]
    SizeMismatch {
        path: String,
        expected: u64,
        actual: u64,
    },

    #[error("archive extraction error for '{path}': {reason}")]
    Archive { path: PathBuf, reason: String },

    #[error("mirror rule '{0}' not found")]
    MirrorNotFound(String),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
}

impl DistError {
    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    pub fn json(path: impl Into<String>, source: serde_json::Error) -> Self {
        Self::Json {
            path: path.into(),
            source,
        }
    }
}
