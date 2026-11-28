"""Draws the application icon's .ico from the design, with Pillow.

    python dev/icon.py

The design is the two SVGs in crates/imapbro-app/assets/icon/: a detailed
drawing for large sizes and a simplified one for small sizes. They are plain
shapes, so this script redraws them rather than depend on an SVG renderer;
if the SVGs change, change the numbers here to match. The result,
crates/imapbro-app/assets/icon/imapbro.ico, is checked in: building the app
needs no Python.
"""

from pathlib import Path

from PIL import Image, ImageDraw

BLUE = (0x2F, 0x5F, 0xD0, 255)
WHITE = (255, 255, 255, 255)
# Each size is drawn this many times larger and scaled down, for smooth edges.
OVERSAMPLE = 8


def stroke(draw, points, width, colour, scale):
    """A polyline with round caps and joins, as the SVG's strokes have."""
    scaled = [(x * scale, y * scale) for x, y in points]
    draw.line(scaled, fill=colour, width=round(width * scale), joint="curve")
    radius = width * scale / 2
    for x, y in scaled:
        draw.ellipse((x - radius, y - radius, x + radius, y + radius), fill=colour)


def rounded(draw, x, y, width, height, radius, colour, scale):
    draw.rounded_rectangle(
        (x * scale, y * scale, (x + width) * scale, (y + height) * scale),
        radius=radius * scale,
        fill=colour,
    )


def large(size):
    """imapbro-v3b-ikona.svg: a filing cabinet of two envelopes, on 512."""
    pixels = size * OVERSAMPLE
    scale = pixels / 512
    image = Image.new("RGBA", (pixels, pixels), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    rounded(draw, 0, 0, 512, 512, 112, BLUE, scale)
    rounded(draw, 150, 400, 44, 34, 10, WHITE, scale)
    rounded(draw, 318, 400, 44, 34, 10, WHITE, scale)
    rounded(draw, 116, 74, 280, 338, 32, WHITE, scale)
    draw.line(
        [(116 * scale, 243 * scale), (396 * scale, 243 * scale)],
        fill=BLUE,
        width=round(14 * scale),
    )
    stroke(draw, [(164, 116), (256, 180), (348, 116)], 26, BLUE, scale)
    stroke(draw, [(164, 285), (256, 349), (348, 285)], 26, BLUE, scale)
    return image.resize((size, size), Image.LANCZOS)


def small(size):
    """imapbro-v3b-ikona-mala.svg: the same without the feet, on 32."""
    pixels = size * OVERSAMPLE
    scale = pixels / 32
    image = Image.new("RGBA", (pixels, pixels), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    rounded(draw, 0, 0, 32, 32, 7, BLUE, scale)
    rounded(draw, 7.5, 4, 17, 23, 2.2, WHITE, scale)
    draw.line(
        [(7.5 * scale, 15.5 * scale), (24.5 * scale, 15.5 * scale)],
        fill=BLUE,
        width=round(1.3 * scale),
    )
    stroke(draw, [(10.6, 7), (16, 10.8), (21.4, 7)], 1.9, BLUE, scale)
    stroke(draw, [(10.6, 18.6), (16, 22.4), (21.4, 18.6)], 1.9, BLUE, scale)
    return image.resize((size, size), Image.LANCZOS)


def main():
    out = Path(__file__).resolve().parent.parent / "crates/imapbro-app/assets/icon"
    # The simplified drawing up to 48 pixels, the detailed one above.
    images = [small(size) for size in (16, 20, 24, 32, 40, 48)]
    images += [large(size) for size in (64, 96, 128, 256)]
    biggest = images[-1]
    biggest.save(
        out / "imapbro.ico",
        format="ICO",
        append_images=images[:-1],
        sizes=[(image.width, image.height) for image in images],
    )
    print(f"wrote {out / 'imapbro.ico'} with {len(images)} sizes")


if __name__ == "__main__":
    main()
