/** Plugin workflow for selecting and verifying an installed CLI without crossing channels. */
export function renderHackInstallSkill(): string {
  return `---
name: hack-install
description: Install, update, or roll back Hack; upgrade a machine and its projects from v4; diagnose a missing CLI or plugin MCP launch failure; select stable versus a hack-next prerelease without mixing their runtime state. Use hack-native to turn on the native engine, hack-init for project configuration and hack-remote for a fresh remote host or Codex Cloud.
---

# Install and select Hack

Complete the requested installation and verify the exact executable. The plugin
provides instructions; the separate, opt-in \`hack-mcp\` plugin provides a local MCP
connection. Installing either does not install Hack, Docker, a native provider,
DNS, or certificate trust.

## Identify the target

Read the repository instructions and establish the machine, OS/architecture,
checkout and requested channel. Inspect \`command -v hack\` and \`hack --version\`.
For an existing candidate root, inspect its owned schema before choosing and
invoking its verified absolute launcher/manager as described below. A source checkout's
package version does not identify a published native bundle. Keep the selected
absolute executable for subsequent commands; examples below use its usual name.
Do not replace a working stable installation just to try v5.

## Stable

On a Homebrew host, use the official formula \`hack-dance/tap/hack\`. Inspect
\`brew info hack-dance/tap/hack\` before an authorized install or upgrade; use
\`brew install hack-dance/tap/hack\` or \`brew upgrade hack-dance/tap/hack\` as
appropriate. Run Homebrew as the user, never with sudo.

For another supported host, read the Install page (see Further reading) and inspect the official release's platform
assets. Pin a release for reproducible setup, save and review its installer,
and follow its documented verification. Do not guess asset names or run an
unreviewed download through a shell. Managed containers use the slim path in
\`hack-remote\`; slim mode does not provision a full container runtime.

Hack v4 stable releases run Docker Compose only and do not include v5's native
engine (do not write \`runtime.engine\` with v4 stable).

Standard v5 builds with automatic selection default to native for new
native-format projects on Apple Silicon Macs with a matching runtime bundle
and virtualization support. Verified Compose data keeps the instance on
Compose. Linux and Intel Macs use Compose. Check
\`hack config get runtime.engine --json\` in the v5 checkout before setup.
When the machine selects native, the standard installer skips the Compose
proxy. Run \`hack native setup\` and review the downloads with the user.

The separate \`hack-next\` v5 candidate channel includes the native engine
preview (Hack VMM, \`hack-vmm\`) on Apple Silicon. Invoke the candidate
(\`5.0.0-next.N\`) as \`"$HOME/.hack-next/bin/hack-next"\`
because installation does not edit \`PATH\`. On Apple Silicon, older launchers
default to native. When both the manager and bundle support project selection,
an existing project can stay on Compose automatically. Stop stable \`hackd\`
before testing a project that might use Compose. Compose shares \`~/.hack\`
with stable by default. Linux candidates use Compose only. See the
\`hack-native\` skill for engine selection and setup.

## Update stable

- Check without changing anything: \`hack update --check --json --observe\`. It
  reports the current and latest versions, the install kind and the upgrade
  command for this install.
- Homebrew install: \`brew upgrade hack-dance/tap/hack\`. \`hack update\` refuses
  to self-update a Homebrew, symlink or local development install.
- Release-installer install: \`hack update\` (\`--yes\` applies without a prompt;
  \`--tag <tag>\` selects one release).
- A new CLI does not replace a running daemon. After a Homebrew upgrade run
  \`hack daemon start --json\` when the daemon was in use.

Updates keep projects, settings and volumes.

## Upgrade a v4 machine

Follow the upgrade guide (see Further reading) in order. Each step below changes
only what it says; application data needs its own backup first.

1. On v4: stop zellij-backed projects with \`hack down\`, keep a private copy of
   each project key outside the checkout, and stop the daemon.
2. Upgrade the CLI the way it was installed, then run \`hack global install\`.
3. \`hack upgrade check\` reads the machine and every registered project and
   changes nothing; it exits 1 when something blocks the upgrade. Add \`--json\`
   for the full report.
4. \`hack upgrade snapshot\` keeps a private copy of the files the upgrade
   changes and prints the rollback command.
5. \`hack upgrade apply --dry-run\`, then \`hack upgrade apply\`, runs the safe
   repairs. \`hack upgrade review\` explains findings that need a decision and
   changes nothing.
6. Per project: \`hack env migrate --json\` previews the env migration and
   \`hack env migrate --apply\` runs it with a snapshot. \`--cleanup\` is a
   separate, later step.
7. Undo with \`hack upgrade rollback --rollback-manifest <manifest>\` or
   \`hack env migrate --rollback-manifest <manifest>\`.

A secret store whose key is gone for good can be moved aside, not deleted, with
\`hack secrets retire-store\`. Run it only when the user asks. Inside a project
it selects that project's store; run it outside any project for the global one.
Follow its refusal text: it needs \`--allow-unchecked\` once the user has confirmed
no other shell sets a key for that store, and \`--yes\` as well without a terminal.

## hack-next prerelease alongside stable

Use the \`hack-next\` channel only to test one specific prerelease build beside
stable. Inspect the actual installed channel schema and the selected release's
published asset inventory. Do not
infer channel layout from a skill version, a package version, or the presence of a
launcher alone. Read the owned channel's \`.channel.json\` without modifying it.
A source checkout is not evidence that installer assets have been published.
Use the documented manager for your channel instead of \`hack-next update\`.
Never remove locks or rewrite receipts to bypass a refusal.

The Apple Silicon macOS candidate carries the native engine and also runs
Compose. Releases that publish Linux assets carry Compose-only candidates for
glibc Linux on x86_64 and arm64; there the native engine refuses. Intel macOS,
musl-based Linux and Windows have no candidate.

### Standalone v2 and v3 channels

For \`hack.prerelease-install/v2\` or \`hack.prerelease-install/v3\`, keep the verified absolute executable
\`<verified-root>/bin/hack-next\` as \`candidate\` below. The default root is
\`$HOME/.hack-next\`; a separately selected root must use its own verified path.
Use the installed launcher. Check status and version first.

\`\`\`sh
"$candidate" --manager status
"$candidate" --version
\`\`\`

Choose only the requested operation after checking the conditions below.

\`\`\`sh
# "$candidate" --manager upgrade --version 5.0.0-next.N
# "$candidate" --manager rollback
# "$candidate" --manager stable
\`\`\`

The upgrade version must be an explicit existing published candidate. Inspect its
assets and compatibility before choosing it. Version selection does not imply
manager replacement: replacing a different compiled manager requires a reviewed
predecessor digest. Do not invent one or bypass a refusal.

Check the installed manager's release notes for online upgrade support.
The receipt schema alone cannot tell you. With that support, \`install\`
can add a bundle without changing an existing selection. \`upgrade\` switches
new launches while MCP servers and host commands continue to run. Running
commands keep their original version. Check their versions and PIDs with
\`--manager status\` before asking anyone to restart them.

Before an upgrade with an older manager, let candidate commands exit and
stop affected native projects and their runtime. Do the same before
\`select\`, \`rollback\`, \`stable\` or \`uninstall --apply\` even with online upgrades.
Use ordinary shutdown commands that keep the data. Respect lock, pending
journal and ownership refusals. Never prune volumes to retry.

On macOS, managers with shared-home support keep the selected installation's
original \`native-home\` and \`cli-home\` across upgrades. Keep the version directory
that owns them. Older installations can have separate homes. Check
\`native_home\` in manager status before switching. Rollback changes the
executable and uses its recorded home. It cannot undo application data
changes. Verify the data after rollback. Compose uses the caller's Hack home.

A bootstrap child shell cannot change the caller's PATH. For a verified default
root, the one explicit current-shell step is:

\`\`\`sh
export PATH="$HOME/.hack-next/bin:$PATH"
\`\`\`

For a custom root, add that verified root's \`bin\` instead. Then \`hack-next\`
is the normal candidate command. Preserve the selected absolute executable for
subsequent verification and MCP selection; do not alias stable \`hack\` globally
or overwrite an existing custom command.

### New Python-free installation

Pin an actual published \`5.0.0-next.N\` release and inspect its API asset list.
On Apple Silicon macOS, require \`hack-next-install.sh\`,
\`hack-next-manager-darwin-arm64\`, and
\`INSTALLER-SHA256SUMS\` beside the native archive, \`prerelease.json\`, and
archive \`SHA256SUMS\`. On Linux, require the same installer with
\`hack-next-manager-linux-x86_64\` or \`hack-next-manager-linux-arm64\`, the
matching Compose archive and \`SHA256SUMS-linux\`; a release without them has no
Linux candidate. Save and review the bootstrap from that release's actual
asset URL; its embedded version and manager digest must match the selected assets.
Keep HTTPS/redirect restrictions, hashes, archive validation and structural
signature verification. Ad-hoc signatures are not Developer ID origin proof.

If the selected release lacks these assets and the user requires Python-free
installation, report that the Python-free route is unavailable for that release.
Do not silently install Python, invent a bootstrap URL or a prerelease Homebrew
formula, or assume a prerelease number ships assets you have not seen in its
asset list. A checkout's
packaging implementation does not make its release URLs available.

### Legacy v1 channel (optional advanced path)

For \`hack.prerelease-install/v1\`, preserve the existing Python manager, receipt,
homes and any pending journal. Use only that channel's historically reviewed legacy
manager if the user explicitly accepts the legacy Python-dependent path and Python
is already available. Its advanced operation is \`python3 <verified-legacy-root>/manager.py
--root <verified-legacy-root> status\` (or its documented upgrade/rollback/stable).
This is not the standalone manager command and is not the Python-free install route.
Never point it at a v2 or v3 root, migrate layouts implicitly, or change a legacy root
with the standalone bootstrap. Select an explicit separate root for the new layout.
Unknown or malformed schemas require inspection; do not guess a manager command.

Python-free installer evidence does not establish that every optional setup or
runtime feature is Python-free. DNS/TLS activation and feature prerequisites are
separate setup and readiness gates; preserve their native approvals.

## Plugin and MCP selection

The \`hack-mcp\` server runs \`hack\` from the client process's PATH, and so do
commands an agent runs from these skills. Hack v5 installs no session hooks.
Neither follows \`hack-next\` automatically. Prefer the explicit selected CLI
when shell access is available. Never use a stable MCP tool to mutate a candidate
project, or infer channel selection from the skill/plugin version.

If MCP is required, configure the client's supported server selection to the
verified executable in a separately scoped integration, and verify its version
and home before using it. Clients can filter inherited shell variables; use the
client's explicit server env settings or a reviewed channel launcher, and verify
the effective target with a read-only tool call. Preserve existing custom arguments and environment;
do not create a second registration alongside an existing one without resolving
which owns the workflow. Restart a fresh client after changing launch settings.
Keep private channel paths out of the portable plugin package.

## Verify the outcome

Report the executable, version, channel and target. Inspect project status and
\`doctor\` using that executable. Complete a requested start with service health,
an actual app request, and an appropriate log check. A successful install or MCP
listing alone does not prove app readiness. Keep local HTTPS trust prompts native;
browser access is a separate check from a successful CLI HTTPS request.

## Further reading

- [Install](https://hack.foo/docs/v5/install) (raw Markdown: \`https://hack.foo/docs/v5/install.md\`)
- [Upgrade from v4](https://hack.foo/docs/v5/upgrade)
- [Install the hack-next prerelease](https://hack.foo/docs/v5/native/install): the Python-free \`hack-next-install.sh\` guide. Verify actual release asset availability as described above.
- [Prerelease platforms and artifacts](https://hack.foo/docs/v5/guides/prereleases)
- [Docs index for agents](https://hack.foo/v5/llms.txt)
- [Hack releases](https://github.com/hack-dance/hack/releases)
`;
}
