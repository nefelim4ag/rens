#!/bin/sh
# Installs the last release of Rens on a Mac with Apple Silicon, or updates Rens to it.
# Usage: curl -fsSL https://raw.githubusercontent.com/rvvg/rens/main/scripts/install-macos.sh | sh
#   Another folder: ... | sh -s -- ~/Applications
#   RENS_RELEASES=url   another place for the packages, for tests. The signature must be the same.
# macOS does not mark the files that curl downloads, so it opens the app without a question.
set -eu

fail() {
	echo "Rens was not installed: $1" >&2
	exit 1
}

cleanup() {
	[ ! -d "$work/image/Rens.app" ] || hdiutil detach -quiet -force "$work/image" || true
	# The script stopped between the two renames.
	[ -e "$app" ] || [ ! -e "$old" ] || mv "$old" "$app"
	rm -rf "${work:?}" "${new:?}"
}

main() {
	# SHA-1 of assets/app/signing.crt.
	signer=CA9F013B9F711E532B317019519457DE9E7D1B13
	releases=${RENS_RELEASES:-https://github.com/rvvg/rens/releases}
	folder=${1:-/Applications}
	[ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] || fail "it needs a Mac with Apple Silicon."
	folder=$(cd "$folder" 2>/dev/null && pwd) || fail "the folder $folder does not exist."
	[ -w "$folder" ] || fail "you cannot write to $folder. Add another folder to the command: sh -s -- ~/Applications"
	app=$folder/Rens.app new=$folder/.Rens.new.app old=$folder/.Rens.old.app
	! pgrep -f "^$app/Contents/MacOS/rens" >/dev/null || fail "quit Rens and run the command again."

	latest=$(curl -fsSLI --connect-timeout 20 -o /dev/null -w '%{url_effective}' "$releases/latest") || fail "GitHub does not answer."
	tag=${latest##*/}
	case $tag in v[0-9]*) ;; *) fail "there is no release at $releases." ;; esac
	dmg=Rens-${tag#v}-macos-arm64.dmg
	work=$(mktemp -d "${TMPDIR:-/tmp}/rens-install.XXXXXX")
	trap cleanup EXIT
	trap 'exit 1' HUP INT TERM

	echo "Downloading Rens ${tag#v}"
	for file in SHA256SUMS "$dmg"; do
		curl -fL --progress-bar --connect-timeout 20 -o "$work/$file" "$releases/download/$tag/$file" || fail "the download of $file failed."
	done
	(cd "$work" && grep " $dmg\$" SHA256SUMS >sum && shasum -a 256 -c sum >/dev/null 2>&1) || fail "the checksum of $dmg is wrong."

	mkdir "$work/image"
	hdiutil attach -quiet -nobrowse -readonly -mountpoint "$work/image" "$work/$dmg" || fail "the image $dmg does not open."
	rm -rf "$new"
	ditto "$work/image/Rens.app" "$new" || fail "the copy to $folder failed."
	codesign --verify --strict -R="identifier \"dev.rens.app\" and certificate leaf = H\"$signer\"" "$new" || fail "the app does not have the signature of Rens."

	rm -rf "$old"
	if [ -e "$app" ]; then
		mv "$app" "$old" || fail "macOS did not let this terminal replace the old app. See System Settings, Privacy & Security, App Management."
	fi
	mv "$new" "$app" || fail "the new app cannot be moved to $app."
	rm -rf "$old"
	echo "Rens ${tag#v} is in $folder"
}

main "$@"
