//! Platform-specific operations. No shell interpolation or global process kills.
use std::path::Path;
use std::process::Command;

pub(crate) fn server_command(bin: &Path) -> Result<Command, String> {
    #[cfg(target_os = "windows")]
    files::check_trusted_file(bin)?;
    let bin = bin
        .canonicalize()
        .map_err(|e| format!("Invalid server path: {e}"))?;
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
pub(crate) fn ensure_no_external_server(_server_bin: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        linux::ensure_no_external_server()
    }
    #[cfg(target_os = "windows")]
    {
        windows::ensure_no_external_server(_server_bin)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    Err("External server detection unsupported on this platform".into())
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

pub(crate) mod files;
#[cfg(target_os = "linux")]
pub(crate) mod instance;
#[cfg(target_os = "windows")]
#[path = "instance_windows.rs"]
pub(crate) mod instance;

/// Request a desktop application; success means the request was launched.
pub(crate) fn open_path(path: &Path) -> Result<(), String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    {
        linux::open_path(&path)
    }
    #[cfg(target_os = "windows")]
    {
        windows::open_path(&path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = path;
        Err("Desktop integration unsupported on this platform".into())
    }
}

pub(crate) fn reveal_file(path: &Path) -> Result<(), String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    {
        linux::reveal_file(&path)
    }
    #[cfg(target_os = "windows")]
    {
        windows::reveal_file(&path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = path;
        Err("Desktop integration unsupported on this platform".into())
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn reap_in_background(mut child: std::process::Child) {
    // No pipe or wait on the GUI thread. These are desktop helpers, not BeamMP.
    if let Err(e) = std::thread::Builder::new()
        .name("beamforge-desktop-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        })
    {
        eprintln!("Cannot start desktop helper reaper: {e}");
    }
}
