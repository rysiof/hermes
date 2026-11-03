// How long a block waits, how short a period QEMU keeps up with, and capturing, on virtio's sound device
// with `-audiodev none`, whose clock is QEMU's audio timer on the host. None of these numbers is what a
// real device would do: they're what QEMU does, on a host also running other things, so only the generous
// cases are held to anything, and the rest is printed.

/// How long each measurement plays for.
const RUN_MS: usize = 500;

/// Plays `RUN_MS` of a tone in periods of `ms`, `depth` of them ahead, and says how many times it ran out
/// and the mean latency in microseconds.
fn measure(sound: &Sound, ms: usize, depth: u8) -> (u32, u64) {
    let mut osc = Oscillator::new(Waveform::Sine, RATE, 1000, Q15(8192));
    let mut left = RUN_MS / ms;
    let underruns = stream(sound, &config(ms, depth), |block| {
        fill(&mut osc, block);
        left = left.saturating_sub(1);
        left > 0
    });
    (underruns, sound.latency_us(Direction::Tx).1)
}

hermes::ktest! {
    fn it_is_found_where_expected_with_its_interrupt() {
        found_where_expected();
    }

    fn a_block_waits_for_those_ahead_of_it() {
        let sound = sound();
        for depth in [2, 4, 8] {
            let (underruns, mean) = measure(&sound, 10, depth);
            hermes::println!("10 ms periods, {depth} deep: mean latency {mean} us, {underruns} underruns");
            if depth >= 4 {
                assert_eq!(underruns, 0, "{depth} blocks of 10 ms ahead should keep up");
                // Each waits for those before it, give or take QEMU's timer, which is 10 ms by default.
                let expected = (u64::from(depth) - 1) * 10_000;
                assert!(mean > expected / 2 && mean < expected + 40_000, "mean latency {mean} us at {depth} deep");
            }
        }
    }

    fn the_shortest_period_that_keeps_up() {
        let sound = sound();
        for depth in [2, 4] {
            let mut shortest = None;
            for ms in [20, 10, 5, 3, 2, 1] {
                let (underruns, mean) = measure(&sound, ms, depth);
                hermes::println!("{ms} ms periods, {depth} deep: {underruns} underruns, mean latency {mean} us");
                if underruns == 0 {
                    shortest = Some(ms);
                }
            }
            match shortest {
                Some(ms) => hermes::println!("{depth} deep: the shortest period with no underrun was {ms} ms"),
                None => hermes::println!("{depth} deep: every period ran out"),
            }
        }
    }

    fn capture_comes_at_the_rate_of_the_clock() {
        let sound = sound();
        let config = config(10, 8);
        sound.configure(Direction::Rx, &config).unwrap();
        sound.trigger(Direction::Rx, Trigger::Start).unwrap();
        let mut block = [0xffu8; 1920];
        // The first few come at once, as QEMU has some ready. Time the rest.
        for _ in 0..5 {
            assert_eq!(sound.read(&mut block), Ok(1920));
        }
        let start = hermes::time::uptime_millis();
        for _ in 0..50 {
            assert_eq!(sound.read(&mut block), Ok(1920));
            // QEMU's `none` captures silence.
            assert!(block.iter().all(|&b| b == 0), "silence, from -audiodev none");
        }
        let took = hermes::time::uptime_millis() - start;
        let stats = sound.stats(Direction::Rx);
        let (least, mean, most) = sound.latency_us(Direction::Rx);
        hermes::println!(
            "captured 50 blocks of 10 ms in {took} ms: latency {least}/{mean}/{most} us, {} overruns",
            stats.overruns
        );
        assert!((300..1500).contains(&took), "50 blocks of 10 ms took {took} ms");
        assert_eq!(stats.overruns, 0);
        sound.trigger(Direction::Rx, Trigger::Stop).unwrap();
        assert_eq!(sound.state(Direction::Rx), State::Ready);
    }
}
