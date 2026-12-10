use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

pub(super) fn server_command(bin: &Path) -> Result<Command, String> {
    if bin.extension().and_then(|s| s.to_str()) == Some("sh") {
        // Legacy wrappers must exec the server, not daemonize it.
        let mut cmd = Command::new("bash");
        cmd.arg(bin);
        Ok(cmd)
    } else {
        if fs::metadata(bin).map_err(|e| e.to_string())?.permissions().mode() & 0o111 == 0 {
            return Err("Server file has no executable permission".into());
        }
        Ok(Command::new(bin))
    }
}

pub(super) fn ensure_no_external_server() -> Result<(), String> {
    // Called only before user-initiated file mutations / start, never on a UI timer.
    let entries = fs::read_dir("/proc").map_err(|e| format!("Cannot inspect processes: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Cannot inspect processes: {e}"))?;
        if !entry.file_name().to_str().is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        match fs::read(entry.path().join("comm")) {
            Ok(name) if name.strip_suffix(b"\n").unwrap_or(&name) == b"BeamMP-Server" => {
                return Err("An external BeamMP-Server process is present; stop it yourself first".into());
            }
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::NotFound => (), // process exited during scan
            Err(e) => return Err(format!("Cannot inspect process {}: {e}", entry.path().display())),
        }
    }
    Ok(())
}
