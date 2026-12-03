#!/bin/sh
# Builds this machine's three KVM modules again, from its own kernel's source, with the detvm
# patches. Nothing is installed and nothing is loaded: the modules are written to host/out/.
#
#   host/modules/build.sh            build the patched modules for the running kernel
#   host/modules/build.sh --stock    build them without the patches, to check the build: the
#                                    result must hold the same machine code, byte for
#                                    byte, as the modules the kernel came with
#
# The patches are the two in host/patches for the kernel's release, applied in this order:
# kvm-rdtsc-exit (the guest's time-stamp counter comes from the monitor) and kvm-step-exit
# (the monitor can run the guest one instruction at a time).
#
# Needs no root. Needs the kernel's headers (linux-headers-<release>), the compiler the
# kernel was built with, and about 2 GB of disk for the kernel source, which is fetched once
# with `apt-get download` and kept in .cache. Knows Ubuntu only.
#
# Then host/modules/load.sh, as root, swaps the running modules for these.
set -eu

stock=0
[ "${1:-}" = "--stock" ] && stock=1

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
kernel="$(uname -r)"
headers="/lib/modules/$kernel/build"
work="${DETVM_CACHE:-$repo/.cache}/host/$kernel"
out="$repo/host/out/modules-$kernel"
[ "$stock" = 1 ] && out="$out-stock"

say() { echo "kvm modules: $*" >&2; }
die() { say "$*"; exit 2; }

[ -f "$headers/Module.symvers" ] || die "no kernel headers at $headers. Install linux-headers-$kernel."
for tool in make gcc dpkg-deb dpkg-query apt-get patch modinfo objcopy zstd cmp; do
    command -v "$tool" >/dev/null || die "missing tool: $tool"
done

# The source package that this exact kernel was built from. Ubuntu names it after the
# upstream release and gives it the kernel package's version.
version="$(dpkg-query -W -f='${Version}' "linux-image-$kernel" 2>/dev/null)" \
    || die "linux-image-$kernel is not an installed package: only Ubuntu's kernels are known here"
package="linux-source-${kernel%%-*}"
series="$(sed -n 's/^VERSION = //p;s/^PATCHLEVEL = //p' "$headers/Makefile" | paste -sd.)"
patch_files=""
for change in kvm-rdtsc-exit kvm-step-exit; do
    patch_file="$repo/host/patches/$change-$series.patch"
    [ -f "$patch_file" ] || die "no patch for Linux $series ($patch_file)"
    patch_files="$patch_files $patch_file"
done

mkdir -p "$work"
deb="$work/${package}_${version}_all.deb"
if [ ! -f "$work/linux/Makefile" ]; then
    if [ ! -f "$deb" ]; then
        say "fetching $package $version"
        (cd "$work" && apt-get download "$package=$version" >&2)
    fi
    say "unpacking the kernel source (about 1.7 GB)"
    rm -rf "$work/linux.part"
    mkdir -p "$work/linux.part"
    dpkg-deb --fsys-tarfile "$deb" \
        | tar -xO "./usr/src/$package/$package.tar.bz2" \
        | tar -xj -C "$work/linux.part" --strip-components=1
    mv "$work/linux.part" "$work/linux"
fi
tree="$work/linux"

# The headers package holds what the kernel's own build left behind for building modules:
# the configuration, the generated headers, the list of symbols with their checksums, and
# the build's own tools. Laid over the source, it gives the tree the kernel was built in.
if [ ! -f "$tree/.detvm-prepared" ]; then
    say "laying the kernel's build state over the source"
    # Only real files are taken. The links in the headers lead to plain source, which the
    # tree already has.
    (cd "$headers/" && find . -type f) | while read -r file; do
        mkdir -p "$tree/$(dirname "$file")"
        cp --preserve=mode "$headers/$file" "$tree/$file"
    done
    touch "$tree/.detvm-prepared"
fi

# The files the patches touch are kept aside as they came, so that every build starts from
# the same source whatever the patches looked like last time.
pristine="$work/pristine"
# shellcheck disable=SC2086 # One word per patch file, and none of them has a space.
touched="$(sed -n 's|^+++ b/||p' $patch_files | sort -u)"
for file in $touched; do
    if [ ! -f "$pristine/$file" ]; then
        mkdir -p "$pristine/$(dirname "$file")"
        cp "$tree/$file" "$pristine/$file"
    fi
    cp "$pristine/$file" "$tree/$file"
done
if [ "$stock" = 0 ]; then
    for patch_file in $patch_files; do
        say "applying $(basename "$patch_file")"
        (cd "$tree" && patch -p1 --no-backup-if-mismatch -s < "$patch_file")
    done
fi

# The kernel's own build passed three things to make that its configuration file does not
# record, and each changes the code that comes out. They are passed again here. `--stock`
# checks that the result is the same.
#
# - The compiler under its full name, which is how the configuration names it.
# - CONFIG_DEBUG_SECTION_MISMATCH, which keeps the compiler from folding a function that
#   is called once into its caller.
# - The number Ubuntu gives this kernel's module interface: the 44 of 7.0.0-44.
compiler="$(sed -n 's/^CONFIG_CC_VERSION_TEXT="\([^ ]*\)gcc .*/\1/p' "$tree/.config")"
abi="$(echo "$kernel" | cut -d- -f2)"
say "building for $kernel"
make -C "$tree" M=arch/x86/kvm -j"$(nproc)" modules \
    CROSS_COMPILE="$compiler" \
    CONFIG_DEBUG_SECTION_MISMATCH=y \
    CFLAGS_MODULE="-DPKG_ABI=$abi" >&2

rm -rf "$out"
mkdir -p "$out"
for module in kvm kvm-intel kvm-amd; do
    cp "$tree/arch/x86/kvm/$module.ko" "$out/"
done

# A module says which kernel it was built for. It has to be this one.
want="$(modinfo -F vermagic kvm)"
for module in "$out"/*.ko; do
    have="$(modinfo -F vermagic "$module")"
    [ "$have" = "$want" ] || die "$(basename "$module") is for '$have', and this kernel wants '$want'"
done

if [ "$stock" = 1 ]; then
    # The check of the build: without the patch, each module must hold the same machine code
    # and the same data as the module the kernel came with. Then the source, the
    # configuration, the compiler and its options are the kernel's own, and the patched
    # modules differ from the shipped ones by the patch and by nothing else. (The text
    # constants are left out: they hold the names of source files, which are spelled
    # differently when one directory is built alone.)
    scratch="$(mktemp -d)"
    trap 'rm -rf "$scratch"' EXIT
    status=0
    for module in kvm kvm-intel kvm-amd; do
        shipped="$(modinfo -F filename "$module")"
        case "$shipped" in
            *.zst) zstd -dqf "$shipped" -o "$scratch/shipped.ko" ;;
            *.ko) cp "$shipped" "$scratch/shipped.ko" ;;
            *) die "do not know how to unpack $shipped" ;;
        esac
        for section in .text .init.text .exit.text .data; do
            objcopy -O binary --only-section="$section" "$scratch/shipped.ko" "$scratch/a"
            objcopy -O binary --only-section="$section" "$out/$module.ko" "$scratch/b"
            if cmp -s "$scratch/a" "$scratch/b"; then
                say "$module $section: $(wc -c < "$scratch/a") bytes, the same as the module in use"
            else
                say "$module $section: DIFFERS from the module in use"
                status=1
            fi
        done
    done
    [ "$status" = 0 ] || die "the build does not give back the kernel's own modules"
    exit 0
fi

sha256sum "$out"/*.ko >&2
say "done: $out"
say "to load them: sudo $repo/host/modules/load.sh"
