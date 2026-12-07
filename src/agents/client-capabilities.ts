/**
 * Versioned agent-client capability matrix for Hack's optional agent
 * integrations. This module is data only.
 *
 * Invariants, enforced by tests/agent-client-capabilities.test.ts:
 * - Every client x capability pair has exactly one cell.
 * - A `verified` cell names an existing test file whose evidence class is
 *   `isolated-fixture` or stronger. A manifest parse, schema check or
 *   marketplace listing is never component-loading evidence.
 * - For the named native-plugin clients, a component is `unsupported` exactly
 *   when that client's plugin manifest does not declare it. Plugin MCP is read
 *   from the opt-in `hack-mcp` manifest; the default `hack` skills manifest
 *   never declares MCP.
 * - docs/reference/agent-client-capabilities.md matches this data; rewrite its
 *   generated section with `bun run docs:agent-client-capabilities`.
 *
 * Each cell records the client version, host label and source revision at
 * which it was classified. Those values describe one observation on one host;
 * they are not a cross-machine or long-term compatibility claim, and a status
 * for one client implies nothing about another client's UI or loading behavior.
 */

/** Increment when cells are reclassified or the cell shape changes. */
export const AGENT_CLIENT_CAPABILITY_MATRIX_VERSION = 5;

/** Latest observation date (UTC); older cells retain their own provenance. */
export const AGENT_CLIENT_CAPABILITY_OBSERVED_ON = "2026-12-04";

export const AGENT_CLIENTS = [
  "codex",
  "claude",
  "cursor",
  "standalone",
] as const;
export type AgentClient = (typeof AGENT_CLIENTS)[number];

export const AGENT_CLIENT_CAPABILITIES = [
  "packaging",
  "skillDiscovery",
  "hooks",
  "pluginMcp",
  "standaloneMcp",
  "rules",
  "ui",
] as const;
export type AgentClientCapability = (typeof AGENT_CLIENT_CAPABILITIES)[number];

export type CapabilityStatus = "verified" | "untested" | "unsupported";

/**
 * Evidence classes, weakest first. `source-read` and `schema` describe files
 * Hack ships; only `isolated-fixture` and `authenticated-session` observe a
 * client loading a component.
 */
export const EVIDENCE_CLASSES = [
  "source-read",
  "schema",
  "isolated-fixture",
  "authenticated-session",
] as const;
export type EvidenceClass = (typeof EVIDENCE_CLASSES)[number];

export interface AgentClientDefinition {
  readonly client: AgentClient;
  readonly label: string;
  /** Repository-relative manifest of the default `hack` (skills) plugin. */
  readonly manifestPath: string;
  /** Repository-relative manifest of the opt-in `hack-mcp` plugin. */
  readonly mcpManifestPath: string;
}

export interface AgentClientCapabilityDefinition {
  readonly capability: AgentClientCapability;
  readonly label: string;
  readonly meaning: string;
}

export interface ClientCapabilityCell {
  readonly client: AgentClient;
  readonly capability: AgentClientCapability;
  readonly status: CapabilityStatus;
  readonly evidenceClass: EvidenceClass;
  /** Repository-relative file that carries the evidence. */
  readonly evidenceRef: string;
  /** Installed client version observed during classification, if any. */
  readonly observedClientVersion: string | null;
  /** Commit of the Hack source that was classified. */
  readonly sourceSha: string;
  /** Non-identifying label of the host that produced the observation. */
  readonly hostLabel: string;
  readonly note: string;
  /** Proof still required before the cell can be `verified`; null if none. */
  readonly openGate: string | null;
}

export const AGENT_CLIENT_DEFINITIONS: readonly AgentClientDefinition[] = [
  {
    client: "codex",
    label: "Codex",
    manifestPath: "plugins/hack/.codex-plugin/plugin.json",
    mcpManifestPath: "plugins/hack-mcp/.codex-plugin/plugin.json",
  },
  {
    client: "claude",
    label: "Claude Code",
    manifestPath: "plugins/hack/.claude-plugin/plugin.json",
    mcpManifestPath: "plugins/hack-mcp/.claude-plugin/plugin.json",
  },
  {
    client: "cursor",
    label: "Cursor",
    manifestPath: "plugins/hack/.cursor-plugin/plugin.json",
    mcpManifestPath: "plugins/hack-mcp/.cursor-plugin/plugin.json",
  },
  {
    client: "standalone",
    label: "Standalone (portable manifest or generic stdio MCP client)",
    manifestPath: "plugins/hack/plugin.json",
    mcpManifestPath: "plugins/hack-mcp/plugin.json",
  },
];

export const AGENT_CLIENT_CAPABILITY_DEFINITIONS: readonly AgentClientCapabilityDefinition[] =
  [
    {
      capability: "packaging",
      label: "Packaging",
      meaning:
        "The client accepts, installs and enables the default `hack` plugin package in a session.",
    },
    {
      capability: "skillDiscovery",
      label: "Skill discovery",
      meaning:
        "A fresh session discovers the plugin's bundled skills (hack-cli, hack-branches, hack-env, hack-diagnose, hack-config, hack-native, hack-feedback, hack-init, hack-install, hack-remote).",
    },
    {
      capability: "hooks",
      label: "Hooks",
      meaning: "The client runs plugin-shipped hooks; Hack v5 declares none.",
    },
    {
      capability: "pluginMcp",
      label: "Plugin MCP",
      meaning:
        "The client starts the `hack mcp serve` server declared by the opt-in `hack-mcp` plugin and lists its tools. The default `hack` plugin ships no MCP.",
    },
    {
      capability: "standaloneMcp",
      label: "Standalone MCP",
      meaning:
        "The client loads an MCP entry written by `hack mcp install` (stdio or a selected MCP bundle) without the plugin.",
    },
    {
      capability: "rules",
      label: "Rules",
      meaning: "The client loads a plugin-shipped rule file.",
    },
    {
      capability: "ui",
      label: "UI",
      meaning:
        "The client renders plugin presentation metadata (display name, default prompts, brand color).",
    },
  ];

const SOURCE_SHA = "ec56769bdc046f5b64e621eb04613cfb00a65ced";
/** Frozen declaration-removal revision; schema evidence, not fresh client loading. */
const EXPLICIT_INTEGRATIONS_SOURCE_SHA =
  "5c066d6cca0d26212b1b46681111c4a393b0cd0b";
/** Base of the change that moved plugin MCP into the `hack-mcp` package. */
const MCP_PACKAGE_SOURCE_SHA = "3e261d517ed78fbf55c786682ee95291021cba63";
/** Source commit observed in isolated plugin-load sessions on 2026-12-04. */
const PLUGIN_LOAD_OBSERVED_SHA = "a64e58021612be4175018f4323575d60f1758565";
const HOST = "macos-arm64-contributor";
const CODEX_VERSION = "codex-cli 0.162.1";
const CODEX_OBSERVED_VERSION = "codex-cli 0.174.0";
const CLAUDE_VERSION = "Claude Code 2.1.296";
const CLAUDE_OBSERVED_VERSION = "Claude Code 2.1.333";
const CURSOR_VERSION = "Cursor 3.24.12";
const CURSOR_OBSERVED_VERSION = "cursor-agent 2026.11.22-e9042b2";
const BUNDLE_FIXTURE = "tests/mcp-bundle-client.test.ts";
/** Authenticated client sessions against a source build (HACK-2083). */
const SESSION_HOST = "linux-x64-contributor";
const SESSION_SOURCE_SHA = "ab29d491302b533b75aa2b6e1c75f43bb50270c0";
const SESSION_REF = "docs/reference/mcp-tools.md";
const SESSION_GATE =
  "Replay this as a repository fixture (tests/mcp-bundle-client.test.ts end to end, with the entry written by `hack mcp install` in an isolated client home); an authenticated session is evidence but not a repeatable test.";
const PLUGIN_SESSION_GATE =
  "Replay this as a repeatable repository test fixture in an isolated client home; an authenticated session is evidence but not an automated test.";

export const AGENT_CLIENT_CAPABILITY_MATRIX: readonly ClientCapabilityCell[] = [
  // Codex
  {
    client: "codex",
    capability: "packaging",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack/.codex-plugin/plugin.json",
    observedClientVersion: CODEX_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "In an isolated Codex profile, `codex plugin marketplace add hack-dance/hack --ref next` (and local checkout) plus `codex plugin add hack@hack-dance` installed and enabled the package into the local plugin cache with zero errors, then uninstalled cleanly.",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "codex",
    capability: "skillDiscovery",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack/.codex-plugin/plugin.json",
    observedClientVersion: CODEX_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "A fresh `codex exec` session in an empty temp directory discovered all eight `hack:hack-*` skills (hack-branches, hack-cli, hack-diagnose, hack-env, hack-feedback, hack-init, hack-install, hack-remote) with zero Hack errors.",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "codex",
    capability: "hooks",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/.codex-plugin/plugin.json",
    observedClientVersion: CODEX_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Hack ships no Codex plugin hooks; the manifest declares no `hooks` key. This says nothing about Codex's own hook support.",
    openGate: null,
  },
  {
    client: "codex",
    capability: "pluginMcp",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack-mcp/.mcp.json",
    observedClientVersion: CODEX_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "In an isolated Codex profile, `codex plugin add hack-mcp@hack-dance` installed and enabled the opt-in package; a fresh `codex exec` session started `hack mcp serve` from the plugin bundle (verified with an isolated server-name probe as a deferred MCP namespace with zero startup errors). Public OpenAI portal submission remains blocked on local stdio MCP unless the organization is allowlisted.",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "codex",
    capability: "standaloneMcp",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: SESSION_REF,
    observedClientVersion: "codex-cli 0.168.0",
    sourceSha: SESSION_SOURCE_SHA,
    hostLabel: SESSION_HOST,
    note: "A `codex exec` model session loaded `hack mcp serve` (entry passed with `-c mcp_servers.hack.*`, same command and args as the installer writes) and called the tools: background start, cursor reads, inspect, cancel and request-key reuse; with default settings no client limit interrupted a foreground exec of 90 s or of 200 s (longer calls not measured). With `tool_timeout_sec = 30` Codex reported `timed out awaiting tools/call after 30s` and Hack stopped the command (exit 143). `start` and `cancel` are destructive: a headless run needs `default_tools_approval_mode` or refuses them.",
    openGate: SESSION_GATE,
  },
  {
    client: "codex",
    capability: "rules",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/.codex-plugin/plugin.json",
    observedClientVersion: CODEX_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Hack ships no Codex plugin rule file. Project AGENTS.md snippets are standalone setup, not a plugin component.",
    openGate: null,
  },
  {
    client: "codex",
    capability: "ui",
    status: "untested",
    evidenceClass: "schema",
    evidenceRef: "plugins/hack/.codex-plugin/plugin.json",
    observedClientVersion: CODEX_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Manifest declares an `interface` block (display name, default prompts, brand color); rendering was not observed.",
    openGate:
      "Observe the installed plugin's presentation in the Codex UI for this client version.",
  },
  // Claude Code
  {
    client: "claude",
    capability: "packaging",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack/.claude-plugin/plugin.json",
    observedClientVersion: CLAUDE_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "`claude plugin validate --strict` passed on the repo marketplace, `plugins/hack`, and `plugins/hack-mcp` (reporting directory advisory warnings for missing PNG/JPEG icon, README one-step install line, and `network.hosts` on `hack-mcp`). Both two-step (`marketplace add` + `install hack@hack-dance`) and one-step (`claude plugin install hack --marketplace hack-dance/hack#next`) installed cleanly into an isolated profile, loaded in `claude -p --output-format stream-json`, and uninstalled cleanly. Neither plugin ships a top-level `bin/` directory.",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "claude",
    capability: "skillDiscovery",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack/.claude-plugin/plugin.json",
    observedClientVersion: CLAUDE_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "A fresh `claude -p --output-format stream-json --verbose` session in an empty temp directory reported all eight `hack:hack-*` skills in its `system/init` event with zero errors.",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "claude",
    capability: "hooks",
    status: "unsupported",
    evidenceClass: "schema",
    evidenceRef: "plugins/hack/.claude-plugin/plugin.json",
    observedClientVersion: CLAUDE_VERSION,
    sourceSha: EXPLICIT_INTEGRATIONS_SOURCE_SHA,
    hostLabel: HOST,
    note: "Hack v5 ships explicitly invoked skills; no automatic session hooks.",
    openGate: null,
  },
  {
    client: "claude",
    capability: "pluginMcp",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack-mcp/.mcp.json",
    observedClientVersion: CLAUDE_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "After `claude plugin install hack-mcp --marketplace hack-dance/hack#next` (and two-step `install hack-mcp@hack-dance`), a fresh `claude -p --output-format stream-json --verbose` session reported `plugin:hack-mcp:hack` with `status: connected`, all 22 `mcp__plugin_hack-mcp_hack__*` tools, and the `hack-init` prompt with zero errors.",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "claude",
    capability: "standaloneMcp",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: SESSION_REF,
    observedClientVersion: "Claude Code 2.1.322",
    sourceSha: SESSION_SOURCE_SHA,
    hostLabel: SESSION_HOST,
    note: "A `claude -p` session loaded `hack mcp serve` from an explicit `--mcp-config` (same command and args as the installer writes; no project approval bypassed), found the tools through its tool search and called them: background start, cursor reads, inspect, cancel and request-key reuse; a foreground exec of 90 s completed. The project-scoped installer entry still reports pending approval in an isolated HOME, as before.",
    openGate: SESSION_GATE,
  },
  {
    client: "claude",
    capability: "rules",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/.claude-plugin/plugin.json",
    observedClientVersion: CLAUDE_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Hack ships no Claude plugin rule file. Project CLAUDE.md snippets are standalone setup, not a plugin component.",
    openGate: null,
  },
  {
    client: "claude",
    capability: "ui",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/.claude-plugin/plugin.json",
    observedClientVersion: CLAUDE_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Manifest declares no presentation metadata. Codex UI metadata implies nothing for Claude Code.",
    openGate: null,
  },
  // Cursor
  {
    client: "cursor",
    capability: "packaging",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack/.cursor-plugin/plugin.json",
    observedClientVersion: CURSOR_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "`cursor-agent plugin marketplace add https://github.com/hack-dance/hack --git-ref next` indexed both `hack` and `hack-mcp` (2 plugins) and removed cleanly; `--plugin-dir plugins/hack` and `--plugin-dir plugins/hack-mcp` both loaded in a fresh trusted session. docs/integrations.md records an earlier manual symlink-rejection observation (Cursor 3.18.25).",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "cursor",
    capability: "skillDiscovery",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack/.cursor-plugin/plugin.json",
    observedClientVersion: CURSOR_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "In a fresh `cursor-agent -p --trust --plugin-dir plugins/hack` session, all eight skills from `plugins/hack` loaded (observed as an exact +8 skill count delta over the no-plugin baseline on an account with pre-existing overflow skills; a 1-skill control gave +1).",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "cursor",
    capability: "hooks",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/.cursor-plugin/plugin.json",
    observedClientVersion: CURSOR_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Hack ships no Cursor plugin hooks; the manifest declares no `hooks` key.",
    openGate: null,
  },
  {
    client: "cursor",
    capability: "pluginMcp",
    status: "untested",
    evidenceClass: "authenticated-session",
    evidenceRef: "plugins/hack-mcp/.mcp.json",
    observedClientVersion: CURSOR_OBSERVED_VERSION,
    sourceSha: PLUGIN_LOAD_OBSERVED_SHA,
    hostLabel: HOST,
    note: "A fresh `cursor-agent -p --trust --plugin-dir plugins/hack-mcp --approve-mcps` session started `hack mcp serve` and exposed all 22 `hack.*` tools under the `plugin-hack-mcp-hack` namespace with zero errors.",
    openGate: PLUGIN_SESSION_GATE,
  },
  {
    client: "cursor",
    capability: "standaloneMcp",
    status: "untested",
    evidenceClass: "schema",
    evidenceRef: "tests/mcp-install.test.ts",
    observedClientVersion: CURSOR_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Tests check the `.cursor/mcp.json` entry Hack writes; Cursor itself never loaded it in a fixture.",
    openGate:
      "Add an isolated Cursor fixture that loads the written entry and lists Hack tools.",
  },
  {
    client: "cursor",
    capability: "rules",
    status: "unsupported",
    evidenceClass: "schema",
    evidenceRef: "plugins/hack/.cursor-plugin/plugin.json",
    observedClientVersion: CURSOR_VERSION,
    sourceSha: EXPLICIT_INTEGRATIONS_SOURCE_SHA,
    hostLabel: HOST,
    note: "Hack v5 ships explicitly invoked skills; no injected rules.",
    openGate: null,
  },
  {
    client: "cursor",
    capability: "ui",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/.cursor-plugin/plugin.json",
    observedClientVersion: CURSOR_VERSION,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Manifest declares no presentation metadata. Codex UI metadata implies nothing for Cursor.",
    openGate: null,
  },
  // Standalone: no named client; the portable manifest or a generic stdio MCP client.
  {
    client: "standalone",
    capability: "packaging",
    status: "untested",
    evidenceClass: "schema",
    evidenceRef: "plugins/hack/plugin.json",
    observedClientVersion: null,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Portable agent-plugins manifest is derived from the Codex manifest; no portable consumer was observed.",
    openGate: "Name a portable consumer and observe it install the package.",
  },
  {
    client: "standalone",
    capability: "skillDiscovery",
    status: "untested",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/plugin.json",
    observedClientVersion: null,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "The portable manifest declares no component paths; discovery of `skills/` by convention is unverified.",
    openGate:
      "Name a portable consumer and observe skill discovery in a fresh session.",
  },
  {
    client: "standalone",
    capability: "hooks",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/plugin.json",
    observedClientVersion: null,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "The portable manifest carries hooks only through the OpenAI extension, and Hack ships none there.",
    openGate: null,
  },
  {
    client: "standalone",
    capability: "pluginMcp",
    status: "untested",
    evidenceClass: "schema",
    evidenceRef: "plugins/hack-mcp/mcp.json",
    observedClientVersion: null,
    sourceSha: MCP_PACKAGE_SOURCE_SHA,
    hostLabel: HOST,
    note: "The opt-in `hack-mcp` portable MCP manifest adds an explicit stdio transport to the same launch as its `.mcp.json`; the default `hack` package ships no MCP file.",
    openGate:
      "Name a portable consumer and observe it start the declared server.",
  },
  {
    client: "standalone",
    capability: "standaloneMcp",
    status: "verified",
    evidenceClass: "isolated-fixture",
    evidenceRef: BUNDLE_FIXTURE,
    observedClientVersion: "@modelcontextprotocol/sdk 1.26.0 (Bun 1.4.2)",
    sourceSha: "f0c0d1740db3cd45f22594f32dcbff8087a55d97",
    hostLabel: HOST,
    note: "The client-independent bundle fixture passed on Apple Silicon macOS: a real SDK client loaded the generated stdio entry, listed tools, called hack.projects.list through the compiled CLI with an isolated empty registry and unavailable Docker, then observed owned backend retirement. Source-matched adapter/owner/backend and CLI were built locally. This qualifies this SDK transport, not agent authentication, plugin loading or a published installation.",
    openGate: null,
  },
  {
    client: "standalone",
    capability: "rules",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/plugin.json",
    observedClientVersion: null,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "No portable rule component is shipped.",
    openGate: null,
  },
  {
    client: "standalone",
    capability: "ui",
    status: "unsupported",
    evidenceClass: "source-read",
    evidenceRef: "plugins/hack/plugin.json",
    observedClientVersion: null,
    sourceSha: SOURCE_SHA,
    hostLabel: HOST,
    note: "Presentation metadata exists only in the OpenAI extension; no portable UI is claimed.",
    openGate: null,
  },
];
