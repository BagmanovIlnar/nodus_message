#!/bin/sh
# Собрать .deb для Linux (dpkg-deb): packaging/build-deb.sh [версия]
# Не проверялось на этой машине (сборка — macOS); CI Linux собирает бинарники.
set -e
cd "$(dirname "$0")/.."
VERSION="$1"
[ -n "$VERSION" ] || VERSION=$(awk -F'"' '/^version/ {print $2; exit}' Cargo.toml)
ARCH=$(uname -m); case "$ARCH" in x86_64) ARCH=amd64;; aarch64) ARCH=arm64;; esac
ROOT=target/deb/nodus
rm -rf target/deb && mkdir -p "$ROOT/usr/bin" "$ROOT/usr/share/applications" "$ROOT/usr/share/icons/hicolor/256x256/apps"
cargo build --locked --release
cp target/release/nodus target/release/nodus-relay "$ROOT/usr/bin/"
cp packaging/nodus.desktop "$ROOT/usr/share/applications/"
cp packaging/icon.png "$ROOT/usr/share/icons/hicolor/256x256/apps/nodus.png"
mkdir -p "$ROOT/DEBIAN"
cat > "$ROOT/DEBIAN/control" <<CTRL
Package: nodus
Version: $VERSION
Section: net
Priority: optional
Architecture: $ARCH
Depends: libasound2
Maintainer: Nodus <nodus@example.invalid>
Description: Децентрализованный мессенджер со сквозным шифрованием (MLS)
CTRL
dpkg-deb --build --root-owner-group "$ROOT" "target/nodus-$VERSION-$ARCH.deb"
echo "готово: target/nodus-$VERSION-$ARCH.deb"
