#!/usr/bin/env bash
# Installs the pinned Trunk 0.22.3 (plans/phase-0-foundations.md) into
# target/tools/trunk-0.22.3/trunk (gitignored) and prints its version. The release tarball's sha256
# is pinned per host. A trunk on PATH is never used by the Makefile, so local builds and CI build with the same bundler.
set -euo pipefail
version=0.22.3
case "$(uname -s) $(uname -m)" in
  "Darwin arm64") triple=aarch64-apple-darwin; sha=776623d7dc86ee370eac8314d5ff1a09a63386cedd19005f768be20df34330b6 ;;
  "Linux x86_64") triple=x86_64-unknown-linux-gnu; sha=755255661b7742c87dcf7f966d71c5b0b36cc45ab937305f3a5d297c46f5e797 ;;
  *) echo "fetch-trunk: no pinned Trunk $version build for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac
root="$(cd "$(dirname "$0")/../.." && pwd)"
dest="$root/target/tools/trunk-$version"
if [ ! -x "$dest/trunk" ]; then
  mkdir -p "$dest"
  tgz="$dest/trunk.tar.gz"
  curl -fL --max-time 300 "https://github.com/trunk-rs/trunk/releases/download/v$version/trunk-$triple.tar.gz" -o "$tgz"
  got="$(shasum -a 256 "$tgz" | cut -d' ' -f1)"
  if [ "$got" != "$sha" ]; then
    echo "fetch-trunk: $tgz sha256 $got != pinned $sha" >&2
    rm -f "$tgz"
    exit 1
  fi
  tar -xzf "$tgz" -C "$dest"
  rm -f "$tgz"
fi
"$dest/trunk" --version
