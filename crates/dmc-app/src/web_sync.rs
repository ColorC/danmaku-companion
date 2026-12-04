//! `dmc web-sync`：给浏览器扩展 / 油猴脚本用的本地弹幕服务（只监听 127.0.0.1）。
//!
//! 启动时扫描 `--data` 目录：
//! - `*.anchors.jsonl`：文件名形如 `{BV号}_p{分P}.anchors.jsonl`，是该视频「视频时间 → 台词」的对齐表；
//! - `*fixed_danmaku.jsonl`：剧情弹幕轨（W4 合并轨，或内容包里的 `fixed_danmaku.jsonl`）。
//!   同一目录里有 `*filtered*` 版本时只用过滤后的版本；不同文件里的同一条弹幕去重。
//! - `{BV号}/info.json`：可选，读 UP 主名给来源起标签。
//!
//! `GET /v1/bili/{bvid}/{p}/danmaku` 把其他来源视频的剧情弹幕换算到当前视频时间轴返回；
//! 当前视频自己的弹幕不返回（B 站自己会显示）；当前视频没有对齐表时返回 404 + `status: "unaligned"`。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use dmc_align::{retime_to_video, AnchorPoint, RetimeConfig, StoryDanmaku};
use serde_json::{json, Value};
use tracing::{info, warn};

pub const DEFAULT_PORT: u16 = 19350;

/// 一个视频（BV 号 + 分 P）的对齐表。
#[derive(Debug, Clone)]
pub struct VideoAnchors {
    pub bvid: String,
    pub p: u32,
    pub path: PathBuf,
    pub anchors: Vec<AnchorPoint>,
}

impl VideoAnchors {
    pub fn source_id(&self) -> String {
        source_id(&self.bvid, self.p)
    }
}

pub fn source_id(bvid: &str, p: u32) -> String {
    format!("{bvid}#p{p}")
}

#[derive(Debug, Clone)]
pub struct TrackFile {
    pub path: PathBuf,
    pub loaded: usize,
    pub duplicates: usize,
}

/// 内存里的数据目录快照。
#[derive(Debug, Default)]
pub struct Catalog {
    pub roots: Vec<PathBuf>,
    pub videos: BTreeMap<(String, u32), VideoAnchors>,
    pub records: Vec<StoryDanmaku>,
    pub tracks: Vec<TrackFile>,
    pub labels: HashMap<String, String>,
    pub warnings: Vec<String>,
}

const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".worktrees", "__pycache__"];
const MAX_DEPTH: usize = 8;

impl Catalog {
    pub fn load(roots: &[PathBuf]) -> Result<Self, String> {
        let mut cat = Catalog {
            roots: roots.to_vec(),
            ..Default::default()
        };
        let mut anchor_files = Vec::new();
        let mut track_dirs: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        let mut info_files = Vec::new();
        for root in roots {
            if !root.exists() {
                return Err(format!("数据目录不存在：{}", root.display()));
            }
            if root.is_file() {
                classify_file(root, &mut anchor_files, &mut track_dirs, &mut info_files);
            } else {
                walk(root, 0, &mut anchor_files, &mut track_dirs, &mut info_files);
            }
        }

        for path in anchor_files {
            let Some((bvid, p)) = parse_anchor_file_name(&path) else {
                cat.warnings
                    .push(format!("跳过：文件名不是 BV号_p分P.anchors.jsonl：{}", path.display()));
                continue;
            };
            match load_anchors(&path) {
                Ok(anchors) if !anchors.is_empty() => {
                    let key = (bvid.clone(), p);
                    // 同一视频多份对齐表时用锚点更多的那份。
                    let replace = cat
                        .videos
                        .get(&key)
                        .is_none_or(|old| anchors.len() > old.anchors.len());
                    if let Some(old) = cat.videos.get(&key) {
                        cat.warnings.push(format!(
                            "{} 有多份对齐表：{}（{} 条）与 {}（{} 条），用锚点多的那份",
                            source_id(&bvid, p),
                            old.path.display(),
                            old.anchors.len(),
                            path.display(),
                            anchors.len()
                        ));
                    }
                    if replace {
                        cat.videos.insert(key, VideoAnchors { bvid, p, path, anchors });
                    }
                }
                Ok(_) => cat.warnings.push(format!("对齐表为空：{}", path.display())),
                Err(e) => cat.warnings.push(e),
            }
        }

        let mut seen: HashSet<(String, String, usize, u64, String)> = HashSet::new();
        for (_dir, files) in track_dirs {
            let has_filtered = files.iter().any(|f| file_name(f).contains("filtered"));
            for path in files {
                if has_filtered && !file_name(&path).contains("filtered") {
                    continue;
                }
                match load_track(&path) {
                    Ok(recs) => {
                        let mut loaded = 0;
                        let mut duplicates = 0;
                        for r in recs {
                            let key = (
                                r.source_id.clone(),
                                r.story_id.clone(),
                                r.line_index,
                                r.offset_ms,
                                r.text.clone(),
                            );
                            if seen.insert(key) {
                                cat.records.push(r);
                                loaded += 1;
                            } else {
                                duplicates += 1;
                            }
                        }
                        cat.tracks.push(TrackFile { path, loaded, duplicates });
                    }
                    Err(e) => cat.warnings.push(e),
                }
            }
        }

        for path in info_files {
            if let Some((bvid, owner)) = read_owner(&path) {
                cat.labels.entry(bvid).or_insert(owner);
            }
        }
        Ok(cat)
    }

    pub fn label_for(&self, source: &str) -> String {
        let (bvid, p) = source.split_once("#p").unwrap_or((source, ""));
        match self.labels.get(bvid) {
            Some(owner) if p.is_empty() => owner.clone(),
            Some(owner) => format!("{owner} · P{p}"),
            None => source.to_owned(),
        }
    }

    /// 生成 `/v1/bili/{bvid}/{p}/danmaku` 的响应：`(HTTP 状态码, JSON)`。
    pub fn danmaku_for(&self, bvid: &str, p: u32, cfg: &RetimeConfig) -> (u16, Value) {
        let Some(video) = self.videos.get(&(bvid.to_owned(), p)) else {
            return (404, self.unaligned_body(bvid, p));
        };
        let own = video.source_id();
        let source_anchors: HashMap<String, Vec<AnchorPoint>> = self
            .videos
            .values()
            .filter(|v| v.source_id() != own)
            .map(|v| (v.source_id(), v.anchors.clone()))
            .collect();
        let (items, stats) =
            retime_to_video(&video.anchors, &self.records, &source_anchors, Some(&own), cfg);

        let stories: Vec<String> = {
            let mut s: Vec<String> = Vec::new();
            for a in &video.anchors {
                if !s.contains(&a.story_id) {
                    s.push(a.story_id.clone());
                }
            }
            s
        };
        let sources: Vec<Value> = stats
            .per_source
            .iter()
            .map(|(id, n)| json!({ "id": id, "label": self.label_for(id), "count": n }))
            .collect();
        let message = if items.is_empty() {
            "已对齐，但数据目录里没有这段剧情的其他来源弹幕".to_owned()
        } else {
            format!("已对齐，叠加 {} 个来源共 {} 条", sources.len(), items.len())
        };
        (
            200,
            json!({
                "status": "ok",
                "bvid": bvid,
                "p": p,
                "source_id": own,
                "message": message,
                "anchors": video.anchors.len(),
                "stories": stories,
                "count": items.len(),
                "sources": sources,
                "stats": stats,
                "danmaku": items,
            }),
        )
    }

    fn unaligned_body(&self, bvid: &str, p: u32) -> Value {
        let data_root = self
            .roots
            .first()
            .map(|r| r.display().to_string())
            .unwrap_or_else(|| "data".to_owned());
        let out = format!("{data_root}/aligned/{bvid}_p{p}/{bvid}_p{p}.anchors.jsonl");
        let hint = format!(
            "当前视频还没有对齐表。生成步骤：\n\
             1) 自行下载该视频（例如用 BBDown 或 yt-dlp，只下你有权使用的内容）\n\
             2) python tools/video_ocr.py --video <下载的视频> -o data/ocr/{bvid}_p{p}.ocr.jsonl --preset arknights\n\
             3) dmc-align align --story data/story/<章节>_story.jsonl --ocr data/ocr/{bvid}_p{p}.ocr.jsonl -o {out}\n\
             4) 访问 http://127.0.0.1:<端口>/v1/reload 重新加载"
        );
        let aligned: Vec<String> = self.videos.values().map(|v| v.source_id()).collect();
        json!({
            "status": "unaligned",
            "bvid": bvid,
            "p": p,
            "message": "当前视频未对齐",
            "hint": hint,
            "expected_anchor_file": out,
            "aligned_videos": aligned,
        })
    }

    pub fn summary(&self) -> Value {
        let videos: Vec<Value> = self
            .videos
            .values()
            .map(|v| {
                json!({
                    "source_id": v.source_id(),
                    "label": self.label_for(&v.source_id()),
                    "anchors": v.anchors.len(),
                    "path": v.path.display().to_string(),
                })
            })
            .collect();
        let tracks: Vec<Value> = self
            .tracks
            .iter()
            .map(|t| json!({ "path": t.path.display().to_string(), "loaded": t.loaded, "duplicates": t.duplicates }))
            .collect();
        let mut per_source: BTreeMap<&str, usize> = BTreeMap::new();
        for r in &self.records {
            *per_source.entry(r.source_id.as_str()).or_insert(0) += 1;
        }
        json!({
            "status": "ok",
            "service": "dmc web-sync",
            "version": env!("CARGO_PKG_VERSION"),
            "videos": videos,
            "tracks": tracks,
            "records": self.records.len(),
            "records_per_source": per_source,
            "warnings": self.warnings,
        })
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn walk(
    dir: &Path,
    depth: usize,
    anchors: &mut Vec<PathBuf>,
    tracks: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
    infos: &mut Vec<PathBuf>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            if SKIP_DIRS.contains(&file_name(&path).as_str()) {
                continue;
            }
            walk(&path, depth + 1, anchors, tracks, infos);
        } else {
            classify_file(&path, anchors, tracks, infos);
        }
    }
}

fn classify_file(
    path: &Path,
    anchors: &mut Vec<PathBuf>,
    tracks: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
    infos: &mut Vec<PathBuf>,
) {
    let name = file_name(path);
    if name.ends_with(".anchors.jsonl") {
        anchors.push(path.to_path_buf());
    } else if name.ends_with("fixed_danmaku.jsonl") {
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        tracks.entry(dir).or_default().push(path.to_path_buf());
    } else if name == "info.json" {
        let parent = path.parent().map(file_name).unwrap_or_default();
        if is_bvid(&parent) {
            infos.push(path.to_path_buf());
        }
    }
}

pub fn is_bvid(s: &str) -> bool {
    s.len() == 12 && s.starts_with("BV") && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `BV1Zp421S739_p1.anchors.jsonl` → `("BV1Zp421S739", 1)`。
pub fn parse_anchor_file_name(path: &Path) -> Option<(String, u32)> {
    let name = file_name(path);
    let stem = name.strip_suffix(".anchors.jsonl")?;
    let (bvid, rest) = stem.split_once("_p")?;
    if !is_bvid(bvid) {
        return None;
    }
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let p: u32 = digits.parse().ok()?;
    Some((bvid.to_owned(), p))
}

pub fn load_anchors(path: &Path) -> Result<Vec<AnchorPoint>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取对齐表失败 {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let a: AnchorPoint = serde_json::from_str(line)
            .map_err(|e| format!("对齐表 {} 第 {} 行解析失败: {e}", path.display(), i + 1))?;
        out.push(a);
    }
    Ok(out)
}

/// 读取剧情弹幕轨。兼容 W4 合并轨（`offset_ms`、整数颜色、`source_id`）
/// 与内容包条目（`offset_secs`、`"#RRGGBB"` 颜色、`"scroll"/"top"/"bottom"` 模式、`source`）。
pub fn load_track(path: &Path) -> Result<Vec<StoryDanmaku>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取弹幕轨失败 {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let v: Value = serde_json::from_str(line)
            .map_err(|e| format!("弹幕轨 {} 第 {} 行解析失败: {e}", path.display(), i + 1))?;
        if let Some(r) = parse_story_danmaku(&v) {
            out.push(r);
        }
    }
    Ok(out)
}

pub fn parse_story_danmaku(v: &Value) -> Option<StoryDanmaku> {
    let story_id = v.get("story_id")?.as_str()?.to_owned();
    let line_index = v.get("line_index")?.as_u64()? as usize;
    let text = v.get("text")?.as_str()?.to_owned();
    if text.trim().is_empty() {
        return None;
    }
    let offset_ms = match v.get("offset_ms").and_then(Value::as_u64) {
        Some(ms) => ms,
        None => (v.get("offset_secs").and_then(Value::as_f64).unwrap_or(0.0).max(0.0) * 1000.0)
            .round() as u64,
    };
    let mode = match v.get("mode") {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(1) as u32,
        Some(Value::String(s)) => match s.as_str() {
            "top" => 5,
            "bottom" => 4,
            _ => 1,
        },
        _ => 1,
    };
    let color = parse_color(v.get("color")).unwrap_or(0xFF_FF_FF);
    let fontsize = v
        .get("fontsize")
        .or_else(|| v.get("font_size"))
        .and_then(Value::as_f64)
        .map(|f| f.round() as u32)
        .filter(|f| *f > 0)
        .unwrap_or(25);
    let source_id = v
        .get("source_id")
        .or_else(|| v.get("source"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_owned();
    let weight = v.get("weight").and_then(Value::as_u64).unwrap_or(0) as u32;
    let merged_count = v
        .get("merged_count")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as u32;
    Some(StoryDanmaku {
        story_id,
        line_index,
        offset_ms,
        text,
        mode,
        color,
        fontsize,
        source_id,
        weight,
        merged_count,
    })
}

fn parse_color(v: Option<&Value>) -> Option<u32> {
    match v? {
        Value::Number(n) => n.as_u64().map(|c| (c & 0xFF_FF_FF) as u32),
        Value::String(s) => {
            let hex = s.trim().trim_start_matches('#');
            if hex.len() >= 6 {
                u32::from_str_radix(&hex[..6], 16).ok()
            } else {
                None
            }
        }
        Value::Array(a) if a.len() >= 3 => {
            let c: Vec<u32> = a.iter().take(3).map(|x| x.as_u64().unwrap_or(255).min(255) as u32).collect();
            Some((c[0] << 16) | (c[1] << 8) | c[2])
        }
        _ => None,
    }
}

fn read_owner(path: &Path) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let root = v.get("data").unwrap_or(&v);
    let bvid = root.get("bvid")?.as_str()?.to_owned();
    let owner = match root.get("owner")? {
        Value::String(s) => s.clone(),
        Value::Object(o) => o.get("name")?.as_str()?.to_owned(),
        _ => return None,
    };
    Some((bvid, owner))
}

// ---------------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------------

/// 只放行 B 站页面与浏览器扩展来源。
pub fn origin_allowed(origin: &str) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    for scheme in ["chrome-extension://", "moz-extension://", "extension://", "safari-web-extension://"] {
        if let Some(rest) = o.strip_prefix(scheme) {
            return !rest.is_empty() && !rest.contains('/');
        }
    }
    let Some(host) = o.strip_prefix("https://") else {
        return false;
    };
    let host = host.split(':').next().unwrap_or("");
    host == "bilibili.com" || host.ends_with(".bilibili.com")
}

/// 防 DNS 重绑定：Host 头只能是本机回环地址。
pub fn host_allowed(host: Option<&str>) -> bool {
    let Some(h) = host else {
        return true;
    };
    let h = h.trim().to_ascii_lowercase();
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
}

pub fn read_request(stream: &mut impl Read) -> Result<Request, String> {
    let mut reader = BufReader::new(stream.take(16 * 1024));
    let mut first = String::new();
    reader.read_line(&mut first).map_err(|e| e.to_string())?;
    let mut parts = first.split_whitespace();
    let method = parts.next().ok_or("空请求")?.to_owned();
    let target = parts.next().ok_or("缺少请求路径")?.to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let (path, qs) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let query = qs
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect();
    Ok(Request {
        method,
        path: path.to_owned(),
        query,
        headers,
    })
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    pub content_type: &'static str,
    pub cors_origin: Option<String>,
}

impl Response {
    fn json(status: u16, v: &Value) -> Self {
        Self {
            status,
            body: serde_json::to_vec(v).unwrap_or_default(),
            content_type: "application/json; charset=utf-8",
            cors_origin: None,
        }
    }

    pub fn to_bytes(&self, head_only: bool) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            204 => "No Content",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            _ => "Error",
        };
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nVary: Origin\r\n",
            self.status,
            reason,
            self.content_type,
            self.body.len()
        );
        if let Some(o) = &self.cors_origin {
            head.push_str(&format!(
                "Access-Control-Allow-Origin: {o}\r\nAccess-Control-Allow-Methods: GET, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nAccess-Control-Allow-Private-Network: true\r\nAccess-Control-Max-Age: 600\r\n"
            ));
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        if !head_only {
            out.extend_from_slice(&self.body);
        }
        out
    }
}

pub struct ServerState {
    pub catalog: RwLock<Catalog>,
    pub cfg: RetimeConfig,
}

pub fn handle(req: &Request, state: &ServerState) -> Response {
    if !host_allowed(req.headers.get("host").map(String::as_str)) {
        return Response::json(403, &json!({"status": "forbidden", "message": "Host 必须是 127.0.0.1"}));
    }
    let origin = req.headers.get("origin").cloned();
    let cors_origin = match &origin {
        Some(o) if origin_allowed(o) => Some(o.clone()),
        Some(o) => {
            return Response::json(403, &json!({"status": "forbidden", "message": format!("不放行的来源：{o}")}));
        }
        None => None,
    };

    let mut resp = route(req, state);
    resp.cors_origin = cors_origin;
    resp
}

fn route(req: &Request, state: &ServerState) -> Response {
    if req.method == "OPTIONS" {
        return Response {
            status: 204,
            body: Vec::new(),
            content_type: "text/plain",
            cors_origin: None,
        };
    }
    if req.method != "GET" && req.method != "HEAD" {
        return Response::json(405, &json!({"status": "error", "message": "只支持 GET"}));
    }
    let segs: Vec<&str> = req.path.trim_matches('/').split('/').collect();
    match segs.as_slice() {
        ["v1", "health"] | ["v1"] | [""] => {
            let cat = state.catalog.read().unwrap_or_else(|e| e.into_inner());
            Response::json(200, &cat.summary())
        }
        ["v1", "reload"] => {
            let roots = state.catalog.read().unwrap_or_else(|e| e.into_inner()).roots.clone();
            match Catalog::load(&roots) {
                Ok(newcat) => {
                    let summary = newcat.summary();
                    *state.catalog.write().unwrap_or_else(|e| e.into_inner()) = newcat;
                    info!("web-sync 重新加载数据目录");
                    Response::json(200, &summary)
                }
                Err(e) => Response::json(500, &json!({"status": "error", "message": e})),
            }
        }
        ["v1", "bili", bvid, p, "danmaku"] => {
            let Ok(p) = p.trim_start_matches(['p', 'P']).parse::<u32>() else {
                return Response::json(400, &json!({"status": "error", "message": "分 P 必须是数字"}));
            };
            if !is_bvid(bvid) || p == 0 {
                return Response::json(400, &json!({"status": "error", "message": "BV 号格式不对"}));
            }
            let cat = state.catalog.read().unwrap_or_else(|e| e.into_inner());
            let (status, body) = cat.danmaku_for(bvid, p, &state.cfg);
            Response::json(status, &body)
        }
        _ => Response::json(404, &json!({"status": "error", "message": "没有这个接口"})),
    }
}

fn serve_conn(mut stream: TcpStream, state: &ServerState) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let resp = match read_request(&mut stream) {
        Ok(req) => {
            let r = handle(&req, state);
            let bytes = r.to_bytes(req.method == "HEAD");
            info!("{} {} -> {}", req.method, req.path, r.status);
            bytes
        }
        Err(e) => Response::json(400, &json!({"status": "error", "message": e})).to_bytes(false),
    };
    let _ = stream.write_all(&resp);
    let _ = stream.flush();
}

/// 在已绑定的监听器上处理请求（阻塞）。测试里传入端口 0 的监听器。
pub fn serve(listener: TcpListener, state: Arc<ServerState>) {
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let st = Arc::clone(&state);
                thread::spawn(move || serve_conn(stream, &st));
            }
            Err(e) => warn!("web-sync 接受连接失败: {e}"),
        }
    }
}

pub struct WebSyncArgs {
    pub data: Vec<PathBuf>,
    pub port: u16,
    pub labels: Vec<String>,
}

pub fn run_web_sync(args: WebSyncArgs) -> Result<(), String> {
    if args.data.is_empty() {
        return Err("至少传一个 --data 数据目录".to_owned());
    }
    let roots: Vec<PathBuf> = args
        .data
        .iter()
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let mut cat = Catalog::load(&roots)?;
    for kv in &args.labels {
        if let Some((k, v)) = kv.split_once('=') {
            cat.labels.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    for w in &cat.warnings {
        warn!("{w}");
    }
    let listener = TcpListener::bind(("127.0.0.1", args.port))
        .map_err(|e| format!("监听 127.0.0.1:{} 失败: {e}", args.port))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let msg = format!(
        "dmc web-sync 已启动：http://{addr}/v1/health  对齐视频 {} 个，剧情弹幕 {} 条（{} 个轨文件）",
        cat.videos.len(),
        cat.records.len(),
        cat.tracks.len()
    );
    info!("{msg}");
    println!("{msg}");
    for v in cat.videos.values() {
        println!("  已对齐 {}（{}）锚点 {} 条", v.source_id(), cat.label_for(&v.source_id()), v.anchors.len());
    }
    let state = Arc::new(ServerState {
        catalog: RwLock::new(cat),
        cfg: RetimeConfig::default(),
    });
    serve(listener, state);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;


    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn sample_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // 目标视频（没有自己的弹幕轨）与两个来源视频的对齐表
        write(
            &root.join("aligned/BV1Km421H7J3_p1/BV1Km421H7J3_p1.anchors.jsonl"),
            concat!(
                r#"{"anchor_idx":0,"story_id":"s1","line_index":4,"global_line_idx":4,"visit_index":0,"t_start_ms":54000,"t_end_ms":62000,"similarity":1.0,"span_count":1,"speaker":"a","ref_text":"x","ocr_text":"x","transition":"start"}"#,
                "\n",
                r#"{"anchor_idx":1,"story_id":"s1","line_index":5,"global_line_idx":5,"visit_index":0,"t_start_ms":65000,"t_end_ms":71000,"similarity":1.0,"span_count":1,"speaker":"a","ref_text":"y","ocr_text":"y","transition":"next"}"#,
                "\n"
            ),
        );
        write(
            &root.join("aligned/m/BV1Zp421S739_p1.anchors.jsonl"),
            r#"{"story_id":"s1","line_index":4,"t_start_ms":30000,"t_end_ms":30000}
{"story_id":"s1","line_index":5,"t_start_ms":33333,"t_end_ms":35000}
"#,
        );
        // 未过滤与过滤后的同目录弹幕轨：只用过滤后的
        write(
            &root.join("aligned/m/m.fixed_danmaku.jsonl"),
            r#"{"story_id":"s1","line_index":4,"offset_ms":100,"text":"被过滤掉的","mode":1,"color":16777215,"fontsize":25,"source_id":"BV1Zp421S739#p1","source_progress_ms":0,"source_dm_id":"1"}
"#,
        );
        write(
            &root.join("aligned/m/m_filtered.fixed_danmaku.jsonl"),
            r#"{"story_id":"s1","line_index":4,"offset_ms":937,"text":"干什么！","mode":1,"color":16777215,"fontsize":25,"source_id":"BV1Zp421S739#p1","source_progress_ms":30937,"source_dm_id":"2"}
{"story_id":"s1","line_index":5,"offset_ms":500,"text":"自己的弹幕","mode":1,"color":16777215,"fontsize":25,"source_id":"BV1Km421H7J3#p1","source_progress_ms":0,"source_dm_id":"3"}
"#,
        );
        // 内容包格式的同一条弹幕（去重）+ 一条新的顶部红字
        write(
            &root.join("packs/p/fixed_danmaku.jsonl"),
            r##"{"story_id":"s1","line_index":4,"offset_secs":0.937,"text":"干什么！","mode":"scroll","color":"#FFFFFF","font_size":22.0,"source":"BV1Zp421S739#p1"}
{"story_id":"s1","line_index":5,"offset_secs":1.2,"text":"顶部","mode":"top","color":"#FE0302","font_size":22.0,"source":"BV1eT421X7Nc#p1","weight":5,"merged_count":3}
"##,
        );
        write(
            &root.join("corpus/BV1eT421X7Nc/info.json"),
            r#"{"bvid":"BV1eT421X7Nc","owner":"杨颜同学"}"#,
        );
        write(
            &root.join("corpus/BV1Zp421S739/info.json"),
            r#"{"code":0,"data":{"bvid":"BV1Zp421S739","owner":{"mid":1,"name":"cznull"}}}"#,
        );
        dir
    }

    #[test]
    fn catalog_loads_tracks_anchors_and_labels() {
        let dir = sample_dir();
        let cat = Catalog::load(&[dir.path().to_path_buf()]).unwrap();
        assert_eq!(cat.videos.len(), 2);
        assert_eq!(cat.records.len(), 3, "{:?}", cat.records);
        assert!(!cat.records.iter().any(|r| r.text == "被过滤掉的"));
        assert_eq!(cat.label_for("BV1eT421X7Nc#p1"), "杨颜同学 · P1");
        assert_eq!(cat.label_for("BV1Zp421S739#p1"), "cznull · P1");
        let top = cat.records.iter().find(|r| r.text == "顶部").unwrap();
        assert_eq!((top.mode, top.color, top.offset_ms, top.merged_count), (5, 0xFE0302, 1200, 3));
    }

    #[test]
    fn danmaku_endpoint_retimes_other_sources_and_skips_own() {
        let dir = sample_dir();
        let cat = Catalog::load(&[dir.path().to_path_buf()]).unwrap();
        let (status, body) = cat.danmaku_for("BV1Km421H7J3", 1, &RetimeConfig::default());
        assert_eq!(status, 200);
        assert_eq!(body["status"], "ok");
        let items = body["danmaku"].as_array().unwrap();
        let texts: Vec<&str> = items.iter().map(|x| x["text"].as_str().unwrap()).collect();
        assert_eq!(texts, vec!["干什么！", "顶部"]);
        assert_eq!(items[0]["t_ms"], 54_937);
        assert_eq!(items[1]["t_ms"], 66_200);
        assert_eq!(items[1]["mode"], 5);
        assert_eq!(body["stats"]["skipped_own_source"], 1);

        // cznull 视频作为目标：自己的「干什么！」不返回
        let (_, body) = cat.danmaku_for("BV1Zp421S739", 1, &RetimeConfig::default());
        let texts: Vec<&str> = body["danmaku"].as_array().unwrap().iter().map(|x| x["text"].as_str().unwrap()).collect();
        assert_eq!(texts, vec!["自己的弹幕", "顶部"]);
    }

    #[test]
    fn unaligned_video_returns_404_with_hint() {
        let dir = sample_dir();
        let cat = Catalog::load(&[dir.path().to_path_buf()]).unwrap();
        let (status, body) = cat.danmaku_for("BV1AAW26cE6Z", 1, &RetimeConfig::default());
        assert_eq!(status, 404);
        assert_eq!(body["status"], "unaligned");
        assert!(body["hint"].as_str().unwrap().contains("dmc-align align"));
        assert!(body["expected_anchor_file"].as_str().unwrap().ends_with("BV1AAW26cE6Z_p1.anchors.jsonl"));
    }

    #[test]
    fn origin_and_host_rules() {
        assert!(origin_allowed("https://www.bilibili.com"));
        assert!(origin_allowed("https://bilibili.com"));
        assert!(origin_allowed("chrome-extension://abcdefghijklmnop"));
        assert!(origin_allowed("moz-extension://1234-5678"));
        assert!(!origin_allowed("http://www.bilibili.com"));
        assert!(!origin_allowed("https://evil-bilibili.com"));
        assert!(!origin_allowed("https://bilibili.com.evil.io"));
        assert!(!origin_allowed("https://example.com"));
        assert!(!origin_allowed("null"));
        assert!(host_allowed(Some("127.0.0.1:19350")));
        assert!(host_allowed(Some("localhost:19350")));
        assert!(host_allowed(Some("[::1]:19350")));
        assert!(!host_allowed(Some("attacker.example:19350")));
    }

    #[test]
    fn anchor_file_name_parsing() {
        assert_eq!(
            parse_anchor_file_name(Path::new("x/BV1Zp421S739_p1.anchors.jsonl")),
            Some(("BV1Zp421S739".to_owned(), 1))
        );
        assert_eq!(
            parse_anchor_file_name(Path::new("BV12S411c7ie_p102.anchors.jsonl")),
            Some(("BV12S411c7ie".to_owned(), 102))
        );
        assert_eq!(parse_anchor_file_name(Path::new("main_14.anchors.jsonl")), None);
    }

    fn http(addr: std::net::SocketAddr, raw: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn http_server_serves_cors_and_rejects_foreign_origins() {
        let dir = sample_dir();
        let cat = Catalog::load(&[dir.path().to_path_buf()]).unwrap();
        let state = Arc::new(ServerState {
            catalog: RwLock::new(cat),
            cfg: RetimeConfig::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || serve(listener, state));

        let ok = http(
            addr,
            "GET /v1/bili/BV1Km421H7J3/1/danmaku HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://www.bilibili.com\r\n\r\n",
        );
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains("Access-Control-Allow-Origin: https://www.bilibili.com"));
        assert!(ok.contains("\"t_ms\":54937"));

        let pre = http(
            addr,
            "OPTIONS /v1/bili/BV1Km421H7J3/1/danmaku HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: chrome-extension://abc\r\nAccess-Control-Request-Private-Network: true\r\n\r\n",
        );
        assert!(pre.starts_with("HTTP/1.1 204"), "{pre}");
        assert!(pre.contains("Access-Control-Allow-Private-Network: true"));

        let bad = http(
            addr,
            "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://example.com\r\n\r\n",
        );
        assert!(bad.starts_with("HTTP/1.1 403"), "{bad}");
        assert!(!bad.contains("Access-Control-Allow-Origin"));

        let rebinding = http(addr, "GET /v1/health HTTP/1.1\r\nHost: evil.example\r\n\r\n");
        assert!(rebinding.starts_with("HTTP/1.1 403"));

        let unaligned = http(
            addr,
            "GET /v1/bili/BV1AAW26cE6Z/1/danmaku HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(unaligned.starts_with("HTTP/1.1 404"));
        assert!(unaligned.contains("\"status\":\"unaligned\""));
    }
}
