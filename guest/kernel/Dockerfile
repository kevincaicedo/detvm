# syntax=docker/dockerfile:1
# Builds the guest kernel and its one module. The container cross-compiles to x86-64, so it
# runs at full speed on an ARM Mac too. Use guest/kernel/build.sh, which copies the result
# out. The build's context is guest/, so that it sees kernel/ and dst-kmod/.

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
COPY kernel/config.fragment kernel/check-config.sh /build/
RUN make tinyconfig \
    && ./scripts/kconfig/merge_config.sh -m .config /build/config.fragment \
    && make olddefconfig \
    && sh /build/check-config.sh /build/config.fragment .config

# A kernel records when, where and by whom it was built, and prints that at boot. Fixed
# values make the same sources give the same kernel, byte for byte. The kernel is input to
# the guest, and guest input has to be the same for everyone.
ENV KBUILD_BUILD_TIMESTAMP="Thu Jan  1 00:00:00 UTC 2026" \
    KBUILD_BUILD_VERSION=1 \
    KBUILD_BUILD_USER=detvm \
    KBUILD_BUILD_HOST=detvm
# A new BUILD_ID compiles again without downloading again. Use it to check that two builds
# give the same bytes.
ARG BUILD_ID=0
RUN : "build ${BUILD_ID}" && make -j"$(nproc)" vmlinux modules

# dst.ko, the guest's channel to the monitor. A module is tied to the kernel it was built
# against, so it is built here, against this tree, and nowhere else.
COPY dst-kmod /build/dst-kmod
RUN make M=/build/dst-kmod modules \
    && x86_64-linux-gnu-strip --strip-debug /build/dst-kmod/dst.ko

FROM scratch
COPY --from=build /build/linux/vmlinux /vmlinux
COPY --from=build /build/linux/.config /config
COPY --from=build /build/linux/System.map /System.map
COPY --from=build /build/dst-kmod/dst.ko /dst.ko
