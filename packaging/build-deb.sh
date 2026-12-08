#!/usr/bin/env bash
# Build a Debian package of the Rust client: packaging/build-deb.sh [version]
#
# Output: dist/vnc-client_<version>_<arch>.deb
# The binary is built with local paths remapped and symbols stripped, so the
# package carries no trace of the build machine's home directory.
set -euo pipefail
umask 022

repo=$(cd "$(dirname "$0")/.." && pwd)
version=${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/rust/Cargo.toml" | head -1)}
arch=$(dpkg --print-architecture)
maintainer=${DEB_MAINTAINER:-"vnc-client <vnc-client@invalid>"}

cd "$repo/rust"
export RUSTFLAGS="--remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$HOME/.rustup=/rustup --remap-path-prefix=$PWD=/src --remap-path-prefix=$HOME=/build"
# Setting CFLAGS overrides .cargo/config.toml's, so -std=gnu17 is repeated here.
# The bundled SDL2's PipeWire backend predates current PipeWire headers, which
# GCC 14+ rejects as incompatible pointer types; keep that a warning.
export CFLAGS="-std=gnu17 -Wno-error=incompatible-pointer-types -ffile-prefix-map=$HOME=/build -fdebug-prefix-map=$HOME=/build"
export CXXFLAGS="-ffile-prefix-map=$HOME=/build"
export CARGO_PROFILE_RELEASE_STRIP=symbols
cargo build --release --locked
bin="$repo/rust/target/release/vnc-client"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
stage="$work/pkg"
share="$stage/usr/share"

install -Dm755 "$bin" "$stage/usr/bin/vnc-client"

# Let the client write its own desktop entry and icons, into the staging tree.
# Its copy of the binary goes to a throwaway HOME, and the cache files the
# refresh step may leave behind belong to the system, not to this package.
HOME="$work/home" XDG_DATA_HOME= "$bin" --install --prefix "$share" >/dev/null
rm -f "$share/applications/mimeinfo.cache" "$share/icons/hicolor/icon-theme.cache"
sed -i 's|^Exec=.*|Exec=vnc-client|' "$share/applications/vnc-client.desktop"

install -Dm644 "$repo/README.md" "$share/doc/vnc-client/README.md"

installed_kb=$(du -sk "$stage" | cut -f1)
# The newest glibc symbol version the binary uses is its real floor.
glibc=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -1)
mkdir -p "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<EOF
Package: vnc-client
Version: $version
Section: net
Priority: optional
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $installed_kb
Depends: libc6 (>= $glibc), libgcc-s1
Recommends: libx11-6, libxext6, libxrandr2, libxcursor1, libxi6, libxfixes3, libxss1, libxkbcommon0, libwayland-client0, libwayland-cursor0, libwayland-egl1, libgl1, libdbus-1-3
Homepage: https://github.com/Noam5/vnc-client
Description: Small interactive VNC client
 Connects to a VNC server with a password, shows the remote desktop in a
 resizable window and forwards mouse and keyboard input. Supports VeNCrypt
 TLS with certificate pinning. SDL2 is linked in statically; the X11 or
 Wayland libraries it opens at run time are recommended.
EOF

mkdir -p "$repo/dist"
out="$repo/dist/vnc-client_${version}_${arch}.deb"
dpkg-deb --root-owner-group --build "$stage" "$out"
echo "$out"
