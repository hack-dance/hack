# Run an existing Compose project on native

This page sets up a project that already runs on the Compose backend so that it
also runs on native, without editing its Compose file where native can avoid it.
Use a disposable checkout with test data. Stop the Compose project with
the CLI that started it. Stopping preserves its volumes, so automatic
selection can still choose Compose. Check the selected engine before
testing native.

```sh
"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json
"$HOME/.hack-next/bin/hack-next" native setup
```

For this test, the project commands below explicitly select native. The
native home has its own volumes. No Compose data is copied. Keep the selector
on later commands for this checkout. If both engines hold state, an unqualified
command can refuse to run. If Hack cannot
verify ownership, check the checkout and Docker context before continuing.
See [Try native](start.md) for runtime setup.

For Postgres, use a TCP health check such as `pg_isready -h 127.0.0.1`. A
Unix-socket check can pass against the temporary server that initializes a fresh
volume. If the service omits `start_interval`, native uses the authored timing
on a start that creates its data volume and uses the fast defaults with retained data.

## 1. List the blockers

```sh
HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" doctor --native-preflight --path /absolute/project
```

Add `--profile` if the project uses profiles. Preflight starts nothing. Work
through it until it reports no blockers and `Runtime review: completed`; each
finding names its fix. The steps below are the fixes most projects need.

## 2. Create the project's machine settings

Run `native setup` in this project in a terminal to grant its folder, including ignored files. If the project has no machine settings yet, setup offers to create the root-bound grant. After .41, the first `hack up` in a terminal makes the same offer for a project that can use a Direct VM.

Each opt-in is one field in one file per project and machine. Nothing in it is
committed, and it holds no secret values.

```sh
dir="${XDG_CONFIG_HOME:-$HOME/.config}/hack/native/my-app"
mkdir -p -m 700 "$dir"
chmod 700 "$dir"
touch "$dir/settings.json" && chmod 600 "$dir/settings.json"
```

Replace `my-app` with the project's name. Start with:

```json
{
  "version": 1,
  "projectRoots": ["/absolute/project"],
  "sharedSource": true
}
```

`sharedSource` is the consent for a writable project bind such as `..:/app`:
native shares the whole project directory, including ignored files, with its VM.
Each field below is added to the same object. Every field also has an
environment variable for one command; the variable wins. The
[settings table](../../guides/native-candidate.md#native-settings-files) lists
them.

## 3. Add the opt-ins the project needs

**gcloud application-default credentials.** For a service that binds
`~/.config/gcloud/application_default_credentials.json` read-only, add:

```json
"gcloud": {"mode": "file"}
```

Run `gcloud auth application-default login` first. The Compose file keeps its
mount line: native reads the file after lifecycle hooks and delivers it to each
such service as a private read-only file. An empty `HACK_NATIVE_GCLOUD_ADC=`
withholds the consent for one command.

**Image builds.** Native builds services with `build:` by default.
`HACK_NATIVE_BUILDS=0` turns builds off. Services with identical inputs
share one build. Keep projects that use `additional_contexts`, `ssh` or
`dockerfile_inline` on the Compose backend.

On the Compose backend, Hack warns before a build if its context can send Hack's
machine-local files to Docker. Add the suggested lines to the effective ignore
file, which is `<Dockerfile>.dockerignore` if present or the context's
`.dockerignore` otherwise. With `--json`, the warning is a JSON line on stderr.

Native leaves Hack's machine-local files out of the build context, including
`.hack/.internal/`, `.hack/.branch/`, `.hack/.env` and the checkout's
`.hack.secret.key`. Explicitly copying one of these paths in the Dockerfile
fails. Keep other private files out with the effective ignore file.

### Direct VM builds

On `next`, run `hack native setup --accept-downloads` to prepare the
[pinned tools](setup.md#the-image-builder) before the first start. A new
[Direct VM project](limits.md#direct-vm-projects) can use a local `context`,
`dockerfile` and `target`. Leave `args` empty. Keep `RUN` steps offline.
For example, copy dependencies into the context before building or use a
base image that already contains them. The host resolves the base images
and passes verified copies to the temporary build VM.

Hack reuses a verified image while its inputs and selected bases match.
After editing a Dockerfile or a file included in its context, run
`hack down` and then `hack up -d`. To force a fresh build after stopping,
run `HACK_NATIVE_REBUILD=1 hack up -d`. A running project refuses a changed
build on restart and keeps its services running. A build failure leaves
the project on the same engine with its named volumes intact.

### Shared pool builds

Existing pool projects use the pool's
[image builder](setup.md#the-image-builder). If it is missing, run
`hack native setup --accept-downloads`. The pool supports `context`,
`dockerfile`, `target` and literal `args`. The Dockerfile, ignore file,
target, arguments and included context files identify a build.
Change any included input and the next `up` builds again, also after
`hack down`; the run's containers are then recreated from the new image and named
volumes are kept. `hack restart` checks the same inputs before it stops anything: a
build that fails leaves the current project running, and a rebuilt image is what the
restarted project runs. A changed download in a `RUN` step or changed cache mount
contents do not trigger a rebuild. A changed base digest does. An unchanged build
verifies its receipt from local state before acquiring any base. Ordinary tag expiry
is checked in the background after readiness. Use `hack up --refresh-images` to
check base tags during startup. `HACK_NATIVE_REBUILD=1` forces a build with the
recorded selection.

For a cold build, BuildKit fetches any missing base by digest during the solve. After
readiness, native tries to retain the exact bases from current and previous builds,
one at a time. It tags a matching local engine image when available and otherwise
downloads and imports the base. It defers when startup, stop, build, or reclamation
already holds the required locks. Downloads stage outside the provider lease and
stop when they observe a foreground operation. An admitted import keeps the provider
lease until verification settles. Retention has a 30-minute budget and logs failures
without changing the startup result. `hack up --offline` can reuse an unchanged
build. An edited build also needs its verified base loaded in the guest. After an
`up` that built, native removes superseded build images while keeping the current
and previous image and any image a run still uses.

### Host aliases

Use `extra_hosts` with `host-gateway`, or `internal.extra_hosts`.
Native's VM has no route to your machine except through a binding to one host
listener, so there is no setup-free form. Add a dependency file:

```json
"dependencies": "dependencies.json"
```

and put it beside `settings.json`, with mode 600:

```json
{
  "version": 2,
  "dependencies": [{
    "binding": "db-proxy",
    "aliases": ["host.docker.internal"],
    "guest_port": 5432,
    "host_port": 5432,
    "host_executable": "/absolute/path/to/the/listener"
  }]
}
```

The listener must be your own process with an exclusive listener on
`127.0.0.1:<host_port>`; use `host_pid` instead of `host_executable` for one that
does not change.

An entry without `services` covers every service that declares the alias. One
alias reaches one host listener, so two host ports need two aliases. `hack up`
lists up to eight unbound aliases with their services and sources, and counts any
others.
If an alias is not used, remove it from the Compose file, or run
`hack internal extra-hosts unset <alias>` for one set by a hook.

### Migrating an old `.hack/.env`

If preflight reports that an `env_file` names possible
`hack env materialize` output, first check whether `.hack/.env` holds any value of
your own, and move such values with `hack env set --local`. Then remove `.hack/.env`
and `.hack/.env.state.json`, and remove the `env_file` entry or mark it
`required: false`. Native delivers the env layers' values itself.

## 4. Serve routes over HTTPS beside the Compose proxy

Online `native setup --accept-downloads` prepares a pinned Caddy for the native
home. Routes use port 18443 by default. An older or offline home can run that
command to add Caddy. To use your own binary or port, set:

```json
"https": {"caddyBinary": "/absolute/path/to/caddy", "caddySha256": "<sha256 of that file>", "port": 18443}
```

Get the SHA-256 with `shasum -a 256 /absolute/path/to/caddy`. Route URLs then
carry the port, for example `https://<route host>:18443`. The Compose proxy
keeps port 443 and its own hostnames.

**Hostnames beside the Compose proxy.** The project's existing route names (for
example under `hack.local`) keep resolving to the Compose proxy, and DNS
activation does not rename or copy routes. To open the native routes in a browser
while Compose keeps its names, give each routed service a name under a separate suffix in the native
adaptation, then activate that suffix:

```json
{"version": 1, "additionalHostnames": {"web": ["web.my-app.v5.example"]}}
```

Put it in `.hack/native/adaptation.json` (committed, shared by every checkout), or
in any absolute file selected with `HACK_NATIVE_ADAPTATION`. The names are appended
to the service's Caddy labels on native only; the Compose file is unchanged. Then:

```sh
HACK_RUNTIME_BACKEND=native hack global dns preview --domain v5.example
HACK_RUNTIME_BACKEND=native hack global dns activate --domain v5.example
```

Activation asks for confirmation and an administrator prompt.

**Which CA signs native routes.** Native's Caddy creates its own local CA under
the native home, at `native-https/data/caddy/pki/authorities/local/root.crt`, the
first time it serves HTTPS. It is not the Compose proxy's CA, so trust installed
by `hack global trust` does not cover native routes. Doctor installs it in step 5,
once the first `up` has created it.

## 5. Start, trust, check and stop

Finish steps 2 to 4 first: the routes and hostnames are read at `up`.

```sh
HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" up --detach --path /absolute/project
HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" ps --path /absolute/project
```

A project that builds images builds them on this `up`. With HTTPS selected,
this first `up` creates the native CA. While the project runs, let Doctor install it
and check one route:

```sh
HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" doctor --fix --browser-url https://web.my-app.v5.example:18443
```

Doctor installs only the verified live root, after your confirmation and the macOS
administrator prompt. It checks the owner, root and route again after that prompt, and
verifies trust afterwards. Do not import `root.crt` by hand: Doctor's checks are what
keep a substituted file from becoming a trusted root. Check the app yourself: a
running VM does not prove the app works. Stop it
when you are done:

```sh
HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" down --path /absolute/project
```

To go back, run the project with `HACK_RUNTIME_BACKEND=compose`, as described in
[Try native](start.md#back-to-compose).

## What this page does not cover

- Files from outside the project other than the gcloud and AWS credential shapes.
  Place such a file inside the project tree.
- `platform: linux/amd64` builds; see [the limits](limits.md).
- Moving data between Compose volumes and native volumes.
