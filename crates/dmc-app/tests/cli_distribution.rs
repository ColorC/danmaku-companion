use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use dmc_pack::hash::sha256_bytes;
use dmc_pack::{BucketManifest, FileTier, ManualMirror, PackFileEntry, PackIndexEntry, PackKind};
use tempfile::TempDir;

enum Route {
    Good(Vec<u8>),
    Bad(Vec<u8>),
    Dead(u16),
}

struct MiniHttp {
    addr: String,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MiniHttp {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let r_bg = Arc::clone(&routes);
        let s_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !s_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let r = Arc::clone(&r_bg);
                        thread::spawn(move || serve_once(stream, &r));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            routes,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, p: &str) -> String {
        format!("{}{}", self.addr, p)
    }

    fn route(&self, p: &str, r: Route) {
        self.routes.lock().unwrap().insert(p.to_owned(), r);
    }
}

impl Drop for MiniHttp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve_once(mut stream: TcpStream, routes: &Arc<Mutex<HashMap<String, Route>>>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
    }
    let route = routes.lock().unwrap().get(&path).map(|r| match r {
        Route::Good(b) => (200, b.clone()),
        Route::Bad(b) => (200, b.clone()),
        Route::Dead(c) => (*c, Vec::new()),
    });
    match route {
        Some((code, body)) => {
            let hdr = format!(
                "HTTP/1.1 {code} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&body);
        }
        None => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}

fn git(args: &[&str], cwd: Option<&Path>) {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let out = cmd.args(args).output().unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn dmc(data_dir: &Path, args: &[&str]) -> (bool, String, String) {
    let bin = env!("CARGO_BIN_EXE_dmc");
    let out = Command::new(bin)
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .expect("run dmc binary");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn cli_end_to_end_source_pack_failover_claim_and_publish() {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("bucket.git");
    let work = tmp.path().join("work");
    let data_dir = tmp.path().join("dmc-data");
    let downloads = tmp.path().join("downloads");
    let pub_out = tmp.path().join("publish-out");
    fs::create_dir_all(&downloads).unwrap();

    // Prepare local bare git bucket.
    git(&["init", "--bare", &bare.to_string_lossy()], None);
    git(
        &["clone", &bare.to_string_lossy(), &work.to_string_lossy()],
        None,
    );
    git(&["config", "user.name", "CLI Test"], Some(&work));
    git(&["config", "user.email", "cli@local.test"], Some(&work));

    let bucket = BucketManifest {
        schema_version: 1,
        name: "cli-bucket".to_owned(),
        display_name: "CLI 全链路测试源".to_owned(),
        description: "本机 bare git + HTTP 静态服务".to_owned(),
        homepage: None,
        maintainers: vec!["tester".to_owned()],
        updated_at: Some("2026-12-04T00:00:00Z".to_owned()),
        packs_dir: "packs".to_owned(),
        packs: Vec::new(),
    };
    fs::write(
        work.join("bucket.json"),
        serde_json::to_string_pretty(&bucket).unwrap(),
    )
    .unwrap();
    git(&["add", "-A"], Some(&work));
    git(&["commit", "-m", "init empty bucket"], Some(&work));
    git(&["push", "origin", "HEAD"], Some(&work));

    // 1. dmc source known + source add + source list
    let (ok, stdout, stderr) = dmc(&data_dir, &["source", "known"]);
    assert!(ok, "source known failed: {stderr}");
    assert!(stdout.contains("community-main"));

    let (ok, stdout, stderr) = dmc(
        &data_dir,
        &["source", "add", "my-src", &bare.to_string_lossy()],
    );
    assert!(ok, "source add failed: {stderr}");
    assert!(stdout.contains("my-src"));

    let (ok, stdout, stderr) = dmc(&data_dir, &["source", "list"]);
    assert!(ok, "source list failed: {stderr}");
    assert!(stdout.contains("my-src"));

    // 2. Push two packs into bare git repo:
    //    - pack A (`cli-failover-pack`): dead mirror (503) + bad hash + good mirror
    //    - pack B (`cli-claim-pack`): only dead mirror + manual netdisk mirror -> completed via `dmc pack claim`
    let http = MiniHttp::start();
    let audio_good = b"RIFF$\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\"V\0\0D\xac\0\0\x02\0\x10\0data\0\0\0\0hello-audio-payload".to_vec();
    let mut audio_bad = audio_good.clone();
    audio_bad[0] = b'X';
    http.route("/dead.wav", Route::Dead(503));
    http.route("/bad.wav", Route::Bad(audio_bad));
    http.route("/good.wav", Route::Good(audio_good.clone()));

    let manifest_a = r#"{
  "schema_version": 1,
  "id": "cli-failover-pack",
  "name": "CLI 容灾测试包",
  "version": "1.0.0",
  "game": "arknights",
  "license": "MIT",
  "tracks": { "rules": "rules.json", "voice": "voice.jsonl" }
}"#
    .as_bytes();
    let rules_bytes = b"[]";
    let voice_bytes = br#"{"story_id":"s1","line_index":1,"asset":"assets/v.wav"}"#;

    fs::create_dir_all(work.join("data/cli-failover-pack")).unwrap();
    fs::write(work.join("data/cli-failover-pack/manifest.json"), manifest_a).unwrap();
    fs::write(work.join("data/cli-failover-pack/rules.json"), rules_bytes).unwrap();
    fs::write(work.join("data/cli-failover-pack/voice.jsonl"), voice_bytes).unwrap();

    let manifest_b = r#"{
  "schema_version": 1,
  "id": "cli-claim-pack",
  "name": "CLI 手动认领包",
  "version": "1.0.0",
  "game": "arknights",
  "license": "MIT",
  "tracks": { "rules": "rules.json", "voice": "voice.jsonl" }
}"#
    .as_bytes();
    fs::create_dir_all(work.join("data/cli-claim-pack")).unwrap();
    fs::write(work.join("data/cli-claim-pack/manifest.json"), manifest_b).unwrap();
    fs::write(work.join("data/cli-claim-pack/rules.json"), rules_bytes).unwrap();
    fs::write(work.join("data/cli-claim-pack/voice.jsonl"), voice_bytes).unwrap();

    fs::create_dir_all(work.join("packs/arknights")).unwrap();
    let entry_a = PackIndexEntry {
        schema_version: 1,
        id: "cli-failover-pack".to_owned(),
        name: "CLI 容灾测试包".to_owned(),
        game: "arknights".to_owned(),
        kind: PackKind::VoicePack,
        story_or_mode: "测试剧情".to_owned(),
        version: "1.0.0".to_owned(),
        description: "包含坏镜像与哈希失败重试".to_owned(),
        authors: vec!["tester".to_owned()],
        tags: vec!["failover".to_owned()],
        license: "MIT".to_owned(),
        sources: Vec::new(),
        files: vec![
            PackFileEntry {
                path: "manifest.json".to_owned(),
                tier: FileTier::Git,
                size: manifest_a.len() as u64,
                sha256: sha256_bytes(manifest_a),
                urls: Vec::new(),
                git_path: Some("data/cli-failover-pack/manifest.json".to_owned()),
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "rules.json".to_owned(),
                tier: FileTier::Git,
                size: rules_bytes.len() as u64,
                sha256: sha256_bytes(rules_bytes),
                urls: Vec::new(),
                git_path: Some("data/cli-failover-pack/rules.json".to_owned()),
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "voice.jsonl".to_owned(),
                tier: FileTier::Git,
                size: voice_bytes.len() as u64,
                sha256: sha256_bytes(voice_bytes),
                urls: Vec::new(),
                git_path: Some("data/cli-failover-pack/voice.jsonl".to_owned()),
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "assets/v.wav".to_owned(),
                tier: FileTier::Release,
                size: audio_good.len() as u64,
                sha256: sha256_bytes(&audio_good),
                urls: vec![
                    http.url("/dead.wav"),
                    http.url("/bad.wav"),
                    http.url("/good.wav"),
                ],
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
        ],
        manual_mirrors: Vec::new(),
    };

    let audio_claim = b"RIFF(\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\"V\0\0D\xac\0\0\x02\0\x10\0data\x04\0\0\0CLM!".to_vec();
    let entry_b = PackIndexEntry {
        schema_version: 1,
        id: "cli-claim-pack".to_owned(),
        name: "CLI 手动认领包".to_owned(),
        game: "arknights".to_owned(),
        kind: PackKind::VoicePack,
        story_or_mode: "网盘认领剧情".to_owned(),
        version: "1.0.0".to_owned(),
        description: "手动拖入按哈希认领".to_owned(),
        authors: vec!["tester".to_owned()],
        tags: vec!["claim".to_owned()],
        license: "MIT".to_owned(),
        sources: Vec::new(),
        files: vec![
            PackFileEntry {
                path: "manifest.json".to_owned(),
                tier: FileTier::Git,
                size: manifest_b.len() as u64,
                sha256: sha256_bytes(manifest_b),
                urls: Vec::new(),
                git_path: Some("data/cli-claim-pack/manifest.json".to_owned()),
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "rules.json".to_owned(),
                tier: FileTier::Git,
                size: rules_bytes.len() as u64,
                sha256: sha256_bytes(rules_bytes),
                urls: Vec::new(),
                git_path: Some("data/cli-claim-pack/rules.json".to_owned()),
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "voice.jsonl".to_owned(),
                tier: FileTier::Git,
                size: voice_bytes.len() as u64,
                sha256: sha256_bytes(voice_bytes),
                urls: Vec::new(),
                git_path: Some("data/cli-claim-pack/voice.jsonl".to_owned()),
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "assets/v.wav".to_owned(),
                tier: FileTier::Release,
                size: audio_claim.len() as u64,
                sha256: sha256_bytes(&audio_claim),
                urls: vec![http.url("/dead.wav")],
                git_path: None,
                manual_mirrors: vec![ManualMirror {
                    provider: "lanzou".to_owned(),
                    url: "https://example.invalid/claim-file".to_owned(),
                    code: Some("1234".to_owned()),
                    filename: Some("v.wav".to_owned()),
                    note: None,
                }],
                extract: false,
                extract_dir: None,
                optional: false,
            },
        ],
        manual_mirrors: Vec::new(),
    };

    fs::write(
        work.join("packs/arknights/cli-failover-pack.json"),
        serde_json::to_string_pretty(&entry_a).unwrap(),
    )
    .unwrap();
    fs::write(
        work.join("packs/arknights/cli-claim-pack.json"),
        serde_json::to_string_pretty(&entry_b).unwrap(),
    )
    .unwrap();
    git(&["add", "-A"], Some(&work));
    git(&["commit", "-m", "add two test packs"], Some(&work));
    git(&["push", "origin", "HEAD"], Some(&work));

    // 3. dmc source update -> dmc pack search -> dmc pack install (failover + bad hash retry)
    let (ok, stdout, stderr) = dmc(&data_dir, &["source", "update"]);
    assert!(ok, "source update failed: {stderr}");
    assert!(stdout.contains("共 2 个内容包"));

    let (ok, stdout, stderr) = dmc(&data_dir, &["pack", "search", "--game", "arknights"]);
    assert!(ok, "pack search failed: {stderr}");
    assert!(stdout.contains("cli-failover-pack"));
    assert!(stdout.contains("cli-claim-pack"));

    let (ok, stdout, stderr) = dmc(&data_dir, &["pack", "install", "cli-failover-pack"]);
    assert!(
        ok,
        "pack install failover failed:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(stdout.contains("已跳过失败镜像"));
    assert!(stdout.contains("SHA-256 mismatch"));
    assert!(stdout.contains("dmc-core 完整性校验通过"));

    // Confirm installed pack passes `dmc inspect-pack` directly!
    let installed_a = data_dir.join("packs/cli-failover-pack");
    let (ok, stdout, stderr) = dmc(&data_dir, &["inspect-pack", &installed_a.to_string_lossy()]);
    assert!(
        ok,
        "inspect-pack on installed pack failed:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(stdout.contains("内容包校验通过"));

    // 4. Install pack B -> fails with manual mirror hint -> claim renamed file -> completes!
    let (ok, stdout, stderr) = dmc(&data_dir, &["pack", "install", "cli-claim-pack"]);
    let combined = format!("{stdout}\n{stderr}");
    assert!(!ok, "expected online install to fail on dead mirror");
    assert!(
        combined.contains("dmc pack claim"),
        "expected claim hint in output: {combined}"
    );
    assert!(
        combined.contains("1234"),
        "expected manual mirror code in output: {combined}"
    );

    let manual_file = downloads.join("random_browser_download_xyz.bin");
    fs::write(&manual_file, &audio_claim).unwrap();

    let (ok, stdout, stderr) = dmc(
        &data_dir,
        &["pack", "claim", &manual_file.to_string_lossy()],
    );
    assert!(ok, "pack claim failed: {stderr}");
    assert!(stdout.contains("cli-claim-pack"));
    assert!(stdout.contains("内容包已齐备完成安装"));

    // 5. dmc pack list + pack publish + pack remove
    let (ok, stdout, stderr) = dmc(&data_dir, &["pack", "list"]);
    assert!(ok, "pack list failed: {stderr}");
    assert!(stdout.contains("cli-failover-pack"));
    assert!(stdout.contains("cli-claim-pack"));

    let (ok, stdout, stderr) = dmc(
        &data_dir,
        &[
            "pack",
            "publish",
            &installed_a.to_string_lossy(),
            "--out",
            &pub_out.to_string_lossy(),
            "--repo",
            "demo-user/demo-bucket",
        ],
    );
    assert!(ok, "pack publish failed: {stderr}");
    assert!(stdout.contains("绝不自动上传"));
    assert!(pub_out.join("packs/arknights/cli-failover-pack.json").is_file());
    assert!(pub_out.join("upload-checklist.json").is_file());
    assert!(pub_out.join("UPLOAD_STEPS.md").is_file());

    let (ok, stdout, stderr) = dmc(&data_dir, &["pack", "remove", "cli-failover-pack"]);
    assert!(ok, "pack remove failed: {stderr}");
    assert!(stdout.contains("已卸载内容包"));
    assert!(!installed_a.exists());
}
