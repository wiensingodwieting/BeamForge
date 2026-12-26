use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    process::Command,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    Globalization::{CompareStringOrdinal, CSTR_EQUAL},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    },
};

pub(super) fn server_command(bin: &Path) -> Result<Command, String> {
    if !bin
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
    {
        return Err("Select a native BeamMP Server .exe; batch scripts are not supported".into());
    }
    super::files::check_trusted_file(bin)?;
    Ok(Command::new(bin))
}

fn is_beammp_name(name: &str, configured_name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("beammp-server") && lower.ends_with(".exe") {
        return true;
    }
    if configured_name.is_empty() {
        return false;
    }
    let name: Vec<u16> = name.encode_utf16().collect();
    let configured_name: Vec<u16> = configured_name.encode_utf16().collect();
    // Windows ordinal comparison mirrors the case-insensitive filename match.
    let result = unsafe {
        CompareStringOrdinal(
            name.as_ptr(),
            name.len() as i32,
            configured_name.as_ptr(),
            configured_name.len() as i32,
            1,
        )
    };
    result == CSTR_EQUAL || result == 0
}

pub(super) fn ensure_no_external_server(server_bin: &Path) -> Result<(), String> {
    let configured_name = server_bin
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let canonical = if server_bin.as_os_str().is_empty() {
        None
    } else {
        Some(
            server_bin
                .canonicalize()
                .map_err(|e| format!("Cannot resolve configured server executable: {e}"))?,
        )
    };
    let canonical_name = canonical
        .as_ref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    // The process snapshot includes executable basenames even if opening a
    // foreign process handle would be denied. A matching name is enough to
    // refuse mutation without inspecting or stopping that process.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(format!(
            "Cannot inspect Windows processes: {}",
            io::Error::last_os_error()
        ));
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } != 0;
    if !found {
        return Err(format!(
            "Cannot read Windows process snapshot: {}",
            io::Error::last_os_error()
        ));
    }
    while found {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .ok_or("Invalid Windows process name")?;
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if is_beammp_name(&name, configured_name) || is_beammp_name(&name, canonical_name) {
            return Err(
                "An external BeamMP server process is present; stop it yourself first".into(),
            );
        }
        found = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(format!("Cannot finish Windows process snapshot: {error}"));
    }
    Ok(())
}

pub(super) fn open_path(path: &Path) -> Result<(), String> {
    // Only the directory and the explicit configuration file are accepted here.
    // No cmd.exe, shell interpolation, or execution of the selected file.
    let root = std::env::var_os("SystemRoot").ok_or("Windows SystemRoot unavailable")?;
    let root = std::path::PathBuf::from(root);
    if !root.is_absolute() {
        return Err("Invalid Windows SystemRoot".into());
    }
    let program = if path.is_dir() {
        root.join("explorer.exe")
    } else if path.is_file()
        && path.file_name().and_then(|s| s.to_str()) == Some("ServerConfig.toml")
    {
        root.join("System32").join("notepad.exe")
    } else {
        return Err("Only folders and ServerConfig.toml can be opened".into());
    };
    let child = Command::new(program)
        .arg(path)
        .spawn()
        .map_err(|e| format!("Cannot open path: {e}"))?;
    super::reap_in_background(child);
    Ok(())
}

pub(super) fn reveal_file(path: &Path) -> Result<(), String> {
    // Opening the containing folder avoids Explorer's special /select argument parsing.
    open_path(path.parent().ok_or("Missing containing folder")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_and_configured_names_are_case_insensitive() {
        assert!(is_beammp_name("BeamMP-Server.exe", ""));
        assert!(is_beammp_name("beammp-server-v3.EXE", ""));
        assert!(is_beammp_name("custom-server.EXE", "custom-server.exe"));
        assert!(!is_beammp_name("BeamMP-Launcher.exe", ""));
        assert!(!is_beammp_name("notepad.exe", "beammp-server.exe"));
    }

    #[test]
    fn process_snapshot_detects_the_running_fixture_by_configured_name() {
        let exe = std::env::current_exe().unwrap();
        let error = ensure_no_external_server(&exe).unwrap_err();
        assert!(
            error.contains("external BeamMP"),
            "unexpected error: {error}"
        );
    }
}
