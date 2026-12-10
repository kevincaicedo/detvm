#!/bin/sh
# Builds the server of InfinityDB, a database that is not part of this repository, as one
# static file for the guest, and writes it to guest/out/infinityd.
#
#   guest/infinity/build.sh <directory of an InfinityDB checkout>
#
# Needs the Rust toolchain that checkout names, with the target x86_64-unknown-linux-musl.
# Nothing is written into the checkout: the build's own files go to guest/out. After it,
# guest/redis/initramfs.sh also writes guest/out/infinity.cpio, the guest that runs
# guest/infinity/etc/infinity.plan.
set -eu

src="${1:?usage: build.sh <directory of an InfinityDB checkout>}"
here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../out"
mkdir -p "$out"
[ -f "$src/bins/infinityd/Cargo.toml" ] || {
    echo "guest infinity: $src is no InfinityDB checkout: it has no bins/infinityd" >&2
    exit 2
}

target="x86_64-unknown-linux-musl"
(cd "$src" && CARGO_TARGET_DIR="$out/infinity-build" \
    cargo build --quiet --release --locked -p infinityd --target "$target")
cp "$out/infinity-build/$target/release/infinityd" "$out/infinityd"
strip -s "$out/infinityd"

if command -v sha256sum >/dev/null; then sum="$(sha256sum "$out/infinityd")"; else sum="$(shasum -a 256 "$out/infinityd")"; fi
commit="$(cd "$src" && git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
dirty="$(cd "$src" && git status --porcelain 2>/dev/null | head -1)"
echo "guest infinity: $out/infinityd ($(wc -c < "$out/infinityd" | tr -d ' ') bytes, sha256 ${sum%% *})"
echo "guest infinity: built from commit $commit${dirty:+, with changes that are not committed}"
