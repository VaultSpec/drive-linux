#!/usr/bin/env bash
# Builds dist/vaultspec-drive_<version>_amd64.deb: the release binary, the desktop entry and the icons.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
scripts/cargo.sh build --release
mkdir -p dist
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD":/app:ro -v "$PWD/dist":/out -e VERSION="$version" vaultspec-drive-gtk-build sh -euc '
root=$(mktemp -d)/pkg
install -Dm755 /app/target/release/vaultspec-drive "$root/usr/bin/vaultspec-drive"
install -Dm644 /app/data/me.vaultspec.Drive.desktop "$root/usr/share/applications/me.vaultspec.Drive.desktop"
for s in 32 64 128 256 512; do
  install -Dm644 /app/data/icons/$s.png "$root/usr/share/icons/hicolor/${s}x${s}/apps/me.vaultspec.Drive.png"
done
install -Dm644 /app/data/icons/me.vaultspec.Drive.svg "$root/usr/share/icons/hicolor/scalable/apps/me.vaultspec.Drive.svg"
install -Dm644 /app/LICENSE "$root/usr/share/doc/vaultspec-drive/copyright"
size=$(du -sk "$root/usr" | cut -f1)
mkdir -p "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: vaultspec-drive
Version: $VERSION
Architecture: amd64
Maintainer: VaultSpec <support@vaultspec.in>
Installed-Size: $size
Depends: libc6 (>= 2.39), libgcc-s1, libglib2.0-0t64 | libglib2.0-0, libpango-1.0-0, libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.5), libdbus-1-3
Recommends: gnome-keyring | kwalletmanager
Section: utils
Priority: optional
Homepage: https://vaultspec.in
Description: VaultSpec Drive for Linux (GTK 4 and libadwaita)
 End-to-end encrypted files on the shared VaultSpec Drive core. Browse,
 upload, open and share your drive, and keep a folder on this computer in
 sync with it. Files are encrypted before they leave the computer.
CONTROL
printf "#!/bin/sh\nset -e\ncommand -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t /usr/share/icons/hicolor || true\ncommand -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true\n" > "$root/DEBIAN/postinst"
cp "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
chmod 755 "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
dpkg-deb --root-owner-group -Zxz --build "$root" /out/vaultspec-drive_${VERSION}_amd64.deb >/dev/null
'
echo "dist/vaultspec-drive_${version}_amd64.deb"
