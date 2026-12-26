#!/bin/sh
# hack-candidate-selection-v1
# hack-candidate-lease-v1
# Relocatable frontend for an explicitly selected candidate bundle.
#
# Backend selection: an unset or empty HACK_RUNTIME_BACKEND proposes the native
# runtime with this bundle's adjacent executor and the explicit private
# HACK_NATIVE_HOME (default: $HACK_HOME/native-runtime or ~/.hack/native-runtime).
# An explicit HACK_RUNTIME_BACKEND=compose runs this bundle's
# CLI on the Compose backend with the caller's own Hack home (HACK_HOME, or
# ~/.hack when unset); native selectors are removed so they cannot leak into
# Compose children. Any other value refuses rather than guessing.
#
# A Linux bundle is Compose only: it ships no hack-native, and its own
# prerelease.json names a Linux platform. There an unset or empty
# HACK_RUNTIME_BACKEND selects Compose, native refuses, and `native ...`
# commands reach the CLI, which answers them itself. Any other bundle without
# hack-native is incomplete and still refuses.
set -eu
unset HACK_CANDIDATE_DEFAULT HACK_CANDIDATE_CLI_HOME HACK_CANDIDATE_NATIVE_HOME
bundle=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
compose_only=0
if [ -f "$bundle/prerelease.json" ]; then
  while IFS= read -r metadata_line || [ -n "$metadata_line" ]; do
    case "$metadata_line" in
      *'"platform": "linux-x86_64"'*|*'"platform": "linux-arm64"'*) compose_only=1 ;;
    esac
  done < "$bundle/prerelease.json"
fi
if [ "$compose_only" -eq 1 ]; then
  backend=${HACK_RUNTIME_BACKEND:-compose}
  case "$backend" in
    compose) ;;
    native) echo "This is a Compose-only Linux candidate; the native backend is Apple Silicon macOS only. Unset HACK_RUNTIME_BACKEND (or set it to compose)." >&2; exit 69 ;;
    *) echo "HACK_RUNTIME_BACKEND must be native or compose (unset selects compose)." >&2; exit 64 ;;
  esac
else
  backend=${HACK_RUNTIME_BACKEND:-native}
  if [ -z "${HACK_RUNTIME_BACKEND:-}" ]; then
    export HACK_CANDIDATE_DEFAULT=native
  fi
  case "$backend" in
    native|compose) ;;
    *) echo "HACK_RUNTIME_BACKEND must be native or compose (unset selects native)." >&2; exit 64 ;;
  esac
  # An explicit native operation must use the same home as native up, even when
  # the surrounding shell selects Compose for ordinary project commands.
  for task_argument in "$@"; do
    case "$task_argument" in
      --no-interactive) continue ;;
      native) backend=native; unset HACK_CANDIDATE_DEFAULT ;;
    esac
    break
  done
fi
if [ "$backend" = native ] && [ -z "${HACK_CANDIDATE_DEFAULT:-}" ]; then
  trim_path() {
    path_value=$1
    path_value=${path_value#"${path_value%%[![:space:]]*}"}
    path_value=${path_value%"${path_value##*[![:space:]]}"}
    printf '%s' "$path_value"
  }
  native_home=$(trim_path "${HACK_NATIVE_HOME:-}")
  if [ -z "$native_home" ]; then
    hack_home=$(trim_path "${HACK_HOME:-}")
    if [ -z "$hack_home" ]; then
      user_home=$(trim_path "${HOME:-}")
      case "$user_home" in
        /*) hack_home="$user_home/.hack" ;;
        *) echo "Native runtime needs an absolute HOME, HACK_HOME or HACK_NATIVE_HOME." >&2; exit 64 ;;
      esac
    fi
    case "$hack_home" in
      /*) native_home="$hack_home/native-runtime" ;;
      *) echo "HACK_HOME must be an absolute path." >&2; exit 64 ;;
    esac
  fi
  case "$native_home" in
    /*) ;;
    *) echo "HACK_NATIVE_HOME must be an absolute path." >&2; exit 64 ;;
  esac
  export HACK_NATIVE_HOME="$native_home"
fi
if [ "$compose_only" -eq 1 ]; then
  if [ ! -x "$bundle/hack-cli" ]; then
    echo "Incomplete candidate bundle: hack-cli is required." >&2
    exit 69
  fi
elif [ ! -x "$bundle/hack-cli" ] || [ ! -x "$bundle/hack-native" ]; then
  echo "Incomplete candidate bundle: hack-cli and hack-native are required." >&2
  exit 69
fi
# Candidate CLIs refuse self-update on either backend. The marker also names
# the launcher printed commands should use: the channel manager runs this
# script as `hack-next` (~/.hack-next/bin/hack-next) and that value is kept;
# every other run is this script, `hack-v5`. No other value reaches the CLI.
if [ "${HACK_CANDIDATE_ENTRYPOINT:-}" != hack-next ]; then
  HACK_CANDIDATE_ENTRYPOINT=hack-v5
fi
export HACK_CANDIDATE_ENTRYPOINT
# Candidate runs never start hackd implicitly: autostart would start the
# stable hackd (launchd plist or the `hack` on PATH), on Compose beside the
# candidate on the same Hack home (HACK-1368).
export HACK_DAEMON_AUTOSTART_DISABLE=1
if [ "$backend" = native ]; then
  if [ -n "${HACK_CANDIDATE_DEFAULT:-}" ]; then
    unset HACK_RUNTIME_BACKEND
  else
    export HACK_RUNTIME_BACKEND=native
  fi
  export HACK_NATIVE_BINARY="$bundle/hack-native"
else
  unset HACK_NATIVE_BINARY HACK_NATIVE_HOME
  export HACK_RUNTIME_BACKEND=compose
fi
exec "$bundle/hack-cli" "$@"
