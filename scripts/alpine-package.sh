#!/bin/sh
# Downloads a package of Alpine Linux for x86-64, once, and prints the path of the file.
#
#   scripts/alpine-package.sh busybox-static              the current version
#   scripts/alpine-package.sh busybox-static 1.37.0-r32   this version, or fail
#
# The test rig takes its host kernel from Alpine, and the guest takes its busybox from there.
# Downloads are kept in .cache/alpine at the top of the repository.
set -eu

name="${1:?usage: alpine-package.sh <package> [version]}"
wanted="${2:-}"
repo="$(cd "$(dirname "$0")/.." && pwd)"
cache="${DETVM_CACHE:-$repo/.cache}/alpine"
alpine="https://dl-cdn.alpinelinux.org/alpine/${ALPINE_BRANCH:-latest-stable}/main/x86_64"
mkdir -p "$cache"

# A named version that is here already needs nothing from the network.
if [ -n "$wanted" ] && [ -f "$cache/$name-$wanted.apk" ]; then
    echo "$cache/$name-$wanted.apk"
    exit 0
fi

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
# Alpine keeps one version of a package per branch. A named version that is not the current
# one cannot be downloaded any more.
if [ -n "$wanted" ] && [ "$wanted" != "$version" ]; then
    echo "alpine-package: $name $wanted was asked for, and Alpine now has $version." >&2
    echo "  Look at what changed, then name the new version where the old one is named." >&2
    exit 2
fi

file="$cache/$name-$version.apk"
if [ ! -f "$file" ]; then
    echo "alpine-package: downloading $name $version" >&2
    curl -fsSL --retry 3 -o "$file.part" "$alpine/$name-$version.apk"
    mv "$file.part" "$file"
fi
echo "$file"
