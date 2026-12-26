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

#[cfg(target_os = "windows")]
fn check_path(path: &Path, directory: bool) -> Result<(), String> {
    if directory {
        platform::files::check_trusted_directory_tree(path)
    } else {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
            Ok(_) => platform::files::check_trusted_file(path),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn check_path(_: &Path, _: bool) -> Result<(), String> {
    Err("Managed launch unsupported on this platform".into())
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
    config::validate_auth_key(&data.auth_key)?;
    let (bytes, folder) = edit.launch_settings()?;
    let resources = work.join(folder);
    let client = resources.join("Client");
    #[cfg(target_os = "linux")]
    platform::files::check_trusted_directory_tree(&client)?;
    check_path(&resources, true)?;
    check_path(&client, true)?;
    #[cfg(target_os = "windows")]
    check_path(target, true)?;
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
    #[cfg(target_os = "windows")]
    platform::files::check_private_file(&path)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    let mut arg = std::ffi::OsString::from("--config=");
    arg.push(&path);
    command.arg(arg);
    // The editor and deployment must see the same settings as the server.
    for (key, _) in std::env::vars_os() {
        #[cfg(target_os = "windows")]
        let beammp = key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("BEAMMP_");
        #[cfg(not(target_os = "windows"))]
        let beammp = key.as_encoded_bytes().starts_with(b"BEAMMP_");
        if beammp {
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
    fn mutable_server_or_wrapper_is_refused_before_staging_config() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let client = root.path().join("Resources/Client");
        fs::create_dir_all(&client).unwrap();
        fs::write(root.path().join("ServerConfig.toml"), "[General]\n").unwrap();
        for name in ["server", "server.sh"] {
            let launcher = root.path().join(name);
            fs::write(&launcher, b"fixture").unwrap();
            for mode in [0o775, 0o757, 0o4755, 0o2755] {
                fs::set_permissions(&launcher, fs::Permissions::from_mode(mode)).unwrap();
                assert!(prepare(&launcher, &client).is_err());
            }
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(prepare(&launcher, &client).is_ok());
        }
    }

    #[test]
    fn writable_parent_above_private_server_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join("shared");
        let server = shared.join("server");
        let client = server.join("Resources/Client");
        fs::create_dir_all(&client).unwrap();
        let wrapper = server.join("server.sh");
        fs::write(&wrapper, b"fixture").unwrap();
        fs::write(server.join("ServerConfig.toml"), "[General]\n").unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(prepare(&wrapper, &client).is_err());
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(prepare(&wrapper, &client).is_ok());
    }

    #[test]
    fn resource_folder_checks_ancestors_for_relative_and_external_absolute_paths() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("server");
        let external = tmp.path().join("data");
        fs::create_dir_all(&work).unwrap();
        let launcher = work.join("run.sh");
        fs::write(&launcher, b"").unwrap();
        let config = work.join("ServerConfig.toml");

        for (parent, folder) in [
            (work.join("nested"), "nested/resources".into()),
            (external.clone(), external.join("resources")),
        ] {
            let client = parent.join("resources/Client");
            fs::create_dir_all(&client).unwrap();
            fs::write(
                &config,
                format!("[General]\nResourceFolder = '{}'\n", folder.display()),
            )
            .unwrap();
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(prepare(&launcher, &client).is_ok());
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
            assert!(prepare(&launcher, &client).is_err());
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        }
        // A safe-looking final directory does not make intermediate symlinks safe.
        symlink(&external, work.join("alias")).unwrap();
        fs::write(&config, "[General]\nResourceFolder='alias/resources'\n").unwrap();
        assert!(prepare(&launcher, &external.join("resources/Client")).is_err());
    }

    #[test]
    fn multiline_auth_key_is_refused_at_launch_without_echoing_it() {
        let root = tempfile::tempdir().unwrap();
        let client = root.path().join("Resources/Client");
        fs::create_dir_all(&client).unwrap();
        let launcher = root.path().join("server.sh");
        fs::write(&launcher, b"fixture").unwrap();
        fs::write(
            root.path().join("ServerConfig.toml"),
            "[General]\nAuthKey = \"fixture-only\\nsecond\"\n",
        )
        .unwrap();
        let error = prepare(&launcher, &client).err().expect("invalid AuthKey");
        assert!(error.contains("AuthKey"));
        assert!(!error.contains("fixture-only"));
    }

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

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = platform::files::preview_tempdir().unwrap();
        let server = root.path().join("BeamMP-Server.exe");
        let client = root.path().join("Resources/Client");
        fs::create_dir_all(&client).unwrap();
        fs::write(&server, b"fixture executable").unwrap();
        fs::write(
            root.path().join("ServerConfig.toml"),
            b"[General]\nResourceFolder='Resources'\nAuthKey='fixture-key'\n",
        )
        .unwrap();
        (root, server, client)
    }

    #[test]
    fn windows_launch_prepares_private_config_and_checks_target() {
        let (root, server, client) = fixture();
        let launch = prepare(&server, &client).unwrap();
        let private = launch.session.path().join("ServerConfig.toml");
        platform::files::check_private_file(&private).unwrap();
        assert_eq!(
            fs::read(&private).unwrap(),
            fs::read(root.path().join("ServerConfig.toml")).unwrap()
        );
        drop(launch);
        assert!(!private.exists());
        assert!(prepare(&server, root.path()).is_err());
        assert!(prepare(&root.path().join("server.cmd"), &client).is_err());
    }

    #[test]
    fn windows_launch_rejects_hardlinked_executable_and_config() {
        let (root, server, client) = fixture();
        let alias = root.path().join("alias.exe");
        fs::hard_link(&server, &alias).unwrap();
        assert!(prepare(&server, &client).is_err());
        fs::remove_file(&alias).unwrap();
        assert!(prepare(&server, &client).is_ok());

        let source = root.path().join("ServerConfig.toml");
        fs::hard_link(&source, client.join("mods.json")).unwrap();
        assert!(prepare(&server, &client).is_err());
    }
}
