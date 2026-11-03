// What both of virtio's sound tests share, included by each with `ON_PCI` saying which transport it's on.

use hermes::audio::{self, AudioError, Config, Direction, Format, Sound, State, Trigger};
use hermes::dsp::Q15;
use hermes::dsp::osc::{Oscillator, Waveform};
use hermes_drivers::audio::virtio::virtio_sound0::SOUND;

const RATE: u32 = 48_000;
/// Stereo, 16 bits.
const FRAME: usize = 4;

/// A period of `ms`, stereo at 48 kHz.
const fn config(ms: usize, blocks: u8) -> Config {
    Config {
        format: Format::S16,
        channels: 2,
        rate: RATE,
        block_size: ms * 48 * FRAME,
        timeout_ms: 2000,
        blocks,
    }
}

fn sound() -> Sound {
    let sound = audio::get("sound0").expect("the device should have been found");
    for direction in [Direction::Tx, Direction::Rx] {
        let _ = sound.trigger(direction, Trigger::Drop);
    }
    sound
}

fn found_where_expected() {
    let sound = sound();
    let (mmio, pci) = hermes_drivers::virtio::claims();
    assert_eq!((mmio, pci), if ON_PCI { (0, 1) } else { (1, 0) });
    assert!(sound.by_interrupt(), "the devicetree should have said where its interrupt is");
    let (description, output, input) = SOUND.description().unwrap();
    assert_eq!(description.streams, 2, "QEMU's has one each way");
    let (_, output) = output.expect("an output stream");
    let (_, input) = input.expect("an input stream");
    assert!(output.output && !input.output);
    assert!(output.supports(&config(10, 0)));
    assert!(!output.supports(&Config { rate: 12_345, ..config(10, 0) }));
}

/// Fills a block with what an oscillator makes, the same on both sides.
fn fill(osc: &mut Oscillator, block: &mut [u8]) {
    for frame in block.chunks_exact_mut(FRAME) {
        let sample = osc.next_sample().to_le_bytes();
        frame[..2].copy_from_slice(&sample);
        frame[2..].copy_from_slice(&sample);
    }
}

/// Writes blocks of `config` as long as `more` gives them, `depth` ahead before starting, and drains.
/// Underruns are put right by preparing and starting again, and counted.
fn stream(sound: &Sound, config: &Config, mut more: impl FnMut(&mut [u8]) -> bool) -> u32 {
    sound.configure(Direction::Tx, config).unwrap();
    let depth = config.depth(sound.device().slots());
    let mut block = [0u8; 4096];
    let block = &mut block[..config.block_size];
    let mut queued = 0;
    let mut recovered = 0;
    while more(block) {
        loop {
            match sound.write(block) {
                Ok(()) => break,
                Err(AudioError::InvalidState) if sound.state(Direction::Tx) == State::Error => {
                    sound.trigger(Direction::Tx, Trigger::Prepare).unwrap();
                    recovered += 1;
                    queued = 0;
                }
                Err(error) => panic!("writing: {error:?}"),
            }
        }
        queued += 1;
        if queued == depth && sound.state(Direction::Tx) == State::Ready {
            sound.trigger(Direction::Tx, Trigger::Start).unwrap();
        }
    }
    if sound.state(Direction::Tx) == State::Ready {
        sound.trigger(Direction::Tx, Trigger::Start).unwrap();
    }
    let ended = sound.drain(Direction::Tx, 5000).unwrap();
    assert!(ended == State::Ready || ended == State::Error, "{ended:?}");
    let underruns = sound.stats(Direction::Tx).underruns;
    assert!(underruns >= recovered);
    underruns
}
