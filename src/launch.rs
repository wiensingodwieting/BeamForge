//! Prepare a disposable BeamMP config. BeamMP rewrites its input during startup.
use crate::{config, platform};
use std::{fs, io::Write, path::Path, process::Command};

pub(crate) struct Launch {
    pub command: Command,
    pub session: tempfile::TempDir,
    pub secret: String,
}

#[cfg(target_os = "linux")]
fn check_path(path: &Path, directory: bool) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = match fs::symlink_metadata(path) {
        Err(e) if !directory && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result.map_err(|e| e.to_string())?,
    };
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let valid = if directory {
        meta.is_dir()
    } else {
        meta.is_file() && meta.nlink() == 1
    };
    if !valid || meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err(format!(
            "Unsafe server path {}. Check ownership, links and write permissions",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn check_path(_: &Path, _: bool) -> Result<(), String> {
    Err("Managed launch requires Linux".into())
}

pub(crate) fn prepare(bin: &Path, target: &Path) -> Result<Launch, String> {
    let mut command = platform::server_command(bin)?;
    let work = command
        .get_current_dir()
        .ok_or("Missing working directory")?;
    check_path(work, true)?;
    let source = work.join("ServerConfig.toml");
    check_path(&source, false)?;
    let (edit, data) = config::load_server_config_toml(&source)?;
    let (bytes, folder) = edit.launch_settings()?;
    let resources = work.join(folder);
    let client = resources.join("Client");
    check_path(&resources, true)?;
    check_path(&client, true)?;
    if client.canonicalize().map_err(|e| e.to_string())?
        != target.canonicalize().map_err(|e| e.to_string())?
    {
        return Err("Target must match General.ResourceFolder/Client in ServerConfig.toml".into());
    }
    check_path(&client.join("mods.json"), false)?;
    let session = platform::files::preview_tempdir().map_err(|e| e.to_string())?;
    let path = session
        .path()
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join("ServerConfig.toml");
    let mut file = platform::files::create_private_file(&path).map_err(|e| e.to_string())?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    let mut arg = std::ffi::OsString::from("--config=");
    arg.push(&path);
    command.arg(arg);
    // The editor and deployment must see the same settings as the server.
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"BEAMMP_") {
            command.env_remove(key);
        }
    }
    Ok(Launch {
        command,
        session,
        secret: data.auth_key,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn launch_isolates_rewrites_and_checks_real_resource_root() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let bin = dir.join("server.sh");
        let source = dir.join("ServerConfig.toml");
        let client = dir.join("custom/Client");
        fs::create_dir_all(&client).unwrap();
        fs::write(&bin, b"").unwrap();
        let original = b"[General]\nResourceFolder='custom'\nAuthKey='fixture'\n[Extra]\nValue=1\n";
        fs::write(&source, original).unwrap();
        assert!(prepare(&bin, dir).is_err());
        let launch = prepare(&bin, &client).unwrap();
        let private = launch.session.path().join("ServerConfig.toml");
        assert_eq!(fs::read(&private).unwrap(), original);
        fs::write(&private, "rewritten").unwrap();
        drop(launch);
        assert!(!private.exists());
        assert_eq!(fs::read(&source).unwrap(), original);
        let db = client.join("mods.json");
        fs::hard_link(&source, &db).unwrap();
        assert!(prepare(&bin, &client).is_err());
        fs::remove_file(&db).unwrap();
        std::os::unix::fs::symlink(&source, &db).unwrap();
        assert!(prepare(&bin, &client).is_err());
    }
}
