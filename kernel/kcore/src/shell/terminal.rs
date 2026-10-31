//! A terminal, for what editors and shells draw to be checked against what a person would see.
//! Only as much of one as they use, and anything else is a failure rather than ignored.

use super::Output;
use std::vec::Vec;

pub struct Screen {
    /// Lines ended by a newline.
    finished: Vec<Vec<u8>>,
    cells: Vec<u8>,
    column: usize,
    pub bells: usize,
    pending: Vec<u8>,
}

impl Screen {
    pub fn new() -> Self {
        Self {
            finished: Vec::new(),
            cells: Vec::new(),
            column: 0,
            bells: 0,
            pending: Vec::new(),
        }
    }

    pub fn current_line(&self) -> Vec<u8> {
        self.cells.clone()
    }

    pub fn column(&self) -> usize {
        self.column
    }

    pub fn lines(&self) -> &[Vec<u8>] {
        &self.finished
    }

    fn escape(&mut self, parameter: &[u8], last: u8) {
        let number = std::str::from_utf8(parameter).unwrap().parse::<usize>();
        match last {
            b'K' => {
                assert!(parameter.is_empty(), "only to the end of the line is used");
                self.cells.truncate(self.column);
            }
            b'J' => {
                assert_eq!(parameter, b"2");
                self.cells.clear();
                self.finished.clear();
            }
            b'H' => {
                assert!(parameter.is_empty());
                self.column = 0;
            }
            b'C' => {
                let count = number.unwrap();
                assert!(count > 0, "a terminal takes zero for one");
                self.column += count;
                assert!(
                    self.column <= self.cells.len(),
                    "the cursor went past the end of the line"
                );
            }
            b'D' => {
                let count = number.unwrap();
                assert!(count > 0, "a terminal takes zero for one");
                self.column = self.column.checked_sub(count).expect("the cursor went off the left");
            }
            _ => panic!(
                "an escape sequence nothing here expects: {:?} {}",
                parameter, last as char
            ),
        }
    }

    fn byte(&mut self, byte: u8) {
        if !self.pending.is_empty() {
            self.pending.push(byte);
            if self.pending.len() >= 2 && byte.is_ascii_alphabetic() {
                let sequence = core::mem::take(&mut self.pending);
                assert_eq!(sequence[1], b'[');
                self.escape(&sequence[2..sequence.len() - 1], byte);
            }
            return;
        }
        match byte {
            0x1b => self.pending.push(byte),
            0x07 => self.bells += 1,
            b'\r' => self.column = 0,
            b'\n' => {
                self.finished.push(core::mem::take(&mut self.cells));
                self.column = 0;
            }
            b' '..=b'~' => {
                if self.column == self.cells.len() {
                    self.cells.push(byte);
                } else {
                    self.cells[self.column] = byte;
                }
                self.column += 1;
            }
            _ => panic!("a byte no terminal should be sent: {:#x}", byte),
        }
    }
}

impl Output for Screen {
    fn put(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.byte(byte);
        }
    }
}
