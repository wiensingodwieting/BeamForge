//! Linux same-user single-instance guard. No lockfiles or stale PID cleanup.
use std::{
    io,
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener},
    },
};

fn bind(name: &str) -> io::Result<UnixListener> {
    UnixListener::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)
}

pub(crate) fn acquire() -> io::Result<UnixListener> {
    // SAFETY: geteuid has no pointer arguments or caller preconditions.
    let uid = unsafe { libc::geteuid() };
    bind(&format!("beamforge-instance-v1-uid-{uid}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_instance_is_refused_and_drop_releases_guard() {
        let name = format!("beamforge-instance-test-{}", std::process::id());
        let first = bind(&name).unwrap();
        assert_eq!(bind(&name).unwrap_err().kind(), io::ErrorKind::AddrInUse);
        drop(first);
        assert!(bind(&name).is_ok());
    }
}
