//! A list of kernel objects, by kind, with their statistics: Zephyr's `OBJ_CORE` and `OBJ_CORE_STATS`.
//! Something can walk over everything that's been enrolled without knowing what it all is.
//!
//! ```ignore
//! static INBOX: MsgQueue<u32, 8> = MsgQueue::new();
//! obj_core::register("inbox", &INBOX)?;
//! obj_core::for_each(Some(ObjKind::Queue), |entry| println!("{}: {:?}", entry.name, entry.stats));
//! ```
//!
//! Zephyr's objects enrol themselves in their init functions. A static here hasn't got one, since it's
//! all done at compile time, so **enrolling is by calling [`register`]**: nothing's listed by
//! itself. No object has a new field for this, and what it reports comes from what it's already got.
//! Peaks are only where the object already keeps one.

use crate::lock::{KCell, KernelGuard};

const MOST: usize = hermes_config::OBJ_CORE_MAX as usize;

/// The kinds there are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ObjKind {
    Semaphore,
    Mutex,
    /// `MsgQueue`, `Queue`, `Stack`, `Fifo` and `Lifo`.
    Queue,
    Slab,
    MemBlocks,
    Mailbox,
    Thread,
}

/// What an object has to say for itself. For a queue or a pool, how much of it's in use. For a
/// semaphore, how many units there are. For a mutex, whether it's held. For a thread, how much stack it's
/// used, which needs `CONFIG_INIT_STACKS`, and its CPU time in `cycles`, which needs `CONFIG_THREAD_RUNTIME_STATS`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ObjStats {
    pub used: usize,
    /// How many there's room for. None means no limit.
    pub capacity: Option<usize>,
    /// The most that have been in use, if it's something that's kept.
    pub peak: Option<usize>,
    pub cycles: Option<u64>,
}

/// Something that can be enrolled.
pub trait KernelObject: Sync {
    fn kind(&'static self) -> ObjKind;
    fn stats(&'static self) -> ObjStats;
}

/// Why something wasn't enrolled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ObjError {
    /// All of `CONFIG_OBJ_CORE_MAX` are taken.
    Full,
    /// It's on the list already, or for [`unregister`], isn't.
    Wrong,
}

#[derive(Clone, Copy)]
struct Slot {
    name: &'static str,
    object: &'static dyn KernelObject,
}

// SAFETY: every object is `Sync` and static, so a reference to one can be anywhere.
unsafe impl Send for Slot {}

static TABLE: KCell<[Option<Slot>; MOST]> = KCell::new([None; MOST]);

fn same(a: &'static dyn KernelObject, b: &'static dyn KernelObject) -> bool {
    core::ptr::addr_eq(a, b)
}

/// Adds an object to the list.
pub fn register(name: &'static str, object: &'static dyn KernelObject) -> Result<(), ObjError> {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    if table.iter().flatten().any(|slot| same(slot.object, object)) {
        return Err(ObjError::Wrong);
    }
    let free = table.iter_mut().find(|slot| slot.is_none()).ok_or(ObjError::Full)?;
    *free = Some(Slot { name, object });
    Ok(())
}

/// Takes an object off the list.
pub fn unregister(object: &'static dyn KernelObject) -> Result<(), ObjError> {
    let mut guard = KernelGuard::lock();
    let slot = TABLE
        .get(&mut guard.token)
        .iter_mut()
        .find(|slot| slot.is_some_and(|s| same(s.object, object)))
        .ok_or(ObjError::Wrong)?;
    *slot = None;
    Ok(())
}

/// One object on the list, as of when it was looked at.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub name: &'static str,
    pub kind: ObjKind,
    pub stats: ObjStats,
}

/// Calls `f` for everything on the list, of one kind or all, in the order of the table. Each object's
/// numbers are right when taken, but they aren't all from one moment, as interrupts aren't masked the
/// whole way through, and `f` can take as long as it likes.
pub fn for_each(kind: Option<ObjKind>, mut f: impl FnMut(&Entry)) {
    for index in 0..MOST {
        let slot = {
            let mut guard = KernelGuard::lock();
            TABLE.get(&mut guard.token)[index]
        };
        let Some(slot) = slot else {
            continue;
        };
        let this_kind = slot.object.kind();
        if kind.is_none_or(|kind| kind == this_kind) {
            f(&Entry {
                name: slot.name,
                kind: this_kind,
                stats: slot.object.stats(),
            });
        }
    }
}

mod impls {
    use super::*;
    use crate::mem_blocks::MemBlocks;
    use crate::sync::{Fifo, Lifo, MemSlab, MsgQueue, Queue, Semaphore, Stack};

    impl KernelObject for Semaphore {
        fn kind(&'static self) -> ObjKind {
            ObjKind::Semaphore
        }

        fn stats(&'static self) -> ObjStats {
            ObjStats {
                used: self.count() as usize,
                ..ObjStats::default()
            }
        }
    }

    macro_rules! bounded_queue {
        ($($name:ident),+) => { $(
            impl<T: Copy + Send + 'static, const N: usize> KernelObject for $name<T, N> {
                fn kind(&'static self) -> ObjKind {
                    ObjKind::Queue
                }

                fn stats(&'static self) -> ObjStats {
                    ObjStats { used: self.len(), capacity: Some(N), ..ObjStats::default() }
                }
            }
        )+ };
    }

    bounded_queue!(MsgQueue, Queue, Stack);

    macro_rules! unbounded_queue {
        ($($name:ident),+) => { $(
            impl<T: Send + 'static> KernelObject for $name<T> {
                fn kind(&'static self) -> ObjKind {
                    ObjKind::Queue
                }

                fn stats(&'static self) -> ObjStats {
                    ObjStats { used: self.len(), ..ObjStats::default() }
                }
            }
        )+ };
    }

    unbounded_queue!(Fifo, Lifo);

    impl<T: Send + 'static, const N: usize> KernelObject for MemSlab<T, N> {
        fn kind(&'static self) -> ObjKind {
            ObjKind::Slab
        }

        fn stats(&'static self) -> ObjStats {
            ObjStats {
                used: N - self.available(),
                capacity: Some(N),
                ..ObjStats::default()
            }
        }
    }

    impl<const SIZE: usize, const BYTES: usize, const W: usize> KernelObject for MemBlocks<SIZE, BYTES, W> {
        fn kind(&'static self) -> ObjKind {
            ObjKind::MemBlocks
        }

        fn stats(&'static self) -> ObjStats {
            let stats = MemBlocks::stats(self);
            ObjStats {
                used: stats.allocated,
                capacity: Some(stats.allocated + stats.free),
                peak: Some(stats.peak),
                cycles: None,
            }
        }
    }

    #[cfg(CONFIG_MULTITHREADING)]
    impl KernelObject for crate::sync::Mutex {
        fn kind(&'static self) -> ObjKind {
            ObjKind::Mutex
        }

        fn stats(&'static self) -> ObjStats {
            ObjStats {
                used: usize::from(self.holder().is_some()),
                capacity: Some(1),
                ..ObjStats::default()
            }
        }
    }

    #[cfg(CONFIG_MULTITHREADING)]
    impl<const A: usize> KernelObject for crate::sync::Mailbox<A> {
        fn kind(&'static self) -> ObjKind {
            ObjKind::Mailbox
        }

        fn stats(&'static self) -> ObjStats {
            ObjStats {
                used: self.async_waiting(),
                capacity: Some(A),
                ..ObjStats::default()
            }
        }
    }

    #[cfg(CONFIG_MULTITHREADING)]
    impl KernelObject for crate::thread::Thread {
        fn kind(&'static self) -> ObjKind {
            ObjKind::Thread
        }

        fn stats(&'static self) -> ObjStats {
            #[allow(unused_mut)]
            let mut stats = ObjStats::default();
            #[cfg(any(CONFIG_INIT_STACKS, CONFIG_THREAD_RUNTIME_STATS))]
            if let Some(id) = self.id() {
                #[cfg(CONFIG_INIT_STACKS)]
                if let (Some(info), Some(unused)) = (crate::thread::stack_info(id), crate::thread::stack_unused(id)) {
                    stats.used = info.size - unused;
                    stats.capacity = Some(info.size);
                }
                #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
                {
                    stats.cycles = crate::thread::runtime_stats(id).map(|usage| usage.total);
                }
            }
            stats
        }
    }
}
