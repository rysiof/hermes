"""Streams of an RC receiver's frames, as a receiver would send them down a serial line, for an image to be fed.

Written from the protocols' descriptions and nothing of Hermes's, in the standard library only, so that the
Rust parsers are held to a second reading of each:

- SBUS, Futaba's: 25 bytes, `0x0f`, sixteen channels of 11 bits packed least significant bit first, a byte
  of flags (channel 17, channel 18, frame lost, failsafe, from bit 0), and `0x00`. At 100000 baud, 8E2 and
  inverted on the wire, none of which a byte stream shows.
- CRSF, TBS Crossfire's: an address, a length counting the type, payload and CRC, a type, the payload, and
  a CRC-8 with polynomial 0xd5 (DVB-S2) over type and payload. RC channels packed are type 0x16, the same
  sixteen 11-bit channels; link statistics are type 0x14, ten bytes.

Each stream has damage in it on purpose, said where it's made, and the image checks that it saw each frame
it should and none it shouldn't. What a channel holds is `channel_value(frame, channel)` on both sides.

    rc_frames.py sbus > sbus.bin
"""

import argparse
import sys

SBUS_HEADER = 0x0F
SBUS_FOOTER = 0x00
SBUS_FRAME_LOST = 0x04
SBUS_FAILSAFE = 0x08

CRSF_ADDRESS_FLIGHT_CONTROLLER = 0xC8
CRSF_RC_CHANNELS_PACKED = 0x16
CRSF_LINK_STATISTICS = 0x14

# As in the image's test. 172 to 1811 is what CRSF and SBUS receivers send for 988 to 2012 us.
LOW, SPAN = 172, 1640


def channel_value(frame, channel):
    return LOW + (frame * 37 + channel * 101) % SPAN


def pack11(values):
    """Sixteen 11-bit values, the first in the low bits of the first byte."""
    bits = 0
    for index, value in enumerate(values):
        bits |= (value & 0x7FF) << (11 * index)
    return bits.to_bytes(22, "little")


def sbus_frame(channels, flags=0, footer=SBUS_FOOTER):
    return bytes([SBUS_HEADER]) + pack11(channels) + bytes([flags, footer])


def crc8_dvb_s2(data):
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ 0xD5) & 0xFF if crc & 0x80 else (crc << 1) & 0xFF
    return crc


def crsf_frame(kind, payload, address=CRSF_ADDRESS_FLIGHT_CONTROLLER, corrupt=False):
    body = bytes([kind]) + payload
    crc = crc8_dvb_s2(body) ^ (0x01 if corrupt else 0)
    return bytes([address, len(body) + 1]) + body + bytes([crc])


def link_statistics(index):
    # Uplink RSSI 1 and 2 as -dBm, quality in %, SNR, antenna, RF mode, power, then downlink RSSI, quality, SNR.
    return bytes([40 + index, 45 + index, 100 - index, 10, 1, 2, 3, 50 + index, 99 - index, (-5) & 0xFF])


def sbus_stream():
    """60 frames. 20 has frame lost set, 40 to 44 failsafe. Before 10 come stray bytes, 30's footer is wrong and 50
    is cut short, so those two mustn't count, and what follows each still has to."""
    out = bytearray()
    for frame in range(60):
        channels = [channel_value(frame, channel) for channel in range(16)]
        flags = (0x01 if frame % 2 else 0) | (0x02 if frame % 3 == 0 else 0)
        if frame == 20:
            flags |= SBUS_FRAME_LOST
        if 40 <= frame <= 44:
            flags |= SBUS_FAILSAFE | SBUS_FRAME_LOST
        if frame == 10:
            out += bytes([0x0F, 0x55, 0x0F, 0x00, 0xAA])
        data = sbus_frame(channels, flags, footer=0x42 if frame == 30 else SBUS_FOOTER)
        if frame == 50:
            data = data[:12]
        out += data
    return bytes(out)


def crsf_stream():
    """60 RC frames with link statistics after every tenth. 15 has a bad CRC, 25 an address nobody sends to
    a flight controller with, before 35 is a frame of a type that's skipped and an impossible length, and 45's
    cut short. Those four mustn't count as RC frames; the skipped type counts as a good frame of no interest."""
    out = bytearray()
    for frame in range(60):
        channels = [channel_value(frame, channel) for channel in range(16)]
        if frame == 35:
            out += crsf_frame(0x08, bytes(8))  # Battery, which a receiver doesn't send down, but well formed.
            out += bytes([CRSF_ADDRESS_FLIGHT_CONTROLLER, 0x7F, 0x16])
        data = crsf_frame(CRSF_RC_CHANNELS_PACKED, pack11(channels), corrupt=frame == 15, address=0x01 if frame == 25 else CRSF_ADDRESS_FLIGHT_CONTROLLER)
        if frame == 45:
            data = data[:10]
        out += data
        if frame % 10 == 9:
            out += crsf_frame(CRSF_LINK_STATISTICS, link_statistics(frame // 10))
    return bytes(out)


def all_bytes():
    """Every byte value, twice, then the other way round: for what a console's input does to them."""
    return bytes(range(256)) * 2 + bytes(reversed(range(256)))


def flight_stream():
    """What the flight controller sample is fed: CRSF at what would be 50 Hz, 150 frames, disarmed for 25, armed
    on channel 5 for the rest, throttle up from frame 50 and back down, a roll to the right from 75 to 99, then
    nothing more, as when a transmitter's turned off."""
    out = bytearray()
    for frame in range(150):
        # Roll, pitch, throttle and yaw, as AETR; then arm on channel 5. 992 is the middle.
        channels = [992] * 16
        channels[2] = LOW
        if frame >= 50:
            channels[2] = LOW + min(frame - 50, 50) * 16
        if frame >= 125:
            channels[2] = LOW + 400
        if 75 <= frame < 100:
            channels[0] = 992 + 400
        channels[4] = 1811 if frame >= 25 else LOW
        out += crsf_frame(CRSF_RC_CHANNELS_PACKED, pack11(channels))
        if frame % 25 == 24:
            out += crsf_frame(CRSF_LINK_STATISTICS, link_statistics(frame // 25))
    return bytes(out)


STREAMS = {"sbus": sbus_stream, "crsf": crsf_stream, "all-bytes": all_bytes, "flight": flight_stream}


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("stream", choices=sorted(STREAMS))
    parser.add_argument("--output", help="Where to write it, rather than standard output.")
    args = parser.parse_args()
    data = STREAMS[args.stream]()
    if args.output:
        with open(args.output, "wb") as f:
            f.write(data)
    else:
        sys.stdout.buffer.write(data)


if __name__ == "__main__":
    main()
