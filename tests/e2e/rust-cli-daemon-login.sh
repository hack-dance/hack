#!/usr/bin/env bash
# Exercise service-only replay in a networkless Linux container. Docker
# responses, the user account, and the systemd launcher are fixtures.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 2 || ! -x $1 || ! -f $1 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-daemon-login.sh RUST_CLI LOCAL_IMAGE" >&2
  exit 2
fi

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=512m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_SYSTEMD_DISABLE=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 75 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

if command -v docker >/dev/null;then exit 9;fi
project="$HOME/project"
mkdir -p "$HACK_HOME/bin" "$HOME/.docker" "$project/.hack"
printf '{"name":"autodemo","internal":{"dns":false,"tls":false}}\n' > "$project/.hack/hack.config.json"
printf 'services:\n  api:\n    image: scratch\n' > "$project/.hack/docker-compose.yml"
printf '{"version":1,"projects":[{"id":"auto","name":"autodemo","repoRoot":"%s/project","projectDir":"%s/project/.hack","projectDirName":".hack","createdAt":"2026-02-03T00:00:00Z","autostart":{"branch":null,"paused":false,"lastAttemptBootId":null,"lastResult":null}}]}\n' "$HOME" "$HOME" > input
registry=$HACK_HOME/projects.json
config=$HACK_HOME/hack.config.json
cat > "$HACK_HOME/bin/docker" <<'SH'
#!/bin/sh
set -eu
if test "${HACK_AUTOSTART_LOGIN:-}" = 1; then
  echo "$1" >> "$HOME/login"
  test "$HACK_DAEMON_AUTOSTART_DISABLE" = 1
  test "$HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK" = 1
  test -z "${HACK_DAEMON_LOGIN_SERVICE:-}"
  case "$1" in
    info)
      case "$(cat "$HOME/mode")" in
        waiting) exit 2 ;;
        blocked) sleep 25; exit 2 ;;
        *) echo fixture ;;
      esac ;;
    ps) test "$(cat "$HOME/mode")" = dispatch || echo 0123456789ab ;;
    inspect) echo 'api|running|0' ;;
    *) echo unexpected >> "$HOME/extra";exit 42 ;;
  esac
else
  case "$1" in
    events)
      while test ! -e "$HOME/refresh";do sleep .05;done
      printf '%s\n' '{"Action":"start","Type":"container"}'
      sleep 35 ;;
    *) echo "$1" >> "$HOME/inventory";test "$1" != info || echo fixture ;;
  esac
fi
SH
cat > "$HACK_HOME/bin/systemd-run" <<'SH'
#!/bin/sh
set -eu
test "$HACK_AUTOSTART_PROJECT_ID" = auto
test "$HACK_AUTOSTART_LOGIN" = 1
test "$1 $2 $3" = '--user --scope --quiet'
case "$4" in --unit=hack-autostart-*) ;; *) exit 51;; esac
shift 4
test "$*" = "/opt/rust/hack up -d --no-interactive --json --path $HOME/project"
echo scope >> "$HOME/login"
echo '{"ok":true}'
SH
chmod 700 "$HACK_HOME/bin/docker" "$HACK_HOME/bin/systemd-run"

owner=""
cleanup(){
  if test -n "$owner";then
    kill -TERM "$owner" 2>/dev/null || :
    wait "$owner" || :
  fi
}
trap cleanup EXIT
ready(){
  for n in $(seq 1 300);do
    if grep -q "$2" "$1" 2>/dev/null;then return;fi
    kill -0 "$owner"
    sleep .025
  done
  printf 'Did not observe %s\n' "$2" >&2
  exit 82
}
start(){
  : > "$HOME/inventory"
  : > "$HOME/login"
  echo "$1" > "$HOME/mode"
  env HACK_DAEMON_LOGIN_SERVICE="$2" HACK_DAEMON_AUTOSTART_DISABLE="$3" /opt/rust/hack daemon start --foreground >stdout 2>stderr &
  owner=$!
  ready "$HOME/inventory" ps
}
stop(){
  kill -TERM "$owner"
  wait "$owner"
  owner=""
  test ! -f "$HACK_HOME/daemon/hackd.pid"
}
fresh(){
  cp input "$registry"
  printf '{"controlPlane":{"daemon":{"autostartEngineWaitMs":%s}}}\n' "$1" > "$config"
}
fresh 1000
echo 'only a login service gets a pass'
start live 0 0
stop
test ! -s "$HOME/login"
start live 1 1
stop
test ! -s "$HOME/login"
cmp input "$registry"
echo 'invalid configuration cannot authorize a login'
fresh 0
start live 1 0
ready "$HACK_HOME/daemon/hackd.log" 'Autostart could not complete'
stop
cmp input "$registry"
test ! -s "$HOME/login"
echo 'stop during readiness'
fresh 30000
start blocked 1 0
ready "$HOME/login" info
stop
/opt/bun -e 'const data=require(process.env.HACK_HOME+"/projects.json"), g=data.autostartGlobal.loginRun
if(g.inProgress||g.waitingForEngine||g.pending.length||data.projects[0].autostart.lastAttemptBootId!==null) process.exit(1)'

echo 'resume only after a healthy inventory'
fresh 350
start waiting 1 0
ready "$HOME/login" info
ready "$registry" '"inProgress": *false'
/opt/bun -e 'const data=require(process.env.HACK_HOME+"/projects.json"), g=data.autostartGlobal.loginRun
if(g.inProgress||!g.waitingForEngine||g.pending.length!==1||data.projects[0].autostart.lastAttemptBootId!==null) process.exit(1)'
echo live > "$HOME/mode"
touch "$HOME/refresh"
ready "$registry" already_running
stop
test "$(grep -c '^inspect$' "$HOME/login")" = 1
cp "$registry" completed
start live 1 0
stop
test ! -s "$HOME/login"
cmp completed "$registry"
echo 'Linux scope and boot claim'
fresh 3000
start dispatch 1 0
ready "$registry" '"status": *"started"'
stop
test "$(grep -c '^scope$' "$HOME/login")" = 1
/opt/bun -e 'const data=require(process.env.HACK_HOME+"/projects.json"),g=data.autostartGlobal.loginRun
if(g.inProgress||g.waitingForEngine||g.started[0]!=="auto"||!data.projects[0].autostart.lastAttemptBootId)process.exit(1)'
test ! -e "$HOME/extra"
echo 'daemon startup and login behavior passed'
PEER
