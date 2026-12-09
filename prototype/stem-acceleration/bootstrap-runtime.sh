#!/usr/bin/env bash
set -euo pipefail

# PROTOTYPE ONLY: unpack official Arch packages without modifying the host.
root="$(cd "$(dirname "$0")" && pwd)"
downloads="$root/downloads"
runtime="$root/runtime"
base="https://geo.mirror.pkgbuild.com/extra/os/x86_64"

mkdir -p "$downloads" "$runtime"

packages=(
  openvino-2026.5.0-1-x86_64.pkg.tar.zst
  intel-graphics-compiler-1%3A2.43.9-1-x86_64.pkg.tar.zst
  intel-compute-runtime-26.44.40734.8-1-x86_64.pkg.tar.zst
  openvino-intel-gpu-plugin-2026.5.0-1-x86_64.pkg.tar.zst
  python-openvino-telemetry-2026.5.1-1-any.pkg.tar.zst
  python-openvino-2026.5.0-1-x86_64.pkg.tar.zst
  clinfo-3.0.25.02.14-1-x86_64.pkg.tar.zst
)

for package in "${packages[@]}"; do
  archive="$downloads/${package//%3A/:}"
  curl --location --fail --show-error --continue-at - \
    "$base/$package" --output "$archive"
  bsdtar --extract --file "$archive" --directory "$runtime"
  touch "$archive.extracted"
done

touch "$runtime/.complete"
