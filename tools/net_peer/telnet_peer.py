"""The far end of the image's shell over telnet: a telnet client written here from RFC 854, 855, 857 and 858 (Python's
own telnetlib is gone from its standard library), and nc, which knows nothing of telnet, as a client would that just
opens a connection and types. Each session runs a test command and checks what came back. See docs/DESIGN.md §7.76.
"""

import shutil
import socket
import subprocess
import time

IAC, DONT, DO, WONT, WILL, SB, SE = 255, 254, 253, 252, 251, 250, 240
ECHO, SGA, TTYPE, NAWS = 1, 3, 24, 31


def split_stream(data):
    """What came from the server as (text, [commands]), where a command is (verb, option) or ("SB", bytes). A 255 in
    text is IAC IAC; anything else after IAC is a command, and a stream that ends inside one is an error."""
    text = bytearray()
    commands = []
    at = 0
    while at < len(data):
        byte = data[at]
        if byte != IAC:
            text.append(byte)
            at += 1
            continue
        if at + 1 >= len(data):
            raise ValueError("ends in the middle of a command")
        verb = data[at + 1]
        if verb == IAC:
            text.append(IAC)
            at += 2
        elif verb in (WILL, WONT, DO, DONT):
            if at + 2 >= len(data):
                raise ValueError("an option with no option")
            commands.append((verb, data[at + 2]))
            at += 3
        elif verb == SB:
            end = data.find(bytes([IAC, SE]), at + 2)
            if end < 0:
                raise ValueError("a subnegotiation that doesn't end")
            commands.append(("SB", bytes(data[at + 2 : end])))
            at = end + 2
        else:
            commands.append((verb, None))
            at += 2
    return bytes(text), commands


def read_for(connection, seconds, until=None):
    """Whatever comes in `seconds`, or until `until` is in it."""
    connection.settimeout(0.2)
    got = bytearray()
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            chunk = connection.recv(4096)
        except socket.timeout:
            continue
        if not chunk:
            break
        got += chunk
        if until is not None and until in got:
            # A moment more, for anything that should not have come.
            deadline = min(deadline, time.monotonic() + 0.5)
    return bytes(got)


def negotiate(port, word):
    """A telnet client's session: the greeting, requests answered once each, a doubled 255 and CR NUL in what's typed,
    and the command run. Returns what went wrong, or nothing."""
    problems = []
    with socket.create_connection(("127.0.0.1", port), timeout=30) as connection:
        greeting = read_for(connection, 10, until=b"$ ")
        text, commands = split_stream(greeting)
        for wanted in ((WILL, ECHO), (WILL, SGA)):
            if wanted not in commands:
                problems.append(f"no IAC {wanted} in the greeting: {commands}")
        # Agreeing to what it offered draws no answer; asking for terminal type and offering window size are refused.
        connection.sendall(bytes([IAC, DO, ECHO, IAC, DO, SGA, IAC, DO, TTYPE, IAC, WILL, NAWS]))
        connection.sendall(bytes([IAC, SB, NAWS, 0, 80, 0, 24, IAC, SE]))
        answers = split_stream(read_for(connection, 3, until=bytes([IAC, DONT, NAWS])))[1]
        if answers != [(WONT, TTYPE), (DONT, NAWS)]:
            problems.append(f"answers {answers}, not WONT terminal-type and DONT window-size alone")
        # A 255 typed, doubled as data, which the line editor ignores, then the command, ended CR NUL.
        connection.sendall(bytes([IAC, IAC]) + f"telnet_test {word}".encode() + b"\r\0")
        reply = read_for(connection, 10, until=b"pong " + word.encode())
        text, commands = split_stream(reply)
        if f"pong {word}".encode() not in text:
            problems.append(f"no pong {word} in {text!r}")
        if commands:
            problems.append(f"commands where there should be none: {commands}")
        # CR LF is one Enter: one prompt after the answer, not two.
        connection.sendall(f"telnet_test {word}2\r\n".encode())
        reply = read_for(connection, 10, until=b"pong " + word.encode() + b"2")
        time.sleep(0.5)
        reply += read_for(connection, 1)
        text, _ = split_stream(reply)
        after = text.split(b"pong " + word.encode() + b"2", 1)[-1]
        if after.count(b"$ ") != 1:
            problems.append(f"{after.count(b'$ ')} prompts after a CR LF: {after!r}")
        # Asked to stop echoing, it has to agree (RFC 854: a request to disable is always accepted), once, and then
        # not echo what's typed, though the command's answer still comes.
        connection.sendall(bytes([IAC, DONT, ECHO]))
        answers = split_stream(read_for(connection, 3, until=bytes([IAC, WONT, ECHO])))[1]
        if answers != [(WONT, ECHO)]:
            problems.append(f"DONT ECHO answered {answers}, not WONT ECHO")
        connection.sendall(f"telnet_test {word}3\r\n".encode())
        text, _ = split_stream(read_for(connection, 10, until=b"pong " + word.encode() + b"3"))
        if f"pong {word}3".encode() not in text:
            problems.append(f"no answer with echo off: {text!r}")
        if f"telnet_test {word}3".encode() in text:
            problems.append(f"what was typed was echoed after DONT ECHO: {text!r}")
        connection.sendall(bytes([IAC, DO, ECHO]))
        answers = split_stream(read_for(connection, 3, until=bytes([IAC, WILL, ECHO])))[1]
        if answers != [(WILL, ECHO)]:
            problems.append(f"DO ECHO after DONT answered {answers}, not WILL ECHO")
    return problems


def with_nc(port, word):
    """nc, typing a line ended by LF alone, as a client that knows nothing of telnet would."""
    nc = shutil.which("nc")
    if not nc:
        return ["nc isn't installed"]
    # Ncat closes its sending side at the end of its input, which ends the session once the line's answered; its
    # idle timeout is there in case it doesn't. Other nc's are told the same with -N.
    version = subprocess.run([nc, "--version"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True).stdout
    ncat = "ncat" in version.lower()
    command = [nc, "-i", "5", "127.0.0.1", str(port)] if ncat else [nc, "-N", "-w", "5", "127.0.0.1", str(port)]
    run = subprocess.run(command, input=f"telnet_test {word}\n".encode(), capture_output=True, timeout=30)
    text, commands = split_stream(run.stdout)
    problems = []
    if f"pong {word}".encode() not in text:
        problems.append(f"nc saw no pong {word}: {run.stdout!r} {run.stderr!r}")
    if (WILL, ECHO) not in commands:
        problems.append(f"nc saw no IAC WILL ECHO: {commands}")
    return problems

