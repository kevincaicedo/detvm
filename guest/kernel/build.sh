#!/bin/sh
# Builds the guest kernel in a container and writes it to guest/out/.
#
#   guest/kernel/build.sh
#
# Needs Docker. The first build downloads the kernel source (about 150 MB) and takes a few
# minutes. Later builds reuse the download, and only rebuild when the fragment changes.
set -eu

# Linux 6.18 is the long-term series of the reference box (design, section 5).
KERNEL_VERSION="${KERNEL_VERSION:-6.18.66}"
# The checksum kernel.org publishes for linux-6.18.66.tar.xz. Change both together.
KERNEL_SHA256="${KERNEL_SHA256:-ec20b4abccab56c0656ae93aa869d650b3436edb6a88cf557b66fb44911811a9}"

here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../out"
mkdir -p "$out"

docker build \
    --build-arg "KERNEL_VERSION=$KERNEL_VERSION" \
    --build-arg "KERNEL_SHA256=$KERNEL_SHA256" \
    --build-arg "BUILD_ID=${BUILD_ID:-0}" \
    --output "type=local,dest=$out/kernel-$KERNEL_VERSION" \
    "$here"

cp "$out/kernel-$KERNEL_VERSION/vmlinux" "$out/vmlinux"
if command -v sha256sum >/dev/null; then sum="$(sha256sum "$out/vmlinux")"; else sum="$(shasum -a 256 "$out/vmlinux")"; fi
echo "guest kernel: $out/vmlinux (Linux $KERNEL_VERSION, sha256 ${sum%% *})"
