#[cfg(target_os = "macos")]
use crate::macos as platform;

pub fn copy_to_clipboard(data: &str) {
    platform::copy_to_clipboard(data)
}
