import argparse
import base64
import binascii
import os
import struct
import tempfile
import unittest

import qemu_runner as runner

GOOD = """\
HERMES-TEST-BEGIN suite=s cases=2
HERMES-CASE name=a result=PASS
HERMES-CASE name=b result=PASS
HERMES-TEST-END passed=2 failed=0 skipped=0
"""


def problems(output, status=0, timed_out=False):
    return runner.verdict(runner.parse(output), status, 0, timed_out)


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


if __name__ == "__main__":
    unittest.main()
