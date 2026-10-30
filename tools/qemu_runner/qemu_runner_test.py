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


if __name__ == "__main__":
    unittest.main()
