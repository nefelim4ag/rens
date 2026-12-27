#!/bin/sh
# Builds target/Rens.app and target/Rens.dmg for macOS.
# Usage: scripts/bundle.sh
#   BIN=path        uses this program and does not build one
#   SIGN="Developer ID Application: ..."   signs for other computers. Without it the signature is only for this one.
# The notarization is a separate step: xcrun notarytool submit target/Rens.dmg --keychain-profile NAME --wait
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "${BIN:-}" ] || cargo build --release
work=$(mktemp -d "${TMPDIR:-/tmp}/rens-bundle.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
app="$work/Rens.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "${BIN:-target/release/rens}" "$app/Contents/MacOS/rens"
cp assets/app/rens.icns LICENSE NOTICE assets/LICENSE-freelens "$app/Contents/Resources/"
sed "s/VERSION/$version/" assets/app/Info.plist > "$app/Contents/Info.plist"
if [ -n "${SIGN:-}" ]; then
	codesign --force --options runtime --timestamp --sign "$SIGN" "$app"
else
	codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"
ln -s /Applications "$work/Applications"
hdiutil create -quiet -ov -volname Rens -srcfolder "$work" -format UDZO target/Rens.dmg
rm -rf target/Rens.app
mv "$app" target/Rens.app
du -sh target/Rens.app target/Rens.dmg
