import Link from "next/link";
import { SitePage, sitePageMetadata } from "@/components/site-page";
import { issuesUrl, loggingServices, stableRelease } from "@/lib/site-pages";

export const metadata = sitePageMetadata("/privacy");

export default function Privacy() {
  return (
    <SitePage path="/privacy">
      <p>
        This page describes the main network requests made by the{" "}
        <code>hack</code> CLI, the Hack Desktop preview, the Hack agent plugins
        and the hack.foo website. It describes what the source code does. Your
        configuration determines which requests run.
      </p>
      <p>
        It covers v4 (stable, {stableRelease}) and v5 (prerelease). Where they
        differ, the text says so. Any service that receives a request can see
        your IP address and what the request contains.
      </p>

      <h2>The CLI</h2>
      <p>
        The CLI checks for updates when you ask it to. Hack Desktop and the
        optional logging services can also make requests automatically.
      </p>
      <ul>
        <li>
          <strong>Updates.</strong> <code>hack update</code> and{" "}
          <code>hack update --check</code> read Hack&apos;s releases from
          GitHub&apos;s API. The request uses no GitHub account and its user
          agent is <code>hack-cli</code>. Installing an update downloads files
          from GitHub.
        </li>
        <li>
          <strong>Helper tools.</strong> <code>hack update</code> and{" "}
          <code>hack global install</code> download the Mutagen file-sync tool
          from GitHub if it is missing and no bundled copy is found.{" "}
          <code>hack doctor --fix</code> can offer the same download. On macOS,{" "}
          <code>hack global install</code> can also install missing tools
          through Homebrew if you agree.
        </li>
        <li>
          <strong>Container images.</strong> Starting a project pulls the images
          it names from their registries. With Compose, Docker does this. The v5
          native runtime first tries to pull images without signing in, then
          uses the registry sign-in in your Docker configuration if the registry
          asks for one. Hack&apos;s own proxy, DNS and logging images are pulled
          through Docker.
        </li>
        <li>
          <strong>Native runtime setup (v5).</strong>{" "}
          <code>hack native setup</code> lists the files it will download, with
          their sizes, source hosts and checksums, and asks first. With{" "}
          <code>--accept-downloads</code> it does not ask.
        </li>
        <li>
          <strong>Hack Desktop install (v5).</strong> If the app is missing,{" "}
          <code>hack desktop</code> offers to download it from GitHub and asks
          first.
        </li>
        <li>
          <strong>Tunnels and Tailscale.</strong> If you set these up, traffic
          goes through the provider you chose.
        </li>
        <li>
          <strong>Your project.</strong> Hack runs your services and commands.
          They can make any network request they are written to make.
        </li>
      </ul>

      <h2>Optional logging services</h2>
      <p>
        Hack can run Grafana, Loki and Alloy on your machine to keep log
        history. At the versions Hack uses, each one has usage reporting to
        Grafana Labs (<code>stats.grafana.org</code>) turned on by default.
        Grafana also checks <code>grafana.com</code> for new versions. Hack
        keeps those defaults. Each link below shows the settings for the version
        Hack runs.
      </p>
      <ul>
        {loggingServices.map((service) => (
          <li key={service.image}>
            <a href={service.source}>{service.name}</a> (
            <code>{service.image}</code>)
          </li>
        ))}
      </ul>
      <ul>
        <li>
          In v5 these services are off on a new install.{" "}
          <code>hack global up --logging</code> turns them on. A machine that
          already had them from an earlier version keeps them on unless you turn
          them off with <code>hack global up --no-logging</code>.
        </li>
        <li>
          In v4, <code>hack global install</code> starts them.
        </li>
      </ul>

      <h2>Hack Desktop (v5 preview)</h2>
      <p>
        Hack Desktop checks for updates automatically. While its window is
        visible and it has found a working CLI, it runs{" "}
        <code>hack update --check --json --observe</code>, which makes the
        GitHub request described above. It checks after it opens, then at most
        once every 24 hours while it stays open. If the last check could not
        reach the network, it tries again up to once a minute. It also checks
        after you run an update from the app.
      </p>
      <p>
        The check only shows a notice. It does not download or install anything.
      </p>

      <h2>The agent plugins</h2>
      <ul>
        <li>
          In v5, your agent client loads instructions from the skills in the{" "}
          <code>hack</code> plugin. The separate <code>hack-mcp</code> plugin
          starts <code>hack mcp serve</code> on your machine and talks to your
          agent client over standard input and output.
        </li>
        <li>
          In v4, the <code>hack</code> plugin also includes that MCP server, a
          Cursor rule, and Claude Code hooks that run{" "}
          <code>hack agent prime</code>.
        </li>
        <li>
          Your agent client receives the skill text and the output of the
          commands and tools it runs. That output can include logs and file
          contents. Check your agent client&apos;s settings to see what it sends
          to a model provider.
        </li>
        <li>
          Commands an agent runs can make the same network requests as commands
          you run.
        </li>
        <li>
          The v5 <code>hack-feedback</code> skill tells your agent to draft a
          report offline and to post it only after you confirm the destination
          and approve the exact text. If you agree to a search for duplicates,
          the search terms go to the service that is searched.
        </li>
      </ul>

      <h2>The website</h2>
      <ul>
        <li>
          The site&apos;s own code loads no analytics scripts and sets no
          cookies. It keeps your light or dark theme choice in your
          browser&apos;s local storage.
        </li>
        <li>Docs search sends what you type to hack.foo in the request URL.</li>
        <li>
          The hosting provider can also receive requests for these pages. Its
          logging settings are outside this description.
        </li>
      </ul>

      <h2>Questions</h2>
      <p>
        Open an <a href={issuesUrl}>issue on GitHub</a>. Issues are public, so
        leave out anything private. See <Link href="/support">Support</Link> for
        what to include and for the security reporting route.
      </p>
    </SitePage>
  );
}
