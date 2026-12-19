#!/usr/bin/env bash
set -euo pipefail

tools=${1:?usage: bash packaging/linux/install-tools.sh TOOLS_DIRECTORY}
mkdir -p -- "$tools"
cd -- "$tools"

download() {
    local file=$1 url=$2 digest=$3
    curl --fail --silent --show-error --location --retry 3 --output "$file" "$url"
    printf '%s  %s\n' "$digest" "$file" | sha256sum --check --strict
}

download cargo-deb.deb \
    https://github.com/kornelski/cargo-deb/releases/download/v3.8.0/cargo-deb_3.8.0-1_amd64.deb \
    c6bd0a4affaa232814cc615b2597457f1d44fdfe1c8ebd643f3a491a1f244040
dpkg-deb --extract cargo-deb.deb .

download linuxdeploy-x86_64.AppImage \
    https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage \
    c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
download linuxdeploy-plugin-appimage-x86_64.AppImage \
    https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/1-alpha-20250213-1/linuxdeploy-plugin-appimage-x86_64.AppImage \
    992d502a248e14ab185448ddf6f6e7d25558cb84d4623c354c3af350c25fccb3
download runtime-x86_64 \
    https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
    2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
chmod +x linuxdeploy-x86_64.AppImage linuxdeploy-plugin-appimage-x86_64.AppImage
