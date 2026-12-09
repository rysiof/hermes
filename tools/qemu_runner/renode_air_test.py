"""What renode_air.py asks Renode to do, and makes of what it says, without Renode."""

import os
import tempfile
import unittest

import renode_air


class Script(unittest.TestCase):
    def script(self, capture=None):
        nodes = [("central", "/c.elf", "sample", None), ("zephyr", "/z.elf", "stranger", None)]
        return renode_air.script(
            "/board.repl",
            "sysbus.uart0",
            nodes,
            ["cpu PerformanceInMips 64"],
            {"central": ['sysbus Tag <0x100000a4, 0x100000a7> "DEVICEADDR[0]" 0x11223344']},
            {"central": "/w/central.console", "zephyr": "/w/zephyr.console"},
            "/w/listening",
            "0.00001",
            capture,
        ).splitlines()

    def test_each_node_is_a_machine_on_the_medium_with_its_own_console(self):
        lines = self.script()
        self.assertEqual(lines[0], 'emulation CreateBLEMedium "air"')
        self.assertIn('emulation SetGlobalQuantum "0.00001"', lines)
        central = lines.index('mach create "central"')
        zephyr = lines.index('mach create "zephyr"')
        self.assertLess(central, zephyr)
        between = lines[central:zephyr]
        self.assertIn("connector Connect sysbus.radio air", between)
        self.assertIn("sysbus LoadELF @/c.elf", between)
        self.assertIn("cpu PerformanceInMips 64", between)
        self.assertTrue(any("DEVICEADDR[0]" in line for line in between), "its own command")
        self.assertFalse(any("DEVICEADDR[0]" in line for line in lines[zephyr:]), "only its own")
        self.assertIn('emulation CreateUartPtyTerminal "zephyr_console" "/w/zephyr.console" true', lines)
        self.assertEqual(lines[-1], "start")

    def test_the_capture_hooks_the_medium_before_starting(self):
        lines = self.script(capture="/w/air.txt")
        hook = next(i for i, line in enumerate(lines) if "FrameProcessed" in line)
        self.assertLess(hook, lines.index("start"))
        self.assertIn("externals.air", lines[hook])
        self.assertFalse(any("FrameProcessed" in line for line in self.script()))

    def test_the_capture_is_written_under_a_lock(self):
        # Machines send at once from their own threads: a bare StreamWriter garbled a line into NULs.
        hook = next(line for line in self.script(capture="/w/air.txt") if "FrameProcessed" in line)
        self.assertIn("hermes_capture = System.IO.TextWriter.Synchronized(", hook)
        self.assertIn("hermes_capture.WriteLine(", hook)


class Capture(unittest.TestCase):
    FRAME = "4427 zephyr1:sysbus.radio 2426 d6be898e601101ccbbaa00c0"

    def test_whole_frames_are_fine(self):
        self.assertEqual(renode_air.capture_problems(f"{self.FRAME}\n{self.FRAME}\n"), [])

    def test_a_garbled_line_is_a_problem_not_a_crash(self):
        problems = renode_air.capture_problems(f"{self.FRAME}\n" + "\x00" * 118 + f"{self.FRAME}\n")
        self.assertEqual(len(problems), 1)
        self.assertIn("line 2", problems[0])
        self.assertEqual(len(renode_air.capture_problems(f"{self.FRAME}\n4427 zephyr1:sysbus.radio 24")), 1)


class Log(unittest.TestCase):
    def test_a_line_says_which_machine_it_is_about(self):
        line = "[12:00:00.0000] [INFO] central/cpu.semihosting: Program exited with reason ADP_Stopped_ApplicationExit(0x20026)"
        self.assertEqual(renode_air.MACHINE_RE.search(line)[1], "central")
        self.assertEqual(renode_air.MACHINE_RE.search("[INFO] zephyr: Machine paused.")[1], "zephyr")


class Judging(unittest.TestCase):
    def nodes(self, judges):
        with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
            f.write("Connected\n\\[NOTIFICATION\\].*\n")
        self.addCleanup(os.unlink, f.name)
        return renode_air.parse_nodes(["a=/a.elf", "b=/b.elf"], [j.format(f.name) for j in judges])

    def test_a_stranger_is_done_by_its_transcript_alone(self):
        (_, _, _, _), (name, _, kind, patterns) = self.nodes(["b=stranger:{}"])
        node = renode_air.Node(name, kind, patterns)
        self.assertFalse(node.done())
        node.output += b"booting\nConnected\n[NOTIFICATION] 72 bpm\n"
        self.assertTrue(node.done())
        self.assertEqual(node.verdict(False), [])

    def test_a_node_not_judged_otherwise_is_a_test(self):
        (name, _, kind, patterns), _ = self.nodes([])
        self.assertEqual(kind, "test")
        node = renode_air.Node(name, kind, patterns)
        node.output += b"HERMES-TEST-BEGIN suite=s cases=1\nHERMES-CASE name=x result=PASS\nHERMES-TEST-END passed=1 failed=0 skipped=0\n"
        self.assertFalse(node.done())
        node.status = 0
        self.assertTrue(node.done())
        self.assertEqual(node.verdict(False), [])

    def test_a_sample_needs_its_ending_and_its_transcript(self):
        (name, _, kind, patterns), _ = self.nodes(["a=sample:{}"])
        node = renode_air.Node(name, kind, patterns)
        node.output += b"Connected\n"
        node.status = 0
        self.assertTrue(any("NOTIFICATION" in p for p in node.verdict(False)))
        node.status = None
        self.assertIn("timed out", node.verdict(True))

    def test_a_sample_or_stranger_without_a_transcript_is_refused(self):
        with self.assertRaises(SystemExit):
            renode_air.parse_nodes(["a=/a.elf"], ["a=stranger"])


if __name__ == "__main__":
    unittest.main()
