//! The shell over SSH against OpenSSH's ssh, through QEMU's slirp: a command run by public key and by password, one
//! that isn't a command, a wrong password, and a session on a terminal; ssh holding the image to its host key all
//! along. See DESIGN.md §7.79.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use hermes::println;
use hermes::shell::ssh::{self, ServerConfig, User};
use hermes_crypto::ed25519::SigningKey;

include!("common.rs");

fn hex_digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        _ => panic!("not hex"),
    }
}

hermes::ktest! {
    fn openssh_against_the_shell() {
        let _ = interface();
        let mut answer = [0; 1024];
        let line = ask("ssh-key", &mut answer);
        let mut key = [0u8; 32];
        for (at, byte) in key.iter_mut().enumerate() {
            *byte = hex_digit(line.as_bytes()[2 * at]) << 4 | hex_digit(line.as_bytes()[2 * at + 1]);
        }
        let host: &'static SigningKey = Box::leak(Box::new(SigningKey::from_seed(&[0x5a; 32])));
        let keys: &'static [[u8; 32]] = Box::leak(Box::new([key]));
        let users: &'static [User<'static>] = Box::leak(Box::new([User {
            name: b"admin",
            password: Some(b"hunter2"),
            keys,
        }]));
        ssh::start(ServerConfig {
            host_key: host,
            users,
            max_auth_tries: 3,
        });
        let mut question = [0; 160];
        let mut public = [0u8; 64];
        for (at, byte) in host.public_key().iter().enumerate() {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            public[2 * at] = HEX[usize::from(byte >> 4)];
            public[2 * at + 1] = HEX[usize::from(byte & 15)];
        }
        let public = core::str::from_utf8(&public).unwrap();
        let question = format_into(&mut question, format_args!("ssh-run 22 {public} hunter2"));
        let line = ask(question, &mut answer);
        println!("ssh: {line}");
        assert_eq!(line, "ok");
        assert_eq!(ssh::lost(), 0);
        assert_eq!(ssh::grace_expired(), 0);

        // A connection that never logs in is let go after CONFIG_SSH_LOGIN_GRACE_TIME, 5 s here, and an ssh queued
        // behind it for the one connection there is gets in after.
        let line = ask("ssh-idle 22", &mut answer);
        println!("ssh: idle: {line}");
        let held: f32 = line.strip_prefix("ok held=").unwrap_or_else(|| panic!("{line}")).parse().unwrap();
        assert!((4.0..30.0).contains(&held), "{line}");
        assert_eq!(ssh::grace_expired(), 1);
    }
}

hermes::ktest_main!("net_ssh");
