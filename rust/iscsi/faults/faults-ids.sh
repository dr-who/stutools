#!/bin/sh
# The listing (spit --iscsi HOST) against istgt, whose LUN IDs are a CRC32C of "TARGET,LUN" and whose
# serials count from 10000001: one server; two servers with the same names and other LUs (the second at
# 10.0.0.4); two with the same names, one LU file shared and one not.
. /bench/faults-common.sh
istgt -c /bench/istgt-attack.conf -D >/tmp/a.log 2>&1 &
sleep 1
list() {  # list HOST...: the table's NOTE column, every *warning* and *error*, and the exit status
  ( /bench/spit $(printf -- '--iscsi %s ' "$@") 2>&1; echo "exit $?" ) > /tmp/list
  awk '/^TARGET/ {n = index($0, "NOTE")} n && /^iqn/ {print substr($1, length(T) + 2), $2, substr($0, n)}' \
    T=$T /tmp/list | sed 's/^/  | /'
  grep -E '^\*(warning|error)\*|^exit' /tmp/list | grep -v "no authentication" | sed "s/$T/\$T/g" \
    | cut -c1-400 | sed 's/^/  | /'
}

section "one server: IDs made from the names, serials counted, one file under two names"
list 10.0.0.1

section "a second server with the same names, other LUs"
second istgt-second-swap.conf
list 10.0.0.1 10.0.0.4

section "a second server with the same names: LUN 0 the same file, LUN 1 another"
second istgt-second-shared.conf
list 10.0.0.1 10.0.0.4
