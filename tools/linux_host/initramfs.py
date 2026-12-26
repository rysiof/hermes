"""An initramfs for this host's own Linux kernel, made from what's installed here: the programs a test's init
script runs, with the shared libraries `ldd` says they need, the kernel modules it loads, with those they
depend on by `modules.dep`, in an order that loads, and the script itself as `/init`. See docs/DESIGN.md §7.77.

Nothing is fetched or built: the kernel is `/lib/modules/<release>/vmlinuz` and its modules are beside it, the
same Linux the host is running, or in a container one that's installed there, so that its class drivers are the stranger
on the other end of a USB device.
"""

import gzip
import os
import re
import stat
import subprocess


class Missing(Exception):
    """Something the image needs isn't installed here."""


def release(modules="/lib/modules"):
    """The running kernel's, or, if that one's image isn't here, as in a container, the newest one's that is."""
    running = os.uname().release

    def bootable(version):
        return os.access(os.path.join(modules, version, "vmlinuz"), os.R_OK)

    def newness(version):
        return [int(part) if part.isdigit() else part for part in re.split(r"(\d+)", version)]

    if bootable(running) or not os.path.isdir(modules):
        return running
    return max(filter(bootable, os.listdir(modules)), key=newness, default=running)


def kernel(version=None):
    """The kernel image, beside its modules."""
    path = f"/lib/modules/{version or release()}/vmlinuz"
    if not os.access(path, os.R_OK):
        raise Missing(f"no kernel to boot at {path}")
    return path


def libraries(program):
    """The shared libraries a program loads, the dynamic loader among them, by `ldd`."""
    result = subprocess.run(["ldd", program], capture_output=True, text=True, check=False)
    found = []
    for line in result.stdout.splitlines():
        for word in line.split():
            if word.startswith("/"):
                found.append(word)
                break
    return found


def module_order(names, version=None):
    """The modules' paths under /lib/modules, each after those it depends on."""
    base = f"/lib/modules/{version or release()}"
    depends = {}
    if not os.path.exists(os.path.join(base, "modules.dep")):
        raise Missing(f"no modules for {version or release()} in {base}")
    with open(os.path.join(base, "modules.dep")) as listing:
        for line in listing:
            module, _, rest = line.partition(":")
            depends[module.strip()] = rest.split()
    by_name = {}
    for module in depends:
        name = os.path.basename(module).split(".ko")[0].replace("-", "_")
        by_name[name] = module
    order = []

    def visit(module, trail):
        if module in order:
            return
        if module in trail:
            raise Missing(f"a loop in modules.dep at {module}")
        for dependency in depends.get(module, []):
            visit(dependency, trail + [module])
        order.append(module)

    for name in names:
        module = by_name.get(name.replace("-", "_"))
        if module is None:
            raise Missing(f"no module {name} for {version or release()}")
        visit(module, [])
    return [os.path.join(base, module) for module in order]


class Archive:
    """A cpio archive in the "newc" format the kernel unpacks, made in memory."""

    def __init__(self):
        self.entries = {}

    def directory(self, path):
        parts = path.strip("/").split("/")
        for depth in range(1, len(parts) + 1):
            self.entries.setdefault("/".join(parts[:depth]), (0o040755, b""))

    def file(self, path, data, mode=0o644):
        path = path.strip("/")
        if "/" in path:
            self.directory(path.rsplit("/", 1)[0])
        self.entries[path] = (0o100000 | mode, data)

    def copy(self, source, path=None):
        """A file from the host, at its own path unless told otherwise, with what it links to read."""
        with open(os.path.realpath(source), "rb") as content:
            data = content.read()
        mode = stat.S_IMODE(os.stat(os.path.realpath(source)).st_mode)
        self.file(path or source, data, mode | 0o444)

    def program(self, name, at=None):
        """A program by its name on this host, or its path, at its own path or `at`, with its libraries."""
        path = name if "/" in name else _which(name)
        self.copy(path, at)
        for library in libraries(path):
            self.copy(library)
            # What OpenSSL loads by itself, and pppd ends without: MD4 and DES, for MS-CHAP.
            legacy = os.path.join(os.path.dirname(os.path.realpath(library)), "ossl-modules", "legacy.so")
            if os.path.basename(library).startswith("libcrypto.so") and os.path.exists(legacy):
                self.copy(legacy)

    def bytes(self):
        out = bytearray()

        def record(inode, name, mode, data):
            encoded = name.encode() + b"\0"
            fields = (inode, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(encoded), 0)
            out.extend(b"070701" + "".join(f"{field:08x}" for field in fields).encode())
            out.extend(encoded)
            out.extend(b"\0" * (-len(out) % 4))
            out.extend(data)
            out.extend(b"\0" * (-len(out) % 4))

        for inode, name in enumerate(sorted(self.entries), start=1):
            mode, data = self.entries[name]
            record(inode, name, mode, data)
        record(0, "TRAILER!!!", 0, b"")
        return bytes(out)


def _which(name):
    """Where a program is, by its directory's real path: /bin may be a link to /usr/bin, and the init script
    and every script's first line look in /usr/bin."""
    for directory in ["/usr/bin", "/usr/sbin"] + os.environ.get("PATH", "").split(":"):
        if not directory:
            continue
        path = os.path.join(os.path.realpath(directory), name)
        if os.access(path, os.X_OK) and not os.path.isdir(path):
            return path
    raise Missing(f"no program {name} on this host")


def build_module(name, source, directory, version=None):
    """Builds a module of one C file against this host's own kernel's headers, out of tree, as Kbuild's
    `obj-m` does, and says where it is. The kernel's `build` directory is the kernel-devel package's."""
    build_dir = f"/lib/modules/{version or release()}/build"
    if not os.path.isdir(build_dir):
        raise Missing(f"no kernel headers at {build_dir} to build {name} against")
    where = os.path.join(directory, "kmod_" + name)
    os.makedirs(where, exist_ok=True)
    with open(source, "rb") as original, open(os.path.join(where, name + ".c"), "wb") as copy:
        copy.write(original.read())
    with open(os.path.join(where, "Kbuild"), "w") as kbuild:
        kbuild.write(f"obj-m := {name}.o\n")
    try:
        result = subprocess.run(
            ["make", "-s", "-C", build_dir, f"M={where}", "modules"], capture_output=True, text=True, check=False
        )
    except OSError as error:
        raise Missing(f"building {name}: {error}") from error
    module = os.path.join(where, name + ".ko")
    if result.returncode != 0 or not os.path.exists(module):
        raise Missing(f"building {name}: {result.stdout}{result.stderr}")
    return module


def build(init_script, programs, modules, output, extra_files=(), extra_programs=(), extra_modules=()):
    """Writes the gzipped initramfs to `output`: `programs` by name, `modules` by name with what they depend
    on, listed in load order in `/modules`, and `init_script` as `/init`. `extra_files` are (path in the
    image, a file here) and `extra_programs` (path in the image, a program here), with its libraries."""
    archive = Archive()
    for directory in ("dev", "proc", "sys", "tmp", "run"):
        archive.directory(directory)
    for program in programs:
        archive.program(program)
    loaded = []
    for path in module_order(modules):
        name = "lib/modules/" + os.path.basename(path)
        archive.copy(path, name)
        loaded.append("/" + name)
    for path in extra_modules:
        name = "lib/modules/" + os.path.basename(path)
        archive.copy(path, name)
        loaded.append("/" + name)
    archive.file("modules", ("\n".join(loaded) + "\n").encode())
    for at, source in extra_files:
        archive.copy(source, at)
    for at, source in extra_programs:
        archive.program(source, at)
    with open(init_script, "rb") as script:
        archive.file("init", script.read(), 0o755)
    with open(output, "wb") as out:
        out.write(gzip.compress(archive.bytes(), 1))
