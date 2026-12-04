use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
    WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::PCWSTR;

const QUEUE_CAPACITY: usize = 128;
/// Hard cap on any single overlapped Named Pipe write so a stalled consumer can NEVER hang the writer.
const PIPE_WRITE_TIMEOUT_MS: u32 = 50;

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Non-blocking pipe sender that runs all I/O on a background thread.
/// Host callbacks check `is_connected()` and call `try_send()`, which NEVER blocks.
pub struct NonBlockingPipeClient {
    tx: Sender<String>,
    connected: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    log_enabled: bool,
    worker: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl NonBlockingPipeClient {
    pub fn start(pipe_name: String, log_path: Option<String>) -> Self {
        let (tx, rx) = bounded::<String>(QUEUE_CAPACITY);
        let connected = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let log_enabled = log_path.is_some();

        let connected_bg = Arc::clone(&connected);
        let dropped_bg = Arc::clone(&dropped);
        let shutdown_bg = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name("dmc-maa-pipe-writer".to_string())
            .spawn(move || {
                writer_loop(
                    &pipe_name,
                    log_path.as_deref(),
                    rx,
                    connected_bg,
                    dropped_bg,
                    shutdown_bg,
                );
            })
            .ok();

        Self {
            tx,
            connected,
            dropped,
            shutdown,
            log_enabled,
            worker: std::sync::Mutex::new(handle),
        }
    }

    /// Fast atomic check: returns true if an external consumer is connected or debug log is enabled.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.connected.load(Ordering::Relaxed) || self.log_enabled
    }

    #[inline]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn dropped_total(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Strictly non-blocking enqueue. Drops immediately when disconnected or queue full.
    #[inline]
    pub fn try_send(&self, line: String) -> bool {
        if !self.is_active() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        match self.tx.try_send(line) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Bounded non-stalling flush (waits at most `max_wait` for queued lines to drain).
    pub fn flush_bounded(&self, max_wait: Duration) {
        let start = std::time::Instant::now();
        while !self.tx.is_empty() && self.is_active() && start.elapsed() < max_wait {
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Signals background worker to exit and waits briefly without hanging host exit.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(mut guard) = self.worker.lock()
            && let Some(h) = guard.take() {
                let start = std::time::Instant::now();
                while !h.is_finished() && start.elapsed() < Duration::from_millis(200) {
                    thread::sleep(Duration::from_millis(10));
                }
                if h.is_finished() {
                    let _ = h.join();
                }
            }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn open_pipe_nonblocking(pipe_name: &str) -> Option<OwnedHandle> {
    let wide = to_wide_null(pipe_name);
    let res = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    };
    match res {
        Ok(h) if !h.is_invalid() && !h.0.is_null() => Some(OwnedHandle(h)),
        _ => None,
    }
}

fn write_overlapped_timeout(pipe: HANDLE, event: HANDLE, data: &[u8], timeout_ms: u32) -> bool {
    let mut offset = 0usize;
    while offset < data.len() {
        let _ = unsafe { ResetEvent(event) };
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut written: u32 = 0;

        let res = unsafe { WriteFile(pipe, Some(&data[offset..]), Some(&mut written), Some(&mut ov)) };
        match res {
            Ok(()) => {
                if written == 0 {
                    return false;
                }
                offset += written as usize;
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return false;
                }
                let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
                if wait != WAIT_OBJECT_0 {
                    // Consumer stalled or hung: cancel immediately so we NEVER block.
                    unsafe {
                        let _ = CancelIoEx(pipe, Some(&ov));
                        let mut dummy = 0u32;
                        let _ = GetOverlappedResult(pipe, &ov, &mut dummy, true);
                    }
                    return false;
                }
                let mut transferred = 0u32;
                if unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, false) }.is_err()
                    || transferred == 0
                {
                    return false;
                }
                offset += transferred as usize;
            }
        }
    }
    true
}

fn writer_loop(
    pipe_name: &str,
    log_path: Option<&str>,
    rx: Receiver<String>,
    connected: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
) {
    let event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(h) => OwnedHandle(h),
        Err(_) => return,
    };

    let mut log_file = log_path.and_then(|p| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });

    let mut pipe: Option<OwnedHandle> = None;
    let mut backoff_ms: u64 = 50;
    let mut last_connect_try = std::time::Instant::now() - Duration::from_secs(10);

    while !shutdown.load(Ordering::Acquire) {
        if pipe.is_none() && last_connect_try.elapsed() >= Duration::from_millis(backoff_ms) {
            last_connect_try = std::time::Instant::now();
            if let Some(h) = open_pipe_nonblocking(pipe_name) {
                pipe = Some(h);
                connected.store(true, Ordering::Release);
                backoff_ms = 50;
            } else {
                connected.store(false, Ordering::Release);
                backoff_ms = (backoff_ms * 2).min(500);
            }
        }

        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(mut line) => {
                if !line.ends_with('\n') {
                    line.push('\n');
                }
                if let Some(f) = log_file.as_mut() {
                    let _ = f.write_all(line.as_bytes());
                }
                if let Some(p) = pipe.as_ref() {
                    if !write_overlapped_timeout(p.0, event.0, line.as_bytes(), PIPE_WRITE_TIMEOUT_MS)
                    {
                        pipe = None;
                        connected.store(false, Ordering::Release);
                        dropped.fetch_add(1, Ordering::Relaxed);
                        // Drain stale buffered items so reconnect delivers fresh events.
                        while rx.try_recv().is_ok() {
                            dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                } else if log_file.is_none() {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }

    // Best-effort final drain if connected and pipe is healthy.
    if let Some(p) = pipe.as_ref() {
        while let Ok(mut line) = rx.try_recv() {
            if !line.ends_with('\n') {
                line.push('\n');
            }
            if let Some(f) = log_file.as_mut() {
                let _ = f.write_all(line.as_bytes());
            }
            if !write_overlapped_timeout(p.0, event.0, line.as_bytes(), 20) {
                break;
            }
        }
    }
    connected.store(false, Ordering::Release);
    let _ = INVALID_HANDLE_VALUE;
}
