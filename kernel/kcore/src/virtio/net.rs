//! The network device, with no stack above it: frames go in and frames come out. Receive buffers
//! wait with the device, and each transmit buffer stays with it until it says it's done.
//!
//! A buffer belongs to a request by its descriptor: both queues only ever use chains of one, so a
//! chain's head says which buffer it's using.

use super::queue::{Buffer, SplitQueue, rings_size};
use super::{DEVICE_NET, SharedMemory, Transport, VirtioError, add_queue, begin, finish, read_config};

const RX: u16 = 0;
const TX: u16 = 1;
const QUEUE_SIZE: usize = 8;

const F_MAC: u64 = 1 << 5;
const F_STATUS: u64 = 1 << 16;

const CONFIG_MAC: usize = 0;
const CONFIG_STATUS: usize = 6;
const LINK_UP: u16 = 1;

/// What goes in front of every frame, in both directions. All zeros going out asks for nothing,
/// and nothing that it could say coming in was negotiated.
const HEADER_SIZE: usize = 12;
/// An Ethernet header and the standard payload, without a checksum, which is the device's to add.
pub const MAX_FRAME: usize = 14 + 1500;
const MIN_FRAME: usize = 14;
const BUFFER_SIZE: usize = (HEADER_SIZE + MAX_FRAME).next_multiple_of(64);

const TX_RINGS: usize = rings_size(QUEUE_SIZE).next_multiple_of(16);
const RX_BUFFERS: usize = (TX_RINGS + rings_size(QUEUE_SIZE)).next_multiple_of(64);
const TX_BUFFERS: usize = RX_BUFFERS + QUEUE_SIZE * BUFFER_SIZE;

/// How much shared memory one needs.
pub const MEMORY: usize = TX_BUFFERS + QUEUE_SIZE * BUFFER_SIZE;

/// Used when a device has no address of its own: locally administered, and the same every time.
const FALLBACK_MAC: [u8; 6] = [0x02, 0x48, 0x45, 0x52, 0x4d, 0x53];

/// Why a frame couldn't be sent or received.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameError {
    /// A frame longer or shorter than Ethernet has.
    BadLength,
    /// The buffer given is too small for this frame, which has been dropped.
    TooSmall,
    /// All the transmit buffers are with the device. Try again soon.
    Full,
    /// The device has gone wrong, for this reason, and stays out of use.
    Device(VirtioError),
}

/// A network device, up and running.
pub struct VirtioNet<T, M> {
    transport: T,
    memory: M,
    rx: SplitQueue<QUEUE_SIZE>,
    tx: SplitQueue<QUEUE_SIZE>,
    mac: [u8; 6],
    has_status: bool,
    /// Frames thrown away for being shorter than the header in front of them.
    runts: u32,
}

impl<T: Transport, M: SharedMemory> VirtioNet<T, M> {
    /// Takes a device from reset to ready, with all its receive buffers given to it.
    pub fn new(mut transport: T, mut memory: M) -> Result<Self, VirtioError> {
        if transport.device_id() != DEVICE_NET {
            return Err(VirtioError::NotFound);
        }
        if memory.size() < MEMORY {
            return Err(VirtioError::BadBuffer);
        }
        let agreed = begin(&mut transport, F_MAC | F_STATUS)?;
        let mac = if agreed & F_MAC != 0 {
            read_config(&transport, |t| core::array::from_fn(|i| t.config8(CONFIG_MAC + i)))?
        } else {
            FALLBACK_MAC
        };
        let rx = add_queue(&mut transport, &mut memory, RX, 0)?;
        let tx = add_queue(&mut transport, &mut memory, TX, TX_RINGS)?;
        finish(&mut transport);
        let mut net = Self {
            transport,
            memory,
            rx,
            tx,
            mac,
            has_status: agreed & F_STATUS != 0,
            runts: 0,
        };
        while net.post_rx()? {}
        net.notify_rx();
        Ok(net)
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// Whether the link is up. A device that can't tell is taken to be up, as the standard says.
    pub fn link_up(&self) -> bool {
        !self.has_status
            || read_config(&self.transport, |t| t.config16(CONFIG_STATUS)).is_ok_and(|status| status & LINK_UP != 0)
    }

    /// How many frames have been thrown away for making no sense.
    pub fn runts(&self) -> u32 {
        self.runts
    }

    fn post_rx(&mut self) -> Result<bool, VirtioError> {
        let Some(head) = self.rx.next_head() else {
            return Ok(false);
        };
        let buffer = Buffer {
            offset: RX_BUFFERS + usize::from(head) * BUFFER_SIZE,
            len: BUFFER_SIZE as u32,
            device_writes: true,
        };
        self.rx.add(&mut self.memory, &[buffer])?;
        Ok(true)
    }

    fn notify_rx(&mut self) {
        if self.rx.should_notify(&self.memory) {
            self.transport.notify(RX);
        }
    }

    /// Gives up on the device, and resets it so that it leaves the memory alone from here on.
    fn stop(&mut self, error: VirtioError) -> FrameError {
        self.rx.break_queue();
        self.tx.break_queue();
        self.transport.set_status(0);
        FrameError::Device(error)
    }

    /// Hands a frame to the device, without waiting for it to go. It starts with the destination
    /// address, and any padding to Ethernet's shortest frame is up to the caller.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        if !(MIN_FRAME..=MAX_FRAME).contains(&frame.len()) {
            return Err(FrameError::BadLength);
        }
        loop {
            match self.tx.poll_used(&self.memory) {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => return Err(self.stop(error)),
            }
        }
        let Some(head) = self.tx.next_head() else {
            return Err(FrameError::Full);
        };
        let offset = TX_BUFFERS + usize::from(head) * BUFFER_SIZE;
        self.memory.write(offset, &[0; HEADER_SIZE]);
        self.memory.write(offset + HEADER_SIZE, frame);
        let buffer = Buffer {
            offset,
            len: (HEADER_SIZE + frame.len()) as u32,
            device_writes: false,
        };
        if let Err(error) = self.tx.add(&mut self.memory, &[buffer]) {
            return Err(self.stop(error));
        }
        if self.tx.should_notify(&self.memory) {
            self.transport.notify(TX);
        }
        Ok(())
    }

    /// Takes the next frame that has arrived, if there is one, and returns its length.
    pub fn receive(&mut self, out: &mut [u8]) -> Result<Option<usize>, FrameError> {
        loop {
            let used = match self.rx.poll_used(&self.memory) {
                Ok(Some(used)) => used,
                Ok(None) => return Ok(None),
                Err(error) => return Err(self.stop(error)),
            };
            let total = used.len as usize;
            let result = if total < HEADER_SIZE + MIN_FRAME {
                // The queue has checked that it fits, but it can't check this. Nothing can be done
                // with it, and it's no reason to give up on the frames behind it.
                self.runts += 1;
                None
            } else if total - HEADER_SIZE > out.len() {
                Some(Err(FrameError::TooSmall))
            } else {
                let length = total - HEADER_SIZE;
                let offset = RX_BUFFERS + usize::from(used.head) * BUFFER_SIZE + HEADER_SIZE;
                self.memory.read(offset, &mut out[..length]);
                Some(Ok(Some(length)))
            };
            if let Err(error) = self.post_rx() {
                return Err(self.stop(error));
            }
            self.notify_rx();
            if let Some(result) = result {
                return result;
            }
        }
    }
}

#[cfg(test)]
mod mod_scenarios {
    use super::super::F_VERSION_1;
    use super::super::model::{Lie, ModelMemory, Personality, Shared, new_device};
    use super::*;
    use crate::testutil::Rng;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    const OUR_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc];

    fn config(status: u16) -> Vec<u8> {
        let mut config = vec![0; 16];
        config[..6].copy_from_slice(&OUR_MAC);
        config[6..8].copy_from_slice(&status.to_le_bytes());
        config
    }

    fn device_with(features: u64, status: u16) -> Shared {
        new_device(
            1,
            F_VERSION_1 | features,
            config(status),
            Personality::Net {
                rx_buffers: VecDeque::new(),
                tx: Vec::new(),
            },
            MEMORY,
        )
    }

    fn device() -> Shared {
        device_with(F_MAC | F_STATUS, LINK_UP)
    }

    fn start<T: Transport>(state: &Shared, make: fn(&Shared) -> T) -> VirtioNet<T, ModelMemory> {
        VirtioNet::new(make(state), ModelMemory(state.clone())).unwrap()
    }

    fn sent(state: &Shared) -> Vec<Vec<u8>> {
        match &state.borrow().personality {
            Personality::Net { tx, .. } => tx.clone(),
            _ => panic!(),
        }
    }

    fn waiting_buffers(state: &Shared) -> usize {
        match &state.borrow().personality {
            Personality::Net { rx_buffers, .. } => rx_buffers.len(),
            _ => panic!(),
        }
    }

    fn frame(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(3) ^ seed).collect()
    }

    pub fn the_address_comes_from_the_device<T: Transport>(make: fn(&Shared) -> T) {
        assert_eq!(start(&device(), make).mac(), OUR_MAC);
    }

    pub fn a_device_with_no_address_gets_a_local_one<T: Transport>(make: fn(&Shared) -> T) {
        let mac = start(&device_with(F_STATUS, LINK_UP), make).mac();
        assert_eq!(mac, FALLBACK_MAC);
        // Locally administered, and not a multicast address.
        assert_eq!(mac[0] & 3, 2);
    }

    pub fn the_link_is_as_the_device_says<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let net = start(&state, make);
        assert!(net.link_up());
        state.borrow_mut().config[6] = 0;
        assert!(!net.link_up());
        state.borrow_mut().config[6] = LINK_UP as u8;
        assert!(net.link_up());
        let state = device_with(F_MAC, 0);
        assert!(
            start(&state, make).link_up(),
            "without the feature, it's taken to be up"
        );
    }

    pub fn buffers_are_waiting_from_the_start<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        start(&state, make);
        assert_eq!(waiting_buffers(&state), QUEUE_SIZE);
        assert_eq!(state.borrow().notified_with_unfenced_writes, 0);
    }

    pub fn a_frame_goes_out_behind_a_clear_header<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        let data = frame(100, 9);
        net.send(&data).unwrap();
        let out = sent(&state);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][..HEADER_SIZE], [0; HEADER_SIZE]);
        assert_eq!(out[0][HEADER_SIZE..], data);
    }

    pub fn lengths_ethernet_doesnt_have_are_refused<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        assert_eq!(net.send(&[]), Err(FrameError::BadLength));
        assert_eq!(net.send(&[0; MIN_FRAME - 1]), Err(FrameError::BadLength));
        assert_eq!(net.send(&vec![0; MAX_FRAME + 1]), Err(FrameError::BadLength));
        assert_eq!(sent(&state).len(), 0);
        net.send(&[0; MIN_FRAME]).unwrap();
        net.send(&vec![1; MAX_FRAME]).unwrap();
        assert_eq!(sent(&state).len(), 2);
    }

    pub fn a_frame_comes_in<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        let mut out = vec![0; MAX_FRAME];
        assert_eq!(net.receive(&mut out), Ok(None));
        let data = frame(MAX_FRAME, 3);
        assert!(state.borrow_mut().deliver(&[0xee; HEADER_SIZE], &data));
        assert_eq!(net.receive(&mut out), Ok(Some(MAX_FRAME)));
        assert_eq!(out, data);
        assert_eq!(net.receive(&mut out), Ok(None));
    }

    pub fn receive_buffers_keep_coming_back<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        let mut out = vec![0; MAX_FRAME];
        for index in 0..10 * QUEUE_SIZE {
            let data = frame(60 + index, index as u8);
            assert!(
                state.borrow_mut().deliver(&[0; HEADER_SIZE], &data),
                "out of buffers at {index}"
            );
            assert_eq!(net.receive(&mut out), Ok(Some(data.len())));
            assert_eq!(out[..data.len()], data);
        }
        assert_eq!(waiting_buffers(&state), QUEUE_SIZE);
    }

    pub fn a_buffer_given_back_is_announced<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        let before = state.borrow().notifies[RX as usize];
        assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(100, 1)));
        assert_eq!(net.receive(&mut vec![0; MAX_FRAME]), Ok(Some(100)));
        assert_eq!(state.borrow().notifies[RX as usize], before + 1);
        // And what the device was told about is the buffer, ready for another frame.
        assert_eq!(waiting_buffers(&state), QUEUE_SIZE);
    }

    pub fn a_sent_frame_is_announced<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        net.send(&frame(50, 1)).unwrap();
        assert_eq!(state.borrow().notifies[TX as usize], 1);
    }

    pub fn frames_keep_their_order_when_several_wait<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        for index in 0..QUEUE_SIZE {
            assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(100, index as u8)));
        }
        let mut out = vec![0; MAX_FRAME];
        for index in 0..QUEUE_SIZE {
            assert_eq!(net.receive(&mut out), Ok(Some(100)));
            assert_eq!(out[..100], frame(100, index as u8));
        }
        assert_eq!(net.receive(&mut out), Ok(None));
    }

    pub fn a_buffer_too_small_loses_only_that_frame<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(100, 1)));
        assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(50, 2)));
        let mut small = [0; 60];
        assert_eq!(net.receive(&mut small), Err(FrameError::TooSmall));
        assert_eq!(net.receive(&mut small), Ok(Some(50)));
        assert_eq!(small[..50], frame(50, 2));
        assert_eq!(waiting_buffers(&state), QUEUE_SIZE);
    }

    pub fn a_frame_shorter_than_its_header_is_dropped<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        assert!(state.borrow_mut().deliver(&[0; 4], &[]));
        assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &[0; 3]));
        assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(50, 2)));
        let mut out = vec![0; MAX_FRAME];
        assert_eq!(net.receive(&mut out), Ok(Some(50)));
        assert_eq!(net.runts(), 2);
        assert_eq!(waiting_buffers(&state), QUEUE_SIZE);
    }

    pub fn a_length_past_the_buffer_stops_the_device<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        let resets = state.borrow().resets;
        state.borrow_mut().lie = Lie::Len(BUFFER_SIZE as u32 + 1);
        assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(50, 2)));
        let mut out = vec![0; 3 * MAX_FRAME];
        assert_eq!(net.receive(&mut out), Err(FrameError::Device(VirtioError::Corrupt)));
        assert_eq!(state.borrow().resets, resets + 1);
        assert_eq!(net.receive(&mut out), Err(FrameError::Device(VirtioError::Broken)));
        assert_eq!(net.send(&frame(50, 2)), Err(FrameError::Device(VirtioError::Broken)));
    }

    pub fn wild_ids_stop_the_device<T: Transport>(make: fn(&Shared) -> T) {
        for id in [8, 1000, u32::MAX] {
            let state = device();
            let mut net = start(&state, make);
            state.borrow_mut().lie = Lie::Id(id);
            assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(50, 2)));
            let mut out = vec![0; MAX_FRAME];
            assert_eq!(
                net.receive(&mut out),
                Err(FrameError::Device(VirtioError::Corrupt)),
                "{id}"
            );
        }
    }

    pub fn a_lie_about_a_sent_frame_stops_the_device<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        state.borrow_mut().lie = Lie::Len(1);
        net.send(&frame(50, 1)).unwrap();
        let resets = state.borrow().resets;
        assert_eq!(net.send(&frame(50, 2)), Err(FrameError::Device(VirtioError::Corrupt)));
        assert_eq!(state.borrow().resets, resets + 1);
    }

    pub fn sending_stops_at_full_and_carries_on_when_the_device_catches_up<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut net = start(&state, make);
        state.borrow_mut().delay = u32::MAX;
        for index in 0..QUEUE_SIZE {
            net.send(&frame(50, index as u8)).unwrap();
        }
        assert_eq!(net.send(&frame(50, 99)), Err(FrameError::Full));
        assert_eq!(sent(&state).len(), 0);
        state.borrow_mut().delay = 1;
        net.memory.barrier();
        net.send(&frame(50, 100)).unwrap();
        let out = sent(&state);
        assert_eq!(out.len(), QUEUE_SIZE + 1);
        assert_eq!(out[3][HEADER_SIZE..], frame(50, 3));
        assert_eq!(out[QUEUE_SIZE][HEADER_SIZE..], frame(50, 100));
    }

    pub fn buffers_in_flight_arent_overwritten<T: Transport>(make: fn(&Shared) -> T) {
        // Every frame is different, and is checked only once all are out, so one that had its
        // buffer reused while it was still with the device would show.
        let state = device();
        let mut net = start(&state, make);
        let mut rng = Rng::new(7);
        let mut expected = Vec::new();
        for round in 0..200 {
            state.borrow_mut().delay = 1 + rng.below(40) as u32;
            let data = frame(14 + rng.below(1000) as usize, round as u8);
            loop {
                match net.send(&data) {
                    Ok(()) => break,
                    Err(FrameError::Full) => net.memory.barrier(),
                    Err(other) => panic!("{other:?}"),
                }
            }
            expected.push(data);
        }
        state.borrow_mut().delay = 1;
        net.memory.barrier();
        let out = sent(&state);
        assert_eq!(out.len(), expected.len());
        for (got, want) in out.iter().zip(&expected) {
            assert_eq!(got[HEADER_SIZE..], *want);
        }
    }

    pub fn a_transmit_queue_the_device_lacks_is_noticed<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().queue_max = [8, 0];
        assert!(matches!(
            VirtioNet::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Unsupported)
        ));
    }

    pub fn small_queues_are_enough<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().queue_max = [1, 1];
        let mut net = start(&state, make);
        assert_eq!(waiting_buffers(&state), 1);
        let mut out = vec![0; MAX_FRAME];
        for index in 0..5 {
            net.send(&frame(50, index)).unwrap();
            assert!(state.borrow_mut().deliver(&[0; HEADER_SIZE], &frame(60, index)));
            assert_eq!(net.receive(&mut out), Ok(Some(60)));
        }
    }

    pub fn starting_again_works<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut first = start(&state, make);
        first.send(&frame(50, 1)).unwrap();
        drop(first);
        if let Personality::Net { rx_buffers, .. } = &mut state.borrow_mut().personality {
            rx_buffers.clear();
        }
        let mut again = start(&state, make);
        assert_eq!(waiting_buffers(&state), QUEUE_SIZE);
        again.send(&frame(50, 2)).unwrap();
        assert_eq!(sent(&state).len(), 2);
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::on_both_transports;
    use super::mod_scenarios;

    on_both_transports!(the_address_comes_from_the_device);
    on_both_transports!(a_device_with_no_address_gets_a_local_one);
    on_both_transports!(the_link_is_as_the_device_says);
    on_both_transports!(buffers_are_waiting_from_the_start);
    on_both_transports!(a_frame_goes_out_behind_a_clear_header);
    on_both_transports!(lengths_ethernet_doesnt_have_are_refused);
    on_both_transports!(a_frame_comes_in);
    on_both_transports!(receive_buffers_keep_coming_back);
    on_both_transports!(a_buffer_given_back_is_announced);
    on_both_transports!(a_sent_frame_is_announced);
    on_both_transports!(frames_keep_their_order_when_several_wait);
    on_both_transports!(a_buffer_too_small_loses_only_that_frame);
    on_both_transports!(a_frame_shorter_than_its_header_is_dropped);
    on_both_transports!(a_length_past_the_buffer_stops_the_device);
    on_both_transports!(wild_ids_stop_the_device);
    on_both_transports!(a_lie_about_a_sent_frame_stops_the_device);
    on_both_transports!(sending_stops_at_full_and_carries_on_when_the_device_catches_up);
    on_both_transports!(buffers_in_flight_arent_overwritten);
    on_both_transports!(a_transmit_queue_the_device_lacks_is_noticed);
    on_both_transports!(small_queues_are_enough);
    on_both_transports!(starting_again_works);
}
