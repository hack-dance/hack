# macOS browser cannot reach a local service

A successful terminal request does not prove that a browser can reach the same
service. On macOS 15 and later, Local Network access is controlled per application;
Apple exempts command-line tools launched from Terminal or SSH. See Apple's
[Local Network privacy explanation](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)
and [permission settings guide](https://support.apple.com/guide/mac-help/mchla4f49138/mac).

## `.local` names need a one-time grant outside Safari

New projects use `<project>.hack.local` by default. macOS applies Local Network
privacy by name as well as by address: Apple's TN3179 treats a `.local` lookup
as local network activity because `.local` is the multicast DNS (Bonjour)
namespace. A browser that opens `https://my-app.hack.local` therefore needs
Local Network access, even though Hack's resolver answers with a loopback
address.

- **Safari** opens `.local` names without this permission.
- **Chrome, Firefox and other browsers** need it once per app. macOS asks the
  first time; if you declined, enable it in **System Settings → Privacy &
  Security → Local Network**, then fully quit and reopen the browser.

On macOS, Hack prints one hint line on stderr when a command opens or prints a
`.local` browser URL (`hack open`, `hack branch open`, `hack status` and
`hack projects`, and Doctor's browser check). The hint is shown at most once per
command and never appears inside `--json` output. Hack does not read, request or
change this permission for you.

If you prefer not to grant the permission, use a name outside `.local`:

- **OAuth alias:** enable `oauth.enabled` (or `hack init --oauth`) and open the
  project's `<project>.hack.gy` alias. `hack open` prefers it automatically;
  `hack open --prefer alias` requires it.
- **Custom suffix:** choose a dedicated suffix under `hack.gy`, for example
  `dev.hack.gy`. On Compose, run
  `hack config set --global default_domain <suffix>` and then
  `hack global install` (see [Initialize a project](init-project.md)). On the
  native preview, run `hack global dns preview --domain dev.hack.gy` and then
  `hack global dns activate --domain dev.hack.gy`
  (see [native candidate DNS](native-candidate.md)).
  Existing project hosts are not migrated automatically.

Avoiding `.local` avoids only the name-based rule. Address-based checks still
apply, so verify the exact origin in the browser as described below.

## Diagnose a browser failure

The browser resolves a name to the proxy's address, verifies TLS with Caddy, and
receives the service response through that proxy.

```mermaid
---
title: Browser to local service
---
sequenceDiagram
  autonumber
  participant Browser
  participant DNS as Host resolver
  participant Proxy as Caddy proxy
  participant App as Service container
  Browser->>DNS: Resolve dev host
  DNS-->>Browser: Proxy address
  Browser->>Proxy: HTTPS with verification
  Proxy->>App: HTTP to service
  App-->>Proxy: Service response
  Proxy-->>Browser: HTTPS response
```

The Compose path above assumes global routing is configured; browser privacy and
trust are separate boundaries, and native routing has explicit prerequisites in
the [native guide](native-candidate.md).

A failed local URL can come from DNS, certificate trust, the proxy, route labels
or the service; the browser's privacy permission is an additional check below.

```mermaid
---
title: Local route failure causes
---
ishikawa-beta
  Local route fails
  DNS
    Wrong resolver
  Trust
    CA untrusted
  Proxy
    Listener absent
  Labels
    Host mismatch
  Service
    Container stopped
```

Run `hack doctor` first. DNS, resolver, Caddy, project services and certificate trust
have separate checks. The browser check remains unverified until you report an
observation; Doctor does not read the browser's permissions or its private data.

## Check the engine and the route

Start with the installation and project that own the URL. An eligible Direct
VM can run without OrbStack or Docker Desktop. A project already running on
Compose still uses its selected Docker engine. Installing a second engine
does not move the proxy, its routes or its certificates.

For Compose, compare the active Docker context and the selected CLI's
[read-only status](../reference/global-status-observe.md). Check any
`DOCKER_CONTEXT` or `DOCKER_HOST` override in the calling shell. Keep the
current context while investigating. A Native preview can have a separate
Hack home without the shared proxy's Compose file. Select Compose for this
check to read the proxy's own configuration.

```bash
docker context show
HACK_RUNTIME_BACKEND=compose hack global status --json --observe
dscacheutil -q host -a name admin.my-project.hack.local
```

Use your project's hostname. When the address matches Caddy's container
IP, run `/sbin/route -n get <address>` with that IP. A Mac sending it over
the ordinary internet default route has no specific bridge route to that
container. A correct DNS answer alone cannot establish HTTPS reachability.

- [OrbStack](https://docs.orbstack.dev/docker/network) supports direct
  container access. Check its network bridge and any overlapping subnets.
  Coordinate a restart with the owners of active workloads first.
- [Docker Desktop on macOS](https://docs.docker.com/desktop/features/networking/networking-how-tos/)
  uses published ports for access from the host to Linux containers. Check
  which process owns port 443 and which address Caddy actually publishes.

To isolate the bridge, make one request to the verified IPv4 address of
this proxy's published HTTPS port. Set both values for your own local,
unauthenticated, read-only endpoint.

```bash
host='admin.my-project.hack.local'
ip='<published-ipv4>'
curl --disable --noproxy "$host" --head --silent --show-error \
  --connect-timeout 3 --max-time 5 --output /dev/null \
  --resolve "$host:443:$ip" --write-out 'peer=%{remote_ip} status=%{http_code}\n' \
  "https://$host/"
```

Check that the peer matches the address you supplied and the server returns
the expected HTTP status. The request keeps hostname and certificate checks
in place. If only this request works, check the normal resolver and bridge
path before changing trust. Keep temporary VM addresses out of DNS and
avoid sending every suffix to loopback.

## Compare the same URL

Open your local service URL in the affected browser, then report what you observed:

```sh
hack doctor --browser-url https://admin.my-project.hack.local --browser-result fails
```

Use your actual hostname, including a legacy or custom domain if configured. The
URL must be an HTTPS origin (no path beyond `/`, credentials, query or fragment).
Choose a safe, read-only root page that needs no authentication. Doctor makes a bounded request with
normal certificate verification, without browser cookies or following redirects.

`--browser-result` accepts:

| Value | Observation |
| --- | --- |
| `unknown` | You have not checked the browser yet (the default). |
| `works` | The same URL loaded successfully in the affected browser. |
| `fails` | The browser failed; the cause is unknown. |
| `permission-denied` | You observed a Local Network denial or confirmed that the affected app's permission is off. |

If CLI HTTPS succeeds while the browser fails, Doctor identifies a browser-specific
boundary and suggests checking Local Network access. This is a possible cause, not
proof: browser certificate state, proxy settings or extensions can also differ.
A CLI DNS, TLS, connection, redirect or unsuccessful HTTP response keeps the comparison
ambiguous; address those findings before attributing the failure to privacy.
A redirect response proves only that the original endpoint responded, not that
its destination works. Browser results are your report, not an automated test.

## Recover and verify in the browser

1. Open **System Settings → Privacy & Security → Local Network** and inspect the
   affected browser or app. If access is disabled and you intend to allow it,
   enable that app's access yourself.
2. Fully quit and reopen that browser, then open the **same URL** again. If it
   works, rerun the command with `--browser-result works` to record the recheck.
3. If it still fails, retain the exact browser error and compare Doctor's other
   findings. Certificate errors need the
   [macOS certificate trust checks](macos-certificate-trust.md). If the app is
   absent from Local Network settings, absence alone does not establish denial.

Doctor, including `--fix`, does not change these privacy settings or restart your
browser. Do not disable TLS verification, reset system privacy databases or turn
off network security to make the diagnostic pass. The check is macOS-specific;
other platforms report it as not applicable.
