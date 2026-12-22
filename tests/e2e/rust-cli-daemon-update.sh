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
for repair in doctor reconcile linked; do
cp /opt/prior/hack "$cli"
chmod 700 "$cli"
old=$("$cli" --version)
expected=$(/opt/rust/hack --version)
test "$expected" != "$old"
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
if /opt/rust/hack doctor --fix --only install-daemon-version --yes --json > foreign;then exit 11;fi
grep -q 'matching CLI' foreign
test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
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
if [ "$repair" = linked ]; then
  # A procfs suffix alone does not prove replacement. The old image is still linked.
  if "$cli" doctor --fix --only install-daemon-version --yes --json > linked; then exit 12; fi
  test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$owner"
  kill -0 "$owner"
  kill -TERM "$owner"
  wait "$owner" || :
  echo "Kept the peer whose image has another name."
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
if [ "$repair" = doctor ];then
  "$cli" doctor --fix --only install-daemon-version --yes --json > after
  grep -Fq 'Verified hackd' after
else
  HACK_DAEMON_RECONCILE_ONLY=1 "$cli" daemon start --json > after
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
"$cli" doctor --install-checks --json > current
"$cli" doctor --fix --only install-daemon-version --yes --json > repeat
grep -q 'already matches' repeat
test "$(cat "$HACK_HOME/daemon/hackd.pid")" = "$current"
"$cli" daemon stop --json > stopped
test ! -S "$HACK_HOME/daemon/hackd.sock"
echo "$repair: daemon $old -> $expected, preview, verified restart, repeat and shutdown passed."
done
PEER
