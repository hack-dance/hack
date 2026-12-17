/**
 * Keep the .38 archive byte-exact. Correct the installer, branch and folder
 * sharing guidance in verified snapshots before rewriting links and
 * generating the shared page exports.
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
    case "cli":
      return source
        .replace(
          "In a linked git worktree, these commands default the branch instance to the sanitized current git\nbranch when no `--branch` is passed (`worktree.auto_branch`), so two checkouts never fight over the\nsame hostnames. A one-line notice is printed to stderr when the default kicks in, so captured\nstdout stays clean.",
          "For a native-format project on the native backend, pass `--branch <name>`\neven in a linked worktree. Without it, `hack up` selects the base instance\nand refuses a route that resolves to the worktree branch.\n\nWith a Compose file, these commands use the linked worktree's current Git\nbranch by default (`worktree.auto_branch`). Hack converts the name to a\nhostname-safe label and prints a notice to stderr, keeping stdout clean."
        )
        .replace(
          "A detached linked worktree has no branch name to derive, so these commands fail instead of silently\ntargeting the base instance. Pass `--branch <name>` to select an isolated instance, or set\n`worktree.auto_branch` to `false` only when intentionally opting into the base instance.\n\nOpt out:\n\n- pass `--branch <name>` explicitly (always wins), or\n- set `worktree.auto_branch` to `false` in `.hack/hack.config.json` to target the base instance.",
          "In a detached linked worktree with a Compose file, `hack ps` lists the base\nand branch instances. Commands that need one target, such as `hack up`,\nrequire `--branch <name>` unless you set `worktree.auto_branch` to `false`\nin `.hack/hack.config.json` to select the base instance. An explicit branch\nalways takes precedence."
        );
    case "env":
      return source.replace(
        "- `hack up` in a linked worktree auto-selects a branch instance (`worktree.auto_branch`); that\n  selection determines which instance's resolved env is the one actually injected, so keep the\n  key readable from every checkout that runs `hack up`",
        "- With a Compose file, `hack up` in a linked worktree uses the checked-out branch\n  by default (`worktree.auto_branch`). For a native-format project on the native\n  backend, pass `--branch <name>` to select a branch instance. Hack injects\n  the selected instance's environment. Keep its key readable from each checkout."
      );
    case "guides/prereleases":
      return source.replace(
        "Stable v5 `hack` uses the Compose backend by default. The native backend is an\nopt-in preview on Apple Silicon macOS. The standard stable Apple Silicon install\nincludes it, chosen with the `runtime.engine` setting; see",
        "Stable v4.3.1 uses Compose only. On Apple Silicon, the v5 candidate\nincludes Hack VMM. See"
      );
    case "native/full-reference":
      return source
        .replace(
          "Native `up` accepts an explicit branch or the branch inferred from a linked Git\nworktree when its exact source root can be shared with a fresh or matching pool.\nThe runtime checks source compatibility before startup hooks; `restart` repeats\nthis check before stopping the existing graph. A running VM's mounts never change, so\na root that a running pool does not already share needs a restart of the pool. When\nnothing uses the pool live, `up` restarts it for the root and prints one line saying\nso. Otherwise it refuses: stop the projects that use the pool (`down` in\neach) and run `up` again. Projects and worktrees the pool was started with can run together; see\n[one pool, several project roots](#explicit-writable-development-source).",
          "For a project with a Compose file, native `up` accepts an explicit branch or\ninfers the checked-out branch in a linked Git worktree with automatic branch\nselection enabled. For a native-format project, use `--branch <name>` to\nselect a branch instance. Otherwise the command selects the base instance.\n\nFor a project with a Compose file, the runtime checks source sharing before\nstartup hooks. `restart` repeats this check before stopping the existing graph.\nIf the VM needs another approved project folder, `up` restarts an idle pool\nand prints a notice. If other projects use the pool, run `down` in each and\nretry. A native-format start keeps the shares of an existing VM.\nSee [one pool, several project roots](#explicit-writable-development-source)."
        )
        .replace(
          "Projects and linked worktrees the development pool was started with can run\ntogether in one native home. The first root is the\npool's primary share. Native `up` in another root adds that root itself when the",
          "Projects and linked worktrees can run together in one native home. The first\nroot is the pool's primary share. For a native-format project, `up` keeps the\nshares of an existing VM. When creating a VM, it adds the project folder only\nif a service or job mounts source and the machine grants access.\n\nFor a project with a Compose file, `up` in another root adds that root when the"
        )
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
          "Projects and linked worktrees the native pool was started with can run together\nand share that pool's VM and HTTPS router. Add another project root while the\npool is stopped. A start from an unshared root is refused while the pool runs; see [one pool, several project roots](native-candidate.md#explicit-writable-development-source).",
          'Projects and linked worktrees can share the native pool\'s VM and HTTPS router.\nFor a project with a Compose file, `up` can restart an idle pool to add an\napproved project folder. If other projects use the pool, run\n`"$HOME/.hack-next/bin/hack-next" down` in each first. A native-format start\nkeeps the folders of an existing VM.\nSee [one pool, several project roots](native-candidate.md#explicit-writable-development-source).'
        )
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
