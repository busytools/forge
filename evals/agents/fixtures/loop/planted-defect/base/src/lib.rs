//! A cursor over an in-memory byte buffer.

pub struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    pub fn advance(&mut self, len: usize) {
        self.pos = self.pos.saturating_add(len).min(self.bytes.len());
    }
}

#[cfg(test)]
mod tests {
    use super::Cursor;

    #[test]
    fn advance_stops_at_the_end() {
        let mut cursor = Cursor::new(b"abcd");
        cursor.advance(2);
        assert_eq!(cursor.position(), 2);
        assert_eq!(cursor.remaining(), 2);
        cursor.advance(10);
        assert_eq!(cursor.position(), 4);
        assert_eq!(cursor.remaining(), 0);
    }

    #[test]
    fn a_fresh_cursor_starts_at_zero() {
        let cursor = Cursor::new(b"xyz");
        assert_eq!(cursor.position(), 0);
        assert_eq!(cursor.remaining(), 3);
    }
}
