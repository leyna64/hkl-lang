//! Converts between the compiler's byte offsets and the editor's positions
//! (line, UTF-16 column).

pub struct LineIndex {
    /// Byte offset of the start of every line.
    starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(text: &str) -> LineIndex {
        let mut starts = vec![0];
        starts.extend(text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
        LineIndex { starts }
    }

    /// The position of a byte offset. Offsets past the end or inside a character are
    /// moved back to the nearest valid place.
    pub fn position(&self, text: &str, offset: usize) -> (u32, u32) {
        let mut offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        let line = self.starts.partition_point(|start| *start <= offset) - 1;
        let col = text[self.starts[line]..offset].encode_utf16().count();
        (line as u32, col as u32)
    }

    /// The byte offset of a position. A column past the end of the line gives the end
    /// of the line; a line past the end of the text gives the end of the text.
    pub fn offset(&self, text: &str, line: u32, character: u32) -> usize {
        let Some(&start) = self.starts.get(line as usize) else {
            return text.len();
        };
        let mut units = 0;
        for (i, c) in text[start..].char_indices() {
            if units >= character as usize || c == '\n' || c == '\r' {
                return start + i;
            }
            units += c.len_utf16();
        }
        text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_ascii_and_wide_characters() {
        let text = "int a;\n// 😀 x\r\nlast";
        let index = LineIndex::new(text);
        assert_eq!(index.position(text, 0), (0, 0));
        assert_eq!(index.position(text, 4), (0, 4));
        let x = text.find('x').unwrap();
        // `// ` is 3 units, the emoji is 2, then a space.
        assert_eq!(index.position(text, x), (1, 6));
        assert_eq!(index.offset(text, 1, 6), x);
        assert_eq!(index.position(text, text.len()), (2, 4));
        assert_eq!(index.offset(text, 2, 99), text.len());
        assert_eq!(index.offset(text, 9, 0), text.len());
        // Past the end of a line stops before the line break.
        assert_eq!(index.offset(text, 0, 99), 6);
        assert_eq!(index.offset(text, 1, 99), text.find('\r').unwrap());
    }
}
