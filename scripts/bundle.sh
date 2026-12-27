#!/bin/sh
# Builds target/k8r.app and target/k8r.dmg for macOS.
# Usage: scripts/bundle.sh
#   BIN=path        uses this program and does not build one
#   SIGN="Developer ID Application: ..."   signs for other computers. Without it the signature is only for this one.
# The notarization is a separate step: xcrun notarytool submit target/k8r.dmg --keychain-profile NAME --wait
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "${BIN:-}" ] || cargo build --release
work=$(mktemp -d "${TMPDIR:-/tmp}/k8r-bundle.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
app="$work/k8r.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "${BIN:-target/release/k8r}" "$app/Contents/MacOS/k8r"
cp assets/app/k8r.icns NOTICE assets/LICENSE-freelens "$app/Contents/Resources/"
sed "s/VERSION/$version/" assets/app/Info.plist > "$app/Contents/Info.plist"
if [ -n "${SIGN:-}" ]; then
	codesign --force --options runtime --timestamp --sign "$SIGN" "$app"
else
	codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"
ln -s /Applications "$work/Applications"
hdiutil create -quiet -ov -volname k8r -srcfolder "$work" -format UDZO target/k8r.dmg
rm -rf target/k8r.app
mv "$app" target/k8r.app
du -sh target/k8r.app target/k8r.dmg
