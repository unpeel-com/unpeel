#!/bin/bash
# Re-export the app icons and menu bar template from the shared mark (macOS, ffmpeg).
# Icon Composer supplies the Mac background and optional dev dot at build time.
# iOS requires a flat RGB image. Neither source should have pre-rounded corners.
set -euo pipefail
cd "$(dirname "$0")"
resources=../native/UnpeelNative/Sources/UnpeelNative/Resources
mac=$resources/AppIcon.png
ios=../ios/UnpeelIOS/App/Assets.xcassets/AppIcon.appiconset

# The menu bar uses the complete, single-color silhouette without the tile.
scout=$(sed -n '/<g id="scout"/,/<\/g>/p' AppIcon.svg)
[[ -n "$scout" ]] || { echo "Missing Scout artwork in AppIcon.svg" >&2; exit 1; }
cat > "$resources/MenuBarMark.svg" <<EOF
<svg xmlns="http://www.w3.org/2000/svg" width="20" height="18" viewBox="-60 -54 120 108">
  <g transform="rotate(13)">
$scout
  </g>
</svg>
EOF

sips -s format png AppIcon.svg --out "$mac"
# Match the dark fill in build-app.sh. Both iOS appearances use this artwork.
ffmpeg -loglevel error -y -i "$mac" -filter_complex \
  "color=c=0x09090c:s=1024x1024,format=rgb24[base];[base][0:v]overlay=format=rgb,format=rgb24" \
  -frames:v 1 -update 1 "$ios/AppIcon-1024.png"
