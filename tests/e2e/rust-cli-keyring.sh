#!/usr/bin/env bash
# Run in a disposable Linux test container with dbus-run-session, libsecret,
# gnome-keyring-daemon and util-linux script. Pass the Rust and TS
# executables and optionally Bun to generate an isolated store fixture.
set -euo pipefail
umask 077
[[ ( $# == 2 || $# == 3 ) && $(uname -s) == Linux && -x $1 && -x $2 ]]
root=$(mktemp -d "${TMPDIR:-/tmp}/keyring.XXXXXXXX")
trap 'rm -r -- "$root"' EXIT
mkdir "$root/run" "$root/home" "$root/bin"
install -m 700 "$1" "$root/bin/rust"
install -m 700 "$2" "$root/bin/reference"
if [[ $# == 3 ]]; then install -m 700 "$3" "$root/bin/fixture"; fi
cd "$root"
bus=(dbus-run-session)
if [[ -n ${HACK_TEST_SESSION_CONFIG:-} ]]; then
  bus+=("--config-file=$HACK_TEST_SESSION_CONFIG")
fi
# Only this new private bus and temporary home are visible to either CLI.
env -i PATH="/usr/bin:/bin:${HACK_TEST_KEYRING_BIN:-/usr/bin}" \
  HOME="$root/home" XDG_RUNTIME_DIR="$root/run" TMPDIR="$root" \
  LD_LIBRARY_PATH="${HACK_TEST_LIBSECRET_DIR:-}" NO_COLOR=1 TERM=xterm-256color \
  HACK_KEYCHAIN_TIMEOUT_MS=4000 HACK_HOST_PROBES_DISABLE=1 \
  HACK_DAEMON_AUTOSTART_DISABLE=1 "${bus[@]}" -- bash -eu <<'CHECK'
set -o pipefail
umask 077
test -n "$DBUS_SESSION_BUS_ADDRESS"
export GNOME_KEYRING_CONTROL="$XDG_RUNTIME_DIR/keyring"
mkdir "$GNOME_KEYRING_CONTROL"
openssl rand -hex 32 | tr -d '\n' | gnome-keyring-daemon --unlock --components=secrets >/dev/null
gnome-keyring-daemon --start --components=secrets >/dev/null
dbus-send --session --dest=org.freedesktop.DBus --type=method_call --print-reply \
  /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner string:org.freedesktop.secrets | grep -q 'boolean true'
put(){
  # Keep the synthetic marker off the command line and capture no transcript.
  (sleep 0.5; printf '%s\r' "$value") | timeout 8 script -qefc \
    "./bin/$1 secrets set fixture --service selftest" /dev/null 2>/dev/null |
    (out=$(cat); case "$out" in *"$value"*) exit 80;; *'Stored secret'*) :;; *) exit 81;; esac)
}
for src in reference rust; do
  if [[ "$src" == reference ]]; then dst=rust; else dst=reference; fi
  value=$(openssl rand -hex 32)
  put "$src"
  "./bin/$dst" secrets get fixture --service selftest | cmp - <(printf '%s\n' "$value")
  rc=0
  "./bin/$dst" secrets get fixture --service other >out 2>err || rc=$?
  [[ $rc == 1 && ! -s out ]] && grep -q 'No secret found' err || exit 82
  rc=0
  "./bin/$dst" secrets delete fixture --service selftest >out 2>err || rc=$?
  [[ $rc == 1 && ! -s out ]] && grep -q E_INTERACTIVE_REQUIRED err || exit 83
  value=$(openssl rand -hex 31)
  put "$dst"
  "./bin/$src" secrets get fixture --service selftest | cmp - <(printf '%s\n' "$value")
  "./bin/$dst" secrets delete fixture --service selftest --yes >/dev/null
  rc=0
  "./bin/$src" secrets get fixture --service selftest >out 2>err || rc=$?
  [[ $rc == 1 && ! -s out ]] && grep -q 'No secret found' err || exit 84
  echo "$src to $dst passed"
done
# Optional synthetic store writer for the legacy Bun-compatible envelope.
if [[ -x ./bin/fixture ]]; then
  value=$(openssl rand -hex 32)
  (sleep 0.5; printf '%s\r' "$value") | timeout 8 script -qefc \
    "./bin/reference secrets set encrypted-file-key --service hack-secrets-backend" /dev/null >/dev/null
  mkdir -p "$HOME/.hack"
  db="$HOME/.hack/secrets.enc.json"
  key="$HOME/.hack/secrets-file.key"
  cat > seed.js <<'FIXTURE'
const {createCipheriv,createHash,randomBytes}=require("node:crypto");
const key = require("node:fs").readFileSync(0);
const iv=randomBytes(12);
const cipher=createCipheriv("aes-256-gcm",createHash("sha256").update(key).digest(),iv);
const body=Buffer.concat([cipher.update('{"version":1,"entries":{}}'),cipher.final()]);
process.stdout.write(JSON.stringify({version:1,algorithm:"aes-256-gcm",iv:iv.toString("base64"),tag:cipher.getAuthTag().toString("base64"),ciphertext:body.toString("base64")}));
FIXTURE
  openssl rand -hex 32 | ./bin/fixture seed.js > "$db"
  rc=0
  ./bin/rust env backend use encrypted_file --provision-key --json >out 2>err || rc=$?
  [[ $rc == 1 && ! -e "$key" ]] && grep -q 'recovered key does not open' out || exit 85
  printf '%s' "$value" | ./bin/fixture seed.js > "$db"
  # A recoverable store cannot be retired. Check the active OS key and
  # the same opener shadowed by a process override before provisioning.
  for bin in rust reference; do
    rc=0
    "./bin/$bin" secrets retire-store --yes --allow-unchecked >out 2>err || rc=$?
    [[ $rc == 1 && -s "$db" && ! -e "$key" ]] && grep -q 'opens with the key in use' err || exit 86
    rc=0
    HACK_SECRETS_FILE_KEY=other "./bin/$bin" secrets retire-store --yes --allow-unchecked >out 2>err || rc=$?
    [[ $rc == 1 && -s "$db" && ! -e "$key" ]] && grep -q 'OS keychain' err || exit 87
  done
  echo 'Active and shadowed OS keys both prevented retirement'
  ./bin/rust env backend use encrypted_file --provision-key --json >out
  grep -Eq '"source":[[:space:]]*"keychain"' out
  cmp -s "$key" <(printf '%s\n' "$value")
  [[ $(stat -c %a "$key") == 600 ]]
  ./bin/rust secrets delete encrypted-file-key --service hack-secrets-backend --yes >/dev/null
  echo 'OS recovery authenticated an existing store and refused a mismatch'
fi
CHECK
