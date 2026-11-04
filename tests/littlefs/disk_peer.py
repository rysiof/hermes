"""littlefs's C library, by littlefs-python, on the partition of QEMU's flash file that a test image
uses: putting files there for it before the run, and checking what it did afterwards. The runner calls
`prepare` and `check` with the test's `disk_peer_args`: `scenario=`, and where the partition is.
"""

import zlib

import littlefs

BLOCK = 0x40000


def pattern(seed, length):
    """The same as `pattern` in common.rs."""
    return bytes((((i * 7) & 0xFFFFFFFF) ^ ((seed * 131) & 0xFFFFFFFF) ^ (i >> 8)) & 0xFF for i in range(length))


def options(args):
    found = {"offset": "0x1100000", "size": "0x400000", "scenario": "pflash"}
    for arg in args:
        key, _, value = arg.partition("=")
        found[key] = value
    return found["scenario"], int(found["offset"], 0), int(found["size"], 0)


def filesystem(buffer, size):
    return littlefs.LittleFS(
        context=littlefs.UserContext(buffer=buffer),
        mount=False,
        block_size=BLOCK,
        block_count=size // BLOCK,
        prog_size=4,
        read_size=1,
        cache_size=512,
        lookahead_size=16,
        block_cycles=500,
    )


def prepare(path, args):
    scenario, offset, size = options(args)
    # The file starts as zeros, which flash never is: erased flash is all ones.
    buffer = bytearray([0xFF] * size)
    if scenario == "pflash":
        fs = filesystem(buffer, size)
        fs.format()
        fs.mount()
        with fs.open("hello.txt", "wb") as f:
            f.write(b"from littlefs C\n")
        fs.mkdir("dir")
        with fs.open("dir/big.bin", "wb") as f:
            f.write(pattern(1, 300_000))
        with fs.open("dir/log", "wb") as f:
            f.write(b"0123456789")
        with fs.open("dir/remove_me", "wb") as f:
            f.write(b"x")
        fs.mkdir("dir/sub")
        fs.unmount()
    with open(path, "r+b") as image:
        image.seek(offset)
        image.write(buffer)


def read(fs, path):
    with fs.open(path, "rb") as f:
        return f.read()


def exists(fs, path):
    try:
        fs.stat(path)
        return True
    except littlefs.errors.LittleFSError:
        return False


def check_pflash(fs):
    problems = []
    expected = {
        "out/hello.txt": b"from littlefs C\n",
        "from_hermes.txt": b"written by hermes\n",
        "out/big.bin": pattern(2, 600_000),
        "dir/big.bin": pattern(1, 300_000),
        "dir/log": b"0123456789+hermes",
    }
    for name, data in expected.items():
        found = read(fs, name) if exists(fs, name) else None
        if found != data:
            problems.append(f"littlefs C read {name} as {None if found is None else len(found)} bytes, not the {len(data)} expected")
    for name in ("hello.txt", "dir/remove_me"):
        if exists(fs, name):
            problems.append(f"littlefs C still finds {name}")
    if not exists(fs, "dir/sub"):
        problems.append("littlefs C doesn't find dir/sub")
    return problems


def contents(k, generation):
    """The same as `contents` in power_cut.rs."""
    if k == 0:
        length = 20 + (generation * 13) % 300
    elif k == 1:
        length = 1000 + (generation * 977) % 8000
    else:
        length = 30_000 + (generation * 4099) % 10_000
    return generation.to_bytes(4, "little") + pattern(generation * 3 + k, length)


def check_power_cut(fs):
    problems = []
    generation = int.from_bytes(read(fs, "gen")[:4], "little")
    if generation < 6:
        problems.append(f"only {generation} generations written in all")
    for k in range(3):
        data = read(fs, f"d/f{k}")
        theirs = int.from_bytes(data[:4], "little")
        if data != contents(k, theirs):
            problems.append(f"littlefs C finds d/f{k} torn, at generation {theirs}")
        every = 3 if k == 2 else 1
        if not (theirs <= generation and theirs + every > generation):
            problems.append(f"littlefs C finds d/f{k} at generation {theirs}, the rest at {generation}")
    log = read(fs, "log")
    if len(log) != 8 * generation:
        problems.append(f"littlefs C finds a log of {len(log)} bytes for {generation} generations")
    for index in range(len(log) // 8):
        value = index + 1
        record = value.to_bytes(4, "little") + zlib.crc32(value.to_bytes(4, "little")).to_bytes(4, "little")
        if log[8 * index : 8 * index + 8] != record:
            problems.append(f"littlefs C finds log record {index} damaged")
            break
    return problems


def check(path, args):
    scenario, offset, size = options(args)
    with open(path, "rb") as image:
        image.seek(offset)
        buffer = bytearray(image.read(size))
    fs = filesystem(buffer, size)
    try:
        fs.mount()
    except littlefs.errors.LittleFSError as error:
        return [f"littlefs C can't mount what was left: {error}"]
    problems = check_pflash(fs) if scenario == "pflash" else check_power_cut(fs)
    print(f"littlefs C on the partition: {fs.used_block_count} of {size // BLOCK} blocks in use, {len(problems)} problems")
    return problems
