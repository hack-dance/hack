---
name: hack-native
description: >
  Select, prepare and recover Hack's native engine, the opt-in preview that runs a project without
  Docker on Apple Silicon macOS. Trigger when asked to switch a project between the Compose and
  native engines; set up the native runtime; run the native preflight; recover an interrupted
  native start or stop; or report native disk usage.
---

# Hack native engine

## Native engine (preview)

- The native engine is a preview on Apple Silicon macOS powered by Hack's bundled Hack VMM (`hack-vmm` with `libkrun`). It runs services in a Linux VM without Docker. Hack v4 stable releases run Compose only; existing Compose users can keep Compose and their existing data, and the future stable v5 default on Apple Silicon remains conditional on qualification. On the separate `hack-next` v5 candidate channel (`5.0.0-next.N`, invoked via `"$HOME/.hack-next/bin/hack-next"` because installation does not edit `PATH`), Apple Silicon selects native unless overridden (`HACK_RUNTIME_BACKEND=compose` runs the candidate on Compose and shares `~/.hack` with stable — stop stable `hackd` first), while Linux `hack-next` uses Compose only. On Linux and Intel macOS the native engine is unavailable.
- On v5 builds where `runtime.engine` selects the backend, choose it with `hack config set runtime.engine native` or `hack config set runtime.engine compose` (project, or `--global` for machine default; a project setting wins) — do not write `runtime.engine` with Hack v4 stable. Under `hack-next`, `runtime.engine` is ignored because the launcher sets `HACK_RUNTIME_BACKEND`; Compose mode (`HACK_RUNTIME_BACKEND=compose`) shares `~/.hack` with stable (stop stable `hackd` first). `HACK_RUNTIME_BACKEND=compose` or `HACK_RUNTIME_BACKEND=native` overrides settings for one command. `hack config get runtime.engine --json` shows the configured and active engine.
- Stop a running project on its current engine before changing the setting. Native and Compose keep separate volumes and images; switching moves no data.
- `hack native setup` prepares the pinned runtime once per machine home and starts no VM. It shows the downloads and asks for consent; a non-interactive run needs `--accept-downloads`, which is the user's consent to give.
- Before the first start of a Compose-format project, run `hack doctor --native-preflight --path <project-root> --json`. It is read-only and lists every blocker with a fix. Continue only when it reports `ready: true` and `runtime_review.status` is `completed`; exit 0 alone is not enough. Preflight refuses a native-format project; check that one with `hack config validate`.
- Then use the ordinary commands: `hack up -d` (plus a bounded readiness poll until `hack ps --json` reports `data.phase` as `ready-observed`, or `hack up --wait` when your tool timeout covers the full start), `hack ps`, `hack logs`, `hack open`, `hack down`.
- A native-format project on the native engine takes `--json` on `hack up` and `hack restart` (both then run detached), `hack down`, `hack down --recover`, `hack ps`, `hack open` and `hack logs <service>`; `hack exec` and `hack run` do not take it. `hack down --json` prints the same envelope as on Compose plus `data.outcome` (`stopped`, `recovered`, `start_retired`, `lease_released` or `nothing_retained`) and exits 0 for a project that was never started or is already stopped. A refused form names the flag or form that is not supported.
- After an interrupted or failed start, `hack native recover` proves what was left behind and records the stopped state; after an interrupted stop, `hack down --recover`. Both keep data and never adopt or delete what they cannot prove.
- To run a second Compose-format project folder on the same native pool, run `hack native prepare-share` from that folder once, before starting the projects together. It adds the folder's source share for the pool's next boot and stops a running pool only when it is idle, so stop the projects that use the pool first.
- `hack native disk-usage --json` and `hack doctor --disk` report host disk use for the native home without starting it.
- On the native engine, `hack down --remove-data` deletes a Compose-format project's owned data volumes after confirmation; a native-format project does not accept the flag. Use it only on an explicit request.
- The preview does not support every Compose feature. If preflight names unsupported behavior, keep the project on Compose; do not remove a check or delete state to force a start.
