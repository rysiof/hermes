"""The air between a board's `hermes::lorawan` and ns.py's network server, at the far end of the board's second UART:
what `tests/lorawan` has for a radio. See docs/DESIGN.md §7.79 and §7.82.

The device's radio is lines each way, `\\n` at their end:

    tx <dr> <power> <hex>          a frame that's gone out: answered `ok`
    rx <ms since it> <dr> <ms>     a receive window, open that long: answered `frame <hex>`, or `none`

The times are the device's own clock's, so a slow host makes the device late, as a slow kernel would, but not the
downlink. A downlink is heard if it's at the data rate listened for and the window opens before the last five symbols
of its preamble, which is what it takes a receiver to find one: at SF8 that's 15 ms late at most, and at SF12 237 ms.

A downlink nobody heard is counted, and it's a problem unless a window for it was opened, too late: that can be the host's
doing, and the device asks again. A window that wasn't opened, or at another rate, or closed before a preamble could be
found, is the device's.
"""

import threading

import line
import ns

DEV_EUI = bytes.fromhex("0004a30b001a2b3c")
JOIN_EUI = bytes.fromhex("70b3d57ed0000001")
APP_KEY = bytes.fromhex("2b7e151628aed2a6abf7158809cf4f3c")
# RX1's data rate one below the uplink's, RX2's 3 and not EU868's 0, and RX1 two seconds after an uplink rather than one:
# what a device only gets right by the JoinAccept.
RX1_OFFSET = 1
RX2_RATE = 3
RX_DELAY = 2


TO_FIND_ONE = 5


def symbols(count, rate):
    """How long so many symbols are at `rate`, in ms."""
    return count * (1 << (12 - rate)) / 125


def preamble_slack(rate):
    """How late a receiver can be for a frame at `rate`, in ms: all but five of the preamble's 12.25 symbols."""
    return symbols(12.25 - TO_FIND_ONE, rate)


class Air:
    def __init__(self, server, write):
        self.server = server
        self.write = write
        self.buffer = b""
        self.pending = []
        # The windows since the last uplink, as rx is told of them.
        self.windows = []
        self.problems = []
        self.counts = {"tx": 0, "rx1": 0, "rx2": 0, "missed": 0}

    def feed(self, data):
        self.buffer += data
        while b"\n" in self.buffer:
            text, self.buffer = self.buffer.split(b"\n", 1)
            words = text.decode("ascii", "replace").split()
            try:
                answer = {"tx": self.tx, "rx": self.rx}[words[0]](*words[1:])
            except (KeyError, IndexError, TypeError, ValueError) as error:
                self.problems.append(f"not a line of the radio's: {text!r} ({error})")
                continue
            self.write(answer.encode() + b"\n")

    def settle(self):
        """Judges the downlinks that nobody heard, once the windows for them are past."""
        self.counts["missed"] += len(self.pending)
        for at, rate, _ in self.pending:
            if not any(r == rate and opened > at + preamble_slack(rate) for opened, r, _ in self.windows):
                self.problems.append(f"no window for what came {at} ms after an uplink at DR{rate}: {self.windows}")
        self.pending, self.windows = [], []

    def tx(self, rate, _power, frame):
        self.counts["tx"] += 1
        self.settle()
        frame, rate = bytes.fromhex(frame), int(rate)
        joining = frame[0] >> 5 == 0
        # Join windows go by the regional parameters, the rest by the JoinAccept.
        first = 5000 if joining else 1000 * RX_DELAY
        rates = (rate, 0) if joining else (max(rate - RX1_OFFSET, 0), RX2_RATE)
        self.pending = [(at, rates[at != first], down) for at, down in self.server.up(0, frame)]
        for at, _, _ in self.pending:
            if at not in (first, first + 1000):
                self.problems.append(f"the server answered at {at} ms, in neither window")
        return "ok"

    def rx(self, opened, rate, length):
        opened, rate, length = int(opened), int(rate), int(length)
        self.windows.append((opened, rate, length))
        if length < symbols(TO_FIND_ONE, rate):
            self.problems.append(f"a window of {length} ms at DR{rate} is over before a preamble can be found")
        for down in self.pending:
            at, wanted, frame = down
            if rate == wanted and opened <= at + preamble_slack(rate) and at < opened + length:
                self.pending.remove(down)
                self.counts["rx1" if at in (1000 * RX_DELAY, 5000) else "rx2"] += 1
                return f"frame {frame.hex()}"
        return "none"


def main():
    args = line.arguments()
    server = ns.NetworkServer(DEV_EUI, JOIN_EUI, APP_KEY, dl_settings=RX1_OFFSET << 4 | RX2_RATE, rx_delay=RX_DELAY)
    wire = line.Line(args.socket)
    air = Air(server, wire.write)
    lock = threading.Lock()

    def feed(data):
        with lock:
            air.feed(data)

    wire.feed = feed
    wire.serve()
    line.ready()

    def judge():
        with lock:
            air.settle()
            problems = list(air.problems)
            line.say(f"air {air.counts}, server {server.counts}")
            for name, wanted in (("joins", 2), ("acked", 1), ("linkadrans", 1), ("uplinks", 10)):
                if server.counts[name] < wanted:
                    problems.append(f"{name}: {server.counts[name]}, wanted {wanted} at least")
            # A replay would be a DevNonce or an FCnt used twice; a bad MIC is only the test's own, of a wrong key.
            for name, most in (("replays", 0), ("bad_mic", 1)):
                if server.counts[name] > most:
                    problems.append(f"{name}: {server.counts[name]}, wanted {most} at most")
        return problems

    line.run_until_told(judge)


if __name__ == "__main__":
    main()
