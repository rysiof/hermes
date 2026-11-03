//! The driver against a model of the device that follows the specification, on both transports. The model
//! holds on to blocks until a test says they've been played or captured, which is the device's clock.

use super::*;

mod mod_scenarios {
    use super::super::super::F_VERSION_1;
    use super::super::super::model::{
        Chain, Device, Lie, ModelMemory, Personality, Shared, State as Model, new_device,
    };
    use super::*;
    use std::boxed::Box;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::vec;
    use std::vec::Vec;

    const S_IO_ERR: u32 = 0x8003;
    const S_BAD_MSG: u32 = 0x8001;

    #[derive(Default)]
    pub struct Sound {
        streams: Vec<[u8; PCM_INFO_SIZE]>,
        /// Each command's code and stream, in order.
        pub commands: Vec<(u32, u32)>,
        pub params: Vec<[u8; 24]>,
        pub tx: VecDeque<Chain>,
        pub rx: VecDeque<Chain>,
        pub events: VecDeque<Chain>,
        pub played: Vec<u8>,
        /// A command to fail.
        pub refuse: Option<u32>,
        pub jacks_answer: bool,
    }

    struct Handler(Rc<RefCell<Sound>>);

    fn bytes(model: &Model, address: u64, len: u32) -> Vec<u8> {
        model.memory.bytes()[model.slice(address, len)].to_vec()
    }

    fn put(model: &mut Model, address: u64, data: &[u8]) {
        let range = model.slice(address, data.len() as u32);
        model.memory.bytes_mut()[range].copy_from_slice(data);
    }

    impl Device for Handler {
        fn handle(&mut self, model: &mut Model, queue: usize, chain: Chain) {
            let mut sound = self.0.borrow_mut();
            match queue {
                0 => {
                    let (address, len, writes) = chain.segments[0];
                    assert!(!writes, "a command is read by the device");
                    let request = bytes(model, address, len);
                    let code = le32(&request, 0);
                    let mut status = S_OK;
                    let mut body = Vec::new();
                    match code {
                        R_PCM_INFO => {
                            let (start, count) = (le32(&request, 4) as usize, le32(&request, 8) as usize);
                            assert_eq!(le32(&request, 12) as usize, PCM_INFO_SIZE);
                            if start + count > sound.streams.len() {
                                status = S_BAD_MSG;
                            } else {
                                for info in &sound.streams[start..start + count] {
                                    body.extend_from_slice(info);
                                }
                            }
                        }
                        R_JACK_INFO if sound.jacks_answer => {
                            body = vec![0; JACK_INFO_SIZE];
                            body[16] = 1;
                        }
                        R_JACK_INFO => status = S_NOT_SUPP,
                        R_CHMAP_INFO => {
                            body = vec![0; CHMAP_INFO_SIZE];
                            body[5] = 2;
                            body[6] = 3;
                            body[7] = 4;
                        }
                        R_PCM_SET_PARAMS => {
                            assert_eq!(len, 24);
                            sound.params.push(request[..24].try_into().unwrap());
                        }
                        _ => {
                            sound.commands.push((code, le32(&request, 4)));
                        }
                    }
                    if sound.refuse == Some(code) {
                        status = S_IO_ERR;
                    }
                    if code == R_PCM_RELEASE {
                        // Everything for the stream comes back, as the specification has it.
                        let sound = &mut *sound;
                        let held: Vec<(usize, Chain)> = sound
                            .tx
                            .drain(..)
                            .map(|c| (2, c))
                            .chain(sound.rx.drain(..).map(|c| (3, c)))
                            .collect();
                        for (queue, chain) in held {
                            let last = *chain.segments.last().unwrap();
                            put(model, last.0 + u64::from(last.1) - 8, &S_OK.to_le_bytes());
                            model.push(queue, chain.head.into(), 8);
                        }
                    }
                    let (address, len, writes) = chain.segments[1];
                    assert!(writes);
                    assert!(len as usize >= 4 + body.len());
                    put(model, address, &status.to_le_bytes());
                    put(model, address + 4, &body);
                    model.push(0, chain.head.into(), 4 + body.len() as u32);
                }
                1 => sound.events.push_back(chain),
                2 => sound.tx.push_back(chain),
                3 => sound.rx.push_back(chain),
                _ => panic!("no queue {queue}"),
            }
        }
    }

    fn info(output: bool, channels: (u8, u8)) -> [u8; PCM_INFO_SIZE] {
        let mut bytes = [0; PCM_INFO_SIZE];
        bytes[8..16].copy_from_slice(&(1u64 << FMT_S16 | 1 << FMT_S32).to_le_bytes());
        // 8, 44.1 and 48 kHz.
        bytes[16..24].copy_from_slice(&(1u64 << 1 | 1 << 6 | 1 << 7).to_le_bytes());
        bytes[24] = if output { D_OUTPUT } else { D_INPUT };
        bytes[25] = channels.0;
        bytes[26] = channels.1;
        bytes
    }

    pub fn device() -> (Shared, Rc<RefCell<Sound>>) {
        let sound = Rc::new(RefCell::new(Sound {
            streams: vec![info(true, (1, 2)), info(false, (1, 2))],
            ..Sound::default()
        }));
        let mut config = vec![0; 16];
        config[0..4].copy_from_slice(&1u32.to_le_bytes());
        config[4..8].copy_from_slice(&2u32.to_le_bytes());
        config[8..12].copy_from_slice(&1u32.to_le_bytes());
        let state = new_device(
            DEVICE_SOUND,
            F_VERSION_1,
            config,
            Personality::Custom(Box::new(Handler(sound.clone()))),
            MEMORY,
        );
        state.borrow_mut().queue_max = [64; 4];
        state.borrow_mut().queue_count = 4;
        (state, sound)
    }

    type Driver<T> = VirtioSound<T, ModelMemory>;

    pub fn start<T: Transport>(state: &Shared, make: fn(&Shared) -> T) -> Driver<T> {
        VirtioSound::new(make(state), ModelMemory(state.clone())).unwrap()
    }

    pub const STEREO: Config = Config {
        format: Format::S16,
        channels: 2,
        rate: 48_000,
        block_size: 192,
        timeout_ms: 100,
        blocks: 0,
    };

    fn block(value: u8) -> Vec<u8> {
        vec![value; STEREO.block_size]
    }

    /// The device plays this many of what it holds, in order.
    pub fn play(state: &Shared, sound: &Rc<RefCell<Sound>>, count: usize) {
        let mut model = state.borrow_mut();
        let mut sound = sound.borrow_mut();
        for _ in 0..count {
            let chain = sound.tx.pop_front().expect("nothing to play");
            assert_eq!(chain.segments.len(), 3);
            let (header, data, status) = (chain.segments[0], chain.segments[1], chain.segments[2]);
            assert!(!header.2 && !data.2 && status.2);
            let stream = le32(&bytes(&model, header.0, header.1), 0);
            assert_eq!(stream, 0, "the output stream");
            let samples = bytes(&model, data.0, data.1);
            sound.played.extend_from_slice(&samples);
            put(&mut model, status.0, &[S_OK.to_le_bytes(), 0u32.to_le_bytes()].concat());
            model.push(2, chain.head.into(), 8);
        }
    }

    /// The device fills this many of the buffers it holds, with these bytes.
    pub fn capture(state: &Shared, sound: &Rc<RefCell<Sound>>, fills: &[u8]) {
        let mut model = state.borrow_mut();
        let mut sound = sound.borrow_mut();
        for &fill in fills {
            let chain = sound.rx.pop_front().expect("nowhere to capture to");
            let (header, data) = (chain.segments[0], chain.segments[1]);
            assert!(!header.2 && data.2);
            assert_eq!(le32(&bytes(&model, header.0, header.1), 0), 1, "the input stream");
            let samples = vec![fill; data.1 as usize - 8];
            put(&mut model, data.0, &samples);
            put(
                &mut model,
                data.0 + u64::from(data.1) - 8,
                &[S_OK.to_le_bytes(), 0u32.to_le_bytes()].concat(),
            );
            model.push(3, chain.head.into(), data.1);
        }
    }

    fn codes(sound: &Rc<RefCell<Sound>>) -> Vec<u32> {
        sound.borrow().commands.iter().map(|c| c.0).collect()
    }

    pub fn it_finds_its_streams_and_says_what_it_is<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        sound.borrow_mut().jacks_answer = true;
        let driver = start(&state, make);
        let (output, input) = driver.streams();
        let (out_id, out_info) = output.unwrap();
        let (in_id, in_info) = input.unwrap();
        assert_eq!((out_id, in_id), (0, 1));
        assert!(out_info.output && !in_info.output);
        assert_eq!((out_info.channels_min, out_info.channels_max), (1, 2));
        assert!(out_info.supports(&STEREO));
        assert!(!out_info.supports(&Config { rate: 96_000, ..STEREO }));
        assert!(!out_info.supports(&Config { channels: 3, ..STEREO }));
        let description = driver.description();
        assert_eq!((description.jacks, description.streams, description.chmaps), (1, 2, 1));
        assert_eq!(description.jack_connected, Some(true));
        assert_eq!(description.chmap, Some((2, [3, 4])));
        // A device that won't talk about its jacks is no less a device.
        let (state, _) = device();
        assert_eq!(start(&state, make).description().jack_connected, None);
    }

    pub fn only_the_data_queues_interrupt<T: Transport>(make: fn(&Shared) -> T) {
        let (state, _) = device();
        let mut driver = start(&state, make);
        {
            let model = state.borrow();
            let flags: Vec<u16> = (0..4)
                .map(|q| model.queues[q].as_ref().unwrap().avail_flags(model.memory.bytes()))
                .collect();
            assert_eq!(flags, [1, 0, 0, 0]);
        }
        // Commands while starting don't count, and nothing since is this device's.
        state.borrow_mut().interrupt = 0;
        assert!(!driver.service(0).claimed);
    }

    pub fn configuring_sets_parameters_and_prepares<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        let params = sound.borrow().params[0];
        assert_eq!(le32(&params, 4), 0, "stream");
        assert_eq!(le32(&params, 8), 192 * SLOTS as u32, "buffer bytes");
        assert_eq!(le32(&params, 12), 192, "period bytes");
        assert_eq!((params[20], params[21], params[22]), (2, FMT_S16, 7));
        assert_eq!(codes(&sound), [R_PCM_PREPARE]);
        assert_eq!(driver.state(Direction::Tx), State::Ready);
        // What the stream can't do isn't asked of it.
        for config in [
            Config { rate: 22_050, ..STEREO },
            Config {
                channels: 4,
                block_size: 192,
                ..STEREO
            },
            Config {
                block_size: MAX_PERIOD + 4,
                ..STEREO
            },
        ] {
            assert_eq!(driver.configure(Direction::Tx, &config), Err(AudioError::NotSupported));
        }
        assert_eq!(sound.borrow().params.len(), 1);
        // Configuring again lets go of the old one first, and a rate of 0 only lets go.
        driver
            .configure(
                Direction::Tx,
                &Config {
                    format: Format::S32,
                    ..STEREO
                },
            )
            .unwrap();
        assert_eq!(sound.borrow().params[1][21], FMT_S32);
        driver.configure(Direction::Tx, &Config { rate: 0, ..STEREO }).unwrap();
        assert_eq!(
            codes(&sound),
            [R_PCM_PREPARE, R_PCM_RELEASE, R_PCM_PREPARE, R_PCM_RELEASE]
        );
        assert_eq!(driver.state(Direction::Tx), State::NotReady);
    }

    pub fn blocks_go_in_order_and_come_back_by_interrupt_until_they_run_out<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        assert_eq!(
            driver.trigger(Direction::Tx, Trigger::Start, 0),
            Err(AudioError::NoBlock)
        );
        for value in 1..=3 {
            driver.write(&block(value), u64::from(value)).unwrap();
        }
        driver.trigger(Direction::Tx, Trigger::Start, 3).unwrap();
        assert_eq!(codes(&sound), [R_PCM_PREPARE, R_PCM_START]);
        play(&state, &sound, 2);
        let events = driver.service(10);
        assert!(events.claimed);
        assert_eq!(events.tx_done, 2);
        assert!(!events.state_changed);
        assert_eq!(sound.borrow().played, [block(1), block(2)].concat());
        let stats = driver.stats(Direction::Tx);
        assert_eq!(
            (stats.blocks, stats.latency_min, stats.latency_max, stats.most_queued),
            (2, 8, 9, 3)
        );
        // The last one gone with nothing behind it is an underrun.
        play(&state, &sound, 1);
        let events = driver.service(11);
        assert!(events.state_changed);
        assert_eq!(driver.state(Direction::Tx), State::Error);
        assert_eq!(driver.stats(Direction::Tx).underruns, 1);
        assert_eq!(driver.write(&block(4), 12), Err(AudioError::InvalidState));
        // Prepare stops the device, takes everything back and sets it up again.
        driver.trigger(Direction::Tx, Trigger::Prepare, 12).unwrap();
        assert_eq!(
            codes(&sound),
            [R_PCM_PREPARE, R_PCM_START, R_PCM_STOP, R_PCM_RELEASE, R_PCM_PREPARE]
        );
        assert_eq!(sound.borrow().params.len(), 2);
        assert_eq!(driver.state(Direction::Tx), State::Ready);
    }

    pub fn a_full_queue_says_so_until_the_device_gives_one_back<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        for value in 0..SLOTS as u8 {
            driver.write(&block(value), 0).unwrap();
        }
        assert_eq!(driver.write(&block(99), 0), Err(AudioError::Full));
        driver.trigger(Direction::Tx, Trigger::Start, 0).unwrap();
        play(&state, &sound, 1);
        assert_eq!(
            driver.write(&block(99), 0),
            Err(AudioError::Full),
            "not until it's been taken back"
        );
        assert_eq!(driver.service(1).tx_done, 1);
        driver.write(&block(99), 1).unwrap();
        play(&state, &sound, SLOTS);
        driver.service(2);
        let played = sound.borrow().played.clone();
        let expected: Vec<u8> = (0..SLOTS as u8).chain([99]).flat_map(block).collect();
        assert_eq!(played, expected, "in order, and the slot reused holds the new block");
    }

    pub fn the_configured_depth_is_the_buffer_and_as_far_ahead_as_writing_gets<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver
            .configure(Direction::Tx, &Config { blocks: 2, ..STEREO })
            .unwrap();
        assert_eq!(le32(&sound.borrow().params[0], 8), 2 * 192, "buffer bytes");
        driver.write(&block(1), 0).unwrap();
        driver.write(&block(2), 0).unwrap();
        assert_eq!(driver.write(&block(3), 0), Err(AudioError::Full));
        driver.trigger(Direction::Tx, Trigger::Start, 0).unwrap();
        play(&state, &sound, 1);
        driver.service(1);
        driver.write(&block(3), 1).unwrap();
        assert_eq!(driver.write(&block(4), 1), Err(AudioError::Full));
        driver.trigger(Direction::Tx, Trigger::Drop, 2).unwrap();
        driver
            .configure(Direction::Rx, &Config { blocks: 3, ..STEREO })
            .unwrap();
        driver.trigger(Direction::Rx, Trigger::Start, 2).unwrap();
        assert_eq!(sound.borrow().rx.len(), 3);
    }

    pub fn a_drain_plays_the_rest_and_the_device_is_stopped_by_what_comes_next<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        for value in 0..3 {
            driver.write(&block(value), 0).unwrap();
        }
        driver.trigger(Direction::Tx, Trigger::Start, 0).unwrap();
        driver.trigger(Direction::Tx, Trigger::Drain, 0).unwrap();
        assert_eq!(driver.state(Direction::Tx), State::Stopping);
        play(&state, &sound, 2);
        assert!(!driver.service(1).state_changed);
        play(&state, &sound, 1);
        assert!(driver.service(2).state_changed);
        assert_eq!(driver.state(Direction::Tx), State::Ready);
        assert_eq!(driver.stats(Direction::Tx).underruns, 0);
        assert_eq!(codes(&sound), [R_PCM_PREPARE, R_PCM_START]);
        driver.write(&block(7), 3).unwrap();
        assert_eq!(codes(&sound), [R_PCM_PREPARE, R_PCM_START, R_PCM_STOP]);
        driver.trigger(Direction::Tx, Trigger::Start, 3).unwrap();
        assert_eq!(codes(&sound), [R_PCM_PREPARE, R_PCM_START, R_PCM_STOP, R_PCM_START]);
    }

    pub fn stopping_keeps_what_is_queued_and_dropping_does_not<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        for value in 0..4 {
            driver.write(&block(value), 0).unwrap();
        }
        driver.trigger(Direction::Tx, Trigger::Start, 0).unwrap();
        play(&state, &sound, 1);
        driver.service(1);
        driver.trigger(Direction::Tx, Trigger::Stop, 1).unwrap();
        assert_eq!(driver.state(Direction::Tx), State::Ready);
        assert_eq!(sound.borrow().tx.len(), 3, "still with the device");
        driver.trigger(Direction::Tx, Trigger::Start, 2).unwrap();
        play(&state, &sound, 1);
        driver.service(3);
        driver.trigger(Direction::Tx, Trigger::Drop, 3).unwrap();
        assert_eq!(sound.borrow().tx.len(), 0, "given back");
        assert_eq!(driver.state(Direction::Tx), State::Ready);
        assert_eq!(
            codes(&sound),
            [
                R_PCM_PREPARE,
                R_PCM_START,
                R_PCM_STOP,
                R_PCM_START,
                R_PCM_STOP,
                R_PCM_RELEASE,
                R_PCM_PREPARE
            ]
        );
        // Every slot is free again.
        for value in 0..SLOTS as u8 {
            driver.write(&block(value), 4).unwrap();
        }
        assert_eq!(sound.borrow().played, [block(0), block(1)].concat());
    }

    pub fn captured_blocks_are_read_in_order_and_one_nobody_reads_overruns<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Rx, &STEREO).unwrap();
        let mut out = vec![0; STEREO.block_size];
        assert_eq!(driver.read(&mut out, 0), Err(AudioError::Full));
        driver.trigger(Direction::Rx, Trigger::Start, 0).unwrap();
        assert_eq!(sound.borrow().rx.len(), SLOTS, "every slot is with the device");
        capture(&state, &sound, &[1, 2]);
        let events = driver.service(5);
        assert_eq!((events.rx_ready, events.claimed), (2, true));
        assert_eq!(driver.read(&mut out, 5), Ok(STEREO.block_size));
        assert_eq!(out, block(1));
        assert_eq!(driver.read(&mut out, 5), Ok(STEREO.block_size));
        assert_eq!(out, block(2));
        assert_eq!(sound.borrow().rx.len(), SLOTS, "and back once read");
        assert_eq!(driver.stats(Direction::Rx).latency_max, 5);
        // Nobody reading: the device fills all it has, and there's nowhere for the next.
        capture(&state, &sound, &[3; SLOTS]);
        assert!(driver.service(6).state_changed);
        assert_eq!(driver.state(Direction::Rx), State::Error);
        assert_eq!(driver.stats(Direction::Rx).overruns, 1);
        for _ in 0..SLOTS {
            assert_eq!(driver.read(&mut out, 7), Ok(STEREO.block_size));
            assert_eq!(out, block(3));
        }
        assert_eq!(driver.read(&mut out, 7), Err(AudioError::InvalidState));
        assert_eq!(sound.borrow().rx.len(), 0, "nothing given back in Error");
        driver.trigger(Direction::Rx, Trigger::Prepare, 8).unwrap();
        assert_eq!(driver.state(Direction::Rx), State::Ready);
    }

    pub fn stopping_a_capture_keeps_what_was_captured<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Rx, &STEREO).unwrap();
        driver.trigger(Direction::Rx, Trigger::Start, 0).unwrap();
        capture(&state, &sound, &[4, 5]);
        driver.service(1);
        driver.trigger(Direction::Rx, Trigger::Stop, 1).unwrap();
        assert_eq!(driver.state(Direction::Rx), State::Ready);
        assert_eq!(sound.borrow().rx.len(), 0);
        let mut out = vec![0; STEREO.block_size];
        assert_eq!(driver.read(&mut out, 2), Ok(STEREO.block_size));
        assert_eq!(out, block(4));
        assert_eq!(driver.read(&mut out, 2), Ok(STEREO.block_size));
        assert_eq!(out, block(5));
        assert_eq!(driver.read(&mut out, 2), Err(AudioError::Full));
        // Started again, it has all its slots.
        driver.trigger(Direction::Rx, Trigger::Start, 3).unwrap();
        assert_eq!(sound.borrow().rx.len(), SLOTS);
    }

    pub fn an_xrun_the_device_reports_is_counted<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        assert_eq!(sound.borrow().events.len(), EVENT_SIZE);
        {
            let mut model = state.borrow_mut();
            let chain = sound.borrow_mut().events.pop_front().unwrap();
            let (address, len, writes) = chain.segments[0];
            assert!(writes && len == 8);
            put(
                &mut model,
                address,
                &[EVT_PCM_XRUN.to_le_bytes(), 0u32.to_le_bytes()].concat(),
            );
            model.push(1, chain.head.into(), 8);
        }
        assert!(driver.service(0).claimed);
        assert_eq!(driver.stats(Direction::Tx).device_xruns, 1);
        assert_eq!(driver.stats(Direction::Rx).device_xruns, 0);
        assert_eq!(sound.borrow().events.len(), EVENT_SIZE, "and the buffer goes back");
    }

    pub fn a_refused_command_leaves_the_stream_ready_and_says_so<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        driver.write(&block(1), 0).unwrap();
        sound.borrow_mut().refuse = Some(R_PCM_START);
        assert_eq!(
            driver.trigger(Direction::Tx, Trigger::Start, 0),
            Err(AudioError::Device)
        );
        assert_eq!(driver.state(Direction::Tx), State::Ready);
        sound.borrow_mut().refuse = Some(R_PCM_PREPARE);
        assert_eq!(driver.configure(Direction::Rx, &STEREO), Err(AudioError::Device));
        assert_eq!(driver.state(Direction::Rx), State::NotReady);
    }

    pub fn a_lie_about_a_block_stops_everything<T: Transport>(make: fn(&Shared) -> T) {
        let (state, sound) = device();
        let mut driver = start(&state, make);
        driver.configure(Direction::Tx, &STEREO).unwrap();
        driver.write(&block(1), 0).unwrap();
        driver.trigger(Direction::Tx, Trigger::Start, 0).unwrap();
        state.borrow_mut().lie = Lie::Id(31);
        play(&state, &sound, 1);
        assert!(driver.service(1).state_changed);
        assert!(driver.is_broken());
        assert_eq!(driver.write(&block(2), 1), Err(AudioError::Device));
        assert_eq!(driver.trigger(Direction::Tx, Trigger::Drop, 1), Err(AudioError::Device));
    }

    pub fn a_device_that_is_not_one_is_left_alone<T: Transport>(make: fn(&Shared) -> T) {
        let (state, _) = device();
        state.borrow_mut().device_id = 4;
        assert!(matches!(
            VirtioSound::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::NotFound)
        ));
        let (state, _) = device();
        state.borrow_mut().queue_max = [64, 64, 16, 16];
        assert!(matches!(
            VirtioSound::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Unsupported)
        ));
    }
}

use super::super::model::on_both_transports;

on_both_transports!(it_finds_its_streams_and_says_what_it_is);
on_both_transports!(only_the_data_queues_interrupt);
on_both_transports!(configuring_sets_parameters_and_prepares);
on_both_transports!(blocks_go_in_order_and_come_back_by_interrupt_until_they_run_out);
on_both_transports!(a_full_queue_says_so_until_the_device_gives_one_back);
on_both_transports!(the_configured_depth_is_the_buffer_and_as_far_ahead_as_writing_gets);
on_both_transports!(a_drain_plays_the_rest_and_the_device_is_stopped_by_what_comes_next);
on_both_transports!(stopping_keeps_what_is_queued_and_dropping_does_not);
on_both_transports!(captured_blocks_are_read_in_order_and_one_nobody_reads_overruns);
on_both_transports!(stopping_a_capture_keeps_what_was_captured);
on_both_transports!(an_xrun_the_device_reports_is_counted);
on_both_transports!(a_refused_command_leaves_the_stream_ready_and_says_so);
on_both_transports!(a_lie_about_a_block_stops_everything);
on_both_transports!(a_device_that_is_not_one_is_left_alone);

#[test]
fn the_layout_keeps_what_each_side_writes_on_lines_of_its_own() {
    for at in [
        REQUEST_AT,
        RESPONSE_AT,
        EVENTS_AT,
        TX_HEADER_AT,
        RX_HEADER_AT,
        TX_STATUS_AT,
        TX_DATA_AT,
        RX_DATA_AT,
    ] {
        assert_eq!(at % LINE, 0, "{at:#x}");
    }
}

#[test]
fn parameters_are_laid_out_as_the_specification_has_them() {
    let bytes = set_params(1, &mod_scenarios::STEREO).unwrap();
    assert_eq!(le32(&bytes, 0), R_PCM_SET_PARAMS);
    assert_eq!(le32(&bytes, 4), 1);
    assert_eq!(le32(&bytes, 16), 0, "no features");
    assert_eq!(bytes[23], 0);
    assert_eq!(
        set_params(
            0,
            &Config {
                rate: 12_345,
                ..mod_scenarios::STEREO
            }
        ),
        Err(AudioError::NotSupported)
    );
    assert_eq!(RATES[7], 48_000);
    assert_eq!(rate_code(44_100), Some(6));
}
