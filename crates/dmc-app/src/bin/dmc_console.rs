//! Dedicated Windows console-subsystem build (`dmc-console.exe`) for interactive CLI usage
//! and real-time log inspection without `--console` attachment quirks.

fn main() {
    dmc_app::run_app(true);
}
