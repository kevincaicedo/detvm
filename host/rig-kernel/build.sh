#!/bin/sh
# Builds the kernel of the QEMU test rig in a container and writes it to host/out/.
#
#   host/rig-kernel/build.sh
#
# The rig's kernel is Linux with the two parts of the detvm patch (host/patches) and KVM
# built in. Needs Docker. The first build takes a few minutes. A later one compiles again
# only when a patch or the configuration changed.
set -eu

# The same release as the guest kernel, so that one download serves both.
KERNEL_VERSION="${KERNEL_VERSION:-6.18.66}"
KERNEL_SHA256="${KERNEL_SHA256:-ec20b4abccab56c0656ae93aa869d650b3436edb6a88cf557b66fb44911811a9}"

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
out="$repo/host/out"
series="${KERNEL_VERSION%.*}"

# Docker sees one directory. It gets the files the build needs and nothing else.
context="$(mktemp -d)"
trap 'rm -rf "$context"' EXIT
cp "$here/Dockerfile" "$here/config.fragment" "$context/"
cp "$repo/guest/kernel/check-config.sh" "$context/"
# The two parts of the patch, in the order they apply.
for part in kvm-rdtsc-exit kvm-step-exit; do
    patch="$repo/host/patches/$part-$series.patch"
    [ -f "$patch" ] || { echo "rig kernel: no patch for Linux $series ($patch)" >&2; exit 2; }
    cp "$patch" "$context/$part.patch"
done

mkdir -p "$out"
docker build \
    --build-arg "KERNEL_VERSION=$KERNEL_VERSION" \
    --build-arg "KERNEL_SHA256=$KERNEL_SHA256" \
    --build-arg "BUILD_ID=${BUILD_ID:-0}" \
    --output "type=local,dest=$out/rig-kernel-$KERNEL_VERSION" \
    "$context"

cp "$out/rig-kernel-$KERNEL_VERSION/bzImage" "$out/rig-bzImage"
if command -v sha256sum >/dev/null; then sum="$(sha256sum "$out/rig-bzImage")"; else sum="$(shasum -a 256 "$out/rig-bzImage")"; fi
echo "rig kernel: $out/rig-bzImage (Linux $KERNEL_VERSION with the detvm patch, sha256 ${sum%% *})"
