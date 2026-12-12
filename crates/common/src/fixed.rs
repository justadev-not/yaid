//! Small fixed-capacity helpers; no allocator, raw pointers or hidden growth.
use core::fmt;

/// Formatting buffer that truncates at UTF-8 character boundaries. A full
/// buffer is a normal condition; later writes are ignored after truncation.
pub struct TextBuffer<const N: usize> {
    bytes: [u8; N],
    len: usize,
    truncated: bool,
}
impl<const N: usize> TextBuffer<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
            truncated: false,
        }
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
    pub fn truncated(&self) -> bool {
        self.truncated
    }
}
impl<const N: usize> Default for TextBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}
impl<const N: usize> fmt::Write for TextBuffer<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.truncated {
            return Ok(());
        }
        let mut count = text.len().min(N - self.len);
        while !text.is_char_boundary(count) {
            count -= 1;
        }
        self.bytes[self.len..self.len + count].copy_from_slice(&text.as_bytes()[..count]);
        self.len += count;
        self.truncated = count != text.len();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::fmt::Write;
    #[test]
    fn text_truncates_on_character_boundary() {
        let mut buffer = TextBuffer::<4>::new();
        assert!(write!(buffer, "abcé").is_ok());
        assert!(buffer.truncated());
        assert_eq!(buffer.as_bytes(), b"abc");
        assert!(write!(buffer, "d").is_ok());
        assert_eq!(buffer.as_bytes(), b"abc");
    }
}
