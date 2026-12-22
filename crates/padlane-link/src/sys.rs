//! The few system calls the standard library doesn't have.
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

extern "C" {
    // In macOS since 10.12, but not in the libc crate.
    fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
}

/// Mach absolute time in nanoseconds, the clock of anchors on both sides.
pub fn now_ns() -> u64 {
    // SAFETY: takes no pointer and has no precondition.
    unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) }
}

pub fn own_uid() -> u32 {
    // SAFETY: always succeeds and touches no memory.
    unsafe { libc::getuid() }
}

/// The user at the other end.
pub fn peer_uid(s: &UnixStream) -> std::io::Result<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: the descriptor is open as long as `s` lives; both pointers go to local variables.
    if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } == 0 { Ok(uid) } else { Err(std::io::Error::last_os_error()) }
}

/// Writing to a Host that went away must be an error and not a SIGPIPE, which would end the host application.
pub fn no_sigpipe(s: &UnixStream) {
    let one: libc::c_int = 1;
    // SAFETY: the pointer goes to a local c_int and the length is its size.
    unsafe {
        libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NOSIGPIPE, (&one as *const libc::c_int).cast(), size_of::<libc::c_int>() as libc::socklen_t);
    }
}

/// Waits until `wake` can be read, `socket` can be read (or written, if `write`), or the time is over.
pub fn wait(wake: RawFd, socket: Option<RawFd>, write: bool, time: Duration) {
    let events = libc::POLLIN | if write { libc::POLLOUT } else { 0 };
    let mut fds = [libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: socket.unwrap_or(-1), events, revents: 0 }];
    // Rounded up, so that a deadline is over when we come back.
    let ms = time.as_micros().div_ceil(1000).min(60_000) as libc::c_int;
    // SAFETY: the pointer and the count describe the array above; negative descriptors are ignored.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
}
