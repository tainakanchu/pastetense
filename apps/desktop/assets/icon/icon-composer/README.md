# Icon Composer layers (macOS 26 Liquid Glass)

Flat layers, bottom → top. The background fill lives in `../pastetense.icon/icon.json`.

| File | Content |
|---|---|
| `1-cut-wall.png` | the cut as one layer: magenta wall + a translucent dark floor shade (works on light and dark backgrounds) |
| `3-strokes.svg` | history lines + rewind arrow |

`../pastetense.icon` was written by hand (icon.json + these SVGs in `Assets/`). Open it in Icon Composer to fine-tune; CI compiles it with `actool` on macOS and uploads the result as the `liquid-glass-icon` artifact.
