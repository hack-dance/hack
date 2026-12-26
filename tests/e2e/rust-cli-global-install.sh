#!/usr/bin/env bash
# Compare global stack installation without access to host service managers.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-global-install.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1 HACK_RUNTIME_BACKEND=compose
cat >"$HOME/bin/docker" <<'DOCKER'
#!/bin/sh
set -eu
echo "$*" >>"$HOME/trace"
case "$*" in
    info*|*'compose version'*) echo 'v2.33.0' ;;
    'context show') echo default ;;
    version*) echo "$ENGINE.0.1" ;;
    'network inspect hack-dev')
        if [ "$IP" = create ] && [ ! -e "$HOME/created" ];then exit 1;fi
        if [ "$IP" = dynamic ];then echo '[{}]';else echo '[{"IPAM":{"Config":[{"Subnet":"172.30.0.0/16"}]}}]';fi ;;
    'network inspect hack-logging') echo '[{}]' ;;
    'network create hack-dev'*)
        touch "$HOME/created"
        if [ "$IP" = create ];then exit 11;fi ;;
    *' up -d'*)
        test -f "$HACK_HOME/caddy/docker-compose.yml"
        exit 37 ;;
    # The container left by a refused port. Neither frontend may remove it
    # before reading why Docker could not start it.
    'ps --all '*label=com.docker.compose.service=caddy*)
        if [ -n "$BOUND" ] && [ ! -e "$HACK_HOME/removed" ];then echo "$CADDY";fi ;;
    'inspect --format {{.State.Error}} '*) echo "$BOUND" ;;
    'inspect --type container --format '*.State.Error*" $CADDY")
        printf '{"id":"%s","status":"created","started":"0001-01-01T00:00:00Z","error":"%s","project":"hack-dev-proxy","service":"caddy","oneoff":"False","dir":"%s/caddy"}\n' "$CADDY" "$BOUND" "$HACK_HOME" ;;
    "rm $CADDY") touch "$HACK_HOME/removed" ;;
    'rm '*) exit 90 ;;
    *) exit 0 ;;
esac
DOCKER
chmod 700 "$HOME/bin/docker"
# No listener is visible here. The recorded error must be enough.
for tool in ss lsof;do
    printf '#!/bin/sh\nexit 1\n' >"$HOME/bin/$tool"
    chmod 700 "$HOME/bin/$tool"
done
CADDY=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
BOUND=
export IP ENGINE BOUND CADDY HACK_MUTAGEN_VERSION=fixture
hint='hack config set --global proxy.bind_address 127.0.0.1 && hack global install'
# The same optional setup runs with Docker present. A removed mux must
# stop the install before either frontend tries to change the networks.
for tool in ref rust;do
    export HACK_HOME="$HOME/mux-$tool"
    mkdir -m 700 "$HACK_HOME"
    : >"$HOME/trace"
    exit_code=0
    HACK_SESSIONS_MUX=zellij "/opt/$tool/hack" --no-interactive global install >out 2>err || exit_code=$?
    test "$exit_code" = 1
    grep -Fq 'sessions.mux=zellij was removed' err
    test "$(grep -c 'mutagen not installed' out)" = 1
    if grep -Eq 'network create| up -d' "$HOME/trace";then exit 1;fi
    test ! -e "$HACK_HOME/caddy"
done
for variant in current dynamic create ipv6 logging bound;do
    ENGINE=29
    IP=fixed
    BOUND=
    initial='{}'
    case "$variant" in
        dynamic) ENGINE=24;IP=dynamic ;;
        create) IP=create ;;
        ipv6) initial='{"proxy":{"bind_address":"::1"}}' ;;
        logging) initial='{"logging":{"enabled":true},"proxy":{"bind_address":"127.0.0.1"}}' ;;
        bound) BOUND='failed to bind host port 0.0.0.0:443/tcp: address already in use' ;;
    esac
    for tool in ref rust;do
        export HACK_HOME="$HOME/$variant-$tool"
        mkdir -m 700 "$HACK_HOME"
        printf '%s\n' "$initial" >"$HACK_HOME/hack.config.json"
        : >"$HOME/trace"
        rm -f "$HOME/created"
        exit_code=0
        "/opt/$tool/hack" --no-interactive global install >out 2>err || exit_code=$?
        echo "$variant $tool $exit_code"
        if [ "$exit_code" != 37 ];then tail -6 err|cut -c1-170;tail -7 "$HOME/trace";exit 1;fi
        test "$(grep -c 'mutagen not installed' out)" = 1
        test "$(grep -c ' up -d' "$HOME/trace")" = 1
        # Name the setting only for a port, then remove only the container
        # that never started. The failed start is never repeated.
        if [ "$variant" = bound ];then
            cat out err | grep -Fq 'could not start on ports 80 and 443'
            cat out err | grep -Fq "$hint"
            test "$(grep '^rm ' "$HOME/trace")" = "rm $CADDY"
        else
            cat out err | grep -Fq 'did not report a problem with ports 80 or 443'
            if cat out err | grep -Fq "$hint";then exit 1;fi
            if grep -q '^rm ' "$HOME/trace";then exit 1;fi
        fi
        test ! -e "$HACK_HOME/.global-install-version"
        test -s "$HACK_HOME/caddy/Corefile"
        test "$(find "$HACK_HOME/schemas" -name '*.json'|wc -l)" = 4
        if [ "$IP" = create ];then test "$(grep -c '^network create hack-dev' "$HOME/trace")" = 1;fi
        if [ "$variant" = logging ];then
            test -s "$HACK_HOME/logging/grafana/dashboards/hack-logs.json"
            test "$(stat -c %a "$HACK_HOME/logging/grafana/dashboards")" = 755
            for doc in caddy/Corefile logging/loki.yaml logging/grafana/dashboards/hack-logs.json;do
                test "$(stat -c %a "$HACK_HOME/$doc")" = 644
            done
        fi
    done
    a="$HOME/$variant-ref"
    b="$HOME/$variant-rust"
    for path in caddy/Corefile caddy/docker-compose.yml schemas; do diff -qr "$a/$path" "$b/$path";done
    if [ "$variant" = logging ];then diff -qr "$a/logging" "$b/logging";fi
done
# Follow the advice after the refused bind. The Rust mount has no companion.
# The fake engine still fails, so each explicit retry must report its one start.
BOUND=
for address in 127.0.0.1 ::1;do
    host="$address"
    if [ "$address" = ::1 ];then host='[::1]';fi
    for tool in ref rust;do
        export HACK_HOME="$HOME/bound-$tool"
        "/opt/$tool/hack" --no-interactive config set --global proxy.bind_address "$address" >out 2>err
        : >"$HOME/trace"
        exit_code=0
        "/opt/$tool/hack" --no-interactive global install >out 2>err || exit_code=$?
        echo "rebind $address $tool $exit_code"
        test "$exit_code" = 37
        test "$(grep -c ' up -d' "$HOME/trace")" = 1
        test ! -e "$HACK_HOME/.global-install-version"
        for port in 80 443;do
            grep -Fq "\"$host:$port:$port\"" "$HACK_HOME/caddy/docker-compose.yml"
        done
    done
    diff -qr "$HOME/bound-ref/caddy/docker-compose.yml" "$HOME/bound-rust/caddy/docker-compose.yml"
done
echo "Matched the installed files, port advice, changed bindings and original proxy failure."
PEER
