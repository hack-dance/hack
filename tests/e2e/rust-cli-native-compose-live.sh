#!/usr/bin/env bash
# Opt-in Linux integration test. Requires a local Docker daemon and a cached image.
set -euo pipefail
umask 077
usage() {
  echo "Usage: bash tests/e2e/rust-cli-native-compose-live.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI [--linked|--pending-stop|--storage|--storage-default]" >&2
  exit 2
}
[[ ($# = 3 || $# = 4) && -f $1 && -x $1 && -f $3 && -x $3 && $(uname -s) = Linux ]] || usage
if (( $# == 4 )); then
  case "$4" in
    --linked | --pending-stop | --storage | --storage-default) ;;
    *) usage ;;
  esac
fi
# With --storage-default the reference still enrolls the volume explicitly.
# Install a standard Rust build alone and let the receipt select Compose.
mode=${4:-}
automatic=0
if [[ $mode = --storage-default ]]; then
  mode=--storage
  automatic=1
fi
binary=$(realpath "$1")
image=$2
reference=$(realpath "$3")
compiler=$(dirname "$reference")/hack-config-compiler
test -x "$compiler"
[[ "$image" =~ ^[a-z0-9][a-z0-9._/:-]*$ ]]
for tool in docker jq timeout script; do
  command -v "$tool" >/dev/null
done

# Use the isolated home, paths and daemon helpers set up by trial.
retained_storage() {
  cat >.hack/hack.project.json <<DOC
{
  "schema_version": 1, "name": "$name",
  "worktree": {"auto_branch": false, "inherit_local": false},
  "storage": {"data": {"kind": "persistent", "scope": "worktree"}},
  "services": {
    "web": {
      "image": "$image", "pull_policy": "never", "init": true,
      "command": {"exec": ["/bin/sh", "-c", "exec sleep 600"]},
      "mounts": [{"storage": "data", "target": "/storage/data", "access": "read-write"}]
    }
  }
}
DOC
  started=1
  run_cli start ref up -d --json
  scope=$(jq -er 'select(.ok and .data.status == "ready") | .data.composeProject' "$base/start.out")
  [[ "$scope" =~ ^hack-nc-[0-9a-f]{32}$ ]]
  first=$(observed)
  [[ "$first" =~ ^[0-9a-f]{64}$ ]]
  test "$(docker_local inspect --format '{{.Image}}' "$first")" = "$cached"
  run_cli status "$reader" ps --json
  jq -e --arg scope "$scope" '.ok and .data.composeProject == $scope and
    (.data.services | length == 1 and .[0].service == "web" and .[0].status == "running")' \
    "$base/status.out" >/dev/null
  local vol created remaining ids
  vol="hack-${#scope}-$scope-4-data"
  birth() {
    docker_local volume inspect --format '{{.CreatedAt}}' "$vol"
  }
  created=$(birth)
  test -n "$created"
  run_cli write ref exec web -- /bin/sh -ec 'test ! -e /storage/data/marker; printf present > /storage/data/marker'
  run_cli logs rust logs web --no-follow
  unchanged
  run_cli stop rust down --json
  jq -e --arg scope "$scope" '.ok and .data.composeProject == $scope and
    .data.status == "stopped" and .data.dataRetained' "$base/stop.out" >/dev/null
  ids=$(observed)
  test -z "$ids"
  test "$(birth)" = "$created"
  run_cli stopped rust ps --json
  jq -e --arg scope "$scope" '.ok and .data.composeProject == $scope and
    .data.stopped and (.data.pending == false) and (.data.services | length == 0)' \
    "$base/stopped.out" >/dev/null
  run_cli reopen ref up -d --json
  jq -e --arg scope "$scope" '.ok and .data.status == "ready" and
    .data.composeProject == $scope' "$base/reopen.out" >/dev/null
  test "$(birth)" = "$created"
  run_cli read ref exec web -- /bin/sh -ec 'test "$(cat /storage/data/marker)" = present'
  run_cli cleanup ref down --remove-data --yes --json
  jq -e '.ok' "$base/cleanup.out" >/dev/null
  remaining=$(docker_local volume ls --format '{{.Name}}' --filter "name=^$vol$")
  test -z "$remaining"
  started=0
}

# Hold one service in SIGTERM long enough to observe the same generation
# from both clients. Neither reader owns or completes the pending down.
pending_stop() {
  cat >.hack/hack.project.json <<DOC
{
  "schema_version": 1, "name": "$name",
  "worktree": {"auto_branch": false},
  "services": {
    "web": {
      "image": "$image", "pull_policy": "never", "init": true,
      "command": {"exec": ["/bin/sh", "-c", "trap 'echo draining; sleep 6; exit 0' TERM; echo ready; while :; do sleep 0.1; done"]}
    }
  }
}
DOC
  started=1
  run_cli start "$writer" up -d --json
  scope=$(jq -er 'select(.ok and .data.status == "ready") | .data.composeProject' "$base/start.out")
  [[ "$scope" =~ ^hack-nc-[0-9a-f]{32}$ ]]
  first=$(observed)
  [[ "$first" =~ ^[0-9a-f]{64}$ ]]
  wait_for_log ready
  run_cli stop "$reader" down --json &
  stopping=$!
  wait_for_log draining
  local side
  for side in rust ref; do
    run_cli "$side-pending" "$side" ps --json
    jq -e --arg scope "$scope" '.ok and .data.composeProject == $scope and
      .data.pending and (.data.stopped == false) and
      (.data.services | map(.service) == ["web"])' "$base/$side-pending.out" >/dev/null
    jq -S '.data' "$base/$side-pending.out" >"$base/$side-data"
  done
  cmp "$base/rust-data" "$base/ref-data"
  unchanged
  step=stop
  wait "$stopping"
  stopping=
  jq -e '.ok and .data.status == "stopped"' "$base/stop.out" >/dev/null
  started=0
  run_cli settled rust ps --json
  jq -e '.ok and .data.stopped and (.data.pending == false) and
    (.data.services | length == 0)' "$base/settled.out" >/dev/null
}

wait_for_log() {
  step="wait-$1"
  local i
  for ((i = 0; i < 100; i++)); do
    if docker_local logs "$first" | grep -Fxq "$1"; then
      return
    fi
    sleep 0.1
  done
  return 1
}

trial() (
  writer=$1
  reader=$2
  base=$(mktemp -d /tmp/hack-live.XXXXXXXX)
  step=prepare
  scope=
  stopping=
  started=0
  # Use the same local daemon as the programs under test. Ignore the caller's
  # Docker context, credentials, project overrides and Hack home.
  isolated=(env -i HOME="$base/user" HACK_HOME="$base/user/.hack" TMPDIR="$base/tmp"
    PATH=/usr/bin:/bin HACK_RUNTIME_BACKEND=compose HACK_NO_INTERACTIVE=1
    HACK_HOST_PROBES_DISABLE=1 HACK_DAEMON_AUTOSTART_DISABLE=1
    HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 NO_COLOR=1)
  docker_local() {
    timeout -k 5 20 "${isolated[@]}" docker "$@"
  }
  observed() {
    test -n "$scope"
    docker_local ps -aq --no-trunc --filter "label=com.docker.compose.project=$scope"
  }
  unchanged() {
    local ids
    ids=$(observed)
    test "$ids" = "$first"
  }
  run_cli() {
    step=$1
    local side=$2
    shift 2
    local -a select_backend=()
    if [[ $automatic = 1 && $side = rust ]]; then
      select_backend=(env -u HACK_RUNTIME_BACKEND)
    fi
    timeout -k 10 100 "${isolated[@]}" "${select_backend[@]}" "${!side}" --no-interactive "$@" \
      >"$base/$step.out" 2>"$base/$step.err"
  }
  finish() {
    local rc=$? last=$step containers networks volumes=
    trap - EXIT
    if [[ -n $stopping ]] && wait "$stopping"; then
      started=0
    fi
    if [[ $started = 1 ]]; then
      if [[ $mode = --storage ]]; then
        # --recover always keeps data. Use the same explicit teardown as
        # the successful path, including when the reader failed at ps.
        run_cli recover ref down --remove-data --yes --json &&
          jq -e '.ok' "$base/recover.out" >/dev/null || rc=1
      else
        run_cli recover rust down --recover --json || rc=1
      fi
    fi
    if [[ -n $scope ]]; then
      containers=$(observed) || rc=1
      networks=$(docker_local network ls -q --filter "label=com.docker.compose.project=$scope") || rc=1
      if [[ $mode = --storage ]]; then
        volumes=$(docker_local volume ls -q --filter "name=^hack-${#scope}-$scope-4-data$") || rc=1
      fi
      if [[ -n $containers || -n $networks || -n $volumes ]]; then
        echo "Check remaining resources for $scope" >&2
        rc=1
      fi
    fi
    if [[ $rc = 0 ]]; then
      cd /
      rm -r -- "$base"
    else
      echo "$writer to $reader failed at $last. Inspect $base" >&2
    fi
    exit "$rc"
  }
  trap finish EXIT

  mkdir -p "$base/project/.hack" "$base/user/.hack/bin" "$base/reference" "$base/tmp"
  cd "$base/project"
  rust=../user/.hack/bin/hack
  ref=../reference/hack
  install -m 700 "$binary" "$rust"
  install -m 700 "$reference" "$ref"
  install -m 700 "$compiler" ../reference/hack-config-compiler
  test ! -e ../user/.hack/bin/hack-cli-compat
  cached=$(docker_local image inspect --format '{{.Id}}' "$image")
  [[ "$cached" =~ ^sha256:[0-9a-f]{64}$ ]]
  name=hacklive$(basename "$base" | tr '[:upper:]' '[:lower:]' | tr -dc a-z0-9)
  if [[ $mode = --storage ]]; then
    retained_storage
    return
  fi
  # A versioned Rust CLI checks its sibling compiler before editing an
  # authored environment. Keep the TypeScript CLI in the reference tree.
  install -m 700 "$compiler" ../user/.hack/bin/hack-config-compiler
  if [[ $mode = --pending-stop ]]; then
    pending_stop
    return
  fi
  local linked=false primary_digest
  if [[ $mode = --linked ]]; then
    linked=true
    # Commit the empty tree before creating any managed inputs.
    "${isolated[@]}" git init -q -b primary
    "${isolated[@]}" git -c user.name=Fixture -c user.email=fixture@example.invalid \
      commit -q --allow-empty -m 'test: initialize the worktree fixture'
    "${isolated[@]}" git worktree add -q -b feature-linked "$base/linked"
  fi
  cat >.hack/hack.project.json <<DOC
{
  "schema_version": 1, "name": "$name", "profiles": ["dev"],
  "worktree": {"auto_branch": $linked},
  "services": {
    "web": {
      "image": "$image", "pull_policy": "never", "init": true,
      "command": {"exec": ["/bin/sh", "-c", "exec sleep 600"]},
      "environment": {"FRONT": {"env_ref": "ORIGIN"}, "ORIGIN": {"unset": true}},
      "profiles": ["dev"]
    }
  }
}
DOC
  run_cli layer rust env overlay add qa --json
  run_cli initial rust env set --local --env qa --service web --value-stdin ORIGIN <<<violet
  if [[ $mode = --linked ]]; then
    primary_digest=$(sha256sum "$base/project/.hack/hack.env.qa.local.yaml")
    mkdir "$base/linked/.hack"
    # Share the authored inputs. Only Git discovery can find the primary local layer.
    cp .hack/hack.project.json .hack/hack.env.qa.yaml "$base/linked/.hack/"
    cd "$base/linked"
    test ! -e .hack/hack.env.qa.local.yaml
  fi
  started=1
  run_cli start "$writer" up -d --profile dev --env qa --json
  scope=$(jq -er 'select(.ok and .data.status == "ready") | .data.composeProject' "$base/start.out")
  [[ "$scope" =~ ^hack-nc-[0-9a-f]{32}$ ]]
  first=$(observed)
  [[ "$first" =~ ^[0-9a-f]{64}$ ]]
  test "$(docker_local inspect --format '{{.Image}}' "$first")" = "$cached"
  run_cli status "$reader" ps --json
  jq -e --arg scope "$scope" '.ok and .data.composeProject == $scope and
    (.data.services | length == 1 and .[0].service == "web" and .[0].status == "running")' \
    "$base/status.out" >/dev/null
  run_cli values "$reader" exec web -- /bin/sh -ec 'test "$FRONT" = violet; test -z "${ORIGIN+x}"'

  since=$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)
  for side in ref rust; do
    code=0
    run_cli "omitted-$side" "$side" run web -- /bin/false || code=$?
    test "$code" = 1
    grep -q 'The selected native Compose profile has no workloads to execute' "$base/$step.err"
    unchanged
  done
  cmp "$base/omitted-ref.err" "$base/omitted-rust.err" >/dev/null
  cmp "$base/omitted-ref.out" "$base/omitted-rust.out" >/dev/null
  run_cli oneoff "$reader" run --profile dev --env qa web -- /bin/sh -ec \
    'test "$FRONT" = violet; test -z "${ORIGIN+x}"'
  unchanged
  for side in rust ref; do
    code=0
    run_cli "nonzero-$side" "$side" run --profile dev --env qa web -- /bin/sh -ec \
      'test "$FRONT" = violet; test -z "${ORIGIN+x}"; echo once; exit 17' || code=$?
    test "$code" = 17
    test "$(grep -cx once "$base/$step.out")" = 1
    unchanged
  done
  for verb in exec run; do
    step=tty-$verb
    options=
    if [[ $verb = run ]]; then options="--profile dev --env qa"; fi
    # The command text here contains only fixed, relative paths and flags.
    timeout -k 10 85 "${isolated[@]}" script -q -e \
      -c "${!reader} --no-interactive $verb $options web -- /usr/bin/tty" /dev/null \
      </dev/null >"$base/$step.out" 2>"$base/$step.err"
    grep -q '/dev/pts/' "$base/$step.out"
    unchanged
  done
  # Count actual creates, including any replay that might have hidden its output.
  step=creates
  docker_local events --since "$since" --until "$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)" \
    --filter type=container --filter event=create --filter "label=com.docker.compose.project=$scope" \
    --format '{{.Actor.ID}}' >"$base/creates"
  test "$(grep -Ec '^[0-9a-f]{64}$' "$base/creates")" = 4
  test "$(sort -u "$base/creates" | wc -l)" = 4

  if [[ $mode = --linked ]]; then
    test ! -e .hack/hack.env.qa.local.yaml
  fi
  run_cli update rust env set --local --env qa --service web --value-stdin ORIGIN <<<amber
  # Saved exec keeps the running environment without a drift warning.
  # A new container would use different inputs, so both clients must refuse it.
  since=$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)
  for side in rust ref; do
    run_cli "saved-$side" "$side" exec web -- /bin/sh -ec \
      'test "$FRONT" = violet; test -z "${ORIGIN+x}"; echo saved-env-ok'
    printf 'saved-env-ok\n' | cmp - "$base/$step.out"
    test ! -s "$base/$step.err"
    code=0
    run_cli "changed-$side" "$side" run --profile dev --env qa web -- /bin/true || code=$?
    test "$code" = 1
    test ! -s "$base/$step.out"
    grep -Fq 'inputs differ from the saved run generation' "$base/$step.err"
    unchanged
  done
  cmp "$base/changed-rust.err" "$base/changed-ref.err"
  step=changed-events
  docker_local events --since "$since" --until "$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)" \
    --filter type=container --filter "label=com.docker.compose.project=$scope" \
    --format '{{.Action}}' |
    awk '
      /^exec_create(:|$)/ && /saved-env-ok/ { execs++ }
      /^create$/ { creates++ }
      END { exit !(execs == 2 && creates == 0) }
    '

  run_cli restart "$reader" restart --env qa --profile dev --json
  jq -e '.ok and .data.status == "ready"' "$base/restart.out" >/dev/null
  second=$(observed)
  [[ "$second" =~ ^[0-9a-f]{64}$ && "$second" != "$first" ]]
  run_cli updated "$writer" exec web -- /bin/sh -ec 'test "$FRONT" = amber; test -z "${ORIGIN+x}"'
  if [[ $mode = --linked ]]; then
    test -f .hack/hack.env.qa.local.yaml
    test "$(sha256sum "$base/project/.hack/hack.env.qa.local.yaml")" = "$primary_digest"
  fi
  run_cli down "$writer" down --json
  jq -e '.ok' "$base/down.out" >/dev/null
  started=0
)

if [[ $mode = --storage ]]; then
  trial ref rust
  echo "TypeScript volume survived Rust stop and TypeScript reopen"
  exit 0
fi
if [[ $mode = --pending-stop ]]; then
  trial rust ref
  trial ref rust
  echo "Both status readers agreed while each client stopped a project"
  exit 0
fi
trial rust ref
echo "Rust startup and TypeScript restart passed"
trial ref rust
echo "TypeScript startup and Rust restart passed"
