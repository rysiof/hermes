"""The check of a recording, against recordings made here: one as it should be, and one for each way a
real one could go wrong."""

import math
import os
import struct
import tempfile
import unittest
import wave

import audio_check

RATE = 48000
AMPLITUDE = 16384
TONES = [(440, 100), (880, 100), (1320, 50)]
EXPECTATION = "rate 48000\nchannels 2\namplitude 16384\n" + "".join(f"tone {f} {ms}\n" for f, ms in TONES)


def tones(sequence=TONES):
    """A sine at each frequency in turn, its phase carried from one to the next, as the image makes them."""
    samples, phase = [], 0.0
    for frequency, ms in sequence:
        for _ in range(RATE * ms // 1000):
            samples.append(round(AMPLITUDE * math.sin(phase)) if frequency else 0)
            phase += 2 * math.pi * frequency / RATE
    return samples


def write(path, samples, lead=480, tail=960):
    """As QEMU writes it: stereo, with silence before the first block and after the last."""
    padded = [0] * lead + samples + [0] * tail
    with wave.open(path, "wb") as wav:
        wav.setnchannels(2)
        wav.setsampwidth(2)
        wav.setframerate(RATE)
        wav.writeframes(b"".join(struct.pack("<hh", x, x) for x in padded))


class AudioCheckTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.directory.name, "audio.wav")

    def tearDown(self):
        self.directory.cleanup()

    def problems(self, samples):
        write(self.path, samples)
        return audio_check.check(self.path, EXPECTATION)

    def test_what_was_meant_passes(self):
        self.assertEqual(self.problems(tones()), [])

    def test_a_block_lost_is_found(self):
        samples = tones()
        del samples[2400:2880]
        problems = self.problems(samples)
        self.assertTrue(any("dropped or repeated" in p for p in problems), problems)
        self.assertTrue(any("a step of" in p for p in problems), problems)

    def test_a_block_repeated_is_found(self):
        samples = tones()
        samples[3000:3000] = samples[2520:3000]
        self.assertTrue(any("dropped or repeated" in p for p in self.problems(samples)))

    def test_silence_put_in_is_found(self):
        samples = tones()
        samples[5000:5000] = [0] * 480
        problems = self.problems(samples)
        self.assertTrue(any("a step of" in p for p in problems), problems)

    def test_tones_out_of_order_are_found(self):
        problems = self.problems(tones([(880, 100), (440, 100), (1320, 50)]))
        self.assertTrue(any("heard [880, 440, 1320]" in p for p in problems), problems)

    def test_a_tone_too_short_is_found(self):
        problems = self.problems(tones([(440, 100), (880, 70), (1320, 80)]))
        self.assertTrue(any("880 Hz lasted" in p for p in problems), problems)

    def test_too_quiet_is_found(self):
        problems = self.problems([x // 2 for x in tones()])
        self.assertTrue(any("peak" in p for p in problems), problems)

    def test_nothing_at_all_is_found(self):
        self.assertEqual(self.problems([0] * 1000), ["nothing was played: 2440 samples, all quiet"])

    def test_the_wrong_rate_is_found(self):
        write(self.path, tones())
        with wave.open(self.path, "rb") as wav:
            frames = wav.readframes(wav.getnframes())
        with wave.open(self.path, "wb") as wav:
            wav.setnchannels(2)
            wav.setsampwidth(2)
            wav.setframerate(44100)
            wav.writeframes(frames)
        self.assertIn("recorded at 44100 Hz", audio_check.check(self.path, EXPECTATION)[0])

    def test_a_missing_recording_says_so(self):
        self.assertIn("can't be read", audio_check.check(self.path, EXPECTATION)[0])

    def test_an_expectation_must_make_sense(self):
        with self.assertRaises(ValueError):
            audio_check.parse_expectation("rate 48000\ntone 440\n")
        with self.assertRaises(ValueError):
            audio_check.parse_expectation("rate 48000\nchannels 2\n")


if __name__ == "__main__":
    unittest.main()
