//! The entropy device: a queue of buffers that come back with random bytes in them. It's Zephyr's
//! `drivers/entropy/entropy_virtio.c`. What it says it wrote is all that gets handed over.

use super::queue::{Buffer, SplitQueue, rings_size};
use super::{DEVICE_RNG, SharedMemory, Transport, VirtioError, add_queue, begin, finish, wait_used};

const QUEUE: u16 = 0;
const QUEUE_SIZE: usize = 8;
const BUFFER_OFFSET: usize = rings_size(QUEUE_SIZE);
const BUFFER_SIZE: usize = 256;
/// A device may keep answering with nothing, but not for ever.
const EMPTY_ANSWERS: u32 = 64;

/// How much shared memory one needs.
pub const MEMORY: usize = BUFFER_OFFSET + BUFFER_SIZE;

/// A random number device, up and running.
pub struct VirtioRng<T, M> {
    transport: T,
    memory: M,
    queue: SplitQueue<QUEUE_SIZE>,
}

impl<T: Transport, M: SharedMemory> VirtioRng<T, M> {
    /// Takes a device from reset to ready. Anything it was doing before is forgotten.
    pub fn new(mut transport: T, mut memory: M) -> Result<Self, VirtioError> {
        if transport.device_id() != DEVICE_RNG {
            return Err(VirtioError::NotFound);
        }
        if memory.size() < MEMORY {
            return Err(VirtioError::BadBuffer);
        }
        begin(&mut transport, 0)?;
        let queue = add_queue(&mut transport, &mut memory, QUEUE, 0)?;
        finish(&mut transport);
        Ok(Self {
            transport,
            memory,
            queue,
        })
    }

    /// Fills a buffer entirely, from as many requests as that takes.
    pub fn fill(&mut self, out: &mut [u8]) -> Result<(), VirtioError> {
        let mut filled = 0;
        let mut empty = 0;
        while filled < out.len() {
            let chunk = (out.len() - filled).min(BUFFER_SIZE);
            let got = self
                .request(&mut out[filled..filled + chunk])
                .inspect_err(|_| self.stop())?;
            if got == 0 {
                empty += 1;
                if empty == EMPTY_ANSWERS {
                    self.stop();
                    return Err(VirtioError::Device);
                }
            }
            filled += got;
        }
        Ok(())
    }

    fn request(&mut self, out: &mut [u8]) -> Result<usize, VirtioError> {
        // Neither what a device claims to have written nor the rest should turn out to be what
        // came last time, which somebody may be keeping secret.
        self.memory.write(BUFFER_OFFSET, &[0; BUFFER_SIZE][..out.len()]);
        let buffer = Buffer {
            offset: BUFFER_OFFSET,
            len: out.len() as u32,
            device_writes: true,
        };
        let head = self.queue.add(&mut self.memory, &[buffer])?;
        if self.queue.should_notify(&self.memory) {
            self.transport.notify(QUEUE);
        }
        let used = wait_used::<T, M, QUEUE_SIZE>(&mut self.queue, &self.memory)?;
        // The queue holds a length to what the chain it names could take, so an answer for another
        // chain than this one, which only one in flight beside it could be, says nothing of `out`.
        if used.head != head || used.len as usize > out.len() {
            return Err(self.queue.break_queue());
        }
        let got = used.len as usize;
        self.memory.read(BUFFER_OFFSET, &mut out[..got]);
        self.memory.write(BUFFER_OFFSET, &[0; BUFFER_SIZE][..out.len()]);
        Ok(got)
    }

    /// Gives up on the device, and resets it so that it leaves the memory alone from here on.
    fn stop(&mut self) {
        self.queue.break_queue();
        self.transport.set_status(0);
    }
}

#[cfg(test)]
mod mod_scenarios {
    use super::super::model::{Lie, ModelMemory, Personality, Shared, new_device};
    use super::super::{F_VERSION_1, VirtioError};
    use super::{MEMORY, VirtioRng};
    use crate::virtio::Transport;
    use std::vec;

    fn device() -> Shared {
        new_device(
            4,
            F_VERSION_1,
            vec![],
            Personality::Rng { next: 1, limit: None },
            MEMORY,
        )
    }

    fn start<T: Transport>(state: &Shared, make: fn(&Shared) -> T) -> VirtioRng<T, ModelMemory> {
        VirtioRng::new(make(state), ModelMemory(state.clone())).unwrap()
    }

    pub fn fills_exactly_what_was_asked_for<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        for len in [0, 1, 3, 255, 256, 257, 1000, 4096] {
            let mut out = vec![0; len + 4];
            rng.fill(&mut out[..len]).unwrap();
            assert_eq!(&out[len..], &[0; 4], "wrote past the end, for {len}");
        }
        assert_eq!(state.borrow().notified_with_unfenced_writes, 0);
    }

    pub fn takes_bytes_in_order_from_several_requests<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        let mut out = vec![0; 1000];
        rng.fill(&mut out).unwrap();
        for (index, byte) in out.iter().enumerate() {
            assert_eq!(*byte, (index + 1) as u8);
        }
    }

    pub fn only_what_the_device_wrote_is_taken<T: Transport>(make: fn(&Shared) -> T) {
        let state = new_device(
            4,
            F_VERSION_1,
            vec![],
            Personality::Rng {
                next: 1,
                limit: Some(7),
            },
            MEMORY,
        );
        let mut rng = start(&state, make);
        let mut out = vec![0; 100];
        rng.fill(&mut out).unwrap();
        for (index, byte) in out.iter().enumerate() {
            assert_eq!(*byte, (index + 1) as u8);
        }
    }

    pub fn a_device_with_nothing_to_give_ends_in_an_error<T: Transport>(make: fn(&Shared) -> T) {
        let state = new_device(
            4,
            F_VERSION_1,
            vec![],
            Personality::Rng {
                next: 1,
                limit: Some(0),
            },
            MEMORY,
        );
        let mut rng = start(&state, make);
        assert_eq!(rng.fill(&mut [0; 8]), Err(VirtioError::Device));
        assert_eq!(rng.fill(&mut [0; 8]), Err(VirtioError::Broken));
    }

    pub fn a_length_too_long_stops_the_device<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        state.borrow_mut().lie = Lie::Len(100);
        let resets = state.borrow().resets;
        assert_eq!(rng.fill(&mut [0; 8]), Err(VirtioError::Corrupt));
        assert_eq!(state.borrow().resets, resets + 1);
        assert_eq!(rng.fill(&mut [0; 8]), Err(VirtioError::Broken));
    }

    pub fn an_answer_for_another_request_is_refused<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        // Another request in flight, a longer one, as only a second caller inside at once could leave.
        let other = super::Buffer {
            offset: super::BUFFER_OFFSET,
            len: 64,
            device_writes: true,
        };
        rng.queue.add(&mut rng.memory, &[other]).unwrap();
        let mut out = [0; 8];
        assert_eq!(rng.fill(&mut out), Err(VirtioError::Corrupt));
        assert_eq!(rng.fill(&mut out), Err(VirtioError::Broken));
    }

    pub fn nothing_is_handed_over_from_a_refused_answer<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        state.borrow_mut().lie = Lie::Id(7);
        let mut out = [0; 8];
        assert!(rng.fill(&mut out).is_err());
        assert_eq!(out, [0; 8]);
    }

    pub fn old_output_isnt_left_in_shared_memory<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        rng.fill(&mut [0; 100]).unwrap();
        let bytes = state.borrow();
        assert!(bytes.memory.bytes()[super::BUFFER_OFFSET..].iter().all(|b| *b == 0));
    }

    pub fn a_silent_device_times_out_and_is_stopped<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        state.borrow_mut().personality = Personality::Silent;
        let resets = state.borrow().resets;
        assert_eq!(rng.fill(&mut [0; 8]), Err(VirtioError::Timeout));
        assert_eq!(state.borrow().resets, resets + 1);
    }

    pub fn a_slow_device_is_waited_for<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        state.borrow_mut().delay = 500;
        let mut out = [0; 4];
        rng.fill(&mut out).unwrap();
        assert_eq!(out, [1, 2, 3, 4]);
    }

    pub fn the_wrong_type_of_device_isnt_taken_on<T: Transport>(make: fn(&Shared) -> T) {
        let state = new_device(2, F_VERSION_1, vec![], Personality::Silent, MEMORY);
        assert!(matches!(
            VirtioRng::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::NotFound)
        ));
    }

    pub fn a_legacy_device_is_refused<T: Transport>(make: fn(&Shared) -> T) {
        let state = new_device(4, 0, vec![], Personality::Silent, MEMORY);
        assert!(matches!(
            VirtioRng::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Unsupported)
        ));
        assert_eq!(
            state.borrow().status & crate::virtio::STATUS_FAILED,
            crate::virtio::STATUS_FAILED
        );
    }

    pub fn refused_features_are_noticed<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().refuse_features = true;
        assert!(matches!(
            VirtioRng::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::FeaturesRefused)
        ));
    }

    pub fn a_queue_the_device_lacks_is_noticed<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().queue_max = [0, 0, 0, 0];
        assert!(matches!(
            VirtioRng::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Unsupported)
        ));
    }

    pub fn only_offered_features_are_taken<T: Transport>(make: fn(&Shared) -> T) {
        let state = new_device(
            4,
            F_VERSION_1 | 1 << 3 | 1 << 28,
            vec![],
            Personality::Rng { next: 1, limit: None },
            MEMORY,
        );
        start(&state, make);
        assert_eq!(state.borrow().accepted, F_VERSION_1);
    }

    pub fn a_small_queue_is_enough<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().queue_max = [1, 1, 0, 0];
        let mut rng = start(&state, make);
        let mut out = vec![0; 1000];
        rng.fill(&mut out).unwrap();
        assert_eq!(out[999], 1000u32 as u8);
    }

    pub fn starting_again_works<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut first = start(&state, make);
        first.fill(&mut [0; 400]).unwrap();
        drop(first);
        let mut again = start(&state, make);
        let mut out = [0; 4];
        again.fill(&mut out).unwrap();
        assert_ne!(out, [0; 4]);
    }

    pub fn wrong_status_after_a_jump_stops_it<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut rng = start(&state, make);
        state.borrow_mut().lie = Lie::Jump(40);
        assert_eq!(rng.fill(&mut [0; 8]), Err(VirtioError::Corrupt));
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::on_both_transports;
    use super::mod_scenarios;

    on_both_transports!(fills_exactly_what_was_asked_for);
    on_both_transports!(takes_bytes_in_order_from_several_requests);
    on_both_transports!(only_what_the_device_wrote_is_taken);
    on_both_transports!(a_device_with_nothing_to_give_ends_in_an_error);
    on_both_transports!(a_length_too_long_stops_the_device);
    on_both_transports!(nothing_is_handed_over_from_a_refused_answer);
    on_both_transports!(an_answer_for_another_request_is_refused);
    on_both_transports!(old_output_isnt_left_in_shared_memory);
    on_both_transports!(a_silent_device_times_out_and_is_stopped);
    on_both_transports!(a_slow_device_is_waited_for);
    on_both_transports!(the_wrong_type_of_device_isnt_taken_on);
    on_both_transports!(a_legacy_device_is_refused);
    on_both_transports!(refused_features_are_noticed);
    on_both_transports!(a_queue_the_device_lacks_is_noticed);
    on_both_transports!(only_offered_features_are_taken);
    on_both_transports!(a_small_queue_is_enough);
    on_both_transports!(starting_again_works);
    on_both_transports!(wrong_status_after_a_jump_stops_it);
}
