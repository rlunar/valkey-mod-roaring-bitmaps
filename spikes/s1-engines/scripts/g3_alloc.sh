#!/usr/bin/env bash
# G3: every engine allocation goes through ValkeyAlloc.
#
# For each module build, start a private valkey-server (loopback only,
# protected mode, no persistence), build bitmaps, and check that used_memory
# (zmalloc accounting) grows by about the bitmap size and returns to its
# baseline after S1.CLEAR. RSS is reported to show the memory is real even
# when used_memory misses it (the no-alloc-hook negative control).
#
# Usage: scripts/g3_alloc.sh name=/path/to/module.so [name=/path/to.so ...]
set -euo pipefail

N=${N:-600000}
ROUNDS=${ROUNDS:-3}
SERVER=${VALKEY_SERVER:-valkey-server}
cli() { valkey-cli -h 127.0.0.1 -p "$PORT" "$@"; }
mem() { cli INFO memory | tr -d '\r' | awk -F: -v k="$1" '$1==k{print $2}'; }

printf '| build | engine | baseline used_memory | Δ used_memory after %s builds | Σ PORTABLE64 bytes | Δ/size | Δ after CLEAR | Δ RSS after builds |\n' "$ROUNDS"
printf '|---|---|---|---|---|---|---|---|\n'
for spec in "$@"; do
  name=${spec%%=*}; so=$(realpath "${spec#*=}")  # server chdirs to --dir
  PORT=$(( 20000 + RANDOM % 20000 ))
  dir=$(mktemp -d)
  "$SERVER" --bind 127.0.0.1 --port "$PORT" --protected-mode yes \
    --save '' --appendonly no --dir "$dir" --daemonize yes \
    --pidfile "$dir/v.pid" --logfile "$dir/v.log" --loadmodule "$so" >/dev/null
  for _ in $(seq 50); do cli PING >/dev/null 2>&1 && break; sleep 0.1; done
  ss -ltnH "sport = :$PORT" | awk '{print $4}' | grep -qx "127.0.0.1:$PORT" \
    || { echo "listener not loopback-only on $PORT" >&2; exit 1; }

  engine=$(cli S1.ENGINE)
  cli MEMORY PURGE >/dev/null
  base=$(mem used_memory); rss0=$(mem used_memory_rss)
  total=0
  for r in $(seq "$ROUNDS"); do total=$(( total + $(cli S1.BUILD "$N" "$r") )); done
  after=$(mem used_memory); rss1=$(mem used_memory_rss)
  cli S1.CLEAR >/dev/null; cli MEMORY PURGE >/dev/null
  cleared=$(mem used_memory)
  printf '| %s | %s | %s | %s | %s | %s | %s | %s |\n' "$name" "$engine" "$base" \
    "$(( after - base ))" "$total" \
    "$(awk -v a=$(( after - base )) -v b="$total" 'BEGIN{printf "%.2f", a/b}')" \
    "$(( cleared - base ))" "$(( rss1 - rss0 ))"

  cli SHUTDOWN NOSAVE >/dev/null 2>&1 || true
  for _ in $(seq 50); do [ -e "$dir/v.pid" ] || break; sleep 0.1; done
  rm -rf "$dir"
done
