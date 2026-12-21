"""OpenSSH's ssh as the client of the image's SSH server, through hostfwd. See docs/DESIGN.md §7.79.

`ssh-key` makes the client's Ed25519 key with ssh-keygen and answers its public key, for the image to let in;
`ssh-run <guest port> <host key hex>` then has ssh, holding the image to that host key, run a command by public key
(`ssh -T host cmd`), one by password (given by SSH_ASKPASS), one that isn't a command, a wrong password, and a
session on a terminal (ssh -tt, on a pty of Python's own) typing a command and reading its answer and the prompt.
`ssh-idle <guest port>` connects and says nothing, timing how long the image takes to let it go, while an ssh
waits behind it for the one connection there is; and says whether that ssh then got in.
"""

import os
import pty
import socket
import select
import subprocess
import tempfile
import time


def blob_of(public_line):
    import base64  # pylint: disable=import-outside-toplevel

    return base64.b64decode(public_line.split()[1])


class SshClient:
    def __init__(self):
        self.directory = tempfile.mkdtemp(prefix="hermes-ssh-")
        self.key = os.path.join(self.directory, "id_ed25519")
        self.public = None

    def make_key(self):
        if self.public is None:
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "peer", "-f", self.key], check=True)
            with open(self.key + ".pub") as file:
                self.public = blob_of(file.read())[-32:]
        return self.public.hex()

    def base(self, port, password=None):
        args = [
            "ssh", "-F", "/dev/null", "-p", str(port),
            "-o", f"UserKnownHostsFile={os.path.join(self.directory, 'known_hosts')}",
            "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=60", "-o", "IdentityAgent=none",
        ]
        env = dict(os.environ)
        if password is None:
            args += ["-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes", "-i", self.key]
        else:
            askpass = os.path.join(self.directory, "askpass")
            with open(askpass, "w") as file:
                file.write('#!/bin/sh\necho "$HERMES_TEST_PASSWORD"\n')
            os.chmod(askpass, 0o755)
            args += ["-o", "PubkeyAuthentication=no", "-o", "PreferredAuthentications=password",
                     "-o", "NumberOfPasswordPrompts=1"]
            env.update(SSH_ASKPASS=askpass, SSH_ASKPASS_REQUIRE="force", DISPLAY=":0", HERMES_TEST_PASSWORD=password)
        return args, env

    def run(self, port, host_key_hex, password):
        problems = []
        host_blob = b"\0\0\0\x0bssh-ed25519\0\0\0\x20" + bytes.fromhex(host_key_hex)
        import base64  # pylint: disable=import-outside-toplevel

        with open(os.path.join(self.directory, "known_hosts"), "w") as file:
            file.write(f"[127.0.0.1]:{port} ssh-ed25519 {base64.b64encode(host_blob).decode()}\n")

        def ssh(command, pw=None, verbose=False):
            args, env = self.base(port, pw)
            if verbose:
                args.append("-v")
            run = subprocess.run(args + ["-T", "admin@127.0.0.1", command], capture_output=True, env=env, timeout=120,
                                 check=False)
            return run.returncode, run.stdout.decode(errors="replace"), run.stderr.decode(errors="replace")

        code, out, err = ssh("kernel uptime", verbose=True)
        if code != 0 or not out.startswith("uptime: ") or not out.rstrip().endswith(" ms"):
            problems.append(f"by key: exit {code}, {out!r}, {err[-300:]!r}")
        for wanted in ("kex: algorithm: curve25519-sha256", "host key algorithm: ssh-ed25519",
                       "cipher: aes128-ctr MAC: hmac-sha2-256", 'using "publickey"'):
            if wanted not in err:
                problems.append(f"ssh -v never said {wanted!r}")
        code, out, err = ssh("kernel uptime", pw=password)
        if code != 0 or not out.startswith("uptime: "):
            problems.append(f"by password: exit {code}, {out!r}, {err[-300:]!r}")
        code, out, err = ssh("no_such_thing")
        if code != 127 or "no such command" not in out:
            problems.append(f"no such command: exit {code}, {out!r}")
        code, out, err = ssh("kernel uptime", pw=password + "x")
        if code != 255 or "Permission denied" not in err:
            problems.append(f"a wrong password: exit {code}, {err[-300:]!r}")
        problems += self.terminal(port)
        return problems

    def idle(self, port):
        """A connection that never logs in, and an ssh behind it: (seconds until the idle one was let go, problems)."""
        problems = []
        start = time.monotonic()
        with socket.create_connection(("127.0.0.1", port), timeout=120) as idle:
            got = b""
            while True:
                chunk = idle.recv(4096)
                if not chunk:
                    break
                got += chunk
            held = time.monotonic() - start
        if not got.startswith(b"SSH-2.0-"):
            problems.append(f"the idle connection never had a version line: {got[:40]!r}")
        args, env = self.base(port)
        run = subprocess.run(args + ["-T", "admin@127.0.0.1", "kernel uptime"], capture_output=True, env=env,
                             timeout=120, check=False)
        if run.returncode != 0 or not run.stdout.startswith(b"uptime: "):
            problems.append(f"ssh after the idle one: exit {run.returncode}, {run.stdout!r} {run.stderr[-300:]!r}")
        return held, problems

    def terminal(self, port):
        """ssh -tt on a pty: the prompt, a command typed and echoed, its answer, and ~. to leave."""
        args, env = self.base(port)
        pid, fd = pty.fork()
        if pid == 0:
            os.execvpe("ssh", args + ["-tt", "admin@127.0.0.1"], env)
        got = bytearray()

        def read_until(marker, seconds=60):
            deadline = time.monotonic() + seconds
            while marker not in got and time.monotonic() < deadline:
                ready, _, _ = select.select([fd], [], [], 0.2)
                if ready:
                    try:
                        chunk = os.read(fd, 4096)
                    except OSError:
                        return False
                    if not chunk:
                        return False
                    got.extend(chunk)
            return marker in got

        problems = []
        if not read_until(b"$ "):
            problems.append(f"no prompt on the terminal: {bytes(got)!r}")
        else:
            start = len(got)
            os.write(fd, b"kernel uptime\r")
            if not read_until(b" ms"):
                problems.append(f"no answer on the terminal: {bytes(got[start:])!r}")
            elif b"kernel uptime" not in got[start:]:
                problems.append(f"what was typed wasn't echoed: {bytes(got[start:])!r}")
            read_until(b"$ ", 10)
        os.write(fd, b"\r~.")
        deadline = time.monotonic() + 20
        status = None
        while time.monotonic() < deadline:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                break
            read_until(b"\0", 0.2)
        else:
            os.kill(pid, 9)
            os.waitpid(pid, 0)
            problems.append("ssh -tt didn't leave on ~.")
        os.close(fd)
        return problems


class SshServices:
    def __init__(self, peer):
        self.peer = peer
        self.client = SshClient()

    def command(self, words):
        if words[0] == "ssh-key":
            return self.client.make_key()
        if words[0] == "ssh-run":
            port = self.peer.host_port("tcp", int(words[1]))
            try:
                problems = self.client.run(port, words[2], words[3])
            except (OSError, subprocess.SubprocessError) as error:
                problems = [repr(error)]
            return "ok" if not problems else ("bad " + "; ".join(problems)).replace("\n", " ")[:900]
        if words[0] == "ssh-idle":
            port = self.peer.host_port("tcp", int(words[1]))
            try:
                held, problems = self.client.idle(port)
            except (OSError, subprocess.SubprocessError) as error:
                held, problems = 0, [repr(error)]
            if problems:
                return ("bad " + "; ".join(problems)).replace("\n", " ")[:900]
            return f"ok held={held:.1f}"
        return f"unknown {words[0]}"
