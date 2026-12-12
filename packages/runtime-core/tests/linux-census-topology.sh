#!/usr/bin/env bash
# Bounded process-census diagnostics; never emit executable paths, comm, argv,
# environments or usernames. A PID is an observation, not an adopted identity.
set -euo pipefail
if [[ "$(uname -s)" != Linux ]]; then exit 0; fi
uid=$(id -u)
namespace=$(readlink /proc/self/ns/pid)
printf 'linux-census topology: uid=%s pid_namespace=%s\n' "$uid" "$namespace"
awk '/^NSpid:/ { print "linux-census self " $0 }' /proc/self/status
count=0
for status in /proc/[0-9]*/status; do
  process=${status%/status}
  pid=${process##*/}
  [[ "$pid" != "$$" ]] || continue
  users=$(awk '/^Uid:/ {print $2, $3, $4, $5}' "$status" 2>/dev/null) || continue
  [[ " $users " == *" $uid "* ]] || continue
  if executable=$(readlink "$process/exe" 2>/dev/null); then
    [[ "$executable" == *' (deleted)' ]] || continue
    outcome=deleted
  else
    outcome=unreadable
  fi
  # Start ticks distinguish repeated observations without guessing process identity.
  stat=$(cat "$process/stat" 2>/dev/null) || continue
  fields=${stat##*) }
  read -r -a fields <<< "$fields"
  start=${fields[19]:-unknown}
  state=${fields[0]:-unknown}
  printf 'linux-census same-user pid=%s start_ticks=%s state=%s exe=%s\n' "$pid" "$start" "$state" "$outcome"
  count=$((count + 1))
  if [[ "$count" == 20 ]]; then
    echo 'linux-census diagnostics bounded at 20 uncertain executable observations'
    break
  fi
done
printf 'linux-census uncertain executable observations=%s\n' "$count"
