#!/bin/bash
# Локальная отладочная сборка. Работа не затрагивает каталог релизов.
set -euo pipefail
cd "$(dirname "$0")"
if [[ "$(uname -s)" != Darwin ]]; then
    echo "ERR-IG-024: для запуска нужен Mac." >&2
    exit 1
fi
if ! command -v cargo >/dev/null && [[ -f "$HOME/.cargo/env" ]]; then
    source "$HOME/.cargo/env"
fi
cargo build --locked --target-dir target
bundle="$PWD/target/debug/Eidolon.app"
contents="$bundle/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
cp target/debug/lineage2-ig "$contents/MacOS/Eidolon.new"
mv -f "$contents/MacOS/Eidolon.new" "$contents/MacOS/Eidolon"
cat > "$contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>Eidolon</string>
    <key>CFBundleIdentifier</key><string>dev.eidolon.preview</string>
    <key>CFBundleName</key><string>Eidolon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleIconFile</key><string>Eidolon.icns</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
icon="../docs/branding/eidolon.png"
if [[ ! -f "$contents/Resources/Eidolon.icns" || "$icon" -nt "$contents/Resources/Eidolon.icns" ]]; then
    icons="$PWD/target/debug/Eidolon.iconset"
    mkdir -p "$icons"
    for size in 16 32 128 256 512; do
        sips -z "$size" "$size" "$icon" --out "$icons/icon_${size}x${size}.png" >/dev/null
        pixels=$((size * 2))
        sips -z "$pixels" "$pixels" "$icon" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns "$icons" -o "$contents/Resources/Eidolon.icns"
fi
codesign --force --sign - "$bundle"
open "$bundle"
