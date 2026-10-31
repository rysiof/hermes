//! Keeping a prompt and whatever else is printed out of each other's way.
//!
//! The console is shared. `println!` and logging come from other threads and from interrupts, and if
//! they just wrote, they'd land in the middle of a half-typed line, and leave what's typed after it
//! with nothing to show it's part of a command. So everything printed goes between two calls here.
//! The first takes the prompt and line off the screen, if they're on it, and the second puts them back
//! once the output has finished a line. All of it has to be run with everyone else kept out.

use super::Output;
use super::editor::{Editor, Event};

/// The editor, and where it stands on the screen.
pub struct Overlay<const LINE: usize, const HISTORY: usize> {
    pub editor: Editor<LINE, HISTORY>,
    /// Waiting for what's typed, rather than running a command.
    editing: bool,
    /// The prompt and line are on the screen now.
    shown: bool,
    /// Someone's output has left the cursor in the middle of a line.
    mid_line: bool,
}

impl<const LINE: usize, const HISTORY: usize> Overlay<LINE, HISTORY> {
    pub const fn new(prompt: &'static str) -> Self {
        Self {
            editor: Editor::new(prompt),
            editing: false,
            shown: false,
            mid_line: false,
        }
    }

    /// Before someone else's output, or a command's.
    pub fn begin_output(&mut self, out: &mut dyn Output) {
        if self.shown {
            self.editor.erase(out);
            self.shown = false;
        }
    }

    /// After it, given the last byte it wrote, if it wrote any.
    pub fn end_output(&mut self, last: Option<u8>, out: &mut dyn Output) {
        if let Some(last) = last {
            self.mid_line = last != b'\n';
        }
        self.redraw_if_possible(out);
    }

    fn redraw_if_possible(&mut self, out: &mut dyn Output) {
        if self.editing && !self.shown && !self.mid_line {
            self.editor.draw(out);
            self.shown = true;
        }
    }

    /// Starts waiting for a line, with a fresh prompt. On its own line even if something else's
    /// output was left unfinished, as the alternative would be nobody being able to see it.
    pub fn start_editing(&mut self, out: &mut dyn Output) {
        self.editing = true;
        self.break_line(out);
        self.redraw_if_possible(out);
    }

    /// Stops, as a command is about to run. The prompt stays where it is in the terminal's history,
    /// as what was typed there should.
    pub fn stop_editing(&mut self) {
        self.editing = false;
        self.shown = false;
    }

    /// Moves to a new line if someone's output was left unfinished.
    pub fn break_line(&mut self, out: &mut dyn Output) {
        if self.mid_line {
            out.put(b"\r\n");
            self.mid_line = false;
        }
    }

    /// Takes a byte that was typed. If someone's output is unfinished the echo has to go after it, so
    /// that's the point at which the prompt comes back.
    pub fn feed(&mut self, byte: u8, out: &mut dyn Output) -> Event {
        self.break_line(out);
        self.redraw_if_possible(out);
        self.editor.feed(byte, out)
    }

    /// Starts something that goes below the line as it stands, which stays in the terminal's history
    /// with its prompt. Finish with [`Overlay::end_output`].
    pub fn begin_list(&mut self, out: &mut dyn Output) {
        out.put(b"\r\n");
        self.shown = false;
    }

    /// Adds what completion came up with.
    pub fn insert(&mut self, text: &[u8], out: &mut dyn Output) {
        self.editor.insert(text, out);
    }
}

#[cfg(test)]
mod tests {
    use super::super::terminal::Screen;
    use super::*;
    use crate::testutil::Rng;
    use std::string::String;
    use std::vec::Vec;

    const PROMPT: &str = "$ ";

    struct Rig {
        overlay: Overlay<32, 64>,
        screen: Screen,
    }

    impl Rig {
        fn new() -> Self {
            let mut rig = Self {
                overlay: Overlay::new(PROMPT),
                screen: Screen::new(),
            };
            rig.overlay.start_editing(&mut rig.screen);
            rig
        }

        fn print(&mut self, text: &[u8]) {
            self.overlay.begin_output(&mut self.screen);
            self.screen.put(text);
            self.overlay.end_output(text.last().copied(), &mut self.screen);
        }

        fn type_text(&mut self, text: &[u8]) {
            for &byte in text {
                self.overlay.feed(byte, &mut self.screen);
            }
        }

        fn lines(&self) -> Vec<String> {
            self.screen
                .lines()
                .iter()
                .map(|l| String::from_utf8(l.clone()).unwrap())
                .collect()
        }

        fn current(&self) -> String {
            String::from_utf8(self.screen.current_line()).unwrap()
        }
    }

    #[test]
    fn a_line_printed_while_typing_goes_above_and_the_typing_stays_whole() {
        let mut rig = Rig::new();
        rig.type_text(b"kernel up");
        rig.print(b"a message\n");
        assert_eq!(rig.lines(), ["a message"]);
        assert_eq!(rig.current(), "$ kernel up");
        rig.type_text(b"time");
        assert_eq!(rig.current(), "$ kernel uptime");
    }

    #[test]
    fn the_cursor_comes_back_to_where_it_was() {
        let mut rig = Rig::new();
        rig.type_text(b"abcd\x1b[D\x1b[D");
        rig.print(b"note\n");
        assert_eq!(rig.screen.column(), PROMPT.len() + 2);
        rig.type_text(b"X");
        assert_eq!(rig.current(), "$ abXcd");
    }

    #[test]
    fn something_printed_in_pieces_ends_up_as_one_line() {
        let mut rig = Rig::new();
        rig.type_text(b"abc");
        rig.print(b"one ");
        rig.print(b"two ");
        rig.print(b"three\n");
        assert_eq!(rig.lines(), ["one two three"]);
        assert_eq!(rig.current(), "$ abc");
    }

    #[test]
    fn typing_after_an_unfinished_line_moves_on_rather_than_mixing_in() {
        let mut rig = Rig::new();
        rig.type_text(b"ab");
        rig.print(b"half");
        rig.type_text(b"c");
        assert_eq!(rig.lines(), ["half"]);
        assert_eq!(rig.current(), "$ abc");
    }

    #[test]
    fn a_list_goes_below_the_line_and_the_line_comes_back() {
        let mut rig = Rig::new();
        rig.type_text(b"ab");
        rig.overlay.begin_list(&mut rig.screen);
        rig.screen.put(b"one  two\r\n");
        rig.overlay.end_output(Some(b'\n'), &mut rig.screen);
        assert_eq!(rig.lines(), ["$ ab", "one  two"]);
        assert_eq!(rig.current(), "$ ab");
    }

    #[test]
    fn printing_nothing_changes_nothing() {
        let mut rig = Rig::new();
        rig.type_text(b"ab");
        rig.print(b"");
        assert_eq!(rig.current(), "$ ab");
        assert!(rig.lines().is_empty());
    }

    #[test]
    fn while_a_command_runs_there_is_no_prompt_to_look_after() {
        let mut rig = Rig::new();
        rig.type_text(b"cmd");
        assert_eq!(rig.overlay.feed(b'\r', &mut rig.screen), Event::Line);
        rig.overlay.stop_editing();
        let mut out = [0; 32];
        assert_eq!(rig.overlay.editor.take_line(&mut out), b"cmd");
        rig.print(b"from elsewhere\n");
        rig.print(b"from the command\n");
        assert_eq!(rig.lines(), ["$ cmd", "from elsewhere", "from the command"]);
        rig.overlay.start_editing(&mut rig.screen);
        assert_eq!(rig.current(), "$ ");
    }

    /// Whatever the order, nothing printed may be mixed with what's typed, or the other way round.
    #[test]
    fn random_output_and_typing_never_mix() {
        for seed in 1..=500 {
            let mut rng = Rng::new(seed);
            let mut rig = Rig::new();
            let mut typed = Vec::new();
            let mut printed = String::new();
            let mut number = 0;
            for _ in 0..300 {
                match rng.below(3) {
                    0 if typed.len() < 30 => {
                        let byte = b'a' + rng.below(26) as u8;
                        typed.push(byte);
                        rig.type_text(&[byte]);
                    }
                    1 => {
                        number += 1;
                        let text = std::format!("<{}>\n", number);
                        printed.push_str(&text);
                        rig.print(text.as_bytes());
                    }
                    2 => {
                        number += 1;
                        let text = std::format!("<{}>", number);
                        printed.push_str(&text);
                        rig.print(text.as_bytes());
                    }
                    _ => {}
                }
            }
            // Ended by a newline, so that the prompt is back whatever came last.
            printed.push('\n');
            rig.print(b"\n");
            let expected = std::format!("$ {}", String::from_utf8(typed).unwrap());
            assert_eq!(rig.current(), expected, "seed {}", seed);
            let shown = rig.lines();
            // Each message is whole, in order, and on a line with only others like it. What came
            // without a newline before a key was pressed has its line broken there.
            let all: String = shown.concat();
            let sent: String = printed.chars().filter(|c| *c != '\n').collect();
            assert_eq!(all, sent, "seed {}", seed);
            assert!(
                shown.iter().all(|line| !line.contains('$')),
                "seed {}: a prompt got left behind",
                seed
            );
        }
    }
}
