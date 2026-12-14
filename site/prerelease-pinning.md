# Keep the site pin current

The site serves immutable release snapshots. A new prerelease can be published
while the manifest still names the previous one, even when every current site
build passes. Installer rewriting makes each page match the manifest; it cannot
decide whether the manifest is still the latest published release.

## Read-only freshness check

Fetch the release tags, then pipe GitHub's published release metadata to the
checker with the Bun version pinned in `package.json`:

```sh
(
  set -euo pipefail
  git fetch origin --tags
  gh api --paginate --slurp repos/hack-dance/hack/releases \
    | bun scripts/docs/check-prerelease-pin.ts
)
```

The checker selects the highest numeric `v5.0.0-next.N` that is published,
non-draft and marked prerelease. It checks both the manifest label and the
resolved tag commit. Missing metadata, an unresolved tag, a stale or future pin,
or a mismatched commit fails. It writes no file and makes no API request itself.
The checker currently accepts prerelease pins only; a stable `v5.0.0` label fails
closed until the checker is extended for the stable channel.

When it fails for a stale pin, use the existing `docs:pin` command, update the
install page and live installer examples, review the explicit page allowlist and
editorial compatibility, and run the docs gates before one re-pin PR against
`next`. Never move a published tag or edit immutable snapshot bytes.

## After publication

The prerelease workflow runs the read-only `site-pin` job on Linux after a
successful publish. It checks out the current `next` branch, which serves
[the production site](README.md#deploy), with its tag history. It also passes
the just-published tag to the checker. A release list that still omits that
tag cannot confirm freshness.

If the job fails, read the check annotation and workflow summary. The release
is already published. Do not rerun publication. Check the release list and
tag, follow the pin update steps above if needed, and run the read-only check
against the merged branch. Image and Dev Container jobs run independently.

When production moves to `main` after 5.0.0, update the checked branch and
the stable-channel policy together.
