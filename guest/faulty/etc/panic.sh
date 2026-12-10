#!/bin/sh
# The test of panic.plan: a kernel that panics when it is out of memory, and a program
# that holds as many MiB as the first argument says, which is more than the machine has
# to give.
echo 1 > /proc/sys/vm/panic_on_oom
exec /bin/faulty hog --mib "$1"
