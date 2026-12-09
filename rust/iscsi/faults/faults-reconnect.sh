#!/bin/sh
# A path's server goes away and comes back: the same, another LU, smaller, without the target; four workers;
# a LUN reset; the side check; a reservation held by another initiator. The second server (10.0.0.4) serves
# the first's LUN file: two controllers of one array. Logins take ~1 s each (istgt), so I/O starts at ~4 s.
. /bench/faults-common.sh
istgt -c /bench/istgt-attack.conf -D >/tmp/a.log 2>&1 & A=$!
second istgt-second-shared.conf
sleep 1
P="--target $T:lun --portal 10.0.0.1,10.0.0.4"

section "the second path's server dies at 6 s and is back the same at 9 s"
run $P -c rs0k4 -t 12; sleep 6; second_down; sleep 3; second istgt-second-shared.conf; finish

section "it dies at 6 s and comes back serving another LU under the same name"
md5sum /var/istgt2/lun2.img > /tmp/lun2
run $P -c ws0k4 -t 14; sleep 6; second_down; second istgt-second-swap.conf; finish
md5sum -c /tmp/lun2 >/dev/null 2>&1 && echo "  the other LU's file: untouched" || echo "  THE OTHER LU'S FILE CHANGED"

section "it dies at 6 s and comes back with a 32 MB LUN"
second istgt-second-shared.conf
run $P -c rs0k4 -t 14; sleep 6; second_down; second istgt-second-small.conf; finish

section "it dies at 6 s and comes back without the target, for good: a restart's grace of 30 s, then the banner"
second istgt-second-shared.conf
run $P -c rs0k4 -t 50; sleep 6; second_down; second istgt-second-notarget.conf; finish

section "it dies at 6 s, comes back without the target at 7 s, and with it at 12 s: a target restarting"
second istgt-second-shared.conf
run $P -c rs0k4 -t 16; sleep 6; second_down; second istgt-second-notarget.conf; sleep 5
second istgt-second-shared.conf; finish

section "four workers; the second path comes back as another LU at 8 s"
second istgt-second-shared.conf
run $P -c rs0k4j4 -t 16; sleep 8; second_down; second istgt-second-swap.conf; finish

section "a LUN reset at 7 s: UNIT ATTENTION on every session"
run --target $T:lun --portal 10.0.0.1,10.0.0.2 -c ws0k4 -t 10; sleep 7
istgtcontrol -c /bench/istgtcontrol.conf -A "CHAP Mutual" -U uc-user -S uc-secret-1234 -M uc-mutual \
  -R uc-mutual-123 -t $T:lun -l 0 reset 2>&1 | sed 's/^/  istgtcontrol| /'
finish

section "40 s with no fault: the side check, and the check after the run"
second istgt-second-shared.conf
run $P -c rs0k4 -t 40; finish

section "another initiator holds an exclusive-access reservation"
mkfifo /tmp/hold
/bench/spit --target $T:lun --portal 10.0.0.2 --initiator-iqn $T:holder --hold 3 < /tmp/hold > /tmp/holder 2>&1 &
exec 9>/tmp/hold; sleep 2; sed 's/^/  holder| /' /tmp/holder
run --target $T:lun --portal 10.0.0.1 -c ws0k4 -t 3; finish
echo release >&9; echo quit >&9; exec 9>&-; sleep 1

first() {  # restart the first server (10.0.0.1-3) with config $1
  kill $A; wait $A 2>/dev/null
  istgt -c /bench/$1 -D >/tmp/a.log 2>&1 & A=$!
  sleep 1
}

section "every path's server restarts at 6 s serving another LU under the same name"
md5sum /var/istgt/lun2.img > /tmp/lun2
run --target $T:lun --portal 10.0.0.1,10.0.0.2 -c ws0k4 -t 14; sleep 6; first istgt-swap-lu.conf; finish
md5sum -c /tmp/lun2 >/dev/null 2>&1 && echo "  the other LU's file: untouched" || echo "  THE OTHER LU'S FILE CHANGED"

section "every path's server restarts at 6 s with the same LU on another file: the same ID, serial and size, so only -v can tell (the run ends just after)"
first istgt-attack.conf
run --target $T:lun --portal 10.0.0.1,10.0.0.2 -c ws0k4 -t 5 -v; sleep 6; first istgt-swap-file.conf; finish
