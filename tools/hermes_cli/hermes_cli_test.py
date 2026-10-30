import contextlib
import io
import os
import unittest

import hermes_cli


def run(*argv):
    out = io.StringIO()
    cwd = os.getcwd()
    try:
        with contextlib.redirect_stdout(out):
            status = hermes_cli.main(list(argv))
    finally:
        os.chdir(cwd)
    return status, out.getvalue()


class CliTest(unittest.TestCase):
    def test_lists_every_board(self):
        _, out = run("boards")
        for board in ["native_sim", "qemu_arm64", "qemu_cortex_m3", "qemu_riscv32", "qemu_riscv64", "qemu_x86_64"]:
            self.assertIn(board, out.split())

    def test_config_follows_the_board_and_its_devicetree(self):
        status, out = run("config", "--board", "qemu_arm64")
        self.assertEqual(status, 0)
        self.assertIn("CONFIG_ARCH_ARM64=y", out)
        self.assertIn("CONFIG_UART_PL011=y", out)
        self.assertNotIn("CONFIG_UART_NS16550=y", out)

    def test_unknown_board_is_refused(self):
        with self.assertRaisesRegex(SystemExit, "unknown board"):
            run("config", "--board", "nope")


if __name__ == "__main__":
    unittest.main()
