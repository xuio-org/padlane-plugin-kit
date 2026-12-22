//! What the operating system knows about this process: threads, sockets, memory, CPU time.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Makes sure that plugins in this process don't talk to a running Padlane Host: unless
/// `PADLANE_PLUGINS_SOCK` is set already, it gets a path that doesn't exist. Only the first call does something.
///
/// [`crate::Host::load`] and [`crate::Host::inside`] call it.
pub fn stay_alone() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("PADLANE_PLUGINS_SOCK").is_none() {
            std::env::set_var("PADLANE_PLUGINS_SOCK", temp("none.sock"));
        }
    });
}

/// A path in the temp folder that nobody else has: not even another test in this process.
pub fn temp(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!("plugin-test-{}-{}-{name}", std::process::id(), NEXT.fetch_add(1, Relaxed)))
}

/// Number of threads of this process.
pub fn threads() -> usize {
    // SAFETY: the buffer is a plain struct of exactly the size that is passed.
    unsafe {
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let size = std::mem::size_of_val(&info) as i32;
        let got = libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, &mut info as *mut _ as *mut _, size);
        if got == size { info.pti_threadnum as usize } else { 0 }
    }
}

/// (all open files, sockets among them) of this process.
pub fn files() -> (usize, usize) {
    let (mut open, mut sockets) = (0, 0);
    for fd in 0..4096 {
        // SAFETY: fstat only writes the struct, and an unused number is just an error.
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(fd, &mut st) == 0 {
                open += 1;
                sockets += (st.st_mode & libc::S_IFMT == libc::S_IFSOCK) as usize;
            }
        }
    }
    (open, sockets)
}

/// (memory in bytes as Activity Monitor shows it, CPU seconds used so far) of this process.
pub fn usage() -> (u64, f64) {
    // SAFETY: the flavour V2 fills exactly this struct.
    unsafe {
        let mut u: libc::rusage_info_v2 = std::mem::zeroed();
        libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, &mut u as *mut _ as *mut _);
        (u.ri_phys_footprint, (u.ri_user_time + u.ri_system_time) as f64 * tick_seconds())
    }
}

/// CPU seconds that the calling thread has used so far.
pub fn thread_cpu() -> f64 {
    // SAFETY: clock_gettime only writes the struct.
    unsafe {
        let mut t: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t);
        t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9
    }
}

/// Seconds per tick of the mach clock.
#[allow(deprecated)]
fn tick_seconds() -> f64 {
    // SAFETY: only writes the struct.
    unsafe {
        let mut t: libc::mach_timebase_info = std::mem::zeroed();
        libc::mach_timebase_info(&mut t);
        t.numer as f64 / t.denom.max(1) as f64 * 1e-9
    }
}

/// Gives the calling thread the priority of an audio thread. False if the system refuses.
#[allow(deprecated)]
pub fn become_audio_thread(period_seconds: f64) -> bool {
    let ticks = |s: f64| (s / tick_seconds()) as u32;
    let mut policy = libc::thread_time_constraint_policy {
        period: ticks(period_seconds),
        computation: ticks((period_seconds * 0.5).min(0.05)),
        constraint: ticks(period_seconds.min(0.1)),
        preemptible: 1,
    };
    // SAFETY: the policy struct and its length belong together.
    unsafe {
        let me = libc::pthread_mach_thread_np(libc::pthread_self());
        let len = libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT;
        libc::thread_policy_set(me, libc::THREAD_TIME_CONSTRAINT_POLICY as _, &mut policy as *mut _ as *mut _, len) == 0
    }
}

/// Number of threads, after waiting up to a second for it to fall to `at_most`.
pub fn threads_settled(at_most: usize) -> usize {
    // Threads that are just ending may need a moment.
    let start = Instant::now();
    loop {
        let n = threads();
        if n <= at_most || start.elapsed() > Duration::from_secs(1) {
            return n;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: *const std::ffi::c_void;
    fn CFRunLoopRunInMode(mode: *const std::ffi::c_void, seconds: f64, return_after_source: u8) -> i32;
}

/// Lets the main thread do what plugins have put into its queue, as a DAW does all the time.
/// Only works when called on the main thread.
pub fn run_main_queue(time: std::time::Duration) {
    let end = std::time::Instant::now() + time;
    while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
        // SAFETY: runs the run loop of the calling thread for a short time.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, left.as_secs_f64(), 0) };
        // It comes back at once when it has nothing to wait for.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}
