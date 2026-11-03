"""What an image played, as QEMU's `-audiodev wav` recorded it, against what it was meant to play.

An expectation is a file of lines:

    # comment
    rate 48000          the WAV's rate, which has to match
    channels 2          and its channels
    amplitude 16384     the peak each tone has, to within 2%
    tone 440 200        a tone's frequency in Hz and how long it lasts in ms, in order
    tone 0 100          a silence

What's checked, on the first channel, between the first sample that isn't silent and the last:

- each tone is there in order, for its length, by Goertzel's power at each expected frequency over Hann windows
  of 10 ms, with the others' and silence's at least 20 dB down;
- the whole is exactly as many samples long as the tones add up to, to within a few samples, so nothing
  was dropped or repeated;
- there's no discontinuity anywhere: no step from one sample to the next bigger than a sine of the highest
  frequency at that amplitude can make, which a lost or repeated block, or silence put in, would be. That
  holds across a change of tone as long as the phase carries on, which the image has to see to.

Only the standard library, so that it runs wherever the runner does.
"""

import math
import struct
import sys
import wave

WINDOW_MS = 10


def parse_expectation(text):
    spec = {"rate": None, "channels": None, "amplitude": None, "tones": []}
    for number, line in enumerate(text.splitlines(), 1):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        word, *values = line.split()
        if word in ("rate", "channels", "amplitude") and len(values) == 1:
            spec[word] = int(values[0])
        elif word == "tone" and len(values) == 2:
            spec["tones"].append((float(values[0]), float(values[1])))
        else:
            raise ValueError(f"expectation line {number}: can't make sense of {line!r}")
    if not spec["tones"] or None in (spec["rate"], spec["channels"], spec["amplitude"]):
        raise ValueError("an expectation needs a rate, channels, an amplitude and at least one tone")
    return spec


def read_wav(path):
    """The first channel's samples, as ints, and the file's rate and channels."""
    with wave.open(path, "rb") as wav:
        rate, channels, width = wav.getframerate(), wav.getnchannels(), wav.getsampwidth()
        frames = wav.readframes(wav.getnframes())
    if width != 2:
        raise ValueError(f"{width * 8}-bit samples, where 16 are expected")
    samples = struct.unpack(f"<{len(frames) // 2}h", frames[: len(frames) // 2 * 2])
    return list(samples[::channels]), rate, channels


def hann(size):
    return [0.5 - 0.5 * math.cos(2 * math.pi * n / (size - 1)) for n in range(size)]


def goertzel(samples, rate, frequency, weights):
    """The power at a frequency, through a window, normalised so that a sine of amplitude A comes out as
    A². The window keeps a tone a few hundred hertz away from leaking in, which a plain block of 10 ms,
    not a whole number of cycles of anything, would let it."""
    coefficient = 2 * math.cos(2 * math.pi * frequency / rate)
    s1 = s2 = 0.0
    for x, w in zip(samples, weights):
        s1, s2 = x * w + coefficient * s1 - s2, s1
    power = s1 * s1 + s2 * s2 - coefficient * s1 * s2
    return power * 4 / (sum(weights) ** 2)


def segments(samples, rate, frequencies, floor):
    """Runs of windows, as (frequency, windows), where each window is put down to the expected frequency
    with the most power, or to 0 if it's quiet or nothing stands out by 20 dB."""
    size = rate * WINDOW_MS // 1000
    weights = hann(size)
    runs = []
    for start in range(0, len(samples) - size + 1, size):
        window = samples[start : start + size]
        powers = sorted(((goertzel(window, rate, f, weights), f) for f in frequencies if f), reverse=True)
        loudest = powers[0] if powers else (0, 0)
        second = powers[1][0] if len(powers) > 1 else 0
        if loudest[0] < floor or loudest[0] < 100 * second:
            frequency = 0
        else:
            frequency = loudest[1]
        if runs and runs[-1][0] == frequency:
            runs[-1][1] += 1
        else:
            runs.append([frequency, 1])
    return [tuple(run) for run in runs]


def listing(frequencies):
    return "[" + ", ".join(f"{f:g}" for f in frequencies) + "]"


def check(path, expectation):
    """The problems with what's in `path`, against the expectation's text. Empty is a pass."""
    spec = parse_expectation(expectation)
    try:
        samples, rate, channels = read_wav(path)
    except (OSError, EOFError, ValueError, wave.Error) as error:
        return [f"the recording can't be read: {error}"]
    problems = []
    if rate != spec["rate"] or channels != spec["channels"]:
        return [f"recorded at {rate} Hz with {channels} channels, expected {spec['rate']} Hz with {spec['channels']}"]
    amplitude = spec["amplitude"]
    quiet = amplitude * 0.02
    sounding = [i for i, x in enumerate(samples) if abs(x) > quiet]
    if not sounding:
        return [f"nothing was played: {len(samples)} samples, all quiet"]
    first, last = sounding[0], sounding[-1]
    # A sine starting from a phase of 0 is quiet for its first few samples, and ends the same way.
    played = samples[first : last + 1]
    expected = round(sum(ms for _, ms in spec["tones"]) * rate / 1000)
    frequencies = sorted({f for f, _ in spec["tones"]})
    slack = max(3, round(rate / max(frequencies) / 4) + 2)
    print(f"audio_check: {len(samples)} samples at {rate} Hz, sounding for {len(played)}, expected {expected}")
    if abs(len(played) - expected) > slack:
        problems.append(f"played {len(played)} samples, expected {expected}: something was dropped or repeated")

    peak = max(abs(x) for x in played)
    if abs(peak - amplitude) > amplitude * 0.02:
        problems.append(f"peak {peak}, expected {amplitude}")

    # The most a sine of the highest frequency moves in a sample, with room for rounding.
    step = amplitude * 2 * math.sin(math.pi * max(frequencies) / rate) * 1.02 + 2
    for index in range(1, len(played)):
        jump = abs(played[index] - played[index - 1])
        if jump > step:
            problems.append(
                f"a step of {jump} at sample {first + index} ({(first + index) * 1000 / rate:.1f} ms), where at most"
                f" {step:.0f} is possible: a gap, or a block lost or repeated"
            )
            break

    floor = (amplitude * 0.3) ** 2
    found = segments(played, rate, frequencies, floor)
    print("audio_check: heard " + ", ".join(f"{f:g} Hz for {n * WINDOW_MS} ms" for f, n in found))
    # A window straddling two tones belongs to neither, so short runs between are let go.
    heard = [(f, n) for f, n in found if n > 1]
    merged = []
    for f, n in heard:
        if merged and merged[-1][0] == f:
            merged[-1][1] += n
        else:
            merged.append([f, n])
    wanted = [(f, ms) for f, ms in spec["tones"]]
    if [f for f, _ in merged] != [f for f, _ in wanted]:
        problems.append(f"heard {listing(f for f, _ in merged)} Hz, expected {listing(f for f, _ in wanted)} Hz")
    else:
        for (f, n), (_, ms) in zip(merged, wanted):
            if abs(n * WINDOW_MS - ms) > 2 * WINDOW_MS:
                problems.append(f"{f:g} Hz lasted {n * WINDOW_MS} ms, expected {ms:g}")
    return problems


def main():
    """`audio_check.py recording.wav expectation.txt`, for looking at a recording by hand."""
    with open(sys.argv[2], encoding="utf-8") as f:
        problems = check(sys.argv[1], f.read())
    for problem in problems:
        print(f"audio_check: {problem}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
