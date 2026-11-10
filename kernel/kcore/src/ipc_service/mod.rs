//! Zephyr's IPC service: endpoints between processors, over backends that each decide how messages cross shared
//! memory. What the backends decide is here, with no memory or mailbox in sight; `hermes::ipc_service` has the
//! instances, their thread and the endpoints' callbacks. See docs/DESIGN.md §7.65.
//!
//! Not to be confused with `hermes::ipc`, which is Hermes's own rendezvous between domains in one image.

pub mod icmsg;
pub mod pbuf;
pub mod rpmsg;
