#!/bin/sh
# Downloads a package of Alpine Linux for x86-64, once, and prints the path of the file.
#
#   scripts/alpine-package.sh busybox-static
#
# The test rig takes its host kernel from Alpine, and the guest takes its busybox from there.
# Downloads are kept in .cache/alpine at the top of the repository.
set -eu

name="${1:?usage: alpine-package.sh <package>}"
repo="$(cd "$(dirname "$0")/.." && pwd)"
cache="${DETVM_CACHE:-$repo/.cache}/alpine"
alpine="https://dl-cdn.alpinelinux.org/alpine/${ALPINE_BRANCH:-latest-stable}/main/x86_64"
mkdir -p "$cache"

# The index maps a package name to its current version. It is small. Fetch it again when it
# is more than a day old, so that a package replaced upstream is found under its new version.
if [ ! -f "$cache/APKINDEX" ] || [ -n "$(find "$cache/APKINDEX" -mtime +1)" ]; then
    curl -fsSL --retry 3 -o "$cache/APKINDEX.tar.gz" "$alpine/APKINDEX.tar.gz"
    tar -xzf "$cache/APKINDEX.tar.gz" -C "$cache" APKINDEX 2>/dev/null
    touch "$cache/APKINDEX"
fi

version="$(awk -v RS= -v package="$name" '
    $0 ~ "(^|\n)P:" package "(\n|$)" {
        n = split($0, lines, "\n")
        for (i = 1; i <= n; i++) if (lines[i] ~ /^V:/) print substr(lines[i], 3)
    }' "$cache/APKINDEX")"
[ -n "$version" ] || { echo "alpine-package: $name is not in the Alpine index" >&2; exit 2; }

file="$cache/$name-$version.apk"
if [ ! -f "$file" ]; then
    echo "alpine-package: downloading $name $version" >&2
    curl -fsSL --retry 3 -o "$file.part" "$alpine/$name-$version.apk"
    mv "$file.part" "$file"
fi
echo "$file"
