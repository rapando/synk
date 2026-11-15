# Synk brand assets

The Synk logo: a chat bubble with a file going each way. These SVGs are the source
for every icon in the repository; `scripts/brand/render-icons.sh` (needs
`rsvg-convert`, `brew install librsvg`) regenerates the rasters and copies from them.

| File | What it is | Used for |
| --- | --- | --- |
| `synk-icon.svg` | The app icon: bubble and arrows on the dark rounded tile | macOS app icon (64 px and up), Android legacy launcher icons, `apple-touch-icon.png` |
| `synk-icon-small.svg` | Same tile for 32 px and below: thicker strokes (bubble 6, arrows 8), larger arrowheads, slightly larger bubble, no inner border | macOS 16/32 px icons, favicons, admin dashboard icon |
| `synk-mark.svg` | Bubble and arrows only, transparent, cropped with even padding | Next to the "Synk" wordmark on dark surfaces (download page, invite page); Android adaptive-icon foreground (same path data) |
| `synk-mark-mono.svg` | One-colour white outline of the bubble and both arrows (small-variant geometry) | Android 13 themed icon and notification icon (vector drawables, same path data), macOS menu-bar template image |

Colours (the app's tokens): tile gradient `#18223A` → `#0B0F17`, bubble fill
`#1E293B`, bubble and outgoing arrow cyan `#22D3EE`, incoming arrow green `#34D399`.
Android's adaptive-icon background is the solid `#0B0F17`.

Do not recolour, restyle, or redraw the mark; change these files and re-run the
script instead. The Android vector drawables in
`app/android/app/src/main/res/drawable/` (`ic_launcher_foreground`,
`ic_launcher_monochrome`, `ic_stat_synk`) copy the path data by hand, so update them
too when a path changes.
