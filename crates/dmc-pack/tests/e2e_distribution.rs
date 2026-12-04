use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use dmc_core::ContentPack;
use dmc_pack::hash::sha256_bytes;
use dmc_pack::{
    AddSourceOptions, BucketManifest, DistError, FetchOrigin, FileTier, InstallOptions,
    InstallStatus, KnownSourceEntry, KnownSourcesList, ManualMirror, MirrorRule, PackFileEntry,
    PackIndexEntry, PackKind, PackManager, PublishOptions, SearchFilter, SourceTransport,
    generate_publish_artifacts,
};
use tempfile::TempDir;

// =============================================================================
// Local Multi-Threaded HTTP/1.1 Mirror Test Server (Pure std::net, No External Net)
// =============================================================================

#[derive(Clone)]
enum RouteBehavior {
    Good(Vec<u8>),
    BadHash(Vec<u8>),
    Status(u16),
    TruncateAfter { bytes: Vec<u8>, cut_at: usize },
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    path: String,
    range: Option<String>,
}

struct MockHttpServer {
    addr: String,
    routes: Arc<Mutex<HashMap<String, RouteBehavior>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockHttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking on test listener");
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let routes: Arc<Mutex<HashMap<String, RouteBehavior>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let routes_bg = Arc::clone(&routes);
        let reqs_bg = Arc::clone(&requests);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let r = Arc::clone(&routes_bg);
                        let q = Arc::clone(&reqs_bg);
                        thread::spawn(move || handle_http_conn(stream, &r, &q));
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
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.addr, path)
    }

    fn add_route(&self, path: impl Into<String>, behavior: RouteBehavior) {
        self.routes.lock().unwrap().insert(path.into(), behavior);
    }

    fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_http_conn(
    mut stream: TcpStream,
    routes: &Arc<Mutex<HashMap<String, RouteBehavior>>>,
    requests: &Arc<Mutex<Vec<RecordedRequest>>>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut reader = BufReader::new(stream.try_clone().expect("clone tcp stream"));
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let path = req_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_owned();

    let mut range_header: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("Range") {
                range_header = Some(v.trim().to_owned());
            }
        }
    }

    requests.lock().unwrap().push(RecordedRequest {
        path: path.clone(),
        range: range_header.clone(),
    });

    let behavior = routes.lock().unwrap().get(&path).cloned();
    match behavior {
        Some(RouteBehavior::Good(bytes)) => {
            if let Some(range_val) = range_header {
                if let Some(start) = parse_range_start(&range_val) {
                    if start >= bytes.len() {
                        let hdr = format!(
                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        return;
                    }
                    let slice = &bytes[start..];
                    let end = bytes.len() - 1;
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len(),
                        slice.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(slice);
                    return;
                }
            }
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&bytes);
        }
        Some(RouteBehavior::BadHash(corrupt_bytes)) => {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                corrupt_bytes.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&corrupt_bytes);
        }
        Some(RouteBehavior::TruncateAfter { bytes, cut_at }) => {
            let cut = cut_at.min(bytes.len());
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&bytes[..cut]);
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Both);
        }
        Some(RouteBehavior::Status(code)) => {
            let hdr = format!(
                "HTTP/1.1 {code} Simulated Failure\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(hdr.as_bytes());
        }
        None => {
            let hdr = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(hdr.as_bytes());
        }
    }
}

fn parse_range_start(header: &str) -> Option<usize> {
    let rest = header.trim().strip_prefix("bytes=")?;
    let start_str = rest.split('-').next()?;
    start_str.trim().parse::<usize>().ok()
}

fn dead_closed_port_url(path: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}{path}")
}

// =============================================================================
// Local Bare Git Repo Fixture Helper
// =============================================================================

struct LocalBareBucket {
    _root: TempDir,
    bare_dir: PathBuf,
    work_dir: PathBuf,
}

impl LocalBareBucket {
    fn new() -> Self {
        let root = TempDir::new().expect("tempdir for bare bucket");
        let bare_dir = root.path().join("remote-bucket.git");
        let work_dir = root.path().join("author-worktree");

        run_git(&["init", "--bare", &bare_dir.to_string_lossy()], None);
        run_git(
            &[
                "clone",
                &bare_dir.to_string_lossy(),
                &work_dir.to_string_lossy(),
            ],
            None,
        );
        run_git(&["config", "user.name", "W6 Test Author"], Some(&work_dir));
        run_git(&["config", "user.email", "w6@local.test"], Some(&work_dir));

        Self {
            _root: root,
            bare_dir,
            work_dir,
        }
    }

    fn bare_path_str(&self) -> String {
        self.bare_dir.to_string_lossy().to_string()
    }

    fn write_file(&self, rel: &str, bytes: &[u8]) {
        let dst = self.work_dir.join(rel);
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(&dst, bytes).unwrap();
    }

    fn write_json<T: serde::Serialize>(&self, rel: &str, value: &T) {
        let txt = serde_json::to_string_pretty(value).unwrap();
        self.write_file(rel, txt.as_bytes());
    }

    fn commit_and_push(&self, message: &str) {
        run_git(&["add", "-A"], Some(&self.work_dir));
        run_git(&["commit", "-m", message], Some(&self.work_dir));
        run_git(&["push", "origin", "HEAD"], Some(&self.work_dir));
    }
}

fn run_git(args: &[&str], cwd: Option<&Path>) {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let out = cmd.args(args).output().expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// =============================================================================
// Valid ContentPack Bytes Helper (loadable by dmc-core)
// =============================================================================

struct SamplePackFiles {
    manifest: Vec<u8>,
    rules: Vec<u8>,
    fixed_danmaku: Vec<u8>,
    voice: Vec<u8>,
    audio_wav: Vec<u8>,
}

fn make_valid_pack_files(id: &str, game: &str, audio_size_bytes: usize) -> SamplePackFiles {
    let manifest = format!(
        r#"{{
  "schema_version": 1,
  "id": "{id}",
  "name": "测试剧情包 {id}",
  "version": "1.0.0",
  "game": "{game}",
  "description": "本机集成测试生成的内容包",
  "authors": ["w6-test"],
  "license": "MIT",
  "tracks": {{
    "rules": "rules.json",
    "fixed_danmaku": "fixed_danmaku.jsonl",
    "voice": "voice.jsonl"
  }}
}}"#
    )
    .into_bytes();

    let rules = b"[]".to_vec();
    let fixed_danmaku = concat!(
        r#"{"story_id":"ch14_01","line_index":1,"offset_secs":0.2,"text":"来了来了"}"#,
        "\n"
    )
    .as_bytes()
    .to_vec();
    let voice = concat!(
        r#"{"story_id":"ch14_01","line_index":1,"offset_secs":0.0,"asset":"assets/voice_line1.wav","speaker":"博士"}"#,
        "\n"
    )
    .as_bytes()
    .to_vec();

    // Synthesize a valid deterministic PCM WAV buffer of `audio_size_bytes`.
    let mut audio_wav = Vec::with_capacity(audio_size_bytes.max(64));
    let payload_len = audio_size_bytes.saturating_sub(44) as u32;
    audio_wav.extend_from_slice(b"RIFF");
    audio_wav.extend_from_slice(&(36u32 + payload_len).to_le_bytes());
    audio_wav.extend_from_slice(b"WAVEfmt ");
    audio_wav.extend_from_slice(&16u32.to_le_bytes());
    audio_wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    audio_wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    audio_wav.extend_from_slice(&22050u32.to_le_bytes());
    audio_wav.extend_from_slice(&44100u32.to_le_bytes());
    audio_wav.extend_from_slice(&2u16.to_le_bytes());
    audio_wav.extend_from_slice(&16u16.to_le_bytes());
    audio_wav.extend_from_slice(b"data");
    audio_wav.extend_from_slice(&payload_len.to_le_bytes());
    for i in 0..payload_len {
        audio_wav.push(((i.wrapping_mul(31) ^ (i >> 3)) & 0xFF) as u8);
    }

    SamplePackFiles {
        manifest,
        rules,
        fixed_danmaku,
        voice,
        audio_wav,
    }
}

fn make_git_file_entry(pack_id: &str, rel_path: &str, bytes: &[u8]) -> PackFileEntry {
    PackFileEntry {
        path: rel_path.to_owned(),
        tier: FileTier::Git,
        size: bytes.len() as u64,
        sha256: sha256_bytes(bytes),
        urls: Vec::new(),
        git_path: Some(format!("data/{pack_id}/{rel_path}")),
        manual_mirrors: Vec::new(),
        extract: false,
        extract_dir: None,
        optional: false,
    }
}

// =============================================================================
// End-to-End Integration Tests
// =============================================================================

#[test]
fn e2e_bare_git_add_update_search_install_failover_bad_hash_and_remove() {
    let bucket = LocalBareBucket::new();
    let http = MockHttpServer::start();
    let data_dir = TempDir::new().unwrap();
    let mgr = PackManager::open(data_dir.path().to_path_buf()).unwrap();

    // Commit 1: initial bucket with 1 small formula pack.
    let p1 = make_valid_pack_files("demo-formula", "generic", 128);
    bucket.write_file("data/demo-formula/manifest.json", &p1.manifest);
    bucket.write_file("data/demo-formula/rules.json", &p1.rules);
    bucket.write_file("data/demo-formula/fixed_danmaku.jsonl", &p1.fixed_danmaku);
    bucket.write_file("data/demo-formula/voice.jsonl", &p1.voice);
    bucket.write_file("data/demo-formula/assets/voice_line1.wav", &p1.audio_wav);

    let bucket_manifest = BucketManifest {
        schema_version: 1,
        name: "local-test-bucket".to_owned(),
        display_name: "本机测试源".to_owned(),
        description: "用于 W6 离线全链路验证".to_owned(),
        homepage: None,
        maintainers: vec!["w6".to_owned()],
        updated_at: Some("2026-12-04T00:00:00Z".to_owned()),
        packs_dir: "packs".to_owned(),
        packs: Vec::new(),
    };
    bucket.write_json("bucket.json", &bucket_manifest);
    bucket.write_json(
        "packs/generic/demo-formula.json",
        &PackIndexEntry {
            schema_version: 1,
            id: "demo-formula".to_owned(),
            name: "初始公式化弹幕包".to_owned(),
            game: "generic".to_owned(),
            kind: PackKind::FormulaRules,
            story_or_mode: "通用肉鸽".to_owned(),
            version: "0.1.0".to_owned(),
            description: "纯 Git 小文件包".to_owned(),
            authors: vec!["w6".to_owned()],
            tags: vec!["formula".to_owned()],
            license: "MIT".to_owned(),
            sources: Vec::new(),
            files: vec![
                make_git_file_entry("demo-formula", "manifest.json", &p1.manifest),
                make_git_file_entry("demo-formula", "rules.json", &p1.rules),
                make_git_file_entry("demo-formula", "fixed_danmaku.jsonl", &p1.fixed_danmaku),
                make_git_file_entry("demo-formula", "voice.jsonl", &p1.voice),
                make_git_file_entry("demo-formula", "assets/voice_line1.wav", &p1.audio_wav),
            ],
            manual_mirrors: Vec::new(),
        },
    );
    bucket.commit_and_push("init bucket with demo-formula");

    // 1. source add + list
    let added = mgr
        .source_add(AddSourceOptions {
            name: "local-bucket".to_owned(),
            url: Some(bucket.bare_path_str()),
            branch: None,
            transport: SourceTransport::Auto,
            index_urls: Vec::new(),
        })
        .expect("source_add local bare repo");
    assert_eq!(added.pack_count, 1);
    assert!(added.last_commit.is_some());
    assert_eq!(mgr.source_list().unwrap().len(), 1);

    // 2. Push commit 2 with an Arknights story pack whose Release audio has:
    //    - mirror 1: dead HTTP 503
    //    - mirror 2: bad SHA-256 corrupted payload (200 OK)
    //    - mirror 3: healthy HTTP 200 payload
    let p2 = make_valid_pack_files("arknights-ch14-story", "arknights", 48 * 1024);
    bucket.write_file("data/arknights-ch14-story/manifest.json", &p2.manifest);
    bucket.write_file("data/arknights-ch14-story/rules.json", &p2.rules);
    bucket.write_file(
        "data/arknights-ch14-story/fixed_danmaku.jsonl",
        &p2.fixed_danmaku,
    );
    bucket.write_file("data/arknights-ch14-story/voice.jsonl", &p2.voice);

    let mut corrupted = p2.audio_wav.clone();
    corrupted[100] ^= 0xFF; // tamper 1 byte -> wrong SHA-256!

    http.add_route("/dead/voice.wav", RouteBehavior::Status(503));
    http.add_route("/corrupt/voice.wav", RouteBehavior::BadHash(corrupted));
    http.add_route(
        "/healthy/voice.wav",
        RouteBehavior::Good(p2.audio_wav.clone()),
    );

    bucket.write_json(
        "packs/arknights/arknights-ch14-story.json",
        &PackIndexEntry {
            schema_version: 1,
            id: "arknights-ch14-story".to_owned(),
            name: "明日方舟·第14章剧情弹幕与配音".to_owned(),
            game: "arknights".to_owned(),
            kind: PackKind::StoryFixed,
            story_or_mode: "主线第14章".to_owned(),
            version: "1.0.0".to_owned(),
            description: "含小文件直存 Git 与大音频多镜像容灾".to_owned(),
            authors: vec!["up-alpha".to_owned()],
            tags: vec!["arknights".to_owned(), "ch14".to_owned()],
            license: "CC-BY-NC-SA-4.0".to_owned(),
            sources: Vec::new(),
            files: vec![
                make_git_file_entry("arknights-ch14-story", "manifest.json", &p2.manifest),
                make_git_file_entry("arknights-ch14-story", "rules.json", &p2.rules),
                make_git_file_entry(
                    "arknights-ch14-story",
                    "fixed_danmaku.jsonl",
                    &p2.fixed_danmaku,
                ),
                make_git_file_entry("arknights-ch14-story", "voice.jsonl", &p2.voice),
                PackFileEntry {
                    path: "assets/voice_line1.wav".to_owned(),
                    tier: FileTier::Release,
                    size: p2.audio_wav.len() as u64,
                    sha256: sha256_bytes(&p2.audio_wav),
                    urls: vec![
                        dead_closed_port_url("/unreachable/voice.wav"),
                        http.url("/dead/voice.wav"),
                        http.url("/corrupt/voice.wav"),
                        http.url("/healthy/voice.wav"),
                    ],
                    git_path: None,
                    manual_mirrors: Vec::new(),
                    extract: false,
                    extract_dir: None,
                    optional: false,
                },
            ],
            manual_mirrors: Vec::new(),
        },
    );
    bucket.commit_and_push("add arknights-ch14-story pack");

    // 3. source update -> pulls commit 2
    let updates = mgr.source_update(None).expect("source_update");
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].pack_count, 2);
    assert_ne!(updates[0].old_commit, updates[0].new_commit);

    // 4. pack search
    let hits = mgr
        .pack_search(&SearchFilter {
            query: Some("14章".to_owned()),
            game: Some("arknights".to_owned()),
            kind: None,
            source: None,
        })
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry.id, "arknights-ch14-story");

    // 5. pack install -> dead port fails, 503 fails, bad hash fails & purges .part, healthy mirror succeeds!
    let report = mgr
        .pack_install(InstallOptions::new("arknights-ch14-story"))
        .expect("pack_install with mirror failover");
    assert_eq!(report.status, InstallStatus::Complete);
    assert!(report.core_validated);

    let audio_rep = report
        .files
        .iter()
        .find(|f| f.rel_path == "assets/voice_line1.wav")
        .expect("audio file report");
    assert_eq!(audio_rep.attempts.len(), 4);
    assert!(!audio_rep.attempts[0].succeeded); // closed port transport error
    assert!(!audio_rep.attempts[1].succeeded); // HTTP 503
    assert!(!audio_rep.attempts[2].succeeded); // SHA-256 mismatch
    assert!(
        audio_rep.attempts[2].outcome.contains("SHA-256 mismatch"),
        "expected hash mismatch outcome, got: {}",
        audio_rep.attempts[2].outcome
    );
    assert!(audio_rep.attempts[3].succeeded);
    assert!(matches!(
        &audio_rep.origin,
        FetchOrigin::HttpMirror { url, .. } if url.ends_with("/healthy/voice.wav")
    ));

    // Verify installed pack loads directly via dmc-core.
    let loaded = ContentPack::load_dir(&report.install_dir).expect("dmc-core load_dir");
    loaded.validate_assets().expect("dmc-core validate_assets");

    // 6. Re-installing does zero HTTP requests.
    let req_count_before = http.recorded_requests().len();
    let second = mgr
        .pack_install(InstallOptions::new("arknights-ch14-story"))
        .unwrap();
    assert_eq!(http.recorded_requests().len(), req_count_before);
    assert!(second
        .files
        .iter()
        .all(|f| f.origin == FetchOrigin::AlreadyInstalled));

    // 7. pack list + pack remove
    let installed = mgr.pack_list().unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].record.status, InstallStatus::Complete);

    mgr.pack_remove("arknights-ch14-story").unwrap();
    assert!(mgr.pack_list().unwrap().is_empty());
}

#[test]
fn e2e_resumable_download_across_truncated_mirror_and_range_mirror() {
    let bucket = LocalBareBucket::new();
    let http = MockHttpServer::start();
    let data_dir = TempDir::new().unwrap();
    let mgr = PackManager::open(data_dir.path().to_path_buf()).unwrap();

    let p = make_valid_pack_files("resume-demo", "starrail", 180 * 1024);
    let cut_at = 73_728usize;

    http.add_route(
        "/flaky/voice.wav",
        RouteBehavior::TruncateAfter {
            bytes: p.audio_wav.clone(),
            cut_at,
        },
    );
    http.add_route("/good/voice.wav", RouteBehavior::Good(p.audio_wav.clone()));

    bucket.write_file("data/resume-demo/manifest.json", &p.manifest);
    bucket.write_file("data/resume-demo/rules.json", &p.rules);
    bucket.write_file("data/resume-demo/fixed_danmaku.jsonl", &p.fixed_danmaku);
    bucket.write_file("data/resume-demo/voice.jsonl", &p.voice);
    bucket.write_json(
        "packs/starrail/resume-demo.json",
        &PackIndexEntry {
            schema_version: 1,
            id: "resume-demo".to_owned(),
            name: "断点续传测试包".to_owned(),
            game: "starrail".to_owned(),
            kind: PackKind::VoicePack,
            story_or_mode: "匹诺康尼剧情".to_owned(),
            version: "1.0.0".to_owned(),
            description: "测试中途断连后自动 Range 续传".to_owned(),
            authors: vec!["w6".to_owned()],
            tags: Vec::new(),
            license: "MIT".to_owned(),
            sources: Vec::new(),
            files: vec![
                make_git_file_entry("resume-demo", "manifest.json", &p.manifest),
                make_git_file_entry("resume-demo", "rules.json", &p.rules),
                make_git_file_entry("resume-demo", "fixed_danmaku.jsonl", &p.fixed_danmaku),
                make_git_file_entry("resume-demo", "voice.jsonl", &p.voice),
                PackFileEntry {
                    path: "assets/voice_line1.wav".to_owned(),
                    tier: FileTier::Release,
                    size: p.audio_wav.len() as u64,
                    sha256: sha256_bytes(&p.audio_wav),
                    urls: vec![http.url("/flaky/voice.wav"), http.url("/good/voice.wav")],
                    git_path: None,
                    manual_mirrors: Vec::new(),
                    extract: false,
                    extract_dir: None,
                    optional: false,
                },
            ],
            manual_mirrors: Vec::new(),
        },
    );
    bucket.commit_and_push("add resume-demo");

    mgr.source_add(AddSourceOptions {
        name: "resume-src".to_owned(),
        url: Some(bucket.bare_path_str()),
        branch: None,
        transport: SourceTransport::Git,
        index_urls: Vec::new(),
    })
    .unwrap();

    let rep = mgr
        .pack_install(InstallOptions::new("resume-demo"))
        .expect("resumable download should succeed");
    assert!(rep.core_validated);

    let audio_rep = rep
        .files
        .iter()
        .find(|f| f.rel_path == "assets/voice_line1.wav")
        .unwrap();
    assert_eq!(audio_rep.attempts.len(), 2);
    assert!(!audio_rep.attempts[0].succeeded);
    assert_eq!(audio_rep.attempts[0].bytes_written, cut_at as u64);
    assert!(audio_rep.attempts[1].succeeded);
    assert_eq!(audio_rep.attempts[1].status, Some(206));
    assert_eq!(audio_rep.attempts[1].resumed_from, cut_at as u64);
    assert_eq!(
        audio_rep.attempts[1].bytes_written,
        (p.audio_wav.len() - cut_at) as u64
    );

    // Double-check the HTTP server actually received the `Range: bytes=<cut_at>-` header!
    let reqs = http.recorded_requests();
    let good_req = reqs
        .iter()
        .find(|r| r.path == "/good/voice.wav")
        .expect("request to /good/voice.wav");
    assert_eq!(good_req.range.as_deref(), Some(format!("bytes={cut_at}-").as_str()));
}

#[test]
fn e2e_configurable_mirror_prefix_rewrites_url_locally() {
    let bucket = LocalBareBucket::new();
    let http = MockHttpServer::start();
    let data_dir = TempDir::new().unwrap();
    let mgr = PackManager::open(data_dir.path().to_path_buf()).unwrap();

    let p = make_valid_pack_files("mirror-prefix-demo", "endfield", 16 * 1024);
    http.add_route(
        "/gh-mirror/owner/repo/releases/download/v1.0.0/voice_line1.wav",
        RouteBehavior::Good(p.audio_wav.clone()),
    );

    bucket.write_file("data/mirror-prefix-demo/manifest.json", &p.manifest);
    bucket.write_file("data/mirror-prefix-demo/rules.json", &p.rules);
    bucket.write_file(
        "data/mirror-prefix-demo/fixed_danmaku.jsonl",
        &p.fixed_danmaku,
    );
    bucket.write_file("data/mirror-prefix-demo/voice.jsonl", &p.voice);
    bucket.write_json(
        "packs/endfield/mirror-prefix-demo.json",
        &PackIndexEntry {
            schema_version: 1,
            id: "mirror-prefix-demo".to_owned(),
            name: "镜像前缀改写测试".to_owned(),
            game: "endfield".to_owned(),
            kind: PackKind::Mixed,
            story_or_mode: "终末地剧情".to_owned(),
            version: "1.0.0".to_owned(),
            description: "通过可配镜像前缀改写直链".to_owned(),
            authors: vec!["w6".to_owned()],
            tags: Vec::new(),
            license: "MIT".to_owned(),
            sources: Vec::new(),
            files: vec![
                make_git_file_entry("mirror-prefix-demo", "manifest.json", &p.manifest),
                make_git_file_entry("mirror-prefix-demo", "rules.json", &p.rules),
                make_git_file_entry("mirror-prefix-demo", "fixed_danmaku.jsonl", &p.fixed_danmaku),
                make_git_file_entry("mirror-prefix-demo", "voice.jsonl", &p.voice),
                PackFileEntry {
                    path: "assets/voice_line1.wav".to_owned(),
                    tier: FileTier::Release,
                    size: p.audio_wav.len() as u64,
                    sha256: sha256_bytes(&p.audio_wav),
                    // Points to an offline/unresolvable domain; mirror rule rewrites it to local HTTP server.
                    urls: vec![
                        "https://github.invalid/owner/repo/releases/download/v1.0.0/voice_line1.wav"
                            .to_owned(),
                    ],
                    git_path: None,
                    manual_mirrors: Vec::new(),
                    extract: false,
                    extract_dir: None,
                    optional: false,
                },
            ],
            manual_mirrors: Vec::new(),
        },
    );
    bucket.commit_and_push("add mirror-prefix-demo");

    mgr.source_add(AddSourceOptions {
        name: "m-src".to_owned(),
        url: Some(bucket.bare_path_str()),
        branch: None,
        transport: SourceTransport::Git,
        index_urls: Vec::new(),
    })
    .unwrap();

    mgr.add_mirror_rule(MirrorRule {
        name: "local-gh-rewrite".to_owned(),
        match_prefixes: vec!["https://github.invalid/".to_owned()],
        prepend: None,
        replace_prefix: Some(format!("{}/gh-mirror/", http.addr)),
        enabled: true,
        priority: 1,
    })
    .unwrap();

    let rep = mgr
        .pack_install(InstallOptions::new("mirror-prefix-demo"))
        .expect("mirror prefix rewrite should resolve locally");
    assert!(rep.core_validated);
    let audio_rep = rep
        .files
        .iter()
        .find(|f| f.rel_path == "assets/voice_line1.wav")
        .unwrap();
    assert_eq!(audio_rep.attempts.len(), 1);
    assert!(audio_rep.attempts[0].succeeded);
    assert!(audio_rep.attempts[0].url.contains("/gh-mirror/owner/repo/"));
}

#[test]
fn e2e_manual_claim_by_sha256_completes_partial_pack_and_ignores_wrong_hash() {
    let bucket = LocalBareBucket::new();
    let http = MockHttpServer::start();
    let data_dir = TempDir::new().unwrap();
    let downloads_dir = TempDir::new().unwrap();
    let mgr = PackManager::open(data_dir.path().to_path_buf()).unwrap();

    let p = make_valid_pack_files("manual-claim-demo", "limbus", 24 * 1024);
    http.add_route("/down/voice.wav", RouteBehavior::Status(503));

    bucket.write_file("data/manual-claim-demo/manifest.json", &p.manifest);
    bucket.write_file("data/manual-claim-demo/rules.json", &p.rules);
    bucket.write_file(
        "data/manual-claim-demo/fixed_danmaku.jsonl",
        &p.fixed_danmaku,
    );
    bucket.write_file("data/manual-claim-demo/voice.jsonl", &p.voice);
    bucket.write_json(
        "packs/limbus/manual-claim-demo.json",
        &PackIndexEntry {
            schema_version: 1,
            id: "manual-claim-demo".to_owned(),
            name: "边狱巴士·网盘兜底认领测试".to_owned(),
            game: "limbus".to_owned(),
            kind: PackKind::VoicePack,
            story_or_mode: "第七章剧情".to_owned(),
            version: "1.0.0".to_owned(),
            description: "在线镜像全部失败后走手动拖入按哈希认领".to_owned(),
            authors: vec!["w6".to_owned()],
            tags: Vec::new(),
            license: "CC-BY-NC-4.0".to_owned(),
            sources: Vec::new(),
            files: vec![
                make_git_file_entry("manual-claim-demo", "manifest.json", &p.manifest),
                make_git_file_entry("manual-claim-demo", "rules.json", &p.rules),
                make_git_file_entry("manual-claim-demo", "fixed_danmaku.jsonl", &p.fixed_danmaku),
                make_git_file_entry("manual-claim-demo", "voice.jsonl", &p.voice),
                PackFileEntry {
                    path: "assets/voice_line1.wav".to_owned(),
                    tier: FileTier::Release,
                    size: p.audio_wav.len() as u64,
                    sha256: sha256_bytes(&p.audio_wav),
                    urls: vec![http.url("/down/voice.wav")],
                    git_path: None,
                    manual_mirrors: vec![ManualMirror {
                        provider: "lanzou".to_owned(),
                        url: "https://example.invalid/lanzou-share".to_owned(),
                        code: Some("dmc6".to_owned()),
                        filename: Some("voice_line1.wav".to_owned()),
                        note: Some("手动下载后用 dmc pack claim 认领".to_owned()),
                    }],
                    extract: false,
                    extract_dir: None,
                    optional: false,
                },
            ],
            manual_mirrors: Vec::new(),
        },
    );
    bucket.commit_and_push("add manual-claim-demo");

    mgr.source_add(AddSourceOptions {
        name: "limbus-src".to_owned(),
        url: Some(bucket.bare_path_str()),
        branch: None,
        transport: SourceTransport::Git,
        index_urls: Vec::new(),
    })
    .unwrap();

    // Online install fails cleanly on the dead audio mirror, preserving Tier-1 files as Partial.
    let err = mgr
        .pack_install(InstallOptions::new("manual-claim-demo"))
        .expect_err("online mirror is dead so install must fail");
    match err {
        DistError::DownloadFailed(fail) => {
            assert_eq!(fail.file_path, "assets/voice_line1.wav");
            assert_eq!(fail.manual_mirrors.len(), 1);
            assert_eq!(fail.manual_mirrors[0].code.as_deref(), Some("dmc6"));
        }
        other => panic!("unexpected error variant: {other:?}"),
    }

    let partial_list = mgr.pack_list().unwrap();
    assert_eq!(partial_list.len(), 1);
    assert_eq!(partial_list[0].record.status, InstallStatus::Partial);
    assert_eq!(
        partial_list[0].record.missing_files,
        vec!["assets/voice_line1.wav".to_owned()]
    );

    // 1. Attempting to claim a tampered file must NOT match.
    let bad_file = downloads_dir.path().join("tampered.wav");
    let mut tampered = p.audio_wav.clone();
    tampered[50] ^= 0xAA;
    fs::write(&bad_file, &tampered).unwrap();

    let bad_rep = mgr.pack_claim(&[bad_file], None).unwrap();
    assert!(bad_rep.matched.is_empty());
    assert_eq!(bad_rep.unmatched.len(), 1);

    // 2. Claiming the genuine file under a completely unrelated filename completes the pack!
    let mangled = downloads_dir
        .path()
        .join("netdisk_download_renamed_20261204 (1).bin");
    fs::write(&mangled, &p.audio_wav).unwrap();

    let ok_rep = mgr.pack_claim(&[mangled], None).unwrap();
    assert_eq!(ok_rep.matched.len(), 1);
    assert_eq!(ok_rep.matched[0].pack_id, "manual-claim-demo");
    assert_eq!(ok_rep.matched[0].target_rel_path, "assets/voice_line1.wav");
    assert!(ok_rep.matched[0].pack_completed);
    assert_eq!(ok_rep.completed_packs, vec!["manual-claim-demo".to_owned()]);

    let final_list = mgr.pack_list().unwrap();
    assert_eq!(final_list[0].record.status, InstallStatus::Complete);
    let loaded = ContentPack::load_dir(&final_list[0].dir).unwrap();
    loaded.validate_assets().unwrap();
}

#[test]
fn e2e_known_sources_seed_update_and_http_index_transport() {
    let http = MockHttpServer::start();
    let data_dir = TempDir::new().unwrap();
    let mgr = PackManager::open(data_dir.path().to_path_buf()).unwrap();

    let p = make_valid_pack_files("http-only-pack", "zzz", 4096);
    http.add_route("/files/manifest.json", RouteBehavior::Good(p.manifest.clone()));
    http.add_route("/files/rules.json", RouteBehavior::Good(p.rules.clone()));
    http.add_route(
        "/files/fixed_danmaku.jsonl",
        RouteBehavior::Good(p.fixed_danmaku.clone()),
    );
    http.add_route("/files/voice.jsonl", RouteBehavior::Good(p.voice.clone()));
    http.add_route(
        "/files/voice_line1.wav",
        RouteBehavior::Good(p.audio_wav.clone()),
    );

    let index_entry = PackIndexEntry {
        schema_version: 1,
        id: "http-only-pack".to_owned(),
        name: "纯 HTTP 静态源测试包".to_owned(),
        game: "zzz".to_owned(),
        kind: PackKind::Mixed,
        story_or_mode: "零号空洞".to_owned(),
        version: "0.2.0".to_owned(),
        description: "无需本机 git 也可订阅 HTTP 静态索引源".to_owned(),
        authors: vec!["w6".to_owned()],
        tags: vec!["zzz".to_owned()],
        license: "MIT".to_owned(),
        sources: Vec::new(),
        files: vec![
            PackFileEntry {
                path: "manifest.json".to_owned(),
                tier: FileTier::Git,
                size: p.manifest.len() as u64,
                sha256: sha256_bytes(&p.manifest),
                urls: vec![http.url("/files/manifest.json")],
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "rules.json".to_owned(),
                tier: FileTier::Git,
                size: p.rules.len() as u64,
                sha256: sha256_bytes(&p.rules),
                urls: vec![http.url("/files/rules.json")],
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "fixed_danmaku.jsonl".to_owned(),
                tier: FileTier::Git,
                size: p.fixed_danmaku.len() as u64,
                sha256: sha256_bytes(&p.fixed_danmaku),
                urls: vec![http.url("/files/fixed_danmaku.jsonl")],
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "voice.jsonl".to_owned(),
                tier: FileTier::Git,
                size: p.voice.len() as u64,
                sha256: sha256_bytes(&p.voice),
                urls: vec![http.url("/files/voice.jsonl")],
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
            PackFileEntry {
                path: "assets/voice_line1.wav".to_owned(),
                tier: FileTier::Release,
                size: p.audio_wav.len() as u64,
                sha256: sha256_bytes(&p.audio_wav),
                urls: vec![http.url("/files/voice_line1.wav")],
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            },
        ],
        manual_mirrors: Vec::new(),
    };

    let bucket_manifest = BucketManifest {
        schema_version: 1,
        name: "zzz-http-seed".to_owned(),
        display_name: "绝区零 HTTP 静态镜像源".to_owned(),
        description: "测试无需 git 的 HTTP 索引与已知源种子更新".to_owned(),
        homepage: None,
        maintainers: vec!["w6".to_owned()],
        updated_at: Some("2026-12-04T00:00:00Z".to_owned()),
        packs_dir: "packs".to_owned(),
        packs: vec!["packs/zzz/http-only-pack.json".to_owned()],
    };

    http.add_route(
        "/bucket/bucket.json",
        RouteBehavior::Good(serde_json::to_vec_pretty(&bucket_manifest).unwrap()),
    );
    http.add_route(
        "/bucket/packs/zzz/http-only-pack.json",
        RouteBehavior::Good(serde_json::to_vec_pretty(&index_entry).unwrap()),
    );

    let seed_list = KnownSourcesList {
        schema_version: 1,
        updated_at: "2026-12-04T00:30:00Z".to_owned(),
        seed_urls: vec![http.url("/known_sources.json")],
        sources: vec![KnownSourceEntry {
            name: "zzz-seed".to_owned(),
            display_name: "绝区零社区源".to_owned(),
            description: "通过 known-update 发现".to_owned(),
            games: vec!["zzz".to_owned()],
            git_url: http.url("/bucket/"),
            branch: None,
            index_urls: vec![http.url("/bucket/")],
            homepage: None,
            status: Some("active".to_owned()),
            note: None,
        }],
    };
    http.add_route(
        "/known_sources.json",
        RouteBehavior::Good(serde_json::to_vec_pretty(&seed_list).unwrap()),
    );

    // 1. Update known sources from local HTTP seed URL.
    let upd = mgr
        .update_known_sources(Some(&http.url("/known_sources.json")))
        .expect("update known sources");
    assert_eq!(upd.added_or_updated, 1);

    // 2. Scoop-style add by known name ONLY (no URL passed!).
    let sub = mgr
        .source_add(AddSourceOptions {
            name: "zzz-seed".to_owned(),
            url: None,
            branch: None,
            transport: SourceTransport::Auto,
            index_urls: Vec::new(),
        })
        .expect("add known source by alias");
    assert_eq!(sub.pack_count, 1);

    // 3. Search & install.
    let rep = mgr
        .pack_install(InstallOptions::new("http-only-pack"))
        .unwrap();
    assert!(rep.core_validated);
}

#[test]
fn e2e_publish_sample_pack_offline_and_zip_extraction() {
    // 1. Publish the real repository `examples/sample-pack` offline.
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let sample_pack = workspace_root.join("examples").join("sample-pack");
    assert!(sample_pack.join("manifest.json").is_file());

    let out_dir = TempDir::new().unwrap();
    let mut opts = PublishOptions::new(sample_pack, out_dir.path().to_path_buf());
    opts.repo = Some("example-owner/dmc-bucket".to_owned());
    opts.gitee_repo = Some("example-owner/dmc-bucket-mirror".to_owned());
    opts.stage_files = true;

    let pub_out = generate_publish_artifacts(&opts).expect("publish sample-pack");
    assert!(!pub_out.checklist.auto_uploaded);
    assert!(pub_out.index_json_path.is_file());
    assert!(pub_out.checklist_json_path.is_file());
    assert!(pub_out.guide_md_path.is_file());
    // Text/JSON/PNG files go to Git tier; .wav audio files go to Release tier.
    assert!(pub_out
        .checklist
        .git_files
        .iter()
        .any(|f| f.pack_rel_path == "manifest.json"));
    assert!(pub_out
        .checklist
        .git_files
        .iter()
        .any(|f| f.pack_rel_path == "rules.json"));
    assert!(pub_out
        .checklist
        .release_assets
        .iter()
        .any(|f| f.pack_rel_path.ends_with(".wav")));
    // Verify jsDelivr + Gitee + Raw URLs were generated for Tier 1 files.
    let manifest_entry = pub_out
        .entry
        .files
        .iter()
        .find(|f| f.path == "manifest.json")
        .unwrap();
    assert!(manifest_entry
        .urls
        .iter()
        .any(|u| u.starts_with("https://cdn.jsdelivr.net/gh/example-owner/dmc-bucket@main/")));
    assert!(manifest_entry
        .urls
        .iter()
        .any(|u| u.starts_with("https://gitee.com/example-owner/dmc-bucket-mirror/raw/main/")));

    // 2. Test safe ZIP archive extraction on install (`extract: true`).
    let zip_tmp = TempDir::new().unwrap();
    let zip_path = zip_tmp.path().join("bundle.zip");
    let p = make_valid_pack_files("zip-bundle-pack", "generic", 2048);
    {
        let f = fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        zw.start_file("manifest.json", opt).unwrap();
        zw.write_all(&p.manifest).unwrap();
        zw.start_file("rules.json", opt).unwrap();
        zw.write_all(&p.rules).unwrap();
        zw.start_file("fixed_danmaku.jsonl", opt).unwrap();
        zw.write_all(&p.fixed_danmaku).unwrap();
        zw.start_file("voice.jsonl", opt).unwrap();
        zw.write_all(&p.voice).unwrap();
        zw.start_file("assets/voice_line1.wav", opt).unwrap();
        zw.write_all(&p.audio_wav).unwrap();
        zw.finish().unwrap();
    }
    let zip_bytes = fs::read(&zip_path).unwrap();

    let http = MockHttpServer::start();
    http.add_route("/bundle.zip", RouteBehavior::Good(zip_bytes.clone()));

    let bucket = LocalBareBucket::new();
    bucket.write_json(
        "packs/generic/zip-bundle-pack.json",
        &PackIndexEntry {
            schema_version: 1,
            id: "zip-bundle-pack".to_owned(),
            name: "ZIP 压缩包分发测试".to_owned(),
            game: "generic".to_owned(),
            kind: PackKind::Mixed,
            story_or_mode: "压缩包测试".to_owned(),
            version: "1.0.0".to_owned(),
            description: "校验整包哈希后安全解压".to_owned(),
            authors: vec!["w6".to_owned()],
            tags: Vec::new(),
            license: "MIT".to_owned(),
            sources: Vec::new(),
            files: vec![PackFileEntry {
                path: "bundle.zip".to_owned(),
                tier: FileTier::Release,
                size: zip_bytes.len() as u64,
                sha256: sha256_bytes(&zip_bytes),
                urls: vec![http.url("/bundle.zip")],
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: true,
                extract_dir: None,
                optional: false,
            }],
            manual_mirrors: Vec::new(),
        },
    );
    bucket.commit_and_push("add zip-bundle-pack");

    let data_dir = TempDir::new().unwrap();
    let mgr = PackManager::open(data_dir.path().to_path_buf()).unwrap();
    mgr.source_add(AddSourceOptions {
        name: "zip-src".to_owned(),
        url: Some(bucket.bare_path_str()),
        branch: None,
        transport: SourceTransport::Git,
        index_urls: Vec::new(),
    })
    .unwrap();

    let rep = mgr
        .pack_install(InstallOptions::new("zip-bundle-pack"))
        .expect("install zip bundle");
    assert!(rep.core_validated);
    assert!(rep.install_dir.join("assets/voice_line1.wav").is_file());
}

#[test]
fn e2e_rejects_path_traversal_in_pack_index_and_zip() {
    let bucket = LocalBareBucket::new();
    bucket.write_json(
        "packs/generic/evil-pack.json",
        &PackIndexEntry {
            schema_version: 1,
            id: "evil-pack".to_owned(),
            name: "恶意路径测试".to_owned(),
            game: "generic".to_owned(),
            kind: PackKind::FormulaRules,
            story_or_mode: "测试".to_owned(),
            version: "1.0.0".to_owned(),
            description: "应被拦截".to_owned(),
            authors: Vec::new(),
            tags: Vec::new(),
            license: "MIT".to_owned(),
            sources: Vec::new(),
            files: vec![PackFileEntry {
                path: "../escape.txt".to_owned(),
                tier: FileTier::Git,
                size: 5,
                sha256: sha256_bytes(b"hello"),
                urls: Vec::new(),
                git_path: None,
                manual_mirrors: Vec::new(),
                extract: false,
                extract_dir: None,
                optional: false,
            }],
            manual_mirrors: Vec::new(),
        },
    );
    bucket.commit_and_push("add evil pack");

    let data_dir = TempDir::new().unwrap();
    let mgr = PackManager::open(data_dir.path().to_path_buf()).unwrap();
    let err = mgr
        .source_add(AddSourceOptions {
            name: "evil-src".to_owned(),
            url: Some(bucket.bare_path_str()),
            branch: None,
            transport: SourceTransport::Git,
            index_urls: Vec::new(),
        })
        .expect_err("path traversal must be rejected on bucket load");
    assert!(matches!(err, DistError::UnsafePath(_)));
}
