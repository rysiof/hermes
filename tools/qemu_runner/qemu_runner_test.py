import os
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
