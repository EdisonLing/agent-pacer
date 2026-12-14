pub mod doctor;
pub mod ingest;
pub mod notify;
pub mod recommend;
pub mod refresh;
pub mod serve;
pub mod setup;
pub mod status;

use std::process::Command;

/// Apply `CREATE_NO_WINDOW` on Windows so background/hook subprocesses never flash a console window.
pub fn configure_hidden_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}
