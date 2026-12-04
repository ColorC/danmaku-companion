//! Verifies Windows PE subsystem configuration (`dmc.exe` = GUI, `dmc-console.exe` = CUI)
//! and redirected CLI / `--console` / `--log-file` behavior.

use std::path::Path;
use std::process::Command;

fn dmc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dmc")
}

fn dmc_console_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dmc-console")
}

#[cfg(windows)]
#[test]
fn dmc_uses_windows_gui_subsystem_and_dmc_console_uses_cui() {
    const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
    const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;

    let gui_subsys = dmc_app::console_win::read_pe_subsystem(Path::new(dmc_bin()))
        .expect("read dmc.exe PE header");
    assert_eq!(
        gui_subsys, IMAGE_SUBSYSTEM_WINDOWS_GUI,
        "dmc.exe must use IMAGE_SUBSYSTEM_WINDOWS_GUI (2) so it never flashes a black console window"
    );

    let cui_subsys = dmc_app::console_win::read_pe_subsystem(Path::new(dmc_console_bin()))
        .expect("read dmc-console.exe PE header");
    assert_eq!(
        cui_subsys, IMAGE_SUBSYSTEM_WINDOWS_CUI,
        "dmc-console.exe must use IMAGE_SUBSYSTEM_WINDOWS_CUI (3) for interactive console logs"
    );
}

#[test]
fn dmc_gui_and_console_preserve_redirected_cli_output_and_flags() {
    for bin in [dmc_bin(), dmc_console_bin()] {
        let out = Command::new(bin)
            .args(["--help"])
            .output()
            .expect("run --help");
        assert!(out.status.success(), "{bin} --help failed");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("--console"),
            "{bin} --help missing --console:\n{stdout}"
        );
        assert!(
            stdout.contains("--log-file"),
            "{bin} --help missing --log-file:\n{stdout}"
        );
    }

    let out = Command::new(dmc_bin())
        .args(["--console", "--help"])
        .output()
        .expect("run dmc --console --help");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("danmaku-companion"));
}
