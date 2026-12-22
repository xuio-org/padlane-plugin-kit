//! Text to and from the fixed buffers of VST3.
use std::ffi::c_char;

pub fn copy_cstring(src: &str, dst: &mut [c_char]) {
    let n = src.len().min(dst.len().saturating_sub(1));
    for (d, s) in dst.iter_mut().zip(src.as_bytes()[..n].iter()) {
        *d = *s as c_char;
    }
    if !dst.is_empty() {
        dst[n] = 0;
    }
}

pub fn copy_wstring(src: &str, dst: &mut [u16]) {
    let mut n = 0;
    for (d, s) in dst.iter_mut().zip(src.encode_utf16()) {
        *d = s;
        n += 1;
    }
    let n = n.min(dst.len().saturating_sub(1));
    if !dst.is_empty() {
        dst[n] = 0;
    }
}

pub fn wstr(buf: &[u16]) -> String {
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_and_ends_with_zero() {
        let mut c = [1 as c_char; 4];
        copy_cstring("abcdef", &mut c);
        assert_eq!(c, [b'a' as c_char, b'b' as c_char, b'c' as c_char, 0]);
        let mut w = [1u16; 4];
        copy_wstring("Bass", &mut w);
        assert_eq!(wstr(&w), "Bas");
    }
}
