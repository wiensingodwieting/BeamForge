//! Linux process ownership. Never signal a name or a group after reaping its leader.
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};

pub(super) fn private_session(cmd: &mut Command) {
    // SAFETY: setsid and obtaining errno on failure are async-signal-safe;
    // no allocation, locks or other post-fork work in the closure.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

// Observe termination without reaping. The unreaped child pins the PID / PGID
// against reuse until the group cleanup is complete. Supervisor is its sole reaper.
fn leader_exited(child: &Child) -> io::Result<bool> {
    // SAFETY: zero is a valid initial siginfo_t; waitid fills it on success.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            // SAFETY: successful waitid initializes si_pid (zero if no event).
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub(super) fn kill_session_group(child: &Child) -> io::Result<()> {
    // Fail closed if an unexpected reaper has consumed the leader.
    leader_exited(child)?;
    let group = i32::try_from(child.id()).map_err(io::Error::other)?;
    if group <= 1 {
        return Err(io::Error::other("Invalid owned process group"));
    }
    // SAFETY: the leader is our unreaped child and created a private session
    // with PGID == PID before exec. Only its original group is signalled.
    if unsafe { libc::kill(-group, libc::SIGKILL) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(()) // original group already exited; poll will check remaining session
    } else {
        Err(error)
    }
}

fn stat_session(stat: &[u8]) -> io::Result<(u8, u32)> {
    // comm may contain spaces, parentheses and even newlines. The final ')'
    // precedes state, ppid, pgrp, session; the remaining fields are numeric.
    let end = stat
        .iter()
        .rposition(|&b| b == b')')
        .ok_or_else(|| io::Error::other("Malformed proc stat"))?;
    let mut fields = stat[end + 1..]
        .split(|b| b.is_ascii_whitespace())
        .filter(|s| !s.is_empty());
    let state = fields
        .next()
        .filter(|s| s.len() == 1)
        .ok_or_else(|| io::Error::other("Missing process state"))?[0];
    let session = fields
        .nth(2)
        .and_then(|s| std::str::from_utf8(s).ok())
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::other("Missing process session"))?;
    Ok((state, session))
}

fn live_session_members(leader: u32) -> io::Result<bool> {
    // Avoid interpreting host PIDs as local PIDs if /proc belongs to a different
    // namespace. This is not a guarantee against all container setups.
    let proc_self = std::fs::read_link("/proc/self")?;
    if proc_self.to_str().and_then(|s| s.parse::<u32>().ok()) != Some(std::process::id()) {
        return Err(io::Error::other(
            "/proc PID namespace does not match the supervisor",
        ));
    }
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == leader {
            continue;
        }
        let stat = match std::fs::read(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT) | Some(libc::ESRCH)) => {
                continue
            }
            Err(e) => return Err(e),
        };
        let (state, session) = stat_session(&stat)?;
        if session == leader && !matches!(state, b'Z' | b'X' | b'x') {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn poll_child(
    child: &mut Child,
    reported: &mut bool,
    lines: &mut Vec<String>,
) -> io::Result<Option<ExitStatus>> {
    if !leader_exited(child)? {
        return Ok(None);
    }
    if live_session_members(child.id())? {
        if !*reported {
            lines.push("--- Server leader exited; session still has live processes. Retaining ownership; Stop then Force if necessary ---".into());
            *reported = true;
        }
        return Ok(None);
    }
    child.try_wait()
}

#[cfg(test)]
#[test]
fn proc_stat_handles_spaces_and_closing_parentheses_in_comm() {
    assert_eq!(
        stat_session(b"123 (x) y\nz) S 1 123 456 0 0").unwrap(),
        (b'S', 456)
    );
    assert!(stat_session(b"123 (bad) S 1").is_err());
}
