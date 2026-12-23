#!/usr/bin/env bash
# Compare daemon management without access to host service managers.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-daemon-manager.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi
compiler="$(dirname "$3")/hack-config-compiler"
test -x "$compiler"

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=512m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(realpath "$compiler")",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 75 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin" "$HACK_HOME/daemon"
export PATH="$HOME/bin:$PATH"
cat > "$HOME/bin/systemctl" <<'SH'
#!/bin/sh
set -eu
echo "$*" >>"$HOME/ctl"
case "$(cat "$HOME/mode")" in
  absent) exit 127 ;;
  bus) echo 'Failed to connect to bus: no user bus in fixture' >&2; exit 1 ;;
  unavailable) echo 'System has not been booted with systemd as init system' >&2;exit 1 ;;
  empty|reload)
    case "$*" in
      *--property=UnitPath) echo "UnitPath=$HOME/.config/systemd/user" ;;
      *show-environment) echo "HOME=$HOME" ;;
      *daemon-reload) exit 47 ;;
      *--property=Version) echo Version=255 ;;
      *'show hackd.service'*) printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nMainPID=0\nNeedDaemonReload=no\nFragmentPath=\nDropInPaths=\n' ;;
      *) exit 5;;
    esac ;;
esac
SH
for exe in loginctl docker;do
  printf '#!/bin/sh\nexit 1\n' > "$HOME/bin/$exe"
done
chmod 700 "$HOME/bin/"*
for mode in absent unavailable bus empty;do
  echo "$mode" > "$HOME/mode"
  echo "systemd: $mode"
  for tool in ref rust;do
    cli="/opt/$tool/hack"
    "$cli" daemon uninstall >out 2>err
    cat out err |grep -Fq 'hackd.service was not installed'
    test ! -e "$HACK_HOME/daemon/hackd.pid"
    if test "$mode" = empty;then continue;fi
    result=0
    "$cli" daemon install --json >"$tool-result" 2>err || result=$?
    test "$result" = 1
    test -f "$HACK_HOME/daemon/hackd.pid"
    "$cli" daemon stop --json >stopped 2>err
    test ! -e "$HACK_HOME/daemon/hackd.pid"
  done
  if test "$mode" != empty;then
    /opt/bun -e '
const assert=require("node:assert/strict")
function read(which){
 const r=JSON.parse(require("node:fs").readFileSync(which+"-result","utf8"))
 assert.equal(r.ok,false)
 assert.equal(r.error.code,"E_DAEMON_SERVICE")
 const d=r.error.detail
 assert.equal(d.daemon.running,true)
 assert.ok(d.daemon.pid>1)
 d.daemon.pid=null
 return r
}
assert.deepEqual(read("ref"),read("rust"))'
  fi
done
echo 'a failed reload does not repeat the install'
echo reload > "$HOME/mode"
: > "$HOME/ctl"
result=0
/opt/rust/hack daemon install --json >failed 2>err || result=$?
test "$result" = 1
test -f "$HOME/.config/systemd/user/hackd.service"
test "$(grep -c daemon-reload "$HOME/ctl")" = 1
test ! -e "$HACK_HOME/daemon/hackd.pid"
! grep -q -E '( enable | start )' "$HOME/ctl"
/opt/bun -e 'const r=JSON.parse(require("node:fs").readFileSync("failed","utf8"))
if(r.error.code!=="E_DAEMON_SERVICE"||r.error.detail.manager!=="systemd"||r.error.detail.action!=="installed"||r.error.detail.daemon.running)process.exit(1)'
echo 'detached fallback and unavailable manager agree'
PEER
