#!/bin/sh
# Builds redis-server in a container, as one static file, and writes it to guest/out/.
#
#   guest/redis/build.sh
#
# Needs Docker. The database is input to the guest like the kernel is, so it is one exact
# release, checked against the checksum its makers publish.
set -eu

# The last series of Redis under the BSD licence.
REDIS_VERSION="${REDIS_VERSION:-7.2.17}"
# From https://github.com/redis/redis-hashes. Change both together.
REDIS_SHA256="${REDIS_SHA256:-07c679c013fd82513299733bddf91999bbbc830351ec9ea985a533b09a595d76}"

here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../out"
mkdir -p "$out"

docker build \
    --build-arg "REDIS_VERSION=$REDIS_VERSION" \
    --build-arg "REDIS_SHA256=$REDIS_SHA256" \
    --build-arg "BUILD_ID=${BUILD_ID:-0}" \
    --output "type=local,dest=$out/redis-$REDIS_VERSION" \
    "$here"

cp "$out/redis-$REDIS_VERSION/redis-server" "$out/redis-server"
if command -v sha256sum >/dev/null; then sum="$(sha256sum "$out/redis-server")"; else sum="$(shasum -a 256 "$out/redis-server")"; fi
echo "guest redis: $out/redis-server (Redis $REDIS_VERSION, $(wc -c < "$out/redis-server" | tr -d ' ') bytes, sha256 ${sum%% *})"
