//! Read-only memory trigger: follow pointer chains with `ReadProcessMemory` and emit an event
//! whenever a configured value changes.
//!
//! Safety rules: the process handle is opened with `PROCESS_VM_READ |
//! PROCESS_QUERY_LIMITED_INFORMATION` only — no injection, no writes, no debugger attach.
//! Official clients guarded by anti-cheat are refused outright (see [`DENIED_PROCESSES`]).
//!
//! Pointer chain semantics (same as Cheat Engine's pointer notation):
//! `addr = module_base + base_offset`, then for every `o` in `offsets`:
//! `addr = read_pointer(addr) + o`; finally read the value at `addr`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use dmc_core::{Event, EventSource, FieldValue};
use dmc_signal::{SignalCapabilities, SignalError, SignalSource};
use serde::{Deserialize, Deserializer, Serialize};
use tracing::info;

/// Official clients protected by anti-cheat. Reading their memory risks account bans, so
/// configs that target them are rejected (lower-case executable names).
pub const DENIED_PROCESSES: &[&str] = &[
    "arknights.exe",
    "endfield.exe",
    "starrail.exe",
    "zenlesszonezero.exe",
    "genshinimpact.exe",
    "yuanshen.exe",
    "bluearchive.exe",
    "wutheringwaves.exe",
    "client-win64-shipping.exe",
];

const MIN_INTERVAL_MS: u64 = 10;
const ATTACH_RETRY: Duration = Duration::from_secs(1);

/// Number that may be written as JSON number or as `"0x1F"` / `"-0x10"` / `"42"` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Num(pub i64);

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            I(i64),
            S(String),
        }
        match Raw::deserialize(d)? {
            Raw::I(v) => Ok(Num(v)),
            Raw::S(s) => parse_num(&s).map(Num).map_err(serde::de::Error::custom),
        }
    }
}

fn parse_num(s: &str) -> Result<i64, String> {
    let t = s.trim().replace('_', "");
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b.trim()),
        None => (false, t.trim_start_matches('+').trim()),
    };
    let v = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i64::from_str_radix(h, 16)
    } else {
        body.parse::<i64>()
    }
    .map_err(|e| format!("bad number '{s}': {e}"))?;
    Ok(if neg { -v } else { v })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemValueType {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Bool,
    /// Pointer-sized unsigned integer (useful to watch "which object is current").
    Ptr,
    /// NUL-terminated UTF-8 bytes, up to `max_len` bytes.
    Utf8,
    /// NUL-terminated UTF-16LE, up to `max_len` code units.
    Utf16,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemoryFieldConfig {
    pub name: String,
    /// Module whose base address the chain starts from (default: the process executable).
    #[serde(default)]
    pub module: Option<String>,
    pub base_offset: Num,
    #[serde(default)]
    pub offsets: Vec<Num>,
    #[serde(rename = "type")]
    pub value_type: MemValueType,
    /// For `utf8` (bytes) / `utf16` (code units). Default 64.
    #[serde(default)]
    pub max_len: Option<usize>,
    /// Event kind to emit (default `mem.<name>`).
    #[serde(default)]
    pub event_kind: Option<String>,
    /// For floats: ignore changes smaller than this. Default 0 (any change).
    #[serde(default)]
    pub min_delta: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemorySourceConfig {
    /// Instance id used in logs (default `mem-<process>`).
    #[serde(default)]
    pub id: Option<String>,
    pub game: String,
    /// Executable name, case-insensitive (e.g. `MyGame.exe`).
    pub process: String,
    /// Attach to this PID instead of the first process with a matching name.
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
    /// 8 for 64-bit targets (default), 4 for 32-bit targets.
    #[serde(default = "default_pointer_size")]
    pub pointer_size: u8,
    pub fields: Vec<MemoryFieldConfig>,
}

fn default_interval_ms() -> u64 {
    200
}
fn default_pointer_size() -> u8 {
    8
}

impl MemorySourceConfig {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let cfg: Self = serde_json::from_str(text).map_err(|e| format!("memory config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read memory config '{}': {e}", path.display()))?;
        Self::from_json(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn validate(&self) -> Result<(), String> {
        let proc_lc = self.process.to_ascii_lowercase();
        if DENIED_PROCESSES.contains(&proc_lc.as_str()) {
            return Err(format!(
                "process '{}' is an anti-cheat protected official client; memory reading is refused",
                self.process
            ));
        }
        if self.process.trim().is_empty() {
            return Err("'process' must not be empty".into());
        }
        if !matches!(self.pointer_size, 4 | 8) {
            return Err("'pointer_size' must be 4 or 8".into());
        }
        if self.fields.is_empty() {
            return Err("at least one entry in 'fields' is required".into());
        }
        let mut names = std::collections::HashSet::new();
        for f in &self.fields {
            if f.name.trim().is_empty() || !names.insert(f.name.as_str()) {
                return Err(format!("field name '{}' is empty or duplicated", f.name));
            }
        }
        Ok(())
    }

    fn instance_id(&self) -> String {
        self.id
            .clone()
            .unwrap_or_else(|| format!("mem-{}", self.process.to_ascii_lowercase()))
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct MemoryTelemetry {
    pub id: String,
    pub process: String,
    pub attached_pid: Option<u32>,
    pub attach_count: u64,
    pub samples: u64,
    pub reads_ok: u64,
    pub reads_failed: u64,
    pub change_events: u64,
    pub last_error: Option<String>,
}

/// Sampled value; strings compare exactly, numbers numerically.
#[derive(Debug, Clone, PartialEq)]
enum Sample {
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
}

impl Sample {
    fn to_field(&self) -> FieldValue {
        match self {
            Self::Int(v) => FieldValue::Int(*v),
            Self::Float(v) => FieldValue::Float(*v),
            Self::Bool(v) => FieldValue::Bool(*v),
            Self::Text(s) => FieldValue::String(s.clone()),
        }
    }

    fn changed_from(&self, prev: &Sample, min_delta: f64) -> bool {
        match (self, prev) {
            (Self::Float(a), Self::Float(b)) => {
                if a.is_nan() || b.is_nan() {
                    a.is_nan() != b.is_nan()
                } else {
                    (a - b).abs() > min_delta.max(0.0) || (min_delta <= 0.0 && a != b)
                }
            }
            _ => self != prev,
        }
    }
}

/// Byte source used by the sampler; real impl is `ReadProcessMemory`, tests can fake it.
pub trait MemoryReader {
    /// Fill `buf` completely from `addr`; return false on any failure.
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool;
}

/// Resolve the pointer chain and decode the value. `None` = unreadable right now (null pointer,
/// unmapped page, module not loaded yet).
fn sample_field<R: MemoryReader + ?Sized>(
    reader: &R,
    module_base: u64,
    field: &MemoryFieldConfig,
    pointer_size: u8,
) -> Option<Sample> {
    let mut addr = module_base.checked_add_signed(field.base_offset.0)?;
    for off in &field.offsets {
        let ptr = read_uint(reader, addr, pointer_size as usize)?;
        if ptr == 0 {
            return None;
        }
        addr = ptr.checked_add_signed(off.0)?;
    }
    decode(reader, addr, field.value_type, field.max_len.unwrap_or(64), pointer_size)
}

fn read_uint<R: MemoryReader + ?Sized>(reader: &R, addr: u64, size: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    if !reader.read(addr, &mut b[..size]) {
        return None;
    }
    Some(u64::from_le_bytes(b))
}

fn read_arr<const N: usize, R: MemoryReader + ?Sized>(reader: &R, addr: u64) -> Option<[u8; N]> {
    let mut b = [0u8; N];
    reader.read(addr, &mut b).then_some(b)
}

/// Read up to `len` bytes; shrinks the request when the tail crosses an unreadable page.
fn read_prefix<R: MemoryReader + ?Sized>(reader: &R, addr: u64, len: usize) -> Option<Vec<u8>> {
    let mut n = len.max(1);
    loop {
        let mut buf = vec![0u8; n];
        if reader.read(addr, &mut buf) {
            return Some(buf);
        }
        if n == 1 {
            return None;
        }
        n /= 2;
    }
}

fn decode<R: MemoryReader + ?Sized>(
    reader: &R,
    addr: u64,
    ty: MemValueType,
    max_len: usize,
    pointer_size: u8,
) -> Option<Sample> {
    use MemValueType as T;
    Some(match ty {
        T::I8 => Sample::Int(i8::from_le_bytes(read_arr::<1, _>(reader, addr)?) as i64),
        T::U8 => Sample::Int(u8::from_le_bytes(read_arr::<1, _>(reader, addr)?) as i64),
        T::I16 => Sample::Int(i16::from_le_bytes(read_arr::<2, _>(reader, addr)?) as i64),
        T::U16 => Sample::Int(u16::from_le_bytes(read_arr::<2, _>(reader, addr)?) as i64),
        T::I32 => Sample::Int(i32::from_le_bytes(read_arr::<4, _>(reader, addr)?) as i64),
        T::U32 => Sample::Int(u32::from_le_bytes(read_arr::<4, _>(reader, addr)?) as i64),
        T::I64 => Sample::Int(i64::from_le_bytes(read_arr::<8, _>(reader, addr)?)),
        T::U64 => Sample::Int(u64::from_le_bytes(read_arr::<8, _>(reader, addr)?) as i64),
        T::Ptr => Sample::Int(read_uint(reader, addr, pointer_size as usize)? as i64),
        T::F32 => Sample::Float(f32::from_le_bytes(read_arr::<4, _>(reader, addr)?) as f64),
        T::F64 => Sample::Float(f64::from_le_bytes(read_arr::<8, _>(reader, addr)?)),
        T::Bool => Sample::Bool(read_arr::<1, _>(reader, addr)?[0] != 0),
        T::Utf8 => {
            let raw = read_prefix(reader, addr, max_len)?;
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            Sample::Text(String::from_utf8_lossy(&raw[..end]).into_owned())
        }
        T::Utf16 => {
            let raw = read_prefix(reader, addr, max_len.saturating_mul(2))?;
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            Sample::Text(String::from_utf16_lossy(&units))
        }
    })
}

struct Attached {
    pid: u32,
    process: platform::Process,
    module_bases: BTreeMap<String, u64>,
}

/// [`SignalSource`] polling configured pointer chains in another process.
pub struct MemorySignalSource {
    cfg: MemorySourceConfig,
    id: String,
    attached: Option<Attached>,
    last_values: BTreeMap<String, Sample>,
    next_sample: Instant,
    next_attach: Instant,
    started_at: Instant,
    tel: MemoryTelemetry,
}

impl MemorySignalSource {
    pub fn new(cfg: MemorySourceConfig) -> Result<Self, String> {
        cfg.validate()?;
        let id = cfg.instance_id();
        let now = Instant::now();
        Ok(Self {
            tel: MemoryTelemetry {
                id: id.clone(),
                process: cfg.process.clone(),
                ..Default::default()
            },
            cfg,
            id,
            attached: None,
            last_values: BTreeMap::new(),
            next_sample: now,
            next_attach: now,
            started_at: now,
        })
    }

    pub fn telemetry_snapshot(&self) -> MemoryTelemetry {
        self.tel.clone()
    }

    fn event(&self, kind: &str) -> Event {
        Event::new(
            EventSource::Custom("memory_read".into()),
            &self.cfg.game,
            kind,
            self.started_at.elapsed().as_secs_f64(),
        )
        .with_field("process", self.cfg.process.clone())
    }

    fn try_attach(&mut self, out: &mut Vec<Event>) -> bool {
        let now = Instant::now();
        if now < self.next_attach {
            return false;
        }
        self.next_attach = now + ATTACH_RETRY;
        let pid = match self.cfg.pid {
            Some(p) => Some(p),
            None => platform::find_process(&self.cfg.process),
        };
        let Some(pid) = pid else {
            return false;
        };
        match platform::Process::open_read_only(pid) {
            Ok(process) => {
                info!("[{}] attached read-only to {} (pid {pid})", self.id, self.cfg.process);
                self.attached = Some(Attached {
                    pid,
                    process,
                    module_bases: BTreeMap::new(),
                });
                self.last_values.clear();
                self.tel.attached_pid = Some(pid);
                self.tel.attach_count += 1;
                out.push(self.event("mem.attached").with_field("pid", pid as i64));
                true
            }
            Err(e) => {
                self.tel.last_error = Some(format!("open pid {pid}: {e}"));
                false
            }
        }
    }

    fn sample_once(&mut self, out: &mut Vec<Event>) -> usize {
        let Some(att) = self.attached.as_mut() else {
            return 0;
        };
        if !att.process.is_alive() {
            let pid = att.pid;
            self.attached = None;
            self.tel.attached_pid = None;
            out.push(self.event("mem.detached").with_field("pid", pid as i64));
            return 1;
        }
        self.tel.samples += 1;
        let mut emitted = 0;
        let mut changes: Vec<(String, String, Sample, Option<Sample>)> = Vec::new();
        for field in &self.cfg.fields {
            let module = field.module.clone().unwrap_or_else(|| self.cfg.process.clone());
            let key = module.to_ascii_lowercase();
            let base = match att.module_bases.get(&key) {
                Some(b) => Some(*b),
                None => {
                    let b = platform::module_base(att.pid, &module);
                    if let Some(b) = b {
                        att.module_bases.insert(key, b);
                    }
                    b
                }
            };
            let sample = base.and_then(|b| sample_field(&att.process, b, field, self.cfg.pointer_size));
            let Some(sample) = sample else {
                self.tel.reads_failed += 1;
                continue;
            };
            self.tel.reads_ok += 1;
            let prev = self.last_values.get(&field.name);
            let changed = match prev {
                None => true,
                Some(p) => sample.changed_from(p, field.min_delta.unwrap_or(0.0)),
            };
            if changed {
                let kind = field
                    .event_kind
                    .clone()
                    .unwrap_or_else(|| format!("mem.{}", field.name));
                changes.push((field.name.clone(), kind, sample, prev.cloned()));
            }
        }
        for (name, kind, sample, prev) in changes {
            let ev = self
                .event(&kind)
                .with_field("field", name.clone())
                .with_field("value", sample.to_field())
                .with_field("prev", prev.as_ref().map(Sample::to_field).unwrap_or(FieldValue::Null))
                .with_field(name.clone(), sample.to_field());
            out.push(ev);
            self.last_values.insert(name, sample);
            emitted += 1;
        }
        self.tel.change_events += emitted as u64;
        emitted
    }
}

impl SignalSource for MemorySignalSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn source_kind(&self) -> EventSource {
        EventSource::Custom("memory_read".into())
    }

    fn capabilities(&self) -> SignalCapabilities {
        SignalCapabilities {
            zero_extra_capture: true,
            push_driven: false,
            provides_ocr: false,
            game_filter: Some(self.cfg.game.clone()),
        }
    }

    fn start(&mut self) -> Result<(), SignalError> {
        if !platform::SUPPORTED {
            return Err(SignalError::Unavailable("memory reading is Windows-only".into()));
        }
        Ok(())
    }

    fn poll(&mut self, out: &mut Vec<Event>) -> Result<usize, SignalError> {
        let before = out.len();
        if self.attached.is_none() && !self.try_attach(out) {
            return Ok(out.len() - before);
        }
        let now = Instant::now();
        if now >= self.next_sample {
            self.next_sample = now + Duration::from_millis(self.cfg.interval_ms.max(MIN_INTERVAL_MS));
            self.sample_once(out);
        }
        Ok(out.len() - before)
    }

    fn stop(&mut self) -> Result<(), SignalError> {
        self.attached = None;
        Ok(())
    }
}

/// Find a running process by executable name (case-insensitive). Windows only.
pub fn find_process(name: &str) -> Option<u32> {
    platform::find_process(name)
}

/// Base address of `module` inside process `pid` (case-insensitive name). Windows only.
pub fn module_base(pid: u32, module: &str) -> Option<u64> {
    platform::module_base(pid, module)
}

#[cfg(windows)]
mod platform {
    use super::MemoryReader;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
        MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    pub const SUPPORTED: bool = true;
    const STILL_ACTIVE: u32 = 259;

    struct Snapshot(HANDLE);
    impl Drop for Snapshot {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn wide_name(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    pub fn find_process(name: &str) -> Option<u32> {
        unsafe {
            let snap = Snapshot(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?);
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut ok = Process32FirstW(snap.0, &mut entry).is_ok();
            while ok {
                if wide_name(&entry.szExeFile).eq_ignore_ascii_case(name) {
                    return Some(entry.th32ProcessID);
                }
                ok = Process32NextW(snap.0, &mut entry).is_ok();
            }
            None
        }
    }

    pub fn module_base(pid: u32, module: &str) -> Option<u64> {
        unsafe {
            let snap = Snapshot(
                CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid).ok()?,
            );
            let mut entry = MODULEENTRY32W {
                dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
                ..Default::default()
            };
            let mut ok = Module32FirstW(snap.0, &mut entry).is_ok();
            while ok {
                if wide_name(&entry.szModule).eq_ignore_ascii_case(module) {
                    return Some(entry.modBaseAddr as u64);
                }
                ok = Module32NextW(snap.0, &mut entry).is_ok();
            }
            None
        }
    }

    /// Read-only process handle (`PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION`).
    pub struct Process(HANDLE);

    // SAFETY: a process HANDLE is a kernel object reference usable from any thread.
    unsafe impl Send for Process {}

    impl Process {
        pub fn open_read_only(pid: u32) -> Result<Self, String> {
            unsafe {
                OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                    .map(Process)
                    .map_err(|e| e.to_string())
            }
        }

        pub fn is_alive(&self) -> bool {
            let mut code = 0u32;
            unsafe { GetExitCodeProcess(self.0, &mut code).is_ok() && code == STILL_ACTIVE }
        }
    }

    impl MemoryReader for Process {
        fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
            if addr == 0 || buf.is_empty() {
                return false;
            }
            let mut got = 0usize;
            unsafe {
                ReadProcessMemory(
                    self.0,
                    addr as usize as *const core::ffi::c_void,
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    Some(&mut got),
                )
                .is_ok()
                    && got == buf.len()
            }
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::MemoryReader;
    pub const SUPPORTED: bool = false;
    pub fn find_process(_: &str) -> Option<u32> {
        None
    }
    pub fn module_base(_: u32, _: &str) -> Option<u64> {
        None
    }
    pub struct Process;
    impl Process {
        pub fn open_read_only(_: u32) -> Result<Self, String> {
            Err("unsupported platform".into())
        }
        pub fn is_alive(&self) -> bool {
            false
        }
    }
    impl MemoryReader for Process {
        fn read(&self, _: u64, _: &mut [u8]) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flat fake address space starting at `base`.
    struct FakeMem {
        base: u64,
        bytes: Vec<u8>,
    }

    impl MemoryReader for FakeMem {
        fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
            let Some(start) = addr.checked_sub(self.base) else {
                return false;
            };
            let start = start as usize;
            let Some(slice) = self.bytes.get(start..start + buf.len()) else {
                return false;
            };
            buf.copy_from_slice(slice);
            true
        }
    }

    fn field(json: &str) -> MemoryFieldConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn parses_hex_and_signed_numbers() {
        assert_eq!(parse_num("0x1F").unwrap(), 31);
        assert_eq!(parse_num("-0x10").unwrap(), -16);
        assert_eq!(parse_num(" 42 ").unwrap(), 42);
        assert_eq!(parse_num("0x1_000").unwrap(), 4096);
        assert!(parse_num("zz").is_err());
        let f = field(r#"{"name":"hp","base_offset":"0x20","offsets":[16,"0x8"],"type":"i32"}"#);
        assert_eq!(f.base_offset, Num(0x20));
        assert_eq!(f.offsets, vec![Num(16), Num(8)]);
    }

    #[test]
    fn follows_pointer_chain_and_decodes_types() {
        let base = 0x1000u64;
        let mut bytes = vec![0u8; 0x200];
        // module+0x10 -> pointer to 0x1100 ; [0x1100+0x8] -> pointer to 0x1180 ; value at 0x1180+0x4
        bytes[0x10..0x18].copy_from_slice(&0x1100u64.to_le_bytes());
        bytes[0x108..0x110].copy_from_slice(&0x1180u64.to_le_bytes());
        bytes[0x184..0x188].copy_from_slice(&(-7i32).to_le_bytes());
        bytes[0x1A0..0x1A4].copy_from_slice(&1.5f32.to_le_bytes());
        bytes[0x1B0..0x1B6].copy_from_slice(b"Dante\0");
        let utf16: Vec<u8> = "但丁".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        bytes[0x1C0..0x1C0 + utf16.len()].copy_from_slice(&utf16);
        let mem = FakeMem { base, bytes };

        let hp = field(r#"{"name":"hp","base_offset":"0x10","offsets":["0x8","0x4"],"type":"i32"}"#);
        assert_eq!(sample_field(&mem, base, &hp, 8), Some(Sample::Int(-7)));
        let sp = field(r#"{"name":"s","base_offset":"0x1A0","type":"f32"}"#);
        assert_eq!(sample_field(&mem, base, &sp, 8), Some(Sample::Float(1.5)));
        let nm = field(r#"{"name":"n","base_offset":"0x1B0","type":"utf8","max_len":16}"#);
        assert_eq!(sample_field(&mem, base, &nm, 8), Some(Sample::Text("Dante".into())));
        // max_len runs past the end of the fake region: shrinking read still decodes.
        let w = field(r#"{"name":"w","base_offset":"0x1C0","type":"utf16","max_len":64}"#);
        assert_eq!(sample_field(&mem, base, &w, 8), Some(Sample::Text("但丁".into())));
        // Null pointer in chain → unreadable, not a crash.
        let broken = field(r#"{"name":"b","base_offset":"0x20","offsets":["0x0"],"type":"i32"}"#);
        assert_eq!(sample_field(&mem, base, &broken, 8), None);
        // 32-bit pointer size.
        let mut b32 = vec![0u8; 0x40];
        b32[0..4].copy_from_slice(&0x2010u32.to_le_bytes());
        b32[0x14..0x18].copy_from_slice(&99u32.to_le_bytes());
        let mem32 = FakeMem { base: 0x2000, bytes: b32 };
        let f32p = field(r#"{"name":"x","base_offset":0,"offsets":[4],"type":"u32"}"#);
        assert_eq!(sample_field(&mem32, 0x2000, &f32p, 4), Some(Sample::Int(99)));
    }

    #[test]
    fn float_min_delta() {
        let a = Sample::Float(1.00);
        assert!(!Sample::Float(1.04).changed_from(&a, 0.05));
        assert!(Sample::Float(1.06).changed_from(&a, 0.05));
        assert!(Sample::Float(1.0000001).changed_from(&a, 0.0));
        assert!(!Sample::Float(1.0).changed_from(&a, 0.0));
    }

    #[test]
    fn denies_anti_cheat_clients_and_bad_configs() {
        let ok = r#"{"game":"g","process":"Demo.exe","fields":[{"name":"a","base_offset":0,"type":"u8"}]}"#;
        assert!(MemorySourceConfig::from_json(ok).is_ok());
        let denied = ok.replace("Demo.exe", "Arknights.exe");
        let err = MemorySourceConfig::from_json(&denied).unwrap_err();
        assert!(err.contains("anti-cheat"), "{err}");
        assert!(MemorySourceConfig::from_json(&ok.replace("\"fields\":[{\"name\":\"a\",\"base_offset\":0,\"type\":\"u8\"}]", "\"fields\":[]")).is_err());
        let dup = r#"{"game":"g","process":"D.exe","fields":[{"name":"a","base_offset":0,"type":"u8"},{"name":"a","base_offset":1,"type":"u8"}]}"#;
        assert!(MemorySourceConfig::from_json(dup).is_err());
        let ps = ok.replace("\"fields\"", "\"pointer_size\":2,\"fields\"");
        assert!(MemorySourceConfig::from_json(&ps).is_err());
    }
}
