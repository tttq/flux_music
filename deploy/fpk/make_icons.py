#!/usr/bin/env python3
"""Generate the FPK application icons without external dependencies."""
import struct
import zlib
from pathlib import Path

SIZE = 256
canvas = [[(0, 0, 0, 0) for _ in range(SIZE)] for _ in range(SIZE)]


def blend(dst, src):
    a = src[3] / 255.0
    return (
        int(src[0] * a + dst[0] * (1 - a)),
        int(src[1] * a + dst[1] * (1 - a)),
        int(src[2] * a + dst[2] * (1 - a)),
        max(dst[3], src[3]),
    )


def put(x, y, color):
    if 0 <= x < SIZE and 0 <= y < SIZE:
        canvas[y][x] = blend(canvas[y][x], color)


def rect(x0, y0, x1, y1, color):
    for y in range(max(0, y0), min(SIZE, y1)):
        for x in range(max(0, x0), min(SIZE, x1)):
            put(x, y, color)


def circle(cx, cy, radius, color):
    r2 = radius * radius
    for y in range(cy - radius, cy + radius + 1):
        for x in range(cx - radius, cx + radius + 1):
            if (x - cx) ** 2 + (y - cy) ** 2 <= r2:
                put(x, y, color)


def triangle(points, color):
    (x0, y0), (x1, y1), (x2, y2) = points
    min_x, max_x = min(x0, x1, x2), max(x0, x1, x2)
    min_y, max_y = min(y0, y1, y2), max(y0, y1, y2)
    area = (y1 - y2) * (x0 - x2) + (x2 - x1) * (y0 - y2)
    if area == 0:
        return
    for y in range(min_y, max_y + 1):
        for x in range(min_x, max_x + 1):
            a = ((y1 - y2) * (x - x2) + (x2 - x1) * (y - y2)) / area
            b = ((y2 - y0) * (x - x2) + (x0 - x2) * (y - y2)) / area
            c = 1 - a - b
            if a >= -0.02 and b >= -0.02 and c >= -0.02:
                put(x, y, color)


# Rounded square background with a vertical blue gradient.
radius = 52
for y in range(SIZE):
    t = y / (SIZE - 1)
    color = (int(10 + 26 * t), int(34 + 60 * t), int(74 + 120 * t), 255)
    for x in range(SIZE):
        nx = min(x, SIZE - 1 - x)
        ny = min(y, SIZE - 1 - y)
        if nx < radius and ny < radius:
            dx = radius - nx
            dy = radius - ny
            if dx * dx + dy * dy > radius * radius:
                continue
        put(x, y, color)

white = (255, 255, 255, 255)
soft = (232, 241, 255, 255)

# Music note: head, stem, flag.
circle(98, 166, 23, white)
rect(114, 78, 126, 168, white)
for i in range(0, 38):
    circle(128 + i // 2, 82 + i, 7 - i // 12, white)

# Download arrow on the right.
rect(178, 72, 196, 142, soft)
triangle([(158, 132), (216, 132), (187, 174)], soft)
rect(158, 186, 216, 200, soft)

# Simple highlight ring.
for angle in range(0, 360, 3):
    import math

    x = int(128 + 108 * math.cos(math.radians(angle)))
    y = int(128 + 108 * math.sin(math.radians(angle)))
    put(x, y, (120, 170, 255, 70))


def downsample(pixels, factor):
    out_size = SIZE // factor
    out = []
    for y in range(out_size):
        row = []
        for x in range(out_size):
            r = g = b = a = 0
            for yy in range(factor):
                for xx in range(factor):
                    p = pixels[y * factor + yy][x * factor + xx]
                    r += p[0]
                    g += p[1]
                    b += p[2]
                    a += p[3]
            n = factor * factor
            row.append((r // n, g // n, b // n, a // n))
        out.append(row)
    return out


def write_png(path, pixels):
    height = len(pixels)
    width = len(pixels[0])
    raw = b"".join(
        b"\x00" + b"".join(bytes(pixel) for pixel in row) for row in pixels
    )

    def chunk(kind, data):
        payload = kind + data
        return (
            struct.pack(">I", len(data))
            + payload
            + struct.pack(">I", zlib.crc32(payload) & 0xFFFFFFFF)
        )

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    path.write_bytes(png)


base = Path(__file__).resolve().parent
write_png(base / "ICON_256.PNG", canvas)
write_png(base / "ICON.PNG", downsample(canvas, 4))
print("wrote ICON.PNG and ICON_256.PNG")
