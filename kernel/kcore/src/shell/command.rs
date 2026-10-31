//! Finding a command in a table, generating help and completing what's been typed.
//!
//! The table is flat, each entry with its whole path, such as `kernel reboot warm`. There's no order
//! to it, as it comes from a linker section, and nothing is stored about it, so all of this is
//! walks. A group is any path that others go below, with an entry of its own only to give it help.

use core::fmt::{self, Write};

/// A command, or a group given some help, as the table holds it.
pub struct Command<H: 'static> {
    /// Its words, separated by single spaces.
    pub path: &'static str,
    /// One line about what it does.
    pub help: &'static str,
    /// What it takes, for a usage line.
    pub usage: &'static str,
    pub min_args: u8,
    pub max_args: u8,
    /// What runs it. A group given help has none.
    pub handler: Option<H>,
}

fn words(path: &str) -> impl Iterator<Item = &str> {
    path.split(' ').filter(|word| !word.is_empty())
}

/// If this path starts with these words, how it goes on: the next word, if any.
fn after_prefix<'p>(path: &'p str, prefix: &[&str]) -> Option<Option<&'p str>> {
    let mut path_words = words(path);
    for word in prefix {
        if path_words.next() != Some(*word) {
            return None;
        }
    }
    Some(path_words.next())
}

fn is_exactly(path: &str, tokens: &[&str]) -> bool {
    after_prefix(path, tokens) == Some(None) && !path.is_empty()
}

/// What some arguments amount to.
pub enum Lookup<'t, H: 'static> {
    /// Nothing was asked for.
    Empty,
    /// This command, with the arguments from this index on.
    Run(&'t Command<H>, usize),
    /// A group, named by this many words, that can't run by itself.
    Group(usize),
    /// The word at this index is nothing here.
    Unknown(usize),
}

/// Finds what's being asked for. A command wins over a group of the same name, when arguments follow
/// that don't name anything below it, so a command can have subcommands as well as arguments.
pub fn lookup<'t, H>(table: &'t [Command<H>], tokens: &[&str]) -> Lookup<'t, H> {
    if tokens.is_empty() {
        return Lookup::Empty;
    }
    let mut known = 0;
    while known < tokens.len() && table.iter().any(|c| after_prefix(c.path, &tokens[..=known]).is_some()) {
        known += 1;
    }
    if known == 0 {
        return Lookup::Unknown(0);
    }
    let found = table
        .iter()
        .find(|c| c.handler.is_some() && is_exactly(c.path, &tokens[..known]));
    match found {
        Some(command) => Lookup::Run(command, known),
        None if known == tokens.len() => Lookup::Group(known),
        None => Lookup::Unknown(known),
    }
}

/// Whether a command takes this many arguments.
pub fn arguments_fit<H>(command: &Command<H>, count: usize) -> bool {
    count >= usize::from(command.min_args) && count <= usize::from(command.max_args)
}

/// The next word below `prefix` in sorted order after `after`, with no memory of where it got to.
fn next_child<'t, H>(table: &'t [Command<H>], prefix: &[&str], after: Option<&str>) -> Option<&'t str> {
    table
        .iter()
        .filter_map(|c| after_prefix(c.path, prefix).flatten())
        .filter(|word| after.is_none_or(|after| *word > after))
        .min()
}

/// Every word that comes next below `prefix`, sorted, once each.
pub fn children<'t, 'p, H>(
    table: &'t [Command<H>],
    prefix: &'p [&'p str],
) -> impl Iterator<Item = &'t str> + use<'t, 'p, H> {
    let mut last = None;
    core::iter::from_fn(move || {
        last = next_child(table, prefix, last);
        last
    })
}

fn help_of<'t, H>(table: &'t [Command<H>], prefix: &[&str], word: &str) -> &'t str {
    table
        .iter()
        .find(|c| {
            let mut path = words(c.path);
            prefix.iter().all(|p| path.next() == Some(*p)) && path.next() == Some(word) && path.next().is_none()
        })
        .map_or("", |c| c.help)
}

fn write_children<H>(table: &[Command<H>], prefix: &[&str], out: &mut dyn Write) -> fmt::Result {
    let width = children(table, prefix).map(str::len).max().unwrap_or(0);
    for word in children(table, prefix) {
        let help = help_of(table, prefix, word);
        if help.is_empty() {
            writeln!(out, "  {}", word)?;
        } else {
            writeln!(out, "  {:<width$}  {}", word, help)?;
        }
    }
    Ok(())
}

/// Says what there is at `prefix`, which should be somewhere in the table. Empty means the top.
pub fn write_help<H>(table: &[Command<H>], prefix: &[&str], out: &mut dyn Write) -> fmt::Result {
    if prefix.is_empty() {
        writeln!(out, "Commands:")?;
        return write_children(table, prefix, out);
    }
    write_path(prefix, out)?;
    match table.iter().find(|c| is_exactly(c.path, prefix)) {
        Some(command) if !command.help.is_empty() => writeln!(out, ": {}", command.help)?,
        _ => writeln!(out)?,
    }
    if let Some(command) = table.iter().find(|c| c.handler.is_some() && is_exactly(c.path, prefix)) {
        write_usage(command, out)?;
    }
    if children(table, prefix).next().is_some() {
        writeln!(out, "Subcommands:")?;
        write_children(table, prefix, out)?;
    }
    Ok(())
}

fn write_path(words: &[&str], out: &mut dyn Write) -> fmt::Result {
    for (index, word) in words.iter().enumerate() {
        if index > 0 {
            out.write_char(' ')?;
        }
        out.write_str(word)?;
    }
    Ok(())
}

/// The line saying how a command is used.
pub fn write_usage<H>(command: &Command<H>, out: &mut dyn Write) -> fmt::Result {
    if command.usage.is_empty() {
        writeln!(out, "Usage: {}", command.path)
    } else {
        writeln!(out, "Usage: {} {}", command.path, command.usage)
    }
}

/// What can be done with a word partly typed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Completion<'t> {
    /// How many words it could become.
    pub matches: usize,
    /// What they all have next, after what's already typed.
    pub common: &'t str,
}

/// How far a line left of the cursor gets: the words before the one being typed, and that one.
struct Typed<'l, const N: usize> {
    before: [&'l str; N],
    count: usize,
    partial: &'l str,
}

fn typed<const N: usize>(line: &[u8]) -> Option<Typed<'_, N>> {
    let text = core::str::from_utf8(line).ok()?;
    // There's no knowing what a quote might do to the words, so not those.
    if text.contains(['"', '\'', '\\']) {
        return None;
    }
    let (complete, partial) = text.rsplit_once(' ').unwrap_or(("", text));
    let mut before = [""; N];
    let mut count = 0;
    for word in words(complete) {
        *before.get_mut(count)? = word;
        count += 1;
    }
    Some(Typed { before, count, partial })
}

/// The deepest any path goes, for how many words there's any point looking at.
const MAX_DEPTH: usize = 8;

/// Works out what the last word left of the cursor could become.
pub fn complete<'t, H>(table: &'t [Command<H>], line: &[u8]) -> Completion<'t> {
    let none = Completion { matches: 0, common: "" };
    let Some(typed) = typed::<MAX_DEPTH>(line) else {
        return none;
    };
    let prefix = &typed.before[..typed.count];
    let mut matches = 0;
    let mut common: Option<&'t str> = None;
    for word in children(table, prefix).filter(|w| w.starts_with(typed.partial)) {
        matches += 1;
        let rest = &word[typed.partial.len()..];
        common = Some(match common {
            None => rest,
            Some(so_far) => {
                let same = so_far.bytes().zip(rest.bytes()).take_while(|(a, b)| a == b).count();
                &so_far[..same]
            }
        });
    }
    Completion {
        matches,
        common: common.unwrap_or(""),
    }
}

/// Every word the last word left of the cursor could become, sorted.
pub fn for_each_candidate<H>(table: &[Command<H>], line: &[u8], mut visit: impl FnMut(&str)) {
    if let Some(typed) = typed::<MAX_DEPTH>(line) {
        for word in children(table, &typed.before[..typed.count]).filter(|w| w.starts_with(typed.partial)) {
            visit(word);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::BTreeMap;
    use std::string::{String, ToString};
    use std::vec;
    use std::vec::Vec;

    const fn run(path: &'static str, help: &'static str, usage: &'static str, min: u8, max: u8) -> Command<u32> {
        Command {
            path,
            help,
            usage,
            min_args: min,
            max_args: max,
            handler: Some(1),
        }
    }

    const fn group(path: &'static str, help: &'static str) -> Command<u32> {
        Command {
            path,
            help,
            usage: "",
            min_args: 0,
            max_args: 0,
            handler: None,
        }
    }

    /// In no order, as the linker doesn't promise any.
    static TABLE: [Command<u32>; 9] = [
        run("kernel uptime", "Time since boot", "", 0, 0),
        run("fs ls", "Lists a directory", "<path>", 1, 1),
        group("kernel", "The kernel itself"),
        run("kernel reboot warm", "Keeps RAM", "", 0, 0),
        run("kernel threads", "", "", 0, 0),
        run("kernel reboot cold", "Loses RAM", "", 0, 0),
        run("help", "Says what there is", "[command...]", 0, 8),
        run("log", "With arguments, or below", "[module]", 0, 1),
        run("log level", "Sets a level", "<module> <level>", 2, 2),
    ];

    fn found(tokens: &[&str]) -> (String, usize) {
        match lookup(&TABLE, tokens) {
            Lookup::Run(command, from) => (command.path.to_string(), from),
            _ => panic!("no command"),
        }
    }

    #[test]
    fn commands_are_found_by_their_words() {
        assert_eq!(found(&["kernel", "uptime"]), ("kernel uptime".to_string(), 2));
        assert_eq!(
            found(&["kernel", "reboot", "warm"]),
            ("kernel reboot warm".to_string(), 3)
        );
        assert_eq!(found(&["fs", "ls", "/sd"]), ("fs ls".to_string(), 2));
        assert_eq!(found(&["help"]), ("help".to_string(), 1));
    }

    #[test]
    fn a_command_can_have_arguments_and_subcommands() {
        assert_eq!(found(&["log"]), ("log".to_string(), 1));
        assert_eq!(found(&["log", "sensor"]), ("log".to_string(), 1));
        assert_eq!(found(&["log", "level", "a", "b"]), ("log level".to_string(), 2));
    }

    #[test]
    fn groups_and_unknown_words_say_where() {
        assert!(matches!(lookup(&TABLE, &[]), Lookup::Empty));
        assert!(matches!(lookup(&TABLE, &["kernel"]), Lookup::Group(1)));
        assert!(matches!(lookup(&TABLE, &["kernel", "reboot"]), Lookup::Group(2)));
        assert!(matches!(lookup(&TABLE, &["nothing"]), Lookup::Unknown(0)));
        assert!(matches!(lookup(&TABLE, &["kernel", "nothing"]), Lookup::Unknown(1)));
        assert!(matches!(
            lookup(&TABLE, &["kernel", "reboot", "tepid"]),
            Lookup::Unknown(2)
        ));
        // Part of a word isn't the word.
        assert!(matches!(lookup(&TABLE, &["kern"]), Lookup::Unknown(0)));
        assert!(matches!(lookup(&TABLE, &["kernel", "up"]), Lookup::Unknown(1)));
    }

    #[test]
    fn argument_counts() {
        let Lookup::Run(command, _) = lookup(&TABLE, &["fs", "ls"]) else {
            panic!()
        };
        assert!(!arguments_fit(command, 0));
        assert!(arguments_fit(command, 1));
        assert!(!arguments_fit(command, 2));
    }

    #[test]
    fn children_come_sorted_and_once_each() {
        assert_eq!(
            children(&TABLE, &[]).collect::<Vec<_>>(),
            ["fs", "help", "kernel", "log"]
        );
        assert_eq!(
            children(&TABLE, &["kernel"]).collect::<Vec<_>>(),
            ["reboot", "threads", "uptime"]
        );
        assert_eq!(
            children(&TABLE, &["kernel", "reboot"]).collect::<Vec<_>>(),
            ["cold", "warm"]
        );
        assert_eq!(children(&TABLE, &["kernel", "uptime"]).count(), 0);
    }

    fn help(prefix: &[&str]) -> String {
        let mut out = String::new();
        write_help(&TABLE, prefix, &mut out).unwrap();
        out
    }

    #[test]
    fn help_at_the_top() {
        assert_eq!(
            help(&[]),
            "Commands:\n  fs\n  help    Says what there is\n  kernel  The kernel itself\n  log     With arguments, or below\n"
        );
    }

    #[test]
    fn help_for_a_group() {
        assert_eq!(
            help(&["kernel"]),
            "kernel: The kernel itself\nSubcommands:\n  reboot\n  threads\n  uptime   Time since boot\n"
        );
        assert_eq!(
            help(&["kernel", "reboot"]),
            "kernel reboot\nSubcommands:\n  cold  Loses RAM\n  warm  Keeps RAM\n"
        );
    }

    #[test]
    fn help_for_a_command() {
        assert_eq!(help(&["fs", "ls"]), "fs ls: Lists a directory\nUsage: fs ls <path>\n");
        assert_eq!(
            help(&["log"]),
            "log: With arguments, or below\nUsage: log [module]\nSubcommands:\n  level  Sets a level\n"
        );
    }

    fn completion(line: &str) -> (usize, &'static str) {
        let c = complete(&TABLE, line.as_bytes());
        (c.matches, c.common)
    }

    #[test]
    fn completing_words() {
        assert_eq!(completion("ker"), (1, "nel"));
        assert_eq!(completion("kernel"), (1, ""));
        assert_eq!(completion("kernel "), (3, ""));
        assert_eq!(completion("kernel u"), (1, "ptime"));
        assert_eq!(completion("kernel reboot c"), (1, "old"));
        assert_eq!(completion(""), (4, ""));
        assert_eq!(completion("x"), (0, ""));
        assert_eq!(completion("kernel x"), (0, ""));
        assert_eq!(completion("nothing "), (0, ""));
        assert_eq!(completion("kernel uptime "), (0, ""));
    }

    #[test]
    fn completing_what_several_have_in_common() {
        static SHARED: [Command<u32>; 3] = [
            run("reset", "", "", 0, 0),
            run("restart", "", "", 0, 0),
            run("resume", "", "", 0, 0),
        ];
        assert_eq!(
            complete(&SHARED, b"r"),
            Completion {
                matches: 3,
                common: "es"
            }
        );
        assert_eq!(
            complete(&SHARED, b"rest"),
            Completion {
                matches: 1,
                common: "art"
            }
        );
        let mut seen = vec![];
        for_each_candidate(&SHARED, b"re", |word| seen.push(word.to_string()));
        assert_eq!(seen, ["reset", "restart", "resume"]);
    }

    #[test]
    fn completing_leaves_quoting_and_arguments_alone() {
        assert_eq!(completion("\"ker"), (0, ""));
        assert_eq!(completion("fs ls '/s"), (0, ""));
        assert_eq!(completion("a b c d e f g h i j k "), (0, ""));
        assert_eq!(complete(&TABLE, b"\xff").matches, 0);
    }

    fn model_children(paths: &[String], prefix: &[&str]) -> Vec<String> {
        let mut found = BTreeMap::new();
        for path in paths {
            let words: Vec<&str> = path.split(' ').collect();
            if words.len() > prefix.len() && words[..prefix.len()] == *prefix {
                found.insert(words[prefix.len()].to_string(), ());
            }
        }
        found.into_keys().collect()
    }

    /// Random tables, against the obvious way of doing it with memory.
    #[test]
    fn random_tables_match_a_model() {
        let vocabulary = ["a", "ab", "abc", "b", "ba", "c"];
        for seed in 1..=500 {
            let mut rng = Rng::new(seed);
            let mut paths: Vec<String> = (0..rng.below(12))
                .map(|_| {
                    (0..=rng.below(3))
                        .map(|_| vocabulary[rng.below(6) as usize])
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            paths.sort();
            paths.dedup();
            let table: Vec<Command<u32>> = paths
                .iter()
                .map(|p| Command {
                    path: String::leak(p.clone()),
                    help: "",
                    usage: "",
                    min_args: 0,
                    max_args: 0,
                    handler: Some(0),
                })
                .collect();
            for _ in 0..50 {
                let tokens: Vec<&str> = (0..rng.below(4)).map(|_| vocabulary[rng.below(6) as usize]).collect();
                let expected = model_children(&paths, &tokens);
                assert_eq!(children(&table, &tokens).collect::<Vec<_>>(), expected);
                let partial = vocabulary[rng.below(6) as usize];
                let line = tokens.iter().chain([&partial]).copied().collect::<Vec<_>>().join(" ");
                let candidates: Vec<&String> = expected.iter().filter(|w| w.starts_with(partial)).collect();
                let result = complete(&table, line.as_bytes());
                assert_eq!(result.matches, candidates.len(), "{:?} in {:?}", line, paths);
                for candidate in &candidates {
                    assert!(candidate[partial.len()..].starts_with(result.common));
                }
                if candidates.len() == 1 {
                    assert_eq!(result.common, &candidates[0][partial.len()..]);
                }
            }
        }
    }
}
