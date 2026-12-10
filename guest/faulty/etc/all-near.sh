#!/bin/sh
# The test of all.plan: the probes of the network, of the bare disk and of the clock, all
# at once, and the toy database's client, which makes as many writes as the first
# argument says. The client's exit code is the test's.
/bin/faulty net --to 10.0.0.2:7001 --rounds 150 &
/bin/faulty disk --device /dev/vdb --ops 300 &
/bin/faulty clock --for-ms 300 &
/bin/faulty client --server 10.0.0.1:7000 --ops "$1"
code=$?
wait
exit "$code"
