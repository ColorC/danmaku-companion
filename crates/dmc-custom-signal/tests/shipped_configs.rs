//! Every memory-trigger config shipped in the repo parses and targets no anti-cheat client.

use std::path::PathBuf;

use dmc_custom_signal::memory::{MemorySourceConfig, DENIED_PROCESSES};

#[test]
fn shipped_memory_configs_parse_and_avoid_denied_processes() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut checked = 0;
    for dir in ["config/memory_triggers", "docs/results/r1"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if dir.ends_with("r1") && !name.ends_with("-memory-config.json") {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let cfg = MemorySourceConfig::load(&path).unwrap_or_else(|e| panic!("{e}"));
            assert!(!DENIED_PROCESSES.contains(&cfg.process.to_ascii_lowercase().as_str()));
            checked += 1;
        }
    }
    assert!(checked >= 1, "no shipped memory configs found");
}
