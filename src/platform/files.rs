//! Portable filesystem primitives. Windows ACLs are inherited, not synthesized.
use std::{fs, io, path::Path};

pub(crate) fn validate_component(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        return Err(format!("Invalid filename: {name:?}"));
    }
    #[cfg(target_os = "windows")]
    validate_windows_component(name)?;
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
fn validate_windows_component(name: &str) -> Result<(), String> {
    // Device aliases remain reserved even with an extension.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(*prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || device
        || name
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
    {
        return Err(format!("Invalid Windows filename: {name:?}"));
    }
    Ok(())
}

fn is_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT; rejects junctions and other reparse entries.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        metadata.file_type().is_symlink()
    }
}

pub(crate) fn is_plain_dir(metadata: &fs::Metadata) -> bool {
    metadata.is_dir() && !is_reparse(metadata)
}

pub(crate) fn is_plain_file(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && !is_reparse(metadata)
}

/// Every directory used to reach a managed session resource must be trusted,
/// not only the terminal directory. Inspect the actual path components without
/// canonicalizing away an unsafe prefix, symlink, or detour through "..".
/// Root-owned sticky ancestors such as /tmp are permitted; the next component
/// still must belong to this account or root. This does not lock out same-UID writers.
#[cfg(target_os = "linux")]
pub(crate) fn check_trusted_directory_tree(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if !path.is_absolute() {
        return Err("Server directories must resolve from an absolute path".into());
    }
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        let meta = fs::symlink_metadata(&current).map_err(|e| e.to_string())?;
        let trusted_owner = meta.uid() == uid || meta.uid() == 0;
        let sticky_root = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
        if !is_plain_dir(&meta) || !trusted_owner || (meta.mode() & 0o022 != 0 && !sticky_root) {
            return Err(format!(
                "Unsafe server directory: {}. Use trusted directories, without directory symlinks or group/other write access",
                current.display()
            ));
        }
    }
    Ok(())
}

/// Open an existing regular file without following a final symlink on Linux.
/// Parent directories are not pinned; this is not a sandbox.
pub(crate) fn open_plain_file(path: &Path) -> io::Result<fs::File> {
    let before = fs::symlink_metadata(path)?;
    if !is_plain_file(&before) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !is_plain_file(&opened) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    #[cfg(target_os = "linux")]
    if FileStamp::from_metadata(&before)? != FileStamp::from_metadata(&opened)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file changed while opening",
        ));
    }
    Ok(file)
}

/// Detect ordinary replacement and edits between scan and mutation. Not a
/// cryptographic content identity and not a guarantee against a racing writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(target_os = "linux")]
    identity: (u64, u64, i64, i64),
}

impl FileStamp {
    pub(crate) fn from_metadata(meta: &fs::Metadata) -> io::Result<Self> {
        if !is_plain_file(meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular file",
            ));
        }
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(target_os = "linux")]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }

    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        Self::from_metadata(&fs::symlink_metadata(path)?)
    }
}

/// On Linux, persist directory entries after publishing or removing a file.
/// Other platforms do not yet have a tested directory durability implementation.
pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?
            .sync_all()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Ok(())
    }
}

pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

pub(crate) fn create_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub(crate) fn preview_tempdir() -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("beamforge-maps-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn plain_open_and_stamp_reject_replacement_and_links() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, b"old").unwrap();
        let stamp = FileStamp::at(&path).unwrap();
        assert_eq!(
            stamp,
            FileStamp::from_metadata(&open_plain_file(&path).unwrap().metadata().unwrap()).unwrap()
        );
        let next = root.path().join("new");
        fs::write(&next, b"new").unwrap();
        fs::rename(&next, &path).unwrap();
        assert_ne!(stamp, FileStamp::at(&path).unwrap());
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_plain_file(&link).is_err());
        assert!(FileStamp::at(&link).is_err());
    }

    #[test]
    fn rejects_path_components() {
        for name in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(validate_component(name).is_err(), "{name:?}");
        }
        assert!(validate_component("мод.zip").is_ok());
    }

    #[test]
    fn rejects_windows_devices_and_streams() {
        for name in [
            "CON.json",
            "nul.zip",
            "COM1.zip",
            "LPT².zip",
            "con .zip",
            "file:stream.zip",
            "file. ",
            "file.",
            "a?b.zip",
        ] {
            assert!(validate_windows_component(name).is_err(), "{name:?}");
        }
        for name in ["мод.zip", "COM10.zip", "normal.json", "a..b.zip"] {
            assert!(validate_windows_component(name).is_ok(), "{name:?}");
        }
    }

    #[test]
    fn preview_dirs_are_distinct_and_cleaned_up() {
        let one = preview_tempdir().unwrap();
        let two = preview_tempdir().unwrap();
        assert_ne!(one.path(), two.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(one.path()).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        let path = one.path().to_owned();
        fs::write(path.join("fixture.jpg"), b"fixture").unwrap();
        drop(one);
        assert!(!path.exists());
        assert!(two.path().is_dir());
    }

    #[test]
    fn create_new_never_overwrites_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("existing");
        fs::write(&path, b"keep").unwrap();
        assert_eq!(
            create_private_file(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn rejects_windows_junction_as_plain_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("real")).unwrap();
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink /J link real"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "junction fixture failed: {:?}",
            output
        );
        let link = dir.path().join("link");
        let metadata = fs::symlink_metadata(&link).unwrap();
        let rejected = !is_plain_dir(&metadata);
        fs::remove_dir(&link).unwrap();
        assert!(rejected);
        assert!(dir.path().join("real").is_dir());
    }
}
