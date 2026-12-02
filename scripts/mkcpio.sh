#!/bin/sh
# Writes a directory as an initramfs archive (cpio, "newc" format) to standard output.
#
#   scripts/mkcpio.sh <directory> > initramfs.cpio
#
# Why not the cpio command: its archives carry inode numbers, owners and times from the file
# system, so the same files give different bytes each time. An initramfs is input to the
# guest, and guest input has to be the same on every build. Here every field is fixed:
# owner 0, time 0, inodes numbered in order of name.
#
# The archive also gets /dev/console, a device node, which an ordinary user cannot create in
# a directory. With it the kernel can give the first program a terminal from its first line.
set -eu

root="${1:?usage: mkcpio.sh <directory>}"
inode=0

# pad <count>: zero bytes up to the next multiple of four.
pad() {
    remainder=$(( $1 % 4 ))
    if [ "$remainder" -ne 0 ]; then
        head -c $(( 4 - remainder )) /dev/zero
    fi
}

# entry <name> <mode, octal> <size> <device major> <device minor>
# One header: a magic number and thirteen fields of eight hexadecimal digits, then the name.
entry() {
    inode=$(( inode + 1 ))
    name_length=$(( ${#1} + 1 ))
    printf '070701%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X%s\0' \
        "$inode" "$(( 0$2 ))" 0 0 1 0 "$3" 0 0 "$4" "$5" "$name_length" 0 "$1"
    pad $(( 110 + name_length ))
}

cd "$root"
entry dev 040755 0 0 0
# Character device 5,1 is the console.
entry dev/console 020600 0 5 1

find . -mindepth 1 | LC_ALL=C sort | while IFS= read -r path; do
    name="${path#./}"
    case "$name" in dev | dev/console) continue ;; esac
    if [ -d "$path" ]; then
        entry "$name" 040755 0 0 0
    elif [ -f "$path" ]; then
        size="$(wc -c < "$path" | tr -d ' ')"
        if [ -x "$path" ]; then mode=0100755; else mode=0100644; fi
        entry "$name" "$mode" "$size" 0 0
        cat "$path"
        pad "$size"
    fi
done

# The while loop above runs in a subshell, so its inode count is lost. The trailer's inode is
# never looked at.
entry 'TRAILER!!!' 0 0 0 0
