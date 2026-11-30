#!/bin/sh
# Собрать DMG для macOS: packaging/build-dmg.sh [версия]
# Нужны: cargo, hdiutil (в macOS по умолчанию). Иконка — packaging/icon.png.
set -e
cd "$(dirname "$0")/.."
VERSION="$1"
[ -n "$VERSION" ] || VERSION=$(awk -F'"' '/^version/ {print $2; exit}' Cargo.toml)
APP=Nodus.app
rm -rf target/package && mkdir -p "target/package/$APP/Contents/MacOS" "target/package/$APP/Contents/Resources"
cargo build --locked --release
cp target/release/nodus "target/package/$APP/Contents/MacOS/nodus"
cp target/release/nodus-relay "target/package/$APP/Contents/MacOS/nodus-relay"
# Иконка: PNG → icicon через icontool нет — оставляем PNG (Finder покажет стандартную).
cp packaging/icon.png "target/package/$APP/Contents/Resources/icon.png"
cat > "target/package/$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Nodus</string>
  <key>CFBundleDisplayName</key><string>Nodus</string>
  <key>CFBundleIdentifier</key><string>io.nodus.nodus</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleExecutable</key><string>nodus</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Голосовые сообщения и звонки</string>
</dict></plist>
PLIST
hdiutil create -quiet -volname "Nodus $VERSION" -srcdir "target/package" -ov -format UDZO "target/nodus-$VERSION.dmg"
echo "готово: target/nodus-$VERSION.dmg"
