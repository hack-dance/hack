#!/usr/bin/env bash
# Compare DNS command selection and refusals without touching the host resolver.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-global-dns.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
cat > "$HOME/bin/docker" <<'SH'
#!/bin/sh
echo docker >/tmp/disallowed
exit 70
SH
chmod 700 "$HOME/bin/docker"

check() {
    name="$1"
    shift
    for tool in ref rust;do
        code=0
        "/opt/$tool/hack" --no-interactive global dns "$@" >"$tool.out" 2>"$tool.err" || code=$?
        echo "$code" >"$tool.code"
        test ! -e /tmp/disallowed
        test ! -e "$HACK_HOME/native-runtime"
    done
    echo "$engine $name"
    test "$(cat ref.code)" = 1
    cmp ref.code rust.code
    cmp ref.err rust.err
    if test -s ref.out;then
        /opt/bun -e 'const f=p=>Bun.file(p+".out").json();if(!Bun.deepEquals(await f("ref"),await f("rust")))process.exit(1)'
    else
        test ! -s rust.out
    fi
}
for engine in compose native;do
    export HACK_RUNTIME_BACKEND=$engine
    check default preview
    check usage preview --json
    check missing activate
    check missing-deactivate deactivate
    check built-in activate --domain HACK.LOCAL
    check invalid preview --domain bad...name --json
    check numeric preview --domain web.123 --json
    check custom preview --domain abc.test
    check selected preview --domain v5.hack.gy --json
    check activate activate --domain abc.test
    check deactivate deactivate --domain abc.test
    check relay deactivate --domain hack.local
    mkdir -p "$HACK_HOME"
    printf '%s\n' '{"default_domain":"example.test"}' >"$HACK_HOME/hack.config.json"
    check configured preview --json
    printf '%s\n' '{"default_domain":"hack.gy"}' >"$HACK_HOME/hack.config.json"
    check configured-built-in preview
    mv "$HACK_HOME/hack.config.json" "/tmp/$engine.json"
done
echo "Compared domain selection, usage and platform errors without a live DNS change."
PEER
