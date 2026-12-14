/**
 * Keep the .38 archive byte-exact. These pages predate the distinction
 * between the published v4 installer and the v5 preview. Correct only prose in
 * those verified snapshots, before link rewriting and the shared page exports.
 */
export function curateChannelGuide(slug: string, source: string): string {
  switch (slug) {
    case "architecture":
      return source
        .replace(
          "Compose is the default execution backend on every platform.",
          "Stable v4.3.1 uses Compose. The Apple Silicon candidate can use Hack VMM."
        )
        .replace(
          "Compose is the\ndefault on every platform. Native is an opt-in preview on Apple Silicon macOS,\ninstalled through the separate `hack-next` channel.",
          "Stable v4.3.1 runs Compose. On Apple Silicon the separate `hack-next`\nlauncher selects Hack VMM unless you set `HACK_RUNTIME_BACKEND=compose`.\nLinux candidates use Compose only. Native is an Apple Silicon preview."
        );
    case "guides/prereleases":
      return source.replace(
        "Stable v5 `hack` uses the Compose backend by default. The native backend is an\nopt-in preview on Apple Silicon macOS. The standard stable Apple Silicon install\nincludes it, chosen with the `runtime.engine` setting; see",
        "Stable v4.3.1 uses Compose only. On Apple Silicon, the v5 candidate\nincludes Hack VMM. See"
      );
    case "native/full-reference":
      return source
        .replace(
          "Stable v5 runs projects on the Compose backend through `hack`.",
          "Stable v4.3.1 runs projects through Compose."
        )
        .replace(
          "an executor pins a different release, every start and `runtime prepare` in that home\nrefuses with `provider_pin_changed` and names both versions. Nothing in the home is",
          "an executor pins an incompatible release, starting a project in that home fails\nwith `provider_pin_changed` and names both versions. Nothing in the home is"
        );
    case "native/install":
      return source
        .replace(
          "The standard stable Apple Silicon install also includes the native engine\nas a preview. See [turn on the native engine](../versions/v5/install.md#turn-on-the-native-engine-preview)\nfor the stable install and engine setting.",
          "Stable v4.3.1 uses Compose only. This prerelease includes Hack VMM on\nApple Silicon. [Try native](/docs/v5/native/start) after installation."
        )
        .replace(
          "Only an\nexplicit [Compose test](#test-both-backends) uses your own Hack home.",
          "Running the candidate on [Compose](#test-both-backends), including on Linux,\nuses your regular Hack home by default."
        )
        .replace("Compose is the default for stable v5. ", "")
        .replace(
          "overriding inherited selectors such as `HACK_NATIVE_BINARY`,\n`HACK_NATIVE_HOME`, `HACK_HOME` and `HACK_GLOBAL_CONFIG_PATH`.",
          "setting `HACK_NATIVE_BINARY`, `HACK_NATIVE_HOME` and `HACK_HOME`, clearing\n`HACK_GLOBAL_CONFIG_PATH` and refusing a conflicting `HACK_NATIVE_HOME`."
        )
        .replace(
          "so `https://<project>.hack` routes, container DNS and CA trust use the global\nservices that `hack global install` already set up.",
          "so routes, container DNS and CA trust use the shared global services.\nStable v4.3.1 sets up `.hack` and `.hack.gy`. New v5 projects default to\n`.hack.local`. Follow [Compose machine setup](/docs/v5/install#set-up-the-machine)\nfor that domain."
        )
        .replace(
          "Compose startup budget; a cold image build can need a larger\n`HACK_COMPOSE_STARTUP_TIMEOUT_MS`.",
          "Compose startup budget. For detached runs, `HACK_COMPOSE_IMAGE_TIMEOUT_MS`\nlimits image builds, pulls and container creation. `HACK_COMPOSE_STARTUP_TIMEOUT_MS`\nand `HACK_COMPOSE_STARTUP_CEILING_MS` apply to starting containers and waiting\nfor dependencies."
        )
        .replace(
          "- `hack-next` does not set up the shared global services for you. Install or\n  change them with stable `hack global` commands before the `hack-next` run.",
          "- Review the v5 Compose setup plan before changing shared global services.\n  Use the same Compose launcher throughout the test."
        )
        .replace(
          "Use `hack-next` for both setup and project commands:\n\n```sh\nhack-next native setup\nhack-next doctor --native-preflight\nhack-next up -d\n```",
          'Use `hack-next` for setup. In a project with a Compose file, run\n\n```sh\n"$HOME/.hack-next/bin/hack-next" native setup\n"$HOME/.hack-next/bin/hack-next" doctor --native-preflight\n```\n\nFor a native-format `.hack/hack.config.json`, run `native setup` and then\n`"$HOME/.hack-next/bin/hack-next" config validate` instead of the preflight.\nAfter checking the project, start it with `"$HOME/.hack-next/bin/hack-next" up -d`.'
        )
        .replace(
          "Older prerelease bundles can start stable `hackd`, so use this order with every bundle:",
          "Older prerelease bundles can start stable `hackd`. The following sequence\nassumes you have stable Hack and a working global proxy for an existing\nproject. If you have only the candidate, skip the stable commands. For a\nnew `.hack.local` project, use [v5 Compose setup](/docs/v5/install#set-up-the-machine)."
        );
    case "native/try-it":
      return source
        .replace(
          "Nothing here changes your stable Hack. Stable `hack`, `~/.hack` and your Compose\nprojects keep working the whole time.",
          "Stable v4.3.1 uses Docker Compose. On Apple Silicon, the v5 candidate runs\nsupported projects in Hack VMM. Use a disposable checkout and synthetic data.\nThe two engines have separate volumes."
        )
        .replace(
          "Ask Hack whether the project can run on native before you start it:",
          'For a native-format project, run `"$HOME/.hack-next/bin/hack-next" config validate` in the checkout. The preflight below is for projects with a Compose file.'
        )
        .replace(
          "doctor --path /absolute/project",
          "doctor --native-preflight --path /absolute/project"
        )
        .replace(
          "Compose is the default for stable v5. On Apple Silicon macOS, `hack-next`\nselects native.",
          "On Apple Silicon macOS, `hack-next` selects native unless overridden.\nRead the [preflight results](/docs/v5/native/preflight) before starting."
        )
        .replace(
          "Stop the project with `hack down` from another terminal, as above.",
          "Use the same `hack-next` launcher to stop the project, as above."
        )
        .replace(
          "`hack down`, then `hack down --recover` if it reports that the owner is gone.",
          "the `down` command above. Add `--recover` only if the owner is gone."
        )
        .replace(
          "**Run `hack-next` on Compose.** Set one variable:",
          "**Run `hack-next` on Compose.** This shares your regular Hack home by default.\n[Stop stable hackd first](../guides/candidate-install.md#stop-stable-hackd-before-a-compose-run).\nDo not run both CLIs against the same home at once. Keep the override for all\ncandidate commands, including `down`."
        )
        .replace(
          "**Use stable Hack.** Run `hack up` in the project as you always did. The native\ntest did not touch your stable setup.",
          "**Use stable Hack.** If your project runs with v4.3.1 and a Compose file,\nrun `hack up` with that CLI. A native-format project needs a v5 CLI."
        )
        .replace(
          "On Compose, `hack-next` uses your normal Hack home, the same one stable Hack\nuses. Do not run both against it at once. Stop the stable daemon first; the order is\nin [Stop stable hackd before a Compose run](../guides/candidate-install.md#stop-stable-hackd-before-a-compose-run).\n\n",
          ""
        );
    default:
      return source;
  }
}
