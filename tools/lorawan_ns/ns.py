"""A LoRaWAN 1.0.3 network server for one class A device, written from the specification (LoRa Alliance's LoRaWAN
1.0.3 Specification, §4 to §6) with the cryptography package's AES and CMAC, for an end device's MAC to talk to over a
modelled radio. See docs/DESIGN.md §7.79. air_peer.py has the same server at the far end of a board's UART.

It reads lines from stdin and answers on stdout:

    up <ms> <hex>     an uplink that ended at <ms>: answered by `down <ms> <hex>` lines, each for the window it's
                      sent in, then `done`
    report            what it's seen, as `key=value` words

`note ...` lines say what it found wrong or noteworthy. A JoinRequest is answered in RX1, JOIN_ACCEPT_DELAY1 after,
with a JoinAccept encrypted by AES's decryption; a data uplink's MIC and FCnt are checked and its payload decrypted.
What it answers depends on the payload: `echo <x>` gets <x> reversed on the same port, `confirm-me` a confirmed
downlink, `adr` a LinkADRReq in FOpts; a confirmed uplink is acknowledged; ADRACKReq gets an empty downlink. `later <x>`
gets <x> reversed in RX2, `stray <x>` the same with another device's frame in RX1 before it, and `forged <x>` with one
to this device whose MIC is wrong. `adr on port 0` gets the LinkADRReq as FRMPayload.

    ns.py <DevEUI hex> <JoinEUI hex> <AppKey hex>
"""

import os
import sys

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.cmac import CMAC

RECEIVE_DELAY1 = 1000
JOIN_ACCEPT_DELAY1 = 5000
NET_ID = bytes([0x13, 0x00, 0x00])
DEV_ADDR = 0x26011BDA


def aes_encrypt(key, block):
    encryptor = Cipher(algorithms.AES(key), modes.ECB()).encryptor()
    return encryptor.update(block) + encryptor.finalize()


def aes_decrypt(key, block):
    decryptor = Cipher(algorithms.AES(key), modes.ECB()).decryptor()
    return decryptor.update(block) + decryptor.finalize()


def cmac(key, data):
    mac = CMAC(algorithms.AES(key))
    mac.update(data)
    return mac.finalize()


def crypt(key, uplink, dev_addr, fcnt, data):
    """FRMPayload's encryption, §4.3.3.1: the A_i blocks encrypted and XORed."""
    out = bytearray()
    for i in range(0, len(data), 16):
        a = bytes([1, 0, 0, 0, 0, 0 if uplink else 1]) + dev_addr.to_bytes(4, "little") + fcnt.to_bytes(4, "little")
        a += bytes([0, i // 16 + 1])
        s = aes_encrypt(key, a)
        out += bytes(x ^ y for x, y in zip(data[i : i + 16], s))
    return bytes(out)


def frame_mic(key, uplink, dev_addr, fcnt, frame):
    """§4.4: CMAC over B0 and the frame, its first 4 bytes."""
    b0 = bytes([0x49, 0, 0, 0, 0, 0 if uplink else 1]) + dev_addr.to_bytes(4, "little") + fcnt.to_bytes(4, "little")
    b0 += bytes([0, len(frame)])
    return cmac(key, b0 + frame)[:4]


class NetworkServer:
    def __init__(self, dev_eui, join_eui, app_key, dl_settings=0, rx_delay=1):
        """`dl_settings` and `rx_delay` are the JoinAccept's: RX1's data rate offset and RX2's data rate, and how many
        seconds after an uplink RX1 opens."""
        self.dev_eui = dev_eui
        self.join_eui = join_eui
        self.app_key = app_key
        self.dl_settings = dl_settings
        self.rx_delay = rx_delay
        self.nonces = set()
        self.session = None
        self.fcnt_up = None
        self.fcnt_down = 0
        self.counts = {"joins": 0, "uplinks": 0, "replays": 0, "bad_mic": 0, "acked": 0, "linkadrans": 0,
                       "adrackreq": 0}
        self.awaiting_ack = False

    def note(self, text):
        print(f"note {text}", flush=True)

    def up(self, at, frame):
        mtype = frame[0] >> 5
        if mtype == 0:
            return self.join(at, frame)
        if mtype in (2, 4):
            return self.data(at, frame, confirmed=mtype == 4)
        self.note(f"mtype {mtype} from a device")
        return []

    def join(self, at, frame):
        if len(frame) != 23:
            self.note("a JoinRequest of the wrong length")
            return []
        if cmac(self.app_key, frame[:19])[:4] != frame[19:]:
            self.counts["bad_mic"] += 1
            self.note("a JoinRequest with a bad MIC")
            return []
        if frame[1:9][::-1] != self.join_eui or frame[9:17][::-1] != self.dev_eui:
            self.note("a JoinRequest from another device")
            return []
        dev_nonce = frame[17:19]
        if dev_nonce in self.nonces:
            # §6.2.4: a DevNonce used before is a replay, and isn't answered.
            self.counts["replays"] += 1
            self.note(f"a JoinRequest's DevNonce used before: {dev_nonce.hex()}")
            return []
        self.nonces.add(dev_nonce)
        app_nonce = os.urandom(3)
        accept = bytes([0x20]) + app_nonce + NET_ID + DEV_ADDR.to_bytes(4, "little")
        accept += bytes([self.dl_settings, self.rx_delay])
        accept += cmac(self.app_key, accept)[:4]
        encrypted = bytes([0x20]) + aes_decrypt(self.app_key, accept[1:])

        def key(kind):
            return aes_encrypt(self.app_key, bytes([kind]) + app_nonce + NET_ID + dev_nonce + bytes(7))

        self.session = (key(1), key(2))
        self.fcnt_up = None
        self.fcnt_down = 0
        self.counts["joins"] += 1
        return [(at + JOIN_ACCEPT_DELAY1, encrypted)]

    def data(self, at, frame, confirmed):
        if self.session is None or len(frame) < 12:
            self.note("data before a join, or too short")
            return []
        nwk, app = self.session
        dev_addr = int.from_bytes(frame[1:5], "little")
        if dev_addr != DEV_ADDR:
            self.note(f"data from {dev_addr:08x}")
            return []
        low = int.from_bytes(frame[6:8], "little")
        fcnt = low if self.fcnt_up is None else ((self.fcnt_up & ~0xFFFF) | low)
        if self.fcnt_up is not None and fcnt <= self.fcnt_up:
            fcnt += 0x10000
        if frame_mic(nwk, True, dev_addr, fcnt, frame[:-4]) != frame[-4:]:
            # It may be a replay of the last, whose MIC is right for its own counter.
            if self.fcnt_up is not None and frame_mic(nwk, True, dev_addr, fcnt - 0x10000, frame[:-4]) == frame[-4:]:
                self.counts["replays"] += 1
                self.note(f"an uplink's FCnt not past the last: {fcnt - 0x10000}")
            else:
                self.counts["bad_mic"] += 1
                self.note("an uplink with a bad MIC")
            return []
        self.fcnt_up = fcnt
        self.counts["uplinks"] += 1
        fctrl = frame[5]
        fopts = frame[8 : 8 + (fctrl & 0x0F)]
        rest = frame[8 + (fctrl & 0x0F) : -4]
        port = rest[0] if rest else None
        payload = crypt(nwk if port == 0 else app, True, dev_addr, fcnt, rest[1:]) if rest else b""
        if fopts[:1] == b"\x03":
            self.counts["linkadrans"] += 1
            self.note(f"LinkADRAns {fopts[1]:02x}")
        if fctrl & 0x20 and self.awaiting_ack:
            self.counts["acked"] += 1
            self.awaiting_ack = False
        reply = None
        rx1 = at + RECEIVE_DELAY1 * self.rx_delay
        downs = []
        if payload.startswith(b"echo "):
            reply = (False, b"", port, payload[5:][::-1])
        elif payload.startswith((b"later ", b"stray ", b"forged ")):
            kind, text = payload.split(b" ", 1)
            reply = (False, b"", port, text[::-1])
            if kind == b"stray":
                other = bytes([3 << 5]) + (DEV_ADDR + 1).to_bytes(4, "little") + bytes([0, 1, 0, 9]) + b"not yours"
                downs.append((rx1, other + frame_mic(bytes(16), False, DEV_ADDR + 1, 1, other)))
            elif kind == b"forged":
                # The next FCnt, which the one in RX2 has as well.
                forged = bytes([3 << 5]) + DEV_ADDR.to_bytes(4, "little") + bytes([0])
                forged += (self.fcnt_down & 0xFFFF).to_bytes(2, "little") + bytes([port]) + b"not the network's"
                downs.append((rx1, forged + frame_mic(bytes(16), False, DEV_ADDR, self.fcnt_down, forged)))
            rx1 += 1000
        elif payload == b"confirm-me":
            reply = (True, b"", port, b"confirmed")
            self.awaiting_ack = True
        elif payload in (b"adr", b"adr on port 0"):
            # LinkADRReq: DR5, TX power 3, channels 0 to 2, NbTrans 1.
            command = bytes([0x03, 0x53, 0x07, 0x00, 0x01])
            reply = (False, command, None, b"") if payload == b"adr" else (False, b"", 0, command)
        elif confirmed:
            reply = (False, b"", None, b"")
        elif fctrl & 0x40:
            self.counts["adrackreq"] += 1
            reply = (False, b"", None, b"")
        if reply is None:
            return downs
        down_confirmed, down_fopts, down_port, down_payload = reply
        mtype = 5 if down_confirmed else 3
        out = bytes([mtype << 5]) + dev_addr.to_bytes(4, "little")
        down_fctrl = len(down_fopts) | (0x20 if confirmed else 0)
        out += bytes([down_fctrl]) + (self.fcnt_down & 0xFFFF).to_bytes(2, "little") + down_fopts
        if down_port is not None:
            key = nwk if down_port == 0 else app
            out += bytes([down_port]) + crypt(key, False, dev_addr, self.fcnt_down, down_payload)
        out += frame_mic(nwk, False, dev_addr, self.fcnt_down, out)
        self.fcnt_down += 1
        return [*downs, (rx1, out)]


def main():
    server = NetworkServer(bytes.fromhex(sys.argv[1]), bytes.fromhex(sys.argv[2]), bytes.fromhex(sys.argv[3]))
    for line in sys.stdin:
        words = line.split()
        if not words:
            continue
        if words[0] == "up":
            for at, frame in server.up(int(words[1]), bytes.fromhex(words[2])):
                print(f"down {at} {frame.hex()}", flush=True)
            print("done", flush=True)
        elif words[0] == "report":
            print(" ".join(f"{k}={v}" for k, v in server.counts.items()), flush=True)


if __name__ == "__main__":
    main()
