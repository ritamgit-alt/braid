"""Draws a picture by following light, in as many copies of this program as you like.

    python3 examples/render.py --copies 8

The picture has the same bytes for any number of copies. The three lines marked with <- are all
that Braid needs.
"""

import argparse
import hashlib
import os
import struct
import sys
import time
import zlib

import numpy as np

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "python"))
import braid

BOUNCES = 6
AT_ONCE = 64  # samples, so that more of them take more time but not more memory


def scene():
    """Spheres: centers, radii, colors, how rough each one mirrors (above 1: not at all)."""
    random = np.random.default_rng(3)
    spheres = [
        ((0, -1000, 0), 1000, (0.42, 0.44, 0.50), 2),
        ((0, 1, 0), 1, (0.95, 0.93, 0.88), 0.0),
        ((-2.2, 1, -0.6), 1, (0.85, 0.25, 0.18), 2),
        ((2.2, 1, 0.5), 1, (0.95, 0.72, 0.35), 0.12),
    ]
    while len(spheres) < 44:
        x, z = random.uniform(-6, 6), random.uniform(-4, 4.5)
        if all((x - c[0]) ** 2 + (z - c[2]) ** 2 > (r + 0.35) ** 2 for c, r, _, _ in spheres[1:]):
            spheres.append(((x, 0.25, z), 0.25, random.uniform(0.15, 0.95, 3), random.choice([2, 2, 0.05])))
    return [np.array(part, float) for part in zip(*spheres)]


def dot(a, b):
    return a[..., 0] * b[..., 0] + a[..., 1] * b[..., 1] + a[..., 2] * b[..., 2]


def unit(a):
    return a / np.sqrt(dot(a, a))[..., None]


def draw(row, width, height, samples, spheres):
    """One row of the picture, and how many rays it took. It depends on nothing but its number."""
    mean, rays = np.zeros((width, 3)), 0
    for turn, first in enumerate(range(0, samples, AT_ONCE)):
        some = min(AT_ONCE, samples - first)
        random = np.random.default_rng([7, row, turn] if turn else [7, row])
        light, count = follow(random, row, width, height, some, spheres)
        mean += light * (some / samples)
        rays += count
    return (255 * (mean / (mean + 0.6) * 1.25).clip(0, 1) ** (1 / 1.8) + 0.5).astype(np.uint8), rays


def follow(random, row, width, height, samples, spheres):
    """The light that comes to each point of a row, as the mean of so many samples."""
    centers, radii, colors, rough = spheres
    n = width * samples
    x = (np.repeat(np.arange(width), samples) + random.random(n)) / width * 2 - 1
    y = 1 - (row + random.random(n)) / height * 2
    eye, tilt = np.array([0.0, 2.1, 8.5]), -0.13
    up, ahead = y * 0.36 * height / width * 16 / 9, np.ones(n)
    way = unit(np.stack([x * 0.64, up + tilt * ahead, -ahead], 1))
    at, light = np.broadcast_to(eye, way.shape), np.zeros((n, 3))
    power, alive, rays = np.ones((n, 3)), np.arange(n), 0
    for _ in range(BOUNCES):
        rays += len(alive)
        off = at[:, None] - centers
        b = dot(off, way[:, None])
        root = b * b - dot(off, off) + radii * radii
        far = np.sqrt(np.maximum(root, 0))
        near = np.where(-b - far > 1e-4, -b - far, -b + far)
        near = np.where((root > 0) & (near > 1e-4), near, np.inf)
        hit = near.argmin(1)
        t = near[np.arange(len(hit)), hit]
        sky = np.isinf(t)
        glow = np.array([0.55, 0.70, 1.0]) * (0.35 + 0.65 * np.maximum(way[sky, 1:2], 0))
        sun = np.maximum(dot(way[sky], unit(np.array([0.6, 0.62, 0.5]))), 0)[:, None] ** 60
        light[alive[sky]] = power[alive[sky]] * (glow + sun * np.array([9.0, 7.2, 5.0]))
        on = ~sky
        if not on.any():
            break
        alive, hit, way = alive[on], hit[on], way[on]
        at = at[on] + way * t[on, None]
        out = (at - centers[hit]) / radii[hit, None]
        out = np.where((dot(out, way) > 0)[:, None], -out, out)
        spread = unit(random.standard_normal(out.shape))
        mirror = way - 2 * dot(way, out)[:, None] * out + rough[hit, None] * spread
        way = unit(np.where((rough[hit] > 1)[:, None], out + spread * 0.999, mirror))
        power[alive] *= colors[hit]
    return light.reshape(width, samples, 3).mean(1), rays


def save(path, picture):
    height, width, _ = picture.shape
    rows = b"".join(b"\0" + row.tobytes() for row in picture)

    def part(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    with open(path, "wb") as file:
        file.write(b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)))
        file.write(part(b"IDAT", zlib.compress(rows)) + part(b"IEND", b""))


def main():
    options = argparse.ArgumentParser()
    options.add_argument("--copies", type=int, default=1)
    options.add_argument("--width", type=int, default=640)
    options.add_argument("--height", type=int, default=360)
    options.add_argument("--samples", type=int, default=16)
    options.add_argument("--out")
    given = options.parse_args()

    spheres = scene()
    picture = braid.zeros((given.height, given.width, 3), np.uint8, name="picture")  # <-
    rays = braid.zeros(1, np.int64, sum=True, name="rays")  # <-
    start = time.perf_counter()
    with braid.fork(given.copies) as me:  # <-
        for row in me.each(given.height):
            picture[row], count = draw(row, given.width, given.height, given.samples, spheres)
            rays += count
    seconds = time.perf_counter() - start

    digest = hashlib.sha256(picture.tobytes()).hexdigest()[:16]
    print(f"copies {given.copies:2}  {seconds:6.2f} s  {rays[0]:,} rays  picture {digest}")
    if given.out:
        save(given.out, picture)


if __name__ == "__main__":
    main()
