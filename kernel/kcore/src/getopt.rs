//! Reading options from a list of arguments, after Zephyr's `lib/posix/c_lib_ext` `getopt` and
//! `getopt_long`. POSIX's is one call with global state. Here it's an iterator, and what comes out is a
//! value that says what was found, with no `optopt` and `optarg` to go and look at afterwards.
//!
//! An option string is as in POSIX: `"ab:c"` has `-a`, `-c` and `-b value`, where the value can be
//! attached as `-bvalue` and flags can run together as `-ac`. As in POSIX, not GNU, options stop at the
//! first argument that isn't one, which is left for `operands`. `--` ends them too. Unlike POSIX, the
//! first argument is an option like any other, as a shell command's name has been taken off already.

/// What the next argument turned out to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Opt<'a> {
    /// A short option, or a long one's `value`, with no value.
    Flag(char),
    /// A short or long option, with a value.
    Value(char, &'a str),
    /// A short option that isn't in the string.
    Unknown(char),
    /// A long option that isn't in the table.
    UnknownLong(&'a str),
    /// One that needs a value, at the end with none.
    MissingValue(char),
    /// A long one given `=value` that doesn't take one.
    UnexpectedValue(char),
}

/// A long option.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LongOpt {
    pub name: &'static str,
    pub takes_value: bool,
    /// What it's reported as.
    pub value: char,
}

/// See the module's description.
#[derive(Clone, Debug)]
pub struct GetOpt<'a, 's> {
    args: &'a [&'s str],
    short: &'a str,
    long: &'a [LongOpt],
    index: usize,
    /// How far into a group of short options like `-abc`, in bytes.
    within: usize,
}

impl<'a, 's> GetOpt<'a, 's> {
    pub fn new(args: &'a [&'s str], short: &'a str) -> Self {
        Self::with_long(args, short, &[])
    }

    pub fn with_long(args: &'a [&'s str], short: &'a str, long: &'a [LongOpt]) -> Self {
        Self {
            args,
            short,
            long,
            index: 0,
            within: 0,
        }
    }

    /// The arguments after the options, once `next` has returned `None`.
    pub fn operands(&self) -> &'a [&'s str] {
        self.args.get(self.index..).unwrap_or(&[])
    }

    fn takes_value(&self, option: char) -> Option<bool> {
        if option == ':' {
            return None;
        }
        let at = self.short.find(option)?;
        Some(self.short[at + option.len_utf8()..].starts_with(':'))
    }

    fn next_long(&mut self, text: &'s str) -> Opt<'s> {
        self.index += 1;
        let (name, given) = match text.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (text, None),
        };
        let Some(option) = self.long.iter().find(|option| option.name == name) else {
            return Opt::UnknownLong(name);
        };
        match (option.takes_value, given) {
            (false, None) => Opt::Flag(option.value),
            (false, Some(_)) => Opt::UnexpectedValue(option.value),
            (true, Some(value)) => Opt::Value(option.value, value),
            (true, None) => match self.args.get(self.index) {
                Some(value) => {
                    self.index += 1;
                    Opt::Value(option.value, value)
                }
                None => Opt::MissingValue(option.value),
            },
        }
    }
}

impl<'s> Iterator for GetOpt<'_, 's> {
    type Item = Opt<'s>;

    fn next(&mut self) -> Option<Opt<'s>> {
        let arg = *self.args.get(self.index)?;
        if self.within == 0 {
            if arg == "--" {
                self.index += 1;
                return None;
            }
            if let Some(long) = arg.strip_prefix("--") {
                return Some(self.next_long(long));
            }
            if !arg.starts_with('-') || arg == "-" {
                return None;
            }
            self.within = 1;
        }
        // `within` is always on a character's boundary, and short of the end, by the checks below.
        let option = arg[self.within..].chars().next()?;
        self.within += option.len_utf8();
        let rest = &arg[self.within..];
        let finish_arg = |this: &mut Self| {
            this.index += 1;
            this.within = 0;
        };
        match self.takes_value(option) {
            None => {
                if rest.is_empty() {
                    finish_arg(self);
                }
                Some(Opt::Unknown(option))
            }
            Some(false) => {
                if rest.is_empty() {
                    finish_arg(self);
                }
                Some(Opt::Flag(option))
            }
            Some(true) => {
                finish_arg(self);
                if !rest.is_empty() {
                    return Some(Opt::Value(option, rest));
                }
                match self.args.get(self.index) {
                    Some(value) => {
                        self.index += 1;
                        Some(Opt::Value(option, value))
                    }
                    None => Some(Opt::MissingValue(option)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn all<'s>(args: &[&'s str], short: &str) -> (Vec<Opt<'s>>, Vec<&'s str>) {
        let mut opts = GetOpt::new(args, short);
        let found: Vec<_> = opts.by_ref().collect();
        (found, opts.operands().to_vec())
    }

    #[test]
    fn flags_alone_and_together() {
        let (found, rest) = all(&["-a", "-bc", "x"], "abc");
        assert_eq!(found, [Opt::Flag('a'), Opt::Flag('b'), Opt::Flag('c')]);
        assert_eq!(rest, ["x"]);
    }

    #[test]
    fn values_attached_and_apart() {
        let (found, rest) = all(&["-ofile", "-o", "other", "-ao", "third", "y"], "ao:");
        assert_eq!(
            found,
            [
                Opt::Value('o', "file"),
                Opt::Value('o', "other"),
                Opt::Flag('a'),
                Opt::Value('o', "third")
            ]
        );
        assert_eq!(rest, ["y"]);
    }

    #[test]
    fn a_value_can_look_like_an_option() {
        let (found, _) = all(&["-o", "-a"], "ao:");
        assert_eq!(found, [Opt::Value('o', "-a")]);
    }

    #[test]
    fn what_stops_it() {
        assert_eq!(
            all(&["-a", "--", "-b"], "ab"),
            (std::vec![Opt::Flag('a')], std::vec!["-b"])
        );
        assert_eq!(
            all(&["-a", "-", "-b"], "ab"),
            (std::vec![Opt::Flag('a')], std::vec!["-", "-b"])
        );
        assert_eq!(all(&["x", "-a"], "a"), (std::vec![], std::vec!["x", "-a"]));
        assert_eq!(all(&[], "a"), (std::vec![], std::vec![]));
    }

    #[test]
    fn mistakes_are_reported_and_it_goes_on() {
        let (found, _) = all(&["-xa", "-:", "-o"], "ao:");
        assert_eq!(
            found,
            [
                Opt::Unknown('x'),
                Opt::Flag('a'),
                Opt::Unknown(':'),
                Opt::MissingValue('o')
            ]
        );
    }

    #[test]
    fn long_options() {
        const LONG: [LongOpt; 2] = [
            LongOpt {
                name: "verbose",
                takes_value: false,
                value: 'v',
            },
            LongOpt {
                name: "output",
                takes_value: true,
                value: 'o',
            },
        ];
        let args = [
            "--verbose",
            "--output=a",
            "--output",
            "b",
            "--nope",
            "--verbose=1",
            "--output",
        ];
        let found: Vec<_> = GetOpt::with_long(&args, "", &LONG).collect();
        assert_eq!(
            found,
            [
                Opt::Flag('v'),
                Opt::Value('o', "a"),
                Opt::Value('o', "b"),
                Opt::UnknownLong("nope"),
                Opt::UnexpectedValue('v'),
                Opt::MissingValue('o'),
            ]
        );
    }

    #[test]
    fn characters_that_arent_ascii_dont_split() {
        let (found, _) = all(&["-é", "-€x"], "é");
        assert_eq!(found, [Opt::Flag('é'), Opt::Unknown('€'), Opt::Unknown('x')]);
    }
}
