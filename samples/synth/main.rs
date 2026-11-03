//! A synthesiser: notes from an oscillator, shaped by an envelope and a low-pass filter, turned down by the
//! device's volume, and played: on virtio's sound device on the boards QEMU has one for, and on the
//! emulated one everywhere else. On the way out each note is listened to, by Goertzel's algorithm for which
//! note it is and by an FFT for its pitch, all in fixed point, so a board with no FPU does the same.
//!
//!     bazel run //samples/synth:synth_virtio_mmio_qemu_arm64
#![no_std]
#![no_main]

use hermes::audio::{self, Channel, Config, Direction, Format, Property, Sound, State, Trigger};
use hermes::dsp::Q15;
use hermes::dsp::biquad::{CascadeQ31, Coefficients};
use hermes::dsp::fft::{Complex, RealFftQ31, peak_bin};
use hermes::dsp::goertzel::GoertzelQ15;
use hermes::dsp::osc::{Envelope, Oscillator, Waveform};
use hermes::{ExitCode, println};

/// A rising arpeggio, in millihertz.
const NOTES: [(&str, u64); 4] = [("C5", 523_251), ("E5", 659_255), ("G5", 783_991), ("C6", 1_046_502)];
const NOTE_MS: u32 = 160;

/// Made by the compiler, in flash.
static FFT_512: RealFftQ31<512> = RealFftQ31::new();
static FFT_128: RealFftQ31<128> = RealFftQ31::new();

/// Which of the notes has the most power in what was played of one.
fn heard(samples: &[i16], rate: u32) -> &'static str {
    let mut best = ("?", 0);
    for (name, millihertz) in NOTES {
        let mut goertzel = GoertzelQ15::new(f64::from(rate), millihertz as f64 / 1000.0);
        goertzel.push(samples);
        if goertzel.power() > best.1 {
            best = (name, goertzel.power());
        }
    }
    best.0
}

/// Plays the notes in blocks of `BLOCK` bytes, listening to `N` samples of each, with an FFT into `bins`,
/// which has room for `N/2 + 1`.
fn play<const BLOCK: usize, const N: usize>(
    sound: Sound,
    rate: u32,
    channels: u8,
    fft: &RealFftQ31<N>,
    bins: &mut [Complex<i32>],
) -> bool {
    let config = Config {
        format: Format::S16,
        channels,
        rate,
        block_size: BLOCK,
        timeout_ms: 2000,
        blocks: 0,
    };
    sound.configure(Direction::Tx, &config).unwrap();
    let frames = BLOCK / (2 * usize::from(channels));
    println!(
        "Hermes synth sample: {} at {} Hz, {} channel{}, {} ms blocks",
        if sound.by_interrupt() {
            "virtio-sound, by interrupt"
        } else {
            "the emulated device"
        },
        rate,
        channels,
        if channels == 1 { "" } else { "s" },
        config.block_us() / 1000
    );
    // A triangle has odd harmonics, which the filter takes the edge off: two sections, a fourth-order Butterworth.
    let cutoff = 2500.0f64.min(f64::from(rate) / 4.0);
    let mut filter = CascadeQ31::new([
        Coefficients::lowpass(f64::from(rate), cutoff, 0.541),
        Coefficients::lowpass(f64::from(rate), cutoff, 1.307),
    ]);
    let mut osc = Oscillator::new(Waveform::Triangle, rate, 440, Q15(26000));
    sound.set_property(Property::OutputVolume(-6), Channel::All).unwrap();
    sound.apply_properties();

    let note_frames = (rate * NOTE_MS / 1000) as usize;
    let mut block = [0u8; BLOCK];
    let mut listened = [0i16; N];
    let mut queued = 0;
    let mut right = true;
    for (name, millihertz) in NOTES {
        osc.set_frequency_millihertz(millihertz);
        let mut envelope = Envelope::new(rate / 200, note_frames as u32 - rate / 200 - rate / 40, rate / 40);
        // What a note sounds like once it's going, for listening to.
        let listen_from = note_frames / 4;
        let mut heard_samples = 0;
        let mut done = 0;
        while done < note_frames {
            let count = frames.min(note_frames - done);
            for (frame, chunk) in block
                .chunks_exact_mut(2 * usize::from(channels))
                .take(count)
                .enumerate()
            {
                let mut sample = [osc.next_sample()];
                envelope.apply(&mut sample);
                let sample = filter.process_sample(sample[0]);
                let at = done + frame;
                if at >= listen_from && heard_samples < N {
                    listened[heard_samples] = sample;
                    heard_samples += 1;
                }
                for side in chunk.as_chunks_mut::<2>().0 {
                    side.copy_from_slice(&sample.to_le_bytes());
                }
            }
            sound.write(&block[..count * 2 * usize::from(channels)]).unwrap();
            queued += 1;
            if queued == sound.device().slots() && sound.state(Direction::Tx) == State::Ready {
                sound.trigger(Direction::Tx, Trigger::Start).unwrap();
            }
            done += count;
        }
        fft.forward(&listened, bins);
        let (bin, _) = peak_bin(bins);
        let peak_hz = bin as u64 * u64::from(rate) / N as u64;
        let which = heard(&listened[..heard_samples], rate);
        let resolution = u64::from(rate) / N as u64;
        let pitch_right = peak_hz.abs_diff(millihertz / 1000) <= resolution;
        right &= which == name && pitch_right;
        println!(
            "note {} at {} Hz: Goertzel hears {}, the FFT's peak is at {} Hz, {}",
            name,
            millihertz / 1000,
            which,
            peak_hz,
            if pitch_right { "within a bin" } else { "WRONG" }
        );
    }
    if sound.state(Direction::Tx) == State::Ready {
        sound.trigger(Direction::Tx, Trigger::Start).unwrap();
    }
    let ended = sound.drain(Direction::Tx, 5000).unwrap();
    let stats = sound.stats(Direction::Tx);
    let (_, mean, most) = sound.latency_us(Direction::Tx);
    println!(
        "played {} blocks with {} underruns, ending {:?}: latency {} us mean, {} us at most",
        stats.blocks, stats.underruns, ended, mean, most
    );
    right && stats.underruns == 0 && ended == State::Ready
}

/// 48 kHz stereo, 10 ms a block. On a stack of its own frame, which the small boards never have to find room for.
#[inline(never)]
fn hi_fi(sound: Sound) -> bool {
    play::<1920, 512>(sound, 48_000, 2, &FFT_512, &mut [Complex::default(); 257])
}

/// Small enough for the boards with 16 KiB of RAM and 2 KiB of stack: 8 kHz mono, 8 ms a block.
#[inline(never)]
fn lo_fi(sound: Sound) -> bool {
    play::<128, 128>(sound, 8000, 1, &FFT_128, &mut [Complex::default(); 65])
}

fn entry() {
    let ok = if let Some(sound) = audio::get("sound0") {
        hi_fi(sound)
    } else if let Some(sound) = audio::get("i2s_emul0") {
        lo_fi(sound)
    } else {
        println!("no sound device");
        false
    };
    // What's been taken by a device isn't all heard yet.
    hermes::time::sleep(100);
    println!("{}", if ok { "done" } else { "something was wrong" });
    hermes::exit(if ok { ExitCode::Success } else { ExitCode::Failure });
}

hermes::main!(entry);
