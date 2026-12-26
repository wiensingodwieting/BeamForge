use std::{
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_ALREADY_EXISTS},
    System::Threading::CreateMutexW,
};

fn acquire_named(name: &str) -> io::Result<OwnedHandle> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    let error = unsafe { GetLastError() };
    if handle.is_null() {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if error == ERROR_ALREADY_EXISTS {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "Another BeamForge instance is active",
        ));
    }
    Ok(handle)
}

pub(crate) fn acquire() -> io::Result<OwnedHandle> {
    let sid = super::files::current_user_sid_string()?;
    acquire_named(&format!("Global\\BeamForge.instance-v1-{sid}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_instance_is_refused_and_drop_releases_guard() {
        let name = format!("Local\\BeamForge.instance-test-{}", std::process::id());
        let first = acquire_named(&name).unwrap();
        assert_eq!(
            acquire_named(&name).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        drop(first);
        assert!(acquire_named(&name).is_ok());
    }
}
