#!/usr/bin/env bash
# Regenerate every raster icon (and the copied SVGs) from assets/brand/*.svg.
# Needs rsvg-convert (macOS: `brew install librsvg`). Run from anywhere:
#
#   scripts/brand/render-icons.sh
#
# Writes:
#   app/macos/Runner/Assets.xcassets/AppIcon.appiconset/app_icon_{16..1024}.png
#       tile at 824/1024 on a transparent canvas (macOS icon grid); 16 and 32 px
#       from synk-icon-small.svg
#   app/macos/Runner/Assets.xcassets/StatusBarIcon.imageset/status_icon{,@2x}.png
#       18 pt menu-bar template image from synk-mark-mono.svg
#   app/android/app/src/main/res/mipmap-*/ic_launcher{,_round}.png
#       legacy launcher icons (pre-Android 8); round = circle crop of the tile
#   site/ and deploy/www/: favicon.svg, favicon-32.png, apple-touch-icon.png, logo.svg
#   server/src/admin/favicon.svg
# The Android adaptive-icon layers and the notification icon are vector drawables
# written by hand from the same path data (app/android/app/src/main/res/drawable/).
set -euo pipefail

command -v rsvg-convert > /dev/null || {
  echo "rsvg-convert not found (brew install librsvg)" >&2
  exit 1
}

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
brand="$root/assets/brand"
icon="$brand/synk-icon.svg"
small="$brand/synk-icon-small.svg"
mark="$brand/synk-mark.svg"
mono="$brand/synk-mark-mono.svg"

work="$(mktemp -d "${TMPDIR:-/tmp}/synk-brand.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT

# render <svg> <px> <out> [background]: square PNG, no metadata.
render() {
  local args=(-w "$2" -h "$2" -o "$3")
  [ -n "${4:-}" ] && args+=(-b "$4")
  rsvg-convert "${args[@]}" "$1"
}

# A copy of a 100x100 tile SVG whose viewBox leaves a transparent margin so the tile
# covers 824/1024 of the canvas: 100 / 824 * 1024 = 124.272, margin 12.136.
macos_svg() {
  sed 's|viewBox="0 0 100 100"|viewBox="-12.136 -12.136 124.272 124.272"|' "$1" > "$2"
  grep -q 'viewBox="-12.136' "$2" || { echo "unexpected viewBox in $1" >&2; exit 1; }
}

# A circle-cropped copy of a 100x100 tile SVG (legacy round launcher icon). $1 is a
# file name next to $2: librsvg only loads images from the same directory.
round_svg() {
  {
    echo '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 100 100">'
    echo '<defs><clipPath id="c"><circle cx="50" cy="50" r="50"/></clipPath></defs>'
    echo "<image width=\"100\" height=\"100\" clip-path=\"url(#c)\" xlink:href=\"$1\"/>"
    echo '</svg>'
  } > "$2"
}

# --- macOS app icon ---------------------------------------------------------------
appicon="$root/app/macos/Runner/Assets.xcassets/AppIcon.appiconset"
macos_svg "$icon" "$work/macos.svg"
macos_svg "$small" "$work/macos-small.svg"
for px in 16 32; do
  render "$work/macos-small.svg" "$px" "$appicon/app_icon_$px.png"
done
for px in 64 128 256 512 1024; do
  render "$work/macos.svg" "$px" "$appicon/app_icon_$px.png"
done

# --- macOS menu-bar template image (18 pt) ----------------------------------------
status="$root/app/macos/Runner/Assets.xcassets/StatusBarIcon.imageset"
render "$mono" 18 "$status/status_icon.png"
render "$mono" 36 "$status/status_icon@2x.png"

# --- Android legacy launcher icons ------------------------------------------------
res="$root/app/android/app/src/main/res"
cp "$icon" "$work/icon.svg"
round_svg icon.svg "$work/round.svg"
for pair in mdpi:48 hdpi:72 xhdpi:96 xxhdpi:144 xxxhdpi:192; do
  density="${pair%%:*}"
  px="${pair##*:}"
  render "$icon" "$px" "$res/mipmap-$density/ic_launcher.png"
  render "$work/round.svg" "$px" "$res/mipmap-$density/ic_launcher_round.png"
done

# --- Web: download site, invite page, admin dashboard -----------------------------
for dir in "$root/site" "$root/deploy/www"; do
  cp "$small" "$dir/favicon.svg"
  cp "$mark" "$dir/logo.svg"
  render "$small" 32 "$dir/favicon-32.png"
  # iOS masks the icon itself; fill the corners so they never show black.
  render "$icon" 180 "$dir/apple-touch-icon.png" "#0B0F17"
done
cp "$small" "$root/server/src/admin/favicon.svg"

echo "Icons rendered from $brand"
