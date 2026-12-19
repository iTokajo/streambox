#!/usr/bin/env python3
"""Makes every icon file the app needs (needs Pillow: pip install pillow).

  scripts/make-icons.py --from art.png              # from your own square artwork (1024px is best)
  scripts/make-icons.py --letter F --color '#6e8bff' # a simple monogram

Writes assets/icon/: icon-{64,128,256,512,1024}.png, icon.ico (Windows),
icon.icns (macOS). The window icon is icon-256.png.
"""
import argparse
import os
import sys

from PIL import Image, ImageDraw, ImageFont

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "icon")


def monogram(letter: str, color: str, size: int = 1024) -> Image.Image:
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    # macOS-style squircle-ish rounded square with a margin.
    m = size * 0.08
    d.rounded_rectangle([m, m, size - m, size - m], radius=size * 0.2, fill=color)
    font = None
    for name in ("Helvetica.ttc", "Arial Bold.ttf", "DejaVuSans-Bold.ttf", "arialbd.ttf",
                 "/System/Library/Fonts/Helvetica.ttc", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                 "C:\\Windows\\Fonts\\arialbd.ttf"):
        try:
            font = ImageFont.truetype(name, int(size * 0.55))
            break
        except OSError:
            continue
    if font is None:
        font = ImageFont.load_default(size=int(size * 0.55))
    d.text((size / 2, size / 2), letter.upper()[:2], font=font, fill="white", anchor="mm")
    return img


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--from", dest="src")
    p.add_argument("--letter")
    p.add_argument("--color", default="#6e8bff")
    a = p.parse_args()
    if a.src:
        base = Image.open(a.src).convert("RGBA")
        side = min(base.size)
        base = base.crop(((base.width - side) // 2, (base.height - side) // 2,
                          (base.width + side) // 2, (base.height + side) // 2)).resize((1024, 1024), Image.LANCZOS)
    elif a.letter:
        base = monogram(a.letter, a.color)
    else:
        p.error("give --from <png> or --letter <X>")
    os.makedirs(OUT, exist_ok=True)
    for s in (64, 128, 256, 512, 1024):
        base.resize((s, s), Image.LANCZOS).save(os.path.join(OUT, f"icon-{s}.png"))
    base.save(os.path.join(OUT, "icon.ico"), sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
    base.save(os.path.join(OUT, "icon.icns"))
    print(f"icons written to {os.path.normpath(OUT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
