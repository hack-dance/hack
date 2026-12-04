import { SitePage, sitePageMetadata } from "@/components/site-page";
import { issuesUrl } from "@/lib/site-pages";

export const metadata = sitePageMetadata("/privacy");

export default function Privacy() {
  return (
    <SitePage path="/privacy">
      <p>
        This page covers the <code>hack</code> CLI, the Hack agent plugins (
        <code>hack</code> and <code>hack-mcp</code>) and the hack.foo website.
      </p>
      <p>
        Hack runs on your machine. There is no account and no hosted service.
        The CLI and the plugins send nothing to Hack Dance LLC: your project
        files, environment values, secrets and logs stay on your machine unless
        you send them somewhere yourself.
      </p>

      <h2>The CLI</h2>
      <p>
        The CLI has no telemetry, no analytics and no crash reporting. It does
        not check for updates in the background.
      </p>
      <p>
        It does use the network to do what you ask. These requests go to the
        services named below, not to Hack Dance LLC. Each service sees your IP
        address and the request, under its own privacy policy.
      </p>
      <ul>
        <li>
          <strong>Install and update.</strong> The installer script and Homebrew
          download Hack from GitHub. <code>hack update</code> and{" "}
          <code>hack update --check</code> read the release list from
          GitHub&apos;s API, and an update downloads the release from GitHub. If
          the Mutagen file-sync tool is missing, an update also downloads its
          pinned release from GitHub. These run only when you run the command.
          The update check sends no identifier, only the user agent{" "}
          <code>hack-cli</code>.
        </li>
        <li>
          <strong>Container images.</strong> Starting a project pulls the images
          it names from their registries, for example Docker Hub, through Docker
          or through Hack&apos;s native runtime. The images for Hack&apos;s own
          machine services (proxy, DNS and logs) are pulled the same way when
          you install them. For a private image, your existing registry sign-in
          is used and goes only to that registry and its sign-in service.
        </li>
        <li>
          <strong>Native runtime setup.</strong> Setting up the native runtime
          downloads a fixed list of runtime files. Hack shows each file with its
          source and checksum, and asks before it downloads.
        </li>
        <li>
          <strong>Integrations you set up.</strong> Tunnels, Tailscale,
          Cloudflare and remote machines are optional. When you configure one,
          its requests go to that service, with your own account where it needs
          one.
        </li>
        <li>
          <strong>Your project.</strong> Hack runs your services and commands.
          What they send over the network is up to them; Hack does not limit it.
        </li>
      </ul>

      <h2>The agent plugins</h2>
      <ul>
        <li>
          The <code>hack</code> plugin is a set of skills: instruction files
          your agent client loads. It contains no code that sends data.
        </li>
        <li>
          The <code>hack-mcp</code> plugin starts <code>hack mcp serve</code>, a
          local server run by the <code>hack</code> CLI on your machine. It
          talks to your agent client over standard input and output.
        </li>
        <li>Neither plugin sends anything to Hack Dance LLC.</li>
      </ul>
      <p>
        Your agent client and its model provider do see what the agent reads and
        what commands return. That can include command output, logs and file
        contents. They handle that data under their own privacy policy and your
        settings with them, not under this page.
      </p>
      <p>
        Where the plugin includes the <code>hack-feedback</code> skill, it
        drafts a report about Hack offline. Nothing is posted until you confirm
        the destination and approve the exact text, and it is then posted with
        your own tools, for example the GitHub CLI.
      </p>

      <h2>The website</h2>
      <ul>
        <li>
          hack.foo is hosted on Vercel. Like any web host, Vercel handles each
          request and keeps standard request logs, such as IP address, browser
          user agent, URL and time, under{" "}
          <a href="https://vercel.com/legal/privacy-policy">
            Vercel&apos;s privacy policy
          </a>
          .
        </li>
        <li>
          The site&apos;s code loads no analytics, advertising or tracking
          scripts and no third-party embeds. It has no forms and no accounts.
          Fonts and images are served from hack.foo.
        </li>
        <li>
          The site&apos;s code sets no cookies. Display choices, such as light
          or dark theme, are kept in your browser&apos;s local storage and are
          not sent anywhere.
        </li>
        <li>
          Docs search sends what you type to hack.foo&apos;s own search
          endpoint, so the query appears in the request logs like any other URL.
        </li>
        <li>
          Links to GitHub and other sites take you to those sites, under their
          policies.
        </li>
      </ul>

      <h2>Issues you open</h2>
      <p>
        Issues and comments on the Hack repository are public and are stored by
        GitHub under GitHub&apos;s policies. Leave out anything private.
      </p>

      <h2>Questions</h2>
      <p>
        Open an <a href={issuesUrl}>issue on GitHub</a>. Issues are public, so
        do not include personal details. If your question cannot be asked in
        public, open an issue that only asks for a private contact channel.
      </p>

      <h2>Changes</h2>
      <p>Changes to this page are posted here, with a new date at the top.</p>
    </SitePage>
  );
}
