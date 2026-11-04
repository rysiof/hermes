"""kcore's littlefs against littlefs's own C library, by littlefs-python: each reads what the other
wrote, and writes on after it, on images of several geometries, and they have to agree on every file.

The C library is the stranger here: nothing in Hermes is shared with it. Its block_cycles is set low,
so that it moves metadata pairs and grows the superblock's chain, which kcore then has to follow.
"""

import os
import random
import subprocess
import tempfile
import unittest

import littlefs

TOOL = os.environ.get("LFS_TOOL", "lfs_tool")
if not os.path.isabs(TOOL):
    TOOL = os.path.join(os.getcwd(), TOOL)

# Block size, program size, block count, the C library's cache.
GEOMETRIES = [
    (512, 4, 256, 64),
    (512, 16, 256, 128),
    (4096, 4, 128, 512),
    (4096, 1, 128, 256),
    (262144, 4, 32, 512),
]


def c_fs(buffer, block_size, prog_size, blocks, cache, mount=True, disk_version=0):
    fs = littlefs.LittleFS(
        context=littlefs.UserContext(buffer=buffer),
        mount=False,
        block_size=block_size,
        block_count=blocks,
        prog_size=prog_size,
        read_size=1,
        cache_size=cache,
        lookahead_size=16,
        block_cycles=5,
        disk_version=disk_version,
    )
    if mount:
        fs.mount()
    return fs


def c_tree(fs):
    """Everything on a filesystem, as the C library reads it."""
    found = {}
    for top, dirs, files in fs.walk("/"):
        for name in dirs:
            found[os.path.join(top, name)] = None
        for name in files:
            path = os.path.join(top, name)
            with fs.open(path, "rb") as f:
                found[path] = f.read()
    return found


def rust(image, block_size, prog_size, commands, format=False):
    """Runs kcore's littlefs on an image, and returns what `dump` printed, if anything."""
    args = [TOOL, image, str(block_size), str(prog_size)] + (["--format"] if format else [])
    result = subprocess.run(args, input="\n".join(commands) + "\n", capture_output=True, text=True, timeout=600)
    if result.returncode != 0:
        raise AssertionError(f"kcore's littlefs failed: {result.stdout[-500:]} {result.stderr[-2000:]}")
    found = {}
    for line in result.stdout.splitlines():
        words = line.split()
        if words[0] == "D":
            found[words[1]] = None
        elif words[0] == "F":
            found[words[1]] = bytes.fromhex(words[3]) if len(words) > 3 else b""
            assert len(found[words[1]]) == int(words[2])
    return found


class Workload:
    """Random changes to a tree of files, kept in a model, to be done by either side."""

    def __init__(self, seed, big, names=40):
        self.random = random.Random(seed)
        self.big = big
        self.names = names
        self.model = {}

    def data(self):
        # Inline, a block or two, and several blocks' worth, so that skip lists get some skips.
        size = self.random.choice([0, 1, 7, 100, 300, 1000, self.big // 3, self.big, 3 * self.big])
        return bytes(self.random.getrandbits(8) for _ in range(size))

    def dirs(self):
        return [path for path, value in self.model.items() if value is None]

    def files(self):
        return [path for path, value in self.model.items() if value is not None]

    def steps(self, count):
        for _ in range(count):
            choice = self.random.random()
            parent = self.random.choice(["/"] + self.dirs())
            name = os.path.join(parent, f"n{self.random.randrange(self.names)}")
            files = self.files()
            if choice < 0.35 and name not in self.model:
                data = self.data()
                self.model[name] = data
                yield ("write", name, data)
            elif choice < 0.5 and files:
                path = self.random.choice(files)
                extra = self.data()[:500]
                self.model[path] += extra
                yield ("append", path, extra)
            elif choice < 0.6 and files:
                path = self.random.choice(files)
                if self.model[path]:
                    at = self.random.randrange(len(self.model[path]))
                    patch = self.data()[:200]
                    old = self.model[path]
                    self.model[path] = old[:at] + patch + old[at + len(patch) :]
                    yield ("patch", path, at, patch)
            elif choice < 0.65 and files:
                path = self.random.choice(files)
                size = self.random.randrange(len(self.model[path]) + 50)
                self.model[path] = self.model[path][:size] + bytes(max(0, size - len(self.model[path])))
                yield ("truncate", path, size)
            elif choice < 0.75 and name not in self.model and len(self.dirs()) < 6:
                self.model[name] = None
                yield ("mkdir", name)
            elif choice < 0.87 and files:
                path = self.random.choice(files)
                del self.model[path]
                yield ("remove", path)
            elif files:
                path = self.random.choice(files)
                target = os.path.join(self.random.choice(["/"] + self.dirs()), f"r{self.random.randrange(self.names)}")
                if target not in self.model:
                    self.model[target] = self.model.pop(path)
                    yield ("rename", path, target)


def as_command(step):
    kind = step[0]
    if kind in ("write", "append"):
        return f"{kind} {step[1]} {step[2].hex() or '-'}"
    if kind == "patch":
        return f"patch {step[1]} {step[2]} {step[3].hex() or '-'}"
    if kind == "truncate":
        return f"truncate {step[1]} {step[2]}"
    return " ".join(step)


def on_c(fs, step):
    kind = step[0]
    if kind == "write":
        with fs.open(step[1], "wb") as f:
            f.write(step[2])
    elif kind == "append":
        with fs.open(step[1], "ab") as f:
            f.write(step[2])
    elif kind == "patch":
        with fs.open(step[1], "r+b") as f:
            f.seek(step[2])
            f.write(step[3])
    elif kind == "truncate":
        with fs.open(step[1], "r+b") as f:
            # littlefs-python truncates where the file is, whatever it's told.
            f.seek(step[2])
            f.truncate(step[2])
    elif kind == "mkdir":
        fs.mkdir(step[1])
    elif kind == "remove":
        fs.remove(step[1])
    elif kind == "rename":
        fs.rename(step[1], step[2])


def emptied_dirs(model):
    """Directories with nothing in them, which the model can remove too."""
    return [path for path, value in model.items() if value is None and not any(p.startswith(path + "/") for p in model)]


class PeerTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.mkdtemp(dir=os.environ.get("TEST_TMPDIR"))
        self.image = os.path.join(self.directory, "image.bin")

    def save(self, buffer):
        with open(self.image, "wb") as f:
            f.write(bytes(buffer))

    def load(self):
        with open(self.image, "rb") as f:
            return bytearray(f.read())

    def test_rust_reads_what_c_wrote(self):
        for block_size, prog_size, blocks, cache in GEOMETRIES:
            with self.subTest(block_size=block_size, prog_size=prog_size):
                buffer = bytearray([0xFF] * block_size * blocks)
                fs = c_fs(buffer, block_size, prog_size, blocks, cache, mount=False)
                fs.format()
                fs.mount()
                work = Workload(block_size + prog_size, min(block_size, 4096), 40 if block_size <= 4096 else 6)
                for step in work.steps(60 if block_size > 4096 else 150):
                    on_c(fs, step)
                fs.unmount()
                self.save(buffer)
                self.assertEqual(rust(self.image, block_size, prog_size, ["dump"]), work.model)

    def test_c_reads_what_rust_wrote_and_writes_on(self):
        for block_size, prog_size, blocks, cache in GEOMETRIES:
            with self.subTest(block_size=block_size, prog_size=prog_size):
                self.save(bytearray([0xFF] * block_size * blocks))
                work = Workload(7 * block_size + prog_size, min(block_size, 4096), 40 if block_size <= 4096 else 6)
                steps = list(work.steps(60 if block_size > 4096 else 150))
                rust(self.image, block_size, prog_size, [as_command(step) for step in steps], format=True)
                buffer = self.load()
                fs = c_fs(buffer, block_size, prog_size, blocks, cache)
                self.assertEqual(c_tree(fs), work.model)
                # Now the C library carries on from there, and kcore reads its changes.
                for step in work.steps(40):
                    on_c(fs, step)
                fs.unmount()
                self.save(buffer)
                self.assertEqual(rust(self.image, block_size, prog_size, ["dump"]), work.model)

    def test_turns_about(self):
        """Each writes a while, then the other, ten times, on the same image."""
        block_size, prog_size, blocks, cache = 512, 4, 256, 64
        self.save(bytearray([0xFF] * block_size * blocks))
        rust(self.image, block_size, prog_size, [], format=True)
        work = Workload(99, 2048)
        for turn in range(10):
            steps = list(work.steps(40))
            if turn % 2 == 0:
                found = rust(self.image, block_size, prog_size, [as_command(step) for step in steps] + ["dump"])
            else:
                buffer = self.load()
                fs = c_fs(buffer, block_size, prog_size, blocks, cache)
                for step in steps:
                    on_c(fs, step)
                found = c_tree(fs)
                fs.unmount()
                self.save(buffer)
            self.assertEqual(found, work.model, f"turn {turn}")
            for path in emptied_dirs(work.model)[:1]:
                del work.model[path]
                if turn % 2 == 0:
                    buffer = self.load()
                    fs = c_fs(buffer, block_size, prog_size, blocks, cache)
                    fs.remove(path)
                    fs.unmount()
                    self.save(buffer)
                else:
                    rust(self.image, block_size, prog_size, [f"remove {path}"])

    def test_a_version_2_0_image(self):
        """Made by the C library as littlefs 2.0, without forward CRCs: kcore reads it, and writes it as 2.1."""
        block_size, prog_size, blocks, cache = 4096, 4, 128, 256
        buffer = bytearray([0xFF] * block_size * blocks)
        fs = c_fs(buffer, block_size, prog_size, blocks, cache, mount=False, disk_version=0x00020000)
        fs.format()
        fs.mount()
        work = Workload(20, 4096)
        for step in work.steps(60):
            on_c(fs, step)
        fs.unmount()
        self.save(buffer)
        steps = list(work.steps(30))
        self.assertEqual(rust(self.image, block_size, prog_size, [as_command(step) for step in steps] + ["dump"]), work.model)
        fs = c_fs(self.load(), block_size, prog_size, blocks, cache)
        self.assertEqual(fs.fs_stat().disk_version, 0x00020001)
        self.assertEqual(c_tree(fs), work.model)


if __name__ == "__main__":
    unittest.main()
