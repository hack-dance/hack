import Link from "next/link";
import { SitePage, sitePageMetadata } from "@/components/site-page";
import {
  issuesUrl,
  securityPolicyUrl,
  stableRelease,
  v5SecurityPolicyUrl,
} from "@/lib/site-pages";

export const metadata = sitePageMetadata("/support");

export default function Support() {
  return (
    <SitePage path="/support">
      <p>
        Get help with v4 (stable, {stableRelease}) and v5 (prerelease) in the
        docs and on GitHub.
      </p>

      <h2>Where to get help</h2>
      <ul>
        <li>
          Run <code>hack doctor</code>. It checks your setup and reports what it
          finds.
        </li>
        <li>
          Start with the <Link href="/docs/v4">v4 docs</Link> or the{" "}
          <Link href="/docs/v5">v5 docs</Link>. If you use the preview, check
          the{" "}
          <Link href="/docs/v5/troubleshooting">v5 troubleshooting guide</Link>.
        </li>
        <li>
          Search the <a href={issuesUrl}>issues on GitHub</a>, and open one if
          your problem is not there. Issues are public.
        </li>
      </ul>
      <p>
        The <Link href="/docs/v5/guides/desktop-app">Hack Desktop</Link> app is
        an unsupported v5 preview. You do not need it to use Hack.
      </p>

      <h2>What to put in a report</h2>
      <ul>
        <li>
          The version from <code>hack --version</code> and the channel (stable
          or next) if you know it.
        </li>
        <li>Your operating system and processor architecture.</li>
        <li>
          The command you ran, what happened and what you expected. If the
          command has a <code>--json</code> form, include the error code it
          reports.
        </li>
        <li>
          The findings from <code>hack doctor</code> that relate to the problem.
        </li>
      </ul>
      <p>
        Before posting, remove tokens and other secrets, host names, user names,
        paths, and project or company names. Summarize the relevant log entries.
      </p>
      <p>
        The v5 <code>hack</code> plugin includes a <code>hack-feedback</code>{" "}
        skill. It tells your agent to draft a report offline, remove private
        details, and post only after you confirm the destination and approve the
        exact text.
      </p>

      <h2>Security problems</h2>
      <p>
        Do not put the details of a suspected vulnerability in a public issue.
        Follow the <a href={securityPolicyUrl}>security policy</a>. The{" "}
        <a href={v5SecurityPolicyUrl}>v5 copy of the policy</a> says which
        versions to report against on each line.
      </p>
      <ul>
        <li>
          If the repository&apos;s Security tab offers{" "}
          <strong>Report a vulnerability</strong>, use it.
        </li>
        <li>
          If it does not, open an issue that asks for a private follow-up
          channel. Put no exploit details, reproduction steps or secret values
          in that issue.
        </li>
      </ul>
    </SitePage>
  );
}
