/// Longest line from the Host.
const MAX: usize = 1 << 20;

/// Cuts what arrives into lines. A line over 1 MB is thrown away up to its end.
#[derive(Default)]
pub struct Lines {
    start: Vec<u8>,
    skipping: bool,
}

impl Lines {
    /// `line` gets every complete line, or `None` for one that was too long.
    pub fn take(&mut self, mut bytes: &[u8], mut line: impl FnMut(Option<&[u8]>)) {
        while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
            self.add(&bytes[..end]);
            bytes = &bytes[end + 1..];
            if std::mem::take(&mut self.skipping) {
                line(None);
            } else if !self.start.is_empty() {
                line(Some(&self.start));
            }
            self.start.clear();
        }
        self.add(bytes);
    }

    fn add(&mut self, bytes: &[u8]) {
        if self.skipping || self.start.len() + bytes.len() > MAX {
            self.skipping = true;
            self.start = Vec::new();
        } else {
            self.start.extend_from_slice(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_is_too_long_is_left_out_and_the_next_one_counts() {
        let mut all = b"one\n\ntw".to_vec();
        all.extend(b"o\n");
        all.extend(vec![b'x'; MAX]);
        all.extend(b"\n");
        all.extend(vec![b'y'; MAX + 1]);
        all.extend(b"\nend\nrest");
        for piece in [7000, all.len()] {
            let (mut lines, mut got) = (Lines::default(), Vec::new());
            for bytes in all.chunks(piece) {
                lines.take(bytes, |l| got.push(l.map_or("too long".into(), |l| format!("{}:{}", l.len(), l[0] as char))));
            }
            assert_eq!(got, ["3:o", "3:t", &format!("{MAX}:x"), "too long", "3:e"]);
        }
    }
}
