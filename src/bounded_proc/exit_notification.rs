//! Exit readiness is advisory: the owning `Child` still checks status and
//! reaps. Older kernels, descriptor pressure or a restricted syscall policy
//! fall back to the original portable polling loop.
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::Child;
use std::time::Duration;

/// Open a notification handle before reaping the child. A pidfd cannot
/// become readable because a different process later reused the PID.
pub(super) fn open(child: &Child) -> Option<OwnedFd> {
    let pid = libc::pid_t::try_from(child.id()).ok()?;
    // SAFETY: pidfd_open takes an integer PID and zero flags, no pointers.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
    let fd = i32::try_from(raw).ok()?;
    if fd < 0_i32 {
        return None;
    }
    // SAFETY: the successful syscall returns a new descriptor owned solely
    // by this function. OwnedFd closes it on every exit path.
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Return to the caller on readiness, deadline or signal. The caller
/// checks the original monotonic deadline rather than restarting a timeout.
pub(super) fn ready(fd: &OwnedFd, remaining: Duration) -> Option<bool> {
    let mut event = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = remaining.as_nanos().div_ceil(1_000_000);
    let timeout = i32::try_from(millis).unwrap_or(i32::MAX);
    // SAFETY: event is a writable single pollfd and fd stays open throughout.
    let result = unsafe { libc::poll(&raw mut event, 1, timeout) };
    match result {
        0 => Some(false),
        1 if event.revents & libc::POLLIN != 0 => Some(true),
        -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {
            Some(false)
        }
        _ => None,
    }
}
