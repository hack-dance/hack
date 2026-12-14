# Versioned documentation

The site defaults to `/docs/v5`; `/docs/v4` is a separate corpus. The sidebar's
version selector switches corpus, and search is scoped to the selected version.
Unknown versions return 404 (search: 400). Old unversioned document URLs redirect
to their v5 equivalents. Root `/llms.txt` and `/llms-full.txt` select v5;
`/v4/llms*.txt` and `/v5/llms*.txt` are explicit.

## Provenance

`scripts/docs/versions.json` pins each version. Every published snapshot carries
its SHA-256 and a footer linking the original file at the pinned revision. GitHub
links use the pinned SHA. The public-file inventory in the manifest lets link
validation run without fetching historical Git objects.

Links to tracked files use pinned GitHub `blob` URLs; directory links use `tree`
URLs only when the inventory contains a file below that exact directory. Unknown
paths and partial directory-name prefixes are rejected. Editorial links to a site
slug keep resolving when a release snapshot replaces the editorial page.

Snapshots are taken before their release tag exists, so installation examples can
name the previous prerelease. Staging aligns the bootstrap, manager and checksum
artifact URLs and the `V=5.0.0-next.N` shell variable with the corpus pin. The
original snapshot bytes and hashes remain unchanged. Both `docs:check` and the
HTTP smoke reject installer artifact URLs for any other release tag.

The next.15 pin includes proxy-network repair in Architecture and native preflight
in the command and native references. Two versioned editorial entry pages expose
those features in navigation: Proxy network repair and Native preflight. Both
name their next.15 source explicitly. The eleven recipes and four native overview
pages have release snapshots; five recipes retain explicitly attributed link
corrections. The runtime examples already contain their mount and token-scope
fixes at this tag. Linux DNS, Linux certificate trust and daemon guides remain
outside this corpus because this tag does not contain them.

The pin moved from next.16 to next.22 with the same page allowlist and the same
editorial pages. Snapshot pages now carry the next.22 text; for example Sessions
describes tmux as the only multiplexer. Editorial pages that describe a feature
as "next.16, under verification" were not re-audited in that move and keep their
own stated source.

The pin moved to next.34 for the 5.0 docs audit. The start path (Install, First
project, Upgrade from v4) describes the stable channel: Homebrew `hack` or the
release installer, Compose everywhere, and native as an opt-in preview through
`hack-next`. There is one upgrade guide, `upgrade`; the old long checklist page
`guides/upgrade-from-v4` was folded into it. Editorial pages may link to a
version's root page (`/docs/v4`) for the single "Using v4?" pointer.

The pin then refreshed to next.36 (`8536fad8c20db2c75f387ee1677c7a384631cbd3`)
with the same page allowlist and editorial pages, updating the 45 snapshots and
pinned installer tags to match the latest published v5 prerelease.

The pin then refreshed to next.38 (`4e61a7a5055ec788423adeb6fc059c33289cd7b7`)
with the same page allowlist and editorial pages, updating the 45 snapshots to
the Hack VMM (`hack-vmm`) release, moving `native/setup` and `native/log-follow`
source provenance from the stale next.16 commit to next.38, and aligning live
installer pins and cloud setup examples to `v5.0.0-next.38`.

The footer of each v5 editorial page links to `docs/versions/v5/<slug>.md`
at the pinned revision. For a guide based on a different file or revision, set
`sourceFile`, `sourceRevision` and `sourceLabel` together in the manifest.
Review these exceptions when updating the pin. The v4 pin predates its editorial
pages, so those links still point to the release README.

## Checks

`docs:check` validates snapshot hashes, path containment, same-version links and
exports, entry points, the v5 Compose-default framing, the retired-automation
guard and the install page's pinned release tag. `docs:typecheck` and `docs:build`
validate site integration. `docs:smoke` exercises a running build over HTTP.
