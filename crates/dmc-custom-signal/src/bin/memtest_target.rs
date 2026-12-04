//! Tiny stand-in "game" for testing the read-only memory trigger.
//!
//! Prints one JSON line with the absolute addresses of its statics and the layout of a
//! heap-allocated `Player` (reachable through a static pointer, i.e. a two-level pointer chain),
//! then obeys stdin commands, answering `ok` after each:
//!   `hp <i32>` `gold <i64>` `speed <f32>` `name <text>` `stage <i32>` `null` `restore`

use std::io::{BufRead, Write};
use std::mem::offset_of;
use std::ptr;
use std::sync::atomic::{AtomicI32, AtomicPtr, Ordering};

#[repr(C)]
struct Player {
    hp: i32,
    _pad: i32,
    gold: i64,
    speed: f32,
    name: [u8; 16],
}

#[cfg(all(windows, target_env = "msvc"))]
unsafe extern "C" {
    /// Provided by the MSVC linker: this module's own load address.
    static __ImageBase: u8;
}

fn image_base() -> usize {
    #[cfg(all(windows, target_env = "msvc"))]
    {
        // Only the address of the linker symbol is taken, never its value.
        &raw const __ImageBase as usize
    }
    #[cfg(not(all(windows, target_env = "msvc")))]
    {
        0
    }
}

static STAGE: AtomicI32 = AtomicI32::new(1);
static PLAYER: AtomicPtr<Player> = AtomicPtr::new(ptr::null_mut());

fn main() {
    let player: &'static mut Player = Box::leak(Box::new(Player {
        hp: 100,
        _pad: 0,
        gold: 5_000_000_000,
        speed: 1.0,
        name: *b"Dante\0\0\0\0\0\0\0\0\0\0\0",
    }));
    let player_ptr: *mut Player = player;
    PLAYER.store(player_ptr, Ordering::SeqCst);

    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    println!(
        "{{\"pid\":{},\"exe\":\"{}\",\"image_base\":{},\"stage_addr\":{},\"player_ptr_addr\":{},\"off_hp\":{},\"off_gold\":{},\"off_speed\":{},\"off_name\":{}}}",
        std::process::id(),
        exe,
        image_base(),
        &STAGE as *const _ as usize,
        &PLAYER as *const _ as usize,
        offset_of!(Player, hp),
        offset_of!(Player, gold),
        offset_of!(Player, speed),
        offset_of!(Player, name),
    );
    std::io::stdout().flush().unwrap();

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let (cmd, arg) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        // SAFETY: single-threaded writer; the reader process only observes bytes.
        unsafe {
            match cmd {
                "hp" => ptr::write_volatile(&mut (*player_ptr).hp, arg.parse().unwrap_or(0)),
                "gold" => ptr::write_volatile(&mut (*player_ptr).gold, arg.parse().unwrap_or(0)),
                "speed" => ptr::write_volatile(&mut (*player_ptr).speed, arg.parse().unwrap_or(0.0)),
                "name" => {
                    let mut buf = [0u8; 16];
                    let b = arg.as_bytes();
                    let n = b.len().min(15);
                    buf[..n].copy_from_slice(&b[..n]);
                    ptr::write_volatile(&mut (*player_ptr).name, buf);
                }
                "stage" => STAGE.store(arg.parse().unwrap_or(0), Ordering::SeqCst),
                "null" => PLAYER.store(ptr::null_mut(), Ordering::SeqCst),
                "restore" => PLAYER.store(player_ptr, Ordering::SeqCst),
                "exit" => break,
                _ => {}
            }
        }
        println!("ok");
        std::io::stdout().flush().unwrap();
    }
}
