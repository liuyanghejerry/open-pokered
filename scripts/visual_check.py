#!/usr/bin/env python3
"""Pure-stdlib 160x144 PNG decoder and visual comparison assertions.

Used by scenarios.py and thematic regression suites to verify rendered frames
captured via the debug server's ``capture_frame`` command without adding any
third-party Python dependencies (PIL/numpy) to CI.
"""
import struct
import zlib
from pathlib import Path

GB_WIDTH = 160
GB_HEIGHT = 144
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


def _paeth(a, b, c):
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def read_png_rgba(path):
    """Decode an 8-bit RGB or RGBA PNG into a 2D list ``rows[y][x] = (r,g,b,a)``."""
    data = Path(path).read_bytes()
    if not data.startswith(PNG_SIGNATURE):
        raise ValueError(f"{path}: invalid PNG signature")

    pos = 8
    width = height = bit_depth = color_type = interlace = None
    idat = bytearray()

    while pos < len(data):
        length, ctype = struct.unpack(">I4s", data[pos:pos + 8])
        chunk = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            width, height, bit_depth, color_type, _comp, _filt, interlace = (
                struct.unpack(">IIBBBBB", chunk)
            )
        elif ctype == b"IDAT":
            idat.extend(chunk)
        elif ctype == b"IEND":
            break

    if width is None or height is None:
        raise ValueError(f"{path}: missing IHDR")
    if interlace != 0 or bit_depth != 8 or color_type not in (2, 6):
        raise ValueError(
            f"{path}: unsupported PNG format depth={bit_depth} "
            f"color_type={color_type} interlace={interlace}"
        )

    bpp = 4 if color_type == 6 else 3
    stride = width * bpp
    raw = zlib.decompress(bytes(idat))
    expected_len = height * (1 + stride)
    if len(raw) != expected_len:
        raise ValueError(f"{path}: raw length {len(raw)} != {expected_len}")

    rows = []
    prev = bytearray(stride)
    offset = 0
    for _ in range(height):
        ftype = raw[offset]
        scan = bytearray(raw[offset + 1:offset + 1 + stride])
        offset += 1 + stride
        if ftype == 0:
            recon = scan
        elif ftype == 1:  # Sub
            recon = bytearray(stride)
            for i in range(stride):
                left = recon[i - bpp] if i >= bpp else 0
                recon[i] = (scan[i] + left) & 0xFF
        elif ftype == 2:  # Up
            recon = bytearray((scan[i] + prev[i]) & 0xFF for i in range(stride))
        elif ftype == 3:  # Average
            recon = bytearray(stride)
            for i in range(stride):
                left = recon[i - bpp] if i >= bpp else 0
                recon[i] = (scan[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:  # Paeth
            recon = bytearray(stride)
            for i in range(stride):
                left = recon[i - bpp] if i >= bpp else 0
                up = prev[i]
                up_left = prev[i - bpp] if i >= bpp else 0
                recon[i] = (scan[i] + _paeth(left, up, up_left)) & 0xFF
        else:
            raise ValueError(f"{path}: unknown PNG filter {ftype}")
        prev = recon

        row = []
        if bpp == 4:
            for x in range(0, stride, 4):
                row.append((recon[x], recon[x + 1], recon[x + 2], recon[x + 3]))
        else:
            for x in range(0, stride, 3):
                row.append((recon[x], recon[x + 1], recon[x + 2], 255))
        rows.append(row)

    return rows


def capture_frame(g, path, require_non_blank=True):
    """Capture the current 160x144 framebuffer over TCP and return RGBA rows."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    r = g.d.cmd(cmd="capture_frame", path=str(path))
    assert r.get("ok"), f"capture_frame failed: {r}"
    rows = read_png_rgba(path)
    assert len(rows) == GB_HEIGHT and len(rows[0]) == GB_WIDTH, (
        f"expected {GB_WIDTH}x{GB_HEIGHT}, got {len(rows[0])}x{len(rows)}"
    )
    if require_non_blank:
        palette = distinct_rgb(rows)
        assert len(palette) >= 2, f"{path.name} is blank (single color {palette})"
    return rows


def distinct_rgb(rows, x=0, y=0, w=GB_WIDTH, h=GB_HEIGHT):
    """Distinct (r, g, b) colors inside ``[x..x+w, y..y+h]``."""
    colors = set()
    for yy in range(y, y + h):
        row = rows[yy]
        for xx in range(x, x + w):
            px = row[xx]
            colors.add((px[0], px[1], px[2]))
    return colors


def pixel_luma(px):
    return 0.299 * px[0] + 0.587 * px[1] + 0.114 * px[2]


def region_mean_luma(rows, x=0, y=0, w=GB_WIDTH, h=GB_HEIGHT):
    total = 0.0
    for yy in range(y, y + h):
        row = rows[yy]
        for xx in range(x, x + w):
            total += pixel_luma(row[xx])
    return total / (w * h)


def region_dark_ink_count(rows, x=0, y=0, w=GB_WIDTH, h=GB_HEIGHT, threshold=120):
    """Count dark foreground pixels (glyph strokes / sprite outlines) in a box."""
    count = 0
    for yy in range(y, y + h):
        row = rows[yy]
        for xx in range(x, x + w):
            if pixel_luma(row[xx]) < threshold:
                count += 1
    return count


def region_diff_ratio(rows_a, rows_b, x=0, y=0, w=GB_WIDTH, h=GB_HEIGHT):
    """Fraction of pixels in ``[x..x+w, y..y+h]`` whose RGB values differ."""
    diff = 0
    for yy in range(y, y + h):
        ra = rows_a[yy]
        rb = rows_b[yy]
        for xx in range(x, x + w):
            pa, pb = ra[xx], rb[xx]
            if (pa[0], pa[1], pa[2]) != (pb[0], pb[1], pb[2]):
                diff += 1
    return diff / (w * h)


def assert_regions_differ(rows_a, rows_b, x=0, y=0, w=GB_WIDTH, h=GB_HEIGHT,
                          min_ratio=0.01, msg=""):
    ratio = region_diff_ratio(rows_a, rows_b, x, y, w, h)
    assert ratio >= min_ratio, (
        f"expected visual change >= {min_ratio:.3f} in ({x},{y},{w},{h}), "
        f"got {ratio:.4f}" + (f" ({msg})" if msg else "")
    )
    return ratio


def assert_regions_equal(rows_a, rows_b, x=0, y=0, w=GB_WIDTH, h=GB_HEIGHT, msg=""):
    ratio = region_diff_ratio(rows_a, rows_b, x, y, w, h)
    assert ratio == 0.0, (
        f"expected identical region ({x},{y},{w},{h}), got diff={ratio:.4f}"
        + (f" ({msg})" if msg else "")
    )
