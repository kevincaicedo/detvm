#!/bin/sh
# The second node of all.plan: the other end of the network's probe, and a program that
# holds as many MiB of memory as the first argument says.
/bin/faulty hog --mib "$1" &
exec /bin/faulty echo
