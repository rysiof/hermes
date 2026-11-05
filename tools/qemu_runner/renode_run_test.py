"""What renode_run.py makes of Renode's log and what it asks Renode to do, without Renode."""

import unittest

import renode_radio
import renode_run


class ExitStatus(unittest.TestCase):
    def test_semihosting_success_is_zero(self):
        line = "[12:00:00.0000] [INFO] cpu.semihosting: Program exited with reason ADP_Stopped_ApplicationExit(0x20026)"
        self.assertEqual(renode_run.exit_status("semihosting", line), 0)

    def test_semihosting_run_time_error_is_failure(self):
        line = "[INFO] cpu.semihosting: Program exited with reason ADP_Stopped_RunTimeErrorUnknown(0x20023)"
        self.assertEqual(renode_run.exit_status("semihosting", line), 1)

    def test_semihosting_success_with_a_code_is_failure(self):
        line = "cpu.semihosting: Program exited with reason ADP_Stopped_ApplicationExit(0x20026) and exit code 3"
        self.assertEqual(renode_run.exit_status("semihosting", line), 1)

    def test_other_lines_say_nothing(self):
        for kind in ("semihosting", "sifive_test"):
            self.assertIsNone(renode_run.exit_status(kind, "[INFO] hermes: Machine started."))

    def test_finisher_pass_and_fail_are_qemus(self):
        self.assertEqual(renode_run.exit_status("sifive_test", "[INFO] hermes_finisher: hermes-finisher: 0x5555"), 0)
        self.assertEqual(renode_run.exit_status("sifive_test", "hermes-finisher: 0x13333"), 1)
        self.assertEqual(renode_run.exit_status("sifive_test", "hermes-finisher: 0x73333"), 7)

    def test_finisher_reset_is_not_an_end(self):
        self.assertIsNone(renode_run.exit_status("sifive_test", "hermes-finisher: 0x7777"))

    def test_a_kind_only_hears_its_own(self):
        self.assertIsNone(renode_run.exit_status("semihosting", "hermes-finisher: 0x5555"))
        self.assertIsNone(
            renode_run.exit_status("sifive_test", "Program exited with reason ADP_Stopped_ApplicationExit(0x20026)")
        )


class Script(unittest.TestCase):
    def test_the_machine_starts_only_once_someone_listens(self):
        text = renode_run.script("/p/board.repl", "/i/image.elf", "sysbus.usart2", "/t/console", "/t/listening", [])
        lines = text.splitlines()
        self.assertEqual(lines[1], "machine LoadPlatformDescription @/p/board.repl")
        self.assertEqual(lines[2], "sysbus LoadELF @/i/image.elf")
        self.assertIn("connector Connect sysbus.usart2 console", lines)
        self.assertEqual(lines[-1], "start")
        self.assertIn("/t/listening", lines[-2])

    def test_board_commands_come_after_loading(self):
        text = renode_run.script("/p.repl", "/i.elf", "sysbus.uart0", "/c", "/l", ["cpu PerformanceInMips 320"])
        lines = text.splitlines()
        self.assertEqual(lines[4], "cpu PerformanceInMips 320")


class Radio(unittest.TestCase):
    """What renode_radio.py makes of Renode's 802.15.4 medium and SLIP radio, without Renode."""

    def test_channels_are_renodes_ble_numbers(self):
        # 2480 MHz is BLE's 39, 2410 its 3, 2450 its 22; 2405 is no BLE channel, which Renode calls -1.
        self.assertEqual(renode_radio.ble_channel(26), 39)
        self.assertEqual(renode_radio.ble_channel(12), 3)
        self.assertEqual(renode_radio.ble_channel(20), 22)
        self.assertEqual(renode_radio.ble_channel(11), -1)

    def test_a_slip_frame_is_unescaped_and_cut_to_its_phr(self):
        psdu = bytes([0x41, 0xC0, 0xDB, 0x02])
        escaped = bytes([0x00, len(psdu), 0x41, 0xDB, 0xDC, 0xDB, 0xDD, 0x02]) + bytes(5)
        self.assertEqual(renode_radio.unslip(escaped + b"crc!"), psdu)
        self.assertIsNone(renode_radio.unslip(bytes([0, 20, 1, 2]) + b"crc!"))

    def test_each_node_has_its_own_deviceid_and_console(self):
        text = renode_radio.script("/p.repl", ["/a.elf", "/b.elf"], "sysbus.uart0", ["/c0", "/c1"], "/s", 26, "/l", [])
        self.assertIn('mach create "node1"', text)
        self.assertIn('"DEVICEID[0]" 0x2', text)
        self.assertIn("sniffer Channel 39", text)
        self.assertLess(text.index("connector Connect sniffer air"), text.index("start"))


if __name__ == "__main__":
    unittest.main()
