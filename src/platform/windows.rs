use std::path::Path;
use std::process::Command;

pub(super) fn server_command(bin: &Path) -> Result<Command, String> {
    if !bin
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
    {
        return Err("Select a native BeamMP Server .exe; batch scripts are not supported".into());
    }
    Ok(Command::new(bin))
}

pub(super) fn ensure_no_external_server() -> Result<(), String> {
    // Deliberately fail closed until Windows process discovery and filesystem
    // deployment are implemented and tested on a native Windows runner.
    Err("Windows deployment is not enabled yet".into())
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
