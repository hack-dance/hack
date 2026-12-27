# Testing the Hack CLI

Choose the examples that fit your change. The [required checks](../AGENTS.md#verification)
stay the same.

- Capture complete stdout, stderr and exit status alongside the
  [JSON result](./cli-result.test.ts). Compare piped output with a
  [color-enabled terminal](./cli-help.test.ts). If a formatter is
  optional, repeat the command with and without it. Check for missing text even
  when both runs succeed.
- Run each changed recovery command through its target shell in the original
  directory. Use the current build to check that the CLI accepts the arguments.
- Test an immediate interrupt and another after observing readiness. Check for
  cleanup and delayed effects in both cases. See the [compiler cancellation
  tests](./native-config-command.test.ts) and [Compose lifecycle
  tests](../packages/hack-cli/tests/compose_lifecycle.rs).
- Check that work within the deadline finishes. Also test overruns and descendant
  cleanup as in the [shell timeout tests](./shell-timeout.test.ts).
- Change an actual lockfile or runtime input. Verify both the fingerprint and
  volume name in the [cache tests](./dependency-cache.test.ts).
- Exercise the public operation with a [held registry lock and a stale
  lock](./projects-registry-lock.test.ts). For [volume
  deletion](./disposable-cache-volumes.test.ts), check ownership
  separately from eligibility.
- Create [missing-project fixtures](./dev-command.test.ts) outside
  any `.hack` or legacy `.dev` project. Discovery walks up the directory tree.
  Set fixture permissions explicitly and retain refusal cases for unsafe modes.
  Observe the owned child's exit separately from its launcher's before removing state.
- Report how many platform-specific cases ran. Isolate concurrent builds that
  share a checkout or output directory before attributing a failure to the patch.

## Check a cancelled CI run

If both `test` and `docker-e2e` fail, check **Change scope** first. A timeout
during Bun setup can leave both jobs without any shards to run. Compare the
first failed step with the test logs before retrying. All workflows use the
same revision of `oven-sh/setup-bun` to download the requested version from
GitHub Releases. Keep that revision consistent when updating the action.

## Reproduce a shutdown race

For shutdown races, run the same reproducer on the failing SHA, the current base and
the failing SHA with only the fix applied. On macOS, a missing start token while
`kill(pid, 0)` succeeds can mean the child is exiting or is an unreaped zombie.

## Check a Rust CLI change on macOS

For a PR to `next` that changes `packages/hack-cli/`, use `ci:mac` or `ci:full` to include
the macOS compiler job. Before squashing, verify that
`Config compiler (macos-latest)` passed on the final PR head.

The release rehearsal gives the Rust CLI build 45 minutes on Intel Macs,
30 on Apple Silicon and 15 on Linux. Each job allows another 15 minutes for setup and
installed-package checks. If a build stops, compare the elapsed time and exit
status with the CLI limit before changing the job timeout.

See [CI test selection](../docs/reference/ci-test-selection.md) for the full list of jobs.
