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
#    quiet, merges it into blocks that can be reported. Each active cycle waits for three
#    quiet 10-second windows in a row (30 s) and gives up on that cycle after 10 minutes.
#    The wait is nominally longer than both the 15 s post-down cache-drop debounce and the
#    20 s opt-in post-start settle window (`memory_return.rs`); the guest quiet clock and
#    host timers run independently, and compacting after those trims avoids refragmentation.
# 3. After a cycle finishes, the script sleeps in 60 s idle-watch intervals (~0% idle CPU)
#    and re-arms compaction after new guest activity settles back into quiet windows, so
#    memory allocated after boot is also returned to the host.
#
# What it did is one line in the status file, for `cat` from the guest.
set -u
# Identity first, as every guest script: another pool's guest or a later boot is left alone.
test "$(cat /storage/.hack-local-owner 2>/dev/null)" = "${1-}" || exit 0
test "$(cat /proc/sys/kernel/random/boot_id 2>/dev/null)" = "${2-}" || exit 0

order_file=/sys/module/page_reporting/parameters/page_reporting_order
compact_file=/proc/sys/vm/compact_memory
stat_file=/proc/stat
status_file=/run/hack-local/memory-return.status
# At most one daemon per boot: /run/hack-local is a tmpfs made at boot.
marker_file=/run/hack-local/memory-return.started
window_seconds=10
max_windows=60
quiet_windows=3
# Busy time allowed in one window, in clock ticks: 15% of one CPU at 100 ticks a second.
quiet_ticks=$((window_seconds * 15))
# Long quiet sleep between cycles once compacted (or while waiting out a sustained burst).
idle_watch_seconds=60
# Same 15% of one CPU threshold scaled to idle_watch_seconds (900 ticks over 60 s).
rearm_ticks=$((idle_watch_seconds * 15))
# 0 runs across activity->quiet cycles until the guest stops.
max_cycles=0

if ! (set -C; : > "$marker_file") 2>/dev/null; then
  exit 0
fi

# Boot hashes all of dockerd and runs the Docker CLI to check readiness. Ask
# Linux to evict only unused clean pages of these read-only engine files, once
# per boot. Mapped daemon pages stay resident. No pool-wide cache drop.
for name in dockerd containerd docker; do
  /usr/bin/fadvise -a dontneed "/opt/hack-engine/$name" >/dev/null 2>&1 || :
done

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
  while test "$windows" -lt "$max_windows"; do
    sleep "$window_seconds"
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
  # `done`), or until a sustained busy burst quiets down (after `gave-up`).
  while :; do
    sleep "$idle_watch_seconds"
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
