//! How an app talks to the key-value service, without minding that it might be replaced while it does.

use crate::protocol::{self, MAX_REPLY, MAX_REQUEST, Request, Status};
use hermes_user::{Error, Handle};

pub struct Kv {
    service: Option<Handle>,
}

impl Kv {
    pub const fn new() -> Self {
        Self { service: None }
    }

    /// Asks, until there's an answer. A service that's frozen for an upgrade is waited out, and one
    /// that's gone is looked for again, under the same name, which its next version takes.
    pub fn call(&mut self, request: Request, reply: &mut [u8; MAX_REPLY]) -> usize {
        let mut bytes = [0; MAX_REQUEST];
        let len = request.encode(&mut bytes);
        loop {
            let service = match self.service {
                Some(service) => service,
                None => match hermes_user::service_lookup(protocol::SERVICE) {
                    Ok(service) => *self.service.insert(service),
                    Err(_) => {
                        hermes_user::sleep(1);
                        continue;
                    }
                },
            };
            match hermes_user::ipc_call(service, &bytes[..len], reply) {
                Ok(answer) if protocol::decode_value(&reply[..answer]) == Err(Status::Frozen) => hermes_user::sleep(1),
                Ok(answer) => return answer,
                Err(Error::ServiceGone | Error::BadHandle | Error::NotFound) => self.service = None,
                Err(error) => panic!("the service said {:?}", error),
            }
        }
    }

    pub fn value(&mut self, request: Request) -> Result<u32, Status> {
        let mut reply = [0; MAX_REPLY];
        let len = self.call(request, &mut reply);
        protocol::decode_value(&reply[..len])
    }
}
