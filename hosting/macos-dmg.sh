#!/bin/bash
# Package an existing Apple Silicon Nix build for local macOS testing.
set -euo pipefail

if [[ ( $# != 2 && $# != 3 ) || $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    echo 'Usage on Apple Silicon: bash hosting/macos-dmg.sh NIX_PACKAGE OUTPUT.dmg [BUILDER_ARCHIVE_DIRECTORY]' >&2
    exit 2
fi

package=$1
output=$2
[[ $output == *.dmg && ! -e $output && ! -L $output ]]
binary=$package/bin/control
[[ -x $binary && $(lipo -archs "$binary") == arm64 ]]

work=$(mktemp -d)
staging=$work/files
mount_dir=$work/mount
mounted=false
cleanup() {
    if "$mounted" && ! hdiutil detach "$mount_dir" >/dev/null; then
        printf 'Could not detach the scratch image at %s\n' "$mount_dir" >&2
        return
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir "$staging" "$mount_dir"
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
contents=$staging/Control.app/Contents
resources=$contents/Resources
mkdir -p "$contents/MacOS" "$resources"
install -m 755 "$binary" "$contents/MacOS/control"
install -m 755 "$here/macos-launch.sh" "$contents/MacOS/launch-control"
install -m 644 "$here/macos-node-env.sh" "$resources/node-env.sh"
install -m 755 "$here/macos-setup-workers.sh" "$resources/setup-workers"
install -m 755 "$here/macos-install-cli.command" "$resources/install-cli"
install -m 644 "$here/setup-image-pins.sh" "$resources"
if [[ $# == 3 ]]; then
    builder_archive=$3
else
    builder_archive="$work/builder"
    bash "$here/macos-builder-image.sh" "$builder_archive"
fi
install -m 644 "$builder_archive/builder.tar.xz" "$builder_archive/builder.sha256" "$builder_archive/builder.tag" "$resources"
builder_checksum=$(shasum -a 256 "$resources/builder.tar.xz")
test "${builder_checksum%% *}" = "$(cat "$resources/builder.sha256")"
revision=$("$binary" --version --json | ruby -rjson -e 'j = JSON.parse(STDIN.read); abort "Expected a committed build" if j["dirty"] || j.fetch("revision") !~ /\A[0-9a-f]{40}\z/; puts j["revision"]')
git -C "$here/.." archive "$revision" | gzip -n > "$resources/control-source.tar.gz"

iconset="$staging/Control.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$here/macos-icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$here/macos-icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$resources/Control.icns"
rm -r "$iconset"
cp "$resources/Control.icns" "$staging/.VolumeIcon.icns"

# Nix's Darwin toolchain records a load command for its Apple libiconv.
# Control imports no symbols from it. Use the matching system install name
# and fail closed if a later Control binary starts depending on its symbols.
iconv=$(otool -L "$binary" | awk '$1 ~ /^\/nix\/store\/.+\/lib\/libiconv\.2\.dylib$/ { print $1 }')
imports=$(nm -um "$binary")
if [[ -z $iconv || $imports == *iconv* ]]; then
    echo 'Unexpected libiconv linkage. Review the Darwin package before distribution.' >&2
    exit 1
fi
install_name_tool -change "$iconv" /usr/lib/libiconv.2.dylib "$contents/MacOS/control"
if ! otool -L "$contents/MacOS/control" | awk 'NR > 1 && $1 !~ /^(\/usr\/lib\/|\/System\/Library\/)/ { failed = 1 } END { exit failed }'; then
    echo 'The app still links to a non-system library.' >&2
    exit 1
fi

cat > "$contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>launch-control</string>
    <key>CFBundleIdentifier</key><string>dev.control.preview</string>
    <key>CFBundleIconFile</key><string>Control.icns</string>
    <key>CFBundleName</key><string>Control</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
</dict>
</plist>
PLIST
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$contents/MacOS/control"
codesign --force --sign - "$staging/Control.app"
codesign --verify --deep --strict "$staging/Control.app"
env -i PATH=/usr/bin:/bin "$contents/MacOS/control" --version --json
env -i PATH=/usr/bin:/bin "$resources/setup-workers" --help
cp "$here/macos-preview.txt" "$staging/Read me.txt"
install -m 755 "$resources/install-cli" "$staging/Install Control CLI.command"
ln -s /Applications "$staging/Applications"
hdiutil create -volname 'Control Preview' -srcfolder "$staging" -format UDRW "$work/Control.dmg"
hdiutil attach -nobrowse -noautoopen -mountpoint "$mount_dir" "$work/Control.dmg" >/dev/null
mounted=true
SetFile -a C "$mount_dir"
cp "$here/macos-cli-icon.png" "$work/cli-icon.png"
sips -i "$work/cli-icon.png" >/dev/null
cli_installer="$mount_dir/Install Control CLI.command"
cat "$work/cli-icon.png/..namedfork/rsrc" > "$cli_installer/..namedfork/rsrc"
SetFile -a C "$cli_installer"
hdiutil detach "$mount_dir" >/dev/null
mounted=false
hdiutil convert "$work/Control.dmg" -format UDZO -o "$output"
hdiutil verify "$output"
