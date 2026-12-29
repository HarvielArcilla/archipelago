#!/usr/bin/env bash
# Runs every simulation, in about ten minutes. Needs Rust. Uses redis-server and
# PostgreSQL if they are installed, and FalkorDB if FALKOR_REDIS and FALKOR_MODULE point at a
# redis-server and falkordb.so.
set -euo pipefail
# Large memory pages, and large blocks go straight back to the system. For every
# system that uses malloc.
export GLIBC_TUNABLES=glibc.malloc.hugetlb=1:glibc.malloc.mmap_threshold=1048576
cd "$(dirname "$0")"
(cd .. && cargo build --release --quiet)
cargo build --release --quiet
bench=$PWD/target/release/archipelago-bench
server=$PWD/../target/release/archipelago
tmp=$(mktemp -d)
pids=()
others=()
pg=
stop() {
  [ -z "$pg" ] || $pg "$PGBIN/pg_ctl" -D "$tmp/pg" -m immediate stop >/dev/null 2>&1 || true
  kill "${pids[@]}" "${others[@]}" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$tmp"
}
trap stop EXIT

# A fresh Archipelago per world. Saves every second, like the others.
start_archipelago() { # name, extra options
  ARCHIPELAGO=
  for i in 0 1 2; do
    "$server" --dir "$tmp/$1$i" --listen "127.0.0.1:$((7401 + i))" --counters marked \
      --sync everysec "${@:2}" 2>>"$tmp/log" &
    pids+=($!)
    ARCHIPELAGO+=${ARCHIPELAGO:+,}127.0.0.1:$((7401 + i))
  done
  export ARCHIPELAGO
  sleep 1
}
stop_archipelago() {
  kill "${pids[@]}"
  wait "${pids[@]}" 2>/dev/null || true
  pids=()
}

"$bench" algorithms
"$bench" repeat

start_archipelago load
"$bench" load
stop_archipelago
SERVER=$server DIR=$tmp "$bench" followers

if command -v redis-server >/dev/null; then
  mkdir "$tmp/redis"
  redis-server --port 7410 --dir "$tmp/redis" --save '' --appendonly yes \
    --appendfsync everysec --busy-reply-threshold 0 >>"$tmp/log" &
  others+=($!)
  export REDIS=127.0.0.1:7410
fi
if [ -n "${FALKOR_MODULE:-}" ]; then
  mkdir "$tmp/falkor"
  "$FALKOR_REDIS" --port 7411 --dir "$tmp/falkor" --save '' \
    --loadmodule "$FALKOR_MODULE" >>"$tmp/log" &
  others+=($!)
  export FALKOR=127.0.0.1:7411
fi
PGBIN=${PGBIN:-$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1)}
if [ -n "$PGBIN" ]; then
  # PostgreSQL refuses to run as root.
  if [ "$(id -u)" = 0 ]; then pg="runuser -u postgres --"; chown postgres "$tmp"; else pg="env"; fi
  $pg "$PGBIN/initdb" -D "$tmp/pg" -U bench -A trust >/dev/null
  $pg "$PGBIN/pg_ctl" -D "$tmp/pg" -w -l "$tmp/pg.log" -o "-p 7412 -k $tmp \
    -c listen_addresses=127.0.0.1 -c shared_buffers=1GB -c work_mem=64MB -c max_wal_size=4GB \
    -c synchronous_commit=off -c random_page_cost=1.1 -c jit=off" start >/dev/null
  export POSTGRES="host=127.0.0.1 port=7412 user=bench dbname=postgres"
fi
sleep 1
# First, while nothing else has been in these servers.
memory() { # systems other than Archipelago are set or unset outside
  "$server" --dir "$tmp/memory$1" --listen 127.0.0.1:7401 --counters marked --sync everysec \
    2>>"$tmp/log" &
  pids+=($!)
  sleep 1
  SIDE=$1 ARCHIPELAGO=127.0.0.1:7401 ARCHIPELAGO_PID=${pids[0]} "$bench" memory
  stop_archipelago
}
memory 500
(unset REDIS FALKOR POSTGRES; pids=(); memory 1000)
start_archipelago db --manual-clock
"$bench" databases
stop_archipelago
start_archipelago alerts --manual-clock
"$bench" alerts
stop_archipelago
start_archipelago guards
"$bench" guards
stop_archipelago
start_archipelago dark --manual-clock
ARCHIPELAGO=127.0.0.1:7401 "$bench" dark
stop_archipelago
SERVER=$server DIR=$tmp "$bench" shards
# The social network has no counters, and one server that saves every change.
"$server" --dir "$tmp/social" --listen 127.0.0.1:7421 --sync everysec 2>>"$tmp/log" &
pids+=($!)
export ARCHIPELAGO_PID=$!
"$server" --dir "$tmp/durable" --listen 127.0.0.1:7422 2>>"$tmp/log" &
pids+=($!)
sleep 1
ARCHIPELAGO=127.0.0.1:7421 DURABLE=127.0.0.1:7422 "$bench" social
stop_archipelago
start_archipelago main --manual-clock
ARCHIPELAGO=127.0.0.1:7401 "$bench" main-link
