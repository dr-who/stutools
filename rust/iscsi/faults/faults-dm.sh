#!/bin/sh
# A faulty block device under the target: device-mapper's linear and error targets over a loop device, the
# table swapped live (dm-flakey and dm-dust are not in this kernel; this does what they do, by hand). The page
# cache is dropped when the table changes, so reads reach the device. istgt writes through the host's page
# cache even with WriteCache Disable: a failed write shows only when spit sends SYNCHRONIZE CACHE after the run.
. /bench/faults-common.sh
# A device left by an earlier run (the kernel is shared by every container) goes first.
dmsetup remove -f spitbad 2>/dev/null
losetup -a | grep '(/var/istgt/dm.img)' | cut -d: -f1 | xargs -r -n1 losetup -d
head -c 64M /dev/urandom > /var/istgt/dm.img
LOOP=$(losetup -f --show /var/istgt/dm.img)
S=131072                                    # 64 MiB in 512-byte sectors
good="0 $S linear $LOOP 0"
# 8 KiB of bad sectors at 32 MiB.
bad="0 65536 linear $LOOP 0
65536 16 error
65552 $((S - 65552)) linear $LOOP 65552"
table() {
  printf '%s\n' "$1" | dmsetup load spitbad && dmsetup suspend --noflush spitbad && dmsetup resume spitbad
  sync; echo 3 > /proc/sys/vm/drop_caches
}
printf '%s\n' "$good" | dmsetup create spitbad --noudevsync
dmsetup mknodes spitbad
istgt -c /bench/istgt-dm.conf -D >/tmp/a.log 2>&1 & ISTGT=$!
sleep 2
P="--target $T:dm --portal 10.0.0.1,10.0.0.2"

section "8 KiB of bad sectors at 32 MiB: a sequential read meets them"
table "$bad"
run $P -c rs1k64 -t 10; finish

section "the same, writing"
run $P -c ws1k64 -t 10; finish

section "the whole device fails at 6 s (every I/O an error) and is back at 9 s: reads"
table "$good"
run $P -c rs0k4 -t 12; sleep 6; table "0 $S error"; sleep 3; table "$good"; finish

section "the same, writes read back at once (v)"
run $P -c ws0k4v -t 12; sleep 6; table "0 $S error"; sleep 3; table "$good"; finish

section "the device holds every I/O for 8 s at 6 s (suspended), under both paths: slow, not lost; nothing drops"
table "$good"
run $P -c rs0k4 -t 20; sleep 6; dmsetup suspend spitbad; echo 3 > /proc/sys/vm/drop_caches; sleep 8
dmsetup resume spitbad; finish

kill $ISTGT; wait $ISTGT 2>/dev/null
dmsetup remove spitbad; losetup -d $LOOP
