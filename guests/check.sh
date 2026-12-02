#!/bin/sh
# Assembles each guest source and compares the bytes with the ones built into detvm.
# Needs clang (for its assembler) and objdump. Run from anywhere: guests/check.sh
set -eu

cd "$(dirname "$0")/.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cargo build --quiet -p detvm
status=0
for source in guests/*.s; do
    name="$(basename "$source" .s)"
    clang --target=x86_64-unknown-linux-gnu -c "$source" -o "$tmp/$name.o"
    # objdump -s prints the section as "offset  hex hex hex hex  ascii". Keep the hex.
    assembled="$(objdump -s -j .text "$tmp/$name.o" | awk '/^ [0-9a-f]+ /{print substr($0, 7, 36)}' | tr -d ' \n')"
    built_in="$(./target/debug/detvm image "$name" | od -An -v -tx1 | tr -d ' \n')"
    if [ "$assembled" = "$built_in" ]; then
        echo "ok    $name  $(( ${#built_in} / 2 )) bytes"
    else
        echo "DIFF  $name"
        echo "  assembler: $assembled"
        echo "  built in:  $built_in"
        status=1
    fi
done
exit "$status"
