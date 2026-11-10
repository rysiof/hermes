// An endpoint's user for tests/ipc_service: what it's told, kept for whoever's waiting. Included by each image,
// as `inbox!(NAME)`, which makes a `NAME` module with a receiver of its own.

macro_rules! inbox {
    ($name:ident) => {
        mod $name {
            extern crate alloc;
            use alloc::collections::VecDeque;
            use alloc::vec::Vec;
            use hermes::ipc_service::Receiver;
            use hermes::sync::{Locked, Semaphore};
            use hermes::time::Timeout;

            pub static BOUND: Semaphore = Semaphore::new(0, 100);
            pub static UNBOUND: Semaphore = Semaphore::new(0, 100);
            pub static GOT: Semaphore = Semaphore::new(0, 10_000);
            static MESSAGES: Locked<VecDeque<Vec<u8>>> = Locked::new(VecDeque::new());

            pub struct Inbox;

            impl Receiver for Inbox {
                fn bound(&self) {
                    BOUND.give();
                }
                fn unbound(&self) {
                    UNBOUND.give();
                }
                fn received(&self, data: &[u8]) {
                    MESSAGES.lock(Timeout::Forever).unwrap().push_back(data.to_vec());
                    GOT.give();
                }
                fn error(&self, message: &str) {
                    panic!("the IPC service says: {message}");
                }
            }

            pub static INBOX: Inbox = Inbox;

            /// The next message, waiting up to `millis` for it.
            pub fn next(millis: u64) -> Option<Vec<u8>> {
                GOT.take(Timeout::from_millis(millis)).ok()?;
                MESSAGES.lock(Timeout::Forever).unwrap().pop_front()
            }
        }
    };
}
