use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::download::materialize_blob;
use crate::error::DistError;
use crate::hash::{
    atomic_copy_file, collect_files_recursive, normalize_sha256, sha256_file, validate_rel_path,
    verify_file_integrity,
};
use crate::schema::{InstallStatus, InstalledPackRecord, PackFileEntry, PackIndexEntry};

/// One user-provided file that matched a pack file entry by SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedMatch {
    pub input_path: PathBuf,
    pub pack_id: String,
    pub source_name: String,
    pub target_rel_path: String,
    pub sha256: String,
    pub size: u64,
    pub pack_completed: bool,
    pub remaining_missing: Vec<String>,
}

/// One user-provided file whose SHA-256 did not match any known pack file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmatchedFile {
    pub input_path: PathBuf,
    pub sha256: String,
    pub size: u64,
}

/// Result of claiming manually downloaded/dropped files by SHA-256.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimReport {
    pub matched: Vec<ClaimedMatch>,
    pub unmatched: Vec<UnmatchedFile>,
    pub completed_packs: Vec<String>,
}

/// Match user-supplied files/directories by SHA-256 against available pack indices,
/// cache verified blobs, materialize into target pack directories, and finalize completed packs.
pub fn claim_files_by_hash(
    inputs: &[PathBuf],
    target_pack_id: Option<&str>,
    catalog: &[(String, PackIndexEntry)],
    blobs_dir: &Path,
    packs_dir: &Path,
    write_install_record: impl Fn(&Path, &InstalledPackRecord) -> Result<(), DistError>,
    now_iso: &str,
) -> Result<ClaimReport, DistError> {
    std::fs::create_dir_all(blobs_dir)
        .map_err(|e| DistError::io(blobs_dir.display().to_string(), e))?;
    std::fs::create_dir_all(packs_dir)
        .map_err(|e| DistError::io(packs_dir.display().to_string(), e))?;

    // Build lookup map: sha256 -> Vec<(source_name, &PackIndexEntry, &PackFileEntry)>
    let mut hash_index: BTreeMap<String, Vec<(&str, &PackIndexEntry, &PackFileEntry)>> =
        BTreeMap::new();
    for (src_name, entry) in catalog {
        if let Some(target) = target_pack_id {
            if entry.id != target {
                continue;
            }
        }
        for file in &entry.files {
            if let Ok(norm) = normalize_sha256(&file.sha256) {
                hash_index
                    .entry(norm)
                    .or_default()
                    .push((src_name.as_str(), entry, file));
            }
        }
    }

    // Collect all individual files from inputs (supporting both single files and dragged folders).
    let mut candidate_files = Vec::new();
    for input in inputs {
        let files = collect_files_recursive(input)
            .map_err(|e| DistError::io(input.display().to_string(), e))?;
        candidate_files.extend(files);
    }

    let mut report = ClaimReport::default();
    let mut touched_packs: BTreeMap<String, (&str, &PackIndexEntry)> = BTreeMap::new();
    let mut raw_matches: Vec<(PathBuf, String, String, String, String, u64)> = Vec::new();

    for path in candidate_files {
        let (sha, size) = sha256_file(&path)?;
        if let Some(targets) = hash_index.get(&sha) {
            let blob_path = blobs_dir.join(&sha);
            if !blob_path.is_file() {
                atomic_copy_file(&path, &blob_path)?;
            }
            for (src_name, pack_entry, file_entry) in targets {
                if file_entry.size > 0 && file_entry.size != size {
                    continue;
                }
                let pack_dir = packs_dir.join(&pack_entry.id);
                std::fs::create_dir_all(&pack_dir)
                    .map_err(|e| DistError::io(pack_dir.display().to_string(), e))?;
                materialize_blob(&blob_path, file_entry, &pack_dir)?;
                touched_packs.insert(pack_entry.id.clone(), (*src_name, *pack_entry));
                raw_matches.push((
                    path.clone(),
                    pack_entry.id.clone(),
                    (*src_name).to_owned(),
                    file_entry.path.clone(),
                    sha.clone(),
                    size,
                ));
            }
        } else {
            report.unmatched.push(UnmatchedFile {
                input_path: path,
                sha256: sha,
                size,
            });
        }
    }

    // Reconcile every touched pack: materialize any other already-cached blobs and update install record.
    let mut pack_states: BTreeMap<String, (bool, Vec<String>)> = BTreeMap::new();
    let mut completed_set = BTreeSet::new();

    for (pack_id, (src_name, pack_entry)) in touched_packs {
        let pack_dir = packs_dir.join(&pack_id);
        let mut verified_files = BTreeMap::new();
        let mut missing_files = Vec::new();

        for file_entry in &pack_entry.files {
            let norm_sha = normalize_sha256(&file_entry.sha256)?;
            let exp_size = (file_entry.size > 0).then_some(file_entry.size);

            let blob_path = blobs_dir.join(&norm_sha);
            let mut satisfied = false;

            if !file_entry.extract {
                let dst = pack_dir.join(validate_rel_path(&file_entry.path)?);
                if dst.is_file() && verify_file_integrity(&dst, &norm_sha, exp_size).is_ok() {
                    satisfied = true;
                } else if blob_path.is_file()
                    && verify_file_integrity(&blob_path, &norm_sha, exp_size).is_ok()
                {
                    materialize_blob(&blob_path, file_entry, &pack_dir)?;
                    satisfied = true;
                }
            } else if blob_path.is_file()
                && verify_file_integrity(&blob_path, &norm_sha, exp_size).is_ok()
            {
                materialize_blob(&blob_path, file_entry, &pack_dir)?;
                satisfied = true;
            }

            if satisfied {
                verified_files.insert(file_entry.path.clone(), norm_sha);
            } else if !file_entry.optional {
                missing_files.push(file_entry.path.clone());
            }
        }

        let is_complete = missing_files.is_empty();
        if is_complete && pack_dir.join("manifest.json").is_file() {
            // Validate full dmc-core ContentPack consistency when manifest is present.
            let loaded = dmc_core::ContentPack::load_dir(&pack_dir)?;
            loaded.validate_assets()?;
        }

        let record = InstalledPackRecord {
            schema_version: 1,
            id: pack_entry.id.clone(),
            name: pack_entry.name.clone(),
            game: pack_entry.game.clone(),
            kind: pack_entry.kind,
            story_or_mode: pack_entry.story_or_mode.clone(),
            version: pack_entry.version.clone(),
            source_name: src_name.to_owned(),
            status: if is_complete {
                InstallStatus::Complete
            } else {
                InstallStatus::Partial
            },
            installed_at: now_iso.to_owned(),
            verified_files,
            missing_files: missing_files.clone(),
        };
        write_install_record(&pack_dir, &record)?;

        if is_complete {
            completed_set.insert(pack_id.clone());
        }
        pack_states.insert(pack_id, (is_complete, missing_files));
    }

    for (input_path, pack_id, source_name, target_rel_path, sha256, size) in raw_matches {
        let (pack_completed, remaining_missing) = pack_states
            .get(&pack_id)
            .cloned()
            .unwrap_or((false, Vec::new()));
        report.matched.push(ClaimedMatch {
            input_path,
            pack_id,
            source_name,
            target_rel_path,
            sha256,
            size,
            pack_completed,
            remaining_missing,
        });
    }
    report.completed_packs = completed_set.into_iter().collect();

    Ok(report)
}
