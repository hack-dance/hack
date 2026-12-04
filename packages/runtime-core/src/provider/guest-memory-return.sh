# Returns freed guest memory to the host sooner. Started once per fresh boot in the agent's
# background mode, after the engine answers. Best-effort from start to finish: a missing
# knob, a refused write or unreadable CPU counters are recorded and the script exits 0.
# It must never fail or delay a start, and it writes nothing under /storage.
#
# 1. Free page reporting hands free blocks back to the host only from a minimum block size
#    up. The guest kernel's default is 2 MiB blocks, so free memory scattered in smaller
#    pieces stays charged to the VM. Order 2 is 16 KiB, the host's page size.
# 2. After start-up work and after later workloads (image loads, installs, builds, or
#    stopping containers) free memory is fragmented. Compaction, once the guest has gone
#    quiet, merges it into blocks that can be reported. Each active cycle waits for six
#    quiet windows in a row (90 s) and gives up on that cycle after 15 minutes. The wait
#    is longer than the provider agent's own page-cache trim, which needs one quiet
#    minute: compacting before that trim leaves the cache's memory to be freed afterwards,
#    fragmented again.
# 3. After a cycle finishes, the script sleeps in 60 s idle-watch intervals (~0% idle CPU)
#    and re-arms compaction after new guest activity settles back into quiet windows, so
#    memory allocated after boot is also returned to the host.
# 4. After a project stops cleanly and the pool becomes idle, the host may touch
#    `trigger_file` and send SIGUSR1 to the recorded daemon PID (after checking its
#    kernel start time). The daemon wakes immediately, flushes dirty buffers, drops clean
#    page cache (`drop_caches=3`), and compacts free memory (`compact_memory=1`) so freed
#    pages return to the host without waiting for the idle poll.
#
# What it did is one line in the status file, for `cat` from the guest.
set -u
# Identity first, as every guest script: another pool's guest or a later boot is left alone.
test "$(cat /storage/.hack-local-owner 2>/dev/null)" = "${1-}" || exit 0
test "$(cat /proc/sys/kernel/random/boot_id 2>/dev/null)" = "${2-}" || exit 0

order_file=/sys/module/page_reporting/parameters/page_reporting_order
compact_file=/proc/sys/vm/compact_memory
drop_caches_file=/proc/sys/vm/drop_caches
stat_file=/proc/stat
status_file=/run/hack-local/memory-return.status
# At most one daemon per boot: /run/hack-local is a tmpfs made at boot.
marker_file=/run/hack-local/memory-return.started
trigger_file=/run/hack-local/memory-return.trigger
window_seconds=15
max_windows=60
quiet_windows=6
# Busy time allowed in one window, in clock ticks: 15% of one CPU at 100 ticks a second.
quiet_ticks=$((window_seconds * 15))
# Long quiet sleep between cycles once compacted (or while waiting out a sustained burst).
idle_watch_seconds=60
# Same 15% of one CPU threshold scaled to idle_watch_seconds (900 ticks over 60 s).
rearm_ticks=$((idle_watch_seconds * 15))
# Quiet grace period after a post-down trigger before dropping page cache and compacting,
# so `hack restart` or `hack down && hack up` never evicts hot binaries or stalls on compaction.
trigger_grace_seconds=15
# 0 runs across activity->quiet cycles until the guest stops.
max_cycles=0

# Record PID and Linux kernel start time (field 22 of /proc/$$/stat, or 0 outside Linux)
# in `marker_file` so a post-down trigger can verify the process identity before signaling.
self_start=0
read_self_start() {
  if test -r "/proc/$$/stat" && read -r proc_stat < "/proc/$$/stat"; then
    proc_stat=${proc_stat##*) }
    set -- $proc_stat
    if test "$#" -ge 20; then
      shift 19
      case "$1" in
        '' | *[!0-9]*) ;;
        *) self_start=$1 ;;
      esac
    fi
  fi
}
read_self_start

if ! (set -C; printf '%s %s\n' "$$" "$self_start" > "$marker_file") 2>/dev/null; then
  exit 0
fi

order=unavailable
if test -w "$order_file"; then
  if (printf '2\n' > "$order_file") 2>/dev/null; then
    order=$(cat "$order_file" 2>/dev/null || printf unknown)
  else
    order=refused
  fi
fi

# Sets `busy` to user, nice, system, interrupt, soft-interrupt and steal ticks across all
# CPUs, or empty if /proc/stat cannot be read as numbers. Uses shell builtins only.
read_busy_ticks() {
  busy=
  if test -r "$stat_file"; then
    while read -r cpu user nice sys idle iowait irq softirq steal rest; do
      if test "$cpu" = cpu; then
        test -n "${steal-}" || steal=0
        for field in "$user" "$nice" "$sys" "$irq" "$softirq" "$steal"; do
          case "$field" in
            '' | *[!0-9]*) return ;;
          esac
        done
        busy=$((user + nice + sys + irq + softirq + steal))
        return
      fi
    done < "$stat_file"
  fi
}

record() {
  line="memory-return-v1 order=$order compaction=$1 windows=$2"
  if (printf '%s\n' "$line" > "$status_file.tmp" && mv "$status_file.tmp" "$status_file") 2>/dev/null; then
    :
  fi
  printf '%s\n' "$line"
}

reclaim_requested=0
sleep_pid=
trap 'reclaim_requested=1; if test -n "$sleep_pid"; then kill "$sleep_pid" 2>/dev/null; fi' USR1

consume_trigger() {
  if test -e "$trigger_file"; then
    rm -f "$trigger_file" 2>/dev/null
    reclaim_requested=1
  fi
}

# Interruptible sleep: spawns one `sleep` child (same fork count as foreground `sleep`),
# and wakes immediately when SIGUSR1 interrupts `wait`.
wait_interval() {
  consume_trigger
  if test "$reclaim_requested" -ne 0; then
    return 0
  fi
  sleep "$1" &
  sleep_pid=$!
  if test "$reclaim_requested" -eq 0; then
    wait "$sleep_pid" 2>/dev/null
  fi
  if test "$reclaim_requested" -ne 0 || kill -0 "$sleep_pid" 2>/dev/null; then
    kill "$sleep_pid" 2>/dev/null || true
    # Bound reaping attempts and check liveness via `kill -0` rather than `wait`'s
    # exit status: a SIGTERM'd sleep exits 143 (> 128), which caused BusyBox ash
    # to spin forever on a `wait_status <= 128` loop.
    reap_tries=0
    while test "$reap_tries" -lt 4; do
      wait "$sleep_pid" 2>/dev/null
      kill -0 "$sleep_pid" 2>/dev/null || break
      reap_tries=$((reap_tries + 1))
    done
    if kill -0 "$sleep_pid" 2>/dev/null; then
      kill -9 "$sleep_pid" 2>/dev/null || true
      wait "$sleep_pid" 2>/dev/null
    fi
  fi
  sleep_pid=
  consume_trigger
}

run_triggered_reclaim() {
  reclaim_requested=0
  if test -e "$trigger_file"; then
    rm -f "$trigger_file" 2>/dev/null
  fi
  if test "$trigger_grace_seconds" -gt 0; then
    read_busy_ticks
    grace_before=$busy
    sleep "$trigger_grace_seconds"
    read_busy_ticks
    grace_after=$busy
    for ticks in "$grace_before" "$grace_after"; do
      case "$ticks" in
        '' | *[!0-9]*) return 2 ;;
      esac
    done
    grace_limit=$((trigger_grace_seconds * 15))
    if test $((grace_after - grace_before)) -ge "$grace_limit"; then
      # Workload resumed during grace (e.g. `hack restart` or `hack down && hack up`):
      # keep the hot page cache warm and skip compaction.
      return 2
    fi
  fi
  sync 2>/dev/null
  if test -w "$drop_caches_file"; then
    # Drop clean file page cache only (1), preserving small dentry/inode slabs for fast next `up`.
    if (printf '1\n' > "$drop_caches_file") 2>/dev/null; then
      :
    fi
  fi
  if (printf '1\n' > "$compact_file") 2>/dev/null; then
    record triggered 0
    return 0
  else
    record refused 0
    return 1
  fi
}

if ! test -w "$compact_file"; then
  record unavailable 0
  exit 0
fi

cycles=0
read_busy_ticks
previous=$busy
while :; do
  windows=0
  quiet=0
  compacted=0
  triggered=0
  consume_trigger
  if test "$reclaim_requested" -ne 0; then
    run_triggered_reclaim
    reclaim_status=$?
    if test "$reclaim_status" -eq 0; then
      compacted=1
      triggered=1
    elif test "$reclaim_status" -eq 1; then
      exit 0
    fi
    read_busy_ticks
    previous=$busy
  fi
  while test "$triggered" -eq 0 && test "$windows" -lt "$max_windows"; do
    wait_interval "$window_seconds"
    if test "$reclaim_requested" -ne 0; then
      run_triggered_reclaim
      reclaim_status=$?
      if test "$reclaim_status" -eq 0; then
        compacted=1
        triggered=1
        read_busy_ticks
        previous=$busy
        break
      elif test "$reclaim_status" -eq 1; then
        exit 0
      fi
      read_busy_ticks
      previous=$busy
      continue
    fi
    windows=$((windows + 1))
    read_busy_ticks
    current=$busy
    for ticks in "$previous" "$current"; do
      case "$ticks" in
        '' | *[!0-9]*) record unreadable "$windows"; exit 0 ;;
      esac
    done
    if test $((current - previous)) -lt "$quiet_ticks"; then
      quiet=$((quiet + 1))
    else
      quiet=0
    fi
    previous=$current
    if test "$quiet" -ge "$quiet_windows"; then
      if (printf '1\n' > "$compact_file") 2>/dev/null; then
        record done "$windows"
        compacted=1
        break
      else
        record refused "$windows"
        exit 0
      fi
    fi
  done
  if test "$compacted" -eq 0; then
    record gave-up "$windows"
  fi
  cycles=$((cycles + 1))
  if test "$max_cycles" -gt 0 && test "$cycles" -ge "$max_cycles"; then
    exit 0
  fi
  # Stay asleep in long quiet intervals until new activity re-arms compaction (after
  # `done`/`triggered`), until a sustained busy burst quiets down (after `gave-up`),
  # or until an explicit post-down trigger wakes us immediately.
  while :; do
    wait_interval "$idle_watch_seconds"
    if test "$reclaim_requested" -ne 0; then
      break
    fi
    read_busy_ticks
    current=$busy
    for ticks in "$previous" "$current"; do
      case "$ticks" in
        '' | *[!0-9]*) record unreadable "$windows"; exit 0 ;;
      esac
    done
    delta=$((current - previous))
    previous=$current
    if test "$compacted" -eq 1 && test "$delta" -ge "$rearm_ticks"; then
      break
    fi
    if test "$compacted" -eq 0 && test "$delta" -lt "$rearm_ticks"; then
      break
    fi
  done
done
