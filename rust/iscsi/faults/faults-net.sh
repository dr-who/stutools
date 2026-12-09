#!/bin/sh
# Transport faults on one path (10.0.0.2) with netem: delay, a lost link, corruption, and an MTU black hole
# (small packets pass, large ones are dropped: jumbo frames set at one end only).
. /bench/faults-common.sh
istgt -c /bench/istgt-attack.conf -D >/tmp/a.log 2>&1 &
sleep 2
P="--target $T:lun --portal 10.0.0.1,10.0.0.2"

# Path 2's packets, both ways, go to band 1:3, where $* is applied.
on2() {
  tc qdisc del dev lo root 2>/dev/null
  tc qdisc add dev lo root handle 1: prio
  tc qdisc add dev lo parent 1:3 handle 30: netem "$@"
  for d in dst src; do tc filter add dev lo parent 1: protocol ip prio 3 u32 match ip $d 10.0.0.2/32 flowid 1:3; done
}
# Only path 2's packets of 2 KiB or more (IP total length) go to band 1:3, which loses them all.
mtu2() {
  tc qdisc del dev lo root 2>/dev/null
  tc qdisc add dev lo root handle 1: prio
  tc qdisc add dev lo parent 1:3 handle 30: netem loss 100%
  for d in dst src; do for bit in 0x0800 0x1000 0x2000 0x4000 0x8000; do
    tc filter add dev lo parent 1: protocol ip prio 3 u32 match ip $d 10.0.0.2/32 match u16 $bit $bit at 2 flowid 1:3
  done; done
}
clear() { tc qdisc del dev lo root 2>/dev/null; }

section "path 2 has 20 ms more latency each way"
on2 delay 20ms
run $P -c rs0k4 -t 6; finish; clear

section "path 2 loses every packet from 6 s to 48 s: the target stops answering"
run $P -c rs0k4 -t 60; sleep 6; on2 loss 100%; sleep 42; clear; finish

section "path 2 corrupts 0.1% of packets (netem fixes the TCP checksum first, so TCP drops them: retransmits)"
on2 corrupt 0.1%
run $P -c ws0k4v -t 10; finish; clear

section "path 2 drops packets of 2 KiB and more from 6 s to 30 s: an MTU black hole"
run $P -c rs0k64 -t 40; sleep 6; mtu2; sleep 24; clear; finish
