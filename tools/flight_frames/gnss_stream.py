"""What a satellite navigation receiver sends down its serial line, for an image to be fed: NMEA 0183, or
u-blox's UBX with some NMEA between, as a u-blox does with both on.

Written from NMEA 0183's and u-blox's M8 protocol descriptions, in the standard library only, and from
nothing of Hermes's, so that the Rust parsers are held to a second reading of each.

- NMEA: `$`, the fields with commas between, `*`, the exclusive or of what's between `$` and `*` in two
  hex digits, and CR LF.
- UBX: `b5 62`, class, ID, a little-endian length, the payload, and two bytes of an 8-bit Fletcher sum of
  class to payload's end.

Ten epochs a second apart from 12:00:00 UTC on 3 November 2026, at 52 degrees 13.782 minutes north plus
0.06 minutes an epoch, 21 degrees 0.732 minutes east plus 0.03, 110.5 m up plus 0.1 m, which come out as
whole nanodegrees and millimetres. Damage is put in on purpose, said where, and the image checks that it saw
what it should and none of what it shouldn't.

    gnss_stream.py nmea > nmea.bin
"""

import argparse
import struct
import sys

EPOCHS = 10


def checksum(body):
    total = 0
    for character in body.encode("ascii"):
        total ^= character
    return total


def sentence(body, corrupt=False):
    return f"${body}*{checksum(body) ^ (1 if corrupt else 0):02X}\r\n".encode("ascii")


def latitude_minutes(epoch):
    return 13.782 + 0.06 * epoch


def longitude_minutes(epoch):
    return 0.732 + 0.03 * epoch


def time_of(epoch):
    return f"1200{epoch:02d}.00"


# Twelve GPS satellites, and three of GLONASS's, each as PRN, elevation, azimuth and SNR, which is empty for one
# that's expected but not heard.
GPS = [(2, 61, 123, 45), (5, 40, 50, 41), (7, 12, 300, 30), (9, 75, 10, 48), (13, 22, 200, 36), (15, 5, 90, None),
       (18, 33, 270, 39), (21, 50, 160, 44), (26, 8, 20, None), (29, 18, 330, 33), (30, 66, 240, 46), (44, 30, 180, 40)]
GLONASS = [(65, 45, 100, 38), (72, 20, 220, 31), (80, 10, 310, None)]


def gsv(talker, satellites):
    """A set of GSV sentences, four satellites to each."""
    groups = [satellites[at:at + 4] for at in range(0, len(satellites), 4)]
    out = []
    for index, group in enumerate(groups, 1):
        fields = [f"{talker}GSV", str(len(groups)), str(index), f"{len(satellites):02d}"]
        for prn, elevation, azimuth, snr in group:
            fields += [f"{prn:02d}", f"{elevation:02d}", f"{azimuth:03d}", "" if snr is None else f"{snr:02d}"]
        out.append(sentence(",".join(fields)))
    return out


def nmea_epoch(epoch, void=False):
    lat = f"52{latitude_minutes(epoch):08.5f}"
    lon = f"021{longitude_minutes(epoch):08.5f}"
    rmc = sentence(f"GPRMC,{time_of(epoch)},{'V' if void else 'A'},{lat},N,{lon},E,12.000,15.00,031126,,,{'N' if void else 'A'}")
    gga = sentence(f"GPGGA,{time_of(epoch)},{lat},N,{lon},E,1,09,0.80,{110.5 + 0.1 * epoch:.1f},M,34.2,M,,")
    gsa = sentence("GPGSA,A,3,02,05,07,09,13,18,21,29,30,,,,1.50,0.80,1.27")
    return rmc, gga, gsa


def nmea_stream():
    """Epochs 0 to 9, each an RMC, a GGA, a GSA, three GPGSVs and a GLGSV. 3's GGA has a wrong checksum, 5's RMC
    is broken off by the next sentence, and before 7 come stray bytes, so 3 and 5 make no fix. 8's RMC says void,
    so its fix is that there's none. 6 loses its second GPGSV, so that set's thrown away. That's eight fixes,
    seven with a position, nineteen lists of satellites and ten GSAs."""
    out = bytearray()
    for epoch in range(EPOCHS):
        rmc, gga, gsa = nmea_epoch(epoch, void=epoch == 8)
        if epoch == 3:
            gga = sentence(gga[1:-5].decode(), corrupt=True)
        if epoch == 5:
            rmc = rmc[:30]
        if epoch == 7:
            out += b"\x00\xff\x7e garbage $$ *\r\n"
        out += rmc + gga + gsa
        gps = gsv("GP", GPS)
        if epoch == 6:
            del gps[1]
        for part in gps + gsv("GL", GLONASS):
            out += part
    return bytes(out)


def ubx(cls, ident, payload, corrupt=False):
    body = bytes([cls, ident]) + struct.pack("<H", len(payload)) + payload
    a = b = 0
    for byte in body:
        a = (a + byte) & 0xFF
        b = (b + a) & 0xFF
    if corrupt:
        b ^= 0x01
    return b"\xb5\x62" + body + bytes([a, b])


def nav_pvt(epoch, fix_ok=True):
    """NAV-PVT, as the M8's description lays it out: 92 bytes."""
    lat = round((52 + latitude_minutes(epoch) / 60) * 1e7)
    lon = round((21 + longitude_minutes(epoch) / 60) * 1e7)
    flags = 0x01 if fix_ok else 0x00
    return ubx(0x01, 0x07, struct.pack(
        "<IHBBBBBBIiBBBBiiiiIIiiiiiIIHBxxxxxiHH",
        epoch * 1000,             # iTOW
        2026, 11, 3, 12, 0, epoch,  # year to second
        0x07,                     # valid date, time, fully resolved
        30,                       # tAcc
        0,                        # nano
        3,                        # 3D
        flags,
        0,                        # flags2
        11,                       # numSV
        lon, lat,
        150000 + 100 * epoch,     # height above the ellipsoid
        110500 + 100 * epoch,     # above sea level
        1200, 1800,               # hAcc, vAcc
        5960, 1597, 0,            # velN, velE, velD
        6170,                     # gSpeed
        1500000,                  # headMot, 15 degrees
        200, 50000,               # sAcc, headAcc
        135,                      # pDOP
        0,                        # flags3
        0, 0, 0,                  # headVeh, magDec, magAcc
    ))


def nav_sat():
    """NAV-SAT, eight bytes and then twelve a satellite: GPS 2 and Galileo 11 heard, BeiDou 30 not."""
    entries = [(0, 2, 45, 61, 123, 7), (2, 11, 38, 20, 300, 5), (3, 30, 0, -3, 10, 1)]
    payload = struct.pack("<IBBxx", 5000, 1, len(entries))
    for gnss, sv, cno, elevation, azimuth, quality in entries:
        payload += struct.pack("<BBBbhhI", gnss, sv, cno, elevation, azimuth, 0, quality)
    return ubx(0x01, 0x35, payload)


def ubx_stream():
    """What a u-blox might answer after being told CFG-RATE and polled for it, with both protocols on: stray
    bytes; NAV-PVTs 0 to 4; a NAK for CFG-MSG, which isn't what was asked; the ACK for CFG-RATE; a GGA and RMC
    of epoch 4; the answer to the poll, 200 ms; a NAV-SAT; NAV-PVT 5 with a wrong checksum; 6 with gnssFixOK
    clear; a NAV-PVT broken off, which takes the 7 after it down with it, as its length says to read on into
    that; and 9. So: seven NAV-PVTs, one with no fix, and a fix from NMEA."""
    out = bytearray(b"\x62\xb5\x00$GPTXT\xb5")
    for epoch in range(5):
        out += nav_pvt(epoch)
    out += ubx(0x05, 0x00, bytes([0x06, 0x01]))
    out += ubx(0x05, 0x01, bytes([0x06, 0x08]))
    rmc, gga, _ = nmea_epoch(4)
    out += gga + rmc
    out += ubx(0x06, 0x08, struct.pack("<HHH", 200, 1, 0))
    out += nav_sat()
    out += nav_pvt(5)[:-1] + bytes([nav_pvt(5)[-1] ^ 1])
    out += nav_pvt(6, fix_ok=False)
    out += nav_pvt(7)[:40]
    out += nav_pvt(7)
    out += nav_pvt(9)
    return bytes(out)


STREAMS = {"nmea": nmea_stream, "ubx": ubx_stream}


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
