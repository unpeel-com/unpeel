#!/bin/bash
# Re-export both checked-in app icons from the shared mark (macOS, ffmpeg).
# Icon Composer supplies the Mac background and optional dev dot at build time.
# iOS requires a flat RGB image. Neither source should have pre-rounded corners.
set -euo pipefail
cd "$(dirname "$0")"
mac=../native/UnpeelNative/Sources/UnpeelNative/Resources/AppIcon.png
ios=../ios/UnpeelIOS/App/Assets.xcassets/AppIcon.appiconset

sips -s format png AppIcon.svg --out "$mac"
render_ios() {
  ffmpeg -loglevel error -y -i "$mac" -filter_complex \
    "color=c=$1:s=1024x1024,format=rgb24[base];[base][0:v]overlay=format=rgb,format=rgb24" \
    -frames:v 1 -update 1 "$ios/$2"
}
render_ios white AppIcon-1024.png
render_ios 0x09090c AppIcon-Dark-1024.png
