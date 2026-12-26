use std::{
    fs::{File, OpenOptions},
    io,
    mem::{offset_of, size_of},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
};

use windows_sys::Win32::{
    Foundation::{
        LocalFree, GENERIC_ALL, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    },
    Security::{
        AclSizeInformation,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            ConvertStringSidToSidW, GetSecurityInfo, SE_FILE_OBJECT,
        },
        EqualSid, GetAce, GetAclInformation, GetTokenInformation, IsValidAcl, IsValidSid,
        IsWellKnownSid, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
        INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    },
    Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, FileBasicInfo, FileIdInfo, FileStandardInfo, GetDriveTypeW,
        GetFileInformationByHandleEx, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
        CREATE_NEW, DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO,
        FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_READ_EA, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        FILE_WRITE_EA, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

struct LocalAllocation(*mut std::ffi::c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

// The token buffer is aligned for TOKEN_USER; its SID points into this allocation.
struct UserSid(Vec<usize>);

impl UserSid {
    fn load() -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut bytes = 0;
        unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut bytes) };
        if bytes < size_of::<TOKEN_USER>() as u32 || bytes > 64 * 1024 {
            return Err(io::Error::other("Invalid token user information size"));
        }
        let mut storage = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        let length = (storage.len() * size_of::<usize>()) as u32;
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                storage.as_mut_ptr().cast(),
                length,
                &mut bytes,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = Self(storage);
        if unsafe { IsValidSid(sid.as_ptr()) } == 0 {
            return Err(io::Error::other("Invalid current user SID"));
        }
        Ok(sid)
    }

    fn as_ptr(&self) -> PSID {
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn string(&self) -> io::Result<String> {
        let mut result = null_mut();
        if unsafe { ConvertSidToStringSidW(self.as_ptr(), &mut result) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _allocation = LocalAllocation(result.cast());
        let len = (0..256)
            .find(|&i| unsafe { *result.add(i) } == 0)
            .ok_or_else(|| io::Error::other("Invalid SID string"))?;
        String::from_utf16(unsafe { std::slice::from_raw_parts(result, len) })
            .map_err(io::Error::other)
    }
}

pub(crate) fn current_user_sid_string() -> io::Result<String> {
    UserSid::load()?.string()
}

struct TrustedSids {
    user: UserSid,
    installer: LocalAllocation,
}

impl TrustedSids {
    fn load() -> io::Result<Self> {
        // Windows servicing owner on protected system ancestors.
        let text: Vec<u16> = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464\0"
            .encode_utf16()
            .collect();
        let mut installer = null_mut();
        if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut installer) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            installer: LocalAllocation(installer),
            user: UserSid::load()?,
        })
    }

    fn contains(&self, sid: PSID, allow_installer: bool) -> bool {
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return false;
        }
        unsafe {
            EqualSid(sid, self.user.as_ptr()) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                || (allow_installer && EqualSid(sid, self.installer.0) != 0)
        }
    }
}

fn security_handle(path: &Path, directory: bool, extra: u32) -> io::Result<File> {
    let flags = FILE_FLAG_OPEN_REPARSE_POINT
        | if directory {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES | extra)
        .custom_flags(flags)
        .open(path)?;
    let metadata = file.metadata()?;
    let valid = if directory {
        super::is_plain_dir(&metadata)
    } else {
        super::is_plain_file(&metadata)
    };
    if !valid {
        return Err(io::Error::other("not a plain file or directory"));
    }
    Ok(file)
}

const REPLACE: u32 = DELETE | WRITE_DAC | WRITE_OWNER | FILE_DELETE_CHILD | GENERIC_ALL;
const WRITE: u32 = REPLACE
    | FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | GENERIC_WRITE;
const READ: u32 = FILE_READ_DATA | FILE_READ_EA | FILE_READ_ATTRIBUTES | GENERIC_READ;

fn check_acl(
    file: &File,
    trusted: &TrustedSids,
    forbidden: u32,
    ancestor: bool,
    include_inheritance: bool,
) -> io::Result<()> {
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut descriptor = null_mut();
    let result = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    let _descriptor = LocalAllocation(descriptor);
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    if !trusted.contains(owner, ancestor) || dacl.is_null() || unsafe { IsValidAcl(dacl) } == 0 {
        return Err(io::Error::other("untrusted owner or missing DACL"));
    }
    let mut info = ACL_SIZE_INFORMATION::default();
    if unsafe {
        GetAclInformation(
            dacl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut private_inheritance = false;
    for i in 0..info.AceCount {
        let mut ace = null_mut();
        if unsafe { GetAce(dacl, i, &mut ace) } == 0 || ace.is_null() {
            return Err(io::Error::other("cannot inspect DACL entry"));
        }
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        if !include_inheritance && header.AceFlags as u32 & INHERIT_ONLY_ACE != 0 {
            continue;
        }
        match header.AceType {
            // ACCESS_ALLOWED_ACE_TYPE. Reject unknown/conditional allow ACEs rather
            // than trying to emulate Windows access checks.
            0 if header.AceSize as usize >= offset_of!(ACCESS_ALLOWED_ACE, SidStart) + 8 => {
                let allowed = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
                let sid = std::ptr::addr_of!(allowed.SidStart).cast_mut().cast::<u8>();
                let sid_len = header.AceSize as usize - offset_of!(ACCESS_ALLOWED_ACE, SidStart);
                let count = unsafe { *sid.add(1) } as usize;
                if 8 + count * 4 > sid_len {
                    return Err(io::Error::other("Invalid DACL SID"));
                }
                if allowed.Mask & forbidden != 0 && !trusted.contains(sid.cast(), ancestor) {
                    return Err(io::Error::other("DACL permits untrusted access"));
                }
                // Both object and container inheritance, without the
                // no-propagate flag, protect files BeamMP creates itself.
                if include_inheritance
                    && header.AceFlags & 0x7 == 0x3
                    && allowed.Mask & (FILE_READ_DATA | FILE_WRITE_DATA)
                        == (FILE_READ_DATA | FILE_WRITE_DATA)
                    && unsafe {
                        IsValidSid(sid.cast()) != 0
                            && EqualSid(sid.cast(), trusted.user.as_ptr()) != 0
                    }
                {
                    private_inheritance = true;
                }
            }
            // Deny ACEs cannot grant access.
            1 | 6 | 10 | 12 => (),
            _ => return Err(io::Error::other("unsupported DACL entry")),
        }
    }
    if include_inheritance && !private_inheritance {
        return Err(io::Error::other(
            "Private directory lacks inheritable user access",
        ));
    }
    Ok(())
}

fn directory_tree(path: &Path, trusted: &TrustedSids, terminal: bool) -> Result<(), String> {
    let mut components = path.components().peekable();
    let prefix = match components.next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
        {
            prefix
        }
        _ => return Err("Use an absolute local Windows drive path".into()),
    };
    if components.next() != Some(Component::RootDir) {
        return Err("Use an absolute local Windows drive path".into());
    }
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push("\\");
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => unreachable!(),
    };
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // DRIVE_FIXED: don't trust mapped SMB drives or removable file systems.
    if unsafe { GetDriveTypeW(drive.as_ptr()) } != 3 {
        return Err("Use a fixed local Windows drive".into());
    }
    // Standard Windows drive ancestors may permit creation of new children;
    // deletion/replacement of existing managed ancestors is still forbidden.
    loop {
        let final_dir = components.peek().is_none();
        let ancestor = !final_dir || !terminal;
        let forbidden = if ancestor {
            REPLACE | FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA | GENERIC_WRITE
        } else {
            WRITE
        };
        security_handle(&current, true, 0)
            .and_then(|file| check_acl(&file, trusted, forbidden, ancestor, false))
            .map_err(|e| format!("Unsafe Windows directory {}: {e}. Choose a private user directory; don't run elevated to bypass this check", current.display()))?;
        match components.next() {
            Some(Component::Normal(name)) => {
                let name = name.to_str().ok_or("Invalid Windows directory name")?;
                super::validate_component(name)?;
                current.push(name);
            }
            None => return Ok(()),
            _ => return Err("Windows directory path contains a relative component".into()),
        }
    }
}

pub(crate) fn check_trusted_directory_tree(path: &Path) -> Result<(), String> {
    let trusted = TrustedSids::load().map_err(|e| e.to_string())?;
    directory_tree(path, &trusted, true)
}

fn check_file(path: &Path, private: bool) -> Result<(), String> {
    let trusted = TrustedSids::load().map_err(|e| e.to_string())?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid Windows filename")?;
    super::validate_component(name)?;
    directory_tree(
        path.parent().ok_or("Missing file directory")?,
        &trusted,
        true,
    )?;
    let file = security_handle(path, false, 0)
        .map_err(|e| format!("Unsafe Windows file {}: {e}", path.display()))?;
    let (_, _, standard) = file_info(&file).map_err(|e| e.to_string())?;
    if standard.NumberOfLinks != 1 || standard.DeletePending {
        return Err(format!(
            "Unsafe Windows file {}: hardlink or pending deletion",
            path.display()
        ));
    }
    check_acl(
        &file,
        &trusted,
        WRITE | if private { READ } else { 0 },
        false,
        false,
    )
    .map_err(|e| {
        format!(
            "Unsafe Windows file {}: {e}. Choose a private user directory",
            path.display()
        )
    })
}

pub(crate) fn check_trusted_file(path: &Path) -> Result<(), String> {
    check_file(path, false)
}

pub(crate) fn check_private_file(path: &Path) -> Result<(), String> {
    check_file(path, true)
}

fn cache_filesystem_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("NTFS") || name.eq_ignore_ascii_case("ReFS")
}

#[cfg(test)]
#[test]
fn incremental_stamp_filesystem_names_are_allowlisted() {
    for name in ["NTFS", "ReFS", "ntfs"] {
        assert!(cache_filesystem_name(name));
    }
    for name in ["FAT", "FAT32", "exFAT", "SMB", "", "Unknown"] {
        assert!(!cache_filesystem_name(name));
    }
}

pub(super) fn supports_incremental_stamp(file: &File) -> bool {
    let mut path = [0u16; 4096];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            0,
        )
    } as usize;
    if len == 0 || len >= path.len() {
        return false;
    }
    let path = std::ffi::OsString::from_wide(&path[..len]);
    let Some(Component::Prefix(prefix)) = Path::new(&path).components().next() else {
        return false;
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return false,
    };
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    if unsafe { GetDriveTypeW(drive.as_ptr()) } != 3 {
        return false;
    }
    let mut name = [0u16; 32];
    if unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    } == 0
    {
        return false;
    }
    name.iter().position(|&c| c == 0).is_some_and(|end| {
        String::from_utf16(&name[..end]).is_ok_and(|name| cache_filesystem_name(&name))
    })
}

pub(super) fn file_info(
    file: &File,
) -> io::Result<(FILE_ID_INFO, FILE_BASIC_INFO, FILE_STANDARD_INFO)> {
    let mut id = FILE_ID_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    for (class, pointer, size) in [
        (
            FileIdInfo,
            (&mut id as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>(),
        ),
        (
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>(),
        ),
        (
            FileStandardInfo,
            (&mut standard as *mut FILE_STANDARD_INFO).cast(),
            size_of::<FILE_STANDARD_INFO>(),
        ),
    ] {
        if unsafe {
            GetFileInformationByHandleEx(file.as_raw_handle(), class, pointer, size as u32)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    if id.FileId.Identifier == [0; 16] {
        return Err(io::Error::other(
            "Filesystem did not provide a usable file ID",
        ));
    }
    Ok((id, basic, standard))
}

fn private_descriptor(directory: bool) -> io::Result<LocalAllocation> {
    let sid = current_user_sid_string()?;
    let flags = if directory { "OICI" } else { "" };
    let text: Vec<u16> =
        format!("D:P(A;{flags};FA;;;SY)(A;{flags};FA;;;BA)(A;{flags};FA;;;{sid})\0")
            .encode_utf16()
            .collect();
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalAllocation(descriptor))
}

fn new_path(path: &Path) -> io::Result<Vec<u16>> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("Invalid Windows filename"))?;
    super::validate_component(name).map_err(io::Error::other)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing directory"))?;
    check_trusted_directory_tree(parent).map_err(io::Error::other)?;
    let path = parent.canonicalize()?.join(name);
    Ok(path.as_os_str().encode_wide().chain([0]).collect())
}

fn security_attributes(descriptor: &LocalAllocation) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    }
}

pub(super) fn create_private_dir(path: &Path) -> io::Result<()> {
    let name = new_path(path)?;
    let descriptor = private_descriptor(true)?;
    let attrs = security_attributes(&descriptor);
    if unsafe { CreateDirectoryW(name.as_ptr(), &attrs) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn create_private_file(path: &Path) -> io::Result<File> {
    let name = new_path(path)?;
    let descriptor = private_descriptor(false)?;
    let attrs = security_attributes(&descriptor);
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attrs,
            CREATE_NEW,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

pub(super) fn private_temp_root() -> io::Result<PathBuf> {
    let parent = std::env::temp_dir();
    check_trusted_directory_tree(&parent).map_err(io::Error::other)?;
    let path = parent.join(".beamforge-private");
    match create_private_dir(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    check_private_temp_directory(&path)?;
    Ok(path)
}

pub(crate) fn check_private_temp_directory(path: &Path) -> io::Result<()> {
    let trusted = TrustedSids::load()?;
    directory_tree(path, &trusted, true).map_err(io::Error::other)?;
    let file = security_handle(path, true, 0)?;
    check_acl(&file, &trusted, READ | WRITE, false, true)
}
