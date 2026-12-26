import argparse
import base64
import binascii
import contextlib
import io
import os
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

import can_peer
import qemu_runner as runner
import tap_peer

GOOD = """\
HERMES-TEST-BEGIN suite=s cases=2
HERMES-CASE name=a result=PASS
HERMES-CASE name=b result=PASS
HERMES-TEST-END passed=2 failed=0 skipped=0
"""


def problems(output, status=0, timed_out=False):
    return runner.verdict(runner.parse(output), status, 0, timed_out)


class HostProgramTest(unittest.TestCase):
    """What a run comes to where the host hasn't what it needs, before anything of it is started."""

    def run_without(self, no_skip, *programs):
        output = io.StringIO()
        argv = ["qemu_runner.py", "--image=/nonexistent", f"--exit-kind={min(runner.SUCCESS_STATUS)}"]
        argv += [f"--host-program={name}" for name in programs]
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.dict(os.environ, HERMES_NO_SKIP=no_skip),
            contextlib.redirect_stdout(output),
        ):
            return runner.main(), output.getvalue()

    def test_a_missing_program_is_said_and_passed_over(self):
        self.assertEqual(
            self.run_without("", "sh", "no-such-program"), (0, "SKIP: no program no-such-program on this host\n")
        )

    def test_unless_the_run_refuses_that(self):
        status, said = self.run_without("1", "no-such-program")
        self.assertEqual(status, 1)
        self.assertTrue(said.startswith("FAIL: no program no-such-program on this host"), said)

    def test_a_program_there_is_isnt_missing(self):
        self.assertIsNone(runner.host_tools.missing(["sh"]))
        self.assertIsNone(runner.host_tools.missing([]))


class BenchTest(unittest.TestCase):
    TREE = """/machine (mps2-an385-machine)
  /peripheral-anon (container)
  /unattached (container)
    /device[6] (cortex-a53-arm-cpu)
    /device[7] (pl061)
      /pl061[0] (memory-region)
    /device[8] (gpio-key)
"""

    def test_finds_an_object_by_its_type(self):
        self.assertEqual(runner.qom_path_of_type(self.TREE, "pl061"), "/machine/unattached/device[7]")
        self.assertEqual(runner.qom_path_of_type(self.TREE, "gpio-key"), "/machine/unattached/device[8]")
        self.assertIsNone(runner.qom_path_of_type(self.TREE, "pl011"))

    def test_only_a_whole_request_is_a_request(self):
        self.assertIsNone(runner.BENCH_RE.search("HERMES-BENCH nonsense"))
        found = runner.BENCH_RE.search("x HERMES-BENCH 0x2000 monitor system_powerdown\n")
        self.assertEqual((found[1], found[2], found[3]), ("0x2000", "monitor", "system_powerdown"))


class VerdictTest(unittest.TestCase):
    def test_complete_run_passes(self):
        self.assertEqual(problems(GOOD), [])

    def test_other_output_between_lines_is_ignored(self):
        self.assertEqual(problems("boot\n" + GOOD.replace("HERMES-CASE name=b", "noise\nHERMES-CASE name=b")), [])

    def test_bad_exit_status_fails_even_with_clean_output(self):
        self.assertIn("exit status 1, expected 0", problems(GOOD, status=1))

    def test_timeout_fails_even_with_clean_output(self):
        self.assertIn("timed out", problems(GOOD, timed_out=True))

    def test_no_output_at_all_fails(self):
        result = problems("")
        self.assertIn("no HERMES-TEST-BEGIN line", result)
        self.assertIn("no HERMES-TEST-END line", result)

    def test_missing_end_fails(self):
        self.assertIn("no HERMES-TEST-END line", problems(GOOD.replace("HERMES-TEST-END", "X")))

    def test_case_count_mismatch_fails(self):
        result = problems(GOOD.replace("cases=2", "cases=3"))
        self.assertIn("2 case(s) reported, 3 announced", result)

    def test_failed_case_fails_even_if_end_line_disagrees(self):
        result = problems(GOOD.replace("name=b result=PASS", "name=b result=FAIL"))
        self.assertIn("failed: b", result)

    def test_end_line_reporting_failures_fails(self):
        self.assertIn("1 failed case(s)", problems(GOOD.replace("failed=0", "failed=1")))

    def test_case_detail_is_kept(self):
        result = runner.parse("HERMES-CASE name=a result=FAIL file=x.rs line=3\n")
        self.assertEqual(result.cases, [("a", "FAIL", "file=x.rs line=3")])


class LogTest(unittest.TestCase):
    def check(self, output, log=None, telemetry=None):
        with tempfile.TemporaryDirectory() as directory:
            elf = os.path.join(directory, "image")
            with open(elf, "wb") as f:
                f.write(_empty_elf())
            args = argparse.Namespace(image=elf, log_expect=None, telemetry_expect=None)
            if log is not None:
                args.log_expect = os.path.join(directory, "log")
                with open(args.log_expect, "w", encoding="utf-8") as f:
                    f.write(log)
            if telemetry is not None:
                args.telemetry_expect = os.path.join(directory, "telemetry")
                with open(args.telemetry_expect, "w", encoding="utf-8") as f:
                    f.write(telemetry)
            return runner.check_logs(args, output)

    def test_nothing_asked_nothing_checked(self):
        self.assertEqual(self.check("anything"), [])

    def test_exact_text_passes_and_times_and_threads_do_not_count(self):
        output = "boot\n[00001.000] <inf> t3 m: hello\nHERMES-CASE x\n"
        self.assertEqual(self.check(output, log="<inf> m: hello\n"), [])

    def test_different_text_fails(self):
        output = "[00001.000] <inf> t3 m: hello\n"
        self.assertIn("log differs", self.check(output, log="<inf> m: goodbye\n")[0])
        self.assertIn("log differs", self.check(output, log="")[0])
        self.assertIn("log differs", self.check("", log="<inf> m: hello\n")[0])

    def test_telemetry_lines_must_be_there(self):
        reply = bytes([0x54, 0x48, 1, 1, 1, 0, 0xFF, 0xFF, 1, 0, 1, 1, ord("a"), 5, 0, 0, 0, 0, 0, 0, 0])
        frame = f"HTEL1:{base64.b64encode(reply).decode()}*{binascii.crc_hqx(reply, 0):04x}\n"
        self.assertEqual(self.check(frame, telemetry="a counter 5\n"), [])
        self.assertIn("missing", self.check(frame, telemetry="a counter 6\n")[0])
        self.assertIn("missing", self.check("", telemetry="a counter 5\n")[0])


class TranscriptTest(unittest.TestCase):
    def problems(self, transcript, output, status=0, timed_out=False):
        return runner.sample_verdict(runner.read_transcript(transcript), output, status, 0, timed_out)

    def test_lines_in_order_with_others_between_pass(self):
        output = "boot\r\nhello\r\nnoise\ncount 3\ndone\n"
        self.assertEqual(self.problems("# a comment\nhello\n\ncount \\d+\ndone\n", output), [])

    def test_a_pattern_is_for_the_end_of_a_line(self):
        self.assertIn("'hello'", self.problems("hello", "hello there\n")[0])
        self.assertEqual(self.problems("hello", "Booting from ROM..hello\n"), [])

    def test_out_of_order_fails(self):
        self.assertIn("line 2", self.problems("b\na", "a\nb\n")[0])

    def test_one_line_cant_count_twice(self):
        self.assertTrue(self.problems("a\na", "a\n"))

    def test_how_it_ended_still_counts(self):
        self.assertIn("exit status 1, expected 0", self.problems("done", "done\n", status=1)[0])
        self.assertIn("timed out", self.problems("done", "done\n", timed_out=True)[0])

    def test_no_test_lines_needed(self):
        self.assertEqual(self.problems("", ""), [])


def _empty_elf():
    # A section table with only its names, and no dictionary, as a string-mode image has.
    names = b"\0.shstrtab\0"
    header = bytearray(64)
    header[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<Q", header, 0x28, 64 + len(names))
    struct.pack_into("<HHH", header, 0x3A, 64, 2, 1)
    null = bytes(64)
    table = struct.pack("<IIQQQQIIQQ", 1, 3, 0, 0, 64, len(names), 0, 0, 1, 0)
    return bytes(header) + names + null + table


class ResetWitnessTest(unittest.TestCase):
    def log(self, text):
        path = os.path.join(os.environ.get("TEST_TMPDIR", "/tmp"), "resets.log")
        with open(path, "w") as f:
            f.write(text)
        return path

    def test_only_reset_lines_count(self):
        path = self.log("CPU Reset (CPU 0)\nRAX=0\nCPU Reset (CPU 0)\nnot a CPU Reset\n")
        self.assertEqual(runner.count_resets(path), 2)

    def test_the_expected_number_passes(self):
        path = self.log("CPU Reset (CPU 0)\n" * 3)
        self.assertEqual(runner.check_resets(3, path), [])

    def test_too_few_fails(self):
        path = self.log("CPU Reset (CPU 0)\n")
        self.assertEqual(runner.check_resets(3, path), ["QEMU logged 1 CPU resets, expected 3"])

    def test_no_log_at_all_fails(self):
        self.assertEqual(runner.count_resets("/nonexistent/log"), 0)
        self.assertTrue(runner.check_resets(3, "/nonexistent/log"))


class TerminalTest(unittest.TestCase):
    def rendered(self, *chunks):
        terminal = runner.Terminal()
        for chunk in chunks:
            terminal.feed(chunk)
        return terminal.lines, terminal.partial()

    def test_plain_lines_and_a_partial_one(self):
        self.assertEqual(self.rendered(b"one\r\ntwo\nthr"), (["one", "two"], "thr"))

    def test_rubbing_out_and_inserting_as_a_line_editor_does(self):
        self.assertEqual(self.rendered(b"ab\b \bc"), ([], "ac"))
        self.assertEqual(self.rendered(b"abd\x1b[1Dc\x1b[K"), ([], "abc"))
        self.assertEqual(self.rendered(b"prompt> half\r\x1b[Kother\nprompt> half"), (["other"], "prompt> half"))

    def test_escapes_split_across_chunks(self):
        self.assertEqual(self.rendered(b"abc\x1b", b"[", b"2", b"D", b"X"), ([], "aXc"))

    def test_clearing_the_screen(self):
        self.assertEqual(self.rendered(b"junk\x1b[2J\x1b[Hok"), ([], "ok"))

    def test_a_column_past_the_end_fills_with_spaces(self):
        self.assertEqual(self.rendered(b"a\x1b[2Cb"), ([], "a  b"))


class SessionTest(unittest.TestCase):
    def play(self, script, *outputs):
        sent = []
        session = runner.Session(runner.parse_session(script), sent.append)
        session.feed(b"")
        for output in outputs:
            session.feed(output)
        return session, sent

    def test_sends_only_once_what_came_before_has_appeared(self):
        session, sent = self.play("< ready\n> go\n< done\n")
        self.assertEqual(sent, [])
        session.feed(b"boot noise\nready\n")
        self.assertEqual(sent, [b"go\r"])
        self.assertFalse(session.finished())
        session.feed(b"done\n")
        self.assertEqual(session.verdict(), [])

    def test_an_unexpected_line_fails_once_it_has_sent_anything(self):
        session, _ = self.play("> go\n< done\n", b"wrong\n")
        self.assertIn("got 'wrong'", session.verdict()[0])

    def test_noise_from_booting_doesnt_count_as_a_reply(self):
        session, sent = self.play("<_ prompt> \n> go\n< done\n", b"firmware says hello\nprompt> ")
        self.assertEqual(sent, [b"go\r"])
        session.feed(b"\r\x1b[Kdone\n")
        self.assertEqual(session.verdict(), [])

    def test_the_harness_lines_are_nobodys_business(self):
        session, _ = self.play("> go\n< done\n", b"HERMES-CASE name=a result=PASS\ndone\n")
        self.assertEqual(session.verdict(), [])

    def test_regex_has_to_match_the_whole_line(self):
        session, _ = self.play("> go\n<~ a\\d\n", b"a1b\n")
        self.assertTrue(session.verdict())
        session, _ = self.play("> go\n<~ a\\d\n", b"a1\n")
        self.assertEqual(session.verdict(), [])

    def test_seek_skips_lines(self):
        session, _ = self.play("> go\n<* found\n< next\n", b"x\ny\nfound\nnext\n")
        self.assertEqual(session.verdict(), [])

    def test_partial_waits_for_the_line_being_written(self):
        session, sent = self.play("<_ prompt> \n> go\n", b"prom")
        self.assertEqual(sent, [])
        session.feed(b"pt> ")
        self.assertEqual(sent, [b"go\r"])

    def test_escapes_in_what_is_sent(self):
        _, sent = self.play(">| a\\tb\\e[A\\x03\\\\\n")
        self.assertEqual(sent, [b"a\tb\x1b[A\x03\\"])

    def test_a_session_not_finished_is_a_problem(self):
        session, _ = self.play("> go\n< done\n")
        self.assertIn("never got to", session.verdict()[0])

    def test_nonsense_in_a_session_is_refused(self):
        with self.assertRaises(ValueError):
            runner.parse_session("what\n")


class FeederTest(unittest.TestCase):
    def test_each_ask_gets_the_next_file_whole(self):
        sent = []
        feeder = runner.Feeder([b"\x0f\x00\x01", b"\xc8\x18"], sent.append)
        feeder.handle("boot noise")
        self.assertEqual(sent, [])
        feeder.handle("HERMES-FEED\r")
        self.assertEqual(sent, [b"\x0f\x00\x01"])
        feeder.handle("HERMES-FEED")
        self.assertEqual(sent, [b"\x0f\x00\x01", b"\xc8\x18"])
        self.assertEqual(feeder.problems(), [])

    def test_asking_too_often_or_too_little_is_a_problem(self):
        feeder = runner.Feeder([b"a"], lambda _: None)
        self.assertIn("1 file(s) for it", feeder.problems()[0])
        feeder.handle("HERMES-FEED")
        feeder.handle("HERMES-FEED")
        self.assertIn("only 1 file(s)", feeder.problems()[0])

    def test_only_the_whole_line_asks(self):
        sent = []
        feeder = runner.Feeder([b"a"], sent.append)
        feeder.handle("said HERMES-FEED in passing")
        self.assertEqual(sent, [])


class TapPeerTest(unittest.TestCase):
    """What a peer said and how it ended decide the run, without the namespace and tap device around it."""

    def peer(self, script):
        peer = tap_peer.Peer.__new__(tap_peer.Peer)
        peer.problems = []
        peer.output = ""
        peer.timeout = 10
        peer.process = can_peer.start(["python3", "-c", script])
        return peer

    def test_a_peer_that_ends_well_is_no_problem(self):
        self.assertEqual(self.peer("print('ok: all of it')").finish(), [])

    def test_a_peer_that_fails_fails_the_run_with_its_last_line(self):
        problems = self.peer("print('ok: some'); print('FAIL: the rest'); raise SystemExit(1)").finish()
        self.assertEqual(problems, ["tap peer failed: FAIL: the rest"])

    def test_a_peer_that_never_ends_fails_the_run(self):
        peer = self.peer("import time; time.sleep(60)")
        peer.timeout = 0.5
        self.assertEqual(peer.finish(), ["tap peer: didn't finish"])

    def test_a_peer_that_leaves_something_running_with_its_output_is_not_waited_for(self):
        peer = self.peer(
            "import subprocess; print(subprocess.Popen(['sleep', '60']).pid, flush=True); print('FAIL: no', flush=True)"
        )
        peer.timeout = 1
        began = time.monotonic()
        self.assertEqual(peer.finish(), ["tap peer: didn't finish"])
        self.assertLess(time.monotonic() - began, 30)
        left, said = peer.output.splitlines()
        self.assertEqual(said, "FAIL: no")
        # Killed with the peer: gone, or a zombie, a moment after it let go of the pipe.
        deadline = time.monotonic() + 20
        while self.is_running(left):
            self.assertLess(time.monotonic(), deadline, "it was left running")
            time.sleep(0.01)

    @staticmethod
    def is_running(pid):
        try:
            with open(f"/proc/{pid}/stat", encoding="ascii") as stat:
                return stat.read().rsplit(") ", 1)[1][0] not in "ZX"
        except (FileNotFoundError, ProcessLookupError):
            return False


class ScreenTest(unittest.TestCase):
    def test_a_ppm_round_trips(self):
        pixels = bytes(range(2 * 3 * 3))
        self.assertEqual(runner.read_ppm(runner.write_ppm(2, 3, pixels)), (2, 3, pixels))

    def test_only_the_references_corner_of_a_bigger_screen_counts(self):
        reference = (2, 2, bytes([1, 2, 3] * 4))
        screen = bytearray([9, 9, 9] * 3 * 3)
        for y in range(2):
            for x in range(2):
                at = (y * 3 + x) * 3
                screen[at : at + 3] = bytes([1, 2, 3])
        self.assertEqual(runner.count_differences((3, 3, bytes(screen)), reference), 0)
        screen[(1 * 3 + 1) * 3] = 0
        self.assertEqual(runner.count_differences((3, 3, bytes(screen)), reference), 1)

    def test_a_screen_smaller_than_its_reference_differs_everywhere(self):
        self.assertEqual(runner.count_differences((1, 1, bytes(3)), (2, 2, bytes(12))), 4)

    def test_bench_lines_for_qmp_and_golden_are_understood(self):
        line = 'HERMES-BENCH 0x1000 qmp {"execute": "input-send-event"}'
        self.assertEqual(runner.BENCH_RE.search(line)[2], "qmp")
        self.assertEqual(runner.BENCH_RE.search("HERMES-BENCH 0x10 golden 0x20 name")[3], "0x20 name")

    def test_outputs_are_read_from_the_irq_lines_among_qtests_answers(self):
        class Qtest:
            """QEMU's side: each command answered OK, after whatever lines it had waiting."""

            def __init__(self):
                self.sent, self.waiting = [], ["IRQ raise 4", "IRQ raise 34", "IRQ lower 4"]

            def write(self, text):
                self.sent.append(text.strip())
                self.waiting.append("OK")

            def flush(self):
                pass

            def readline(self):
                return self.waiting.pop(0) + "\n"

        bench = runner.Bench()
        bench.qtest_file = Qtest()
        bench.read_outputs("0x1000 /machine/soc/gpio")
        sent = bench.qtest_file.sent
        self.assertEqual(sent[0], "irq_intercept_out /machine/soc/gpio")
        written = {int(c.split()[1], 16): int(c.split()[2], 16) for c in sent if c.startswith("writeb")}
        self.assertEqual(int.from_bytes(bytes(written[0x1000 + i] for i in range(8)), "little"), 1 << 34)
        with self.assertRaises(RuntimeError):
            bench.read_outputs("0x1000 /machine/other")


if __name__ == "__main__":
    unittest.main()
