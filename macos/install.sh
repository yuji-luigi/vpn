#!/bin/bash
set -euo pipefail

if [[ $# -eq 0 ]]; then
    out=""
elif [[ $# -eq 2 && $1 == --package ]]; then
    mkdir -p "$2"
    out="$(cd "$2" && pwd)"
else
    printf 'Usage: bash macos/install.sh [--package output-directory]\n' >&2
    exit 2
fi
cd "$(dirname "$0")/.."

arch=$(uname -m)
build=$(mktemp -d)
trap 'rm -rf -- "$build"' EXIT
app="$build/VPN Menu.app"
mkdir -p "$app/Contents/MacOS"
cp macos/Info.plist "$app/Contents/Info.plist"
CARGO_TARGET_DIR="$PWD/target" cargo build --locked --release
/usr/bin/install -m 755 target/release/vpn "$app/Contents/MacOS/vpn"
sdk=$(xcrun --sdk macosx --show-sdk-path)
xcrun swiftc -O -swift-version 6 -parse-as-library -sdk "$sdk" -target "$arch-apple-macosx13.0" \
    macos/VPNMenu.swift -o "$app/Contents/MacOS/VPNMenu"
codesign --force --sign - --identifier com.yuji-luigi.vpn.cli "$app/Contents/MacOS/vpn"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"

if [[ -n "$out" ]]; then
    /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$build/vpn-menu-macos-$arch.zip"
    /usr/bin/zip -q -j "$build/vpn-cli-macos-$arch.zip" "$app/Contents/MacOS/vpn"
    mv -f "$build/vpn-menu-macos-$arch.zip" "$build/vpn-cli-macos-$arch.zip" "$out/"
    printf 'Release ZIPs: %s\n' "$out"
else
    mkdir -p "$HOME/Applications"
    /usr/bin/ditto "$app" "$HOME/Applications/VPN Menu.app"
    printf 'Installed: %s\n' "$HOME/Applications/VPN Menu.app"
fi
