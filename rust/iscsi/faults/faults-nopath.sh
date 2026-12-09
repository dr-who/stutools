#!/bin/sh
# The only path's server goes away: back after 37 s, and gone for good (the 120 s limit).
. /bench/faults-common.sh
P="--target $T:lun --portal 10.0.0.4"

section "the only path's server dies at 6 s and is back at 43 s"
second istgt-second-shared.conf
run $P -c rs0k4 -t 50; sleep 6; second_down; sleep 37; second istgt-second-shared.conf; finish

section "the only path's server dies at 6 s for good"
run $P -c rs0k4 -t 200; sleep 6; second_down; finish
