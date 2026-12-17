---
name: hack-native
description: >
  Select, prepare and recover Hack's native engine. This preview runs projects without Docker on
  Apple Silicon macOS. Trigger when asked to switch a project between the Compose and native
  engines; set up the native runtime; run the native preflight; recover an interrupted native
  start or stop; or report native disk usage.
---

# Hack native engine

## Native engine (preview)

- The native engine is a preview on Apple Silicon macOS powered by Hack's bundled Hack VMM (`hack-vmm` with `libkrun`). It runs services in a Linux VM without Docker. Hack v4 stable releases run Compose only. Native is unavailable on Linux and Intel macOS.
- Standard v5 builds with automatic selection default to native for new native-format projects on Apple Silicon when the matching bundle is installed and macOS supports virtualization. Verified Compose data keeps the instance on Compose. If Hack cannot verify ownership or finds both engines' data, check the checkout, branch and Docker context before retrying. Hack never retries a failed start on the other engine.
- Run the separate `hack-next` candidate (`5.0.0-next.N`) via `"$HOME/.hack-next/bin/hack-next"` because installation does not edit `PATH`. Linux candidates use Compose only. Stop stable `hackd` before testing a project that might use Compose. Compose shares `~/.hack` with stable by default. Native uses the private homes recorded by the manager.
- On Apple Silicon, older candidate launchers set `HACK_RUNTIME_BACKEND` and default to native. When both manager and bundle support project selection, the environment overrides `runtime.engine` in the project, which overrides the global setting. Without a setting, a new native-format project uses native. A saved Compose launch, matching container (even stopped) or retained project volume keeps the instance on Compose. If Hack cannot verify ownership, check the Docker context, checkout and branch before retrying.
- Check the configured and active engine in the checkout with `hack-next config get runtime.engine --json`. For one command, set `HACK_RUNTIME_BACKEND=compose` or `HACK_RUNTIME_BACKEND=native`. On v5 builds that use `runtime.engine`, run `hack config get runtime.engine --json` to check it and `hack config set runtime.engine native` or `hack config set runtime.engine compose` to choose it. Add `--global` for the machine default. Do not write `runtime.engine` with Hack v4 stable.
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
