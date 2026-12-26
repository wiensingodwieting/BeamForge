use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

pub(super) fn server_command(bin: &Path) -> Result<Command, String> {
    // platform::server_command has already resolved the selected path. Check
    // the file we will actually execute or give to Bash, not just its folder.
    let meta = fs::symlink_metadata(bin).map_err(|e| e.to_string())?;
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file()
        || (meta.uid() != uid && meta.uid() != 0)
        || meta.mode() & (0o022 | 0o6000) != 0
    {
        return Err("Server executable or script must be a regular file owned by you or root, without group/other write or set-ID permissions".into());
    }
    super::files::check_trusted_directory_tree(bin.parent().ok_or("Missing server directory")?)?;
    if bin.extension().and_then(|s| s.to_str()) == Some("sh") {
        // Legacy wrappers must exec the server, not daemonize it.
        let mut cmd = Command::new("bash");
        cmd.arg(bin);
        Ok(cmd)
    } else if meta.mode() & 0o111 == 0 {
        Err("Server file has no executable permission".into())
    } else {
        Ok(Command::new(bin))
    }
}

fn is_beammp_comm(name: &[u8]) -> bool {
    // Linux comm is truncated to 15 bytes. Official binaries can carry
    // distribution/version suffixes. Detection is intentionally conservative.
    name.strip_suffix(b"\n")
        .unwrap_or(name)
        .starts_with(b"BeamMP-Server")
}

pub(super) fn ensure_no_external_server() -> Result<(), String> {
    // Called only before user-initiated file mutations / start, never on a UI timer.
    let entries = fs::read_dir("/proc").map_err(|e| format!("Cannot inspect processes: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Cannot inspect processes: {e}"))?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        match fs::read(entry.path().join("comm")) {
            Ok(name) if is_beammp_comm(&name) => {
                return Err(
                    "An external BeamMP-Server process is present; stop it yourself first".into(),
                );
            }
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => {} // process exited during scan
            Err(e) => {
                return Err(format!(
                    "Cannot inspect process {}: {e}",
                    entry.path().display()
                ))
            }
        }
    }
    Ok(())
}

pub(super) fn open_path(path: &Path) -> Result<(), String> {
    let child = Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|e| format!("Cannot open path: {e}"))?;
    super::reap_in_background(child);
    Ok(())
}

fn file_uri(path: &Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

pub(super) fn reveal_file(path: &Path) -> Result<(), String> {
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    // Keep the existing FileManager1 selection behavior, but never wait on the UI thread.
    std::thread::Builder::new()
        .name("beamforge-reveal".into())
        .spawn(move || {
            let uri = format!("['{}']", file_uri(&path));
            let status = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest=org.freedesktop.FileManager1",
                    "--object-path=/org/freedesktop/FileManager1",
                    "--method=org.freedesktop.FileManager1.ShowItems",
                    "--timeout=3",
                    &uri,
                    "",
                ])
                .status();
            if status.is_ok_and(|s| s.success()) {
                return;
            }
            for manager in ["nautilus", "dolphin"] {
                if let Ok(child) = Command::new(manager).arg("--select").arg(&path).spawn() {
                    super::reap_in_background(child);
                    return;
                }
            }
            if let Some(parent) = path.parent() {
                if let Err(e) = open_path(parent) {
                    eprintln!("Cannot reveal file: {e}");
                }
            }
        })
        .map(|_| ())
        .map_err(|e| format!("Cannot request file manager: {e}"))
}

#[cfg(test)]
#[test]
fn file_manager_uri_encodes_special_characters() {
    assert_eq!(
        file_uri(Path::new("/tmp/a b'[#].zip")),
        "file:///tmp/a%20b%27%5B%23%5D.zip"
    );
}

#[cfg(test)]
#[test]
fn beammp_comm_includes_truncated_distribution_suffix() {
    assert!(is_beammp_comm(b"BeamMP-Server\n"));
    assert!(is_beammp_comm(b"BeamMP-Server.d\n"));
    assert!(!is_beammp_comm(b"unrelated\n"));
}
