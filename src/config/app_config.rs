//! Application settings: bounded reads, optimistic snapshots and atomic replacement.
use super::{Config, MAX_CONFIG_BYTES};
use crate::platform::files;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(crate) struct AppConfigFile {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    #[cfg(target_os = "windows")]
    files::check_trusted_directory_tree(path.parent().ok_or("Missing settings directory")?)?;
    match fs::symlink_metadata(path) {
        Ok(m) if files::is_plain_file(&m) => (),
        Ok(_) => return Err("Application settings are not a regular file".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot inspect application settings: {e}")),
    }
    #[cfg(target_os = "windows")]
    files::check_trusted_file(path)?;
    let file = files::open_plain_file(path)
        .map_err(|e| format!("Cannot open application settings: {e}"))?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !files::is_plain_file(&meta) || meta.len() > MAX_CONFIG_BYTES {
        return Err("Invalid or oversized application settings".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err("Application settings exceed 1 MiB".into());
    }
    Ok(Some(bytes))
}

impl AppConfigFile {
    pub(crate) fn load(path: &Path) -> Result<(Self, Config), String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let original = read(&path)?;
        let config = match &original {
            Some(bytes) => {
                let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| "Invalid config.json; original preserved. Repair or back up the file and restart BeamForge")?;
                if !value.is_object() {
                    return Err("config.json must be an object; original preserved".into());
                }
                serde_json::from_slice(bytes)
                    .map_err(|_| "Invalid application settings; original preserved")?
            }
            None => Config::default(),
        };
        Ok((Self { path, original }, config))
    }

    pub(crate) fn ensure_current(&self) -> Result<(), String> {
        if read(&self.path)? != self.original {
            return Err(
                "config.json changed externally; restart BeamForge before continuing".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn save(&mut self, config: &Config) -> Result<(), String> {
        // Preserve unknown settings for forwards compatibility.
        let mut doc: serde_json::Value = match &self.original {
            Some(bytes) => serde_json::from_slice(bytes)
                .map_err(|_| "Invalid original application settings")?,
            None => serde_json::json!({}),
        };
        let object = doc
            .as_object_mut()
            .ok_or("Application settings must be an object")?;
        for (key, value) in [
            ("storage_path", &config.storage_path),
            ("target_path", &config.target_path),
            ("server_bin_path", &config.server_bin_path),
        ] {
            object.insert(key.into(), serde_json::Value::String(value.clone()));
        }
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err("Application settings exceed 1 MiB".into());
        }
        let parent = self.path.parent().ok_or("Missing settings directory")?;
        if !files::is_plain_dir(&fs::symlink_metadata(parent).map_err(|e| e.to_string())?) {
            return Err("Settings directory is not a regular directory".into());
        }
        #[cfg(target_os = "windows")]
        files::check_trusted_directory_tree(parent)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".beamforge-app-config-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o600));
        }
        #[cfg(not(target_os = "windows"))]
        let mut temp = builder.tempfile_in(parent).map_err(|e| e.to_string())?;
        #[cfg(target_os = "windows")]
        let mut temp = builder
            .make_in(parent, files::create_private_file)
            .map_err(|e| e.to_string())?;
        temp.write_all(&bytes)
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        if read(&self.path)? != self.original {
            return Err("config.json changed externally; restart BeamForge before saving".into());
        }
        // Atomic replacement, not a lock against external editors racing the comparison.
        if self.original.is_some() {
            temp.persist(&self.path)
                .map_err(|e| format!("Cannot replace settings: {}", e.error))?;
        } else {
            temp.persist_noclobber(&self.path)
                .map_err(|e| format!("Cannot create settings: {}", e.error))?;
        }
        files::sync_directory(parent).map_err(|e| format!("Settings published, but directory sync failed; restart and inspect config.json: {e}"))?;
        self.original = Some(bytes);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_application_paths_are_detected_before_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let (mut file, config) = AppConfigFile::load(&path).unwrap();
        file.ensure_current().unwrap();
        file.save(&config).unwrap();
        file.ensure_current().unwrap();
        fs::write(&path, b"{}").unwrap();
        assert!(file.ensure_current().is_err());
    }

    #[test]
    fn creates_and_updates_without_losing_unknown_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let (mut edit, mut config) = AppConfigFile::load(&path).unwrap();
        config.storage_path = "машины".into();
        edit.save(&config).unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["future"] = serde_json::json!({"keep": 42});
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let (mut edit, mut config) = AppConfigFile::load(&path).unwrap();
        config.target_path = "target".into();
        edit.save(&config).unwrap();
        config.server_bin_path = "server".into();
        edit.save(&config).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["storage_path"], "машины");
        assert_eq!(value["future"]["keep"], 42);
        assert_eq!(value["server_bin_path"], "server");
    }
    #[test]
    fn corrupt_and_oversized_files_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for bytes in [
            b"{broken".to_vec(),
            br#"["","",""]"#.to_vec(),
            vec![b' '; MAX_CONFIG_BYTES as usize + 1],
        ] {
            fs::write(&path, &bytes).unwrap();
            assert!(AppConfigFile::load(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }
    #[test]
    fn concurrent_or_external_edits_are_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let (mut first, config) = AppConfigFile::load(&path).unwrap();
        let (mut second, _) = AppConfigFile::load(&path).unwrap();
        first.save(&config).unwrap();
        assert!(second.save(&config).is_err());
        fs::write(&path, b"external edit").unwrap();
        assert!(first.save(&config).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"external edit");
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_symlinks_before_load_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let foreign = dir.path().join("foreign");
        fs::write(&foreign, b"keep").unwrap();
        let (mut edit, config) = AppConfigFile::load(&path).unwrap();
        std::os::unix::fs::symlink(&foreign, &path).unwrap();
        assert!(edit.save(&config).is_err());
        assert!(AppConfigFile::load(&path).is_err());
        assert_eq!(fs::read(&foreign).unwrap(), b"keep");
    }
}
