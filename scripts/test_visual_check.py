#!/usr/bin/env python3
"""Unit tests for scripts/visual_check.py (pure-stdlib PNG & visual diff)."""
import struct
import tempfile
import unittest
import zlib
from pathlib import Path

from visual_check import (
    assert_regions_differ,
    assert_regions_equal,
    distinct_rgb,
    read_png_rgba,
    region_dark_ink_count,
    region_mean_luma,
)


def _chunk(ctype: bytes, payload: bytes) -> bytes:
    crc = zlib.crc32(ctype + payload) & 0xFFFFFFFF
    return struct.pack(">I4s", len(payload), ctype) + payload + struct.pack(">I", crc)


def _write_test_png(path: Path, rows_rgba, filter_type: int = 0, color_type: int = 6):
    h = len(rows_rgba)
    w = len(rows_rgba[0])
    bpp = 4 if color_type == 6 else 3
    raw = bytearray()
    prev = bytearray(w * bpp)
    for y in range(h):
        scan = bytearray()
        for r, g, b, a in rows_rgba[y]:
            if color_type == 6:
                scan.extend((r, g, b, a))
            else:
                scan.extend((r, g, b))
        encoded = bytearray(len(scan))
        for i, val in enumerate(scan):
            left = scan[i - bpp] if i >= bpp else 0
            up = prev[i]
            up_left = prev[i - bpp] if i >= bpp else 0
            if filter_type == 0:
                encoded[i] = val
            elif filter_type == 1:
                encoded[i] = (val - left) & 0xFF
            elif filter_type == 2:
                encoded[i] = (val - up) & 0xFF
            elif filter_type == 3:
                encoded[i] = (val - ((left + up) >> 1)) & 0xFF
            elif filter_type == 4:
                p = left + up - up_left
                pa, pb, pc = abs(p - left), abs(p - up), abs(p - up_left)
                pr = left if (pa <= pb and pa <= pc) else (up if pb <= pc else up_left)
                encoded[i] = (val - pr) & 0xFF
        raw.append(filter_type)
        raw.extend(encoded)
        prev = scan

    ihdr = struct.pack(">IIBBBBB", w, h, 8, color_type, 0, 0, 0)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + _chunk(b"IHDR", ihdr)
        + _chunk(b"IDAT", zlib.compress(bytes(raw)))
        + _chunk(b"IEND", b"")
    )
    path.write_bytes(png)


class VisualCheckTests(unittest.TestCase):
    def test_decodes_all_five_png_filters_rgb_and_rgba(self):
        rows = [
            [((x * 13 + y * 7) % 256, (x * 5 + y * 11) % 256, (x + y) % 256, 255)
             for x in range(16)]
            for y in range(12)
        ]
        with tempfile.TemporaryDirectory() as tmp:
            for ftype in range(5):
                for ctype in (2, 6):
                    p = Path(tmp) / f"f{ftype}_c{ctype}.png"
                    _write_test_png(p, rows, filter_type=ftype, color_type=ctype)
                    decoded = read_png_rgba(p)
                    self.assertEqual(decoded, rows)

    def test_region_metrics_and_diff_assertions(self):
        white = [[(248, 248, 248, 255) for _ in range(160)] for _ in range(144)]
        drawn = [row[:] for row in white]
        for y in range(100, 120):
            for x in range(20, 60):
                drawn[y][x] = (24, 24, 24, 255)

        self.assertEqual(len(distinct_rgb(drawn)), 2)
        self.assertEqual(region_dark_ink_count(drawn, 0, 96, 160, 48), 20 * 40)
        self.assertLess(region_mean_luma(drawn, 20, 100, 40, 20), 40.0)
        self.assertGreater(region_mean_luma(white, 20, 100, 40, 20), 240.0)

        assert_regions_equal(white, drawn, 0, 0, 160, 96)
        ratio = assert_regions_differ(white, drawn, 0, 96, 160, 48, min_ratio=0.05)
        self.assertAlmostEqual(ratio, (20 * 40) / (160 * 48))


if __name__ == "__main__":
    unittest.main()
