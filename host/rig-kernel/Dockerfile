# syntax=docker/dockerfile:1
# Builds the kernel of the QEMU test rig: Linux with the detvm patch, and KVM built in. The
# container cross-compiles to x86-64, so it runs at full speed on an ARM Mac too. Use
# host/rig-kernel/build.sh, which copies the result out.
#
# The lines down to the download are those of guest/kernel/Dockerfile, word for word, so
# that Docker fetches the kernel source once for both.
FROM debian:trixie-slim AS build

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl xz-utils make bc bison flex perl python3 \
        gcc libc6-dev libelf-dev libssl-dev \
        gcc-x86-64-linux-gnu binutils-x86-64-linux-gnu \
    && rm -rf /var/lib/apt/lists/*

ARG KERNEL_VERSION
ARG KERNEL_SHA256
WORKDIR /build
RUN curl -fsSL --retry 3 -o linux.tar.xz \
        "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-${KERNEL_VERSION}.tar.xz" \
    && echo "sha256 of the download: $(sha256sum linux.tar.xz | cut -d' ' -f1)" \
    && echo "${KERNEL_SHA256}  linux.tar.xz" | sha256sum -c - \
    && tar -xf linux.tar.xz \
    && rm linux.tar.xz \
    && mv "linux-${KERNEL_VERSION}" linux

ENV ARCH=x86_64 CROSS_COMPILE=x86_64-linux-gnu-
WORKDIR /build/linux

RUN apt-get update && apt-get install -y --no-install-recommends patch \
    && rm -rf /var/lib/apt/lists/*

COPY kvm-rdtsc-exit.patch kvm-step-exit.patch config.fragment check-config.sh /build/
RUN patch -p1 --no-backup-if-mismatch < /build/kvm-rdtsc-exit.patch \
    && patch -p1 --no-backup-if-mismatch < /build/kvm-step-exit.patch

# The stock configuration for a PC, which has the console, the initramfs and the power-off
# that the rig needs, with what the fragment adds (KVM) and takes away (to build faster).
RUN make x86_64_defconfig \
    && ./scripts/kconfig/merge_config.sh -m .config /build/config.fragment \
    && make olddefconfig \
    && sh /build/check-config.sh /build/config.fragment .config

ENV KBUILD_BUILD_TIMESTAMP="Thu Jan  1 00:00:00 UTC 2026" \
    KBUILD_BUILD_VERSION=1 \
    KBUILD_BUILD_USER=detvm \
    KBUILD_BUILD_HOST=detvm

ARG BUILD_ID=0
RUN : "build ${BUILD_ID}" && make -j"$(nproc)" bzImage

FROM scratch
COPY --from=build /build/linux/arch/x86/boot/bzImage /bzImage
COPY --from=build /build/linux/.config /config
