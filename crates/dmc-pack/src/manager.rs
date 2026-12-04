use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use dmc_core::ContentPack;

use crate::claim::{ClaimReport, claim_files_by_hash};
use crate::download::{FetchOrigin, FileFetchReport, fetch_to_blob_cache, materialize_blob};
use crate::error::DistError;
use crate::git_source::{load_bucket_dir, resolve_transport, sync_git_repo, sync_http_bucket};
use crate::hash::{
    atomic_write_bytes, normalize_sha256, now_utc_iso8601, validate_rel_path, validate_slug,
    verify_file_integrity,
};
use crate::known::{
    KnownSourcesList, KnownUpdateReport, fetch_known_sources_from, load_effective_known_sources,
    merge_known_lists, save_known_sources,
};
use crate::mirror::{ClientConfig, MirrorRule};
use crate::publish::{PublishOptions, PublishOutput, generate_publish_artifacts};
use crate::schema::{
    InstallStatus, InstalledPackInfo, InstalledPackRecord, PackIndexEntry, SearchFilter, SearchHit,
    SourceTransport, SubscribedSource, SubscribedSourcesFile,
};

pub const INSTALL_RECORD_FILE: &str = ".dmc-install.json";

/// Resolve the default client data directory (overridable via `DMC_DATA_DIR` or `--data-dir`).
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("DMC_DATA_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        if !local_app_data.is_empty() {
            return PathBuf::from(local_app_data).join("danmaku-companion");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("danmaku-companion");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("danmaku-companion");
        }
    }
    PathBuf::from(".dmc-data")
}

/// Options for adding a Scoop-bucket-style source.
#[derive(Debug, Clone)]
pub struct AddSourceOptions {
    pub name: String,
    /// When `None`, `name` is resolved from the known sources seed list.
    pub url: Option<String>,
    pub branch: Option<String>,
    pub transport: SourceTransport,
    pub index_urls: Vec<String>,
}

/// Summary of updating a single subscribed source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceUpdateResult {
    pub name: String,
    pub transport_used: SourceTransport,
    pub old_commit: Option<String>,
    pub new_commit: Option<String>,
    pub pack_count: usize,
}

/// Options for installing a content pack from subscribed sources.
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub pack_id: String,
    pub source: Option<String>,
    pub with_optional: bool,
    /// Restrict installation to specific relative file paths (on-demand selective download).
    pub only_files: Vec<String>,
    /// Optional one-shot mirror prefix override (e.g. `https://gh-proxy.com/`).
    pub adhoc_mirror_prefix: Option<String>,
}

impl InstallOptions {
    pub fn new(pack_id: impl Into<String>) -> Self {
        Self {
            pack_id: pack_id.into(),
            source: None,
            with_optional: false,
            only_files: Vec::new(),
            adhoc_mirror_prefix: None,
        }
    }
}

/// Result of installing a content pack.
#[derive(Debug, Clone)]
pub struct InstallReport {
    pub pack_id: String,
    pub source_name: String,
    pub version: String,
    pub install_dir: PathBuf,
    pub status: InstallStatus,
    pub files: Vec<FileFetchReport>,
    pub core_validated: bool,
}

/// High-level serverless distribution manager owning a local `<data_dir>`.
#[derive(Debug, Clone)]
pub struct PackManager {
    data_dir: PathBuf,
}

impl PackManager {
    pub fn open(data_dir: PathBuf) -> Result<Self, DistError> {
        fs::create_dir_all(&data_dir)
            .map_err(|e| DistError::io(data_dir.display().to_string(), e))?;
        Ok(Self { data_dir })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn sources_dir(&self) -> PathBuf {
        self.data_dir.join("sources")
    }

    pub fn packs_dir(&self) -> PathBuf {
        self.data_dir.join("packs")
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.data_dir.join("cache").join("blobs")
    }

    pub fn partial_dir(&self) -> PathBuf {
        self.data_dir.join("cache").join("partial")
    }

    fn sources_file(&self) -> PathBuf {
        self.data_dir.join("sources.json")
    }

    fn config_file(&self) -> PathBuf {
        self.data_dir.join("config.json")
    }

    fn known_sources_file(&self) -> PathBuf {
        self.data_dir.join("known_sources.json")
    }

    // -------------------------------------------------------------------------
    // Client config & mirror prefixes
    // -------------------------------------------------------------------------

    pub fn load_config(&self) -> Result<ClientConfig, DistError> {
        let p = self.config_file();
        if !p.is_file() {
            return Ok(ClientConfig::default());
        }
        let txt = fs::read_to_string(&p).map_err(|e| DistError::io(p.display().to_string(), e))?;
        let cfg: ClientConfig =
            serde_json::from_str(&txt).map_err(|e| DistError::json(p.display().to_string(), e))?;
        if cfg.schema_version != 1 {
            return Err(DistError::UnsupportedSchemaVersion(cfg.schema_version));
        }
        Ok(cfg)
    }

    pub fn save_config(&self, cfg: &ClientConfig) -> Result<(), DistError> {
        let p = self.config_file();
        let json = serde_json::to_string_pretty(cfg)
            .map_err(|e| DistError::json(p.display().to_string(), e))?;
        atomic_write_bytes(&p, json.as_bytes())
    }

    pub fn add_mirror_rule(&self, rule: MirrorRule) -> Result<(), DistError> {
        validate_slug(&rule.name)?;
        if rule.prepend.is_none() && rule.replace_prefix.is_none() {
            return Err(DistError::InvalidConfig(
                "mirror rule must set either 'prepend' or 'replace_prefix'".to_owned(),
            ));
        }
        let mut cfg = self.load_config()?;
        if let Some(existing) = cfg.mirror_rules.iter_mut().find(|r| r.name == rule.name) {
            *existing = rule;
        } else {
            cfg.mirror_rules.push(rule);
        }
        self.save_config(&cfg)
    }

    pub fn remove_mirror_rule(&self, name: &str) -> Result<(), DistError> {
        let mut cfg = self.load_config()?;
        let before = cfg.mirror_rules.len();
        cfg.mirror_rules.retain(|r| r.name != name);
        if cfg.mirror_rules.len() == before {
            return Err(DistError::MirrorNotFound(name.to_owned()));
        }
        self.save_config(&cfg)
    }

    pub fn set_mirror_enabled(&self, name: &str, enabled: bool) -> Result<(), DistError> {
        let mut cfg = self.load_config()?;
        let Some(rule) = cfg.mirror_rules.iter_mut().find(|r| r.name == name) else {
            return Err(DistError::MirrorNotFound(name.to_owned()));
        };
        rule.enabled = enabled;
        self.save_config(&cfg)
    }

    // -------------------------------------------------------------------------
    // Known sources seed list (serverless)
    // -------------------------------------------------------------------------

    pub fn known_sources(&self) -> Result<KnownSourcesList, DistError> {
        load_effective_known_sources(&self.known_sources_file())
    }

    /// Refresh the local known sources list without a central server:
    /// - If `from` is provided, load from that local file path or HTTP(S) URL.
    /// - Otherwise, aggregate `known_sources.json` from any subscribed source repo and any configured `seed_urls`.
    pub fn update_known_sources(&self, from: Option<&str>) -> Result<KnownUpdateReport, DistError> {
        let cfg = self.load_config()?;
        let mut current = self.known_sources()?;
        let mut updated_from = Vec::new();
        let mut changed = 0usize;

        if let Some(target) = from {
            let incoming = fetch_known_sources_from(target, &cfg)?;
            changed += merge_known_lists(&mut current, &incoming);
            updated_from.push(target.to_owned());
        } else {
            // 1. Federated gossip from subscribed local source directories.
            for src in self.source_list()? {
                let candidate = self.sources_dir().join(&src.name).join("known_sources.json");
                if candidate.is_file() {
                    let s = candidate.display().to_string();
                    if let Ok(incoming) = fetch_known_sources_from(&s, &cfg) {
                        changed += merge_known_lists(&mut current, &incoming);
                        updated_from.push(format!("source:{}", src.name));
                    }
                }
            }
            // 2. Any static seed_urls recorded in the known sources list.
            let seed_urls = current.seed_urls.clone();
            for url in seed_urls {
                if let Ok(incoming) = fetch_known_sources_from(&url, &cfg) {
                    changed += merge_known_lists(&mut current, &incoming);
                    updated_from.push(url);
                }
            }
        }

        save_known_sources(&self.known_sources_file(), &current)?;
        Ok(KnownUpdateReport {
            updated_from,
            total_known: current.sources.len(),
            added_or_updated: changed,
        })
    }

    // -------------------------------------------------------------------------
    // Subscribed sources: add / list / update / remove
    // -------------------------------------------------------------------------

    fn load_sources_file(&self) -> Result<SubscribedSourcesFile, DistError> {
        let p = self.sources_file();
        if !p.is_file() {
            return Ok(SubscribedSourcesFile {
                schema_version: 1,
                sources: Vec::new(),
            });
        }
        let txt = fs::read_to_string(&p).map_err(|e| DistError::io(p.display().to_string(), e))?;
        let data: SubscribedSourcesFile =
            serde_json::from_str(&txt).map_err(|e| DistError::json(p.display().to_string(), e))?;
        if data.schema_version != 1 {
            return Err(DistError::UnsupportedSchemaVersion(data.schema_version));
        }
        Ok(data)
    }

    fn save_sources_file(&self, data: &SubscribedSourcesFile) -> Result<(), DistError> {
        let p = self.sources_file();
        let json = serde_json::to_string_pretty(data)
            .map_err(|e| DistError::json(p.display().to_string(), e))?;
        atomic_write_bytes(&p, json.as_bytes())
    }

    pub fn source_add(&self, opts: AddSourceOptions) -> Result<SubscribedSource, DistError> {
        let name = validate_slug(&opts.name)?.to_owned();
        let mut reg = self.load_sources_file()?;
        if reg.sources.iter().any(|s| s.name == name) {
            return Err(DistError::SourceAlreadyExists(name));
        }

        let (url, branch, index_urls) = match opts.url {
            Some(u) => (u, opts.branch, opts.index_urls),
            None => {
                let known = self.known_sources()?;
                let entry = known
                    .sources
                    .into_iter()
                    .find(|k| k.name == name)
                    .ok_or_else(|| DistError::KnownSourceNotFound(name.clone()))?;
                let mut idx = opts.index_urls;
                if idx.is_empty() {
                    idx = entry.index_urls;
                }
                (entry.git_url, opts.branch.or(entry.branch), idx)
            }
        };

        let mut source = SubscribedSource {
            name: name.clone(),
            url,
            branch,
            transport: opts.transport,
            index_urls,
            added_at: now_utc_iso8601(),
            updated_at: None,
            last_commit: None,
            display_name: None,
            description: None,
            pack_count: 0,
        };

        let cfg = self.load_config()?;
        let dest = self.sources_dir().join(&name);
        if let Err(err) = self.sync_single_source(&mut source, &dest, &cfg) {
            let _ = fs::remove_dir_all(&dest);
            return Err(err);
        }

        reg.sources.push(source.clone());
        reg.sources.sort_by(|a, b| a.name.cmp(&b.name));
        self.save_sources_file(&reg)?;
        Ok(source)
    }

    pub fn source_list(&self) -> Result<Vec<SubscribedSource>, DistError> {
        Ok(self.load_sources_file()?.sources)
    }

    pub fn source_update(&self, name: Option<&str>) -> Result<Vec<SourceUpdateResult>, DistError> {
        let mut reg = self.load_sources_file()?;
        let cfg = self.load_config()?;
        let mut results = Vec::new();

        if let Some(target_name) = name {
            let src = reg
                .sources
                .iter_mut()
                .find(|s| s.name == target_name)
                .ok_or_else(|| DistError::SourceNotFound(target_name.to_owned()))?;
            let old_commit = src.last_commit.clone();
            let dest = self.sources_dir().join(&src.name);
            let used = self.sync_single_source(src, &dest, &cfg)?;
            results.push(SourceUpdateResult {
                name: src.name.clone(),
                transport_used: used,
                old_commit,
                new_commit: src.last_commit.clone(),
                pack_count: src.pack_count,
            });
        } else {
            for src in &mut reg.sources {
                let old_commit = src.last_commit.clone();
                let dest = self.sources_dir().join(&src.name);
                let used = self.sync_single_source(src, &dest, &cfg)?;
                results.push(SourceUpdateResult {
                    name: src.name.clone(),
                    transport_used: used,
                    old_commit,
                    new_commit: src.last_commit.clone(),
                    pack_count: src.pack_count,
                });
            }
        }

        self.save_sources_file(&reg)?;
        Ok(results)
    }

    pub fn source_remove(&self, name: &str) -> Result<(), DistError> {
        validate_slug(name)?;
        let mut reg = self.load_sources_file()?;
        let before = reg.sources.len();
        reg.sources.retain(|s| s.name != name);
        if reg.sources.len() == before {
            return Err(DistError::SourceNotFound(name.to_owned()));
        }
        let dest = self.sources_dir().join(name);
        if dest.exists() {
            fs::remove_dir_all(&dest).map_err(|e| DistError::io(dest.display().to_string(), e))?;
        }
        self.save_sources_file(&reg)
    }

    fn sync_single_source(
        &self,
        src: &mut SubscribedSource,
        dest: &Path,
        cfg: &ClientConfig,
    ) -> Result<SourceTransport, DistError> {
        let mode = resolve_transport(&src.url, src.transport);
        let used = match mode {
            SourceTransport::Git => match sync_git_repo(&src.url, src.branch.as_deref(), dest) {
                Ok(commit) => {
                    src.last_commit = commit;
                    SourceTransport::Git
                }
                Err(git_err) => {
                    // Fallback to static HTTP index_urls when git is unavailable or unreachable.
                    let mut synced_http = false;
                    for http_base in &src.index_urls {
                        if sync_http_bucket(http_base, dest, cfg).is_ok() {
                            src.last_commit = None;
                            synced_http = true;
                            break;
                        }
                    }
                    if synced_http {
                        SourceTransport::HttpIndex
                    } else {
                        return Err(git_err);
                    }
                }
            },
            SourceTransport::HttpIndex | SourceTransport::Auto => {
                sync_http_bucket(&src.url, dest, cfg)?;
                src.last_commit = None;
                SourceTransport::HttpIndex
            }
        };

        let (bucket_meta, entries) = load_bucket_dir(dest)?;
        if let Some(meta) = bucket_meta {
            if !meta.display_name.is_empty() {
                src.display_name = Some(meta.display_name);
            }
            if !meta.description.is_empty() {
                src.description = Some(meta.description);
            }
        }
        src.pack_count = entries.len();
        src.updated_at = Some(now_utc_iso8601());
        Ok(used)
    }

    // -------------------------------------------------------------------------
    // Catalog & Pack Operations: search / install / remove / list / claim / publish
    // -------------------------------------------------------------------------

    fn load_catalog(&self, source_filter: Option<&str>) -> Result<Vec<(String, PackIndexEntry)>, DistError> {
        let sources = self.source_list()?;
        if let Some(req_src) = source_filter {
            if !sources.iter().any(|s| s.name == req_src) {
                return Err(DistError::SourceNotFound(req_src.to_owned()));
            }
        }
        let mut catalog = Vec::new();
        for src in sources {
            if let Some(req_src) = source_filter {
                if src.name != req_src {
                    continue;
                }
            }
            let dir = self.sources_dir().join(&src.name);
            if !dir.is_dir() {
                continue;
            }
            let (_, entries) = load_bucket_dir(&dir)?;
            for entry in entries {
                catalog.push((src.name.clone(), entry));
            }
        }
        Ok(catalog)
    }

    pub fn pack_search(&self, filter: &SearchFilter) -> Result<Vec<SearchHit>, DistError> {
        let installed: BTreeMap<String, String> = self
            .pack_list()?
            .into_iter()
            .map(|p| (p.record.id, p.record.version))
            .collect();
        let catalog = self.load_catalog(filter.source.as_deref())?;
        let mut hits = Vec::new();
        for (source_name, entry) in catalog {
            if entry.matches_filter(filter) {
                let installed_version = installed.get(&entry.id).cloned();
                hits.push(SearchHit {
                    source_name,
                    entry,
                    installed_version,
                });
            }
        }
        hits.sort_by(|a, b| {
            a.entry
                .game
                .cmp(&b.entry.game)
                .then_with(|| a.entry.id.cmp(&b.entry.id))
                .then_with(|| a.source_name.cmp(&b.source_name))
        });
        Ok(hits)
    }

    pub fn pack_install(&self, opts: InstallOptions) -> Result<InstallReport, DistError> {
        let pack_id = validate_slug(&opts.pack_id)?;
        let catalog = self.load_catalog(opts.source.as_deref())?;
        let matches: Vec<(String, PackIndexEntry)> = catalog
            .into_iter()
            .filter(|(_, e)| e.id == pack_id)
            .collect();

        if matches.is_empty() {
            return Err(DistError::PackNotFound(pack_id.to_owned()));
        }
        if matches.len() > 1 {
            return Err(DistError::AmbiguousPack {
                id: pack_id.to_owned(),
                sources: matches.into_iter().map(|(s, _)| s).collect(),
            });
        }
        let (source_name, entry) = matches.into_iter().next().unwrap();

        let cfg = self.load_config()?;
        let pack_dir = self.packs_dir().join(&entry.id);
        fs::create_dir_all(&pack_dir)
            .map_err(|e| DistError::io(pack_dir.display().to_string(), e))?;
        let source_repo_dir = self.sources_dir().join(&source_name);

        let selected_files: Vec<_> = entry
            .files
            .iter()
            .filter(|f| {
                if !opts.only_files.is_empty() {
                    opts.only_files.iter().any(|want| want == &f.path)
                } else {
                    !f.optional || opts.with_optional
                }
            })
            .collect();

        let mut verified_files: BTreeMap<String, String> = BTreeMap::new();
        let mut reports: Vec<FileFetchReport> = Vec::new();
        let mut first_failure: Option<DistError> = None;
        let mut missing_files: Vec<String> = Vec::new();

        for file in selected_files {
            let norm_sha = normalize_sha256(&file.sha256)?;
            let exp_size = (file.size > 0).then_some(file.size);

            // Skip network if already installed at target path with exact matching SHA-256.
            if !file.extract {
                let dst = pack_dir.join(validate_rel_path(&file.path)?);
                if dst.is_file() {
                    if let Ok((_, size)) = verify_file_integrity(&dst, &norm_sha, exp_size) {
                        verified_files.insert(file.path.clone(), norm_sha.clone());
                        reports.push(FileFetchReport {
                            rel_path: file.path.clone(),
                            sha256: norm_sha,
                            size,
                            origin: FetchOrigin::AlreadyInstalled,
                            attempts: Vec::new(),
                        });
                        continue;
                    }
                }
            }

            match fetch_to_blob_cache(
                file,
                &entry.manual_mirrors,
                Some(&source_repo_dir),
                &self.blobs_dir(),
                &self.partial_dir(),
                &cfg,
                opts.adhoc_mirror_prefix.as_deref(),
            ) {
                Ok((blob_path, report)) => {
                    materialize_blob(&blob_path, file, &pack_dir)?;
                    verified_files.insert(file.path.clone(), norm_sha);
                    reports.push(report);
                }
                Err(err) => {
                    missing_files.push(file.path.clone());
                    if first_failure.is_none() {
                        first_failure = Some(err);
                    }
                }
            }
        }

        // Also record any required files outside `only_files` that are still absent.
        for file in &entry.files {
            if !file.optional
                && !verified_files.contains_key(&file.path)
                && !missing_files.contains(&file.path)
            {
                let norm_sha = normalize_sha256(&file.sha256)?;
                let exp_size = (file.size > 0).then_some(file.size);
                let dst = pack_dir.join(validate_rel_path(&file.path)?);
                if !file.extract
                    && dst.is_file()
                    && verify_file_integrity(&dst, &norm_sha, exp_size).is_ok()
                {
                    verified_files.insert(file.path.clone(), norm_sha);
                } else {
                    missing_files.push(file.path.clone());
                }
            }
        }

        let status = if missing_files.is_empty() {
            InstallStatus::Complete
        } else {
            InstallStatus::Partial
        };

        let record = InstalledPackRecord {
            schema_version: 1,
            id: entry.id.clone(),
            name: entry.name.clone(),
            game: entry.game.clone(),
            kind: entry.kind,
            story_or_mode: entry.story_or_mode.clone(),
            version: entry.version.clone(),
            source_name: source_name.clone(),
            status,
            installed_at: now_utc_iso8601(),
            verified_files,
            missing_files,
        };
        write_install_record(&pack_dir, &record)?;

        if let Some(err) = first_failure {
            return Err(err);
        }

        let mut core_validated = false;
        if status == InstallStatus::Complete && pack_dir.join("manifest.json").is_file() {
            let loaded = ContentPack::load_dir(&pack_dir)?;
            loaded.validate_assets()?;
            core_validated = true;
        }

        Ok(InstallReport {
            pack_id: entry.id,
            source_name,
            version: entry.version,
            install_dir: pack_dir,
            status,
            files: reports,
            core_validated,
        })
    }

    pub fn pack_remove(&self, pack_id: &str) -> Result<PathBuf, DistError> {
        let id = validate_slug(pack_id)?;
        let dir = self.packs_dir().join(id);
        if !dir.exists() {
            return Err(DistError::InstalledPackNotFound(id.to_owned()));
        }
        fs::remove_dir_all(&dir).map_err(|e| DistError::io(dir.display().to_string(), e))?;
        Ok(dir)
    }

    pub fn pack_list(&self) -> Result<Vec<InstalledPackInfo>, DistError> {
        let root = self.packs_dir();
        if !root.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&root).map_err(|e| DistError::io(root.display().to_string(), e))?
        {
            let entry = entry.map_err(|e| DistError::io(root.display().to_string(), e))?;
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let rec_path = dir.join(INSTALL_RECORD_FILE);
            if rec_path.is_file() {
                let txt = fs::read_to_string(&rec_path)
                    .map_err(|e| DistError::io(rec_path.display().to_string(), e))?;
                let record: InstalledPackRecord = serde_json::from_str(&txt)
                    .map_err(|e| DistError::json(rec_path.display().to_string(), e))?;
                out.push(InstalledPackInfo { record, dir });
            }
        }
        out.sort_by(|a, b| a.record.id.cmp(&b.record.id));
        Ok(out)
    }

    pub fn pack_claim(
        &self,
        inputs: &[PathBuf],
        target_pack: Option<&str>,
    ) -> Result<ClaimReport, DistError> {
        let catalog = self.load_catalog(None)?;
        let now = now_utc_iso8601();
        claim_files_by_hash(
            inputs,
            target_pack,
            &catalog,
            &self.blobs_dir(),
            &self.packs_dir(),
            write_install_record,
            &now,
        )
    }

    pub fn pack_publish(&self, opts: &PublishOptions) -> Result<PublishOutput, DistError> {
        generate_publish_artifacts(opts)
    }
}

fn write_install_record(pack_dir: &Path, record: &InstalledPackRecord) -> Result<(), DistError> {
    let rec_path = pack_dir.join(INSTALL_RECORD_FILE);
    let json = serde_json::to_string_pretty(record)
        .map_err(|e| DistError::json(rec_path.display().to_string(), e))?;
    atomic_write_bytes(&rec_path, json.as_bytes())
}
