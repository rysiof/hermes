"""The far end of an image's CTF trace, as serial_peer.py runs a peer: it reads the trace, from QEMU's
`-serial unix:{serial_peer}` or from a file the image had the test bench dump out of its memory, decodes it
with `ctf_read` by Zephyr's metadata, and holds it to what the test says it did.

    --metadata PATH      Zephyr's TSDL file, or the first --data
    --from-file NAME     read $TEST_TMPDIR/NAME at the end, rather than the line
    --expect "EVENT key=value ..."   in this order, among whatever else there is; a value `@x` is bound
                         by the first event it matches and has to be the same after; strings are quoted
                         with '' or bare
    --min-events N       at least that many events

Every byte has to decode: an unknown id, or an event cut short, is a problem. So is time going backwards.
The decoded trace is kept as ctf_trace.txt among the test's outputs.
"""

import argparse
import os
import shlex
import signal
import socket
import sys
import threading

import ctf_read


def parse_expectation(text):
    words = shlex.split(text)
    fields = {}
    for word in words[1:]:
        key, _, value = word.partition("=")
        fields[key] = value
    return words[0], fields


def matches(event, wanted, bound):
    _, name, fields = event
    if name != wanted[0]:
        return None
    new = dict(bound)
    for key, value in wanted[1].items():
        if key not in fields:
            return None
        got = fields[key]
        if value.startswith("@"):
            if value in new and new[value] != got:
                return None
            new[value] = got
        elif isinstance(got, int):
            if got != int(value, 0):
                return None
        elif got != value:
            return None
    return new


def judge(events, expectations, min_events):
    problems = []
    last = None
    for timestamp, name, _ in events:
        if last is not None and timestamp < last:
            problems.append(f"time went back from {last} to {timestamp} at {name}")
            break
        last = timestamp
    if len(events) > 1 and events[0][0] == events[-1][0]:
        problems.append(f"time never moved from {events[0][0]}")
    if len(events) < min_events:
        problems.append(f"{len(events)} events, fewer than {min_events}")
    bound = {}
    at = 0
    for wanted in expectations:
        while at < len(events):
            found = matches(events[at], wanted, bound)
            at += 1
            if found is not None:
                bound = found
                break
        else:
            problems.append(f"no {wanted[0]} {wanted[1]} after what came before it")
            break
    return problems


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--socket", required=True)
    parser.add_argument("--metadata")
    parser.add_argument("--from-file")
    parser.add_argument("--expect", action="append", default=[])
    parser.add_argument("--min-events", type=int, default=1)
    parser.add_argument("--data", action="append", default=[])
    args = parser.parse_args()

    with open(args.metadata or args.data[0], encoding="utf-8") as f:
        metadata = f.read()
    expectations = [parse_expectation(e) for e in args.expect]

    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(args.socket)
    listener.listen(1)
    received = bytearray()
    lock = threading.Lock()

    def take():
        connection, _ = listener.accept()
        while chunk := connection.recv(65536):
            with lock:
                received.extend(chunk)

    threading.Thread(target=take, daemon=True).start()
    stop = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    print("READY", flush=True)
    stop.wait()

    if args.from_file:
        path = os.path.join(os.environ.get("TEST_TMPDIR", "."), args.from_file)
        try:
            with open(path, "rb") as f:
                data = f.read()
        except OSError as error:
            print(f"PROBLEM the trace wasn't dumped: {error}", flush=True)
            return 0
    else:
        with lock:
            data = bytes(received)
    print(f"{len(data)} bytes of trace", flush=True)

    try:
        events = ctf_read.read(metadata, data)
    except ctf_read.CtfError as error:
        print(f"PROBLEM the trace doesn't decode by Zephyr's metadata: {error}", flush=True)
        return 0
    outputs = os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR")
    if outputs:
        with open(os.path.join(outputs, "ctf_trace.txt"), "w", encoding="utf-8") as f:
            f.writelines(ctf_read.format_event(e) + "\n" for e in events)
    print(f"{len(events)} events", flush=True)
    for problem in judge(events, expectations, args.min_events):
        print(f"PROBLEM {problem}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
