//! Windows console attachment & PE subsystem inspection helpers.
//!
//! `dmc.exe` is compiled with `#![windows_subsystem = "windows"]` so double-clicking or
//! launching it in background/video/game mode never pops up a black console window.
//! - If stdout/stderr are already redirected to a pipe or file (e.g. test harnesses,
//!   `Start-Process -RedirectStandardOutput`, shell pipelines), those handles are preserved.
//! - Passing `--console` attaches to the parent terminal if present, or allocates a dedicated
//!   console window (`AllocConsole`) and wires `STD_OUTPUT_HANDLE`/`STD_ERROR_HANDLE` to `CONOUT$`.
//! - Pure CLI subcommands (`inspect-pack`, `source`, `pack`, `gen-sample-assets`, `--help`,
//!   `--version`, `--dry-run`, `--dry-run-range`) attach to an existing parent console silently
//!   when stdio is not redirected, without ever spawning a new black window.

use std::path::Path;

/// Initialize Windows console attachment before CLI parsing & logging setup.
pub fn init_console_if_requested(force_console_binary: bool) {
    #[cfg(windows)]
    imp::init_console_if_requested(force_console_binary);
    #[cfg(not(windows))]
    let _ = force_console_binary;
}

/// Read the PE Optional Header `Subsystem` field from a Windows executable.
///
/// Common values:
/// - `2` (`IMAGE_SUBSYSTEM_WINDOWS_GUI`) — no black console window
/// - `3` (`IMAGE_SUBSYSTEM_WINDOWS_CUI`) — standard console subsystem
pub fn read_pe_subsystem(exe_path: &Path) -> Result<u16, String> {
    let bytes = std::fs::read(exe_path)
        .map_err(|e| format!("failed to read '{}': {e}", exe_path.display()))?;
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return Err(format!("'{}' is not a valid MZ/PE executable", exe_path.display()));
    }
    let pe_offset =
        u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    if bytes.len() < pe_offset + 24 + 70 || &bytes[pe_offset..pe_offset + 4] != b"PE\0\0" {
        return Err(format!("'{}' has an invalid PE header", exe_path.display()));
    }
    let opt_offset = pe_offset + 24;
    let magic = u16::from_le_bytes([bytes[opt_offset], bytes[opt_offset + 1]]);
    if magic != 0x10B && magic != 0x20B {
        return Err(format!("unexpected PE optional header magic 0x{magic:04X}"));
    }
    // Subsystem is at offset 68 (0x44) in both PE32 and PE32+ Optional Headers.
    let subsys_offset = opt_offset + 68;
    Ok(u16::from_le_bytes([
        bytes[subsys_offset],
        bytes[subsys_offset + 1],
    ]))
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;

    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const INVALID_HANDLE_VALUE: isize = -1;

    const FILE_TYPE_UNKNOWN: u32 = 0x0000;
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_TYPE_PIPE: u32 = 0x0003;

    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn AllocConsole() -> i32;
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn SetStdHandle(n_std_handle: u32, h_handle: isize) -> i32;
        fn GetFileType(h_file: isize) -> u32;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const std::ffi::c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: isize,
        ) -> isize;
    }

    fn is_redirected(handle: isize) -> bool {
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let ft = unsafe { GetFileType(handle) };
        ft == FILE_TYPE_DISK || ft == FILE_TYPE_PIPE
    }

    fn is_valid_std_handle(handle: isize) -> bool {
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        unsafe { GetFileType(handle) != FILE_TYPE_UNKNOWN }
    }

    fn bind_missing_std_handles_to_conout() {
        let out_h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        let err_h = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        let need_out = !is_valid_std_handle(out_h);
        let need_err = !is_valid_std_handle(err_h);
        if !need_out && !need_err {
            return;
        }

        let wide: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
        let conout = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                0,
            )
        };
        if conout == 0 || conout == INVALID_HANDLE_VALUE {
            return;
        }
        unsafe {
            if need_out {
                SetStdHandle(STD_OUTPUT_HANDLE, conout);
            }
            if need_err {
                SetStdHandle(STD_ERROR_HANDLE, conout);
            }
        }
    }

    pub fn init_console_if_requested(force_console_binary: bool) {
        if force_console_binary {
            return;
        }

        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        let want_console = args.iter().any(|a| a == "--console");

        let out_redirected = is_redirected(unsafe { GetStdHandle(STD_OUTPUT_HANDLE) });
        let err_redirected = is_redirected(unsafe { GetStdHandle(STD_ERROR_HANDLE) });

        if want_console {
            if !out_redirected || !err_redirected {
                let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 };
                if !attached {
                    let _ = unsafe { AllocConsole() };
                }
                bind_missing_std_handles_to_conout();
            }
            return;
        }

        // For non-GUI CLI subcommands (or --help/--version/--dry-run), attach to an existing
        // parent console if stdio isn't already piped/redirected, without ever calling AllocConsole.
        if out_redirected && err_redirected {
            return;
        }

        let is_cli_only = args.is_empty()
            || args.iter().any(|a| {
                a == "--help"
                    || a == "-h"
                    || a == "--version"
                    || a == "-V"
                    || a == "--dry-run"
                    || a == "--dry-run-range"
                    || a == "inspect-pack"
                    || a == "gen-sample-assets"
                    || a == "source"
                    || a == "pack"
            });

        if is_cli_only {
            if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 } {
                bind_missing_std_handles_to_conout();
            }
        }
    }
}
