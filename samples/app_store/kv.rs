//! The key-value service, as both its versions have it. A newer one says so, and that's all it does differently.

use crate::protocol::{self, MAX_ENTRIES, MAX_KEY, MAX_REPLY, MAX_REQUEST, Request, Status};

#[derive(Clone, Copy)]
struct Entry {
    key: [u8; MAX_KEY],
    len: usize,
    value: u32,
}

impl Entry {
    fn key(&self) -> &str {
        core::str::from_utf8(&self.key[..self.len]).unwrap_or("?")
    }
}

struct Store {
    entries: [Option<Entry>; MAX_ENTRIES],
    frozen: bool,
}

impl Store {
    fn find(&mut self, key: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().flatten().find(|entry| entry.key() == key)
    }

    fn add(&mut self, key: &str, amount: u32) -> Result<u32, Status> {
        if self.frozen {
            return Err(Status::Frozen);
        }
        if let Some(entry) = self.find(key) {
            entry.value = entry.value.wrapping_add(amount);
            return Ok(entry.value);
        }
        let free = self
            .entries
            .iter_mut()
            .find(|entry| entry.is_none())
            .ok_or(Status::Full)?;
        let mut entry = Entry {
            key: [0; MAX_KEY],
            len: key.len().min(MAX_KEY),
            value: amount,
        };
        entry.key[..entry.len].copy_from_slice(&key.as_bytes()[..entry.len]);
        *free = Some(entry);
        Ok(amount)
    }

    fn answer(&mut self, request: Option<Request>, version: u32, reply: &mut [u8; MAX_REPLY]) -> usize {
        let (status, value) = match request {
            Some(Request::Get(key)) => match self.find(key) {
                Some(entry) => (Status::Ok, entry.value),
                None => (Status::Missing, 0),
            },
            Some(Request::Add(key, amount)) => match self.add(key, amount) {
                Ok(value) => (Status::Ok, value),
                Err(status) => (status, 0),
            },
            Some(Request::Freeze) => {
                self.frozen = true;
                (Status::Ok, 0)
            }
            Some(Request::Dump) => {
                let entries = self.entries.iter().flatten().map(|entry| (entry.key(), entry.value));
                return protocol::encode_dump(entries, reply);
            }
            Some(Request::Version) => (Status::Ok, version),
            None => (Status::Malformed, 0),
        };
        protocol::encode_value(status, value, reply)
    }
}

/// Registers the service and answers it, for as long as the module is loaded.
pub fn serve(version: u32) {
    let service = hermes_user::service_register(protocol::SERVICE).unwrap();
    hermes_user::uprintln!("[kv] version {} serving", version);
    let mut store = Store {
        entries: [None; MAX_ENTRIES],
        frozen: false,
    };
    let (mut request, mut reply) = ([0; MAX_REQUEST], [0; MAX_REPLY]);
    loop {
        let Ok(received) = hermes_user::ipc_receive(service, &mut request) else {
            continue;
        };
        let len = store.answer(Request::decode(&request[..received.request_len]), version, &mut reply);
        let _ = hermes_user::ipc_reply(received.token, &reply[..len]);
    }
}
