//! The SSH server against the host's OpenSSH client on loopback, before an image does the same through QEMU: its
//! key exchange, host key, cipher and MAC checked by `ssh` against a known_hosts entry, a public key made by
//! `ssh-keygen` and a password given by SSH_ASKPASS. DESIGN.md §7.79.

use hermes_crypto::ed25519;
use hermes_crypto::ssh::{Buffers, Handler, MAX_PACKET, Server, ServerConfig, User};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let bytes = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn unbase64(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bits = 0u32;
    let mut count = 0;
    for c in text.bytes().filter(|c| *c != b'=') {
        bits = (bits << 6) | B64.iter().position(|b| *b == c).unwrap() as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

/// What the test's session does: `exec` answers with what it was asked, and a shell echoes lines until `exit`.
#[derive(Default)]
struct Echo {
    exec: Option<Vec<u8>>,
    shell: bool,
    typed: Vec<u8>,
}

impl Handler for Echo {
    fn shell(&mut self) -> bool {
        self.shell = true;
        true
    }
    fn exec(&mut self, command: &[u8]) -> bool {
        self.exec = Some(command.to_vec());
        true
    }
    fn data(&mut self, data: &[u8]) {
        self.typed.extend_from_slice(data);
    }
}

fn host_key() -> ed25519::SigningKey {
    ed25519::SigningKey::from_seed(&[0x42; 32])
}

/// Serves one connection on `tcp`.
fn serve(mut tcp: TcpStream, keys: &[[u8; 32]]) {
    tcp.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let host = host_key();
    let users = [User {
        name: b"admin",
        password: Some(b"hunter2"),
        keys,
    }];
    let mut random = [0u8; 48];
    for (i, byte) in random.iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(37) ^ (std::process::id() as u8);
    }
    let mut server = Server::new(
        ServerConfig {
            host_key: &host,
            users: &users,
            max_auth_tries: 3,
        },
        random,
        Buffers {
            rx: vec![0; MAX_PACKET + 64],
            tx: vec![0; 64 * 1024],
        },
    );
    let mut echo = Echo::default();
    let mut buffer = [0u8; 4096];
    let mut answered = false;
    loop {
        let out = server.outgoing().to_vec();
        if tcp.write_all(&out).is_err() {
            return;
        }
        server.sent(out.len());
        if let Some(command) = echo.exec.take() {
            let mut reply = b"you said: ".to_vec();
            reply.extend_from_slice(&command);
            reply.push(b'\n');
            assert_eq!(server.send_data(&reply), Ok(reply.len()));
            server.exit_status(0).unwrap();
            answered = true;
        }
        if echo.shell && (echo.typed.contains(&b'\r') || echo.typed.contains(&b'\n')) {
            let line = core::mem::take(&mut echo.typed);
            if line.starts_with(b"exit") {
                server.exit_status(3).unwrap();
            } else {
                server.send_data(b"echo: ").unwrap();
                server.send_data(&line).unwrap();
            }
        }
        if server.error().is_some() {
            let out = server.outgoing().to_vec();
            let _ = tcp.write_all(&out);
            return;
        }
        match tcp.read(&mut buffer) {
            Ok(0) => return,
            Ok(count) => {
                let mut at = 0;
                while at < count {
                    match server.receive(&buffer[at..count], &mut echo) {
                        Ok(taken) => at += taken,
                        Err(_) => break,
                    }
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
        let _ = answered;
    }
}

struct Run {
    directory: PathBuf,
    port: u16,
}

impl Run {
    /// A listener serving `connections` connections, a client key, and a known_hosts with the host key in it.
    fn start(connections: usize) -> (Self, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let directory = std::env::temp_dir().join(format!("hermes-ssh-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let key = directory.join("id_ed25519");
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
            .arg(&key)
            .status()
            .expect("ssh-keygen on the host");
        assert!(made.success());
        let public = std::fs::read_to_string(directory.join("id_ed25519.pub")).unwrap();
        let blob = unbase64(public.split_whitespace().nth(1).unwrap());
        let client_key: [u8; 32] = blob[blob.len() - 32..].try_into().unwrap();
        let mut host_blob = vec![0, 0, 0, 11];
        host_blob.extend_from_slice(b"ssh-ed25519");
        host_blob.extend_from_slice(&[0, 0, 0, 32]);
        host_blob.extend_from_slice(&host_key().public_key());
        std::fs::write(
            directory.join("known_hosts"),
            format!("[127.0.0.1]:{port} ssh-ed25519 {}\n", base64(&host_blob)),
        )
        .unwrap();
        let askpass = directory.join("askpass");
        std::fs::write(&askpass, "#!/bin/sh\necho \"$HERMES_TEST_PASSWORD\"\n").unwrap();
        Command::new("chmod").arg("+x").arg(&askpass).status().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..connections {
                let (tcp, _) = listener.accept().unwrap();
                serve(tcp, &[client_key]);
            }
        });
        (Self { directory, port }, server)
    }

    fn ssh(&self, extra: &[&str], password: Option<&str>) -> (i32, String, String) {
        let file = |name: &str| -> String { self.directory.join(name).display().to_string() };
        let mut command = Command::new("ssh");
        command
            .args(["-F", "/dev/null", "-p", &self.port.to_string()])
            .args(["-o", &format!("UserKnownHostsFile={}", file("known_hosts"))])
            .args([
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=20",
                "-o",
                "IdentityAgent=none",
            ]);
        match password {
            Some(password) => {
                command
                    .args([
                        "-o",
                        "PubkeyAuthentication=no",
                        "-o",
                        "PreferredAuthentications=password",
                    ])
                    .args(["-o", "NumberOfPasswordPrompts=1"])
                    .env("SSH_ASKPASS", file("askpass"))
                    .env("SSH_ASKPASS_REQUIRE", "force")
                    .env("DISPLAY", ":0")
                    .env("HERMES_TEST_PASSWORD", password);
            }
            None => {
                command.args([
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "IdentitiesOnly=yes",
                    "-i",
                    &file("id_ed25519"),
                ]);
            }
        }
        // The destination and the command last, as anything after them is the command.
        let output = command.args(extra).output().expect("ssh on the host");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn remove(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[test]
fn openssh_runs_a_command_by_public_key_and_by_password() {
    let (run, server) = Run::start(3);
    let (code, out, err) = run.ssh(&["-v", "-T", "admin@127.0.0.1", "kernel uptime"], None);
    assert_eq!((code, out.as_str()), (0, "you said: kernel uptime\n"), "{err}");
    // What OpenSSH says it agreed on.
    assert!(err.contains("kex: algorithm: curve25519-sha256"), "{err}");
    assert!(err.contains("kex: host key algorithm: ssh-ed25519"), "{err}");
    assert!(err.contains("cipher: aes128-ctr MAC: hmac-sha2-256"), "{err}");
    assert!(
        err.contains("Authenticated to 127.0.0.1") && err.contains("using \"publickey\""),
        "{err}"
    );
    let (code, out, err) = run.ssh(&["-T", "admin@127.0.0.1", "by password"], Some("hunter2"));
    assert_eq!((code, out.as_str()), (0, "you said: by password\n"), "{err}");
    let (code, _, err) = run.ssh(&["-T", "admin@127.0.0.1", "wrong"], Some("hunter3"));
    assert_eq!(code, 255, "{err}");
    assert!(err.contains("Permission denied"), "{err}");
    server.join().unwrap();
}

#[test]
fn openssh_refuses_a_host_key_it_does_not_know() {
    let (run, server) = Run::start(1);
    let known = run.directory.join("known_hosts");
    remove(&known);
    std::fs::write(
        &known,
        format!(
            "[127.0.0.1]:{} ssh-ed25519 {}\n",
            run.port,
            base64(&[0, 0, 0, 11, b'x'])
        ),
    )
    .unwrap();
    let (code, _, err) = run.ssh(&["-T", "admin@127.0.0.1", "x"], None);
    assert_eq!(code, 255, "{err}");
    assert!(err.contains("Host key verification failed"), "{err}");
    server.join().unwrap();
}
