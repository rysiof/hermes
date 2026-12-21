//! A client written here against the server, in memory, for what OpenSSH would never send; `tests/openssh.rs` and
//! the kernel's test have OpenSSH as the client.

extern crate std;

use super::*;
use std::vec;
use std::vec::Vec;

const PASSWORD: &[u8] = b"hunter2";

fn host_key() -> ed25519::SigningKey {
    ed25519::SigningKey::from_seed(&[7; 32])
}

fn user_key() -> ed25519::SigningKey {
    ed25519::SigningKey::from_seed(&[9; 32])
}

#[derive(Default)]
struct Recorder {
    shell: bool,
    exec: Vec<u8>,
    data: Vec<u8>,
    eof: bool,
    closed: bool,
}

impl Handler for Recorder {
    fn shell(&mut self) -> bool {
        self.shell = true;
        true
    }
    fn exec(&mut self, command: &[u8]) -> bool {
        self.exec = command.to_vec();
        true
    }
    fn data(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }
    fn eof(&mut self) {
        self.eof = true;
    }
    fn closed(&mut self) {
        self.closed = true;
    }
}

/// The client: its packets, its keys once there are some, and what the server's said.
struct Client {
    read: Option<Protection>,
    write: Option<Protection>,
    read_sequence: u32,
    write_sequence: u32,
    inbox: Vec<u8>,
    session_id: [u8; 32],
    strict: bool,
}

impl Client {
    fn new(strict: bool) -> Self {
        Self {
            read: None,
            write: None,
            read_sequence: 0,
            write_sequence: 0,
            inbox: Vec::new(),
            session_id: [0; 32],
            strict,
        }
    }

    fn packet(&mut self, payload: &[u8]) -> Vec<u8> {
        // Plaintext to 8 bytes, as OpenSSH pads it, and the cipher's 16 once there are keys.
        let block = if self.write.is_some() { BLOCK } else { PLAIN_BLOCK };
        let mut padding = block - (5 + payload.len()) % block;
        if padding < 4 {
            padding += block;
        }
        let length = 1 + payload.len() + padding;
        let mut out = (length as u32).to_be_bytes().to_vec();
        out.push(padding as u8);
        out.extend_from_slice(payload);
        out.extend(core::iter::repeat_n(0, padding));
        if let Some(write) = self.write.as_mut() {
            let tag = write.mac(self.write_sequence, &out);
            write.apply(&mut out);
            out.extend_from_slice(&tag);
        }
        self.write_sequence = self.write_sequence.wrapping_add(1);
        out
    }

    /// The server's packets' payloads, from what it's sent.
    fn take(&mut self, server: &mut Server<'_, Vec<u8>>) -> Vec<Vec<u8>> {
        self.inbox.extend_from_slice(server.outgoing());
        let length = server.outgoing().len();
        server.sent(length);
        let mut payloads = Vec::new();
        loop {
            if self.inbox.starts_with(b"SSH-") {
                let end = self.inbox.iter().position(|b| *b == b'\n').unwrap();
                self.inbox.drain(..=end);
                continue;
            }
            if self.inbox.len() < BLOCK {
                return payloads;
            }
            let mut first: [u8; 16] = self.inbox[..16].try_into().unwrap();
            if let Some(read) = self.read.as_mut() {
                // Decrypting the first block moves the counter, so on a copy of the protection.
                let mut peek = Protection {
                    aes: read.aes.clone(),
                    counter: read.counter,
                    mac_key: read.mac_key,
                };
                peek.apply(&mut first);
            }
            let length = u32::from_be_bytes(first[..4].try_into().unwrap()) as usize;
            let mac = if self.read.is_some() { MAC_LEN } else { 0 };
            if self.inbox.len() < 4 + length + mac {
                return payloads;
            }
            let mut packet: Vec<u8> = self.inbox.drain(..4 + length + mac).collect();
            if let Some(read) = self.read.as_mut() {
                read.apply(&mut packet[..4 + length]);
                assert_eq!(
                    read.mac(self.read_sequence, &packet[..4 + length]),
                    packet[4 + length..]
                );
            }
            self.read_sequence = self.read_sequence.wrapping_add(1);
            let padding = usize::from(packet[4]);
            let payload = packet[5..4 + length - padding].to_vec();
            if payload[0] == MSG_NEWKEYS && self.strict {
                self.read_sequence = 0;
            }
            payloads.push(payload);
        }
    }

    /// The version and the key exchange, up to both NEWKEYS: what the client sent for them.
    fn key_exchange(&mut self, server: &mut Server<'_, Vec<u8>>, recorder: &mut Recorder) {
        let version = b"SSH-2.0-TestClient";
        let mut hello = version.to_vec();
        hello.extend_from_slice(b"\r\n");
        let mut kexinit = vec![MSG_KEXINIT];
        kexinit.extend_from_slice(&[3; 16]);
        for list in [
            if self.strict {
                &b"curve25519-sha256,kex-strict-c-v00@openssh.com"[..]
            } else {
                &b"curve25519-sha256"[..]
            },
            b"ssh-ed25519",
            b"aes128-ctr",
            b"aes128-ctr",
            b"hmac-sha2-256",
            b"hmac-sha2-256",
            b"none",
            b"none",
            b"",
            b"",
        ] {
            kexinit.extend_from_slice(&(list.len() as u32).to_be_bytes());
            kexinit.extend_from_slice(list);
        }
        kexinit.extend_from_slice(&[0, 0, 0, 0, 0]);
        hello.extend(self.packet(&kexinit));
        let secret = SecretKey::from_bytes([5; 32]);
        let mut init = vec![MSG_KEX_ECDH_INIT, 0, 0, 0, 32];
        init.extend_from_slice(&secret.public_key());
        hello.extend(self.packet(&init));
        assert_eq!(server.receive(&hello, recorder), Ok(hello.len()));
        let payloads = self.take(server);
        let server_kexinit = &payloads[0];
        assert_eq!(server_kexinit[0], MSG_KEXINIT);
        let reply = &payloads[1];
        assert_eq!(reply[0], MSG_KEX_ECDH_REPLY);
        assert_eq!(payloads[2], [MSG_NEWKEYS]);
        let mut reader = Reader::new(&reply[1..]);
        let blob = reader.string().unwrap();
        let server_public: [u8; 32] = reader.string().unwrap().try_into().unwrap();
        let signature = reader.string().unwrap();
        let shared = secret.diffie_hellman(&server_public).unwrap();
        let mut k = [0; 37];
        let k_length = wire::mpint_into(&shared, &mut k);
        let mut hash = Sha256::new();
        for part in [
            &version[..],
            VERSION,
            &kexinit,
            server_kexinit,
            blob,
            &secret.public_key(),
            &server_public,
        ] {
            hash.update(&(part.len() as u32).to_be_bytes());
            hash.update(part);
        }
        hash.update(&k[..k_length]);
        let h = hash.finish();
        // The host key signed it.
        let host = public_key_of(blob).unwrap();
        let mut sig = Reader::new(signature);
        assert_eq!(sig.string().unwrap(), HOST_KEY);
        ed25519::verify(&host, &h, sig.string().unwrap().try_into().unwrap()).unwrap();
        self.session_id = h;
        let key = |letter| derive(&k[..k_length], &h, letter, &h);
        self.read = Some(Protection::new(&key(b'D'), &key(b'B'), &key(b'F')));
        let newkeys = self.packet(&[MSG_NEWKEYS]);
        if self.strict {
            self.write_sequence = 0;
        }
        self.write = Some(Protection::new(&key(b'C'), &key(b'A'), &key(b'E')));
        assert_eq!(server.receive(&newkeys, recorder), Ok(newkeys.len()));
    }

    fn send(
        &mut self,
        server: &mut Server<'_, Vec<u8>>,
        recorder: &mut Recorder,
        payload: &[u8],
    ) -> Result<usize, SshError> {
        let packet = self.packet(payload);
        server.receive(&packet, recorder)
    }
}

fn string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn password_request(user: &[u8], password: &[u8]) -> Vec<u8> {
    let mut request = vec![MSG_USERAUTH_REQUEST];
    string(&mut request, user);
    string(&mut request, b"ssh-connection");
    string(&mut request, b"password");
    request.push(0);
    string(&mut request, password);
    request
}

fn channel_open() -> Vec<u8> {
    let mut open = vec![MSG_CHANNEL_OPEN];
    string(&mut open, b"session");
    open.extend_from_slice(&5u32.to_be_bytes());
    open.extend_from_slice(&100u32.to_be_bytes());
    open.extend_from_slice(&50u32.to_be_bytes());
    open
}

fn exec(command: &[u8]) -> Vec<u8> {
    let mut request = vec![MSG_CHANNEL_REQUEST, 0, 0, 0, 0];
    string(&mut request, b"exec");
    request.push(1);
    string(&mut request, command);
    request
}

struct Setup {
    keys: [[u8; 32]; 1],
    host: ed25519::SigningKey,
}

impl Setup {
    fn new() -> Self {
        Self {
            keys: [user_key().public_key()],
            host: host_key(),
        }
    }

    fn server<'a>(&'a self, users: &'a [User<'a>]) -> Server<'a, Vec<u8>> {
        Server::new(
            ServerConfig {
                host_key: &self.host,
                users,
                max_auth_tries: 3,
            },
            [1; 48],
            Buffers {
                // Bigger than any packet may be, so that it's the length that's checked, not the room.
                rx: vec![0; 2 * MAX_PACKET],
                tx: vec![0; 8192],
            },
        )
    }

    fn users(&self) -> [User<'_>; 1] {
        [User {
            name: b"admin",
            password: Some(PASSWORD),
            keys: &self.keys,
        }]
    }
}

/// Up to a session's channel, by password.
fn logged_in<'a>(
    setup: &'a Setup,
    users: &'a [User<'a>],
    recorder: &mut Recorder,
    strict: bool,
) -> (Server<'a, Vec<u8>>, Client) {
    let mut server = setup.server(users);
    let mut client = Client::new(strict);
    client.key_exchange(&mut server, recorder);
    let mut request = vec![MSG_SERVICE_REQUEST];
    string(&mut request, b"ssh-userauth");
    client.send(&mut server, recorder, &request).unwrap();
    assert_eq!(client.take(&mut server)[0][0], MSG_SERVICE_ACCEPT);
    client
        .send(&mut server, recorder, &password_request(b"admin", PASSWORD))
        .unwrap();
    assert_eq!(client.take(&mut server), vec![vec![MSG_USERAUTH_SUCCESS]]);
    assert_eq!(server.user(), Some(&b"admin"[..]));
    (server, client)
}

#[test]
fn exec_by_password_and_the_answer_held_to_the_window() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    let (mut server, mut client) = logged_in(&setup, &users, &mut recorder, true);
    assert!(server.is_strict());
    client.send(&mut server, &mut recorder, &channel_open()).unwrap();
    assert_eq!(client.take(&mut server)[0][0], MSG_CHANNEL_OPEN_CONFIRMATION);
    client
        .send(&mut server, &mut recorder, &exec(b"kernel uptime"))
        .unwrap();
    assert_eq!(recorder.exec, b"kernel uptime");
    assert_eq!(client.take(&mut server), vec![vec![MSG_CHANNEL_SUCCESS, 0, 0, 0, 5]]);
    // A window of 100 and packets of 50: 200 bytes go as two packets of 50, and no more until it's adjusted.
    let answer = [b'x'; 200];
    assert_eq!(server.send_data(&answer), Ok(50));
    assert_eq!(server.send_data(&answer[50..]), Ok(50));
    assert_eq!(server.send_data(&answer[100..]), Ok(0));
    let mut adjust = vec![MSG_CHANNEL_WINDOW_ADJUST, 0, 0, 0, 0];
    adjust.extend_from_slice(&1000u32.to_be_bytes());
    client.send(&mut server, &mut recorder, &adjust).unwrap();
    assert_eq!(server.send_data(&answer[100..]), Ok(50));
    server.exit_status(0).unwrap();
    let payloads = client.take(&mut server);
    assert_eq!(payloads.iter().filter(|p| p[0] == MSG_CHANNEL_DATA).count(), 3);
    assert!(payloads.iter().any(|p| p[0] == MSG_CHANNEL_REQUEST));
    assert_eq!(payloads.last().unwrap(), &vec![MSG_CHANNEL_CLOSE, 0, 0, 0, 5]);
    client
        .send(&mut server, &mut recorder, &[MSG_CHANNEL_CLOSE, 0, 0, 0, 0])
        .unwrap();
    assert!(recorder.closed && !server.has_channel());
}

#[test]
fn wrong_passwords_and_too_many_of_them() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    let mut server = setup.server(&users);
    let mut client = Client::new(false);
    client.key_exchange(&mut server, &mut recorder);
    let mut request = vec![MSG_SERVICE_REQUEST];
    string(&mut request, b"ssh-userauth");
    client.send(&mut server, &mut recorder, &request).unwrap();
    client.take(&mut server);
    // The dummy an unknown user is compared with isn't a way in either.
    for (user, password) in [(&b"admin"[..], &b"hunter3"[..]), (b"root", NO_PASSWORD)] {
        client
            .send(&mut server, &mut recorder, &password_request(user, password))
            .unwrap();
        assert_eq!(client.take(&mut server)[0][0], MSG_USERAUTH_FAILURE);
    }
    assert_eq!(server.user(), None);
    // The third failure is the last.
    assert_eq!(
        client.send(&mut server, &mut recorder, &password_request(b"admin", b"")),
        Err(SshError::Disconnected(DISCONNECT_NO_MORE_AUTH_METHODS))
    );
}

#[test]
fn public_keys_are_asked_about_then_signed() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    let mut server = setup.server(&users);
    let mut client = Client::new(true);
    client.key_exchange(&mut server, &mut recorder);
    let mut request = vec![MSG_SERVICE_REQUEST];
    string(&mut request, b"ssh-userauth");
    client.send(&mut server, &mut recorder, &request).unwrap();
    client.take(&mut server);
    let key = user_key();
    let mut blob = Vec::new();
    string(&mut blob, HOST_KEY);
    string(&mut blob, &key.public_key());
    let query = |signature: Option<&[u8]>| {
        let mut request = vec![MSG_USERAUTH_REQUEST];
        string(&mut request, b"admin");
        string(&mut request, b"ssh-connection");
        string(&mut request, b"publickey");
        request.push(u8::from(signature.is_some()));
        string(&mut request, HOST_KEY);
        string(&mut request, &blob);
        if let Some(signature) = signature {
            let mut sig = Vec::new();
            string(&mut sig, HOST_KEY);
            string(&mut sig, signature);
            string(&mut request, &sig);
        }
        request
    };
    client.send(&mut server, &mut recorder, &query(None)).unwrap();
    assert_eq!(client.take(&mut server)[0][0], MSG_USERAUTH_PK_OK);
    // Signed over the request with the session id in front, as RFC 4252 §7 has it.
    let mut signed = Vec::new();
    string(&mut signed, &client.session_id);
    signed.push(MSG_USERAUTH_REQUEST);
    string(&mut signed, b"admin");
    string(&mut signed, b"ssh-connection");
    string(&mut signed, b"publickey");
    signed.push(1);
    string(&mut signed, HOST_KEY);
    string(&mut signed, &blob);
    // A signature of something else first.
    let wrong = key.sign(b"something else");
    client.send(&mut server, &mut recorder, &query(Some(&wrong))).unwrap();
    assert_eq!(client.take(&mut server)[0][0], MSG_USERAUTH_FAILURE);
    let right = key.sign(&signed);
    client.send(&mut server, &mut recorder, &query(Some(&right))).unwrap();
    assert_eq!(client.take(&mut server), vec![vec![MSG_USERAUTH_SUCCESS]]);
}

#[test]
fn nothing_of_the_connection_protocol_before_authentication() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    let mut server = setup.server(&users);
    let mut client = Client::new(false);
    client.key_exchange(&mut server, &mut recorder);
    let mut request = vec![MSG_SERVICE_REQUEST];
    string(&mut request, b"ssh-userauth");
    client.send(&mut server, &mut recorder, &request).unwrap();
    client.take(&mut server);
    assert_eq!(
        client.send(&mut server, &mut recorder, &channel_open()),
        Err(SshError::Disconnected(DISCONNECT_PROTOCOL_ERROR))
    );
    assert!(!server.has_channel());
}

#[test]
fn a_bad_mac_ends_the_connection() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    let mut server = setup.server(&users);
    let mut client = Client::new(false);
    client.key_exchange(&mut server, &mut recorder);
    let mut request = vec![MSG_SERVICE_REQUEST];
    string(&mut request, b"ssh-userauth");
    let mut packet = client.packet(&request);
    let last = packet.len() - 1;
    packet[last] ^= 1;
    assert_eq!(
        server.receive(&packet, &mut recorder),
        Err(SshError::Disconnected(DISCONNECT_MAC_ERROR))
    );
    // And a bit of the ciphertext, the MAC as it was.
    let mut server = setup.server(&users);
    let mut client = Client::new(false);
    client.key_exchange(&mut server, &mut recorder);
    let mut packet = client.packet(&request);
    packet[20] ^= 1;
    assert_eq!(
        server.receive(&packet, &mut recorder),
        Err(SshError::Disconnected(DISCONNECT_MAC_ERROR))
    );
}

#[test]
fn packet_lengths_are_bounded_before_anything_else() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    // 35004 is the first length past the most that is a whole number of blocks.
    for length in [MAX_PACKET as u32 + 4, 0x7fff_fffc, 8] {
        let mut server = setup.server(&users);
        let mut data = b"SSH-2.0-x\r\n".to_vec();
        data.extend_from_slice(&length.to_be_bytes());
        data.extend_from_slice(&[4; 12]);
        assert_eq!(
            server.receive(&data, &mut recorder),
            Err(SshError::Disconnected(DISCONNECT_PROTOCOL_ERROR)),
            "{length}"
        );
    }
    // Not a whole number of blocks, and padding of less than 4.
    for (length, padding) in [(13u32, 4u8), (12, 3)] {
        let mut server = setup.server(&users);
        let mut data = b"SSH-2.0-x\r\n".to_vec();
        data.extend_from_slice(&length.to_be_bytes());
        data.push(padding);
        data.extend(core::iter::repeat_n(MSG_IGNORE, length as usize - 1));
        assert_eq!(
            server.receive(&data, &mut recorder),
            Err(SshError::Disconnected(DISCONNECT_PROTOCOL_ERROR))
        );
    }
}

/// A KEXINIT, strict or not, with a wrong guess's packet to follow or not, and IGNOREs before or after it: what the
/// server makes of it all.
fn strict_case(strict: bool, before: bool, after: bool, wrong_guess: bool) -> Result<usize, SshError> {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    let mut server = setup.server(&users);
    let mut client = Client::new(strict);
    let mut data = b"SSH-2.0-x\r\n".to_vec();
    if before {
        data.extend(client.packet(&[MSG_IGNORE, 0, 0, 0, 0]));
    }
    let mut kexinit = vec![MSG_KEXINIT];
    kexinit.extend_from_slice(&[3; 16]);
    // A wrong guess is a first choice of key exchange other than what's chosen.
    let kex: &[u8] = match (strict, wrong_guess) {
        (true, true) => b"ecdh-sha2-nistp256,curve25519-sha256,kex-strict-c-v00@openssh.com",
        (true, false) => b"curve25519-sha256,kex-strict-c-v00@openssh.com",
        (false, true) => b"ecdh-sha2-nistp256,curve25519-sha256",
        (false, false) => b"curve25519-sha256",
    };
    for list in [
        kex,
        b"ssh-ed25519",
        b"aes128-ctr",
        b"aes128-ctr",
        b"hmac-sha2-256",
        b"hmac-sha2-256",
        b"none",
        b"none",
        b"",
        b"",
    ] {
        string(&mut kexinit, list);
    }
    kexinit.extend_from_slice(&[u8::from(wrong_guess), 0, 0, 0, 0]);
    data.extend(client.packet(&kexinit));
    if wrong_guess {
        // The guessed exchange's first packet, which isn't this server's, to be ignored.
        data.extend(client.packet(&[MSG_KEX_ECDH_INIT, 0, 0, 0, 1, 9]));
    }
    if after {
        data.extend(client.packet(&[MSG_IGNORE, 0, 0, 0, 0]));
    }
    server.receive(&data, &mut recorder)
}

#[test]
fn strict_kex_takes_nothing_else_before_newkeys() {
    let refused = Err(SshError::Disconnected(DISCONNECT_PROTOCOL_ERROR));
    // Not strict: IGNOREs and a wrong guess's packet are all fine.
    assert!(strict_case(false, true, true, false).is_ok());
    assert!(strict_case(false, false, false, true).is_ok());
    // Strict: anything before the KEXINIT, found out at the KEXINIT; anything after; a wrong guess.
    assert!(strict_case(true, false, false, false).is_ok());
    assert_eq!(strict_case(true, true, false, false), refused);
    assert_eq!(strict_case(true, false, true, false), refused);
    assert_eq!(strict_case(true, false, false, true), refused);
}

#[test]
fn data_past_the_window_ends_the_connection() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    let (mut server, mut client) = logged_in(&setup, &users, &mut recorder, false);
    client.send(&mut server, &mut recorder, &channel_open()).unwrap();
    client.take(&mut server);
    // Half the window is given back once it's used.
    let chunk = vec![b'a'; CHANNEL_MAX_PACKET as usize];
    for _ in 0..3 {
        let mut data = vec![MSG_CHANNEL_DATA, 0, 0, 0, 0];
        string(&mut data, &chunk);
        client.send(&mut server, &mut recorder, &data).unwrap();
    }
    assert_eq!(recorder.data.len(), 3 * chunk.len());
    let adjusted: u32 = client
        .take(&mut server)
        .iter()
        .filter(|p| p[0] == MSG_CHANNEL_WINDOW_ADJUST)
        .map(|p| u32::from_be_bytes(p[5..9].try_into().unwrap()))
        .sum();
    assert_eq!(adjusted, 3 * CHANNEL_MAX_PACKET);
    // A packet bigger than this end said it'd take.
    let mut data = vec![MSG_CHANNEL_DATA, 0, 0, 0, 0];
    string(&mut data, &vec![b'b'; CHANNEL_MAX_PACKET as usize + 1]);
    assert_eq!(
        client.send(&mut server, &mut recorder, &data),
        Err(SshError::Disconnected(DISCONNECT_PROTOCOL_ERROR))
    );
}

#[test]
fn mpints_are_shortest_and_positive() {
    let mut out = [0; 37];
    let mut value = [0u8; 32];
    value[31] = 1;
    let length = wire::mpint_into(&value, &mut out);
    assert_eq!(&out[..length], &[0, 0, 0, 1, 1]);
    value[0] = 0x80;
    let length = wire::mpint_into(&value, &mut out);
    assert_eq!(&out[..6], &[0, 0, 0, 33, 0, 0x80]);
    assert_eq!(length, 37);
    let length = wire::mpint_into(&[0; 32], &mut out);
    assert_eq!(&out[..length], &[0, 0, 0, 0]);
}

/// Before keys, a packet is a whole number of 8-byte blocks, not 16 (RFC 4253 §6); after, of the cipher's.
#[test]
fn plaintext_packets_are_in_blocks_of_8() {
    let setup = Setup::new();
    let users = setup.users();
    let mut recorder = Recorder::default();
    // An IGNORE of 20 bytes of packet: 4 + 20 is 24, a multiple of 8 and not of 16.
    let mut ignore = b"SSH-2.0-x\r\n".to_vec();
    ignore.extend_from_slice(&20u32.to_be_bytes());
    ignore.push(4);
    ignore.extend(core::iter::repeat_n(MSG_IGNORE, 15));
    ignore.extend_from_slice(&[0; 4]);
    let mut server = setup.server(&users);
    assert_eq!(server.receive(&ignore, &mut recorder), Ok(ignore.len()));
    assert_eq!(server.error(), None);
    // The server's own KEXINIT went the same way, after its version line.
    let at = VERSION.len() + 2;
    let length = u32::from_be_bytes(server.outgoing()[at..at + 4].try_into().unwrap()) as usize;
    assert_eq!((4 + length) % PLAIN_BLOCK, 0);
    // After the key exchange, 24 isn't a whole number of the cipher's blocks.
    let mut server = setup.server(&users);
    let mut client = Client::new(false);
    client.key_exchange(&mut server, &mut recorder);
    let mut bad = 20u32.to_be_bytes().to_vec();
    bad.extend(core::iter::repeat_n(0, 12 + MAC_LEN + 8));
    client.write.as_mut().unwrap().apply(&mut bad[..16]);
    assert_eq!(
        server.receive(&bad, &mut recorder),
        Err(SshError::Disconnected(DISCONNECT_PROTOCOL_ERROR))
    );
}
