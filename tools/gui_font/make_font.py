#!/usr/bin/env python3
"""Makes the GUI's built-in fonts, as Rust source: anti-aliased bitmaps, 4 bits of coverage to a pixel.

    tools/gui_font/make_font.py [FONT_DIRECTORY [RUSTFMT]] > kernel/gui/src/fonts/generated.rs

RUSTFMT is the toolchain's rustfmt, which lint holds the file to: what Bazel's `rustfmt_aspect` runs.

The fonts are DejaVu Sans and DejaVu Sans Bold, under the Bitstream Vera licence and in the public domain
(kernel/gui/src/fonts/LICENSE-DejaVu), rasterised by FreeType through Pillow, with its hinting. What's made is
checked in rather than made by Bazel, as that would need Pillow and the font on every machine that builds, and a
different FreeType would hint differently and change every golden image.
"""

import os
import subprocess
import sys

from PIL import Image, ImageDraw, ImageFont

ASCII = "".join(chr(c) for c in range(32, 127))
# Name, file, pixel size, the characters it has.
FONTS = [
    ("SANS_14", "DejaVuSans.ttf", 14, ASCII + "°"),
    ("SANS_BOLD_28", "DejaVuSans-Bold.ttf", 28, " +-.0123456789:%°CF"),
]


def glyph(font, ch):
    left, top, right, bottom = font.getbbox(ch)
    advance = round(font.getlength(ch))
    width, height = max(right - left, 0), max(bottom - top, 0)
    pixels = []
    if width and height:
        image = Image.new("L", (width, height), 0)
        ImageDraw.Draw(image).text((-left, -top), ch, font=font, fill=255)
        # Pillow's box is the line's, from the ascender down: only the ink is kept.
        ink = image.getbbox()
        if ink:
            image = image.crop(ink)
            left, top = left + ink[0], top + ink[1]
            width, height = image.size
            # Rounded to 16 levels, so that full coverage stays full.
            pixels = [(value * 15 + 127) // 255 for value in image.getdata()]
        else:
            width = height = 0
    else:
        width = height = 0
    return advance, left, top, width, height, pixels


def pack(pixels):
    """Two to a byte, the first in the high half, each glyph starting on a byte."""
    if len(pixels) % 2:
        pixels = pixels + [0]
    return [pixels[i] << 4 | pixels[i + 1] for i in range(0, len(pixels), 2)]


def emit(name, path, size, chars):
    font = ImageFont.truetype(path, size)
    ascent, descent = font.getmetrics()
    glyphs, bitmap = [], []
    # In order, for a binary search.
    for ch in sorted(chars):
        advance, left, top, width, height, pixels = glyph(font, ch)
        glyphs.append((ch, advance, left, top, width, height, len(bitmap)))
        bitmap += pack(pixels)
    out = [f"/// {os.path.basename(path)} at {size} pixels: {len(chars)} characters, {len(bitmap)} bytes of bitmap."]
    out.append(f"pub static {name}: Font = Font {{")
    out.append(f"    line_height: {ascent + descent},")
    out.append(f"    baseline: {ascent},")
    out.append("    glyphs: &[")
    for ch, advance, left, top, width, height, offset in glyphs:
        out.append(
            f"        Glyph {{ ch: {rust_char(ch)}, advance: {advance}, left: {left}, top: {top}, "
            f"width: {width}, height: {height}, offset: {offset} }},"
        )
    out.append("    ],")
    out.append("    bitmap: &[")
    for i in range(0, len(bitmap), 16):
        out.append("        " + " ".join(f"{b:#04x}," for b in bitmap[i : i + 16]))
    out.append("    ],")
    out.append("};")
    return "\n".join(out)


def rust_char(ch):
    if ch == "\\":
        return "'\\\\'"
    if ch == "'":
        return "'\\''"
    return f"'{ch}'"


def main():
    directory = sys.argv[1] if len(sys.argv) > 1 else "/usr/share/fonts/dejavu-sans-fonts"
    rustfmt = sys.argv[2] if len(sys.argv) > 2 else "rustfmt"
    out = [
        "// Made by tools/gui_font/make_font.py from DejaVu fonts: see LICENSE-DejaVu beside this. Don't edit.",
        "// @generated",
        "",
        "use crate::font::{Font, Glyph};",
    ]
    for name, file, size, chars in FONTS:
        out += ["", emit(name, os.path.join(directory, file), size, chars)]
    source = "\n".join(out) + "\n"
    formatted = subprocess.run(
        [rustfmt, "--edition", "2024", "--config", "max_width=120"],
        input=source,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    sys.stdout.write(formatted)


if __name__ == "__main__":
    main()
