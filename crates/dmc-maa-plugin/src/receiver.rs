use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, unbounded};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_INBOUND, ReadFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::PCWSTR;

use crate::protocol::{MaaFrameRef, MaaPluginEvent};
use crate::shm::{ShmFrame, ShmFrameReader};

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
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

/// Named Pipe server + Shared Memory frame reader for consuming `dmc_maa_plugin.dll` output.
pub struct MaaPipeReceiver {
    events_rx: Receiver<MaaPluginEvent>,
    shm: Arc<ShmFrameReader>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl MaaPipeReceiver {
    pub fn start(pipe_name: &str, shm_name: &str) -> Result<Self, String> {
        let shm = Arc::new(ShmFrameReader::create_or_open(shm_name)?);
        let (tx, rx) = unbounded::<MaaPluginEvent>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let pipe_owned = pipe_name.to_string();

        let worker = thread::Builder::new()
            .name("dmc-maa-pipe-server".to_string())
            .spawn(move || {
                server_loop(&pipe_owned, tx, stop_bg);
            })
            .map_err(|e| format!("failed to spawn pipe server thread: {e}"))?;

        Ok(Self {
            events_rx: rx,
            shm,
            stop,
            worker: Some(worker),
        })
    }

    pub fn receiver(&self) -> &Receiver<MaaPluginEvent> {
        &self.events_rx
    }

    pub fn read_frame(&self, frame_ref: &MaaFrameRef) -> Option<ShmFrame> {
        self.shm.read_frame(frame_ref)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for MaaPipeReceiver {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_pipe_instance(pipe_name: &str) -> Option<OwnedHandle> {
    let wide = to_wide_null(pipe_name);
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            256 * 1024,
            0,
            None,
        )
    };
    if h.is_invalid() || h.0.is_null() {
        None
    } else {
        Some(OwnedHandle(h))
    }
}

fn wait_for_client(pipe: HANDLE, event: HANDLE, stop: &AtomicBool) -> bool {
    let _ = unsafe { ResetEvent(event) };
    let mut ov = OVERLAPPED {
        hEvent: event,
        ..Default::default()
    };

    let res = unsafe { ConnectNamedPipe(pipe, Some(&mut ov)) };
    if res.is_ok() {
        return true;
    }
    let err = unsafe { GetLastError() };
    if err == ERROR_PIPE_CONNECTED {
        return true;
    }
    if err != ERROR_IO_PENDING {
        return false;
    }

    while !stop.load(Ordering::Acquire) {
        let wait = unsafe { WaitForSingleObject(event, 50) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            return unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, false) }.is_ok();
        }
        if wait != WAIT_TIMEOUT {
            break;
        }
    }

    unsafe {
        let _ = CancelIoEx(pipe, Some(&ov));
        let mut dummy = 0u32;
        let _ = GetOverlappedResult(pipe, &ov, &mut dummy, true);
    }
    false
}

fn read_client_loop(
    pipe: HANDLE,
    event: HANDLE,
    tx: &Sender<MaaPluginEvent>,
    stop: &AtomicBool,
) {
    let mut chunk = vec![0u8; 64 * 1024];
    let mut line_buf: Vec<u8> = Vec::with_capacity(64 * 1024);

    while !stop.load(Ordering::Acquire) {
        let _ = unsafe { ResetEvent(event) };
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut read_now = 0u32;

        let res = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut read_now), Some(&mut ov)) };
        let n = match res {
            Ok(()) => read_now as usize,
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE {
                    break;
                }
                if err != ERROR_IO_PENDING {
                    break;
                }
                let mut got = None;
                while !stop.load(Ordering::Acquire) {
                    let wait = unsafe { WaitForSingleObject(event, 50) };
                    if wait == WAIT_OBJECT_0 {
                        let mut transferred = 0u32;
                        if unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, false) }.is_ok()
                        {
                            got = Some(transferred as usize);
                        }
                        break;
                    }
                    if wait != WAIT_TIMEOUT {
                        break;
                    }
                }
                match got {
                    Some(cnt) if cnt > 0 => cnt,
                    _ => {
                        unsafe {
                            let _ = CancelIoEx(pipe, Some(&ov));
                            let mut dummy = 0u32;
                            let _ = GetOverlappedResult(pipe, &ov, &mut dummy, true);
                        }
                        break;
                    }
                }
            }
        };

        if n == 0 {
            break;
        }
        line_buf.extend_from_slice(&chunk[..n]);

        while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = line_buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let trimmed = line.trim();
            if !trimmed.is_empty()
                && let Ok(ev) = serde_json::from_str::<MaaPluginEvent>(trimmed) {
                    let _ = tx.send(ev);
                }
        }
    }
}

fn server_loop(pipe_name: &str, tx: Sender<MaaPluginEvent>, stop: Arc<AtomicBool>) {
    let event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(h) => OwnedHandle(h),
        Err(_) => return,
    };

    while !stop.load(Ordering::Acquire) {
        let Some(pipe) = create_pipe_instance(pipe_name) else {
            thread::sleep(std::time::Duration::from_millis(50));
            continue;
        };

        if wait_for_client(pipe.0, event.0, &stop) {
            read_client_loop(pipe.0, event.0, &tx, &stop);
            unsafe {
                let _ = DisconnectNamedPipe(pipe.0);
            }
        }
    }
}
