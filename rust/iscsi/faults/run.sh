#!/bin/sh
# Builds spit for Linux and the istgt image, then runs the fault benches, each in its own privileged container
# (device-mapper, netem), in parallel. Writes out/faults-NAME.txt and prints each section's exit status.
#   sh iscsi/faults/run.sh            every bench
#   sh iscsi/faults/run.sh dm proxy   some
set -e
D=$(cd "$(dirname "$0")" && pwd)
R=$(cd "$D/../.." && pwd)
docker build -q -t spit-bench-istgt "$D" >/dev/null
docker run --rm -v "$R":/src -v spit-cargo-registry:/usr/local/cargo/registry -v spit-linux-target:/t \
  -e CARGO_TARGET_DIR=/t -w /src rust:1-bookworm sh -c 'export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null &&
  apt-get install -y -qq libaio-dev >/dev/null 2>&1 && cargo build --release --locked -q &&
  cp /t/release/spit /src/iscsi/faults/spit'
mkdir -p "$D/out"
for f in ${*:-reconnect nopath dm net proxy ids threads}; do
  docker run --rm --privileged -v "$D":/bench spit-bench-istgt sh /bench/faults-$f.sh > "$D/out/faults-$f.txt" 2>&1 &
done
wait
grep -h -E "^===|exit [0-9]+$" "$D"/out/faults-*.txt | sed 's/^  |  *[0-9.]* /  /'
