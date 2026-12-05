#!/usr/bin/env bash
# Runs a job while randomly kill -9'ing workers, and restarting them.
# Usage: ./chaos.sh [workers]    (run from the worker/ folder)
N=${1:-4}
API=${API:-http://localhost:3000}
export SLOW_MS=${SLOW_MS:-200}
export LEASE_MS=${LEASE_MS:-5000}
declare -A PIDS

start() {
  WORKER_NAME="w$1" ./target/release/worker >> chaos.log 2>&1 &
  PIDS[$1]=$!
}
trap 'kill "${PIDS[@]}" 2>/dev/null' EXIT

for i in $(seq 1 "$N"); do start "$i"; done

ID=$(curl -s -X POST "$API/jobs" | jq -r .id)
echo "job $ID"

while true; do
  sleep $((RANDOM % 4 + 1))
  i=$((RANDOM % N + 1))
  kill -9 "${PIDS[$i]}" 2>/dev/null
  wait "${PIDS[$i]}" 2>/dev/null
  echo "killed w$i"
  start "$i"

  J=$(curl -s "$API/jobs/$ID")
  echo "  status=$(echo "$J" | jq -r .status) done=$(echo "$J" | jq -r .done)/$(echo "$J" | jq -r .total)"
  [ "$(echo "$J" | jq -r .status)" = "complete" ] && break
done

curl -s -o "chaos-$ID.png" "$API/jobs/$ID/result"
echo "saved chaos-$ID.png"
sha256sum "chaos-$ID.png"
