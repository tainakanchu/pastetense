#!/usr/bin/env bash
# Regenerates every app/tray icon from the SVG sources in assets/icon/.
# Usage (from apps/desktop): bash scripts/gen-icons.sh
# Needs: rsvg-convert (librsvg), python3 + Pillow, pnpm deps installed.
#
#   icon.svg / icon-dark.svg  1024 master (light / dark appearance)
#   icon-32.svg, icon-16.svg  hand-tuned small sizes (3 rows, solid magenta notch)
#   glyph.svg, glyph-16.svg   macOS menu-bar template glyph (@2x 32 px / @1x 16 px)
set -euo pipefail
cd "$(dirname "$0")/.."
A=assets/icon
I=src-tauri/icons
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

rsvg-convert -w 1024 -h 1024 "$A/icon.svg" -o app-icon.png
pnpm tauri icon app-icon.png -o "$TMP/out" >/dev/null 2>&1
for f in 32x32.png 64x64.png 128x128.png 128x128@2x.png icon.png; do cp "$TMP/out/$f" "$I/$f"; done

# Small sizes: replace the downscaled master with the hand-tuned artwork.
rsvg-convert -w 16 -h 16 "$A/icon-16.svg" -o "$TMP/s16.png"
rsvg-convert -w 32 -h 32 "$A/icon-32.svg" -o "$TMP/s32.png"
rsvg-convert -w 24 -h 24 "$A/icon-32.svg" -o "$TMP/s24.png"
cp "$TMP/s32.png" "$I/32x32.png"
python3 - "$TMP" "$I" <<'PY'
import sys
from PIL import Image
tmp, out = sys.argv[1:]
master = Image.open("app-icon.png").convert("RGBA")
def big(n): return master.resize((n, n), Image.LANCZOS)
small = {n: Image.open(f"{tmp}/s{n}.png").convert("RGBA") for n in (16, 24, 32)}
ico = [small[16], small[24], small[32], big(48), big(64), big(256)]
ico[-1].save(f"{out}/icon.ico", sizes=[im.size for im in ico], append_images=ico[:-1])
# icns written by hand: Pillow omits the 16/32 @1x slots (icp4/icp5), where the hand-tuned art matters most.
import io, struct
def png(im):
    b = io.BytesIO(); im.save(b, "PNG"); return b.getvalue()
slots = [(b"icp4", small[16]), (b"icp5", small[32]), (b"ic11", small[32]), (b"icp6", big(64)),
         (b"ic12", big(64)), (b"ic07", big(128)), (b"ic13", big(256)), (b"ic08", big(256)),
         (b"ic14", big(512)), (b"ic09", big(512)), (b"ic10", master)]
body = b"".join(t + struct.pack(">I", 8 + len(d)) + d for t, d in ((t, png(im)) for t, im in slots))
with open(f"{out}/icon.icns", "wb") as f:
    f.write(b"icns" + struct.pack(">I", 8 + len(body)) + body)
PY

# Tray template: black on transparent, pixel-snapped per size.
rsvg-convert -w 16 -h 16 "$A/glyph-16.svg" -o "$I/tray-template.png"
rsvg-convert -w 32 -h 32 "$A/glyph.svg" -o "$I/tray-template@2x.png"
echo "icons regenerated in $I"
