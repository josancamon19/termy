#!/bin/bash
# Build the normal app, with no automation socket, from a clean staging directory.
set -euo pipefail
cd "$(dirname "$0")/.."
case "$#:${1:-}" in
  0:|1:--install) install=yes ;;
  1:--build-only) install=no ;;
  *) echo "usage: $0 [--install | --build-only]" >&2; exit 2 ;;
esac
out="${CARGO_TARGET_DIR:-target}/release"
cargo build --locked --release --no-default-features --bin termy
work=$(mktemp -d "$out/termy.XXXXXX")
trap 'rm -rf "$work"' EXIT
app="$work/Termy.app"
icons="$work/Termy.iconset"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$icons"
cp "$out/termy" "$app/Contents/MacOS/termy"
version=$(awk -F'"' '/^version = / { print $2; exit }' Cargo.toml)
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.josancamon19.termy</string>
  <key>CFBundleDisplayName</key><string>Termy</string>
  <key>CFBundleName</key><string>Termy</string>
  <key>CFBundleExecutable</key><string>termy</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>Termy.icns</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>${GITHUB_RUN_NUMBER:-1}</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
for points in 16 32 128 256 512; do
  for scale in 1 2; do
    pixels=$((points * scale))
    suffix=""
    if [[ $scale == 2 ]]; then suffix="@2x"; fi
    sips -s format png -z "$pixels" "$pixels" site/termy.svg \
      --out "$icons/icon_${points}x${points}${suffix}.png" >/dev/null
  done
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/Termy.icns"
codesign --force --sign "${TERMY_SIGN_IDENTITY:--}" "$app"
codesign --verify --strict "$app"
"$app/Contents/MacOS/termy" --version
if "$app/Contents/MacOS/termy" --help | grep -q -- '--automation'; then
  echo 'Unexpected automation support in distribution build' >&2
  exit 1
fi
zip="Termy-$(uname -m).zip"
ditto -c -k --keepParent "$app" "$work/$zip"
# Finder opens a loose Unix executable in Terminal. Expose only the app bundle.
dmg="Termy-$(uname -m).dmg"
mkdir "$work/disk"
ditto "$app" "$work/disk/Termy.app"
ln -s /Applications "$work/disk/Applications"
hdiutil create -quiet -volname Termy -fs HFS+ -format UDZO -srcfolder "$work/disk" "$work/$dmg"
if [[ -e "$out/Termy.app" ]]; then mv "$out/Termy.app" "$work/previous.app"; fi
mv "$app" "$out/Termy.app"
for package in "$dmg" "$zip"; do
  mv "$work/$package" "$out/$package"
  (cd "$out" && shasum -a 256 "$package" > "$package.sha256")
done
echo "Built $out/$dmg and $out/$zip"
if [[ $install == yes ]]; then
  dest="$HOME/Applications/Termy.app"
  if [[ -e "$dest" || -L "$dest" ]]; then
    echo "Kept existing $dest. To update, quit Termy and replace it with $out/Termy.app in Finder."
    exit 0
  fi
  mkdir -p "$HOME/Applications"
  ditto "$out/Termy.app" "$dest"
  codesign --verify --strict "$dest"
  echo "Installed $dest. Open this app in Finder or drag it to the Dock."
fi
