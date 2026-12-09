"""Runs several images on Renode at once, a machine each, with their radios on one wireless medium, and judges
each node's console: what docs/DESIGN.md §7.49 runs Bluetooth LE between nodes with.

Each node is an image and how it's judged:

- `test`: as hermes_test judges an image, by its test lines, and how it ended;
- `sample:TRANSCRIPT`: as hermes_sample does, by a transcript of regular expressions and its ending;
- `stranger:TRANSCRIPT`: an image that isn't Hermes', such as Zephyr's own BLE samples, which never ends: only
  its transcript is held to it.

The run passes only if every node does. It ends once every Hermes node has ended and every stranger has printed
its transcript, or at the timeout. The machines' time is kept in step by Renode's global quantum, 10 µs, as its
BLE medium wants, and idle time passes at once, as for one machine.

Renode's BLE medium delivers a packet to every radio on the same channel as the sender's, at the moment it's
sent, and its log of what was sent is `--capture`'s, for a decoder on the host: each line the time, the sender,
the frequency and the bytes, from a hook the script puts on the medium.
"""

import argparse
import os
import re
import select
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tty

import ble_air_check
import qemu_runner
import renode_run

# A key a node agreed, most significant byte first, for the air check to decrypt with: §7.67.
LTK_RE = re.compile(r"air-check ltk: ([0-9a-f]{32})")

# The machine a line of Renode's log is about: `[INFO] central/semihosting: ...` or `[INFO] central: ...`.
MACHINE_RE = re.compile(r"\[(?:INFO|WARNING|ERROR|DEBUG|NOISY)\] ([A-Za-z0-9_]+)[/:]")


def parse_nodes(nodes, judges):
    """The nodes, in order, as (name, image, kind, transcript patterns or None)."""
    judged = {}
    for j in judges:
        name, _, how = j.partition("=")
        judged[name] = how
    out = []
    for n in nodes:
        name, _, image = n.partition("=")
        how = judged.get(name, "test")
        kind, _, transcript = how.partition(":")
        if kind not in ("test", "sample", "stranger"):
            raise SystemExit(f"renode_air: {name}: no kind of judging called {kind!r}")
        patterns = None
        if transcript:
            with open(transcript, encoding="utf-8") as f:
                patterns = qemu_runner.read_transcript(f.read())
        elif kind != "test":
            raise SystemExit(f"renode_air: {name}: a {kind} needs a transcript")
        out.append((name, image, kind, patterns))
    return out


# The nRF52840's CCM, which Renode hasn't got, as a model of tools/qemu_runner/renode/NRF52840_CCM.cs, at its
# address and on its interrupt: so that Zephyr's controller can encrypt. See docs/DESIGN.md §7.67.
CCM_PERIPHERAL = "ccm: Miscellaneous.NRF52840_CCM @ sysbus 0x4000F000 { -> nvic@15 }"


def script(platform, console, nodes, commands, node_commands, ptys, listening, quantum, capture, ccm_model=None):
    """The monitor's commands that make the medium and a machine for each node, and start them all once the
    file `listening` is there. With `ccm_model`, the C# source of a CCM, each machine has one."""
    lines = [f"include @{ccm_model}"] if ccm_model else []
    lines += [
        'emulation CreateBLEMedium "air"',
        f'emulation SetGlobalQuantum "{quantum}"',
        "emulation SetGlobalAdvanceImmediately true",
    ]
    for name, image, _, _ in nodes:
        lines += [
            f'mach create "{name}"',
            f"machine LoadPlatformDescription @{platform}",
            "connector Connect sysbus.radio air",
            *([f'machine LoadPlatformDescriptionFromString "{CCM_PERIPHERAL}"'] if ccm_model else []),
            f"sysbus LoadELF @{image}",
            *commands,
            *node_commands.get(name, []),
            f'emulation CreateUartPtyTerminal "{name}_console" "{ptys[name]}" true',
            f"connector Connect {console} {name}_console",
        ]
    if capture:
        # Every frame the medium's given, as the sender's radio handed it over: its address, header and payload.
        # The monitor's `python` takes one line, so the hook's a lambda. Renode's IronPython has the medium as
        # `externals.air`, and gives a C# method's out parameter back as the second of a tuple. The hook runs on
        # whichever machine's thread sent, several at once within a quantum, and a StreamWriter isn't safe for
        # that: two lines at once left one of them NULs, the frame lost. So the writer is TextWriter.Synchronized's,
        # a lock round every call.
        lines.append(
            'python "import System; '
            f"hermes_capture_file = System.IO.StreamWriter(r'{capture}'); hermes_capture_file.AutoFlush = True; "
            "hermes_capture = System.IO.TextWriter.Synchronized(hermes_capture_file); "
            "hermes_emulation = emulationManager.CurrentEmulation; "
            "externals.air.FrameProcessed += lambda medium, sender, frame: hermes_capture.WriteLine("
            "'%d %s %d %s' % (int(hermes_emulation.MasterTimeSource.ElapsedVirtualTime.TotalMicroseconds), "
            "hermes_emulation.TryGetEmulationElementName(sender)[1], sender.Frequency, "
            "''.join(['%02x' % (b & 0xff) for b in frame])))\""
        )
    lines += [
        f'python "import time, System; [time.sleep(0.01) for _ in iter(lambda: System.IO.File.Exists(r\'{listening}\'), True)]"',
        "start",
    ]
    return "\n".join(lines) + "\n"


def capture_problems(text):
    """What's wrong with the capture itself, rather than with what went on air: a line that isn't a whole frame's
    (time, sender, frequency, bytes) is one the writer garbled, and a frame lost, so the air check can't be trusted."""
    problems = []
    for number, line in enumerate(text.splitlines(), 1):
        parts = line.split()
        if (
            len(parts) != 4
            or not parts[0].isdigit()
            or not parts[2].isdigit()
            or not re.fullmatch(r"(?:[0-9a-f]{2})+", parts[3])
        ):
            problems.append(f"capture line {number} isn't a frame: {line[:60]!r}")
    return problems


class Node:
    def __init__(self, name, kind, patterns):
        self.name = name
        self.kind = kind
        self.patterns = patterns
        self.output = bytearray()
        self.status = None
        self.fd = None
        self.partial = b""

    def text(self):
        return self.output.decode("utf-8", "replace")

    def done(self):
        if self.kind == "stranger":
            return not qemu_runner.transcript_problems(self.patterns, self.text())
        return self.status is not None

    def verdict(self, timed_out):
        text = self.text()
        if self.kind == "stranger":
            return qemu_runner.transcript_problems(self.patterns, text)
        ended_late = timed_out and self.status is None
        if self.kind == "sample":
            return qemu_runner.sample_verdict(self.patterns, text, self.status, 0, ended_late)
        return qemu_runner.verdict(qemu_runner.parse(text), self.status, 0, ended_late)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--renode", required=True)
    parser.add_argument("--platform", required=True, help="The board's platform description, for every node.")
    parser.add_argument("--console", required=True, help="The console UART's name in the platform.")
    parser.add_argument("--node", action="append", default=[], help="NAME=IMAGE, a machine of its own.")
    parser.add_argument("--judge", action="append", default=[], help="NAME=test, NAME=sample:FILE or NAME=stranger:FILE.")
    parser.add_argument("--command", action="append", default=[], help="A monitor command for every machine.")
    parser.add_argument("--node-command", action="append", default=[], help="NAME=COMMAND, for one machine.")
    parser.add_argument("--quantum", default="0.00001")
    parser.add_argument("--timeout", type=float, default=120)
    parser.add_argument("--capture", help="Where the medium's frames go, a line each.")
    parser.add_argument("--ccm-model", help="The C# source of the nRF52840's CCM, for every machine.")
    parser.add_argument(
        "--air-check",
        choices=["any", "csa1", "csa2"],
        help="Check what went on air against the Core Specification, by ble_air_check.py, and that a connection by"
        " CSA #1 or #2 was among it.",
    )
    args = parser.parse_args()

    nodes = parse_nodes(args.node, args.judge)
    if not nodes:
        parser.error("no nodes")
    node_commands = {}
    for c in args.node_command:
        name, _, command = c.partition("=")
        node_commands.setdefault(name, []).append(command)

    work = tempfile.mkdtemp(prefix="hermes-air-", dir=os.environ.get("TEST_TMPDIR"))
    outputs = os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR", work)
    ptys = {name: os.path.join(work, f"{name}.console") for name, _, _, _ in nodes}
    listening = os.path.join(work, "listening")
    # Kept with a test's outputs, and wherever it is when it's to be checked.
    keep = "TEST_UNDECLARED_OUTPUTS_DIR" in os.environ or args.air_check
    capture = args.capture or (os.path.join(outputs, "air.txt") if keep else None)
    resc = os.path.join(work, "run.resc")
    with open(resc, "w", encoding="utf-8") as f:
        f.write(
            script(
                os.path.abspath(args.platform),
                args.console,
                [(n, os.path.abspath(i), k, p) for n, i, k, p in nodes],
                args.command,
                node_commands,
                ptys,
                listening,
                args.quantum,
                capture and os.path.abspath(capture),
                args.ccm_model and os.path.abspath(args.ccm_model),
            )
        )
    log_path = os.path.join(outputs, "renode.log")

    env = dict(os.environ)
    env["DOTNET_SYSTEM_GLOBALIZATION_INVARIANT"] = "1"
    env["HOME"] = work
    renode = subprocess.Popen(
        [os.path.abspath(args.renode), "--disable-gui", "--plain", "--port", "-1", "--config", os.path.join(work, "renode.config"), resc],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env=env,
        cwd=work,
        preexec_fn=renode_run._die_with_parent,
    )

    by_name = {name: Node(name, kind, patterns) for name, _, kind, patterns in nodes}
    setup_failed = threading.Event()
    lock = threading.Lock()

    def watch_log():
        with open(log_path, "wb") as log:
            for raw in renode.stdout:
                log.write(raw)
                log.flush()
                line = raw.decode("utf-8", "replace")
                m = MACHINE_RE.search(line)
                node = by_name.get(m[1]) if m else None
                if node and node.status is None and (code := renode_run.exit_status("semihosting", line)) is not None:
                    with lock:
                        node.status = code
                elif renode_run.ERROR_RE.search(line) and "There was an error" in line:
                    sys.stderr.write("renode: " + line)
                    setup_failed.set()

    threading.Thread(target=watch_log, daemon=True).start()

    deadline = time.monotonic() + 60
    while not all(os.path.exists(p) for p in ptys.values()):
        if renode.poll() is not None or setup_failed.is_set() or time.monotonic() > deadline:
            sys.stderr.write(f"renode_air: the consoles never appeared; Renode's log is {log_path}\n")
            renode.kill()
            return 2
        time.sleep(0.05)
    for name, path in ptys.items():
        fd = os.open(path, os.O_RDWR | os.O_NOCTTY)
        tty.setraw(fd)
        by_name[name].fd = fd
    with open(listening, "w", encoding="utf-8"):
        pass

    started = time.monotonic()
    timed_out = False
    quiet_since = None
    fds = {n.fd: n for n in by_name.values()}
    while True:
        ready, _, _ = select.select(list(fds), [], [], 0.05)
        for fd in ready:
            try:
                data = os.read(fd, 65536)
            except OSError:
                data = b""
            node = fds[fd]
            node.output += data
            # Each node's lines as they come, with its name, for the test's log.
            node.partial += data
            *whole, node.partial = node.partial.split(b"\n")
            for line in whole:
                sys.stdout.write(f"[{node.name}] {line.decode('utf-8', 'replace').rstrip()}\n")
            sys.stdout.flush()
        with lock:
            finished = all(n.done() for n in by_name.values())
            # A Hermes node that's failed already decides the run.
            finished = finished or any(n.kind != "stranger" and n.status not in (None, 0) for n in by_name.values())
        if finished:
            if ready:
                quiet_since = None
            elif quiet_since is None:
                quiet_since = time.monotonic()
            elif time.monotonic() - quiet_since > 0.2:
                break
        if time.monotonic() - started > args.timeout:
            timed_out = True
            break
        if renode.poll() is not None:
            break
    renode.kill()
    renode.wait()
    elapsed = time.monotonic() - started

    for node in by_name.values():
        with open(os.path.join(outputs, f"{node.name}.console.txt"), "wb") as f:
            f.write(node.output)
    problems = []
    for node in by_name.values():
        problems += [f"{node.name}: {p}" for p in node.verdict(timed_out)]
    if args.air_check:
        with open(capture, encoding="utf-8") as f:
            air = f.read()
        ltks = sorted({bytes.fromhex(k) for n in by_name.values() for k in LTK_RE.findall(n.text())})
        if garbled := capture_problems(air):
            problems += [f"air: {p}" for p in garbled]
        else:
            air_problems, summary = ble_air_check.check(air, None if args.air_check == "any" else args.air_check, ltks=ltks)
            print(f"air: {summary}")
            problems += [f"air: {p}" for p in air_problems]
    if "TEST_TMPDIR" not in os.environ:
        shutil.rmtree(work, ignore_errors=True)
    if problems:
        print(f"FAIL after {elapsed:.2f}s: " + "; ".join(problems), file=sys.stderr)
        return 1
    print(f"PASS: {len(by_name)} nodes in {elapsed:.2f}s: " + ", ".join(f"{n.name} ({n.kind})" for n in by_name.values()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
