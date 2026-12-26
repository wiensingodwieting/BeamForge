//! Portable filesystem primitives.
#[cfg(target_os = "windows")]
#[path = "windows_files.rs"]
mod windows;
use std::{fs, io, path::Path};
#[cfg(target_os = "windows")]
pub(crate) use windows::{
    check_private_file, check_private_temp_directory, check_trusted_directory_tree,
    check_trusted_file, current_user_sid_string,
};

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

#[cfg(target_os = "linux")]
fn local_change_time_filesystem(kind: u32) -> bool {
    [
        libc::EXT4_SUPER_MAGIC as u32,
        libc::XFS_SUPER_MAGIC as u32,
        libc::BTRFS_SUPER_MAGIC as u32,
        libc::TMPFS_MAGIC as u32,
        libc::F2FS_SUPER_MAGIC as u32,
    ]
    .contains(&kind)
}

#[cfg(target_os = "linux")]
pub(crate) fn supports_incremental_stamp(path: &Path) -> bool {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut info = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path is NUL-terminated, info is writable and initialized on success.
    if unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return false;
    }
    local_change_time_filesystem(unsafe { info.assume_init() }.f_type as u32)
}

#[cfg(target_os = "windows")]
pub(crate) fn supports_incremental_stamp(path: &Path) -> bool {
    open_plain_file(path).is_ok_and(|file| windows::supports_incremental_stamp(&file))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn supports_incremental_stamp(_: &Path) -> bool {
    false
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
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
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
    #[cfg(target_os = "windows")]
    identity: (u64, [u8; 16], i64, i64),
}

impl FileStamp {
    pub(crate) fn cacheable(&self, path: &Path) -> bool {
        // The ext-family statfs magic is shared by legacy second-resolution filesystems.
        // A zero subsecond ctime is conservatively treated as an unknown granularity.
        #[cfg(target_os = "linux")]
        if self.identity.3 == 0 {
            return false;
        }
        supports_incremental_stamp(path)
    }

    pub(crate) fn size_bytes(&self) -> u64 {
        self.len
    }

    pub(crate) fn modified(&self) -> std::time::SystemTime {
        self.modified
    }

    #[cfg(not(target_os = "windows"))]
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

    pub(crate) fn from_file(file: &fs::File) -> io::Result<Self> {
        let meta = file.metadata()?;
        #[cfg(not(target_os = "windows"))]
        {
            Self::from_metadata(&meta)
        }
        #[cfg(target_os = "windows")]
        {
            if !is_plain_file(&meta) {
                return Err(io::Error::other("not a regular file"));
            }
            let (id, basic, standard) = windows::file_info(file)?;
            if standard.Directory || standard.DeletePending || standard.EndOfFile < 0 {
                return Err(io::Error::other("invalid file information"));
            }
            Ok(Self {
                len: standard.EndOfFile as u64,
                modified: meta.modified()?,
                identity: (
                    id.VolumeSerialNumber,
                    id.FileId.Identifier,
                    basic.CreationTime,
                    basic.ChangeTime,
                ),
            })
        }
    }

    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        #[cfg(not(target_os = "windows"))]
        {
            Self::from_metadata(&fs::symlink_metadata(path)?)
        }
        #[cfg(target_os = "windows")]
        {
            Self::from_file(&open_plain_file(path)?)
        }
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

#[cfg(not(target_os = "windows"))]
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

#[cfg(not(target_os = "windows"))]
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

#[cfg(target_os = "windows")]
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    windows::create_private_dir(path)
}

#[cfg(target_os = "windows")]
pub(crate) fn create_private_file(path: &Path) -> io::Result<fs::File> {
    windows::create_private_file(path)
}

pub(crate) fn preview_tempdir() -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("beamforge-maps-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(target_os = "windows"))]
    {
        builder.tempdir()
    }
    #[cfg(target_os = "windows")]
    {
        let parent = windows::private_temp_root()?;
        let dir = builder.tempdir_in(&parent)?;
        windows::check_private_temp_directory(dir.path())?;
        Ok(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn incremental_stamp_policy_rejects_synthesized_or_coarse_filesystems() {
        for kind in [
            libc::EXT4_SUPER_MAGIC,
            libc::XFS_SUPER_MAGIC,
            libc::BTRFS_SUPER_MAGIC,
            libc::TMPFS_MAGIC,
            libc::F2FS_SUPER_MAGIC,
        ] {
            assert!(local_change_time_filesystem(kind as u32));
        }
        for kind in [
            libc::MSDOS_SUPER_MAGIC as u32,
            libc::NFS_SUPER_MAGIC as u32,
            libc::OVERLAYFS_SUPER_MAGIC as u32,
            0x2011bab0, // exFAT
            0xff534d42, // CIFS
            0x65735546, // FUSE
            0,
        ] {
            assert!(!local_change_time_filesystem(kind));
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, b"old").unwrap();
        let mut stamp = FileStamp::at(&file).unwrap();
        stamp.identity.3 = 0;
        assert!(!stamp.cacheable(&file));
        assert!(!supports_incremental_stamp(&dir.path().join("missing")));
    }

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

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_stamp_detects_same_length_replacement() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, b"old").unwrap();
        let before = FileStamp::at(&path).unwrap();
        assert_eq!(
            before,
            FileStamp::from_file(&open_plain_file(&path).unwrap()).unwrap()
        );
        let new = root.path().join("new");
        fs::write(&new, b"new").unwrap();
        fs::rename(&new, &path).unwrap();
        assert_ne!(before, FileStamp::at(&path).unwrap());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn private_creation_protects_temp_before_and_after_persist() {
        use std::io::Write;
        let root = preview_tempdir().unwrap();
        let sharing = root.path().join("read-shared");
        fs::create_dir(&sharing).unwrap();
        let grant = std::process::Command::new("icacls.exe")
            .arg(&sharing)
            .args(["/grant", "*S-1-1-0:(OI)(CI)(R)"])
            .output()
            .unwrap();
        assert!(grant.status.success(), "ACL fixture failed: {grant:?}");
        check_trusted_directory_tree(&sharing).unwrap();
        let inherited = sharing.join("inherited");
        fs::write(&inherited, b"fixture").unwrap();
        assert!(check_private_file(&inherited).is_err());

        let path = sharing.join("private");
        let mut temp = tempfile::Builder::new()
            .make_in(&sharing, create_private_file)
            .unwrap();
        check_private_file(temp.path()).unwrap();
        temp.write_all(b"private fixture").unwrap();
        temp.persist_noclobber(&path).unwrap();
        check_private_file(&path).unwrap();
        assert_eq!(
            create_private_file(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), b"private fixture");
        let mut temp = tempfile::Builder::new()
            .make_in(&sharing, create_private_file)
            .unwrap();
        temp.write_all(b"updated fixture").unwrap();
        temp.persist(&path).unwrap();
        check_private_file(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"updated fixture");

        let alias = sharing.join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(check_private_file(&path).is_err());
        assert!(check_trusted_file(&path).is_err());
        assert_eq!(fs::read(&alias).unwrap(), b"updated fixture");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_trust_rejects_untrusted_acl_and_reparse_ancestor() {
        let root = preview_tempdir().unwrap();
        let good = root.path().join("good");
        fs::create_dir(&good).unwrap();
        let file = good.join("ServerConfig.toml");
        fs::write(&file, b"fixture").unwrap();
        check_private_file(&file).unwrap();
        let grant = std::process::Command::new("icacls.exe")
            .arg(&file)
            .args(["/grant", "*S-1-1-0:(W)"])
            .output()
            .unwrap();
        assert!(grant.status.success(), "ACL fixture failed: {grant:?}");
        assert!(check_trusted_file(&file).is_err());

        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink /J alias good"])
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "junction fixture failed: {output:?}"
        );
        let alias = root.path().join("alias");
        assert!(check_trusted_directory_tree(&alias).is_err());
        assert!(check_trusted_file(&alias.join("ServerConfig.toml")).is_err());
        fs::remove_dir(&alias).unwrap();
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
