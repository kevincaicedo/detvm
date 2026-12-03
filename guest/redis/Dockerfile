# syntax=docker/dockerfile:1
# Builds redis-server as one static file, for the guest's initramfs. Use
# guest/redis/build.sh, which copies the result out.
#
# Alpine, because its C library (musl) links statically without fuss: the guest then needs
# no libraries, only this one file.

FROM alpine:3.22 AS build
RUN apk add --no-cache build-base linux-headers curl

ARG REDIS_VERSION
ARG REDIS_SHA256
WORKDIR /build
RUN curl -fsSL --retry 3 -o redis.tar.gz \
        "https://download.redis.io/releases/redis-${REDIS_VERSION}.tar.gz" \
    && echo "sha256 of the download: $(sha256sum redis.tar.gz | cut -d' ' -f1)" \
    && echo "${REDIS_SHA256}  redis.tar.gz" | sha256sum -c - \
    && tar -xzf redis.tar.gz \
    && rm redis.tar.gz \
    && mv "redis-${REDIS_VERSION}" redis

# Redis writes the machine's name and the time of the build into the program. With this
# set it writes this moment and no name: the first second of 2026.
ENV SOURCE_DATE_EPOCH=1767225600
WORKDIR /build/redis
# A new BUILD_ID compiles again without downloading again. Use it to check that two builds
# give the same bytes.
ARG BUILD_ID=0
# The C library's own allocator, no TLS, no systemd: nothing the guest would have to carry.
RUN : "build ${BUILD_ID}" \
    && make -j"$(nproc)" MALLOC=libc BUILD_TLS=no USE_SYSTEMD=no LDFLAGS=-static redis-server \
    && strip src/redis-server

FROM scratch
COPY --from=build /build/redis/src/redis-server /redis-server
