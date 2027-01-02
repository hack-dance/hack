# Check an installed, signed Hack VMM candidate

Use an Apple Silicon Mac and the exact release build. Record two results
separately. The first compares the bytes installed by the channel manager with
the signed build. The second proves that a project actually used those bytes and
kept its data. A successful source build cannot substitute for either result.

For releases after `5.0.0-next.41`, require both `LICENSE` and
`THIRD-PARTY-NOTICES.txt` in the signed VMM evidence. Verify the
[firmware inputs](../../packages/runtime-core/provider-patches/firmware/README.md)
in `hack-native-sources.tar`. Check the kernel payload in both the signed
installer archive and the retained VMM bundle. After installation, compare
the complete signed library with the archive. Keep a working previous
installation for the rollback check.

## Collect the release inputs

Use a successful prerelease build for the intended full commit. Match the run,
commit, version, tag and platform before downloading. Keep all downloads in a
private directory. Use absolute paths and independent SHA-256 values from the
reviewed release records. Do not derive the expected hashes from the downloads.

| Variable | Input |
| --- | --- |
| `revision`, `version` | Full source commit and version without the initial `v` |
| `manager`, `manager_sha` | `hack-next-manager-darwin-arm64` and the verified manager pin from the release installer |
| `archive`, `archive_sha` | `hack-<version>-darwin-arm64-native.tar.gz` and its release checksum |
| `evidence`, `evidence_sha` | Original ZIP and Actions artifact digest of `v5-prerelease-vmm-<version>` from that same build, without the `sha256:` prefix |

The [prerelease workflow](../../.github/workflows/prerelease.yml) retains the
signed VMM ZIP for seven days. Save the original ZIP and its Actions digest
during qualification. For example, use `gh api
repos/hack-dance/hack/actions/artifacts/ID/zip > "$evidence"` with the verified
artifact ID. An extracted and re-zipped copy has a different digest. Missing
evidence leaves this check open. After publication, repeat against the
[released downloads](https://github.com/hack-dance/hack/releases) and compare
the pins with the staged artifacts.

## Check the installed files without starting a VM

Run from the repository root in Bash with the pinned Bun and jq available.
Use a fresh, short canonical path for the channel to leave space for sockets.
Keep the working directory for the live pass. The [installer guide](../guides/candidate-install.md)
describes manager selection and rollback.

```bash
set -euo pipefail
umask 077
work="$(mktemp -d /private/tmp/vmm.XXXXXXXX)"
mkdir "$work/home" "$work/tmp"
root="$work/channel"
bundle="$root/versions/$version/bundle"
clean=(env -i "HOME=$work/home" "TMPDIR=$work/tmp" PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C)
printf '%s  %s\n' "$manager_sha" "$manager" | shasum -a 256 --check -
codesign --verify --strict "$manager"
chmod 700 "$manager"
"${clean[@]}" "$manager" --root "$root" install --version "$version" \
  --archive "$archive" --sha256 "$archive_sha"
candidate=("${clean[@]}" "$root/bin/hack-next")
"${candidate[@]}" --manager status
"${candidate[@]}" --version
bun --no-env-file scripts/check-installed-prerelease-vmm.ts \
  --version "$version" --revision "$revision" --bundle "$bundle" \
  --archive "$archive" --sha256 "$archive_sha" \
  --evidence "$evidence" --evidence-sha256 "$evidence_sha"
"${clean[@]}" "$bundle/hack-vmm" inspect-abi --libkrun "$bundle/libkrun.dylib" |
  jq -e '.all_required_present == true and .krunfw_loadable == true'
```

Require the expected selection and CLI version. The check compares the complete
archive, installation modes and file inventory. It requires the eight native
files even when the manager would accept an older bundle without them. It
checks the signed binary digests, Developer ID signatures, the hypervisor
entitlement and the retained Apple submission result. For VMM artifacts with
notice records, it verifies both `LICENSE` and `THIRD-PARTY-NOTICES.txt` against
the pinned ZIP manifest. Older manifests omit both files. The release pins and
workflow identity establish the origin of those records. The check does not
query Apple or establish the build provenance of the libraries.

Keep the `installed-bytes` result with `vmStarted: false`. For refusal controls,
use a separate disposable copy of the bundle. Omit `hack-vmm` or change one
byte of `hack-vm-agent` and require the check to fail. Never edit the managed
copy. Use `bun test tests/installer-vmm-payload.test.ts` for manifest and
notarization controls. A signed **stable** archive has a different layout.

From the repository root, run [the stable installer check](../../scripts/check-stable-native-archive.sh)
on the verified tarball. It compares the installed binaries with the archive
after each install and reinstall. The standard installer puts `hack-rust` at
`bin/hack`. The slim installer puts it at `bin/hack-real` behind a wrapper.
Both install the archive's `hack` as `bin/hack-cli-compat`. Repeat the project
pass with the installed CLI.

## Run the project in the reserved VM window

Coordinate one operator and one VM. Use a disposable checkout, an isolated
channel, an available HTTPS listener and the fixture's trusted certificate
chain. Do not change the user's DNS, trust, projects, credential stores or
engine. Never substitute a local executor, VMM, guest agent or library.
If a share, port, trust or setup prerequisite is unavailable, record it and
stop. Keep any failed run for diagnosis.

The following fixture adds an application route to a **copy** of
[web-postgres](../../examples/configs/web-postgres/src/server.ts). Its SQL
marker persists while its process identifier must change on the second start.

```bash
fixture="$work/project"
mkdir "$fixture"
git archive "$revision:examples/configs/web-postgres" | tar -xf - -C "$fixture"
cat >> "$fixture/src/server.ts" <<'TS'

const boot = crypto.randomUUID()
app.get("/qualification", async (c) => {
  const [row] = await sql`select marker from vmm_probe`
  return c.json({ boot, marker: row.marker })
})
TS
```

Review [native setup and preflight](../versions/v5/native/start.md) and
[HTTPS and source grants](../guides/native-candidate.md). Apply the approved
setup inputs to this fixture only. With download consent, run
`"${candidate[@]}" native setup --accept-downloads --json`. Reserve the
setup-installed Caddy port 18443. A custom port requires a matching Caddy
binary and digest as well. The share below allows writes to the disposable
checkout. Use it only with consent. Check the preflight output for
`ready: true` and a completed runtime review before starting.

```bash
port=18443
run=("${clean[@]}" HACK_NATIVE_SHARED_SOURCE=1 "$root/bin/hack-next")
"${run[@]}" doctor --native-preflight --path "$fixture" --json
```

Use the origin from `open --json` and the fixture's CA file. Require
trusted HTTPS, the expected hostname and an actual HTTP 200. Record the
native run and boot identities, executor and guest agent digests, and the
running VMM and loaded library paths and digests from the owned pool and
process observations. Compare them to the verified installation. A different
provider, caller override, unknown identity or missing observation leaves the
live result open.

```bash
start_project() {
  "${run[@]}" up --detach --wait --path "$fixture" --json
  "${run[@]}" ps --path "$fixture" --json
  origin="$("${run[@]}" open --path "$fixture" --json | jq -er '.url | rtrimstr("/")')"
  test "$origin" = "https://web-postgres.hack.local:$port"
}
start_project
```

For this fresh install the selected version owns the native home. On upgrade
use the home owner from the manager receipt. Check both status reports for
the intended project and ready web and database services. A warming response
is incomplete. Pinning loopback and the fixture CA checks TLS for this host
name. System DNS and browser trust need [their own pass](../guides/v5-release-readiness.md#qualify-linked-worktree-https-on-macos).

```bash
native_home="$root/versions/$version/native-home"
ca="$native_home/native-https/data/caddy/pki/authorities/local/root.crt"
test -s "$ca"
marker="$(uuidgen)"
db=("${run[@]}" exec --path "$fixture" db -- psql -XAt -v ON_ERROR_STOP=1 -U app -d app)
"${db[@]}" -c "CREATE TABLE vmm_probe(marker text); INSERT INTO vmm_probe VALUES ('$marker')"
read_boot() {
  local status
  status="$("${clean[@]}" curl --disable --silent --show-error --max-time 10 --cacert "$ca" \
    --noproxy '*' --resolve "web-postgres.hack.local:$port:127.0.0.1" \
    --output "$work/response.json" --write-out '%{http_code}' "$origin/qualification")" || return 1
  test "$status" = 200 || return 1
  jq -er --arg marker "$marker" \
    'select(.marker == $marker) | .boot | strings | select(length > 0)' "$work/response.json"
}
first="$(read_boot)"
"${run[@]}" down --path "$fixture" --json
"${run[@]}" ps --path "$fixture" --json
start_project
test "$("${db[@]}" -c 'SELECT marker FROM vmm_probe')" = "$marker"
second="$(read_boot)"
test "$second" != "$first"
"${run[@]}" down --path "$fixture" --json
"${run[@]}" ps --path "$fixture" --json
```

Verify each stop released the project and its route. Record the two starts,
HTTP replies, SQL readback and final stop against the installed version.
Stop the owned pool through its normal lifecycle before removing disposable
state. Keep upgrade and rollback evidence separate. Repeat the marker check
with each retained software selection and both creator histories. Retain data
and report any older version's refusal. Switching the launcher alone does not
prove rollback.

Test the rollback **after** the first Direct VM has stopped, using the same
installation and the same volume. Record the selected versions and their
`native_home` values with `--manager status`. If the manager predates the
Direct shutdown check, use the verified standalone manager to
[replace the manager](../guides/candidate-install.md#rollback-recovery-and-replacing-the-manager)
before switching. Check that this preserves the selection and home.

Use `--manager rollback --version` with the retained version. Start the project,
read the existing database marker and write a distinct second marker. Stop it,
then use `--manager select --version` to return to the newer version. Verify
both markers and stop the project again. Keep the receipts if a switch fails.
A refusal while the project is running must leave both the selection and the
project unchanged.
