//! On Windows, `mysqldump` writes its output as text: the system puts a `\r`
//! before every `\n`. In the body of a routine that would change what it says,
//! so this takes them out again.

use std::io::{self, Read};

pub struct LineEnds<R> {
    from: R,
    /// Whether they are added, once the first line has shown it.
    is_added: Option<bool>,
    /// What was read and has to wait for the byte after it.
    held: Vec<u8>,
    ready: Vec<u8>,
    given: usize,
}

impl<R: Read> LineEnds<R> {
    pub fn new(from: R) -> Self {
        Self {
            from,
            is_added: None,
            held: Vec::new(),
            ready: Vec::new(),
            given: 0,
        }
    }

    fn sort(&mut self, is_end: bool) {
        self.ready.clear();
        self.given = 0;
        if self.is_added.is_none() {
            let end = self.held.iter().position(|byte| *byte == b'\n');
            match end {
                Some(end) => self.is_added = Some(end > 0 && self.held[end - 1] == b'\r'),
                None if is_end => self.is_added = Some(false),
                None => return,
            }
        }
        if self.is_added != Some(true) {
            std::mem::swap(&mut self.ready, &mut self.held);
            return;
        }
        let waits = !is_end && self.held.last() == Some(&b'\r');
        let end = self.held.len() - usize::from(waits);
        for (ix, byte) in self.held[..end].iter().enumerate() {
            if *byte != b'\r' || self.held.get(ix + 1) != Some(&b'\n') {
                self.ready.push(*byte);
            }
        }
        self.held.drain(..end);
    }
}

impl<R: Read> Read for LineEnds<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.given == self.ready.len() {
            let start = self.held.len();
            self.held.resize(start + 64 * 1024, 0);
            let read = self.from.read(&mut self.held[start..]);
            self.held.truncate(start + *read.as_ref().unwrap_or(&0));
            let is_end = read? == 0;
            self.sort(is_end);
            if is_end && self.ready.is_empty() {
                return Ok(0);
            }
        }
        let count = out.len().min(self.ready.len() - self.given);
        out[..count].copy_from_slice(&self.ready[self.given..][..count]);
        self.given += count;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hands out so many bytes at a time.
    struct Slow<'a>(&'a [u8], usize);

    impl Read for Slow<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let count = self.1.min(self.0.len()).min(out.len());
            out[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    #[test]
    fn takes_out_what_was_added() {
        for text in ["-- x\na\r\nb\rc\n\r", "-- x\n", "", "no end", "\n\r\n"] {
            let written = text.replace('\n', "\r\n");
            for size in [1, 2, 3, 100] {
                let mut read = String::new();
                let mut from = LineEnds::new(Slow(written.as_bytes(), size));
                from.read_to_string(&mut read).unwrap();
                assert_eq!(read, text, "{size}");
            }
        }
    }

    #[test]
    fn leaves_others_alone() {
        let text = "-- x\na\r\nb\r\n";
        let mut read = String::new();
        let mut from = LineEnds::new(Slow(text.as_bytes(), 3));
        from.read_to_string(&mut read).unwrap();
        assert_eq!(read, text);
    }
}
