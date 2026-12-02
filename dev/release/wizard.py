"""Draws the installer's pictures from the app's mark, with Pillow.

    python dev/release/wizard.py

Inno Setup shows a tall picture on the first and the last page and a small
one in the corner of the others, and takes one of each for every scaling
of the screen from 100 to 250 per cent. The tall one is the mark in white
on the app's blue with the name below; the small one is the icon. The
shapes are those of dev/icon.py. The results, packaging/windows/wizard/,
are checked in: building the installer needs no Python.
"""

import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import icon  # noqa: E402

SCALES = (100, 125, 150, 175, 200, 225, 250)
# Sizes at 100 per cent.
TALL = (202, 386)
SMALL = 58
# The blue darkens a little towards the bottom.
TOP = (0x2F, 0x5F, 0xD0)
BOTTOM = (0x24, 0x4C, 0xAE)
WHITE = (255, 255, 255, 255)
NAME = "ImapBro"
# Segoe UI Semibold, which every Windows since Vista has.
FONT = "seguisb.ttf"


def mark(size):
    """The filing cabinet of dev/icon.py's large drawing, white on nothing,
    its lines cut out. Drawn on the same 512 grid."""
    pixels = size * icon.OVERSAMPLE
    scale = pixels / 512
    image = Image.new("RGBA", (pixels, pixels), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    clear = (0, 0, 0, 0)
    icon.rounded(draw, 150, 400, 44, 34, 10, WHITE, scale)
    icon.rounded(draw, 318, 400, 44, 34, 10, WHITE, scale)
    icon.rounded(draw, 116, 74, 280, 338, 32, WHITE, scale)
    draw.line([(116 * scale, 243 * scale), (396 * scale, 243 * scale)], fill=clear, width=round(14 * scale))
    icon.stroke(draw, [(164, 116), (256, 180), (348, 116)], 26, clear, scale)
    icon.stroke(draw, [(164, 285), (256, 349), (348, 285)], 26, clear, scale)
    return image.resize((size, size), Image.LANCZOS)


def tall(percent):
    width, height = (round(side * percent / 100) for side in TALL)
    image = Image.new("RGBA", (width, height))
    draw = ImageDraw.Draw(image)
    for y in range(height):
        share = y / (height - 1)
        colour = tuple(round(a + (b - a) * share) for a, b in zip(TOP, BOTTOM))
        draw.line([(0, y), (width, y)], fill=colour + (255,))
    side = round(width * 0.62)
    drawn = mark(side)
    top = round(height * 0.2)
    image.alpha_composite(drawn, ((width - side) // 2, top))
    font = ImageFont.truetype(FONT, round(width * 0.15))
    box = draw.textbbox((0, 0), NAME, font=font)
    draw.text(((width - (box[2] - box[0])) / 2 - box[0], top + side + round(height * 0.02)), NAME,
              font=font, fill=WHITE)
    return image.convert("RGB")


def small(percent):
    size = round(SMALL * percent / 100)
    return icon.large(size) if size >= 64 else icon.small(size)


def main():
    out = Path(__file__).resolve().parent.parent.parent / "packaging/windows/wizard"
    out.mkdir(parents=True, exist_ok=True)
    for percent in SCALES:
        tall(percent).save(out / f"large-{percent}.png")
        small(percent).save(out / f"small-{percent}.png")
    print(f"wrote {2 * len(SCALES)} pictures to {out}")


if __name__ == "__main__":
    main()
