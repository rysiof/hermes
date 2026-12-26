"""The RFC 5424 parser, against util-linux's `logger --rfc5424`, and against messages it must refuse."""

import os
import shutil
import socket
import subprocess
import unittest

import syslog_peer


class ParseTest(unittest.TestCase):
    def test_hermes_form(self):
        fields = syslog_peer.parse(b"<134>1 1970-01-01T00:00:01.234000Z hermes t3 - - - sensor: reading 7")
        self.assertEqual((fields["facility"], fields["severity"]), (16, 6))
        self.assertEqual(fields["hostname"], "hermes")
        self.assertEqual(fields["app"], "t3")
        self.assertEqual(fields["msg"], "sensor: reading 7")
        self.assertEqual(fields["time"].microsecond, 234000)

    def test_rfc_examples(self):
        # RFC 5424's section 6.5, examples 1 and 3.
        one = syslog_peer.parse(
            b"<34>1 2003-10-11T22:14:15.003Z mymachine.example.com su - ID47 - \xef\xbb\xbf'su root' failed for lonvick on /dev/pts/8"
        )
        self.assertEqual(one["msgid"], "ID47")
        self.assertTrue(one["msg"].startswith("'su root'"))
        three = syslog_peer.parse(
            b'<165>1 2003-10-11T22:14:15.003Z mymachine.example.com evntslog - ID47 [exampleSDID@32473 iut="3" '
            b'eventSource="Application" eventID="1011"] An application event log entry...'
        )
        self.assertTrue(three["sd"].startswith("[exampleSDID@32473"))

    def test_refused(self):
        for bad in [
            b"<192>1 - h a - - - x",  # PRI too big
            b"<013>1 - h a - - - x",  # leading zero
            b"<13>0 - h a - - - x",  # version 0
            b"<13>1 1970-13-01T00:00:00Z h a - - - x",  # no month 13
            b"<13>1 1970-01-01T00:00:00.1234567Z h a - - - x",  # 7 digits of fraction
            b"<13>1 - h a - - -x",  # no space before MSG
            b"<13>1 - h  a - - - x",  # an empty field
            b"<13>1 - h a - - [x y=\"1] x",  # unended SD
            b"Jan  1 00:00:00 host app: RFC 3164",
        ]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                syslog_peer.parse(bad)

    @unittest.skipUnless(
        shutil.which("logger") or os.environ.get("HERMES_NO_SKIP", "") not in ("", "0"), "util-linux's logger isn't installed"
    )
    def test_util_linux_logger_is_understood(self):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as bound:
            bound.bind(("127.0.0.1", 0))
            bound.settimeout(10)
            port = bound.getsockname()[1]
            subprocess.run(
                [
                    "logger", "--rfc5424", "--udp", "--server", "127.0.0.1", "--port", str(port),
                    "--tag", "hermes-test", "--priority", "local0.warning", "--id=42",
                    "--msgid", "M1", "--sd-id", "test@32473", "--sd-param", 'k="v"', "hello there",
                ],
                check=True,
                timeout=10,
            )
            data, _ = bound.recvfrom(65535)
        fields = syslog_peer.parse(data)
        self.assertEqual((fields["facility"], fields["severity"]), (16, 4))
        self.assertEqual(fields["app"], "hermes-test")
        self.assertEqual(fields["procid"], "42")
        self.assertEqual(fields["msgid"], "M1")
        self.assertIn('[test@32473 k="v"]', fields["sd"])
        self.assertEqual(fields["msg"], "hello there")

    def test_receiver_describes_each(self):
        receiver = syslog_peer.Receiver()
        receiver.take(b"<134>1 - h t1 - - - m: x")
        receiver.take(b"junk")
        self.assertEqual(
            receiver.describe(0),
            "facility=16 severity=6 version=1 timestamp=- hostname=h app=t1 procid=- msgid=- sd=- msg=m: x",
        )
        self.assertTrue(receiver.describe(1).startswith("invalid "))
        self.assertEqual(receiver.describe(2), "none")


if __name__ == "__main__":
    unittest.main()
