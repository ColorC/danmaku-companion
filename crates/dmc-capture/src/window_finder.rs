use std::path::Path;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, WS_CHILD, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
    pub class_name: String,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub enum WindowSelector {
    Hwnd(isize),
    TitleContains(String),
    ProcessName(String),
}

fn query_process_exe_name(pid: u32) -> String {
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok.is_err() || len == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(full)
}

fn inspect_hwnd(hwnd: HWND) -> Option<WindowInfo> {
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return None;
    }
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return None;
    }

    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if (style & WS_CHILD.0) != 0 || (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return None;
    }

    // Filter out DWM cloaked UWP/background windows (robmikh/screenshot-rs rule).
    let mut cloaked: u32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    if hr.is_ok() && cloaked != 0 {
        return None;
    }

    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return None;
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return None;
    }

    let title_len = unsafe { GetWindowTextLengthW(hwnd) };
    let title = if title_len > 0 {
        let mut buf = vec![0u16; title_len as usize + 1];
        let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..copied as usize])
    } else {
        String::new()
    };

    let mut class_buf = vec![0u16; 256];
    let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
    let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);

    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let process_name = if pid != 0 {
        query_process_exe_name(pid)
    } else {
        String::new()
    };

    Some(WindowInfo {
        hwnd: hwnd.0 as isize,
        pid,
        process_name,
        title,
        class_name,
        width,
        height,
    })
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<WindowInfo>) };
    if let Some(info) = inspect_hwnd(hwnd)
        && (!info.title.is_empty() || !info.process_name.is_empty()) {
            list.push(info);
        }
    BOOL(1)
}

/// Lists all visible, non-cloaked top-level windows suitable for WGC capture.
pub fn list_capturable_windows() -> Result<Vec<WindowInfo>> {
    let mut out = Vec::new();
    let res = unsafe {
        EnumWindows(Some(enum_cb), LPARAM((&mut out as *mut Vec<WindowInfo>) as isize))
    };
    if let Err(e) = res {
        // Win32 EnumWindows returns FALSE with GetLastError()==0 when no windows are enumerated.
        if e.code().0 != 0 {
            return Err(e.into());
        }
    }
    Ok(out)
}

/// Resolves a target window by HWND, title substring, or process exe name (case-insensitive).
pub fn find_window(selector: &WindowSelector) -> Result<WindowInfo> {
    match selector {
        WindowSelector::Hwnd(raw) => {
            let hwnd = HWND(*raw as *mut std::ffi::c_void);
            if let Some(info) = inspect_hwnd(hwnd) {
                return Ok(info);
            }
            // Fallback even if cloaked/minimized if caller explicitly supplied HWND.
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == 0 {
                bail!("HWND 0x{:X} is invalid or closed", raw);
            }
            Ok(WindowInfo {
                hwnd: *raw,
                pid,
                process_name: query_process_exe_name(pid),
                title: String::new(),
                class_name: String::new(),
                width: 0,
                height: 0,
            })
        }
        WindowSelector::TitleContains(needle) => {
            let needle_lc = needle.to_lowercase();
            let wins = list_capturable_windows()?;
            wins.into_iter()
                .find(|w| w.title.to_lowercase().contains(&needle_lc))
                .ok_or_else(|| anyhow::anyhow!("no capturable window matching title `{needle}`"))
        }
        WindowSelector::ProcessName(proc_name) => {
            let needle_lc = proc_name.to_lowercase();
            let needle_exe = if needle_lc.ends_with(".exe") {
                needle_lc.clone()
            } else {
                format!("{needle_lc}.exe")
            };
            let wins = list_capturable_windows()?;
            // Prefer the largest visible window belonging to the process.
            wins.into_iter()
                .filter(|w| {
                    let p = w.process_name.to_lowercase();
                    p == needle_lc || p == needle_exe
                })
                .max_by_key(|w| (w.width as i64) * (w.height as i64))
                .ok_or_else(|| {
                    anyhow::anyhow!("no capturable window matching process `{proc_name}`")
                })
        }
    }
}
