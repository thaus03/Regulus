#!/usr/bin/env bash
set -euo pipefail

version=${1:?usage: bash packaging/linux/build.sh VERSION OUTPUT_DIR}
output=${2:?missing output directory}
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]]
mkdir -p -- "$output"
output=$(realpath -- "$output")
cd -- "$(dirname -- "$0")/../.."

metadata=$(cargo metadata --locked --no-deps --format-version=1)
target_dir=$(jq -er '.target_directory' <<< "$metadata")
[[ "$version" == "$(jq -er '.packages[] | select(.name == "regulus-ui") | .version' <<< "$metadata")" ]]
cargo build --locked --release --no-default-features -p regulus-ui --bin regulus
cargo deb --locked --no-build --no-strip -p regulus-ui --output "$output/regulus_${version}-1_amd64.deb"

staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT
install -Dm644 LICENSE "$staging/AppDir/usr/share/doc/regulus/LICENSE"
export APPIMAGE_EXTRACT_AND_RUN=1
export LDAI_NO_APPSTREAM=1
export LDAI_OUTPUT="$output/Regulus-${version}-x86_64.AppImage"
export LDAI_VERSION="$version"
export LDAI_RUNTIME_FILE
LDAI_RUNTIME_FILE="$(dirname "$(command -v linuxdeploy-x86_64.AppImage)")/runtime-x86_64"
linuxdeploy-x86_64.AppImage \
    --appdir "$staging/AppDir" \
    --executable "$target_dir/release/regulus" \
    --library /usr/lib/x86_64-linux-gnu/libxkbcommon.so.0 \
    --library /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 \
    --desktop-file "$PWD/packaging/linux/regulus.desktop" \
    --icon-file "$PWD/crates/regulus-ui/assets/icons/regulus.svg" \
    --output appimage
