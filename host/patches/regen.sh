#!/bin/sh
# Writes the two patches of one kernel release again, from make-patch.py.
#
#   host/patches/regen.sh <release> <directory>
#
# <release> is the two numbers the patches are named after, such as 7.0. <directory> holds
# that release's own, unchanged copies of the files make-patch.py edits, under the paths
# they have in the kernel source: a whole source tree will do.
#
# Each patch file keeps the text it starts with (everything before its first `--- a/` line),
# so a new release needs its two files started by hand with that text.
set -eu

release="${1:?usage: regen.sh <release> <directory of unchanged kernel files>}"
source="${2:?usage: regen.sh <release> <directory of unchanged kernel files>}"
here="$(cd "$(dirname "$0")" && pwd)"
files="include/uapi/linux/kvm.h arch/x86/include/asm/kvm_host.h arch/x86/kvm/x86.c
arch/x86/kvm/x86.h arch/x86/kvm/vmx/vmx.c arch/x86/kvm/svm/svm.c
Documentation/virt/kvm/api.rst"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
for file in $files; do
    [ -f "$source/$file" ] || { echo "regen: $source/$file is missing" >&2; exit 2; }
    for copy in a b c; do
        mkdir -p "$work/$copy/$(dirname "$file")"
        cp "$source/$file" "$work/$copy/$file"
    done
done
python3 "$here/make-patch.py" rdtsc "$work/b" >&2
python3 "$here/make-patch.py" rdtsc "$work/c" >&2
python3 "$here/make-patch.py" step "$work/c" >&2

# write <patch file> <before> <after>: the file's own first lines, then the difference.
write() {
    patch="$here/$1"
    [ -f "$patch" ] || { echo "regen: start $patch by hand with its opening text" >&2; exit 2; }
    sed '/^--- a\//,$d' "$patch" > "$work/head"
    # diff's own first line of each file, and the dates after the names, are left out:
    # `patch` needs neither, and the dates would change with every run.
    (cd "$work" && LC_ALL=en_US.UTF-8 diff -urN "$2" "$3" || true) \
        | grep -v '^diff -urN ' \
        | sed -E "s|^--- $2/([^	]*)	.*|--- a/\\1|; s|^\\+\\+\\+ $3/([^	]*)	.*|+++ b/\\1|" > "$work/body"
    cat "$work/head" "$work/body" > "$patch"
    echo "regen: wrote $patch ($(grep -c '^+[^+]' "$patch") lines added)" >&2
}
write "kvm-rdtsc-exit-$release.patch" a b
write "kvm-step-exit-$release.patch" b c
