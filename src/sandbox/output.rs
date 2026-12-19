//! Keep the beginning and the final diagnostic of a long shell log.
//! Binary and helper protocols retain their original prefix-only limits.
use std::collections::VecDeque;

pub(crate) const SHELL_STDOUT: usize = 32 * 1024;
pub(crate) const SHELL_STDERR: usize = 16 * 1024;

pub(crate) struct CapturedStream {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    cap: usize,
    tail_cap: usize,
    total: usize,
}

impl CapturedStream {
    pub(crate) fn new(cap: usize, keep_tail: bool) -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            cap,
            tail_cap: if keep_tail { cap / 2 } else { 0 },
            total: 0,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8], emit: Option<&dyn Fn(&str)>) {
        let fresh = &bytes[..bytes.len().min(self.cap.saturating_sub(self.total))];
        if let Some(emit) = emit
            && !fresh.is_empty()
        {
            emit(&String::from_utf8_lossy(fresh));
        }
        self.total = self.total.saturating_add(bytes.len());
        let count = bytes.len().min(self.cap - self.tail_cap - self.head.len());
        self.head.extend_from_slice(&bytes[..count]);
        if self.tail_cap > 0 {
            self.tail.extend(&bytes[count..]);
            self.tail
                .drain(..self.tail.len().saturating_sub(self.tail_cap));
        }
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        if self.tail_cap != 0 && self.total > self.cap {
            if let Err(err) = std::str::from_utf8(&self.head)
                && err.error_len().is_none()
            {
                self.head.truncate(err.valid_up_to());
            }
            while self.tail.front().is_some_and(|byte| byte & 0xc0 == 0x80) {
                self.tail.pop_front();
            }
            self.head.extend_from_slice(
                format!(
                    "\n[{} bytes omitted from command output]\n",
                    self.total - self.head.len() - self.tail.len()
                )
                .as_bytes(),
            );
        }
        self.head.extend(self.tail);
        self.head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_logs_keep_whole_codepoints_and_binary_helpers_keep_exact_prefixes() {
        let text = "aλβγδεζηθz";
        let mut output = CapturedStream::new(8, true);
        for chunk in text.as_bytes().chunks(3) {
            output.push(chunk, None);
        }
        let log = String::from_utf8(output.finish()).unwrap();
        assert_eq!(log, "aλ\n[12 bytes omitted from command output]\nθz");
        let mut bytes = CapturedStream::new(4, false);
        bytes.push(text.as_bytes(), None);
        assert_eq!(bytes.finish(), &text.as_bytes()[..4]);
    }
}
