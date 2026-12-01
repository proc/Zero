#!/usr/bin/env python3
"""Generate the app icon (a 1024x1024 PNG) using only the standard library.

Usage: icon.py <out.png>
"""
import struct
import sys
import zlib

SIZE = 1024
SS = 2  # the image is drawn analytically; edges are anti-aliased by distance


def seg_dist(px, py, ax, ay, bx, by):
    """Distance from a point to a line segment."""
    dx, dy = bx - ax, by - ay
    t = ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)
    t = max(0.0, min(1.0, t))
    cx, cy = ax + t * dx, ay + t * dy
    return ((px - cx) ** 2 + (py - cy) ** 2) ** 0.5


def rounded_rect_dist(px, py, cx, cy, half, radius):
    """Signed distance to a rounded square (negative inside)."""
    qx = abs(px - cx) - (half - radius)
    qy = abs(py - cy) - (half - radius)
    outside = (max(qx, 0.0) ** 2 + max(qy, 0.0) ** 2) ** 0.5
    return outside + min(max(qx, qy), 0.0) - radius


def cover(d):
    """Anti-aliased coverage for a signed distance."""
    return max(0.0, min(1.0, 0.5 - d))


def blend(dst, src, a):
    return tuple(d + (s - d) * a for d, s in zip(dst, src))


def main(out):
    c = SIZE / 2
    half, radius = 412.0, 186.0  # macOS icon grid: 824px body, ~22.5% radius
    rows = []
    for y in range(SIZE):
        row = bytearray()
        for x in range(SIZE):
            px, py = x + 0.5, y + 0.5
            body = cover(rounded_rect_dist(px, py, c, c, half, radius))
            if body <= 0.0:
                row += b"\x00\x00\x00\x00"
                continue
            # Vertical gradient background.
            t = (py - (c - half)) / (2 * half)
            col = blend((0x24, 0x28, 0x33), (0x10, 0x12, 0x17), t)
            # Subtle top highlight along the rim.
            rim = cover(abs(rounded_rect_dist(px, py, c, c, half - 3, radius - 3)) - 2.0)
            col = blend(col, (0x4a, 0x52, 0x66), rim * (1.0 - t) * 0.9)
            # Prompt chevron.
            d = min(
                seg_dist(px, py, 300, 372, 468, 512),
                seg_dist(px, py, 468, 512, 300, 652),
            )
            col = blend(col, (0x61, 0xAF, 0xEF), cover(d - 34.0))
            # Cursor block.
            qx, qy = abs(px - 632) - 92, abs(py - 628) - 30
            d = max(qx, qy)
            col = blend(col, (0xE8, 0xE8, 0xE8), cover(d))
            row += bytes(int(round(v)) for v in col) + bytes([int(round(body * 255))])
        rows.append(b"\x00" + bytes(row))

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
    png += chunk(b"IEND", b"")
    with open(out, "wb") as f:
        f.write(png)


if __name__ == "__main__":
    main(sys.argv[1])
