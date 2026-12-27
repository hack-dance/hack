/**
 * Keep the .39 snapshots byte-exact. The release branch still described
 * .38 as the newest installer when these pages were captured. Preserve
 * the .38 upgrade and recovery instructions for existing installations.
 */
export function curateChannelGuide(slug: string, source: string): string {
  switch (slug) {
    case "guides/prereleases":
      return source.replace(
        "stable. On Apple Silicon the .38 launcher selects native unless you set\n`HACK_RUNTIME_BACKEND=compose`. When both the manager and the bundle support\n[project selection](candidate-install.md#project-selection-in-newer-builds),\nexplicit engine choices take precedence. Without a setting, a new native-format\nproject uses native and existing Compose data keeps the project on Compose. Linux\ncandidates run Compose.",
        "stable. On Apple Silicon, the .39 manager and bundle support\n[project selection](candidate-install.md#project-selection-in-newer-builds).\nExplicit engine settings take precedence. Without a setting, new native-format\nprojects use native and existing Compose data keeps a project on Compose.\nLinux candidates use Compose only. The .38 manager needs a\n[verified replacement](candidate-install.md#rollback-recovery-and-replacing-the-manager)\nbefore it can install .39."
      );
    case "native/install":
      return source
        .replace(
          "the development manager (install receipt v3)",
          "the .39 manager (install receipt v3)"
        )
        .replace(
          "The development\nmanager verifies a fresh copy",
          "The .39\nmanager verifies a fresh copy"
        )
        .replace(
          "## Use the published 5.0.0-next.38 launcher",
          "## Check the selected launcher"
        )
        .replace(
          "On Apple Silicon macOS, `hack-next` selects native by default for all CLI\ncommands, including `doctor` and `config`. It sets `HACK_NATIVE_BINARY` and\nuses the recorded `native-home` and `cli-home` for `HACK_NATIVE_HOME` and\n`HACK_HOME`. It clears `HACK_GLOBAL_CONFIG_PATH` and refuses a conflicting\n`HACK_NATIVE_HOME`. To run the same candidate on Compose,\n[stop stable hackd](#stop-stable-hackd-before-a-compose-run) and set\n`HACK_RUNTIME_BACKEND=compose`. Compose uses your regular Hack home. The\nmacOS launcher also accepts `HACK_RUNTIME_BACKEND=native`. On supported Linux,\n`hack-next` uses Compose and refuses explicit native selection. Explicit native project\nadaptation, dependency, routing and source-sharing settings still reach the CLI, as",
          "With both the .39 manager and bundle, Apple Silicon uses\n[project selection](#project-selection-in-newer-builds). The .38 bundle\nkeeps its previous native default unless overridden. When using native,\nthe launcher sets `HACK_NATIVE_BINARY`, selects the recorded `native-home`\nand `cli-home` and rejects a conflicting `HACK_NATIVE_HOME`.\n[Stop stable hackd](#stop-stable-hackd-before-a-compose-run) before running\nthe candidate on Compose. Compose uses your regular Hack home.\nOn Linux, `hack-next` uses Compose and refuses explicit native selection.\nNative adaptation, dependency, routing and source-sharing settings still reach the CLI, as"
        )
        .replace(
          "If the target release includes `hack-cli-compat`, managers from",
          "The .39 bundle includes `hack-cli-compat`. Managers from"
        )
        .replace(
          "the reviewed manager upgrade procedure above when a fixed manager ships.",
          "the verified .39 manager upgrade procedure above."
        );
    case "native/try-it":
      return source
        .replace(
          "Nothing here changes your stable Hack: `hack`, `~/.hack`, and your Compose/Docker\nvolumes keep working the whole time. The native preview ships today through the\nopt-in `hack-next` v5 candidate channel (`v5.0.0-next.38`).",
          "The candidate installer leaves stable `hack` in place. Before running the\ncandidate on Compose, stop stable `hackd`. The native preview uses the\nopt-in `hack-next` v5 candidate channel (`v5.0.0-next.39`)."
        )
        .replace(
          'Published stable Hack (`v4.3.1`) uses Docker Compose. On Apple Silicon macOS,\nthe separate `hack-next` candidate command (`"$HOME/.hack-next/bin/hack-next"`)\nselects **native (`hack-vmm`) unless overridden** with its receipt-owned homes;\npass `HACK_RUNTIME_BACKEND=compose` to run the same candidate on Compose\n(shares `~/.hack` with stable — stop stable `hackd` first). On Linux,\n`hack-next` uses Compose only. Existing Compose users can keep Compose and\ntheir existing data, and the future stable v5 default on Apple Silicon stays\nconditional on qualification. Project file format (native-format',
          'Stable Hack (`v4.3.1`) uses Docker Compose. With the .39 manager and\nbundle, run `"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json`\nin the checkout. On Apple Silicon, eligible new projects use native by\ndefault. Existing Compose data keeps the project on Compose. Stop stable\n`hackd` before using the candidate on Compose because they share `~/.hack`.\nLinux candidates use Compose only. Project file format (native-format'
        );
    default:
      return source;
  }
}
