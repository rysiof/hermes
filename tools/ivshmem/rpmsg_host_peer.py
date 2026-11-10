"""RPMsg's host, on an ivshmem server from the host, for a Hermes machine that's the remote: written from the virtio
1.x specification's split virtqueues (with the legacy layout's alignment, as OpenAMP uses it) and RPMsg's header and
name service as OpenAMP defines them, laid out as Zephyr's static vrings, and nothing of Hermes's. See
docs/DESIGN.md §7.65.

It sets up both rings and says DRIVER_OK, binds an endpoint of the name it's given once the remote announces it,
and answers each message on it with the bytes reversed, checking everything the remote wrote as it goes. It ends,
with 0, once it's answered as many as it's told to, or with 1 at the first thing wrong.

    rpmsg_host_peer.py SOCKET --region OFFSET:SIZE --name NAME --messages N
"""

import argparse
import struct
import sys
import time

import ivshmem_client

DRIVER_OK = 0x04
NS_ADDR = 53
HOST_ADDR = 0x400
HEADER = struct.Struct("<IIIHH")
NS = struct.Struct("<32sII")
DESC = struct.Struct("<QIHH")
DESC_F_WRITE = 2
# The table of IDs, hermes_kcore::ivshmem::peers: "HP" above the ID, this side in slot 1.
TABLE = 0
TAG = 0x4850_0000


def round_up(value, align):
    return (value + align - 1) // align * align


def vring_size(num, align):
    """The virtio spec's legacy layout: descriptors, the available ring and its event word, padding to `align`,
    then the used ring and its event word."""
    return round_up(16 * num + 2 * (3 + num), align) + 2 * 3 + 8 * num


class Layout:
    """As Zephyr's vr_shm_configure: a status word, 2 × num buffers, vring 1, then vring 0."""

    def __init__(self, at, size, buffer_size, align=4):
        def total(num):
            return 2 * (round_up(buffer_size * num, align) + round_up(vring_size(num, align), align))

        available = size - align
        log2 = 0
        while log2 <= 15 and available >= total(1 << log2):
            log2 += 1
        if log2 == 0:
            raise ValueError("no room for a descriptor")
        self.num = 1 << (log2 - 1)
        self.align = align
        self.buffer_size = buffer_size
        self.status = at
        self.buffers = round_up(at + align, align)
        self.vring1 = self.buffers + 2 * round_up(buffer_size * self.num, align)
        self.vring0 = round_up(self.vring1 + vring_size(self.num, align), align)

    def avail(self, ring):
        return ring + 16 * self.num

    def used(self, ring):
        return ring + round_up(16 * self.num + 2 * (3 + self.num), self.align)


class Wrong(Exception):
    pass


class Host:
    def __init__(self, client, layout, region):
        self.mem = client.memory
        self.layout = layout
        self.region = region
        self.last_used0 = 0
        self.last_used1 = 0
        self.free = list(range(layout.num))

    def u16(self, at):
        return struct.unpack_from("<H", self.mem, at)[0]

    def put16(self, at, value):
        struct.pack_into("<H", self.mem, at, value & 0xFFFF)

    def u32(self, at):
        return struct.unpack_from("<I", self.mem, at)[0]

    def address(self, offset):
        """A buffer's address in a descriptor: from 0 at the region's start, as both machines agree to call it."""
        return offset - self.region

    def start(self):
        lay = self.layout
        self.mem[lay.status : lay.status + 4] = bytes(4)
        for ring in (lay.vring0, lay.vring1):
            self.mem[ring : ring + vring_size(lay.num, lay.align)] = bytes(vring_size(lay.num, lay.align))
        # vring 0: every receive buffer is available for the remote to write.
        for index in range(lay.num):
            buffer = lay.buffers + index * lay.buffer_size
            DESC.pack_into(self.mem, lay.vring0 + 16 * index, self.address(buffer), lay.buffer_size, DESC_F_WRITE, 0)
            self.put16(lay.avail(lay.vring0) + 4 + 2 * index, index)
        self.put16(lay.avail(lay.vring0) + 2, lay.num)
        # vring 1: the send buffers, the next num.
        for index in range(lay.num):
            buffer = lay.buffers + (lay.num + index) * lay.buffer_size
            DESC.pack_into(self.mem, lay.vring1 + 16 * index, self.address(buffer), lay.buffer_size, 0, 0)
        struct.pack_into("<I", self.mem, lay.status, DRIVER_OK)

    def reclaim(self):
        lay = self.layout
        used = lay.used(lay.vring1)
        idx = self.u16(used + 2)
        if (idx - self.last_used1) & 0xFFFF > lay.num:
            raise Wrong(f"vring 1's used index jumped from {self.last_used1} to {idx}")
        while self.last_used1 != idx:
            element = used + 4 + 8 * (self.last_used1 % lay.num)
            index, _ = struct.unpack_from("<II", self.mem, element)
            if index >= lay.num or index in self.free:
                raise Wrong(f"vring 1's used ring gave back descriptor {index}, which wasn't sent")
            self.free.append(index)
            self.last_used1 = (self.last_used1 + 1) & 0xFFFF

    def send(self, src, dst, payload, deadline):
        lay = self.layout
        while True:
            self.reclaim()
            if self.free:
                break
            if time.monotonic() > deadline:
                raise Wrong("the remote never gave back a buffer to send in")
            time.sleep(0.001)
        index = self.free.pop(0)
        buffer = lay.buffers + (lay.num + index) * lay.buffer_size
        message = HEADER.pack(src, dst, 0, len(payload), 0) + payload
        self.mem[buffer : buffer + len(message)] = message
        DESC.pack_into(self.mem, lay.vring1 + 16 * index, self.address(buffer), len(message), 0, 0)
        avail = lay.avail(lay.vring1)
        idx = self.u16(avail + 2)
        self.put16(avail + 4 + 2 * (idx % lay.num), index)
        self.put16(avail + 2, idx + 1)

    def receive(self):
        """The messages the remote's sent on vring 0, each buffer given back as it's read."""
        lay = self.layout
        used = lay.used(lay.vring0)
        idx = self.u16(used + 2)
        if (idx - self.last_used0) & 0xFFFF > lay.num:
            raise Wrong(f"vring 0's used index jumped from {self.last_used0} to {idx}")
        messages = []
        while self.last_used0 != idx:
            element = used + 4 + 8 * (self.last_used0 % lay.num)
            index, length = struct.unpack_from("<II", self.mem, element)
            if index >= lay.num:
                raise Wrong(f"vring 0's used ring names descriptor {index} of {lay.num}")
            address, size, flags, _ = DESC.unpack_from(self.mem, lay.vring0 + 16 * index)
            buffer = lay.buffers + index * lay.buffer_size
            if address != self.address(buffer) or size != lay.buffer_size or flags != DESC_F_WRITE:
                raise Wrong(f"descriptor {index} of vring 0 was changed: {address:#x} {size} {flags}")
            if length < HEADER.size or length > lay.buffer_size:
                raise Wrong(f"the remote used {length} bytes of a {lay.buffer_size}-byte buffer")
            src, dst, _, payload_length, _ = HEADER.unpack_from(self.mem, buffer)
            if HEADER.size + payload_length != length:
                raise Wrong(f"a header says {payload_length} bytes, its buffer {length - HEADER.size}")
            payload = bytes(self.mem[buffer + HEADER.size : buffer + HEADER.size + payload_length])
            messages.append((src, dst, payload))
            self.last_used0 = (self.last_used0 + 1) & 0xFFFF
            avail = lay.avail(lay.vring0)
            avail_idx = self.u16(avail + 2)
            self.put16(avail + 4 + 2 * (avail_idx % lay.num), index)
            self.put16(avail + 2, avail_idx + 1)
        return messages


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("socket")
    parser.add_argument("--region", required=True, help="OFFSET:SIZE of the rings' region in the shared memory")
    parser.add_argument("--buffer-size", type=int, default=512)
    parser.add_argument("--name", required=True)
    parser.add_argument("--messages", type=int, required=True)
    parser.add_argument("--timeout", type=float, default=60)
    args = parser.parse_args()
    offset, size = (int(part, 0) for part in args.region.split(":"))
    client = ivshmem_client.Client(args.socket, vectors=2)
    print(f"ID {client.ident}, {client.vectors()} vectors", flush=True)
    layout = Layout(offset, size, args.buffer_size)
    print(f"{layout.num} descriptors a ring, vring 1 at {layout.vring1:#x}, vring 0 at {layout.vring0:#x}", flush=True)
    host = Host(client, layout, offset)
    host.start()
    client.write32(TABLE + 4, TAG | client.ident)
    deadline = time.monotonic() + args.timeout

    def ring():
        word = client.read32(TABLE)
        if word & 0xFFFF0000 == TAG:
            client.ring(word & 0xFFFF, 1)

    ring()
    remote = None
    answered = 0
    try:
        while answered < args.messages:
            if time.monotonic() > deadline:
                raise Wrong(f"only {answered} of {args.messages} messages came in time")
            client.wait(0.02)
            any_came = False
            for src, dst, payload in host.receive():
                any_came = True
                if dst == NS_ADDR:
                    if len(payload) != NS.size:
                        raise Wrong(f"a name service message of {len(payload)} bytes")
                    name, address, flags = NS.unpack(payload)
                    name = name.split(b"\0")[0].decode()
                    print(f"the remote announced {name!r} at {address:#x}, flags {flags}", flush=True)
                    if name == args.name and flags == 0:
                        remote = address
                        # Bound: said with an empty message, as OpenAMP's host does.
                        host.send(HOST_ADDR, remote, b"", deadline)
                    continue
                if dst != HOST_ADDR or src != remote:
                    raise Wrong(f"a message from {src:#x} to {dst:#x}, for no endpoint here")
                if not payload:
                    print("the remote's endpoint said it's bound", flush=True)
                    continue
                host.send(HOST_ADDR, remote, payload[::-1], deadline)
                answered += 1
            if any_came:
                ring()
    except Wrong as wrong:
        print(f"FAIL: {wrong}", flush=True)
        return 1
    print(f"answered {answered} messages", flush=True)
    # The last answers are read before the remote's machine is stopped.
    time.sleep(0.5)
    client.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
