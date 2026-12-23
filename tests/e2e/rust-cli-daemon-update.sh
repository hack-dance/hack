#!/usr/bin/env bash
# Rehearse replacement of a running Linux executable in a disposable home.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-daemon-update.sh RUST_CLI LOCAL_IMAGE OLDER_CLI" >&2
  exit 2
fi

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=640m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/prior/hack,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1 HACK_SYSTEMD_DISABLE=1

cli="$HOME/bin/hack"
expected=$(/opt/rust/hack --version)
test "$expected" != "$(/opt/prior/hack --version)"
assert_refused() {
  for verb in start restart stop; do
    if "$1" daemon "$verb" --json > refused; then exit 14; else test "$?" = 1; fi
    grep -Fq 'E_DAEMON_SERVICE' refused
    test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
    kill -0 "$owner"
  done
}
for repair in doctor reconcile manual restart stop same linked; do
if [ "$repair" = same ]; then
  cp /opt/rust/hack "$cli"
else
  cp /opt/prior/hack "$cli"
fi
chmod 700 "$cli"
old=$("$cli" --version)
"$cli" daemon start --foreground >old.out 2>old.err &
owner=$!
i=0
while ! (test -S "$HACK_HOME/daemon/hackd.sock" && "$cli" daemon status --json > status); do
  i=$((i+1))
  if [ "$i" -gt 150 ];then echo "fixture failed to become ready"; exit 8;fi
  sleep 0.1
done
test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
# A different executable may report the peer, never replace it.
if [ "$repair" != same ]; then
  if /opt/rust/hack doctor --fix --only install-daemon-version --yes --json > foreign;then exit 11;fi
  grep -q 'matching CLI' foreign
  test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
fi
if [ "$repair" = linked ]; then
  # The parent's cleanup finished before a competing foreground daemon
  # claimed the state. The detached child has no second cleanup pass.
  if HACK_DAEMON_FRESH_START=1 timeout 6 /opt/rust/hack daemon start --foreground > late 2>&1; then
    exit 13
  else
    test "$?" = 1
  fi
  test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
  ln "$cli" "$HOME/bin/preserved"
fi
cp /opt/rust/hack "$HOME/bin/next"
chmod 700 "$HOME/bin/next"
mv "$HOME/bin/next" "$cli"
test "$(readlink "/proc/$owner/exe")" = "$cli (deleted)"
# Only the installation that replaced this exact path can restart the peer.
assert_refused /opt/rust/hack
if [ "$repair" = manual ]; then
  (export HACK_CANDIDATE_ENTRYPOINT=hack-next HACK_RUNTIME_BACKEND=compose
   assert_refused "$cli")
fi
if [ "$repair" = linked ]; then
  # A procfs suffix alone does not prove replacement. The old image is still linked.
  if "$cli" doctor --fix --only install-daemon-version --yes --json > linked; then exit 12; fi
  assert_refused "$cli"
  kill -TERM "$owner"
  wait "$owner" || :
  echo "Kept the peer whose image has another name."
  continue
fi
if [ "$repair" = same ] || [ "$repair" = stop ]; then
  if [ "$repair" = same ]; then
    "$cli" daemon start --json > same
    /opt/bun --no-install -e '
      const result=await Bun.file("same").json();
      if(!result.ok || result.data.action!=="none" || !result.data.daemon.compatible)process.exit(15);
    '
    test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
  fi
  "$cli" daemon stop --json > stopped
  wait "$owner" || :
  test ! -e "$HACK_HOME/daemon/hackd.pid"
  test ! -S "$HACK_HOME/daemon/hackd.sock"
  echo "$repair: stopped the original peer."
  continue
fi
"$cli" doctor --install-checks --json > result
"$cli" doctor --fix --only install-daemon-version --json > preview
/opt/bun --no-install -e '
 const json=async path=>(await Bun.file(path).json()).data.checks;
 const reports=await json("result"),preview=await json("preview");
 const version=reports.find(i=>i.id==="install-daemon-version");
 const shared=reports.find(i=>i.id==="install-shared-home");
 console.log(version.status,shared.status,preview[0].detail.slice(0,60));
 if(version.status!=="warn"||shared.status!=="ok"||!preview[0].detail.startsWith("Preview: restart"))process.exit(2)
'
test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
# An unsafe service path must fail before the working peer is stopped.
mkdir -p "$HOME/.local"
ln -s /tmp "$HOME/.local/bin"
case "$repair" in
  doctor) set -- doctor --fix --only install-daemon-version --yes --json ;;
  restart) set -- daemon restart --json ;;
  *) set -- daemon start --json ;;
esac
if [ "$repair" = reconcile ]; then export HACK_DAEMON_RECONCILE_ONLY=1; fi
if "$cli" "$@" > unsafe; then exit 20; else test "$?" = 1; fi
unset HACK_DAEMON_RECONCILE_ONLY
grep -Fq 'unsafe PATH' unsafe
test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
kill -0 "$owner"
mv "$HOME/.local/bin" "$HOME/unsafe-$repair"
if [ "$repair" = doctor ];then
  "$cli" doctor --fix --only install-daemon-version --yes --json > after
  grep -Fq 'Verified hackd' after
else
  if [ "$repair" = manual ]; then
    "$cli" daemon start --json > after
  elif [ "$repair" = restart ]; then
    "$cli" daemon restart --json > after
  else
    HACK_DAEMON_RECONCILE_ONLY=1 "$cli" daemon start --json > after
  fi
  /opt/bun --no-install -e '
    const result=await Bun.file("after").json();
    if(!result.ok || result.data.action!=="restarted" ||
       !result.data.daemon.compatible || !result.data.stale_reasons.includes("version-mismatch"))process.exit(9);
  '
fi
wait "$owner" || :
current=$(cat "$HACK_HOME/daemon/hackd.pid")
test "$current" != "$owner"
test "$(readlink "/proc/$current/exe")" = "$cli"
grep -Fzxq "PATH=$HOME/bin:/usr/local/bin:/usr/bin:/bin:$HOME/.local/bin:$HOME/.bun/bin:$HOME/.hack/bin" "/proc/$current/environ"
"$cli" daemon start --json > again
"$cli" daemon status --json > status
/opt/bun --no-install -e '
  const again=await Bun.file("again").json(), status=await Bun.file("status").json();
  if(!again.ok || again.data.action!=="none" || !status.running || !status.api_compatible ||
     status.version!==status.cli_version || status.pid!==Number(process.argv[1]))process.exit(16);
' "$current"
"$cli" doctor --install-checks --json > current
"$cli" doctor --fix --only install-daemon-version --yes --json > repeat
grep -q 'already matches' repeat
test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$current"
"$cli" daemon stop --json > stopped
test ! -S "$HACK_HOME/daemon/hackd.sock"
echo "$repair: daemon $old -> $expected, preview, verified restart, repeat and shutdown passed."
done

# A matching executable path, PID, socket and status reply are insufficient
# when a different command owns the listener.
cp /opt/bun "$cli"
chmod 700 "$cli"
"$cli" --no-install -e '
  Bun.serve({
    unix: process.env.HACK_HOME + "/daemon/hackd.sock",
    fetch: () => Response.json({status:"ok", pid:process.pid, version:"0.1.0"})
  });
' > unrelated.out 2> unrelated.err &
owner=$!
i=0
while [ ! -S "$HACK_HOME/daemon/hackd.sock" ]; do
  kill -0 "$owner"
  i=$((i+1))
  if [ "$i" -gt 50 ]; then exit 17; fi
  sleep 0.1
done
test "$(readlink "/proc/$owner/exe")" = "$cli"
echo "$owner" > "$HACK_HOME/daemon/hackd.pid"
cp /opt/rust/hack "$HOME/bin/next"
chmod 700 "$HOME/bin/next"
mv "$HOME/bin/next" "$cli"
if "$cli" daemon status --json > unrelated; then exit 18; else test "$?" = 1; fi
/opt/bun --no-install -e '
  const status=await Bun.file("unrelated").json();
  if(!status.running || !status.api_reachable || status.status!=="incompatible" ||
     status.version!=="0.1.0" || status.pid!==Number(process.argv[1]))process.exit(19);
' "$owner"
assert_refused "$cli"
test -S "$HACK_HOME/daemon/hackd.sock"
kill -TERM "$owner"
wait "$owner" || :
echo "Kept the unrelated process and its PID file."
PEER
