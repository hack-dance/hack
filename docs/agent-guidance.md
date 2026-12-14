# Maintaining agent guidance

Hack owns Hack-specific instructions. User and project policy continues to own model
selection, general coding standards, work-unit planning, evolution, and writeback.
Do not ship provider model pins or copy global instruction packs into this plugin.
`tests/agent-plugin-generation.test.ts` enforces this for the generated guidance
surfaces (`plugins/hack`, `plugins/hack-mcp`, the client marketplace manifests, `.agents`, and the
example agent configuration): no model, model-override or reasoning-effort keys, no
permission, approval or sandbox overrides, no output-style settings, and no hooks. See [model-policy ownership](reference/agent-client-capabilities.md#model-policy-ownership).

## Sources and installed surfaces

| Source | Consumers |
| --- | --- |
| Root `AGENTS.md` | Contributor baseline; root `CLAUDE.md` imports it |
| `apps/macos/AGENTS.md` | Explicit maintenance of the unsupported native app |
| `.ai/skills/` | Contributor quality, verification, work units, performance and TLA+ workflows |
| `src/agents/instruction-source.ts` | The plugin skills and the standalone Codex skill. It also renders the retired project snippets, Cursor rules and session primer, which no command writes any more. |
| `src/agents/onboarding-prompt.ts` | The one onboarding builder: `hack agent onboard`, `hack agent init`, init handoff, and MCP onboarding prompt (same core, per-entry framing only) |
| `src/agents/hack-init-skill.ts` | Thin Claude/Codex/plugin adapter that fetches onboarding guidance |
| `src/agents/init-patterns.ts`, `init-assistant.ts` | Repo inventory embedded by the onboarding builder, and pattern hints |
| `src/agents/install-skill.ts`, `remote-bootstrap-skill.ts` | Plugin installation/channel selection and fresh-host/cloud setup skills |
| `src/agents/focused-skills.ts` | Plugin `hack-branches`, `hack-env`, `hack-diagnose`, `hack-config` and `hack-native` skills, composed from canonical section ids, and the plugin `hack-cli` routing description |
| `src/agents/feedback-review.ts`, `feedback-skill.ts` | Plugin `hack-feedback` skill, its issue-template and examples references, and `.github/ISSUE_TEMPLATE/hack-feedback.md`, all rendered from one typed contract (taxonomy, statuses, evidence classes, redaction kinds, posting-gate refusals) |
| `src/agents/error-code-reference.ts` | `hack-diagnose` error-code reference, rendered from the exported `HACK_ERROR_CODES` registry in `src/lib/cli-result.ts` |
| `src/agents/plugin-brand.ts` | The plugins' listing images (`assets/logo.svg`, `assets/logo-dark.svg`) and the logo, icon and colour fields of each OpenAI `interface` block, from the desktop app's symbol |
| `scripts/generate-agent-plugins.ts` | Skills-only `hack` plugin (portable manifest, three client compatibility manifests, ten skills), the feedback issue template, and the complete opt-in `hack-mcp` plugin |

The `hack` plugin is skills-only: the generator refuses a client manifest that
declares `mcpServers` and removes stale `.mcp.json`/`mcp.json` files from it. Each
portable plugin manifest derives identity and effective OpenAI presentation from
its package's `.codex-plugin/plugin.json`. Every `hack-mcp` file renders from
code; its `.mcp.json` and portable `mcp.json` (with an explicit transport) both
come from `HACK_MCP_SERVER`, so launch selection stays identical. These
plugin workflow skills complement the existing standalone setup; personal local
plugin installation does not synchronize skills into a cloud repository.

Consumer examples live under `examples/basic/`. Do not replace the root contributor
baseline with a generated consumer snippet. Provider metadata and hook configuration
belong to their client adapters; shared behavior belongs to the canonical sources.

## Editing and verification

1. Change the canonical source. Keep recurring primers shorter than full reference
   skills. Preserve scope, native approval, secret-handling, ownership, and publishing
   gates while removing redundant confirmation and optional-warning completion gates.
2. When canonical instruction sections change, update their SHA-256 content fingerprint
   in `src/agents/integration-revision.ts`: the first 12 hex characters of the SHA-256 of
   `JSON.stringify(INSTRUCTION_SECTIONS)`. Run `bun test tests/agent-instruction-source.test.ts`.
   The same test runs in CI. It prints the expected value when the two differ.
   Update the constant and run `bun run generate:agent-plugins` to regenerate the bundle.
   `hack upgrade check` compares the constant with the `Content revision` marker
   in standalone files from older releases. Current plugin renders omit that
   marker. Ordinary `hack doctor` leaves integration freshness to the upgrade check.
   Also append the new `hack-cli` skill and Cursor rule fingerprints to
   `KNOWN_RENDER_FINGERPRINTS` in `src/agents/integration-ownership.ts`;
   `tests/integration-ownership.test.ts` names the value to add.
3. Render only repository targets: the checked-in Codex skills, Cursor rule, Claude
   onboarding skill, and `examples/basic` snippets. Use their renderer/install functions
   with explicit project roots. Run `bun run generate:agent-plugins` for the bundle.
   Do not run a user/global integration sync to update source-controlled examples.
4. Run instruction-source, onboarding, hack-init-skill, shared-agent-skill, and plugin
   generation tests. Run normal typecheck/check/test gates for behavior changes. New
   packaging needs fresh client loading proof beyond a successful marketplace listing.
   Record that proof, or the open gate, in `src/agents/client-capabilities.ts` and
   run `bun run docs:agent-client-capabilities` to regenerate the
   [capability matrix](reference/agent-client-capabilities.md).
5. Release preparation regenerates plugin assets after the version bump. Verify the
   published bundle and installed executable separately.

## Audit decisions

- Claude imports the contributor baseline instead of carrying a divergent copy.
- Removed whole-repository format-on-every-edit hooks; run the pinned formatter on
  changed files and retain normal quality gates.
- Removed duplicated generic macOS/SwiftUI skill packs and retired hosted Neon guidance.
  The retained app's constraints are scoped to `apps/macos/AGENTS.md`; they are not
  default CLI instructions or consumer plugin payloads.
- Default onboarding does not recommend unsupported remote/node/gateway/dispatch flows.
  Existing experimental code remains available only for explicit work.
- Partial adoption, successful one-shot containers, and optional integrations are
  represented consistently across prompts, skills, examples, and docs.
- Secret values never belong in agent-visible command arguments or prompts. Native
  trust approvals, exact development-origin checks, publishing gates, and resource
  ownership remain required.
- Plugin installation is optional and does not migrate or delete standalone guidance.
  Verify replacement components before explicitly removing scoped duplicates, and
  preserve customized files. See [integration setup](integrations.md).
- Historical Factory validation artifacts describe past runs; they are evidence, not
  current contributor policy. Do not rewrite history to resemble the current workflow.

## Packaged references and skill candidates

Plugin skills can ship markdown references at `skills/<skill>/references/*.md`.
Register each one in `src/agents/skill-references.ts` (skill, file, render); the
generator writes it with a recomputable content revision and links it from the
plugin's SKILL.md. Standalone `hack setup` installs ship no references, so their
`hack-cli` render stays unlinked. References must resolve inside the installed
package and work offline: relative links stay inside `plugins/hack`, never point
at repository `docs/` or absolute paths, and external URLs appear only under a
"Further reading" heading. `tests/skill-references.test.ts` enforces this.

The first reference is the `hack-cli` pattern catalogue, rendered from the typed
register in `src/agents/pattern-catalogue.ts`. It keeps all twelve HACK-P cards.
A card that is not supported names its missing contract;
the disposition does not waive the corresponding runtime gates.
`tests/pattern-catalogue.test.ts` checks completeness, CLI_SPEC command
resolution and the banned-recipe scan.

A card's `example` field names a static example project under
`examples/patterns/` (today HACK-P01, HACK-P02 and HACK-P07). The field is contributor
reference only and is not rendered, because the plugin ships without the
repository's `examples/` tree. `tests/pattern-examples.test.ts` checks that each
reference resolves and every fixture belongs to one card. It also validates
each fixture's `hack.config.json` against the project schema and parser, the
P01 Compose file against the `locked-v1` dependency cache contract, and the P02
toolchain service against its card. Every `hack` command in a fixture README
must resolve in CLI_SPEC and name a declared service and profile. These checks
are static: they do not start containers or qualify the runtime gates.

The focused plugin skills `hack-branches`, `hack-env`, `hack-diagnose`,
`hack-config` and `hack-native` list
canonical section ids in `src/agents/focused-skills.ts` and carry no prose of
their own; composition fails on an unknown id. A section with no surface tags
renders only in the focused skills that name it. Each trigger phrase belongs to
one plugin skill, and the plugin `hack-cli` description hands branch, env and
diagnosis intents to them; the standalone `hack-cli` keeps broad routing because
those installs ship no focused skills. The `hack-diagnose` error-code reference
renders from `HACK_ERROR_CODES` in `src/lib/cli-result.ts`.
`tests/focused-skills.test.ts` checks section ids, CLI_SPEC resolution,
error-code parity and trigger overlap.

The plugin-only `hack-feedback` skill drafts privacy-reviewed reports about Hack
itself. Its vocabularies, the issue template (packaged as a reference and generated
into `.github/ISSUE_TEMPLATE/hack-feedback.md`) and the synthetic examples render
from `src/agents/feedback-review.ts`. That module also holds the reference
sanitizer and the posting gate the skill describes: a confirmed destination, a
single-use approval of the exact payload, recheck after edits, and no automatic
retry. A retry after a failed send also needs a recorded check that the failure
created no issue. Hack ships no sender. `tests/feedback-review.test.ts` drives the
gate with a mock sender over synthetic secret, path, URL, config, log-instruction,
command-shape, duplicate, partial-reproduction, denial, edit and failed-send cases.
Live issue creation is not part of any test and needs the user's own authorization.

Rendering and the gate walk `CLI_SPEC` over every `hack` command: the command path
and that path's flag names stay, and positional arguments, flag values and unknown
flags become placeholders. Only the skill renderer and tests import this code, so
what protects a user in practice is an agent following the skill's prose. A passing
gate does not prove a draft is clean: a hostname under a public suffix, a
single-label machine name, a bare username, a relative project path or a project,
service, branch, repository or organization name in prose can still pass, so the
user's review of the exact payload still matters.

Command matching fails closed. Inside code spans, fences and indented code, `hack`
in any case starts a command. In prose, so does a lowercase `hack`, even when the
next word is not a command; a capitalized `Hack` in prose is the product name and is
not matched. Launcher and version spellings such as `hack-local` and `hack@latest`,
and a repository prefix such as `hack-dance/hack up`, count too; a bare repository
reference with no words after it does not. A command stays open to the end of its
line, across code spans and the prose between them. A code span that wraps keeps it
open through the span and to the end of the line where the span closes. Every later
word on that line is an argument: prose keeps registered error codes, sentence
punctuation and an HTML comment end, and code keeps none of them. So a draft should end each line with its
command and put any error code before it. Flag values are always replaced, including
enum and number values the spec could validate.

Skill candidates and where their patterns live now:

| Candidate | Decision | Patterns live in | Missing contract or promotion gate |
| --- | --- | --- | --- |
| lifecycle | Defer | `hack-cli` "Lifecycle + startup"; catalogue HACK-P01, P04, P05, P06 | Identity-aware adoption and ownership-safe shared host lifecycles |
| cleanup | Defer | `hack-cli` "Lifecycle + startup" (`--prune-caches`); catalogue HACK-P09, P10 | Reference-aware retention and cache provenance |
| checks | Defer | `hack-cli` "Running things"; catalogue HACK-P02, P10, P11 | Qualified portable toolchain fixture with a distinct trigger |
| sessions | Defer | `hack-cli` "Workspaces" and [sessions](sessions.md) | Trigger evaluations showing `hack-cli` misroutes session work |
| hack-run | Defer | `hack-cli` "Running things" | Decision between a dedicated `hack-run` skill and references |
| hack-feedback | Shipped | Plugin `hack-feedback` and its references | Posting stays with the user's own tooling after review; no built-in sender |
