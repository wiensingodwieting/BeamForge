//! Platform-specific operations. No shell interpolation or global process kills.
use std::path::Path;
use std::process::Command;

pub(crate) fn server_command(bin: &Path) -> Result<Command, String> {
    let bin = bin.canonicalize().map_err(|e| format!("Invalid server path: {e}"))?;
    if !bin.is_file() {
        return Err("Server executable is not a regular file".into());
    }
    let work_dir = bin.parent().ok_or("Missing server directory")?;
    #[cfg(target_os = "linux")]
    let mut cmd = linux::server_command(&bin)?;
    #[cfg(target_os = "windows")]
    let mut cmd = windows::server_command(&bin)?;
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let mut cmd = unsupported_command(&bin)?;
    cmd.current_dir(work_dir);
    Ok(cmd)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn unsupported_command(_: &Path) -> Result<Command, String> {
    Err("Unsupported platform".into())
}

// Advisory preflight, not a proof of exclusive access to the server's files.
// Never stop external processes. Refuse mutations if detection is unavailable.
pub(crate) fn ensure_no_external_server() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    { linux::ensure_no_external_server() }
    #[cfg(target_os = "windows")]
    { windows::ensure_no_external_server() }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    Err("External server detection unsupported on this platform".into())
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;
