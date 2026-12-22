#!/usr/bin/env bash
# The machine's memory and disk and each node's memory, every 5 s, to the job's log and FILE.
# watch.sh FILE
while sleep 5; do
  read -r used available < <(free -m | awk '/^Mem/ {print $3, $7}')
  swap=$(free -m | awk '/^Swap/ {print $3}')
  nodes=$(for p in $(pgrep -x merod); do
    id=$(tr '\0' '\n' <"/proc/$p/cmdline" | awk 'n {print; exit} $0 == "--node-id" {n = 1}')
    echo "node$id=$(awk '/^VmRSS/ {printf "%d", $2 / 1024}' "/proc/$p/status")"
  done 2>/dev/null | sort | paste -sd' ')
  echo "MEM $(date -u +%T) used=$used available=$available swap=$swap diskfree=$(df -m / | awk 'NR == 2 {print $4}') $nodes"
done | tee -a "$1"
