# Usage: python3 apps/desktop/scripts/gen-tray-template.py apps/desktop/src-tauri/icons  (needs Pillow)
# Generates the macOS tray template glyph: a clipboard with a hole punched through it.
import sys
from PIL import Image, ImageDraw

def glyph(px):
    S = 16  # supersample
    u = px * S / 32.0  # drawing units are a 32x32 grid
    im = Image.new("L", (px * S, px * S), 0)
    d = ImageDraw.Draw(im)
    R = lambda x0, y0, x1, y1: [x0 * u, y0 * u, x1 * u, y1 * u]
    # board
    d.rounded_rectangle(R(5.5, 6, 26.5, 30), radius=3.5 * u, fill=255)
    # gap around the clip
    d.rounded_rectangle(R(9, 1, 23, 11), radius=3 * u, fill=0)
    # clip
    d.rounded_rectangle(R(11, 2.5, 21, 9), radius=2 * u, fill=255)
    # the hole
    d.ellipse(R(11, 14.5, 21, 24.5), fill=0)
    a = im.resize((px, px), Image.LANCZOS)
    out = Image.new("RGBA", (px, px), (0, 0, 0, 0))
    out.putalpha(a)
    return out

dst = sys.argv[1]
glyph(16).save(f"{dst}/tray-template.png")
glyph(32).save(f"{dst}/tray-template@2x.png")

