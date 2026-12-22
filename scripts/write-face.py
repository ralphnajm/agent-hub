#!/usr/bin/env python3
"""Writes a PNG for check-ui steps to drop as an avatar: wide, orange with a white middle.

    write-face.py PATH
"""

import struct
import sys
import zlib

WIDTH, HEIGHT = 120, 80


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def pixel(x, y):
    middle = 45 <= x < 75 and 25 <= y < 55
    return (255, 255, 255) if middle else (255, 140, 0)


rows = b"".join(b"\0" + b"".join(bytes(pixel(x, y)) for x in range(WIDTH)) for y in range(HEIGHT))
png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", WIDTH, HEIGHT, 8, 2, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(rows))
    + chunk(b"IEND", b"")
)
with open(sys.argv[1], "wb") as file:
    file.write(png)
