#!/bin/bash
set -euo pipefail
umask 077
# Linux and macOS smoke test. Use a new server and isolated binary, never the caller's
# tmux client or the user's sessions. Requires tmux and jq.
client=/usr/bin/tmux
if [[ $(uname -s) == Darwin ]]; then client=/opt/homebrew/bin/tmux; fi
if [[ $# -lt 1 || $# -gt 2 || ! -x $1 || ! -f $1 || ! -x $client ]]; then
  echo 'Usage: bash tests/e2e/rust-cli-tmux.sh RUST_CLI [REFERENCE_CLI]' >&2
  exit 2
fi
scratch=$(cd "${TMPDIR:-/tmp}" && pwd -P)
if [[ $(uname -s) == Darwin ]]; then scratch=/private/tmp; fi
base=$(mktemp -d "$scratch/workspace-XXXXXXXX")
trap 'rm -r -- "$base"' EXIT
mkdir "$base/bin" "$base/.hack" "$base/tmp" "$base/demo" "$base/demo/.hack"
install -m700 "$1" "$base/bin/hack"
cd "$base/demo"
row=$(jq -cn --arg path "$PWD" '{version:1,projects:[{name:"demo",id:"demo",repoRoot:$path,projectDir:($path+"/.hack"),projectDirName:".hack",createdAt:"2026-01-01T01:01:01Z"}]}')
printf '%s\n' "$row" > "$base/.hack/projects.json"
printf '{"name":"demo"}\n' > .hack/hack.config.json
printf 'name: demo\nservices:\n  db:\n    image: scratch\n' > .hack/docker-compose.yml
printf 'version: 1\nsecretsprovider: project_key\nenvironment: default\nvalues:\n  global:\n    CHECK: initial\n  db:\n    CHECK: one\n' > .hack/hack.env.default.yaml
printf 'version: 1\nsecretsprovider: project_key\nenvironment: qa\nvalues:\n  db:\n    CHECK: two\n' > .hack/hack.env.qa.yaml
cat > "$base/bin/tmux" <<'SH'
#!/bin/sh
client=/usr/bin/tmux
if [ "$(uname -s)" = Darwin ]; then client=/opt/homebrew/bin/tmux; fi
exec "$client" -f /dev/null -S "$HOME/tmux.sock" "$@"
SH
chmod 700 "$base/bin/tmux"
run() {
  /usr/bin/env -i HOME="$base" HACK_HOME="$base/.hack" PATH="$base/bin:/usr/bin:/bin" \
    TMPDIR="$base/tmp" TERM=xterm SHELL=/bin/sh NO_COLOR=1 HACK_RUNTIME_BACKEND=compose \
    HACK_NO_INTERACTIVE=1 HACK_DAEMON_AUTOSTART_DISABLE=1 HACK_HOST_PROBES_DISABLE=1 \
    HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 "$@"
}
clean() {
 if test -S "$base/tmux.sock"; then run tmux kill-server >/dev/null 2>&1 || true; fi
 cd /
 rm -r -- "$base"
}
trap clean EXIT

# Observe a real session and an independent journal without disturbing a user's server.
mkdir -m 700 -p .hack/.internal/lifecycle
run tmux new-session -d -s sample-process -n web -e HACK_LIFECYCLE_OWNER_TOKEN=sample-confirmed 'exec /bin/sleep 180'
pid=$(run tmux display-message -p -t =sample-process: '#{pane_pid}')
journal=.hack/.internal/lifecycle/state.json
jq -n --argjson pid "$pid" --arg dir "$PWD" '{
  version:1,entries:[{projectName:"demo",branch:null,composeProject:"demo",
  backend:"tmux",sessionName:"sample-process",updatedAt:"2026-01-02T00:00:00.000Z",
  ownershipToken:"sample-confirmed",definitionHash:"fixture",processes:[{name:"web",
  panePid:$pid,windowName:"web",logPath:($dir+"/.hack/.internal/lifecycle/sample.log")}]}]
}' > "$journal"
check_host() {
  local exe actual
  for exe in "$base/bin/hack" "${2-}"; do
    [[ -n "$exe" ]] || continue
    run "$exe" host ps --json > "$base/host.json"
    actual=$(jq -er '.lifecycle[0].ownership' "$base/host.json")
    if [[ "$actual" != "$1" ]]; then echo "expected $1, got $actual";exit 1;fi
    if grep -Fq sample-confirmed "$base/host.json";then exit 1;fi
    if [[ "$1" = owned-* ]]; then
      jq -e --argjson pid "$pid" '.lifecycle[0] | (.observedPids|index($pid))!=null and (.processGroupIds|length)>0 and .liveRssBytes>0 and .elapsedMs!=null' "$base/host.json" >/dev/null
    else
      jq -e '.lifecycle[0] | .liveRssBytes==null and .observedPids==[] and .processGroupIds==[]' "$base/host.json" >/dev/null
    fi
  done
}
check_host owned-healthy "${2-}"
run tmux rename-window -t =sample-process: changed
check_host owned-stale "${2-}"
run tmux set-option -t sample-process @hack_lifecycle_owner different
check_host foreign "${2-}"
run tmux kill-session -t =sample-process
check_host absent "${2-}"
rm -- "$journal"
echo "host lifecycle inspection passed"
run hack session start demo -d --env qa --service db
run tmux list-sessions -F '#{session_name}:#{@hack-workspace-name}' | grep -Fx 'demo_env-qa_svc-db:demo.env-qa.svc-db'
test "$(run tmux show-environment CHECK)" = "CHECK=two"
run hack session list | grep -E '^demo\.env-qa\.svc-db[ ]+demo[ ]+tmux[ ]+detached'
run hack session start demo -d --env qa --service db | grep -Fx 'Workspace ready: demo.env-qa.svc-db'
run hack session start demo -d --env qa --service db --new | grep -Fx 'Created workspace: demo.env-qa.svc-db--2'
test "$(run tmux list-sessions -F '#{session_name}' | wc -l)" -eq 2
run hack session panes demo.env-qa.svc-db --json >/dev/null
run hack session capture demo.env-qa.svc-db --lines 2 --json >/dev/null
# The only pane commands target this test's own server. Change the overlay
# after creation so a stale value inherited from the shell cannot pass.
printf 'version: 1\nsecretsprovider: project_key\nenvironment: qa\nvalues:\n  db:\n    CHECK: fresh\n' > .hack/hack.env.qa.yaml
run hack session exec demo.env-qa.svc-db "/bin/sh -c 'test \"\$CHECK\" = fresh && echo ok > proof'" >/dev/null
for ((i=0;i<100;i++)); do test ! -f proof || break; sleep .05; done
test "$(cat proof)" = ok
run hack session exec demo.env-qa.svc-db --env base --service global "ORDER=second /bin/sh -c 'test \"\$ORDER\" = second && test \"\$CHECK\" = initial && echo ok > base-proof'" >/dev/null
for ((i=0;i<100;i++)); do test ! -f base-proof || break; sleep .05; done
test "$(cat base-proof)" = ok
test -z "$(find "$base/tmp" -name 'hack-mux-env-*' -print)"
run hack session stop demo.env-qa.svc-db >/dev/null
run tmux has-session -t =demo_env-qa_svc-db--2
run tmux new-session -d -s demo_env-qa_svc-db
if run hack session stop demo.env-qa.svc-db 2>/dev/null; then exit 1; fi
run tmux has-session -t =demo_env-qa_svc-db
if run hack session start demo -d --env qa --service db 2>/dev/null; then exit 1; fi
test "$(run tmux list-sessions -F '#{session_name}:#{@hack-workspace-name}'|grep -Fxc 'demo_env-qa_svc-db:')" = 1
# A tmux release that preserves dots can also have an unmarked session
# with the original logical name. Keep the underscore session intact.
if run tmux new-session -d -s demo.env-qa.svc-db 2>/dev/null; then
  run hack session panes demo.env-qa.svc-db --json >/dev/null
  run hack session stop demo.env-qa.svc-db >/dev/null
  run tmux has-session -t =demo_env-qa_svc-db
fi
echo "scoped tmux workflow passed"

# Start from another checkout, then prove the selected layer reaches a
# real pane. Both executables get a fresh project and the same workspace
# name. Run exec against a blank pane so inherited values cannot pass.
migrate_workspace() {
  local owner=$1 exe=$2 action=$3 project dir
  project="$base/$owner-$action"
  dir="$project/.hack"
  mkdir -p "$dir"
  jq -cn --arg path "$project" '{version:1,projects:[{name:"legacy",id:"legacy",repoRoot:$path,projectDir:($path+"/.hack"),projectDirName:".hack",createdAt:"2026-01-01T01:01:01Z"}]}' > "$base/.hack/projects.json"
  printf '%s\n' '{"name":"legacy"}' > "$dir/hack.config.json"
  printf 'services:\n  db: {image: scratch}\n' > "$dir/docker-compose.yml"
  printf '%s\n' '{"version":1,"vars":[{"key":"SIZE","source":"plain_env"},{"key":"BANNER","services":["db"]}]}' > "$dir/hack.env.json"
  printf "SIZE=12\nBANNER='two words'\n" > "$dir/.env"
  if [[ $action == start ]]; then
    run "$exe" session start legacy -d > "$project/report"
    test "$(run tmux show-environment -t =legacy SIZE)" = 'SIZE=12'
    run "$exe" session start legacy -d > "$project/reused"
    grep -Fxq 'Workspace ready: legacy' "$project/reused"
  else
    run tmux new-session -d -s legacy -c "$project"
    cat > "$project/check" <<'SH'
test "$SIZE" = 12 && test "$BANNER" = "two words" && echo ok > proof
SH
    run "$exe" session exec legacy --service db '/bin/sh ./check' > "$project/report"
    for ((i=0;i<100;i++)); do test ! -f "$project/proof" || break; sleep .05; done
    test "$(cat "$project/proof")" = ok
  fi
  run tmux kill-session -t =legacy
  grep -Fq 'Moved SIZE to .hack/hack.env.local.yaml (values omitted).' "$project/report"
  if grep -Fq 'two words' "$project/report"; then exit 1; fi
  test -f "$dir/.env"
  test -f "$dir/hack.env.json"
  test "$(find "$dir" -name hack.env.local.yaml -perm 0600 | wc -l)" -eq 1
  test ! -f .hack/hack.env.local.yaml
}
for action in start exec; do
  migrate_workspace rust "$base/bin/hack" "$action"
  if [[ -n ${2-} ]]; then
    migrate_workspace reference "$2" "$action"
    for file in report .hack/.gitignore .hack/hack.env.default.yaml .hack/hack.env.local.yaml; do
      cmp "$base/rust-$action/$file" "$base/reference-$action/$file"
    done
  fi
done
echo "workspace contract migration passed"
