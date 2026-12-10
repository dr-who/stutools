#!/bin/sh
# The target logs spit out, drops the connection, sends an asynchronous event, closes the connection, damages
# data, stops answering, refuses logins: through faultproxy.py on 10.0.0.9 in front of istgt on 10.0.0.1.
. /bench/faults-common.sh
istgt -c /bench/istgt-attack.conf -D >/tmp/a.log 2>&1 &
sleep 1
python3 -u /bench/faultproxy.py 10.0.0.9:3260 10.0.0.1:3260 /tmp/proxy > /tmp/proxy.log 2>&1 &
sleep 1
P="--target $T:lun --portal 10.0.0.9,10.0.0.2"
at() { sleep $1; touch /tmp/proxy/$2; }
proxied() { sed -n "$1,\$p" /tmp/proxy.log | grep -v "^proxy: [a-z0-9]*: [0-9]* conn" | sed 's/^/  proxy| /'; }
mark() { wc -l < /tmp/proxy.log; }

for a in logout drop event0 close corrupt; do
  section "the target ($a) at 6 s"
  m=$(($(mark) + 1)); run $P -c rs0k4 -t 10; at 6 $a; finish; proxied $m
done

section "writing: the target closes the connection at 6 s"
m=$(($(mark) + 1)); run $P -c ws0k4 -t 10; at 6 close; finish; proxied $m

section "the only path is through the proxy: the target logs spit out at 6 s"
m=$(($(mark) + 1)); run --target $T:lun --portal 10.0.0.9 -c rs0k4 -t 10; at 6 logout; finish; proxied $m

section "the target stops answering at 6 s"
m=$(($(mark) + 1)); run $P -c rs0k4 -t 20; at 6 stall; finish; proxied $m

section "the only path stops answering at 6 s"
m=$(($(mark) + 1)); run --target $T:lun --portal 10.0.0.9 -c rs0k4 -t 50; at 6 stall; finish; proxied $m

section "the target closes the connection at 6 s and refuses logins until 13 s"
m=$(($(mark) + 1)); run $P -c rs0k4 -t 16; at 6 refuse; touch /tmp/proxy/close; at 7 accept; finish; proxied $m

section "both sessions answer 04/0A (ALUA transitioning, descriptor sense) for 4 s at 5 s: reads"
m=$(($(mark) + 1)); run --iscsi 10.0.0.9/$T:lun,2 -c rs0k4 -t 12; at 5 transition; finish; proxied $m

section "the same, writes read back at once (v)"
m=$(($(mark) + 1)); run --iscsi 10.0.0.9/$T:lun,2 -c ws0k4v -t 12; at 5 transition; finish; proxied $m

section "the only path's command window stays closed for 6 s at 5 s"
m=$(($(mark) + 1)); run --target $T:lun --portal 10.0.0.9 -c rs0k4q8 -t 14; at 5 window; finish; proxied $m

section "the target sends a Reject with no data at 6 s, four workers sharing the sessions"
m=$(($(mark) + 1)); run $P -c rs0k4j4 -t 10; at 6 reject; finish; proxied $m

section "the target pings the only path while its I/O pauses (on 3 s, off 10 s): one worker"
m=$(($(mark) + 1)); run --target $T:lun --portal 10.0.0.9 -c rs0k4W3:10 -t 15; at 6 nopin; finish; proxied $m

section "the same, four workers sharing the session"
m=$(($(mark) + 1)); run --target $T:lun --portal 10.0.0.9 -c rs0k4j4W3:10 -t 15; at 6 nopin; finish; proxied $m
