//! Loopback TCP ingress: one JSON object per line → [`Event`].
//!
//! Why TCP on 127.0.0.1 (not a named pipe / WebSocket): every runtime a mod can live in (BepInEx
//! IL2CPP on CoreCLR, Unity Mono, Python, Lua sockets, AutoHotkey, C++) ships a plain TCP client,
//! clients can reconnect freely while `dmc live` keeps running, and it needs no handshake or extra
//! dependency. The listener refuses non-loopback bind addresses and non-loopback peers.

use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use dmc_core::{Event, EventSource, FieldValue};
use dmc_signal::{SignalCapabilities, SignalError, SignalSource};
use serde::Serialize;
use serde_json::Value;
use tracing::{info, warn};

/// Default listen address used by `dmc live --ingress` when no address is given.
pub const DEFAULT_INGRESS_ADDR: &str = "127.0.0.1:47811";
/// Longest accepted line (bytes, excluding the newline). Longer lines are dropped whole.
pub const MAX_LINE_BYTES: usize = 64 * 1024;
/// Maximum simultaneous client connections.
pub const MAX_CLIENTS: usize = 16;

#[derive(Debug, Clone)]
pub struct IngressConfig {
    /// Listen address; must resolve to loopback only (e.g. `127.0.0.1:47811`, port 0 = any free).
    pub bind: String,
    /// `game` filled in when a pushed line omits it.
    pub default_game: String,
    /// Events buffered between the socket threads and `poll()`; overflow is dropped and counted.
    pub queue_capacity: usize,
}

impl IngressConfig {
    pub fn new(bind: impl Into<String>, default_game: impl Into<String>) -> Self {
        Self {
            bind: bind.into(),
            default_game: default_game.into(),
            queue_capacity: 4096,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct IngressTelemetry {
    pub bound_addr: Option<String>,
    pub connections_total: u64,
    pub connections_rejected: u64,
    pub lines_received: u64,
    pub events_accepted: u64,
    pub lines_rejected: u64,
    pub events_dropped_queue_full: u64,
    pub last_reject: Option<String>,
}

struct Shared {
    stop: AtomicBool,
    active_clients: AtomicUsize,
    tel: Mutex<IngressTelemetry>,
}

impl Shared {
    fn tel<F: FnOnce(&mut IngressTelemetry)>(&self, f: F) {
        if let Ok(mut t) = self.tel.lock() {
            f(&mut t);
        }
    }
}

/// [`SignalSource`] that accepts JSON-lines events from local mods and scripts.
pub struct TcpIngressSource {
    cfg: IngressConfig,
    shared: Arc<Shared>,
    rx: Option<Receiver<Event>>,
    listener_thread: Option<JoinHandle<()>>,
    bound: Option<SocketAddr>,
}

impl TcpIngressSource {
    pub fn new(cfg: IngressConfig) -> Self {
        Self {
            cfg,
            shared: Arc::new(Shared {
                stop: AtomicBool::new(false),
                active_clients: AtomicUsize::new(0),
                tel: Mutex::new(IngressTelemetry::default()),
            }),
            rx: None,
            listener_thread: None,
            bound: None,
        }
    }

    /// Actual bound address (resolves port 0) once [`SignalSource::start`] succeeded.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.bound
    }

    pub fn telemetry_snapshot(&self) -> IngressTelemetry {
        self.shared
            .tel
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default()
    }
}

impl SignalSource for TcpIngressSource {
    fn id(&self) -> &str {
        "tcp-ingress"
    }

    fn source_kind(&self) -> EventSource {
        EventSource::LocalIpc
    }

    fn capabilities(&self) -> SignalCapabilities {
        SignalCapabilities {
            zero_extra_capture: true,
            push_driven: true,
            provides_ocr: false,
            game_filter: None,
        }
    }

    fn start(&mut self) -> Result<(), SignalError> {
        if self.listener_thread.is_some() {
            return Ok(());
        }
        let addrs: Vec<SocketAddr> = self
            .cfg
            .bind
            .to_socket_addrs()
            .map_err(|e| SignalError::Unavailable(format!("bad ingress address '{}': {e}", self.cfg.bind)))?
            .collect();
        if addrs.is_empty() || addrs.iter().any(|a| !a.ip().is_loopback()) {
            return Err(SignalError::Unavailable(format!(
                "ingress address '{}' must be loopback only (127.0.0.1 / ::1)",
                self.cfg.bind
            )));
        }
        let listener = TcpListener::bind(&addrs[..])?;
        listener.set_nonblocking(true)?;
        let bound = listener.local_addr()?;
        self.bound = Some(bound);
        self.shared.tel(|t| t.bound_addr = Some(bound.to_string()));

        let (tx, rx) = bounded::<Event>(self.cfg.queue_capacity.max(16));
        self.rx = Some(rx);
        let shared = Arc::clone(&self.shared);
        let default_game = self.cfg.default_game.clone();
        self.listener_thread = Some(
            thread::Builder::new()
                .name("dmc-ingress-listen".into())
                .spawn(move || accept_loop(listener, shared, tx, default_game))?,
        );
        info!("custom trigger ingress listening on tcp://{bound}");
        Ok(())
    }

    fn poll(&mut self, out: &mut Vec<Event>) -> Result<usize, SignalError> {
        let Some(rx) = &self.rx else {
            return Ok(0);
        };
        let mut n = 0;
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
            n += 1;
        }
        Ok(n)
    }

    fn stop(&mut self) -> Result<(), SignalError> {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.listener_thread.take() {
            let _ = h.join();
        }
        self.rx = None;
        Ok(())
    }
}

impl Drop for TcpIngressSource {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, tx: Sender<Event>, default_game: String) {
    while !shared.stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if !peer.ip().is_loopback()
                    || shared.active_clients.load(Ordering::SeqCst) >= MAX_CLIENTS
                {
                    shared.tel(|t| t.connections_rejected += 1);
                    drop(stream);
                    continue;
                }
                shared.active_clients.fetch_add(1, Ordering::SeqCst);
                shared.tel(|t| t.connections_total += 1);
                let shared_c = Arc::clone(&shared);
                let tx_c = tx.clone();
                let game_c = default_game.clone();
                let spawned = thread::Builder::new()
                    .name(format!("dmc-ingress-{peer}"))
                    .spawn(move || {
                        client_loop(stream, &shared_c, &tx_c, &game_c);
                        shared_c.active_clients.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    shared.active_clients.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(15)),
            Err(e) => {
                warn!("ingress accept error: {e}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn client_loop(mut stream: TcpStream, shared: &Shared, tx: &Sender<Event>, default_game: &str) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_nodelay(true);
    let mut chunk = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::with_capacity(1024);
    let mut skipping_oversize = false;

    let handle_line = |raw: &[u8], shared: &Shared| {
        shared.tel(|t| t.lines_received += 1);
        let text = match std::str::from_utf8(raw) {
            Ok(s) => s.trim(),
            Err(_) => {
                reject(shared, "line is not valid UTF-8".into());
                return;
            }
        };
        if text.is_empty() || text.starts_with('#') || text.starts_with("//") {
            return;
        }
        match parse_ingress_line(text, default_game, now_unix_ms()) {
            Ok(ev) => match tx.try_send(ev) {
                Ok(()) => shared.tel(|t| t.events_accepted += 1),
                Err(TrySendError::Full(_)) => shared.tel(|t| t.events_dropped_queue_full += 1),
                Err(TrySendError::Disconnected(_)) => {}
            },
            Err(msg) => reject(shared, msg),
        }
    };

    while !shared.stop.load(Ordering::SeqCst) {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                continue;
            }
            Err(_) => break,
        };
        let mut rest = &chunk[..n];
        while let Some(pos) = rest.iter().position(|&b| b == b'\n') {
            if skipping_oversize {
                skipping_oversize = false;
            } else {
                pending.extend_from_slice(&rest[..pos]);
                handle_line(&pending, shared);
            }
            pending.clear();
            rest = &rest[pos + 1..];
        }
        if !skipping_oversize {
            pending.extend_from_slice(rest);
            if pending.len() > MAX_LINE_BYTES {
                pending.clear();
                skipping_oversize = true;
                shared.tel(|t| t.lines_received += 1);
                reject(shared, format!("line longer than {MAX_LINE_BYTES} bytes"));
            }
        }
    }
    // A final line without trailing newline still counts when the client closes cleanly.
    if !skipping_oversize && !pending.is_empty() {
        let tail = std::mem::take(&mut pending);
        handle_line(&tail, shared);
    }
}

fn reject(shared: &Shared, msg: String) {
    warn!("ingress rejected line: {msg}");
    shared.tel(|t| {
        t.lines_rejected += 1;
        t.last_reject = Some(msg);
    });
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Parse one pushed line into an [`Event`].
///
/// The line is a `dmc_core::Event` in JSON with friendlier defaults: only `kind` is required;
/// `game` defaults to `default_game`, `source` to `local_ipc`, `t` to 0 (the live loop restamps
/// it anyway), `fields` to `{}`. `ingress_unix_ms` is always added; `capture_unix_ms` is added
/// when the client did not send one, so end-to-end latency is measured from arrival.
pub fn parse_ingress_line(line: &str, default_game: &str, recv_unix_ms: u64) -> Result<Event, String> {
    let mut v: Value = serde_json::from_str(line).map_err(|e| format!("invalid JSON: {e}"))?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| "event must be a JSON object".to_owned())?;
    match obj.get("kind") {
        Some(Value::String(s)) if !s.trim().is_empty() => {}
        _ => return Err("missing non-empty string field 'kind'".to_owned()),
    }
    for (key, default) in [
        ("game", Value::from(default_game)),
        ("source", Value::from(EventSource::LocalIpc.as_str())),
        ("t", Value::from(0.0)),
        ("fields", Value::Object(Default::default())),
    ] {
        if obj.get(key).is_none_or(Value::is_null) {
            obj.insert(key.to_owned(), default);
        }
    }
    if !obj["fields"].is_object() {
        return Err("'fields' must be a JSON object".to_owned());
    }
    let mut ev: Event = serde_json::from_value(v).map_err(|e| {
        format!("not a dmc Event ({e}); field values must be null/bool/number/string/list")
    })?;
    let recv = FieldValue::Int(recv_unix_ms as i64);
    ev.fields.insert("ingress_unix_ms".into(), recv.clone());
    ev.fields.entry("capture_unix_ms".into()).or_insert(recv);
    Ok(ev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Instant;

    #[test]
    fn parse_fills_defaults_and_keeps_fields() {
        let ev = parse_ingress_line(
            r#"{"kind":"story_line","fields":{"story_id":"S1","line_index":3,"speaker":"但丁"}}"#,
            "limbus",
            1234,
        )
        .unwrap();
        assert_eq!(ev.game, "limbus");
        assert_eq!(ev.source, EventSource::LocalIpc);
        assert_eq!(ev.kind, "story_line");
        assert_eq!(ev.field("line_index").and_then(FieldValue::as_u32), Some(3));
        assert_eq!(ev.field("ingress_unix_ms").and_then(FieldValue::as_i64), Some(1234));
        assert_eq!(ev.field("capture_unix_ms").and_then(FieldValue::as_i64), Some(1234));
    }

    #[test]
    fn parse_respects_explicit_values() {
        let ev = parse_ingress_line(
            r#"{"source":"limbus_mod","game":"g2","kind":"k","t":5.5,"fields":{"capture_unix_ms":99}}"#,
            "limbus",
            1234,
        )
        .unwrap();
        assert_eq!(ev.source.as_str(), "limbus_mod");
        assert_eq!(ev.game, "g2");
        assert_eq!(ev.t, 5.5);
        assert_eq!(ev.field("capture_unix_ms").and_then(FieldValue::as_i64), Some(99));
    }

    #[test]
    fn parse_rejects_bad_lines() {
        for bad in [
            "not json",
            "[1,2]",
            r#"{"game":"x"}"#,
            r#"{"kind":""}"#,
            r#"{"kind":"k","fields":[1]}"#,
            r#"{"kind":"k","fields":{"nested":{"a":1}}}"#,
        ] {
            assert!(parse_ingress_line(bad, "g", 0).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn refuses_non_loopback_bind() {
        let mut src = TcpIngressSource::new(IngressConfig::new("0.0.0.0:0", "g"));
        assert!(src.start().is_err());
    }

    fn poll_until(src: &mut TcpIngressSource, want: usize) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut out = Vec::new();
        while out.len() < want && Instant::now() < deadline {
            src.poll(&mut out).unwrap();
            thread::sleep(Duration::from_millis(10));
        }
        out
    }

    #[test]
    fn tcp_roundtrip_multiple_clients_split_writes_and_rejects() {
        let mut src = TcpIngressSource::new(IngressConfig::new("127.0.0.1:0", "limbus"));
        src.start().unwrap();
        let addr = src.local_addr().unwrap();

        let mut a = TcpStream::connect(addr).unwrap();
        // One event split across two writes, a CRLF line, a comment, a bad line, a good line.
        a.write_all(br#"{"kind":"battle.clash","fields":{"res"#).unwrap();
        a.flush().unwrap();
        thread::sleep(Duration::from_millis(30));
        a.write_all(b"ult\":\"win\"}}\r\n# comment\nnot-json\n{\"kind\":\"battle.turn\",\"fields\":{\"turn\":2}}\n").unwrap();

        let mut b = TcpStream::connect(addr).unwrap();
        // Last line without trailing newline, delivered on close.
        b.write_all("{\"kind\":\"story_line\",\"fields\":{\"story_id\":\"S\",\"line_index\":1,\"text\":\"中文\"}}".as_bytes())
            .unwrap();
        drop(b);

        let got = poll_until(&mut src, 3);
        let kinds: Vec<&str> = got.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(got.len(), 3, "kinds={kinds:?}");
        assert!(kinds.contains(&"battle.clash"));
        assert!(kinds.contains(&"battle.turn"));
        assert!(kinds.contains(&"story_line"));
        let clash = got.iter().find(|e| e.kind == "battle.clash").unwrap();
        assert_eq!(clash.field("result").and_then(FieldValue::as_str), Some("win"));

        // Oversized line is dropped, the following line still parses.
        let big = vec![b'x'; MAX_LINE_BYTES + 10];
        a.write_all(&big).unwrap();
        a.write_all(b"\n{\"kind\":\"after_big\"}\n").unwrap();
        let got2 = poll_until(&mut src, 1);
        assert_eq!(got2.len(), 1);
        assert_eq!(got2[0].kind, "after_big");

        let tel = src.telemetry_snapshot();
        assert_eq!(tel.connections_total, 2);
        assert_eq!(tel.events_accepted, 4);
        assert_eq!(tel.lines_rejected, 2, "{tel:?}");
        src.stop().unwrap();
    }
}
