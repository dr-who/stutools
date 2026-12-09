# Sourced by the faults-*.sh benches: addresses, LU files, and how a run is shown.
T=iqn.2026-10.com.example
for ip in 10.0.0.1 10.0.0.2 10.0.0.3 10.0.0.4 10.0.0.9; do ip addr add $ip/32 dev lo; done
mkdir -p /var/istgt /var/istgt2
for f in lun0 lun1 lun2 far; do head -c 64M /dev/urandom > /var/istgt/$f.img; done
for f in lun1 lun2; do head -c 64M /dev/urandom > /var/istgt2/$f.img; done
cp /var/istgt/lun0.img /var/istgt2/lun0.img

# Each line with the seconds since the run began.
stamp() { python3 -u -c '
import sys, time
s = time.time()
for l in sys.stdin:
    print(f"{time.time() - s:5.1f} {l}", end="", flush=True)'; }

# What a reader needs from a run: every *error*, *warning*, *note*, *info* and # line, the paths'
# totals, and the exit status; not the per-second lines.
run() {  # run ARGS...: spit in the background; `finish` waits and shows it
  ( /bench/spit "$@" 2>&1; echo "exit $?" ) | stamp > /tmp/run & RUN=$!
}
finish() {
  wait $RUN
  grep -E '\*(error|warning|note|info)\*|^ *[0-9.]+ (#|exit|  10\.|  path )' /tmp/run \
    | grep -v "extremely bad" | sed "s/$T/\$T/g" | cut -c1-330 | sed 's/^/  | /'
}
section() { echo; echo "=== $*"; }

B2=""
second() {  # start the second server (10.0.0.4) with config $1, after the last one has gone
  [ -n "$B2" ] && kill $B2 2>/dev/null && wait $B2 2>/dev/null
  istgt -c /bench/$1 -D >/tmp/b.log 2>&1 & B2=$!
  sleep 1
}
second_down() { [ -n "$B2" ] && kill $B2 2>/dev/null && wait $B2 2>/dev/null; B2=""; }
