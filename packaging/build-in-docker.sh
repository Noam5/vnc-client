#!/usr/bin/env bash
# Build the .deb inside Debian 12 so it runs on older systems too (glibc 2.36):
#   packaging/build-in-docker.sh [version]
# Output lands in dist/, owned by the calling user.
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
image=${IMAGE:-rust:1-bookworm}
mkdir -p "$repo/dist"

docker run --rm \
    -v "$repo:/in:ro" -v "$repo/dist:/out" \
    -e DEB_MAINTAINER -e VERSION="${1:-}" -e OWNER="$(id -u):$(id -g)" \
    "$image" bash -euc '
        apt-get update -qq
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
            cmake libx11-dev libxext-dev libxrandr-dev libxcursor-dev libxi-dev \
            libxfixes-dev libxss-dev libwayland-dev libxkbcommon-dev libgl-dev \
            desktop-file-utils >/dev/null
        mkdir /work && cd /in && tar --exclude=./rust/target --exclude=./dist -cf - . | tar -xf - -C /work
        out=$(/work/packaging/build-deb.sh $VERSION | tail -1)
        cp "$out" /out/ && chown "$OWNER" "/out/$(basename "$out")"
        echo "/out/$(basename "$out")"
    '
