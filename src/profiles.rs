//! Profile persistence. A private per-profile staging directory serializes writes.
use crate::platform::files;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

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

pub(crate) fn load(path: &Path) -> Result<Vec<String>, String> {
    let parent = path.parent().ok_or("Missing profile directory")?;
    if !files::is_plain_dir(&fs::symlink_metadata(parent).map_err(|e| e.to_string())?) {
        return Err("Profile directory is not a regular directory".into());
    }
    let file = files::open_plain_file(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > MAX_PROFILE_BYTES as u64 {
        return Err("Profile exceeds 2 MiB".into());
    }
    let mut data = Vec::new();
    file.take(MAX_PROFILE_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    parse(&data)
}

pub(crate) fn save(path: &Path, data: &[u8], create_only: bool) -> Result<(), String> {
    parse(data)?;
    let parent = path.parent().ok_or("Missing profile directory")?;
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
        match fs::symlink_metadata(path) {
            Ok(m) if !files::is_plain_file(&m) || create_only => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Profile exists or is not a regular file",
                ))
            }
            Ok(_) => {
                // Never replace a malformed profile even through another profile's Save button.
                load(path).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let mut f = files::create_private_file(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        if create_only {
            fs::hard_link(&tmp, path)?;
        } else {
            fs::rename(&tmp, path)?;
        }
        Ok(())
    })();
    match fs::remove_file(&tmp) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(format!("Profile staging cleanup failed: {e}")),
    }
    fs::remove_dir(&stage).map_err(|e| e.to_string())?;
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_profiles_reject_invalid_entries_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.json");
        save(&path, b"[]", true).unwrap();
        for data in [
            br#"["../outside.zip"]"#.to_vec(),
            vec![b' '; MAX_PROFILE_BYTES + 1],
            serde_json::to_vec(&vec!["a.zip"; MAX_PROFILE_MODS + 1]).unwrap(),
        ] {
            assert!(save(&path, &data, false).is_err());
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
        assert!(save(&path, b"[]", false).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
    }

    #[test]
    fn create_never_overwrites_and_save_replaces_regular_profile() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("test.json");
        save(&p, b"[]", true).unwrap();
        assert!(save(&p, br#"["one.zip"]"#, true).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"[]");
        save(&p, br#"["two.zip"]"#, false).unwrap();
        assert_eq!(load(&p).unwrap(), vec!["two.zip".to_owned()]);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn profile_symlink_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("test.json");
        let other = dir.path().join("other");
        fs::write(&other, b"keep").unwrap();
        std::os::unix::fs::symlink(&other, &p).unwrap();
        assert!(save(&p, b"[]", false).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"keep");
    }
}
