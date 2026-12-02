#!/bin/bash
# Package an existing Apple Silicon Nix build for local macOS testing.
set -euo pipefail

if [[ $# != 2 || $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    echo 'Usage on Apple Silicon: bash hosting/macos-dmg.sh NIX_PACKAGE OUTPUT.dmg' >&2
    exit 2
fi

package=$1
output=$2
[[ $output == *.dmg && ! -e $output && ! -L $output ]]
binary=$package/bin/control
[[ -x $binary && $(lipo -archs "$binary") == arm64 ]]

staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT
contents=$staging/Control.app/Contents
mkdir -p "$contents/MacOS"
install -m 755 "$binary" "$contents/MacOS/control"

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
    <key>CFBundleExecutable</key><string>control</string>
    <key>CFBundleIdentifier</key><string>dev.control.preview</string>
    <key>CFBundleName</key><string>Control</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
</dict>
</plist>
PLIST
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$staging/Control.app"
codesign --verify --deep --strict "$staging/Control.app"
env -i PATH=/usr/bin:/bin "$contents/MacOS/control" --version --json
cp "$(dirname "$0")/macos-preview.txt" "$staging/Read me.txt"
ln -s /Applications "$staging/Applications"
hdiutil create -volname 'Control Preview' -srcfolder "$staging" -format UDZO "$output"
hdiutil verify "$output"
