#!/usr/bin/env bash
# Starts N workers, and stops them all on Ctrl-C.
N=${1:-4}
trap 'kill 0' EXIT
for i in $(seq 1 "$N"); do
  WORKER_NAME="w$i" ./target/release/worker &
done
wait
