//! Managed copies with a fail-closed transaction journal.
use super::{is_zip_name, validate_name};
use crate::platform::files;
use serde::{de, Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE},
    Security::Cryptography::{
        BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_HASH_HANDLE,
        BCRYPT_SHA256_ALG_HANDLE,
    },
    Storage::FileSystem::{
        FileBasicInfo, FileDispositionInfo, FileIdInfo, FileRenameInfo, FileStandardInfo,
        GetDriveTypeW, GetFileInformationByHandleEx, SetFileInformationByHandle, DELETE,
        FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_RENAME_INFO, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    },
};

const MANIFEST: &str = ".beamforge-managed.json";
const LOCK: &str = ".beamforge-transaction";
const MAX_MANIFEST: usize = 4 * 1024 * 1024;
const MAX_FILES: usize = 4096;
const MAX_DIRECTORY_ENTRIES: usize = 100_000;
type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FileId {
    volume: u64,
    id: [u8; 16],
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn file_id(file: &File) -> Result<FileId> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: FileIdInfo returns FILE_ID_INFO into a correctly sized buffer.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(format!(
            "Cannot identify file: {}",
            io::Error::last_os_error()
        ));
    }
    if info.FileId.Identifier == [0; 16] {
        return Err("Filesystem did not provide a usable file ID".into());
    }
    Ok(FileId {
        volume: info.VolumeSerialNumber,
        id: info.FileId.Identifier,
    })
}

fn one_link(file: &File) -> Result<bool> {
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: FileStandardInfo returns FILE_STANDARD_INFO.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } == 0
    {
        return Err(err(io::Error::last_os_error()));
    }
    Ok(info.NumberOfLinks == 1 && !info.DeletePending && !info.Directory)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Stamp {
    file: FileId,
    length: u64,
    created: u64,
    written: u64,
    changed: i64,
}

impl Stamp {
    fn read(file: &File) -> Result<Self> {
        let metadata = file.metadata().map_err(err)?;
        if !files::is_plain_file(&metadata) || !one_link(file)? {
            return Err("Expected a regular, single-link file".into());
        }
        let mut basic = FILE_BASIC_INFO::default();
        // SAFETY: FileBasicInfo fills the supplied FILE_BASIC_INFO buffer.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
        } == 0
        {
            return Err(err(io::Error::last_os_error()));
        }
        Ok(Self {
            file: file_id(file)?,
            length: metadata.len(),
            created: metadata.creation_time(),
            written: metadata.last_write_time(),
            changed: basic.ChangeTime,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CopyRecord {
    source: Stamp,
    deployed: Stamp,
    sha256: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    storage: FileId,
    target: FileId,
    #[serde(deserialize_with = "unique_records")]
    files: BTreeMap<String, CopyRecord>,
}

fn unique_records<'de, D: de::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, CopyRecord>, D::Error> {
    struct Records;
    impl<'de> de::Visitor<'de> for Records {
        type Value = BTreeMap<String, CopyRecord>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a unique archive ownership map")
        }

        fn visit_map<M: de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut records = BTreeMap::new();
            while let Some((name, record)) = map.next_entry()? {
                if records.len() >= MAX_FILES || records.insert(name, record).is_some() {
                    return Err(de::Error::custom("Too many or duplicate ownership records"));
                }
            }
            Ok(records)
        }
    }
    deserializer.deserialize_map(Records)
}

struct Pin {
    path: PathBuf,
    file: File,
    id: FileId,
}

impl Pin {
    fn open(path: &Path, delete: bool) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .access_mode(GENERIC_READ | if delete { DELETE } else { 0 })
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(err)?;
        if !files::is_plain_dir(&file.metadata().map_err(err)?) {
            return Err(format!("Unsafe deployment directory: {}", path.display()));
        }
        let id = file_id(&file)?;
        Ok(Self {
            path: path.to_owned(),
            file,
            id,
        })
    }
}

fn local_root(path: &Path) -> Result<Vec<Pin>> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Use an absolute local directory path without '..'".into());
    }
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Err("Missing local drive prefix".into());
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        || components.next() != Some(Component::RootDir)
    {
        return Err("Windows deployment requires a local drive".into());
    }
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push(r"\");
    let mut drive: Vec<u16> = current.as_os_str().encode_wide().collect();
    drive.push(0);
    // SAFETY: drive is a NUL-terminated root path.
    if unsafe { GetDriveTypeW(drive.as_ptr()) } != 3 {
        return Err("Windows deployment requires a fixed local drive".into());
    }
    let mut pins = vec![Pin::open(&current, false)?];
    for component in components {
        match component {
            Component::Normal(name) => {
                let name = name.to_str().ok_or("Non-Unicode directory path")?;
                files::validate_component(name)?;
                current.push(name);
                pins.push(Pin::open(&current, false)?);
            }
            _ => return Err("Unexpected directory component".into()),
        }
    }
    files::check_trusted_directory_tree(&current)?;
    Ok(pins)
}

struct Roots {
    storage: Vec<Pin>,
    target: Vec<Pin>,
}

impl Roots {
    fn open(storage: &Path, target: &Path) -> Result<Self> {
        let storage = local_root(storage)?;
        let target = local_root(target)?;
        let storage_id = storage.last().expect("root pin").id;
        let target_id = target.last().expect("root pin").id;
        if target.iter().any(|p| p.id == storage_id) || storage.iter().any(|p| p.id == target_id) {
            return Err("Storage and target must not overlap".into());
        }
        Ok(Self { storage, target })
    }

    fn storage(&self) -> &Pin {
        self.storage.last().expect("root pin")
    }

    fn target(&self) -> &Pin {
        self.target.last().expect("root pin")
    }

    fn empty_manifest(&self) -> Manifest {
        Manifest {
            version: 1,
            storage: self.storage().id,
            target: self.target().id,
            files: BTreeMap::new(),
        }
    }
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(err(e)),
    }
}

fn names(path: &Path) -> Result<HashSet<OsString>> {
    let mut result = HashSet::new();
    for (index, entry) in fs::read_dir(path).map_err(err)?.enumerate() {
        if index >= MAX_DIRECTORY_ENTRIES {
            return Err("Deployment directory exceeds entry budget".into());
        }
        result.insert(entry.map_err(err)?.file_name());
    }
    Ok(result)
}

fn open_file(path: &Path, delete: bool) -> Result<File> {
    files::check_trusted_file(path)?;
    let file = OpenOptions::new()
        .read(true)
        .access_mode(GENERIC_READ | if delete { DELETE } else { 0 })
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(err)?;
    Stamp::read(&file)?;
    Ok(file)
}

fn unique_names<'a>(names: impl IntoIterator<Item = &'a String>) -> Result<()> {
    let mut folded = HashSet::new();
    for name in names {
        validate_name(name)?;
        if !folded.insert(name.to_uppercase()) {
            return Err(format!("Ambiguous case-insensitive archive name: {name}"));
        }
    }
    Ok(())
}

fn read_manifest(
    roots: &Roots,
    entries: &HashSet<OsString>,
    delete: bool,
) -> Result<(Manifest, Option<File>)> {
    let path = roots.target().path.join(MANIFEST);
    if !exists(&path)? {
        return Ok((roots.empty_manifest(), None));
    }
    if !entries.contains(OsStr::new(MANIFEST)) {
        return Err("Deployment manifest filename is aliased".into());
    }
    let mut file = open_file(&path, delete)?;
    if file.metadata().map_err(err)?.len() > MAX_MANIFEST as u64 {
        return Err("Deployment manifest exceeds limit".into());
    }
    let mut data = Vec::new();
    (&mut file)
        .take(MAX_MANIFEST as u64 + 1)
        .read_to_end(&mut data)
        .map_err(err)?;
    if data.len() > MAX_MANIFEST {
        return Err("Deployment manifest exceeds limit".into());
    }
    let manifest: Manifest = serde_json::from_slice(&data).map_err(err)?;
    if manifest.version != 1
        || manifest.storage != roots.storage().id
        || manifest.target != roots.target().id
        || manifest.files.len() > MAX_FILES
    {
        return Err("Manifest belongs to another deployment or is invalid".into());
    }
    unique_names(manifest.files.keys())?;
    for (name, record) in &manifest.files {
        if record.source.length != record.deployed.length
            || record.source.file == record.deployed.file
        {
            return Err(format!("Invalid ownership record: {name}"));
        }
    }
    Ok((manifest, Some(file)))
}

fn exact_archive(
    root: &Pin,
    entries: &HashSet<OsString>,
    name: &str,
    delete: bool,
) -> Result<File> {
    validate_name(name)?;
    if !entries.contains(OsStr::new(name)) {
        return Err(format!("Missing or aliased archive: {name}"));
    }
    open_file(&root.path.join(name), delete)
}

struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn new() -> Result<Self> {
        let mut hash = std::ptr::null_mut();
        // SAFETY: CNG allocates and owns the hash object; SHA-256 pseudo-handle
        // is provided on Windows 10 and later.
        let status = unsafe {
            BCryptCreateHash(
                BCRYPT_SHA256_ALG_HANDLE,
                &mut hash,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                0,
                0,
            )
        };
        if status < 0 {
            return Err(format!("SHA-256 initialization failed: {status:#x}"));
        }
        Ok(Self(hash))
    }

    fn update(&self, data: &[u8]) -> Result<()> {
        // SAFETY: this is a valid hash handle and the byte slice is readable.
        let status = unsafe {
            BCryptHashData(
                self.0,
                data.as_ptr(),
                u32::try_from(data.len()).map_err(err)?,
                0,
            )
        };
        if status < 0 {
            return Err(format!("SHA-256 update failed: {status:#x}"));
        }
        Ok(())
    }

    fn finish(self) -> Result<[u8; 32]> {
        let mut digest = [0; 32];
        // SAFETY: SHA-256 writes exactly 32 bytes to the provided buffer.
        let status =
            unsafe { BCryptFinishHash(self.0, digest.as_mut_ptr(), digest.len() as u32, 0) };
        if status < 0 {
            return Err(format!("SHA-256 finalization failed: {status:#x}"));
        }
        Ok(digest)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        // SAFETY: the handle was obtained by BCryptCreateHash and is owned here.
        unsafe { BCryptDestroyHash(self.0) };
    }
}

fn transfer_digest(
    reader: &mut impl Read,
    mut writer: Option<&mut File>,
) -> Result<(u64, [u8; 32])> {
    let hash = Sha256::new()?;
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let count = reader.read(&mut buffer).map_err(err)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count])?;
        if let Some(file) = writer.as_deref_mut() {
            file.write_all(&buffer[..count]).map_err(err)?;
        }
        total = total
            .checked_add(count as u64)
            .ok_or("Archive length overflow")?;
    }
    Ok((total, hash.finish()?))
}

fn verify_digest(file: &File, stamp: &Stamp, expected: &[u8; 32], name: &str) -> Result<()> {
    let mut reader = file;
    reader.seek(SeekFrom::Start(0)).map_err(err)?;
    let (length, digest) = transfer_digest(&mut reader, None)?;
    if length != stamp.length || &digest != expected || Stamp::read(file)? != *stamp {
        return Err(format!("Managed copy changed: {name}"));
    }
    Ok(())
}

fn check_owned(file: &File, record: &CopyRecord, name: &str) -> Result<Stamp> {
    let stamp = Stamp::read(file)?;
    if stamp.file != record.deployed.file || stamp.length != record.deployed.length {
        return Err(format!("Managed copy changed or was replaced: {name}"));
    }
    if stamp != record.deployed {
        // A rollback rename may change metadata without changing file bytes.
        verify_digest(file, &stamp, &record.sha256, name)?;
    }
    Ok(stamp)
}

pub(crate) fn verify_applied(storage: &Path, target: &Path) -> Result<HashSet<String>> {
    let roots = Roots::open(storage, target)?;
    if exists(&roots.target().path.join(LOCK))? {
        return Err("Pending deployment; follow recovery instructions".into());
    }
    let target_names = names(&roots.target().path)?;
    let storage_names = names(&roots.storage().path)?;
    let (manifest, handle) = read_manifest(&roots, &target_names, false)?;
    if handle.is_none() {
        return Err("No applied deployment; select a profile and Apply mods first".into());
    }
    for (name, record) in &manifest.files {
        let source = exact_archive(roots.storage(), &storage_names, name, false)?;
        if Stamp::read(&source)? != record.source {
            return Err(format!("Storage archive changed: {name}; Apply mods again"));
        }
        let copy = exact_archive(roots.target(), &target_names, name, false)?;
        check_owned(&copy, record, name)?;
    }
    for name in &target_names {
        if is_zip_name(name.to_string_lossy().trim_end_matches([' ', '.']))
            && !name
                .to_str()
                .is_some_and(|name| manifest.files.contains_key(name))
        {
            return Err(format!(
                "Unmanaged ZIP in Client: {name:?}. Move it out before starting"
            ));
        }
    }
    if exists(&roots.target().path.join(LOCK))? || names(&roots.target().path)? != target_names {
        return Err("Deployment changed during preflight".into());
    }
    Ok(manifest.files.into_keys().collect())
}

fn rename_file(file: &File, destination: &Path) -> Result<()> {
    let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    let name_bytes = name.len().checked_mul(2).ok_or("Invalid destination")?;
    let name_offset = offset_of!(FILE_RENAME_INFO, FileName);
    let size = name_offset
        .checked_add(name_bytes)
        .and_then(|size| size.checked_add(2))
        .ok_or("Invalid destination")?;
    let size = size.max(size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
    let base = buffer.as_mut_ptr().cast::<u8>();
    let info = base.cast::<FILE_RENAME_INFO>();
    // SAFETY: the allocation is aligned for FILE_RENAME_INFO and large enough for the
    // struct plus its variable-length UTF-16 filename; replacement is disabled.
    unsafe {
        (*info).Anonymous.Flags = 0;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = u32::try_from(name_bytes).map_err(err)?;
        let name_buffer = base.add(name_offset).cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), name_buffer, name.len());
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            u32::try_from(size).map_err(err)?,
        ) == 0
        {
            return Err(format!(
                "Cannot move {}: {}",
                destination.display(),
                io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

fn mark_delete(file: &File) -> Result<()> {
    let delete = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: FileDispositionInfo (class 4) is a single BOOLEAN.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&delete as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(err(io::Error::last_os_error()));
    }
    Ok(())
}

struct Entry {
    file: Option<File>,
    path: PathBuf,
}

struct Transaction {
    lock: Pin,
    new: Pin,
    backup: Pin,
    entries: Vec<Entry>,
    moves: Vec<(usize, PathBuf)>,
}

impl Transaction {
    fn create(target: &Pin) -> Result<Self> {
        let lock = target.path.join(LOCK);
        fs::create_dir(&lock).map_err(|e| {
            format!("Cannot acquire deployment lock (inspect pending transaction): {e}")
        })?;
        let lock = Pin::open(&lock, true)?;
        let new = lock.path.join("new");
        let backup = lock.path.join("backup");
        fs::create_dir(&new).map_err(err)?;
        fs::create_dir(&backup).map_err(err)?;
        let new = Pin::open(&new, true)?;
        let backup = Pin::open(&backup, true)?;
        Ok(Self {
            lock,
            new,
            backup,
            entries: Vec::new(),
            moves: Vec::new(),
        })
    }

    fn track(&mut self, path: PathBuf, file: File) -> usize {
        let index = self.entries.len();
        self.entries.push(Entry {
            file: Some(file),
            path,
        });
        index
    }

    fn file(&self, index: usize) -> Result<&File> {
        self.entries[index]
            .file
            .as_ref()
            .ok_or_else(|| "Transaction file could not be reopened safely".into())
    }

    fn write_new(
        &mut self,
        path: PathBuf,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<usize> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .create_new(true)
            .open(&path)
            .map_err(err)?;
        let index = self.track(path.clone(), file);
        let file = self.entries[index]
            .file
            .as_mut()
            .expect("new transaction file");
        write(file)?;
        file.sync_all().map_err(err)?;
        let id = file_id(file)?;
        drop(self.entries[index].file.take());
        // Windows last-write time may not be final until the writing handle closes.
        let file = open_file(&path, true)?;
        if file_id(&file)? != id {
            return Err("Staged transaction file was replaced".into());
        }
        self.entries[index].file = Some(file);
        Ok(index)
    }

    fn write_bytes(&mut self, filename: &str, bytes: &[u8]) -> Result<usize> {
        self.write_new(self.lock.path.join(filename), |file| {
            file.write_all(bytes).map_err(err)
        })
    }

    fn move_to(&mut self, index: usize, destination: PathBuf) -> Result<()> {
        rename_file(self.file(index)?, &destination)?;
        let before = std::mem::replace(&mut self.entries[index].path, destination);
        self.moves.push((index, before));
        Ok(())
    }

    fn rollback(&mut self) -> Result<()> {
        while let Some((index, original)) = self.moves.pop() {
            rename_file(self.file(index)?, &original)?;
            self.entries[index].path = original;
        }
        Ok(())
    }

    fn cleanup(self) -> Result<()> {
        let Self {
            lock,
            new,
            backup,
            entries,
            ..
        } = self;
        let mut staged = Vec::new();
        let mut journal = Vec::new();
        let mut lock_names = HashSet::from([OsString::from("new"), OsString::from("backup")]);
        let mut new_names = HashSet::new();
        let mut backup_names = HashSet::new();
        for entry in entries {
            if !entry.path.starts_with(&lock.path) {
                continue;
            }
            let handle = entry
                .file
                .ok_or("Unidentified transaction file; recovery required")?;
            let filename = entry
                .path
                .file_name()
                .ok_or("Missing transaction filename")?
                .to_owned();
            if entry.path.parent() == Some(new.path.as_path()) {
                new_names.insert(filename);
                staged.push(handle);
            } else if entry.path.parent() == Some(backup.path.as_path()) {
                backup_names.insert(filename);
                staged.push(handle);
            } else if entry.path.parent() == Some(lock.path.as_path()) {
                lock_names.insert(filename);
                journal.push(handle);
            } else {
                return Err("Unexpected transaction path; recovery required".into());
            }
        }
        if names(&lock.path)? != lock_names
            || names(&new.path)? != new_names
            || names(&backup.path)? != backup_names
        {
            return Err("Unexpected transaction entries; recovery required".into());
        }
        // Keep the snapshots until all staged copies and backups are removed.
        for file in staged {
            mark_delete(&file)?;
        }
        mark_delete(&new.file)?;
        drop(new);
        mark_delete(&backup.file)?;
        drop(backup);
        for file in journal {
            mark_delete(&file)?;
        }
        mark_delete(&lock.file)?;
        drop(lock);
        Ok(())
    }
}

fn json(manifest: &Manifest) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec_pretty(manifest).map_err(err)?;
    if bytes.len() > MAX_MANIFEST {
        return Err("Deployment manifest exceeds limit".into());
    }
    Ok(bytes)
}

pub(crate) fn apply(
    storage: &Path,
    target: &Path,
    active: &HashSet<String>,
    server_bin: &Path,
    expected: &HashMap<String, files::FileStamp>,
) -> Result<usize> {
    apply_inner(
        storage,
        target,
        active,
        expected,
        || crate::platform::ensure_no_external_server(server_bin),
        || Ok(()),
    )
}

fn apply_inner(
    storage: &Path,
    target: &Path,
    active: &HashSet<String>,
    expected: &HashMap<String, files::FileStamp>,
    server_idle: impl Fn() -> Result<()>,
    before_commit: impl FnOnce() -> Result<()>,
) -> Result<usize> {
    if active.len() > MAX_FILES {
        return Err("Selected archive count exceeds limit".into());
    }
    unique_names(active)?;
    let roots = Roots::open(storage, target)?;
    let mut tx = Transaction::create(roots.target())?;
    let mut abandon = false;
    let mut absent_manifest = false;
    let outcome = (|| -> Result<usize> {
        let storage_names = names(&roots.storage().path)?;
        let target_names = names(&roots.target().path)?;
        let (old, old_handle) = read_manifest(&roots, &target_names, true)?;
        absent_manifest = old_handle.is_none();
        let old_manifest =
            old_handle.map(|file| tx.track(roots.target().path.join(MANIFEST), file));
        let mut old_copies = BTreeMap::new();
        let mut owned_stamps = BTreeMap::new();
        for (name, record) in &old.files {
            let file = exact_archive(roots.target(), &target_names, name, true)?;
            owned_stamps.insert(name.clone(), check_owned(&file, record, name)?);
            old_copies.insert(name.clone(), tx.track(roots.target().path.join(name), file));
        }

        let mut selected = BTreeMap::new();
        for name in active {
            let file = exact_archive(roots.storage(), &storage_names, name, false)?;
            if expected.get(name) != Some(&files::FileStamp::from_file(&file).map_err(err)?) {
                return Err(format!("Storage archive changed: {name}; refresh first"));
            }
            if !old_copies.contains_key(name) && exists(&roots.target().path.join(name))? {
                return Err(format!("Unmanaged target entry blocks deployment: {name}"));
            }
            selected.insert(name.clone(), file);
        }
        let mut new = roots.empty_manifest();
        let mut staged = BTreeMap::new();
        for (name, source) in &mut selected {
            let source_stamp = Stamp::read(source)?;
            if let Some(record) = old.files.get(name) {
                if source_stamp == record.source {
                    let mut record = record.clone();
                    record.deployed = owned_stamps[name].clone();
                    new.files.insert(name.clone(), record);
                    continue;
                }
            }
            let mut sha256 = None;
            let index = tx.write_new(tx.new.path.join(name), |file| {
                let (count, digest) = transfer_digest(source, Some(file))?;
                if count != source_stamp.length {
                    return Err(format!("Source length changed: {name}"));
                }
                sha256 = Some(digest);
                Ok(())
            })?;
            let deployed = Stamp::read(tx.file(index)?)?;
            if deployed.length != source_stamp.length || Stamp::read(source)? != source_stamp {
                return Err(format!("Storage archive changed: {name}"));
            }
            let sha256 = sha256.ok_or("Missing staged archive digest")?;
            verify_digest(tx.file(index)?, &deployed, &sha256, name)?;
            new.files.insert(
                name.clone(),
                CopyRecord {
                    source: source_stamp,
                    deployed,
                    sha256,
                },
            );
            staged.insert(name.clone(), index);
        }

        let before = json(&old)?;
        let after = json(&new)?;
        tx.write_bytes("before.json", &before)?;
        tx.write_bytes("after.json", &after)?;
        tx.write_bytes(
            "before.present",
            if old_manifest.is_some() {
                b"present\n"
            } else {
                b"absent\n"
            },
        )?;
        tx.write_bytes("keep", b"Pending deployment\n")?;

        server_idle()?;
        for (name, &index) in &old_copies {
            if !new.files.contains_key(name) || staged.contains_key(name) {
                tx.move_to(index, tx.backup.path.join(name))?;
            }
        }
        for (name, &index) in &staged {
            tx.move_to(index, roots.target().path.join(name))?;
        }
        before_commit()?;
        for (name, record) in &mut new.files {
            let index = staged
                .get(name)
                .or_else(|| old_copies.get(name))
                .ok_or("Missing owned deployment copy")?;
            // All content bytes were checked before the move, and these handles
            // exclude data writers and replacement until the transaction ends.
            let final_stamp = Stamp::read(tx.file(*index)?)?;
            if final_stamp.file != record.deployed.file
                || final_stamp.length != record.deployed.length
                || final_stamp.written != record.deployed.written
            {
                return Err(format!("Managed copy changed during deployment: {name}"));
            }
            record.deployed = final_stamp;
            if Stamp::read(&selected[name])? != record.source {
                return Err(format!("Storage archive changed: {name}"));
            }
        }
        let after = json(&new)?;
        tx.write_bytes("commit.json", &after)?;
        let new_manifest = tx.write_bytes("manifest.new", &after)?;
        if let Err(error) = server_idle() {
            abandon = !tx.moves.is_empty();
            return Err(error);
        }
        if let Some(index) = old_manifest {
            tx.move_to(index, tx.lock.path.join("manifest.old"))?;
        }
        tx.move_to(new_manifest, roots.target().path.join(MANIFEST))?;
        Ok(new.files.len())
    })();

    match outcome {
        Ok(count) => {
            tx.cleanup().map_err(|e| {
                format!("Deployment committed, cleanup failed; recovery required: {e}")
            })?;
            Ok(count)
        }
        Err(error) => {
            if abandon || (!tx.moves.is_empty() && server_idle().is_err()) {
                return Err(format!("Deployment interrupted: {error}; stop the external server and inspect the pending transaction"));
            }
            if let Err(rollback) = tx.rollback() {
                return Err(format!("Deployment failed: {error}; rollback incomplete: {rollback}; recovery required"));
            }
            if absent_manifest && exists(&roots.target().path.join(MANIFEST))? {
                return Err(format!("Deployment rolled back copies: {error}; manifest appeared externally, recovery required"));
            }
            tx.cleanup().map_err(|e| {
                format!("Deployment failed: {error}; cleanup failed; recovery required: {e}")
            })?;
            Err(format!("Deployment rolled back: {error}"))
        }
    }
}

pub(crate) fn delete_archive(_: &Path, _: &Path, _: &str) -> Result<()> {
    Err("Archive deletion disabled: earlier deployments may still depend on it".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;

    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = files::preview_tempdir().unwrap();
        let storage = root.path().join("storage");
        let target = root.path().join("target");
        fs::create_dir(&storage).unwrap();
        fs::create_dir(&target).unwrap();
        (root, storage, target)
    }

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn scanned(storage: &Path, active: &HashSet<String>) -> HashMap<String, files::FileStamp> {
        active
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    files::FileStamp::at(&storage.join(name)).unwrap(),
                )
            })
            .collect()
    }

    fn deploy(storage: &Path, target: &Path, names: &[&str]) -> Result<usize> {
        let active = set(names);
        apply_inner(
            storage,
            target,
            &active,
            &scanned(storage, &active),
            || Ok(()),
            || Ok(()),
        )
    }

    fn manifest(target: &Path) -> Manifest {
        serde_json::from_slice(&fs::read(target.join(MANIFEST)).unwrap()).unwrap()
    }

    #[test]
    fn copies_switch_profiles_and_preserve_foreign_entries() {
        let (_root, storage, target) = dirs();
        fs::write(storage.join("a.zip"), b"alpha").unwrap();
        fs::write(storage.join("мод.ZIP"), b"beta").unwrap();
        fs::write(target.join("foreign.txt"), b"keep").unwrap();
        fs::write(target.join("manual.ZIP"), b"foreign").unwrap();

        assert!(verify_applied(&storage, &target).is_err());
        assert_eq!(deploy(&storage, &target, &["a.zip"]).unwrap(), 1);
        let first = manifest(&target);
        assert_ne!(
            first.files["a.zip"].source.file,
            first.files["a.zip"].deployed.file
        );
        assert_eq!(fs::read(target.join("a.zip")).unwrap(), b"alpha");
        assert!(verify_applied(&storage, &target).is_err());
        fs::remove_file(target.join("manual.ZIP")).unwrap();
        assert_eq!(verify_applied(&storage, &target).unwrap(), set(&["a.zip"]));

        assert_eq!(deploy(&storage, &target, &["a.zip"]).unwrap(), 1);
        let second = manifest(&target);
        assert_eq!(
            first.files["a.zip"].deployed.file,
            second.files["a.zip"].deployed.file
        );
        assert_eq!(deploy(&storage, &target, &["мод.ZIP"]).unwrap(), 1);
        assert_eq!(
            verify_applied(&storage, &target).unwrap(),
            set(&["мод.ZIP"])
        );
        assert!(!target.join("a.zip").exists());
        assert_eq!(fs::read(target.join("мод.ZIP")).unwrap(), b"beta");
        assert_eq!(fs::read(storage.join("a.zip")).unwrap(), b"alpha");
        assert_eq!(fs::read(target.join("foreign.txt")).unwrap(), b"keep");
        assert!(!target.join(LOCK).exists());
        assert!(delete_archive(&storage, &target, "a.zip").is_err());
    }

    #[test]
    fn case_aliases_and_unmanaged_collisions_fail_without_clobber() {
        let (_root, storage, target) = dirs();
        fs::write(storage.join("a.zip"), b"source").unwrap();
        fs::write(target.join("A.ZIP"), b"foreign").unwrap();
        assert!(deploy(&storage, &target, &["a.zip"]).is_err());
        assert_eq!(fs::read(target.join("A.ZIP")).unwrap(), b"foreign");
        assert!(!target.join(MANIFEST).exists());
        assert!(!target.join(LOCK).exists());

        fs::remove_file(target.join("A.ZIP")).unwrap();
        let active = set(&["A.ZIP"]);
        assert!(apply_inner(
            &storage,
            &target,
            &active,
            &HashMap::new(),
            || Ok(()),
            || Ok(())
        )
        .is_err());
        assert!(unique_names(&set(&["a.zip", "A.ZIP"])).is_err());
        assert!(!target.join(LOCK).exists());
    }

    #[test]
    fn stale_catalog_cannot_deploy_a_replaced_source() {
        let (_root, storage, target) = dirs();
        let path = storage.join("a.zip");
        fs::write(&path, b"old").unwrap();
        let active = set(&["a.zip"]);
        let expected = scanned(&storage, &active);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"new").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();

        assert!(apply_inner(&storage, &target, &active, &expected, || Ok(()), || Ok(())).is_err());
        assert!(!target.join("a.zip").exists());
        assert!(!target.join(MANIFEST).exists());
        assert!(!target.join(LOCK).exists());
    }

    #[test]
    fn source_update_requires_and_allows_reapply() {
        let (_root, storage, target) = dirs();
        let source = storage.join("a.zip");
        fs::write(&source, b"old").unwrap();
        deploy(&storage, &target, &["a.zip"]).unwrap();
        let before = manifest(&target);
        let modified = fs::metadata(&source).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::write(&source, b"new").unwrap();
        File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        assert!(verify_applied(&storage, &target).is_err());
        deploy(&storage, &target, &["a.zip"]).unwrap();
        assert_eq!(fs::read(target.join("a.zip")).unwrap(), b"new");
        assert_ne!(
            before.files["a.zip"].deployed.file,
            manifest(&target).files["a.zip"].deployed.file
        );
        assert!(verify_applied(&storage, &target).is_ok());
    }

    #[test]
    fn refuses_modified_or_replaced_managed_copy() {
        let (_root, storage, target) = dirs();
        fs::write(storage.join("a.zip"), b"abc").unwrap();
        deploy(&storage, &target, &["a.zip"]).unwrap();
        let copy = target.join("a.zip");
        let modified = fs::metadata(&copy).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::write(&copy, b"xyz").unwrap();
        File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        assert!(verify_applied(&storage, &target).is_err());
        assert!(deploy(&storage, &target, &[]).is_err());
        assert_eq!(fs::read(&copy).unwrap(), b"xyz");

        fs::rename(&copy, target.join("foreign.bak")).unwrap();
        fs::write(&copy, b"abc").unwrap();
        assert!(deploy(&storage, &target, &["a.zip"]).is_err());
        assert_eq!(fs::read(&copy).unwrap(), b"abc");
        assert_eq!(fs::read(target.join("foreign.bak")).unwrap(), b"xyz");
        assert!(!target.join(LOCK).exists());
    }

    #[test]
    fn failed_commit_restores_owned_archive_and_old_manifest() {
        let (_root, storage, target) = dirs();
        for name in ["a.zip", "b.zip"] {
            fs::write(storage.join(name), name).unwrap();
        }
        deploy(&storage, &target, &["a.zip"]).unwrap();
        let before = fs::read(target.join(MANIFEST)).unwrap();
        let active = set(&["b.zip"]);
        assert!(apply_inner(
            &storage,
            &target,
            &active,
            &scanned(&storage, &active),
            || Ok(()),
            || Err("injected failure".into())
        )
        .is_err());
        assert_eq!(fs::read(target.join(MANIFEST)).unwrap(), before);
        assert_eq!(fs::read(target.join("a.zip")).unwrap(), b"a.zip");
        assert!(!target.join("b.zip").exists());
        assert!(!target.join(LOCK).exists());
        assert_eq!(verify_applied(&storage, &target).unwrap(), set(&["a.zip"]));
    }

    #[test]
    fn interrupted_transaction_keeps_snapshots_and_owned_backups() {
        let (_root, storage, target) = dirs();
        for name in ["a.zip", "b.zip"] {
            fs::write(storage.join(name), name).unwrap();
        }
        deploy(&storage, &target, &["a.zip"]).unwrap();
        let active = set(&["b.zip"]);
        let interrupted = std::panic::catch_unwind(|| {
            let _ = apply_inner(
                &storage,
                &target,
                &active,
                &scanned(&storage, &active),
                || Ok(()),
                || panic!("simulated process interruption"),
            );
        });
        assert!(interrupted.is_err());
        let lock = target.join(LOCK);
        assert!(lock.join("before.json").is_file());
        assert!(lock.join("after.json").is_file());
        assert!(lock.join("keep").is_file());
        assert_eq!(fs::read(lock.join("backup/a.zip")).unwrap(), b"a.zip");
        assert_eq!(fs::read(target.join("b.zip")).unwrap(), b"b.zip");
        assert!(verify_applied(&storage, &target).is_err());
        assert!(deploy(&storage, &target, &["a.zip"]).is_err());
    }

    #[test]
    fn foreign_manifest_is_not_overwritten() {
        let (_root, storage, target) = dirs();
        fs::write(storage.join("a.zip"), b"source").unwrap();
        let active = set(&["a.zip"]);
        assert!(apply_inner(
            &storage,
            &target,
            &active,
            &scanned(&storage, &active),
            || Ok(()),
            || { fs::write(target.join(MANIFEST), b"external").map_err(err) }
        )
        .is_err());
        assert_eq!(fs::read(target.join(MANIFEST)).unwrap(), b"external");
        assert!(!target.join("a.zip").exists());
        assert!(target.join(LOCK).join("keep").exists());
    }

    #[test]
    fn rechecks_external_server_after_staging_and_before_commit() {
        let (_root, storage, target) = dirs();
        fs::write(storage.join("a.zip"), b"source").unwrap();
        let active = set(&["a.zip"]);
        let expected = scanned(&storage, &active);
        assert!(apply_inner(
            &storage,
            &target,
            &active,
            &expected,
            || {
                assert!(target.join(LOCK).join("new/a.zip").exists());
                Err("external server running".into())
            },
            || Ok(())
        )
        .is_err());
        assert!(!target.join("a.zip").exists());
        assert!(!target.join(LOCK).exists());

        let calls = std::cell::Cell::new(0);
        assert!(apply_inner(
            &storage,
            &target,
            &active,
            &expected,
            || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Ok(())
                } else {
                    Err("server started externally".into())
                }
            },
            || Ok(())
        )
        .is_err());
        assert!(target.join("a.zip").exists());
        assert!(target.join(LOCK).join("keep").exists());
        assert!(verify_applied(&storage, &target).is_err());
    }

    #[test]
    fn overlapping_roots_junctions_and_hardlinks_are_refused() {
        let (root, storage, target) = dirs();
        fs::write(storage.join("a.zip"), b"source").unwrap();
        let nested = storage.join("nested");
        fs::create_dir(&nested).unwrap();
        assert!(Roots::open(&storage, &nested).is_err());
        assert!(Roots::open(&storage, &storage).is_err());

        let junction = root.path().join("junction");
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink /J junction storage"])
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "junction fixture: {output:?}");
        assert!(Roots::open(&junction, &target).is_err());
        assert!(Roots::open(&junction.join("nested"), &target).is_err());
        fs::remove_dir(junction).unwrap();

        fs::hard_link(storage.join("a.zip"), storage.join("alias.zip")).unwrap();
        assert!(open_file(&storage.join("a.zip"), false).is_err());
        assert!(!target.join(MANIFEST).exists());
    }

    #[test]
    fn sha256_known_answer() {
        let (size, digest) = transfer_digest(&mut &b"abc"[..], None).unwrap();
        assert_eq!(size, 3);
        assert_eq!(
            digest,
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
    }
}
