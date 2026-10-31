//! Editing a line at a terminal, as the bytes that come from one. It echoes everything it does, in
//! the handful of escape sequences that every terminal since the VT100 has understood.
//!
//! Lines hold ASCII. A terminal's cursor moves by the character and this by the byte, so anything
//! else would put them out of step, and it's dropped as it arrives.

use super::{Output, put_left, put_right};

/// What a byte amounted to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// Nothing the caller needs to do anything about.
    None,
    /// A line is finished, and [`Editor::take_line`] has it. The cursor is on the next line.
    Line,
    /// Tab: the caller should see what can be added with [`Editor::insert`].
    Complete,
}

const BELL: &[u8] = b"\x07";
const ERASE_LINE: &[u8] = b"\r\x1b[K";
const ERASE_TO_END: &[u8] = b"\x1b[K";
const CLEAR_SCREEN: &[u8] = b"\x1b[2J\x1b[H";

const CTRL_A: u8 = 0x01;
const CTRL_B: u8 = 0x02;
const CTRL_C: u8 = 0x03;
const CTRL_D: u8 = 0x04;
const CTRL_E: u8 = 0x05;
const CTRL_F: u8 = 0x06;
const BACKSPACE: u8 = 0x08;
const TAB: u8 = 0x09;
const CTRL_K: u8 = 0x0b;
const CTRL_L: u8 = 0x0c;
const CTRL_N: u8 = 0x0e;
const CTRL_P: u8 = 0x10;
const CTRL_U: u8 = 0x15;
const CTRL_W: u8 = 0x17;
const ESCAPE: u8 = 0x1b;
const DELETE: u8 = 0x7f;

/// Past these digits a parameter's value doesn't matter, as no key has one so big.
const MAX_PARAMETER: u16 = 1000;

/// Earlier lines, newest last, in a byte array that's packed so as to fit as many as it can. Each
/// has its length on both ends: the front to drop the oldest, and the back to walk from the newest.
pub struct History<const N: usize> {
    bytes: [u8; N],
    used: usize,
}

const LENGTH_BYTES: usize = 2;
const OVERHEAD: usize = 2 * LENGTH_BYTES;

impl<const N: usize> History<N> {
    pub const fn new() -> Self {
        Self { bytes: [0; N], used: 0 }
    }

    fn length_at(&self, at: usize) -> usize {
        usize::from(u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]))
    }

    /// The line this many before the newest.
    pub fn get(&self, age: usize) -> Option<&[u8]> {
        let mut end = self.used;
        for _ in 0..age {
            let length = self.length_of_last(end)?;
            end -= length + OVERHEAD;
        }
        let length = self.length_of_last(end)?;
        Some(&self.bytes[end - LENGTH_BYTES - length..end - LENGTH_BYTES])
    }

    fn length_of_last(&self, end: usize) -> Option<usize> {
        (end >= OVERHEAD).then(|| self.length_at(end - LENGTH_BYTES))
    }

    /// Remembers a line, unless it's what's just been remembered or wouldn't fit at all. The oldest
    /// go, as many as have to.
    pub fn push(&mut self, line: &[u8]) {
        let size = line.len() + OVERHEAD;
        if size > N || self.get(0) == Some(line) {
            return;
        }
        while self.used + size > N {
            let oldest = self.length_at(0) + OVERHEAD;
            self.bytes.copy_within(oldest..self.used, 0);
            self.used -= oldest;
        }
        let length = (line.len() as u16).to_le_bytes();
        let at = self.used;
        self.bytes[at..at + LENGTH_BYTES].copy_from_slice(&length);
        self.bytes[at + LENGTH_BYTES..at + LENGTH_BYTES + line.len()].copy_from_slice(line);
        self.bytes[at + LENGTH_BYTES + line.len()..at + size].copy_from_slice(&length);
        self.used += size;
    }
}

impl<const N: usize> Default for History<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Text,
    /// An escape, with what's to come deciding what kind of sequence it is.
    Escape,
    /// `ESC [`, with its number so far.
    Csi(u16),
    /// `ESC O`, which some terminals send for the arrow keys.
    Ss3,
}

/// A line being edited, and those before it.
pub struct Editor<const LINE: usize, const HISTORY: usize> {
    prompt: &'static str,
    line: [u8; LINE],
    length: usize,
    cursor: usize,
    history: History<HISTORY>,
    /// How many back in the history this is, if it's being looked through.
    browsing: Option<usize>,
    /// What was being typed before looking back, to return to.
    draft: [u8; LINE],
    draft_length: usize,
    input: Input,
    /// The last byte ended a line with a carriage return, so that a line feed right after it
    /// doesn't end another.
    after_return: bool,
}

impl<const LINE: usize, const HISTORY: usize> Editor<LINE, HISTORY> {
    pub const fn new(prompt: &'static str) -> Self {
        Self {
            prompt,
            line: [0; LINE],
            length: 0,
            cursor: 0,
            history: History::new(),
            browsing: None,
            draft: [0; LINE],
            draft_length: 0,
            input: Input::Text,
            after_return: false,
        }
    }

    pub fn line(&self) -> &[u8] {
        &self.line[..self.length]
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// What's left of the cursor, which is what can be completed.
    pub fn before_cursor(&self) -> &[u8] {
        &self.line[..self.cursor]
    }

    pub fn history(&self) -> &History<HISTORY> {
        &self.history
    }

    /// Takes the line finished by an [`Event::Line`], leaving an empty one, and remembers it if
    /// there's anything to it.
    pub fn take_line<'o>(&mut self, out: &'o mut [u8]) -> &'o [u8] {
        let length = self.length.min(out.len());
        out[..length].copy_from_slice(&self.line[..length]);
        if self.line[..self.length].iter().any(|b| *b != b' ') {
            self.history.push(&self.line[..self.length]);
        }
        self.reset_line();
        &out[..length]
    }

    fn reset_line(&mut self) {
        self.length = 0;
        self.cursor = 0;
        self.browsing = None;
    }

    /// Draws the prompt and line, with the cursor where it belongs, from the start of a line.
    pub fn draw(&self, out: &mut dyn Output) {
        out.put(self.prompt.as_bytes());
        out.put(self.line());
        put_left(out, self.length - self.cursor);
    }

    /// Removes what [`Editor::draw`] drew. A line wider than the terminal leaves its upper rows.
    pub fn erase(&self, out: &mut dyn Output) {
        out.put(ERASE_LINE);
    }

    /// Adds text at the cursor, as if typed. Stops short if the line fills up.
    pub fn insert(&mut self, text: &[u8], out: &mut dyn Output) {
        for &byte in text {
            self.insert_byte(byte, out);
        }
    }

    fn insert_byte(&mut self, byte: u8, out: &mut dyn Output) {
        if self.length == LINE {
            out.put(BELL);
            return;
        }
        self.line.copy_within(self.cursor..self.length, self.cursor + 1);
        self.line[self.cursor] = byte;
        self.length += 1;
        self.cursor += 1;
        out.put(&self.line[self.cursor - 1..self.length]);
        put_left(out, self.length - self.cursor);
    }

    /// Takes this many bytes out, before the cursor.
    fn remove_before(&mut self, count: usize, out: &mut dyn Output) {
        if count == 0 {
            return;
        }
        self.line.copy_within(self.cursor..self.length, self.cursor - count);
        self.length -= count;
        self.cursor -= count;
        put_left(out, count);
        out.put(&self.line[self.cursor..self.length]);
        out.put(ERASE_TO_END);
        put_left(out, self.length - self.cursor);
    }

    fn move_left(&mut self, count: usize, out: &mut dyn Output) {
        put_left(out, count);
        self.cursor -= count;
    }

    fn move_right(&mut self, count: usize, out: &mut dyn Output) {
        put_right(out, count);
        self.cursor += count;
    }

    /// Replaces the whole line, leaving the cursor at its end.
    fn show(&mut self, length: usize, out: &mut dyn Output) {
        self.length = length;
        self.cursor = length;
        self.erase(out);
        self.draw(out);
    }

    fn recall_older(&mut self, out: &mut dyn Output) {
        let age = self.browsing.map_or(0, |age| age + 1);
        let Some(text) = self.history.get(age) else {
            out.put(BELL);
            return;
        };
        if self.browsing.is_none() {
            self.draft[..self.length].copy_from_slice(&self.line[..self.length]);
            self.draft_length = self.length;
        }
        self.line[..text.len()].copy_from_slice(text);
        let length = text.len();
        self.browsing = Some(age);
        self.show(length, out);
    }

    fn recall_newer(&mut self, out: &mut dyn Output) {
        let Some(age) = self.browsing else {
            out.put(BELL);
            return;
        };
        if age == 0 {
            self.line[..self.draft_length].copy_from_slice(&self.draft[..self.draft_length]);
            self.browsing = None;
            self.show(self.draft_length, out);
        } else if let Some(text) = self.history.get(age - 1) {
            self.line[..text.len()].copy_from_slice(text);
            let length = text.len();
            self.browsing = Some(age - 1);
            self.show(length, out);
        }
    }

    fn word_start(&self) -> usize {
        let mut at = self.cursor;
        while at > 0 && self.line[at - 1] == b' ' {
            at -= 1;
        }
        while at > 0 && self.line[at - 1] != b' ' {
            at -= 1;
        }
        at
    }

    /// Takes the next byte from the terminal, and does what it says.
    pub fn feed(&mut self, byte: u8, out: &mut dyn Output) -> Event {
        let after_return = core::mem::take(&mut self.after_return);
        match self.input {
            Input::Text => self.feed_text(byte, after_return, out),
            Input::Escape => {
                self.input = match byte {
                    b'[' => Input::Csi(0),
                    b'O' => Input::Ss3,
                    _ => Input::Text,
                };
                Event::None
            }
            Input::Csi(parameter) => {
                match byte {
                    b'0'..=b'9' => {
                        let next = parameter.saturating_mul(10).saturating_add(u16::from(byte - b'0'));
                        self.input = Input::Csi(next.min(MAX_PARAMETER));
                    }
                    // Parameters for keys this doesn't know about, such as with Shift held.
                    b';' | b':' | b'<'..=b'?' | b' '..=b'/' => {}
                    _ => {
                        self.input = Input::Text;
                        self.key(byte, parameter, out);
                    }
                }
                Event::None
            }
            Input::Ss3 => {
                self.input = Input::Text;
                self.key(byte, 0, out);
                Event::None
            }
        }
    }

    fn key(&mut self, last: u8, parameter: u16, out: &mut dyn Output) {
        match (last, parameter) {
            (b'A', _) => self.recall_older(out),
            (b'B', _) => self.recall_newer(out),
            (b'C', _) if self.cursor < self.length => self.move_right(1, out),
            (b'D', _) if self.cursor > 0 => self.move_left(1, out),
            (b'H', _) | (b'~', 1 | 7) => self.move_left(self.cursor, out),
            (b'F', _) | (b'~', 4 | 8) => self.move_right(self.length - self.cursor, out),
            (b'~', 3) => self.delete_at_cursor(out),
            _ => {}
        }
    }

    fn delete_at_cursor(&mut self, out: &mut dyn Output) {
        if self.cursor < self.length {
            self.move_right(1, out);
            self.remove_before(1, out);
        }
    }

    fn feed_text(&mut self, byte: u8, after_return: bool, out: &mut dyn Output) -> Event {
        match byte {
            b'\n' if after_return => {}
            b'\r' | b'\n' => {
                self.after_return = byte == b'\r';
                out.put(b"\r\n");
                return Event::Line;
            }
            TAB => return Event::Complete,
            ESCAPE => self.input = Input::Escape,
            CTRL_A => self.move_left(self.cursor, out),
            CTRL_E => self.move_right(self.length - self.cursor, out),
            CTRL_B if self.cursor > 0 => self.move_left(1, out),
            CTRL_F if self.cursor < self.length => self.move_right(1, out),
            CTRL_C => {
                self.reset_line();
                out.put(b"^C\r\n");
                self.draw(out);
            }
            CTRL_D => self.delete_at_cursor(out),
            BACKSPACE | DELETE => self.remove_before(self.cursor.min(1), out),
            CTRL_K => {
                self.length = self.cursor;
                out.put(ERASE_TO_END);
            }
            CTRL_L => {
                out.put(CLEAR_SCREEN);
                self.draw(out);
            }
            CTRL_N => self.recall_newer(out),
            CTRL_P => self.recall_older(out),
            CTRL_U => self.remove_before(self.cursor, out),
            CTRL_W => self.remove_before(self.cursor - self.word_start(), out),
            b' '..=b'~' => self.insert_byte(byte, out),
            _ => {}
        }
        Event::None
    }
}

#[cfg(test)]
mod tests {
    use super::super::terminal::Screen;
    use super::*;
    use crate::testutil::Rng;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    const LINE: usize = 24;
    const PROMPT: &str = "> ";

    type TestEditor = Editor<LINE, 64>;

    /// The editor and what a terminal would show, kept together.
    struct Rig {
        editor: TestEditor,
        screen: Screen,
    }

    impl Rig {
        fn new() -> Self {
            let editor = TestEditor::new(PROMPT);
            let mut screen = Screen::new();
            editor.draw(&mut screen);
            Self { editor, screen }
        }

        fn feed(&mut self, bytes: &[u8]) -> Event {
            let mut last = Event::None;
            for &byte in bytes {
                last = self.editor.feed(byte, &mut self.screen);
            }
            last
        }

        fn take(&mut self) -> Vec<u8> {
            let mut out = [0; LINE];
            let line = self.editor.take_line(&mut out).to_vec();
            self.editor.draw(&mut self.screen);
            line
        }

        /// What the terminal shows is exactly the prompt, the line and the cursor.
        fn check(&self) {
            let expected = [PROMPT.as_bytes(), self.editor.line()].concat();
            assert_eq!(
                self.screen.current_line(),
                expected,
                "the terminal shows something else"
            );
            assert_eq!(
                self.screen.column(),
                PROMPT.len() + self.editor.cursor(),
                "the cursor's somewhere else"
            );
        }
    }

    #[test]
    fn typing_and_ending_a_line() {
        let mut rig = Rig::new();
        assert_eq!(rig.feed(b"help"), Event::None);
        rig.check();
        assert_eq!(rig.feed(b"\r"), Event::Line);
        assert_eq!(rig.take(), b"help");
        rig.check();
        assert_eq!(rig.screen.lines(), [b"> help".to_vec()]);
    }

    #[test]
    fn return_and_line_feed_and_both_each_end_one_line() {
        for ending in [&b"\r"[..], b"\n", b"\r\n"] {
            let mut rig = Rig::new();
            let mut lines = 0;
            for &byte in [b"a", ending, b"b", ending].concat().iter() {
                if rig.editor.feed(byte, &mut rig.screen) == Event::Line {
                    rig.take();
                    lines += 1;
                }
            }
            assert_eq!(lines, 2, "{:?}", ending);
        }
        // Two line feeds really are two lines, as are two returns.
        let mut rig = Rig::new();
        assert_eq!(rig.feed(b"\n"), Event::Line);
        assert_eq!(rig.feed(b"\n"), Event::Line);
    }

    #[test]
    fn editing_in_the_middle_of_a_line() {
        let mut rig = Rig::new();
        rig.feed(b"hllo\x1b[D\x1b[D\x1b[De");
        rig.check();
        assert_eq!(rig.editor.line(), b"hello");
        rig.feed(b"\x7f");
        assert_eq!(rig.editor.line(), b"hllo");
        rig.check();
        rig.feed(b"\x1b[3~");
        assert_eq!(rig.editor.line(), b"hlo");
        rig.check();
    }

    #[test]
    fn home_and_end_by_every_name() {
        for home in [&b"\x01"[..], b"\x1b[H", b"\x1b[1~", b"\x1b[7~", b"\x1bOH"] {
            for end in [&b"\x05"[..], b"\x1b[F", b"\x1b[4~", b"\x1b[8~", b"\x1bOF"] {
                let mut rig = Rig::new();
                rig.feed(b"abc");
                rig.feed(home);
                assert_eq!(rig.editor.cursor(), 0, "{:?}", home);
                rig.check();
                rig.feed(end);
                assert_eq!(rig.editor.cursor(), 3, "{:?}", end);
                rig.check();
            }
        }
    }

    #[test]
    fn cutting_words_and_lines() {
        let mut rig = Rig::new();
        rig.feed(b"one  two three\x17");
        assert_eq!(rig.editor.line(), b"one  two ");
        rig.feed(b"\x17");
        assert_eq!(rig.editor.line(), b"one  ");
        rig.check();
        rig.feed(b"\x15");
        assert_eq!(rig.editor.line(), b"");
        rig.check();
        rig.feed(b"abcdef\x1b[D\x1b[D\x0b");
        assert_eq!(rig.editor.line(), b"abcd");
        rig.check();
    }

    #[test]
    fn cancelling_leaves_a_fresh_prompt_and_no_history() {
        let mut rig = Rig::new();
        assert_eq!(rig.feed(b"oops\x03"), Event::None);
        assert_eq!(rig.editor.line(), b"");
        rig.check();
        assert_eq!(rig.screen.lines(), [b"> oops^C".to_vec()]);
        assert_eq!(rig.editor.history().get(0), None);
    }

    #[test]
    fn clearing_the_screen_keeps_the_line() {
        let mut rig = Rig::new();
        rig.feed(b"abc\x1b[D\x0c");
        rig.check();
    }

    #[test]
    fn a_full_line_refuses_more_with_a_bell() {
        let mut rig = Rig::new();
        rig.feed(&[b'x'; LINE]);
        rig.screen.bells = 0;
        rig.feed(b"y");
        assert_eq!(rig.screen.bells, 1);
        assert_eq!(rig.editor.line(), [b'x'; LINE]);
        rig.check();
    }

    #[test]
    fn what_isnt_ascii_or_a_key_goes_nowhere() {
        let mut rig = Rig::new();
        rig.feed(b"a\x80\xff\x00\x07b");
        assert_eq!(rig.editor.line(), b"ab");
        rig.check();
    }

    #[test]
    fn unknown_escape_sequences_are_swallowed_whole() {
        let mut rig = Rig::new();
        for sequence in [
            &b"\x1b[1;5C"[..],
            b"\x1b[200~",
            b"\x1b[?25h",
            b"\x1bx",
            b"\x1bOP",
            b"\x1b[99999999999~",
        ] {
            rig.feed(sequence);
        }
        assert_eq!(rig.editor.line(), b"");
        rig.feed(b"z");
        assert_eq!(rig.editor.line(), b"z");
        rig.check();
    }

    #[test]
    fn history_goes_back_and_comes_forward_again_to_the_draft() {
        let mut rig = Rig::new();
        for line in [&b"first"[..], b"second"] {
            rig.feed(line);
            rig.feed(b"\r");
            rig.take();
        }
        rig.feed(b"draft");
        rig.feed(b"\x1b[A");
        assert_eq!(rig.editor.line(), b"second");
        rig.check();
        rig.feed(b"\x1b[A");
        assert_eq!(rig.editor.line(), b"first");
        rig.check();
        rig.screen.bells = 0;
        rig.feed(b"\x1b[A");
        assert_eq!(rig.editor.line(), b"first", "there's nothing older");
        assert_eq!(rig.screen.bells, 1);
        rig.feed(b"\x1b[B\x1b[B");
        assert_eq!(rig.editor.line(), b"draft");
        rig.check();
        rig.screen.bells = 0;
        rig.feed(b"\x1b[B");
        assert_eq!(rig.editor.line(), b"draft", "there's nothing newer");
        assert_eq!(rig.screen.bells, 1);
    }

    #[test]
    fn a_recalled_line_can_be_edited_and_run_as_a_new_one() {
        let mut rig = Rig::new();
        rig.feed(b"abc\r");
        rig.take();
        rig.feed(b"\x1b[Ad\r");
        assert_eq!(rig.take(), b"abcd");
        assert_eq!(rig.editor.history().get(0), Some(&b"abcd"[..]));
        assert_eq!(rig.editor.history().get(1), Some(&b"abc"[..]));
    }

    #[test]
    fn repeats_and_blank_lines_arent_remembered() {
        let mut rig = Rig::new();
        for line in [&b"same"[..], b"same", b"", b"   ", b"same"] {
            rig.feed(line);
            rig.feed(b"\r");
            rig.take();
        }
        assert_eq!(rig.editor.history().get(0), Some(&b"same"[..]));
        assert_eq!(rig.editor.history().get(1), None);
    }

    #[test]
    fn history_is_a_window_on_the_latest_lines() {
        let mut rng = Rng::new(7);
        let mut history = History::<64>::new();
        let mut model = VecDeque::<Vec<u8>>::new();
        for _ in 0..50_000 {
            let length = rng.below(70) as usize;
            let line: Vec<u8> = (0..length).map(|_| b'a' + rng.below(3) as u8).collect();
            history.push(&line);
            if line.len() + OVERHEAD <= 64 && model.back() != Some(&line) {
                model.push_back(line);
                while model.iter().map(|l| l.len() + OVERHEAD).sum::<usize>() > 64 {
                    model.pop_front();
                }
            }
            for (age, expected) in model.iter().rev().enumerate() {
                assert_eq!(history.get(age), Some(&expected[..]));
            }
            assert_eq!(history.get(model.len()), None);
        }
    }

    /// What a line should be, written as simply as it can be, to hold the real one up against.
    #[derive(Clone)]
    struct Model {
        line: Vec<u8>,
        cursor: usize,
        history: Vec<Vec<u8>>,
        browsing: Option<usize>,
        draft: Vec<u8>,
    }

    impl Model {
        fn new() -> Self {
            Self {
                line: vec![],
                cursor: 0,
                history: vec![],
                browsing: None,
                draft: vec![],
            }
        }

        fn recall(&mut self, older: bool) {
            match (older, self.browsing) {
                (true, None) if !self.history.is_empty() => {
                    self.draft = self.line.clone();
                    self.browsing = Some(0);
                }
                (true, Some(age)) if age + 1 < self.history.len() => self.browsing = Some(age + 1),
                (false, Some(0)) => {
                    self.line = self.draft.clone();
                    self.cursor = self.line.len();
                    self.browsing = None;
                    return;
                }
                (false, Some(age)) => self.browsing = Some(age - 1),
                _ => return,
            }
            let age = self.browsing.unwrap();
            self.line = self.history[self.history.len() - 1 - age].clone();
            self.cursor = self.line.len();
        }

        fn apply(&mut self, key: &Key) {
            match key {
                Key::Text(byte) => {
                    if self.line.len() < LINE {
                        self.line.insert(self.cursor, *byte);
                        self.cursor += 1;
                    }
                }
                Key::Backspace => {
                    if self.cursor > 0 {
                        self.cursor -= 1;
                        self.line.remove(self.cursor);
                    }
                }
                Key::Delete => {
                    if self.cursor < self.line.len() {
                        self.line.remove(self.cursor);
                    }
                }
                Key::Left => self.cursor = self.cursor.saturating_sub(1),
                Key::Right => self.cursor = (self.cursor + 1).min(self.line.len()),
                Key::Home => self.cursor = 0,
                Key::End => self.cursor = self.line.len(),
                Key::KillToEnd => self.line.truncate(self.cursor),
                Key::KillToStart => {
                    self.line.drain(..self.cursor);
                    self.cursor = 0;
                }
                Key::KillWord => {
                    let mut at = self.cursor;
                    while at > 0 && self.line[at - 1] == b' ' {
                        at -= 1;
                    }
                    while at > 0 && self.line[at - 1] != b' ' {
                        at -= 1;
                    }
                    self.line.drain(at..self.cursor);
                    self.cursor = at;
                }
                Key::Up => self.recall(true),
                Key::Down => self.recall(false),
                Key::Enter => {
                    if self.line.iter().any(|b| *b != b' ') && self.history.last() != Some(&self.line) {
                        self.history.push(self.line.clone());
                        // Bound it as the real one does.
                        while self.history.iter().map(|l| l.len() + OVERHEAD).sum::<usize>() > 64 {
                            self.history.remove(0);
                        }
                    }
                    self.line.clear();
                    self.cursor = 0;
                    self.browsing = None;
                }
                Key::Cancel => {
                    self.line.clear();
                    self.cursor = 0;
                    self.browsing = None;
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Key {
        Text(u8),
        Backspace,
        Delete,
        Left,
        Right,
        Home,
        End,
        KillToEnd,
        KillToStart,
        KillWord,
        Up,
        Down,
        Enter,
        Cancel,
    }

    fn random_key(rng: &mut Rng) -> Key {
        match rng.below(24) {
            0..=9 => Key::Text(b"abc "[rng.below(4) as usize]),
            10 | 11 => Key::Backspace,
            12 => Key::Delete,
            13 | 14 => Key::Left,
            15 => Key::Right,
            16 => Key::Home,
            17 => Key::End,
            18 => Key::KillToEnd,
            19 => Key::KillToStart,
            20 => Key::KillWord,
            21 => Key::Up,
            22 => match rng.below(2) {
                0 => Key::Down,
                _ => Key::Enter,
            },
            _ => match rng.below(8) {
                0 => Key::Cancel,
                _ => Key::Enter,
            },
        }
    }

    fn bytes_of(key: Key) -> Vec<u8> {
        match key {
            Key::Text(byte) => vec![byte],
            Key::Backspace => vec![0x7f],
            Key::Delete => b"\x1b[3~".to_vec(),
            Key::Left => b"\x1b[D".to_vec(),
            Key::Right => b"\x1b[C".to_vec(),
            Key::Home => b"\x1b[H".to_vec(),
            Key::End => b"\x1b[F".to_vec(),
            Key::KillToEnd => vec![0x0b],
            Key::KillToStart => vec![0x15],
            Key::KillWord => vec![0x17],
            Key::Up => b"\x1b[A".to_vec(),
            Key::Down => b"\x1b[B".to_vec(),
            Key::Enter => vec![b'\r'],
            Key::Cancel => vec![0x03],
        }
    }

    #[test]
    fn random_keys_match_a_model_and_the_terminal_matches_both() {
        for seed in 1..=200 {
            let mut rng = Rng::new(seed);
            let mut rig = Rig::new();
            let mut model = Model::new();
            for step in 0..2000 {
                let key = random_key(&mut rng);
                model.apply(&key);
                let event = rig.feed(&bytes_of(key));
                if event == Event::Line {
                    rig.take();
                }
                assert_eq!(
                    rig.editor.line(),
                    &model.line[..],
                    "seed {} step {} {:?}",
                    seed,
                    step,
                    key
                );
                assert_eq!(
                    rig.editor.cursor(),
                    model.cursor,
                    "seed {} step {} {:?}",
                    seed,
                    step,
                    key
                );
                rig.check();
            }
        }
    }

    #[test]
    fn noise_never_panics_and_keeps_the_terminal_in_step() {
        for seed in 1..=300 {
            let mut rng = Rng::new(seed);
            let mut rig = Rig::new();
            for _ in 0..3000 {
                let byte = rng.below(256) as u8;
                match rig.editor.feed(byte, &mut rig.screen) {
                    Event::Line => {
                        rig.take();
                    }
                    Event::Complete => rig.editor.insert(b"xy", &mut rig.screen),
                    Event::None => {}
                }
                if rig.editor.input == Input::Text {
                    rig.check();
                }
                assert!(rig.editor.line().iter().all(u8::is_ascii));
                assert!(rig.editor.cursor() <= rig.editor.line().len());
            }
        }
    }
}
