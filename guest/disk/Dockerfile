# syntax=docker/dockerfile:1
# Makes the disk a node starts with: an empty ext4 file system. Use guest/disk/build.sh,
# which copies the result out.
#
# The guest has no tool to make a file system (its busybox has none), and what is on a disk
# before a run is input to the guest like the kernel is. So the file system is made here,
# once, with everything that mke2fs would otherwise take from the clock or from chance
# written down: its identity, the seed of its directory hashes, its times.

FROM alpine:3.22 AS build
RUN apk add --no-cache e2fsprogs

ARG DISK_MIB
# The first second of 2026, for every time the file system records.
ENV E2FSPROGS_FAKE_TIME=1767225600
# No lazy initialization: the inode tables and the journal are written out here, so that
# a guest does not spend its first seconds finishing the job in the background.
# A new BUILD_ID makes the file system again. Use it to check that two builds give the same
# bytes.
ARG BUILD_ID=0
# Blocks of 4 KiB, the size a kernel's pages have and most disks of a database use.
RUN : "build ${BUILD_ID}" && mke2fs -q -t ext4 -b 4096 \
        -L detvm-data \
        -U 64657476-6d00-4000-8000-000000000001 \
        -E hash_seed=64657476-6d00-4000-8000-000000000002,lazy_itable_init=0,lazy_journal_init=0,root_owner=0:0 \
        /disk.img "${DISK_MIB}M" \
    && e2fsck -fn /disk.img

FROM scratch
COPY --from=build /disk.img /disk.img
