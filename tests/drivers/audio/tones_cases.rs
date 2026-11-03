// Virtio's sound device, playing a sequence of tones that QEMU records with `-audiodev wav`, for the
// runner to check against `tones.txt`: the frequencies, their order and length, and that nothing was
// lost, repeated or put in between. Included by one image for each transport.

/// As `tones.txt` has them, each 200 ms, which is ten blocks.
const TONES: [u32; 5] = [440, 660, 880, 1320, 1760];
const TONE_MS: usize = 200;
const BLOCK_MS: usize = 20;

hermes::ktest! {
    fn it_is_found_where_expected_with_its_interrupt() {
        found_where_expected();
    }

    fn a_sequence_of_tones_plays_with_nothing_lost_and_every_block_by_interrupt() {
        let sound = sound();
        let config = config(BLOCK_MS, 0);
        // One oscillator throughout, so that the phase carries on from one tone to the next.
        let mut osc = Oscillator::new(Waveform::Sine, RATE, TONES[0], Q15(16384));
        let blocks_per_tone = TONE_MS / BLOCK_MS;
        let mut index = 0;
        let interrupts = sound.interrupts();
        let underruns = stream(&sound, &config, |block| {
            if index == TONES.len() * blocks_per_tone {
                return false;
            }
            if index % blocks_per_tone == 0 {
                osc.set_frequency_millihertz(u64::from(TONES[index / blocks_per_tone]) * 1000);
            }
            fill(&mut osc, block);
            index += 1;
            true
        });
        // The device is done with a block when it's taken it, not when it's been heard: QEMU still has the
        // last of it to write to the file, which it won't if it's told to stop straight away.
        hermes::time::sleep(300);
        let stats = sound.stats(Direction::Tx);
        let (least, mean, most) = sound.latency_us(Direction::Tx);
        hermes::println!(
            "played {} blocks of {} ms, {} deep: latency {}/{}/{} us least/mean/most, {} underruns, {} interrupts",
            stats.blocks,
            BLOCK_MS,
            stats.most_queued,
            least,
            mean,
            most,
            underruns,
            sound.interrupts() - interrupts
        );
        assert_eq!(underruns, 0, "eight blocks of 20 ms ahead should never run out");
        assert_eq!(stats.blocks as usize, TONES.len() * blocks_per_tone);
        assert_eq!(stats.device_xruns, 0, "the device said every block was fine");
        assert!(sound.interrupts() - interrupts > 0, "it was woken by its interrupt");
        // About one a block, as each comes back: an interrupt left unacknowledged comes again and again.
        let woken = sound.interrupts() - interrupts;
        assert!(woken as usize <= 4 * TONES.len() * blocks_per_tone, "{woken} interrupts for 50 blocks");
        // Eight 20 ms blocks queued ahead mean each waits for the seven before it.
        assert!(mean > 100_000 && mean < 400_000, "a mean latency of {mean} us");
    }
}

hermes::ktest_main!("audio_virtio_tones");
