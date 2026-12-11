"""A syslog receiver's parser, written from RFC 5424's ABNF (section 6), for the messages Hermes's
LOG_BACKEND_NET sends. It's checked against util-linux's `logger --rfc5424`, a sender written by others, in
syslog_peer_test.py.

    SYSLOG-MSG      = HEADER SP STRUCTURED-DATA [SP MSG]
    HEADER          = PRI VERSION SP TIMESTAMP SP HOSTNAME SP APP-NAME SP PROCID SP MSGID
"""

import datetime
import re

_PRINTUSASCII = r"[\x21-\x7e]"
_HEADER = re.compile(
    rb"<(?P<pri>0|[1-9][0-9]{0,2})>"
    rb"(?P<version>[1-9][0-9]{0,2}) "
    rb"(?P<timestamp>-|[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?(?:Z|[+-][0-9]{2}:[0-9]{2})) "
    rb"(?P<hostname>" + _PRINTUSASCII.encode() + rb"{1,255}) "
    rb"(?P<app>" + _PRINTUSASCII.encode() + rb"{1,48}) "
    rb"(?P<procid>" + _PRINTUSASCII.encode() + rb"{1,128}) "
    rb"(?P<msgid>" + _PRINTUSASCII.encode() + rb"{1,32}) "
)
# An SD-ELEMENT: [SD-ID *(SP PARAM-NAME="PARAM-VALUE")], with \" \\ \] escaped inside values.
_SD_NAME = rb"[\x21\x23-\x3c\x3e-\x5c\x5e-\x7e]{1,32}"
_SD_ELEMENT = re.compile(rb"\[" + _SD_NAME + rb'(?: ' + _SD_NAME + rb'="(?:[^"\\\]]|\\["\\\]])*")*\]')
BOM = b"\xef\xbb\xbf"


def parse(data):
    """A message's parts, as a dict of text, or ValueError saying why it isn't one."""
    header = _HEADER.match(data)
    if not header:
        raise ValueError(f"no RFC 5424 header in {data[:80]!r}")
    fields = {key: value.decode("ascii") for key, value in header.groupdict().items()}
    pri = int(fields["pri"])
    if pri > 191:
        raise ValueError(f"PRI {pri} is over 191")
    fields["facility"], fields["severity"] = divmod(pri, 8)
    if fields["timestamp"] != "-":
        stamp = fields["timestamp"].replace("Z", "+00:00")
        try:
            fields["time"] = datetime.datetime.fromisoformat(stamp)
        except ValueError as error:
            raise ValueError(f"TIMESTAMP {fields['timestamp']}: {error}") from None
    rest = data[header.end() :]
    if rest.startswith(b"-"):
        fields["sd"] = "-"
        rest = rest[1:]
    else:
        at = 0
        while element := _SD_ELEMENT.match(rest, at):
            at = element.end()
        if at == 0:
            raise ValueError(f"no STRUCTURED-DATA in {rest[:40]!r}")
        fields["sd"] = rest[:at].decode("utf-8")
        rest = rest[at:]
    if rest:
        if not rest.startswith(b" "):
            raise ValueError("no space before MSG")
        message = rest[1:]
        if message.startswith(BOM):
            message = message[len(BOM) :]
        fields["msg"] = message.decode("utf-8")
    else:
        fields["msg"] = ""
    return fields


class Receiver:
    """What came to the syslog port, each parsed or the reason it couldn't be."""

    def __init__(self):
        self.messages = []

    def take(self, data):
        try:
            self.messages.append(parse(data))
        except ValueError as error:
            self.messages.append({"invalid": str(error)})

    def describe(self, index):
        """One line for the image to check: its fields, or why it isn't a message."""
        if index >= len(self.messages):
            return "none"
        fields = self.messages[index]
        if "invalid" in fields:
            return "invalid " + fields["invalid"].replace("\n", " ")
        keys = ("facility", "severity", "version", "timestamp", "hostname", "app", "procid", "msgid", "sd")
        return " ".join(f"{key}={fields[key]}" for key in keys) + " msg=" + fields["msg"]
