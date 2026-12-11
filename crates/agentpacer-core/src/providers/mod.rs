//! Provider telemetry adapters for Claude Code, Codex CLI, and Google Antigravity.

pub mod agy;
pub mod claude;
pub mod codex;

/// Apply `CREATE_NO_WINDOW` on Windows so background subprocesses never flash a console window.
pub(crate) fn configure_hidden_tokio_command(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}
