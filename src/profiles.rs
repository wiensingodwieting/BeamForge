//! Profile persistence. A private per-profile staging directory serializes writes.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

pub(crate) fn save(path: &Path, data: &[u8], create_only: bool) -> Result<(), String> {
    let parent = path.parent().ok_or("Missing profile directory")?;
    if !fs::symlink_metadata(parent).map_err(|e| e.to_string())?.is_dir() {
        return Err("Profile directory must not be a symlink".into());
    }
    let name = path.file_name().and_then(|n| n.to_str()).ok_or("Invalid profile filename")?;
    let stage = parent.join(format!(".{name}.pending"));
    fs::DirBuilder::new().mode(0o700).create(&stage).map_err(|e| format!("Profile write pending or unavailable: {e}"))?;
    let tmp = stage.join("new");
    let result = (|| -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(m) if !m.is_file() || create_only => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Profile exists or is not a regular file")),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let mut f = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        if create_only { fs::hard_link(&tmp,path)?; } else { fs::rename(&tmp,path)?; }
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
    fn create_never_overwrites_and_save_replaces_regular_profile() {
        let dir=tempfile::tempdir().unwrap();
        let p=dir.path().join("test.json");
        save(&p,b"[]",true).unwrap();
        assert!(save(&p,b"[1]",true).is_err());
        assert_eq!(fs::read(&p).unwrap(),b"[]");
        save(&p,b"[2]",false).unwrap();
        assert_eq!(fs::read(&p).unwrap(),b"[2]");
    }
    #[test]
    fn profile_symlink_is_not_followed() {
        let dir=tempfile::tempdir().unwrap();
        let p=dir.path().join("test.json");
        let other=dir.path().join("other");
        fs::write(&other,b"keep").unwrap();
        std::os::unix::fs::symlink(&other,&p).unwrap();
        assert!(save(&p,b"[]",false).is_err());
        assert_eq!(fs::read(&other).unwrap(),b"keep");
    }
}
