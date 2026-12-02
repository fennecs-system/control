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
mkdir -p "$contents/MacOS" "$contents/Frameworks"
install -m 755 "$binary" "$contents/MacOS/control"

# The current Darwin package has one non-system dependency and its reexport.
# Fail on a changed dependency layout before attempting to sign the bundle.
iconv=$(otool -L "$binary" | awk '$1 ~ /^\/nix\/store\/.+\/lib\/libiconv\.2\.dylib$/ { print $1 }')
if [[ -z $iconv || ! -f $iconv ]]; then
    echo 'Expected the Nix libiconv dependency. Review the Darwin package linkage.' >&2
    exit 1
fi
charset=$(otool -L "$iconv" | awk '$1 ~ /^\/nix\/store\/.+\/lib\/libcharset\.1\.dylib$/ { print $1 }')
[[ -n $charset && -f $charset ]]
install -m 755 "$iconv" "$contents/Frameworks/libiconv.2.dylib"
install -m 755 "$charset" "$contents/Frameworks/libcharset.1.dylib"
install_name_tool -change "$iconv" '@executable_path/../Frameworks/libiconv.2.dylib' "$contents/MacOS/control"
install_name_tool -id '@loader_path/libiconv.2.dylib' -change "$charset" '@loader_path/libcharset.1.dylib' "$contents/Frameworks/libiconv.2.dylib"
install_name_tool -id '@loader_path/libcharset.1.dylib' "$contents/Frameworks/libcharset.1.dylib"
if otool -L "$contents/MacOS/control" "$contents/Frameworks/"*.dylib | grep -q '/nix/store/'; then
    echo 'The app still links to the Nix store.' >&2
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
codesign --force --sign - "$contents/Frameworks/"*.dylib
codesign --force --sign - "$staging/Control.app"
codesign --verify --deep --strict "$staging/Control.app"
env -i PATH=/usr/bin:/bin "$contents/MacOS/control" --version --json
cp "$(dirname "$0")/macos-preview.txt" "$staging/Read me.txt"
ln -s /Applications "$staging/Applications"
hdiutil create -volname 'Control Preview' -srcfolder "$staging" -format UDZO "$output"
hdiutil verify "$output"
