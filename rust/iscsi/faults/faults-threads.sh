#!/bin/sh
# j adds threads, not logins: a target's workers share one session per path (TARGET,N for more), and
# --login-per-thread gives each worker its own. Counted on the target's side: its connections mid-run, and
# the logins istgt logged (each with a new ISID), which include the plan's and the check after the run.
. /bench/faults-common.sh
istgt -c /bench/istgt-attack.conf -D >/tmp/a.log 2>&1 &
sleep 1
P="--target $T:lun --portal 10.0.0.1,10.0.0.2"
sessions() {  # sessions AT: after AT s, the target's connections by portal
  sleep $1
  ss -Htn state established '( sport = :3260 )' | awk '{print $3}' | sort | uniq -c \
    | awk -v at=$1 '{print "  sessions at " at " s: " $1 " to " $2}'
}
mark() { M=$(wc -l < /tmp/a.log); }
logins() {  # the logins since `mark`, by portal (istgt logs them a moment late)
  sleep 1; tail -n +$((M + 1)) /tmp/a.log | grep -o "Login from [^ ]* ([^)]*) on [^ ]* LU[0-9]* ([0-9.]*:[0-9]*" | sed 's/.*(//' \
    | sort | uniq -c | awk '{print "  logins: " $1 " to " $2}'
}

section "64 workers over two paths: one session per path"
mark; run $P -c ws0j64 -t 10; sessions 7; finish; logins

section "--login-per-thread, 4 workers over two paths: 4 sessions per path"
mark; run $P -c ws0j4 -t 10 --login-per-thread; sessions 9; finish; logins

section "64 workers over one path opened as 3 sessions (TARGET,3)"
mark; run --iscsi 10.0.0.1/$T:lun/0,3 -c ws0j64 -t 10; sessions 7; finish; logins

section "32 workers write, then -v reads every block back, through the shared sessions"
run $P -c ws0j32k4 -t 8 -v; finish

section "16 workers write and read each block back as they go (v), with 2 more reading"
run $P -c ws0j16k4v -c rs0j2 -t 8; finish

section "8 workers; the second path's server dies at 6 s and is back the same at 9 s"
second istgt-second-shared.conf
run --target $T:lun --portal 10.0.0.1,10.0.0.4 -c rs0k4j8 -t 14; sleep 6; second_down; sleep 3
second istgt-second-shared.conf; finish
