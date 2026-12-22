#!/usr/bin/env bash
# Exercise a simulated system Docker socket in a disposable networkless
# container. Never expose the host Docker socket, NSS files, or trust store.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-global-trust.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi
compiler="$(dirname "$3")/hack-config-compiler"
test -x "$compiler"
stage=$(mktemp -d)
trap 'rm -f "$stage/rust" "$stage/ref" "$stage/compiler" "$stage/bun" "$stage/fixtures"; rmdir "$stage"' EXIT
# With every capability dropped, root cannot execute a user-only build.
# Publish executable copies inside a private temporary directory.
install -m 755 "$1" "$stage/rust"
install -m 755 "$3" "$stage/ref"
install -m 755 "$compiler" "$stage/compiler"
install -m 755 "$(command -v bun)" "$stage/bun"
install -m 644 tests/helpers/ca-certificates.ts "$stage/fixtures"
stage=$(realpath "$stage")
unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
docker run --rm --init -i --pull=never --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges --pids-limit 96 --cpus 2 --user 0:0 \
  --tmpfs /tmp:exec,rw,nosuid,nodev,size=384m,mode=1777 \
  --tmpfs /run:rw,nosuid,nodev,size=8m,mode=0755 \
  --tmpfs /usr/local/bin:exec,rw,nosuid,nodev,size=2m,mode=0755 \
  --mount type=bind,src="$stage/rust",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$stage/ref",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$stage/compiler",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$stage/fixtures",dst=/opt/ca.ts,readonly \
  --mount type=bind,src="$stage/bun",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/test -e HACK_HOME=/tmp/test/.hack \
  -e HACK_DAEMON_AUTOSTART_DISABLE=1 -e HACK_NO_INTERACTIVE=1 \
  -e HACK_RUNTIME_BACKEND=compose -e HACK_HOST_PROBES_DISABLE=1 -e NO_COLOR=1 \
  "$image" timeout 180 /bin/sh -eu <<'PEER'
umask 077
test ! -e /usr/bin/docker
test ! -e /bin/docker
test ! -e /run/docker.sock
mkdir -p "$HOME/bin" "$HACK_HOME/caddy"
printf '#!/bin/sh\necho called >>/tmp/untrusted\nexit 73\n' >"$HOME/bin/docker"
chmod 700 "$HOME/bin/docker"
export PATH="$HOME/bin:/usr/bin:/bin" DOCKER_HOST=unix:///tmp/never.sock DOCKER_CONTEXT=never DOCKER_CONFIG=/tmp/user
cat >/usr/local/bin/docker <<'CLIENT'
#!/bin/sh
set -eu
test "$DOCKER_HOST" = unix:///run/docker.sock
test "$DOCKER_CONFIG" = /nonexistent/hack-trusted-docker-config
test -z "${DOCKER_CONTEXT-}"
echo "$1" >>/tmp/calls
id=$(printf '%064d' 1)
if test -e /tmp/changed; then id=$(printf '%064d' 2); fi
case "$1" in
 ps) echo "$id";;
 inspect) printf '{"id":"%s","project":"hack-dev-proxy","service":"caddy","running":true}\n' "$id";;
 cp)
   test "$2" = "$id:/data/caddy/pki/authorities/local/root.crt"
   test "$3" = -
   if test -e /tmp/rotate; then touch /tmp/changed; fi
   cat /tmp/copy.tar;;
 *) exit 70;;
esac
CLIENT
chmod 755 /usr/local/bin/docker
/opt/bun -e 'import {CURRENT_CA_PEM,OLD_CA_PEM,INTERMEDIATE_CA_PEM} from "/opt/ca.ts";
for (const [file,data] of [["root.crt",CURRENT_CA_PEM],["old",OLD_CA_PEM],["intermediate",INTERMEDIATE_CA_PEM]]) await Bun.write(file,data.trim()+"\n");
const net=require("node:net");net.createServer().listen("/run/docker.sock",()=>process.exit(0));'
test -S /run/docker.sock
tar -cf copy.tar root.crt
pki="$HACK_HOME/caddy/pki"
cert="$pki/caddy-local-authority.crt"
plan() {
  for tool in rust ref;do
    code=0
    "/opt/$tool/hack" --no-interactive global trust --plan --json >"$tool.json" 2>"$tool.err" || code=$?
    echo "$tool plan $1 status=$code"
    test "$code" = "$2" || { head -c 190 "$tool.err" >&2; exit 1; }
  done
  /opt/bun -e 'const r=await Bun.file("rust.json").json(),t=await Bun.file("ref.json").json();if(!Bun.deepEquals(r,t))process.exit(1)'
}
apply() {
  code=0
  "/opt/$1/hack" --no-interactive global trust >"$1.out" 2>"$1.err" || code=$?
  echo "$1 apply status=$code"
  test "$code" = "$2" || { head -c 220 "$1.err" >&2;exit 1; }
}
plan missing 0
test ! -e "$pki"
apply rust 0
cmp "$cert" root.crt
plan current 0
mv "$pki" /tmp/rust
apply ref 0
for file in caddy-local-authority.crt caddy-verified-authority.crt caddy-host-trust-env.sh caddy-host-trust-bundle.pem; do
  cmp "/tmp/rust/$file" "$pki/$file"
done
cp old "$cert"
plan stale 0
cmp "$cert" old
apply rust 0
cmp "$cert" root.crt
sha256sum "$pki"/* >/tmp/before
cp intermediate root.crt
tar -cf copy.tar root.crt
plan intermediate 1
apply rust 1
sha256sum -c /tmp/before >/dev/null
tar -cf copy.tar root.crt old
plan extra 3
apply rust 1
sha256sum -c /tmp/before >/dev/null
cp "$cert" root.crt
tar -cf copy.tar root.crt
: >/tmp/calls
touch /tmp/rotate
apply rust 1
test "$(grep -cx cp /tmp/calls)" = 1
test -e /tmp/changed
sha256sum -c /tmp/before >/dev/null
mv /tmp/rotate /tmp/done
mkdir -p /tmp/outside
mv "$pki/caddy-host-trust-env.sh" /tmp/outside/env
ln -s /tmp/outside/env "$pki/caddy-host-trust-env.sh"
apply rust 1
test -L "$pki/caddy-host-trust-env.sh"
sha256sum -c /tmp/before >/dev/null
test ! -e /tmp/untrusted
echo "Compared trust plans, verified exports, host bundles and refusals for invalid copies, changed services and links."
PEER
