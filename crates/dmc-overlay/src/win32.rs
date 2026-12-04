//! Win32 helpers for transparent click-through non-activating topmost overlays
//! and DWM-accurate target window tracking.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[cfg(windows)]
mod imp {
    use super::ScreenRect;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::Path;
    use windows::core::{BOOL, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, GWL_EXSTYLE,
        HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    };

    /// Patch Win32 extended styles so the overlay never steals focus, never shows in
    /// Alt-Tab/taskbar, stays topmost, and passes all mouse clicks through.
    pub fn apply_overlay_styles(hwnd_raw: isize) -> u32 {
        let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
        unsafe {
            let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let desired = current
                | WS_EX_NOACTIVATE.0
                | WS_EX_TOOLWINDOW.0
                | WS_EX_TRANSPARENT.0
                | WS_EX_LAYERED.0
                | WS_EX_TOPMOST.0;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired as isize);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32
        }
    }

    /// Read current `GWL_EXSTYLE` bits of a window.
    pub fn get_ex_style(hwnd_raw: isize) -> u32 {
        let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
        unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
    }

    /// Check whether a window has all required overlay flags (`WS_EX_TRANSPARENT`,
    /// `WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`, `WS_EX_TOPMOST`).
    pub fn has_required_overlay_styles(ex_style: u32) -> bool {
        let required =
            WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;
        (ex_style & required) == required
    }

    /// Read DWM visible bounds (excluding invisible Windows 10/11 drop-shadow borders).
    pub fn get_window_visible_rect(hwnd_raw: isize) -> Option<ScreenRect> {
        let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool()
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
            {
                return None;
            }
            let mut rect = RECT::default();
            let hr = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rect as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            );
            if hr.is_err() && GetWindowRect(hwnd, &mut rect).is_err() {
                return None;
            }
            let w = (rect.right - rect.left).max(0) as u32;
            let h = (rect.bottom - rect.top).max(0) as u32;
            if w == 0 || h == 0 {
                return None;
            }
            Some(ScreenRect {
                x: rect.left,
                y: rect.top,
                width: w,
                height: h,
            })
        }
    }

    /// Reposition and resize the overlay without activating or stealing focus.
    pub fn move_overlay_no_activate(overlay_hwnd: isize, rect: ScreenRect) {
        let hwnd = HWND(overlay_hwnd as *mut std::ffi::c_void);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.x,
                rect.y,
                rect.width as i32,
                rect.height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    pub fn hide_overlay_no_activate(overlay_hwnd: isize) {
        let hwnd = HWND(overlay_hwnd as *mut std::ffi::c_void);
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }

    /// Find the first visible, non-cloaked top-level window whose title contains `needle`
    /// (case-insensitive), skipping `ignore_hwnd`.
    pub fn find_window_by_title(needle: &str, ignore_hwnd: Option<isize>) -> Option<isize> {
        struct SearchCtx {
            needle_lower: String,
            ignore: Option<isize>,
            found: Option<isize>,
        }

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
            let raw = hwnd.0 as isize;
            if ctx.ignore == Some(raw) {
                return BOOL(1);
            }
            unsafe {
                if !IsWindowVisible(hwnd).as_bool() {
                    return BOOL(1);
                }
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
                if (ex & WS_EX_TOOLWINDOW.0) != 0 {
                    return BOOL(1);
                }
                let mut cloaked: u32 = 0;
                if DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&mut cloaked as *mut u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
                .is_ok()
                    && cloaked != 0
                {
                    return BOOL(1);
                }

                let len = GetWindowTextLengthW(hwnd);
                if len <= 0 {
                    return BOOL(1);
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = GetWindowTextW(hwnd, &mut buf);
                if copied > 0 {
                    let title = OsString::from_wide(&buf[..copied as usize])
                        .to_string_lossy()
                        .to_lowercase();
                    if title.contains(&ctx.needle_lower) {
                        ctx.found = Some(raw);
                        return BOOL(0); // stop enumeration
                    }
                }
            }
            BOOL(1)
        }

        let mut ctx = SearchCtx {
            needle_lower: needle.to_lowercase(),
            ignore: ignore_hwnd,
            found: None,
        };
        unsafe {
            let _ = EnumWindows(Some(enum_cb), LPARAM((&mut ctx as *mut SearchCtx) as isize));
        }
        ctx.found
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

    /// Find the largest visible, non-cloaked top-level window belonging to `process_name`
    /// (case-insensitive, matching with or without `.exe`), skipping `ignore_hwnd`.
    pub fn find_window_by_process(process_name: &str, ignore_hwnd: Option<isize>) -> Option<isize> {
        struct SearchCtx {
            needle: String,
            needle_exe: String,
            ignore: Option<isize>,
            best: Option<(isize, i64)>,
        }

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
            let raw = hwnd.0 as isize;
            if ctx.ignore == Some(raw) {
                return BOOL(1);
            }
            unsafe {
                if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                    return BOOL(1);
                }
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
                if (ex & WS_EX_TOOLWINDOW.0) != 0 {
                    return BOOL(1);
                }
                let mut cloaked: u32 = 0;
                if DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&mut cloaked as *mut u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
                .is_ok()
                    && cloaked != 0
                {
                    return BOOL(1);
                }
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == 0 {
                    return BOOL(1);
                }
                let exe = query_process_exe_name(pid).to_lowercase();
                if exe == ctx.needle || exe == ctx.needle_exe {
                    if let Some(rect) = get_window_visible_rect(raw) {
                        let area = (rect.width as i64) * (rect.height as i64);
                        if ctx.best.map_or(true, |(_, best_area)| area > best_area) {
                            ctx.best = Some((raw, area));
                        }
                    }
                }
            }
            BOOL(1)
        }

        let needle = process_name.trim().to_lowercase();
        let needle_exe = if needle.ends_with(".exe") {
            needle.clone()
        } else {
            format!("{needle}.exe")
        };
        let mut ctx = SearchCtx {
            needle,
            needle_exe,
            ignore: ignore_hwnd,
            best: None,
        };
        unsafe {
            let _ = EnumWindows(Some(enum_cb), LPARAM((&mut ctx as *mut SearchCtx) as isize));
        }
        ctx.best.map(|(h, _)| h)
    }

    /// Primary monitor work area (falls back to full screen dimensions).
    pub fn primary_work_area() -> ScreenRect {
        unsafe {
            let mut rect = RECT::default();
            if SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut rect as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
            {
                let w = (rect.right - rect.left).max(320) as u32;
                let h = (rect.bottom - rect.top).max(240) as u32;
                return ScreenRect {
                    x: rect.left,
                    y: rect.top,
                    width: w,
                    height: h,
                };
            }
            let w = GetSystemMetrics(SM_CXSCREEN).max(1280) as u32;
            let h = GetSystemMetrics(SM_CYSCREEN).max(720) as u32;
            ScreenRect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::ScreenRect;

    pub fn apply_overlay_styles(_hwnd_raw: isize) -> u32 {
        0
    }

    pub fn get_ex_style(_hwnd_raw: isize) -> u32 {
        0
    }

    pub fn has_required_overlay_styles(_ex_style: u32) -> bool {
        true
    }

    pub fn get_window_visible_rect(_hwnd_raw: isize) -> Option<ScreenRect> {
        None
    }

    pub fn move_overlay_no_activate(_overlay_hwnd: isize, _rect: ScreenRect) {}

    pub fn hide_overlay_no_activate(_overlay_hwnd: isize) {}

    pub fn find_window_by_title(_needle: &str, _ignore_hwnd: Option<isize>) -> Option<isize> {
        None
    }

    pub fn find_window_by_process(_process_name: &str, _ignore_hwnd: Option<isize>) -> Option<isize> {
        None
    }

    pub fn primary_work_area() -> ScreenRect {
        ScreenRect {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        }
    }
}

pub use imp::*;
