//! What stands around `process`: panics are caught, denormal numbers are off, and debug builds stop when
//! the audio thread allocates memory.
use std::alloc::{GlobalAlloc, Layout, System};
use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// The allocator of debug builds; `export_vst3!` installs it. Inside [`audio`] any use of the heap ends the
/// program with a message, so that the mistake is found at the desk and not on stage.
pub struct AudioAlloc;

// SAFETY: every call goes on unchanged to the system's allocator (AllocDisabler does the same after its check).
unsafe impl GlobalAlloc for AudioAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        #[cfg(debug_assertions)]
        // A panic allocates its message. Without this exception a panic in `process` could never be caught.
        if !std::thread::panicking() {
            return assert_no_alloc::AllocDisabler.alloc(layout);
        }
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(debug_assertions)]
        if !std::thread::panicking() {
            return assert_no_alloc::AllocDisabler.dealloc(ptr, layout);
        }
        System.dealloc(ptr, layout)
    }
}

/// Runs a piece of audio work. `Err` carries the text of a panic.
pub fn audio<R>(work: impl FnOnce() -> R) -> Result<R, String> {
    let _denormals = NoDenormals::new();
    catch_unwind(AssertUnwindSafe(|| assert_no_alloc::assert_no_alloc(work))).map_err(|p| panic_text(&*p))
}

/// Runs a function that is called from C++. A panic must not get there: it becomes `default`.
pub fn ffi<R>(default: R, f: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(default)
}

/// The text of a caught panic.
pub fn panic_text(p: &(dyn Any + Send)) -> String {
    let text = p.downcast_ref::<&str>().map(|s| s.to_string());
    text.or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown panic".into())
}

/// Very small numbers count as 0 while this lives. Calculating with them can take a hundred times longer,
/// and they appear in every filter and reverb that fades out.
struct NoDenormals(u64);

#[cfg(target_arch = "aarch64")]
impl NoDenormals {
    fn new() -> Self {
        let old: u64;
        // SAFETY: reads and writes this thread's floating point control register; bit 24 is flush-to-zero.
        unsafe {
            std::arch::asm!("mrs {}, fpcr", out(reg) old);
            std::arch::asm!("msr fpcr, {}", in(reg) old | 1 << 24);
        }
        NoDenormals(old)
    }
}
#[cfg(target_arch = "aarch64")]
impl Drop for NoDenormals {
    fn drop(&mut self) {
        // SAFETY: puts back what `new` found.
        unsafe { std::arch::asm!("msr fpcr, {}", in(reg) self.0) };
    }
}

#[cfg(target_arch = "x86_64")]
impl NoDenormals {
    fn new() -> Self {
        let mut old = 0u32;
        // SAFETY: reads and writes this thread's MXCSR; bits 15 and 6 are flush-to-zero and denormals-are-zero.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut old);
            std::arch::asm!("ldmxcsr [{}]", in(reg) &(old | 1 << 15 | 1 << 6));
        }
        NoDenormals(old as u64)
    }
}
#[cfg(target_arch = "x86_64")]
impl Drop for NoDenormals {
    fn drop(&mut self) {
        // SAFETY: puts back what `new` found.
        unsafe { std::arch::asm!("ldmxcsr [{}]", in(reg) &(self.0 as u32)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    #[test]
    fn a_panic_becomes_a_text() {
        assert_eq!(audio(|| 5), Ok(5));
        let n = black_box(3);
        assert_eq!(audio(|| if n == 3 { panic!("bad step {n}") }), Err("bad step 3".into()));
        assert_eq!(audio(|| if n == 3 { panic!("plain") }), Err("plain".into()));
        assert_eq!(ffi(7, || panic!("x")), 7);
        drop(vec![n]); // the ban ended with the panic
    }

    #[test]
    fn denormals_are_off_inside_only() {
        let tiny = || black_box(f32::MIN_POSITIVE) * black_box(0.5);
        assert!(tiny() > 0.0);
        assert_eq!(audio(tiny), Ok(0.0));
        assert!(tiny() > 0.0);
    }

    /// The program ends at an allocation, so the test runs itself once more as a child.
    #[test]
    #[cfg(debug_assertions)]
    fn an_allocation_ends_a_debug_build() {
        const CHILD: &str = "PADLANE_TEST_ALLOC_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let _ = audio(|| black_box(vec![1u8; 100]).len());
            return; // not reached
        }
        let name = "guard::tests::an_allocation_ends_a_debug_build";
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args([name, "--exact"]).env(CHILD, "1").output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("memory allocation of 100 bytes failed"));
    }
}
