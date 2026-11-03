//! For the host's tests: NIST's response files, and hex.

extern crate std;

use std::string::String;
use std::vec::Vec;

pub fn hex_vec(text: &str) -> Vec<u8> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(text.len().is_multiple_of(2), "odd hex {text}");
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

pub fn hex<const N: usize>(text: &str) -> [u8; N] {
    hex_vec(text).try_into().unwrap()
}

/// One of NIST's `.rsp` files: blocks of `name = value` lines, under `[...]` headers.
pub struct Rsp {
    text: String,
}

/// One block of a file: its lines.
pub struct Case<'a> {
    fields: Vec<(&'a str, &'a str)>,
}

impl Rsp {
    pub fn load(name: &str) -> Self {
        let path = std::format!("{}/{name}", env!("HERMES_CRYPTO_TESTDATA"));
        Self {
            text: std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")),
        }
    }

    pub fn cases(&self) -> impl Iterator<Item = Case<'_>> {
        let mut out = Vec::new();
        for block in self.text.split("\n\n") {
            let lines: Vec<&str> = block.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
            if lines.is_empty() || lines[0].starts_with('[') {
                continue;
            }
            let fields = lines
                .iter()
                .map(|line| match line.split_once('=') {
                    Some((name, value)) => (name.trim(), value.trim()),
                    None => (line.trim(), ""),
                })
                .collect();
            out.push(Case { fields });
        }
        out.into_iter()
    }
}

impl Case<'_> {
    pub fn has(&self, name: &str) -> bool {
        self.fields.iter().any(|(n, _)| *n == name)
    }

    pub fn get(&self, name: &str) -> &str {
        self.fields
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .1
    }

    pub fn bytes(&self, name: &str) -> Vec<u8> {
        hex_vec(self.get(name))
    }

    /// Each of the lines called `name`, in order.
    pub fn all_bytes(&self, name: &str) -> Vec<Vec<u8>> {
        self.fields
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, v)| hex_vec(v))
            .collect()
    }
}
