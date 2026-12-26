//! Profile persistence. A private per-profile staging directory serializes writes.
use crate::platform::files;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAX_PROFILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PROFILE_MODS: usize = 4096;

fn parse(data: &[u8]) -> Result<Vec<String>, String> {
    if data.len() > MAX_PROFILE_BYTES {
        return Err("Profile exceeds 2 MiB".into());
    }
    let mods: Vec<String> = serde_json::from_slice(data).map_err(|_| "Invalid profile JSON")?;
    if mods.len() > MAX_PROFILE_MODS {
        return Err("Profile exceeds 4096 entries".into());
    }
    for name in &mods {
        crate::filesystem::deployment::validate_name(name)?;
    }
    Ok(mods)
}

pub(crate) fn snapshot(path: &Path) -> Result<(Vec<String>, Vec<u8>), String> {
    let parent = path.parent().ok_or("Missing profile directory")?;
    #[cfg(target_os = "windows")]
    files::check_trusted_directory_tree(parent)?;
    if !files::is_plain_dir(&fs::symlink_metadata(parent).map_err(|e| e.to_string())?) {
        return Err("Profile directory is not a regular directory".into());
    }
    #[cfg(target_os = "windows")]
    files::check_trusted_file(path)?;
    let file = files::open_plain_file(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let stamp = files::FileStamp::from_file(&file).map_err(|e| e.to_string())?;
    if meta.len() > MAX_PROFILE_BYTES as u64 {
        return Err("Profile exceeds 2 MiB".into());
    }
    let mut data = Vec::new();
    file.take(MAX_PROFILE_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if files::FileStamp::at(path).map_err(|e| e.to_string())? != stamp {
        return Err("Profile changed while reading; select it again".into());
    }
    let mods = parse(&data)?;
    Ok((mods, data))
}

pub(crate) fn load(path: &Path) -> Result<Vec<String>, String> {
    snapshot(path).map(|(mods, _)| mods)
}

fn check_snapshot(path: &Path, expected: Option<&[u8]>) -> Result<(), String> {
    match expected {
        Some(bytes) => {
            if snapshot(path)?.1.as_slice() == bytes {
                Ok(())
            } else {
                Err("Profile changed externally; select it again before saving".into())
            }
        }
        None => match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
            Ok(_) => Err("Profile already exists; select it explicitly".into()),
        },
    }
}

// Keep a private, non-overwriting copy of the exact previous bytes. Backups are
// never automatically pruned; restoration is an explicit offline operation.
fn backup(path: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let parent = path.parent().ok_or("Missing profile directory")?;
    #[cfg(target_os = "windows")]
    files::check_trusted_directory_tree(parent)?;
    let name = path.file_name().ok_or("Missing profile filename")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".beamforge-profile-backup-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(parent).map_err(|e| e.to_string())?;
    let copy = dir.path().join(name);
    let mut f = files::create_private_file(&copy).map_err(|e| e.to_string())?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(|e| e.to_string())?;
    drop(f);
    files::sync_directory(dir.path()).map_err(|e| e.to_string())?;
    // Disarm automatic cleanup before publishing the directory entry durably.
    let kept = dir.keep();
    files::sync_directory(parent).map_err(|e| e.to_string())?;
    Ok(kept.join(name))
}

pub(crate) fn save(path: &Path, data: &[u8], expected: Option<&[u8]>) -> Result<(), String> {
    parse(data)?;
    let parent = path.parent().ok_or("Missing profile directory")?;
    #[cfg(target_os = "windows")]
    files::check_trusted_directory_tree(parent)?;
    if !files::is_plain_dir(&fs::symlink_metadata(parent).map_err(|e| e.to_string())?) {
        return Err("Profile directory must not be a symlink".into());
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Invalid profile filename")?;
    files::validate_component(name)?;
    let stage = parent.join(format!(".{name}.pending"));
    files::create_private_dir(&stage)
        .map_err(|e| format!("Profile write pending or unavailable: {e}"))?;
    let tmp = stage.join("new");
    let result = (|| -> io::Result<()> {
        check_snapshot(path, expected).map_err(io::Error::other)?;
        if let Some(previous) = expected {
            if previous == data {
                return Ok(());
            }
            backup(path, previous).map_err(io::Error::other)?;
        }
        let mut f = files::create_private_file(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        check_snapshot(path, expected).map_err(io::Error::other)?;
        if expected.is_none() {
            fs::hard_link(&tmp, path)?;
        } else {
            fs::rename(&tmp, path)?;
        }
        files::sync_directory(parent).map_err(|e| {
            io::Error::other(format!(
                "Profile published, but directory sync failed; reload and inspect backups: {e}"
            ))
        })?;
        Ok(())
    })();
    match fs::remove_file(&tmp) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(format!("Profile staging cleanup failed: {e}")),
    }
    fs::remove_dir(&stage).map_err(|e| e.to_string())?;
    files::sync_directory(parent)
        .map_err(|e| format!("Profile staging cleanup sync failed; reload: {e}"))?;
    result.map_err(|e| e.to_string())
}

pub(crate) fn archive(path: &Path, expected: &[u8]) -> Result<PathBuf, String> {
    check_snapshot(path, Some(expected))?;
    let parent = path.parent().ok_or("Missing profile directory")?;
    #[cfg(target_os = "windows")]
    files::check_trusted_directory_tree(parent)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Invalid profile filename")?;
    files::validate_component(name)?;
    let stage = parent.join(format!(".{name}.pending"));
    files::create_private_dir(&stage)
        .map_err(|e| format!("Profile write pending or unavailable: {e}"))?;
    let result = (|| {
        check_snapshot(path, Some(expected))?;
        let saved = backup(path, expected)?;
        check_snapshot(path, Some(expected))?;
        // Preserve the actual file too, even if a non-cooperating writer races
        // the final check. Destination is a fresh private backup directory.
        let moved = saved
            .parent()
            .ok_or("Missing backup directory")?
            .join("archived-original");
        fs::rename(path, &moved).map_err(|e| e.to_string())?;
        files::sync_directory(moved.parent().ok_or("Missing backup directory")?)
            .and_then(|_| files::sync_directory(parent))
            .map_err(|e| {
                format!(
                    "Profile moved, but sync failed; inspect {}: {e}",
                    saved.display()
                )
            })?;
        Ok(saved)
    })();
    fs::remove_dir(&stage).map_err(|e| format!("Profile archive cleanup failed; reload: {e}"))?;
    files::sync_directory(parent)
        .map_err(|e| format!("Profile archive cleanup sync failed; reload: {e}"))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_profiles_reject_invalid_entries_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.json");
        save(&path, b"[]", None).unwrap();
        for data in [
            br#"["../outside.zip"]"#.to_vec(),
            vec![b' '; MAX_PROFILE_BYTES + 1],
            serde_json::to_vec(&vec!["a.zip"; MAX_PROFILE_MODS + 1]).unwrap(),
        ] {
            assert!(save(&path, &data, Some(b"[]")).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"[]");
            fs::write(&path, &data).unwrap();
            assert!(load(&path).is_err());
            fs::write(&path, b"[]").unwrap();
        }
    }

    #[test]
    fn malformed_existing_profile_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.json");
        fs::write(&path, b"{broken").unwrap();
        assert!(save(&path, b"[]", Some(b"[]")).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
    }

    #[test]
    fn create_never_overwrites_and_save_replaces_regular_profile() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("test.json");
        save(&p, b"[]", None).unwrap();
        assert!(save(&p, br#"["one.zip"]"#, None).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"[]");
        save(&p, br#"["two.zip"]"#, Some(b"[]")).unwrap();
        assert_eq!(load(&p).unwrap(), vec!["two.zip".to_owned()]);
    }
    #[test]
    fn stale_or_missing_profile_cannot_be_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.json");
        save(&p, b"[]", None).unwrap();
        fs::write(&p, br#"["external.zip"]"#).unwrap();
        assert!(save(&p, br#"["new.zip"]"#, Some(b"[]")).is_err());
        assert!(archive(&p, b"[]").is_err());
        assert_eq!(fs::read(&p).unwrap(), br#"["external.zip"]"#);
        fs::remove_file(&p).unwrap();
        assert!(save(&p, b"[]", Some(b"[]")).is_err());
        assert!(!p.exists());
    }

    #[test]
    fn save_and_archive_keep_recoverable_versions() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.json");
        save(&p, b"[]", None).unwrap();
        let next = br#"["next.zip"]"#;
        save(&p, next, Some(b"[]")).unwrap();
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".beamforge-profile-backup-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(backups[0].path().join("a.json")).unwrap(), b"[]");
        let saved = archive(&p, next).unwrap();
        assert!(!p.exists());
        assert_eq!(fs::read(&saved).unwrap(), next);
        assert_eq!(
            fs::read(saved.with_file_name("archived-original")).unwrap(),
            next
        );
    }

    #[test]
    fn pending_profile_is_not_overwritten_or_archived() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.json");
        save(&p, b"[]", None).unwrap();
        let pending = dir.path().join(".a.json.pending");
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join("new"), b"keep").unwrap();
        assert!(save(&p, br#"["new.zip"]"#, Some(b"[]")).is_err());
        assert!(archive(&p, b"[]").is_err());
        assert_eq!(fs::read(&p).unwrap(), b"[]");
        assert_eq!(fs::read(pending.join("new")).unwrap(), b"keep");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn profile_symlink_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("test.json");
        let other = dir.path().join("other");
        fs::write(&other, b"keep").unwrap();
        std::os::unix::fs::symlink(&other, &p).unwrap();
        assert!(save(&p, b"[]", Some(b"[]")).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"keep");
    }
}
