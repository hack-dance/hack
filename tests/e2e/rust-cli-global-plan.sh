#!/usr/bin/env bash
# Compare read-only administrator plans without access to host service managers.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-global-plan.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 150 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1
cat > "$HOME/bin/docker" <<'DOCKER'
#!/bin/sh
echo "$*" >>"$HOME/trace"
case "$*" in
    info) case "$MODE" in down) exit 1;; unknown) exit 127;; *) echo running;; esac ;;
    'network inspect hack-dev')
        case "$MODE" in
           unknown|missing) exit 1 ;;
           fixed) echo '[{"IPAM":{"Config":[{"Subnet":"172.30.0.0/16"}]}}]' ;;
           *) echo '[{}]' ;;
        esac ;;
    *) touch "$HOME/forbidden";exit 1 ;;
esac
DOCKER
cat > "$HOME/bin/systemctl" <<'CTL'
#!/bin/sh
case "$1" in is-active|show|--version) exit 3 ;;esac
touch "$HOME/forbidden"
exit 1
CTL
for name in sudo brew launchctl;do
   printf '#!/bin/sh\ntouch "$HOME/forbidden"\nexit 1\n' >"$HOME/bin/$name"
done
chmod 700 "$HOME/bin/"*
export MODE
for MODE in dynamic missing down unknown fixed native selected slim;do
   export HACK_RUNTIME_BACKEND=compose HACK_EXECUTION_MODE=full
   unset HACK_NATIVE_BINARY
   if test "$MODE" = native;then export HACK_RUNTIME_BACKEND=native;fi
   if test "$MODE" = selected;then export HACK_RUNTIME_BACKEND=native HACK_NATIVE_BINARY="$HOME/bin/never-run";fi
   if test "$MODE" = slim;then export HACK_EXECUTION_MODE=slim;fi
   for action in install trust;do
       for tool in ref rust;do
            : >"$HOME/trace"
            code=0
            "/opt/$tool/hack" --no-interactive global "$action" --plan --json >"$tool.json" 2>err || code=$?
            echo "$MODE $action $tool $code"
            echo "$code" >"$tool.code"
            test ! -e "$HOME/forbidden"
            test ! -e "$HACK_HOME/caddy"
            test ! -e "$HACK_HOME/hack.config.json"
            if test "$action" = trust || test "$MODE" = native || test "$MODE" = slim || test "$MODE" = selected;then test ! -s "$HOME/trace";fi
       done
       cmp ref.code rust.code
       /opt/bun -e 'const read=p=>Bun.file(p+".json").json();const a=await read("ref"),b=await read("rust");if(!Bun.deepEquals(a,b)){const x=a.data??a.error?.detail?.plan,y=b.data??b.error?.detail?.plan;console.error(Array.from(new Set([...Object.keys(x??{}),...Object.keys(y??{})])).filter(k=>!Bun.deepEquals(x?.[k],y?.[k])));process.exit(1)}'
   done
done
echo "Administrator plans matched without running a planned action."
PEER
